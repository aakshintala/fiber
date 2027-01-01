//! The feed (`docs/invocation.md`, "The hub"): the hub holds a `summary`
//! connection to every running session it finds in `run/`, and serves each
//! feed subscriber the latest `session_status` of every running or waiting
//! top-level session, then every change, then `session_left` when one ends.
//!
//! The summary lines also drive `attention` (`crate::attention`): a status
//! that turns to `waiting`, or a turn end that turns the session `idle`,
//! is told to every connection's attention listener.
//!
//! The hub rescans `run/` every [`RUN_SCAN`] on its clock, and follows a
//! session at once before passing it a `close`, so one that exits between
//! two scans still gets its `session_left`. Only the initial
//! scan records an eligible non-keeper refusal as crashed and removes its
//! socket: a later refusal may be transient while a resumed session binds,
//! so later scans leave the socket in place and retry. On a summary
//! connection's end the hub reads the session log's last line:
//! `fiber_exited`, `rewound` or `moved` is `exited`, anything else `crashed`,
//! and it appends a crashed session's `recent.jsonl` row, since a process
//! that died cannot. A crashed session stays until resumed or dismissed; one
//! that exited waiting on a person stays until resumed. A delegate, whose
//! status names a `parent`, is never in the feed.
//!
//! Each subscriber has its own channel and writer thread (`fanout`). The
//! registry lock is held only to update entries and queue lines, never
//! across a socket write, so one slow or dead client blocks no other.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufReader;
#[cfg(test)]
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use contract::clock::{Clock, Wake, wall_ms};
use contract::events::{EventKind, SessionState, SessionStatus};
use contract::{CommandId, Envelope, ErrorCode, HubEventKind, HubLine, SCHEMA_VERSION, SessionId};
use serde_json::{Map, Value};
use support::lock;

use crate::attention::{Attention, Seen};
use crate::connection::{Hub, Refused, accept_result, reject, send as send_line};
use crate::recent::{self, Left, RecentRow};
use crate::tick::Tick;

mod fanout;
mod settle;
use settle::Settle;

/// Answers `recent` after opportunistic archiving, using one loaded index
/// snapshot for selection, cursor lookup, page and total.
pub(crate) fn recent_for_hub(
    hub: &Hub,
    args: &Map<String, Value>,
) -> Result<Option<Value>, Refused> {
    let (before, project, archived) = parse_recent_args(args)?;
    let raw_snapshot = hub.feed.index.rows();
    let newest_snapshot = recent::newest_first(raw_snapshot.clone());
    let mut running: BTreeSet<String> = lock(&hub.feed.state)
        .entries
        .iter()
        .filter(|(_, entry)| matches!(entry, Entry::Running(_)))
        .map(|(id, _)| id.clone())
        .collect();
    // A resumed session can send a client its status before the feed has
    // it: a log past `fiber_exited` and a socket that accepts show it
    // running. A crashed session leaves its socket file, which refuses.
    running.extend(
        newest_snapshot
            .iter()
            .map(|row| &row.session_id)
            .filter(|id| {
                hub.feed.socket(id.as_str()).exists()
                    && !crate::resume::exited(&hub.home, id)
                    && crate::resume::connect_live(hub, id).is_ok()
            })
            .map(|id| id.as_str().to_owned()),
    );
    let candidates = recent::archive_candidates(
        &newest_snapshot,
        project,
        hub.keep_exited,
        &running,
        |workspace| std::fs::metadata(workspace).map(|_| ()),
    );
    let projects = recent::project_dirs(&hub.home);
    let pre_archive = recent::listed_from_rows(&projects, raw_snapshot.clone(), project);
    let mut snapshot = newest_snapshot;
    for candidate in snapshot.clone() {
        if candidates.contains(&candidate.session_id) {
            crate::archive::try_archive_into_snapshot(hub, &candidate, &mut snapshot);
        }
    }
    let rows = recent::listed_from_rows(&projects, snapshot.into_iter().rev().collect(), project);
    // The first unscoped page names the projects with archived sessions:
    // it lists none of their rows, so a client learns of them only here.
    let archived_projects: BTreeSet<String> = if before.is_none() && project.is_none() && !archived
    {
        rows.iter()
            .filter(|row| row.archived && !running.contains(row.session_id.as_str()))
            .map(|row| row.project.clone())
            .collect()
    } else {
        BTreeSet::new()
    };
    // A project's order on home comes from its first session, which a page
    // may not reach: every row counts, archived or not.
    let first_started = project.and_then(|_| {
        rows.iter()
            .filter_map(|row| row.status.as_ref().map(|status| status.started))
            .min()
    });
    let answer = if archived {
        recent::page_from_rows(rows, before, &running, true)
    } else {
        let suffix_start = match before {
            None => 0,
            Some(before) => match pre_archive
                .iter()
                .position(|row| row.session_id.as_str() == before && !row.archived)
            {
                Some(index) => index + 1,
                None => {
                    return Err(Refused {
                        code: ErrorCode::InvalidArguments,
                        message: "`before` names no session in the list.".to_owned(),
                    });
                }
            },
        };
        let post_archive: std::collections::BTreeMap<_, _> = rows
            .into_iter()
            .map(|row| (row.session_id.clone(), row))
            .collect();
        let total = post_archive
            .values()
            .filter(|row| !row.archived && !running.contains(row.session_id.as_str()))
            .count();
        let page = pre_archive
            .into_iter()
            .skip(suffix_start)
            .filter_map(|row| {
                post_archive
                    .get(&row.session_id)
                    .filter(|row| !row.archived)
                    .cloned()
            })
            .filter(|row| !running.contains(row.session_id.as_str()))
            .take(recent::RECENT_PAGE)
            .collect();
        Ok((page, total))
    };
    match answer {
        Ok((rows, total)) => {
            let mut result = serde_json::json!({"sessions": rows, "total": total});
            if let Some(at) = first_started
                && let Some(object) = result.as_object_mut()
            {
                object.insert("first_started".to_owned(), serde_json::json!(at));
            }
            if !archived_projects.is_empty()
                && let Some(object) = result.as_object_mut()
            {
                object.insert(
                    "archived_projects".to_owned(),
                    serde_json::json!(archived_projects),
                );
            }
            Ok(Some(result))
        }
        Err(recent::PageError::UnknownBefore) => Err(Refused {
            code: ErrorCode::InvalidArguments,
            message: "`before` names no session in the list.".to_owned(),
        }),
    }
}

/// The bound, for tests: production capacity lives in [`spawn_writer`].
#[cfg(test)]
pub(crate) use fanout::QUEUE;
pub(crate) use fanout::{
    Closer, Fanout, Line, Targeted, WriterEnd, close_connections, spawn_writer, to_line,
};

/// How often the hub rescans `run/` for new sessions.
pub(crate) const RUN_SCAN: Duration = Duration::from_millis(500);

/// Called at the end of every scan of `run/` with the names it found.
type ScanHook = Box<dyn Fn(&BTreeSet<String>) + Send + Sync>;

/// The feed: its registry, the scanner and the summary connections.
pub(crate) struct Feed {
    home: PathBuf,
    clock: Arc<dyn Clock>,
    pub(crate) attention: Attention,
    state: Mutex<State>,
    /// Held while a session is followed: the scanner and a `close` passing
    /// through may want the same one, and it gets one summary connection.
    /// Taken before the state and recent-mutation locks.
    following: Mutex<()>,
    /// Serializes hub `archive` with `on_left`: archive holds it across
    /// its live check, log open and appends and index publication, and
    /// `on_left` across its archive-state recheck, crash-row append and
    /// left transition. Never held across rewind notification, connection
    /// shutdown or a thread join, and never into listing or answer writes.
    recent_mutation: Mutex<()>,
    /// `recent.jsonl` as read so far, for every listing and archive.
    pub(crate) index: recent::RecentIndex,
    tick: Arc<Tick>,
    /// `tick` as the clock's subscriber: kept alive so advances wake the
    /// scanner.
    _wake: Arc<dyn Wake>,
    scanner: Mutex<Option<JoinHandle<()>>>,
    /// Starts the session a `rewound` or `moved` last line names, set once
    /// by the hub serving it, so a transition no client relays still
    /// starts it.
    pub(crate) on_rewound: OnceLock<Box<dyn Fn(SessionId, SessionId) + Send + Sync>>,
    /// Called at the end of every scan of `run/` with the names it found,
    /// set once by the hub serving it: the rejoin sweep collects resumed
    /// sessions there. Never under the state lock.
    pub(crate) on_scan: OnceLock<ScanHook>,
    /// The keepers of gone sessions on this hub's machine, probed each
    /// scan: `None` counts none. Set once by the hub serving it.
    pub(crate) probe: OnceLock<Arc<dyn crate::KeeperProbe>>,
    /// Tests only: parks the listing thread between its `done()` check and
    /// its park in `wait_for`, so the test lands a change inside that
    /// window: no outside seam lands a change deterministically there,
    /// since neither a fake-clock advance, a socket write nor a
    /// `FakeStarter` operation runs between the check and the park.
    #[cfg(test)]
    settle_pause: Mutex<Option<SettlePause>>,
    /// Tests only: parks the scanner between choosing the sessions to
    /// follow and following them: no outside seam lands a `close` inside
    /// that window.
    #[cfg(test)]
    scan_pause: Mutex<Option<SettlePause>>,
}

/// Tests only: the handshake the listing thread runs between its `done()`
/// check and its park in `wait_for`; see `settle_pause`.
#[cfg(test)]
pub(super) struct SettlePause {
    pub(super) arrived: mpsc::Sender<()>,
    pub(super) release: mpsc::Receiver<()>,
}

#[derive(Default)]
struct State {
    stopped: bool,
    entries: BTreeMap<String, Entry>,
    /// The keepers of gone sessions the probe confirmed, in id order:
    /// published as one `keepers` line on change and in every snapshot.
    keepers: Vec<SessionId>,
    /// Sessions with a live summary connection: the stream to shut, and
    /// the stop that ends its reader.
    tracked: BTreeMap<String, Tracked>,
    /// Sessions whose status named a parent, while their socket is in
    /// `run/`: never connected again.
    delegates: BTreeSet<String>,
    directories: BTreeMap<String, Option<(String, PathBuf)>>,
    fanout: Fanout,
    /// Summary reader threads and disconnected writers parked for
    /// joining, joined at stop or once done.
    threads: Vec<JoinHandle<()>>,
    /// Whether the first scan of `run/` has finished.
    scanned: bool,
    /// Sessions the first scan followed that have sent no status yet.
    awaited: BTreeSet<String>,
    /// How many followers have started: the next one's serial.
    follows: u64,
}

impl State {
    /// Whether another follower has replaced follower `serial` of `id`.
    fn replaced(&self, id: &str, serial: u64) -> bool {
        self.tracked
            .get(id)
            .is_some_and(|tracked| tracked.serial != serial)
    }

    /// The sessions among `names` to connect to: neither followed already
    /// nor a delegate.
    fn fresh(&self, names: &BTreeSet<String>) -> Vec<String> {
        names
            .iter()
            .filter(|id| !self.tracked.contains_key(*id) && !self.delegates.contains(*id))
            .cloned()
            .collect()
    }
}

/// Why the feed forgot a session: what the broadcast line names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Forgotten {
    /// Its directory was deleted.
    Deleted,
    /// It was archived.
    Archived,
}

impl Forgotten {
    /// The hub line kind for this removal.
    fn kind(self) -> HubEventKind {
        match self {
            Forgotten::Deleted => HubEventKind::SessionDeleted,
            Forgotten::Archived => HubEventKind::SessionArchived,
        }
    }
}

/// A followed session's summary connection: the stream to shut, and the
/// stop that ends its reader. The reader holds the stream's other clone
/// through its own stoppable wrapper, and is its only reader.
struct Tracked {
    stream: UnixStream,
    stop: support::stoppable::Stop,
    /// The hub passed the session a `close`: its end is told with
    /// `session_left` even when it sent no status.
    closing: bool,
    /// Tells this follower from one that replaced it, whose lines and
    /// end alone count.
    serial: u64,
    /// The run it connected to.
    run: Option<RunId>,
}

/// One bind of `run/<id>`: a resumed session binds a new socket file.
type RunId = (u64, u64, i64, i64);

fn run_of(socket: &Path) -> Option<RunId> {
    let found = fs::symlink_metadata(socket).ok()?;
    Some((found.dev(), found.ino(), found.ctime(), found.ctime_nsec()))
}

/// A session in the feed and its latest `session_status`.
enum Entry {
    Running(Status),
    Left(Status, Left),
}

enum ConnectFailure {
    KeeperHeld,
    Io(std::io::Error),
}

/// A `session_status` line as the session sent it, and its payload.
struct Status {
    line: Line,
    payload: SessionStatus,
}

impl Feed {
    /// A feed over `home` that has not started: [`Feed::start`] seeds it
    /// and starts the scanner.
    pub(crate) fn new(home: &Path, clock: Arc<dyn Clock>) -> Self {
        let tick = Arc::new(Tick::default());
        let wake: Arc<dyn Wake> = Arc::clone(&tick) as Arc<dyn Wake>;
        clock.subscribe(Arc::downgrade(&wake));
        let attention = Attention::new(Arc::clone(&clock));
        Self {
            home: home.to_path_buf(),
            clock,
            attention,
            state: Mutex::new(State::default()),
            following: Mutex::new(()),
            recent_mutation: Mutex::new(()),
            index: recent::RecentIndex::new(home),
            tick,
            _wake: wake,
            scanner: Mutex::new(None),
            on_rewound: OnceLock::new(),
            on_scan: OnceLock::new(),
            probe: OnceLock::new(),
            #[cfg(test)]
            settle_pause: Mutex::new(None),
            #[cfg(test)]
            scan_pause: Mutex::new(None),
        }
    }

    /// Seeds the feed from `recent.jsonl`: each crashed or waiting session
    /// that is not running is in it as it left. Then starts the scanner,
    /// which scans `run/` at once and every [`RUN_SCAN`] after.
    pub(crate) fn start(self: &Arc<Self>) {
        for row in recent::seeds(&self.home) {
            let found = self.directory(row.session_id.as_str());
            if self
                .connect_session(row.session_id.as_str(), found.as_ref())
                .is_ok()
            {
                continue;
            }
            let Some(payload) = row.status.clone() else {
                continue;
            };
            let line = status_line(&row, &payload);
            lock(&self.state).entries.insert(
                row.session_id.as_str().to_owned(),
                Entry::Left(Status { line, payload }, row.how),
            );
        }
        let feed = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("hub-feed-scan".to_owned())
            .spawn(move || while feed.scan_and_wait() {});
        if let Ok(handle) = spawned {
            *lock(&self.scanner) = Some(handle);
        }
    }

    /// Tests only: the scanner thread's id once starting spawned it, so
    /// a test can advance the clock to the scanner's next park.
    #[cfg(test)]
    pub(crate) fn scanner_thread(&self) -> Option<thread::ThreadId> {
        lock(&self.scanner)
            .as_ref()
            .map(|handle| handle.thread().id())
    }

    /// Stops the scanner, stops every summary reader and shuts every
    /// summary connection, then ends every subscriber, joining their
    /// threads. Every tracked `Stop` is stopped before the first join of a
    /// summary reader or a subscriber writer.
    pub(crate) fn stop(&self) {
        let (tracked, fanout, threads) = {
            let mut state = lock(&self.state);
            state.stopped = true;
            (
                std::mem::take(&mut state.tracked),
                std::mem::take(&mut state.fanout),
                std::mem::take(&mut state.threads),
            )
        };
        self.tick.wake();
        if let Some(scanner) = lock(&self.scanner).take() {
            join(scanner);
        }
        for tracked in tracked.values() {
            tracked.stop.stop();
        }
        for tracked in tracked.values() {
            tracked.stream.shutdown(Shutdown::Both).unwrap_or(());
        }
        fanout.close().into_iter().for_each(|end| {
            close_connections(vec![end.closer], UnixStream::shutdown);
            if let Some(writer) = end.writer {
                join(writer);
            }
        });
        self.attention.stop();
        threads.into_iter().for_each(join);
    }

    /// Subscribes `writer` to the feed: queues every left session's last
    /// status and its `session_left`, then every running one's status,
    /// then every change. The caller has written `command_accepted`.
    /// `closer` shuts the connection down; its retained clone frees a
    /// retired writer. Both are cloned before admission, never at cleanup.
    /// A stopped feed subscribes nothing and spawns no writer.
    pub(crate) fn subscribe(&self, writer: Arc<Mutex<UnixStream>>, closer: Closer) -> Option<u64> {
        let retired = Closer {
            stream: closer.stream.try_clone().ok()?,
            web: closer.web.clone(),
        };
        let mut state = lock(&self.state);
        if state.stopped {
            return None;
        }
        let spawned = spawn_writer(writer, "hub-feed-out")?;
        let snapshot = self.snapshot(&state);
        Some(state.fanout.push(spawned, closer, retired, snapshot))
    }

    /// The current snapshot as one line: every left session's last
    /// status and its `session_left`, then every running one's status,
    /// each group in map order, then the `keepers` line, always, even
    /// empty. One queue item however many sessions it holds, never
    /// truncated: an oversized snapshot still subscribes.
    fn snapshot(&self, state: &State) -> Line {
        let mut bytes = Vec::new();
        for (id, entry) in &state.entries {
            if let Entry::Left(status, how) = entry {
                bytes.extend_from_slice(&status.line);
                bytes.extend_from_slice(&self.left_line(id, *how));
            }
        }
        for entry in state.entries.values() {
            if let Entry::Running(status) = entry {
                bytes.extend_from_slice(&status.line);
            }
        }
        bytes.extend_from_slice(&self.keepers_line(&state.keepers));
        Arc::from(bytes)
    }

    /// Re-queues the current snapshot for the existing `id` registration,
    /// behind its command acknowledgement. Hands back the Full shutdown
    /// when its queue is full, for the caller to run outside the state
    /// lock; anything else leaves no cleanup behind. A disconnected
    /// writer's handle parks with the summary threads, joined at the next
    /// scan or at stop.
    fn replace_snapshot(&self, id: u64) -> Vec<Closer> {
        let mut state = lock(&self.state);
        if state.stopped {
            return Vec::new();
        }
        let snapshot = self.snapshot(&state);
        match state.fanout.send_to(id, &snapshot) {
            Targeted::Sent | Targeted::Gone => Vec::new(),
            Targeted::Full(closer) => vec![closer],
            Targeted::DeadWriter(writer) => {
                state.threads.push(writer);
                Vec::new()
            }
        }
    }

    /// Ends subscriber `id`: no more lines are queued; its connection is
    /// shut so a writer blocked on a stalled reader ends at once, and its
    /// thread is joined outside the state lock.
    pub(crate) fn unsubscribe(&self, id: u64) {
        let gone = lock(&self.state).fanout.remove(id);
        if let Some(end) = gone {
            close_connections(vec![end.closer], UnixStream::shutdown);
            if let Some(writer) = end.writer {
                join(writer);
            }
        }
    }

    /// `dismiss`: drops a crashed session from the feed.
    pub(crate) fn dismiss(&self, args: &Map<String, Value>) -> Result<Option<Value>, Refused> {
        let session = match (args.len(), args.get("session")) {
            (1, Some(Value::String(session))) => session,
            _ => return Err(invalid()),
        };
        let mut state = lock(&self.state);
        if matches!(
            state.entries.get(session),
            Some(Entry::Left(_, Left::Crashed))
        ) {
            state.entries.remove(session);
            Ok(None)
        } else {
            Err(Refused {
                code: ErrorCode::StaleRequest,
                message: format!("`{session}` is not a crashed session in the feed."),
            })
        }
    }

    /// Drops a deleted or archived session's entry and tells every
    /// subscriber: the row is already gone, so the terminal drops its
    /// row and re-asks that project's counts. One line per call names
    /// the session and its project, under the same state guard as the
    /// removal, so a subscriber never sees the line for an entry that
    /// comes back. After `stop` the fanout is emptied and a late call
    /// removes only.
    pub(crate) fn forget(&self, session: &str, project: &str, kind: Forgotten) {
        let mut state = lock(&self.state);
        if state.stopped {
            return;
        }
        state.entries.remove(session);
        let line = self.forgot_line(session, project, kind);
        let closers = state.fanout.broadcast(&line);
        drop(state);
        // Shut outside the state lock, as the status and left paths do:
        // a shutdown unblocks a writer holding its mutex.
        close_connections(closers, UnixStream::shutdown);
        self.attention.forget(session);
    }

    /// The lock hub `archive` holds across its read, open, append and
    /// forget sequence: the only recent-mutation access outside `on_left`.
    pub(crate) fn recent_mutation(&self) -> &Mutex<()> {
        &self.recent_mutation
    }

    /// `session`'s latest `session_status`, running or left, when the
    /// feed still tracks it.
    pub(crate) fn status_of(&self, session: &str) -> Option<SessionStatus> {
        lock(&self.state)
            .entries
            .get(session)
            .map(|(Entry::Running(status) | Entry::Left(status, _))| status.payload.clone())
    }

    /// `recent`: a page of exited sessions, newest first. With
    /// `archived`, only archived sessions; without it, archived sessions
    /// are left out.
    #[cfg(test)]
    pub(crate) fn recent(&self, args: &Map<String, Value>) -> Result<Option<Value>, Refused> {
        let (before, project, archived) = parse_recent_args(args)?;
        let running = lock(&self.state)
            .entries
            .iter()
            .filter(|(_, entry)| matches!(entry, Entry::Running(_)))
            .map(|(id, _)| id.clone())
            .collect();
        match recent::page_with_total(&self.home, before, project, &running, archived) {
            Ok((rows, total)) => Ok(Some(
                serde_json::json!({ "sessions": rows, "total": total }),
            )),
            Err(recent::PageError::UnknownBefore) => Err(Refused {
                code: ErrorCode::InvalidArguments,
                message: "`before` names no session in the list.".to_owned(),
            }),
        }
    }

    /// One scan of `run/`, then a wait of [`RUN_SCAN`] on the clock.
    /// False once the feed stopped.
    fn scan_and_wait(self: &Arc<Self>) -> bool {
        self.scan();
        let until = self.clock.now().checked_add(RUN_SCAN);
        // Taken before the checks and held into the park: a change that
        // lands in between wakes this thread instead of nobody.
        let mut guard = self.tick.hold();
        loop {
            if lock(&self.state).stopped {
                return false;
            }
            if until.is_none_or(|until| self.clock.now() >= until) {
                return true;
            }
            let Some(held) = self.tick.park(self.clock.as_ref(), guard, until) else {
                return true;
            };
            guard = held;
        }
    }

    /// Connects to every session socket in `run/` not already followed,
    /// joins the threads that have ended, and recounts the keepers of
    /// gone sessions. The probe runs with no locks held; the set swaps
    /// under the state lock and publishes on change.
    fn scan(self: &Arc<Self>) {
        let keepers = self
            .probe
            .get()
            .map(|probe| probe.keepers(&self.home, Arc::clone(&self.clock)))
            .unwrap_or_default();
        let names: BTreeSet<String> = fs::read_dir(self.home.join("run"))
            .map(|dir| {
                dir.filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| SessionId::parse(name).is_ok())
                    .collect()
            })
            .unwrap_or_default();
        let (fresh, done, ended, initial_scan) = {
            let mut state = lock(&self.state);
            let initial_scan = !state.scanned;
            state.delegates.retain(|id| names.contains(id));
            state.directories.retain(|id, _| names.contains(id));
            let (done, live) = std::mem::take(&mut state.threads)
                .into_iter()
                .partition(JoinHandle::is_finished);
            state.threads = live;
            let ended = state.fanout.finished();
            (state.fresh(&names), done, ended, initial_scan)
        };
        done.into_iter().for_each(join);
        ended.into_iter().for_each(join);
        #[cfg(test)]
        if !fresh.is_empty()
            && let Some(pause) = lock(&self.scan_pause).take()
        {
            pause.arrived.send(()).unwrap_or(());
            assert!(pause.release.recv().is_ok(), "the scan is released");
        }
        for id in fresh {
            self.follow_with(id, initial_scan, false);
        }
        self.scanned();
        self.set_keepers(keepers);
        if let Some(on_scan) = self.on_scan.get() {
            on_scan(&names);
        }
    }

    /// Swaps in the probe's keeper set: on change, every subscriber gets
    /// the whole set as one `keepers` line, through the `session_left`
    /// fanout path. The probe ran with no locks held; the swap and the
    /// queue hold the state lock only.
    fn set_keepers(&self, keepers: Vec<SessionId>) {
        if lock(&self.state).stopped {
            return;
        }
        let line = self.keepers_line(&keepers);
        let mut state = lock(&self.state);
        if state.stopped || state.keepers == keepers {
            return;
        }
        state.keepers = keepers;
        let closers = state.fanout.broadcast(&line);
        drop(state);
        // Shut outside the state lock, as the status and left paths do:
        // a shutdown unblocks a writer holding its mutex.
        close_connections(closers, UnixStream::shutdown);
    }

    fn directory(&self, id: &str) -> Option<(String, PathBuf)> {
        if let Some(found) = lock(&self.state).directories.get(id) {
            return found.clone();
        }
        let found = recent::lookup(&self.home, &SessionId::parse(id).ok()?);
        lock(&self.state)
            .directories
            .insert(id.to_owned(), found.clone());
        found
    }

    fn connect_session(
        &self,
        id: &str,
        found: Option<&(String, PathBuf)>,
    ) -> Result<UnixStream, ConnectFailure> {
        // Both a keeper and a dead socket can refuse; keep their causes apart.
        let keeper_held = Cell::new(false);
        crate::resume::guarded_connect(&self.socket(id), &|| {
            let held = found.is_some_and(|(_, dir)| crate::resume::keeper_holds(dir));
            keeper_held.set(keeper_held.get() || held);
            held
        })
        .map_err(|error| {
            if keeper_held.get() {
                ConnectFailure::KeeperHeld
            } else {
                ConnectFailure::Io(error)
            }
        })
    }

    /// Test seam for following without a scan: a refusal is retryable, not
    /// evidence for a startup crash.
    #[cfg(test)]
    fn follow(self: &Arc<Self>, id: String) {
        self.follow_with(id, false, false);
    }

    /// Tests only: arms `scan_pause`. The receiver hears the scanner
    /// arrive; the sender releases it.
    #[cfg(test)]
    pub(crate) fn pause_next_follows(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (arrived_tx, arrived_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *lock(&self.scan_pause) = Some(SettlePause {
            arrived: arrived_tx,
            release: release_rx,
        });
        (arrived_rx, release_tx)
    }

    /// Tests only: how many summary reader threads are parked for joining,
    /// one per follow while its session runs and no writer has retired.
    #[cfg(test)]
    pub(crate) fn followers(&self) -> usize {
        lock(&self.state).threads.len()
    }

    /// Tests only: how many of those reader threads have ended.
    #[cfg(test)]
    pub(crate) fn followers_ended(&self) -> usize {
        let state = lock(&self.state);
        state.threads.iter().filter(|t| t.is_finished()).count()
    }

    /// Follows session `id`, if no scan has yet, before the hub passes it a
    /// `close`: an accepted close is then always followed by the session's
    /// `session_left`, however soon it exits. False when no follower
    /// could be secured: the `close` must not be passed on.
    pub(crate) fn follow_before_close(self: &Arc<Self>, id: &str) -> bool {
        self.follow_with(id.to_owned(), false, true)
    }

    /// Subscribes `summary` to session `id` and follows it on a thread,
    /// unless it is followed already or is a delegate. `closing` marks the
    /// follower as owing a `session_left` ([`Tracked::closing`]), and
    /// replaces a follower of an earlier run whose end it has not read
    /// yet. Only a refusal on the initial scan may record a dead session;
    /// later scan refusals remain retryable without changing the socket.
    /// True when the session is followed or is a delegate.
    fn follow_with(self: &Arc<Self>, id: String, initial_scan: bool, closing: bool) -> bool {
        let _following = lock(&self.following);
        let run = run_of(&self.socket(&id));
        {
            let mut state = lock(&self.state);
            if state.delegates.contains(&id) {
                return true;
            }
            if let Some(tracked) = state.tracked.get_mut(&id) {
                if !closing {
                    return true;
                }
                // With no socket there is no newer run to follow.
                if run.is_none() || tracked.run == run {
                    tracked.closing = true;
                    return true;
                }
            }
        }
        let found = self.directory(&id);
        let stream = match self.connect_session(&id, found.as_ref()) {
            Ok(stream) => stream,
            Err(ConnectFailure::KeeperHeld) => return false,
            Err(ConnectFailure::Io(error)) => {
                if initial_scan && error.kind() == std::io::ErrorKind::ConnectionRefused {
                    self.record_refused(&id, found);
                }
                return false;
            }
        };
        // Where the log ended once connected: any earlier run's exit
        // line is already before that point, and the followed run's
        // `fiber_exited` or `rewound`, if it writes one, comes after.
        // Before any write, so the followed run's exit cannot land
        // before it. The end of the last complete line, never the raw
        // length: a resumed writer truncates a torn tail.
        let found = found.map(|(project, dir)| {
            let from = log::complete_len_of(&dir);
            (project, dir, from)
        });
        let Ok(shutdown) = stream.try_clone() else {
            return false;
        };
        let Ok((read, stop)) = support::stoppable::reader(stream) else {
            return false;
        };
        // A fresh id per subscribe: a session keeps every accepted
        // command id, so a repeated id is rejected `duplicate_command`.
        // The `c_hub_feed_` prefix keeps the feed's own connection
        // distinct from a relay rejoin.
        let subscribe = format!(
            "{{\"id\":\"{}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"summary\"}}}}",
            crate::start::mint("c_hub_feed_")
        );
        if support::framing::write_line(&mut read.get_ref(), subscribe.as_bytes()).is_err() {
            return false;
        }
        let mut state = lock(&self.state);
        // `following` is held, so the check above still holds here.
        if state.stopped {
            return false;
        }
        let feed = Arc::clone(self);
        let session = id.clone();
        let serial = state.follows;
        state.follows = state.follows.saturating_add(1);
        let Ok(handle) = thread::Builder::new()
            .name("hub-feed-session".to_owned())
            .spawn(move || feed.read_session(&session, serial, read, found))
        else {
            return false;
        };
        if !state.scanned {
            state.awaited.insert(id.clone());
        }
        let earlier = state.tracked.insert(
            id,
            Tracked {
                stream: shutdown,
                stop,
                closing,
                serial,
                run,
            },
        );
        state.threads.push(handle);
        drop(state);
        if let Some(earlier) = earlier {
            earlier.stop.stop();
            earlier.stream.shutdown(Shutdown::Both).unwrap_or(());
        }
        true
    }

    fn record_refused(&self, id: &str, found: Option<(String, PathBuf)>) {
        let Some((project, dir)) = found else {
            return;
        };
        let _recent = lock(&self.recent_mutation);
        if !log::dir_exists(&dir) {
            return;
        }
        if how_left(&dir) != Left::Crashed {
            return;
        }
        if log::is_archived(&dir) {
            return;
        }
        let already_crashed = {
            let state = lock(&self.state);
            if state.stopped {
                return;
            }
            matches!(state.entries.get(id), Some(Entry::Left(_, Left::Crashed)))
        };
        // A crash already in the feed has its recent row; do not append it twice.
        if already_crashed {
            fs::remove_file(self.socket(id)).unwrap_or(());
            return;
        }

        let status = last_status(&dir);
        let Some(row) = self.append_crashed(id, &project, &dir, status.as_ref()) else {
            fs::remove_file(self.socket(id)).unwrap_or(());
            return;
        };
        let mut state = lock(&self.state);
        if state.stopped {
            drop(state);
            fs::remove_file(self.socket(id)).unwrap_or(());
            return;
        }
        let closers = if let Some(payload) = status {
            let line = status_line(&row, &payload);
            state.entries.insert(
                id.to_owned(),
                Entry::Left(Status { line, payload }, Left::Crashed),
            );
            let line = self.left_line(id, Left::Crashed);
            state.fanout.broadcast(&line)
        } else {
            Vec::new()
        };
        drop(state);
        drop(_recent);
        close_connections(closers, UnixStream::shutdown);
        fs::remove_file(self.socket(id)).unwrap_or(());
    }

    /// Reads session `id`'s summary lines until its socket closes or its
    /// stop ends the read.
    fn read_session(
        &self,
        id: &str,
        serial: u64,
        read: support::stoppable::Reader,
        found: Option<(String, PathBuf, u64)>,
    ) {
        let dir = found.as_ref().map(|(_, dir, _)| dir.clone());
        let mut read = BufReader::new(read);
        loop {
            match support::framing::read_line(&mut read, support::framing::MAX_LINE) {
                Ok(None) | Err(_) => break,
                Ok(Some(mut line)) => {
                    // `snapshot` concatenates stored lines with no separator,
                    // so every line kept ends in exactly one LF.
                    line.push(b'\n');
                    if !self.on_line(id, serial, &line, dir.as_deref()) {
                        read.get_ref()
                            .get_ref()
                            .shutdown(Shutdown::Both)
                            .unwrap_or(());
                        return;
                    }
                }
            }
        }
        self.on_left(id, serial, found);
    }

    /// Takes one summary line. False once it shows a delegate.
    fn on_line(&self, id: &str, serial: u64, bytes: &[u8], dir: Option<&Path>) -> bool {
        let Some(payload) = parse_status(bytes) else {
            return true;
        };
        let _settle = Settle(self, id);
        // The unseen-turn probe, with no lock held: only a non-delegate `idle`
        // with a known directory and no live entry reads the log.
        let unseen = if !may_be_unseen(&payload) {
            false
        } else if let Some(dir) = dir {
            let live = matches!(lock(&self.state).entries.get(id), Some(Entry::Running(_)));
            !live && self.attention.ended_unseen(dir, &payload)
        } else {
            false
        };
        let mut state = lock(&self.state);
        if state.stopped {
            return true;
        }
        if state.replaced(id, serial) {
            return false;
        }
        if recent::is_delegate(&payload) {
            state.tracked.remove(id);
            state.delegates.insert(id.to_owned());
            return false;
        }
        let seen = match state.entries.get(id) {
            Some(Entry::Running(status)) => Some(Seen {
                status: &status.payload,
                live: true,
            }),
            Some(Entry::Left(status, _)) => Some(Seen {
                status: &status.payload,
                live: false,
            }),
            None => None,
        };
        let mut closers = self.attention.notify(id, seen, &payload, unseen);
        let line: Line = Arc::from(bytes);
        closers.extend(state.fanout.broadcast(&line));
        state
            .entries
            .insert(id.to_owned(), Entry::Running(Status { line, payload }));
        drop(state);
        // Shut outside the state lock, which the attention listeners lock
        // nests inside: a shutdown unblocks a writer holding its mutex.
        close_connections(closers, UnixStream::shutdown);
        true
    }

    /// Session `id`'s socket closed: decides how it left, tells every
    /// subscriber, and appends a crashed session's row. A session whose
    /// directory is gone was never prompted: it exited, leaving nothing.
    /// An archived log appends no row and reinserts no rail entry: an
    /// archive that landed first owns the listing now.
    fn on_left(&self, id: &str, serial: u64, found: Option<(String, PathBuf, u64)>) {
        let _settle = Settle(self, id);
        // Before the recent mutex: the rewind callback can enter other
        // hub paths, so it never runs under this lock.
        crate::rewind::notify_left(&self.on_rewound, id, &found);
        #[cfg(test)]
        fire_before_recent_mutex(&self.home);
        // Ordered against hub `archive` from the archive-state recheck
        // through the transition: a late close neither appends a stale
        // row nor recreates a forgotten entry. The `how` decision reads
        // the log under the mutex, after the archive-state recheck, so a
        // marker committed while waiting cannot slip between them.
        let _recent = lock(&self.recent_mutation);
        let how = found
            .as_ref()
            .filter(|(_, dir, _)| log::dir_exists(dir))
            .map(|(_, dir, from)| match how_left(dir) {
                Left::Exited => Left::Exited,
                // Resumed already: the log's last line is the new run's,
                // and this run's exit line is past where it was followed
                // from. A socket that accepts is no sign: a killed
                // process's listener can outlive its summary connection.
                Left::Crashed => {
                    let mut exited = false;
                    let scanned = log::lines_from(dir, *from, |line| {
                        if matches!(
                            log::kind_of(line).as_deref(),
                            Some("fiber_exited" | "rewound" | "moved")
                        ) {
                            exited = true;
                        }
                    });
                    if scanned.is_some() && exited {
                        Left::Exited
                    } else {
                        Left::Crashed
                    }
                }
            });
        let archived = found
            .as_ref()
            .is_some_and(|(_, dir, _)| log::is_archived(dir));
        // The row is written before `session_left` is sent, so a client
        // that sees the crash finds it in `recent`. `tracked` still holds
        // the session meanwhile, so no scan connects to it again.
        let status = {
            let state = lock(&self.state);
            if state.stopped || state.replaced(id, serial) {
                return;
            }
            state
                .entries
                .get(id)
                .map(|(Entry::Running(status) | Entry::Left(status, _))| status.payload.clone())
        };
        if let (Some(Left::Crashed), Some((project, dir, _))) = (how, &found)
            && !archived
        {
            let _ = self.append_crashed(id, project, dir, status.as_ref());
        }
        let mut state = lock(&self.state);
        if state.stopped || state.replaced(id, serial) {
            return;
        }
        let closing = state
            .tracked
            .remove(id)
            .is_some_and(|tracked| tracked.closing);
        let entry = state.entries.remove(id);
        let left = how.unwrap_or(Left::Exited);
        let mut closers = Vec::new();
        if entry.is_some() || closing {
            let line = self.left_line(id, left);
            closers = state.fanout.broadcast(&line);
            // A directory that is gone leaves nothing to resume: clients
            // drop the row too.
            if let Some((project, dir, _)) = &found
                && !log::dir_exists(dir)
            {
                let line = self.forgot_line(id, project, Forgotten::Deleted);
                closers.extend(state.fanout.broadcast(&line));
            }
        }
        if let Some(Entry::Running(status) | Entry::Left(status, _)) = entry {
            let stays = match how {
                Some(Left::Crashed) => true,
                Some(Left::Exited) => recent::is_waiting(&status.payload),
                None => false,
            } && !archived;
            if stays {
                state
                    .entries
                    .insert(id.to_owned(), Entry::Left(status, left));
            }
        }
        drop(state);
        close_connections(closers, UnixStream::shutdown);
    }

    /// Appends crashed session `id`'s row: a process that died cannot.
    fn append_crashed(
        &self,
        id: &str,
        project: &str,
        dir: &Path,
        status: Option<&SessionStatus>,
    ) -> Option<RecentRow> {
        let session_id = SessionId::parse(id).ok()?;
        let row = RecentRow {
            session_id,
            ts: wall_ms(self.clock.wall()),
            project: project.to_owned(),
            workspace: status
                .map(|status| status.workspace.clone())
                .or_else(|| {
                    log::started_first(dir)
                        .ok()
                        .and_then(|started| started.workspace)
                })
                .unwrap_or_default(),
            name: status
                .map(|status| status.name.clone())
                .or_else(|| log::session_display_name(dir))
                .unwrap_or_default(),
            how: Left::Crashed,
            status: status.cloned(),
            archived: false,
        };
        // Losing the row loses only the listing; the log stays.
        recent::append(&self.home, &row).unwrap_or(());
        Some(row)
    }

    /// A `keepers` hub line: the whole current set in id order, empty
    /// when none. Ephemeral: a later set replaces it.
    fn keepers_line(&self, keepers: &[SessionId]) -> Line {
        let mut payload = Map::new();
        payload.insert(
            "keepers".to_owned(),
            Value::Array(
                keepers
                    .iter()
                    .map(|id| Value::String(id.as_str().to_owned()))
                    .collect(),
            ),
        );
        let line = HubLine {
            kind: HubEventKind::Keepers,
            ts: wall_ms(self.clock.wall()),
            schema_version: SCHEMA_VERSION,
            payload,
        };
        to_line(&line)
    }

    /// A `session_deleted` or `session_archived` hub line for `id` in
    /// `project`: ephemeral, carrying no `seq`, so a new subscriber
    /// learns nothing about a session that is already gone.
    fn forgot_line(&self, id: &str, project: &str, kind: Forgotten) -> Line {
        let mut payload = Map::new();
        payload.insert("session_id".to_owned(), Value::String(id.to_owned()));
        payload.insert("project".to_owned(), Value::String(project.to_owned()));
        let line = HubLine {
            kind: kind.kind(),
            ts: wall_ms(self.clock.wall()),
            schema_version: SCHEMA_VERSION,
            payload,
        };
        to_line(&line)
    }

    /// A `session_left` hub line for `id`.
    fn left_line(&self, id: &str, how: Left) -> Line {
        let mut payload = Map::new();
        payload.insert("session_id".to_owned(), Value::String(id.to_owned()));
        payload.insert(
            "how".to_owned(),
            serde_json::to_value(how).unwrap_or(Value::Null),
        );
        let line = HubLine {
            kind: HubEventKind::SessionLeft,
            ts: wall_ms(self.clock.wall()),
            schema_version: SCHEMA_VERSION,
            payload,
        };
        to_line(&line)
    }

    fn socket(&self, id: &str) -> PathBuf {
        self.home.join("run").join(id)
    }
}

/// `feed`: accepted, then this connection's subscription, replacing any
/// earlier one's snapshot on its live registration, so the fresh snapshot
/// follows the acknowledgement with no new writer. A repeated `feed` whose
/// registration is gone or full closes nothing itself: a gone id stays
/// dropped, and a full queue shuts the whole connection outside the lock.
pub(crate) fn on_feed(
    id: &CommandId,
    args: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    closer: &Closer,
    fed: &mut Option<u64>,
) {
    if !args.is_empty() {
        answer(writer, hub, id, Err(invalid()));
        return;
    }
    answer(writer, hub, id, Ok(None));
    if let Some(earlier) = fed.take() {
        let closers = hub.feed.replace_snapshot(earlier);
        if closers.is_empty() {
            *fed = Some(earlier);
        } else {
            close_connections(closers, UnixStream::shutdown);
        }
        return;
    }
    let owned = closer.stream.try_clone().ok().map(|stream| Closer {
        stream,
        web: closer.web.clone(),
    });
    *fed = owned.and_then(|owned| hub.feed.subscribe(Arc::clone(writer), owned));
}

/// Acknowledges a feed command: `command_accepted`, with `result` only
/// when the command has one (`docs/events.md`, "`command_accepted`").
pub(crate) fn answer(
    writer: &Arc<Mutex<UnixStream>>,
    hub: &Hub,
    id: &CommandId,
    got: Result<Option<Value>, Refused>,
) {
    match got {
        Ok(Some(result)) => {
            let _ = accept_result(writer, hub, id, result);
        }
        Ok(None) => {
            let payload = Map::from_iter([("command_id".to_owned(), Value::String(id.0.clone()))]);
            send_line(writer, hub, HubEventKind::CommandAccepted, payload);
        }
        Err(refused) => reject(writer, hub, Some(id), &refused.code, &refused.message),
    }
}

/// How a session whose directory is `dir` left: `exited` when its log's
/// last line is `fiber_exited`, `rewound` or `moved`, otherwise `crashed`.
fn how_left(dir: &Path) -> Left {
    match log::last_kind(dir).as_deref() {
        Some("fiber_exited" | "rewound" | "moved") => Left::Exited,
        _ => Left::Crashed,
    }
}

/// Whether `reason` can read `unseen` for `now`: a non-delegate `idle`.
// `reason` returns None for a delegate and reads `unseen` only for `idle`, so
// a mutant of `&&` to `||` changes no attention, only how often the log is read.
#[cfg_attr(false, mutants::skip)]
fn may_be_unseen(now: &SessionStatus) -> bool {
    matches!(now.state, SessionState::Idle) && now.parent.is_none()
}

/// The payload of a `session_status` line; `None` for any other line.
fn parse_status(bytes: &[u8]) -> Option<SessionStatus> {
    let line: Envelope = serde_json::from_slice(bytes).ok()?;
    if line.kind() != EventKind::SessionStatus {
        return None;
    }
    serde_json::from_value(Value::Object(line.payload)).ok()
}

fn last_status(dir: &Path) -> Option<SessionStatus> {
    let mut last = None;
    log::lines_from(dir, 0, |line| {
        if let Some(status) = parse_status(line) {
            last = Some(status);
        }
    })?;
    last
}

/// A `session_status` line rebuilt from a `recent.jsonl` row.
fn status_line(row: &RecentRow, payload: &SessionStatus) -> Line {
    let payload = match serde_json::to_value(payload) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    to_line(&Envelope {
        kind: EventKind::SessionStatus,
        session_id: row.session_id.clone(),
        ts: row.ts,
        schema_version: SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: None,
        payload,
    })
}

fn parse_recent_args(
    args: &Map<String, Value>,
) -> Result<(Option<&str>, Option<&str>, bool), Refused> {
    let text = |key: &str| match args.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(invalid()),
    };
    let before = text("before")?;
    let project = text("project")?;
    let archived = match args.get("archived") {
        None => false,
        Some(Value::Bool(wanted)) => *wanted,
        Some(_) => return Err(invalid()),
    };
    if args
        .keys()
        .any(|key| key != "before" && key != "project" && key != "archived")
    {
        return Err(invalid());
    }
    Ok((before, project, archived))
}

pub(crate) fn invalid() -> Refused {
    Refused {
        code: ErrorCode::InvalidArguments,
        message: "The arguments do not fit this command.".to_owned(),
    }
}

/// Test seam: armed once by the `join` test; fires when the joiner is
/// inside [`join`], before it blocks. Compiles to nothing outside tests
/// and never alters control flow. Follows the `pairing.rs` `Pause`
/// precedent: the test arms a hook that signals the code under test has
/// reached the waiting point. No outside seam observes the instant before
/// the block: without the signal the test cannot tell a join that waits
/// from an early return, and the weakened test would pass either way.
#[cfg(test)]
static JOIN_PAUSE: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

/// Test seam: armed by the archive race test; fires when `on_left`
/// reaches the recent-mutation mutex, before acquiring it. Homes route
/// each hook to its own test's `on_left`: every test home is a unique
/// temporary directory, so parallel tests never observe each other's
/// hooks. Compiles to nothing outside tests and never alters control
/// flow. No outside seam observes the instant before the acquisition:
/// without the signal the test cannot tell an `on_left` blocked on the
/// mutex from one that has not arrived, and the weakened test would pass
/// either way.
/// One armed hook for a home's `on_left`, routed by that home.
#[cfg(test)]
type RecentMutexHook = (PathBuf, Box<dyn FnOnce() + Send>);

#[cfg(test)]
static BEFORE_RECENT_MUTEX: Mutex<Vec<RecentMutexHook>> = Mutex::new(Vec::new());

/// Tests only: arms the `join` test's hook, firing when the joiner is
/// inside [`join`] before it blocks: no outside seam observes that instant.
#[cfg(test)]
pub(crate) fn pause_join_in_lock(hook: impl FnOnce() + Send + 'static) {
    *lock(&JOIN_PAUSE) = Some(Box::new(hook));
}

#[cfg(test)]
fn paused_join() {
    // Taken then run without the lock held, as `pairing.rs` does: a
    // blocking hook must not stop another thread arming the seam.
    let hook = lock(&JOIN_PAUSE).take();
    if let Some(hook) = hook {
        hook();
    }
}

/// Tests only: arms the archive race test's hook for `home`, firing
/// when that home's `on_left` reaches the recent-mutation mutex and
/// before it acquires it.
#[cfg(test)]
pub(crate) fn pause_before_recent_mutex(home: &Path, hook: impl FnOnce() + Send + 'static) {
    lock(&BEFORE_RECENT_MUTEX).push((home.to_path_buf(), Box::new(hook)));
}

#[cfg(test)]
fn fire_before_recent_mutex(home: &Path) {
    // Taken then run without the lock held: a blocking hook must not
    // stop another thread arming the seam.
    let mut hooks = lock(&BEFORE_RECENT_MUTEX);
    let mut armed: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    let mut kept: Vec<(PathBuf, Box<dyn FnOnce() + Send>)> = Vec::new();
    for (hook_home, hook) in hooks.drain(..) {
        if hook_home == home {
            armed.push(hook);
        } else {
            kept.push((hook_home, hook));
        }
    }
    *hooks = kept;
    drop(hooks);
    for hook in armed {
        hook();
    }
}

fn join(handle: JoinHandle<()>) {
    #[cfg(test)]
    paused_join();
    match handle.join() {
        Ok(()) | Err(_) => {}
    }
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
