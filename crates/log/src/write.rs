//! The writing side: one writer per session, which mints `seq`, appends
//! durable lines, fsyncs them in the order `docs/events.md`, "Writing", sets,
//! and fans every event out to watchers.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use contract::clock::{Clock, wall_ms};
use contract::diag::Op;
use contract::emit::Emit;
use contract::events::{Class, Event, EventKind};
use contract::tool::Bound;
use contract::{ActionId, Envelope, SCHEMA_VERSION, Seq, SessionId, TurnId};

use crate::offsets::Offsets;
use crate::read::{Queue, Watcher};
use crate::{ARTIFACTS, EVENTS, Error, LOCK, io_at, session_path};
use diag::{Diag, RateFold, Timer, timed};

/// One subscriber delivery fan-out: what a subscriber is offered for every
/// appended event. A plain callback, not a second `Queue`: an extension
/// watcher needs per-kind matching, the busy-bit ephemeral skip with
/// durable re-queue through the hub stream, and cursor-tracked drain, and
/// a fold needs to see each event before `append` returns — none of which a
/// draining reader provides.
type Subscriber = dyn Fn(&Event, &Envelope) + Send + Sync;

/// A session's log, open for writing. Only one exists per session at a time,
/// across every process: the lock on `session.lock` is held until it is
/// dropped. It is shared by whoever emits events, behind one lock
/// (`docs/architecture.md`, "The threads").
///
/// Besides the draining `Queue` watchers above, the log holds one
/// subscriber list: each live subscriber is offered
/// every appended event, durable and ephemeral, as `(&Event, &Envelope)`,
/// after the log lock is released, so the log lock is never held with the
/// hub or cursor locks.
///
/// A failed write or fsync stops it: every later append returns
/// [`Error::Poisoned`], and every watcher ends with it. Reopening the session
/// truncates whatever part of a line the failure left.
pub struct Log {
    inner: Mutex<Inner>,
    offsets: Arc<Offsets>,
    clock: Arc<dyn Clock>,
    /// The session directory, copied out of `inner` so [`Log::dir`] can lend it.
    dir: PathBuf,
    /// The diagnostic writer timing appends, installed once per process.
    diag: OnceLock<Arc<Diag>>,
    /// The rate fold over the events [`Log::open`] replayed. No append
    /// changes it: whoever wants the rate after that folds the events it
    /// is offered through [`Log::subscribe`].
    replayed_rate: RateFold,
    /// The `read` tool is off, so a cut notice does not name it.
    read_off: AtomicBool,
}

/// A subscription: dropping it unregisters the
/// subscriber, once an append prunes the dead entry. Holds the subscriber
/// alive until then, so an offer cannot outlive the session that
/// registered it only through a dead weak entry.
pub struct Subscription {
    #[allow(dead_code, reason = "held only for its drop, which unregisters")]
    held: Arc<Subscriber>,
}

struct Inner {
    session_id: SessionId,
    dir: PathBuf,
    events: File,
    /// Holds the session's lock for as long as it is open.
    _lock: Lock,
    /// The `seq` the next durable line gets.
    next: u64,
    /// Resident line-start checkpoints: at most CHECKPOINTS of them, byte-spaced; the absolute count is `next`.
    offsets: Arc<Offsets>,
    fsyncs: u64,
    watchers: Vec<Weak<Queue>>,
    /// The subscribers, weak-held and pruned on append:
    /// dropping the [`Subscription`] guard unregisters, once an append
    /// prunes the dead entry.
    subscribers: Vec<Weak<Subscriber>>,
    /// The newest line of each latest-wins kind. A subscriber reads it after
    /// registering, so a lagging connection cannot hide it.
    latest: BTreeMap<String, Envelope>,
    /// Why the log stopped, once a write or fsync failed.
    failed: Option<String>,
    /// Set by [`Log::end_watchers`]: nothing more is written, and a watcher
    /// registered afterwards starts closed.
    ended: bool,
    /// Set after `moved` or `rewound`, so a racing identity write cannot
    /// become the session's last line after either terminal event.
    terminal_written: bool,
}

impl Log {
    /// Creates the session directory `id` in `sessions` (see
    /// [`crate::sessions_dir`]; an absolute path), holding `events.jsonl`,
    /// `session.lock` and `artifacts/` and nothing else, and takes its lock.
    /// Refuses a session that already exists. `clock` stamps `ts` and spaces
    /// the retries that name a holder who has not yet written a pid.
    pub fn create(sessions: &Path, id: SessionId, clock: Arc<dyn Clock>) -> Result<Self, Error> {
        let dir = session_path(sessions, &id);
        let mut fsyncs = 0;
        // Each new directory's entry is fsynced in its parent, so a crash
        // cannot lose a directory that a later fsynced line lives in.
        let sessions_existed = sessions.exists();
        let missing: Vec<&Path> = sessions.ancestors().take_while(|d| !d.exists()).collect();
        for new in missing.iter().rev() {
            make_dir(new, true, &mut fsyncs)?;
        }
        if sessions_existed {
            make_dir(sessions, true, &mut fsyncs)?;
        }
        make_dir(&dir, false, &mut fsyncs)?;
        let artifacts = dir.join(ARTIFACTS);
        support::private_fs::create_private_dir(&artifacts).map_err(io_at(&artifacts))?;
        support::private_fs::ensure_owned_by_me(&artifacts).map_err(io_at(&artifacts))?;
        support::private_fs::normalize_private_dir(&artifacts).map_err(io_at(&artifacts))?;
        let lock = lock(&dir, &id, clock.as_ref(), &std::process::id().to_string())?;
        let path = dir.join(EVENTS);
        let events = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(io_at(&path))?;
        sync_dir(&dir, &mut fsyncs)?;
        let offsets = Offsets::new(path, Vec::new(), 0);
        let mut inner = Inner::new(id, dir, events, lock, 0, offsets);
        inner.fsyncs = fsyncs;
        Ok(Self::from_parts(inner, clock))
    }

    /// Opens the existing session `id` in `sessions` for writing, taking its
    /// lock. A torn tail left by a crash or a failed write is truncated
    /// first, and `seq` carries on from the last complete line. `clock` is
    /// the same one [`Log::create`] takes.
    pub fn open(sessions: &Path, id: SessionId, clock: Arc<dyn Clock>) -> Result<Self, Error> {
        Self::open_as(sessions, id, clock, &std::process::id().to_string())
    }

    /// Opens an existing session as the named lock holder. A keeper uses
    /// `keeper <pid>` so clients can distinguish it from a live session.
    pub fn open_as(
        sessions: &Path,
        id: SessionId,
        clock: Arc<dyn Clock>,
        holder: &str,
    ) -> Result<Self, Error> {
        let dir = session_path(sessions, &id);
        let path = dir.join(EVENTS);
        if !path.is_file() {
            return Err(Error::NotFound(dir));
        }
        let lock = lock(&dir, &id, clock.as_ref(), holder)?;
        Self::open_locked(dir, id, clock, lock)
    }

    /// Opens an existing session only for keeper crash takeover, waiting for
    /// its predecessor's lock only until `until`. `Runtime::apply` is the sole
    /// caller; ordinary `open_as` remains immediate. Callers must exit on
    /// `None` so the worker ends.
    pub fn open_as_takeover(
        sessions: &Path,
        id: SessionId,
        clock: Arc<dyn Clock>,
        holder: &str,
        until: Instant,
    ) -> Result<Option<Self>, Error> {
        let dir = session_path(sessions, &id);
        let path = dir.join(EVENTS);
        if !path.is_file() {
            return Err(Error::NotFound(dir));
        }
        let Some(file) = crate::scan::lock_file_until(&dir, clock.as_ref(), until)? else {
            return Ok(None);
        };
        write_lock_label(&file, &dir.join(crate::LOCK), holder)?;
        Self::open_locked(
            dir,
            id,
            clock,
            Lock(crate::scan::SessionLock { _file: file }),
        )
        .map(Some)
    }

    fn open_locked(
        dir: PathBuf,
        id: SessionId,
        clock: Arc<dyn Clock>,
        lock: Lock,
    ) -> Result<Self, Error> {
        let path = dir.join(EVENTS);
        let events = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)
            .map_err(io_at(&path))?;
        // One scan over the complete lines: the offset table, the
        // latest-wins kinds and the rate fold, and where a torn tail
        // begins. Each line's `kind` and `seq` are read first; only the
        // kinds a fold reads are fully parsed. A refusal names its line
        // and leaves the file as it was: nothing is truncated until the
        // scan ends.
        let mut latest = BTreeMap::new();
        let mut rate = RateFold::default();
        let mut next = 0;
        let offsets = Offsets::scan(&dir, u64::MAX, |bytes| {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| serde::de::Error::custom("line is not UTF-8"))?;
            let head: Head = serde_json::from_str(text)?;
            next = head
                .seq
                .checked_add(1)
                .ok_or_else(|| serde::de::Error::custom("seq leaves no next seq"))?;
            if folded(&head.kind) {
                let line = envelope(bytes)?;
                keep_latest(&mut latest, &line);
                rate.fold(&line);
            }
            Ok(())
        })?;
        let end = offsets.end();
        // A no-op unless the tail is torn.
        events.set_len(end).map_err(io_at(&path))?;
        let mut inner = Inner::new(id, dir, events, lock, next, offsets);
        inner.latest = latest;
        let mut log = Self::from_parts(inner, clock);
        log.replayed_rate = rate;
        Ok(log)
    }

    /// Emits `event` about `turn_id` and `action_id`, where they apply, and
    /// returns its line. A durable event gets the next `seq` and is appended
    /// to the log, fsynced when "Writing" says; an ephemeral one only goes to
    /// watchers. Either way every watcher receives it.
    pub fn append(
        &self,
        event: &Event,
        turn_id: Option<TurnId>,
        action_id: Option<ActionId>,
    ) -> Result<Envelope, Error> {
        // Declared before the lock: reverse-declaration drop order drops
        // the guard first and the timers after, on every return path,
        // so no diagnostic write happens under the session lock.
        let mut spans = Spans::default();
        let installed = self.diag.get().map(Arc::as_ref);
        let mut inner = self.lock();
        if let Some(cause) = &inner.failed {
            return Err(Error::Poisoned {
                session: inner.session_id.as_str().to_owned(),
                cause: cause.clone(),
            });
        }
        if inner.ended {
            return Err(Error::Ended {
                session: inner.session_id.as_str().to_owned(),
            });
        }
        // debt: join or cancel the identity write before writing moved/rewound, then remove this refusal
        if inner.terminal_written && matches!(event, Event::WorkspaceIdentified(_)) {
            return Err(Error::Ended {
                session: inner.session_id.as_str().to_owned(),
            });
        }
        let sync = fsyncs(event, action_id.is_some());
        let mut line = Envelope {
            kind: EventKind::from_name(event.kind()),
            session_id: inner.session_id.clone(),
            ts: wall_ms(self.clock.wall()),
            schema_version: SCHEMA_VERSION,
            turn_id,
            action_id,
            seq: None,
            payload: event.payload()?,
        };
        match event.class() {
            Class::Durable => {
                line.seq = Some(Seq(inner.next));
                let mut bytes = serde_json::to_vec(&line)?;
                bytes.push(b'\n');
                // `moved` is the last line: the job-ending records before
                // it are made durable before it is written, so no crash
                // leaves a `moved` line without its ends. A barrier
                // failure writes nothing: the log stops as after a failed
                // write, and the child never starts from an unpublished
                // move.
                if matches!(event, Event::Moved(_))
                    && let Err(e) = inner.sync_file(installed, &mut spans)
                {
                    inner.stop(&e);
                    return Err(e);
                }
                if let Err(e) = inner.write(&bytes, sync, installed, &mut spans) {
                    inner.stop(&e);
                    return Err(e);
                }
                if matches!(event, Event::Moved(_) | Event::Rewound(_)) {
                    inner.terminal_written = true;
                }
            }
            Class::Ephemeral => {}
        }
        keep_latest(&mut inner.latest, &line);
        inner.watchers.retain(|w| match w.upgrade() {
            Some(queue) => {
                queue.push(&line);
                true
            }
            None => false,
        });
        // The subscribers, collected under the log lock
        // and pruned with it, then offered after the lock is released: a
        // subscriber takes the hub and cursor locks, which must never meet
        // the log lock.
        let mut subscribers = Vec::new();
        inner.subscribers.retain(|s| match s.upgrade() {
            Some(sub) => {
                subscribers.push(sub);
                true
            }
            None => false,
        });
        drop(inner);
        for subscriber in &subscribers {
            subscriber(event, &line);
        }
        Ok(line)
    }

    /// The newest line of a latest-wins kind (`session_status`,
    /// `extensions_loaded`, `steering_queue` or `clients`), recorded as it
    /// was appended. Nothing for any
    /// other kind except `repository_code_offered`, which holds the pending
    /// offer until its matching resolution or any `preamble_built`. Nothing
    /// before that kind has been written. A
    /// subscriber registers its watcher first and then reads this, so a line
    /// written in between is queued and may also be here; the latest wins.
    pub fn latest(&self, kind: &str) -> Option<Envelope> {
        self.lock().latest.get(kind).cloned()
    }

    /// The bytes-to-tokens rate fold over the events [`Log::open`] replayed;
    /// empty for a log [`Log::create`] made. No append changes it: a caller
    /// that wants the rate to follow later events seeds its own fold from
    /// this one and folds what [`Log::subscribe`] offers it.
    pub fn replayed_rate(&self) -> RateFold {
        self.replayed_rate.clone()
    }

    /// How many durable lines the log holds: the `seq` the next one gets.
    pub fn count(&self) -> u64 {
        self.offsets.count()
    }

    /// The durable lines whose `seq` is `from..from + max`, in order, fewer
    /// when the log ends first, none when `from` is past the last line.
    /// Reads and parses only those lines (`docs/events.md`, "Resume"): a
    /// line outside the window that does not parse is never seen.
    pub fn range(&self, from: u64, max: usize) -> Result<Vec<Envelope>, Error> {
        self.offsets.range(from, max)
    }

    /// A watcher that receives every event appended from now on. On a log
    /// stopped by a failed write, one that returns the failure at once.
    pub fn watch(&self) -> Watcher {
        let armed = self.arm(false, |_, _| {});
        Watcher::new(armed.queue, armed.offsets, armed.next)
    }

    /// Registers a subscriber: every event appended
    /// from now on — durable and ephemeral, from every source — is offered
    /// to it as `(&Event, &Envelope)` after the log lock is released.
    /// Dropping the returned guard unregisters, once an append prunes the
    /// dead entry.
    pub fn subscribe(&self, subscriber: Arc<Subscriber>) -> Subscription {
        self.lock().subscribers.push(Arc::downgrade(&subscriber));
        Subscription { held: subscriber }
    }

    /// A watcher that receives every durable line from `seq` 0, then
    /// everything written after it was registered. The queue is registered
    /// before the log is read, so a line written between the two is queued
    /// and also read; [`Watcher`] returns it once. A first page that does
    /// not parse keeps every line before the failure: the watcher returns
    /// them, then the failure once, then nothing; later pages are read as
    /// the watcher reaches them.
    pub fn watch_all(&self) -> Watcher {
        let armed = self.arm(true, |_, _| {});
        self.finish(armed)
    }

    /// A watcher like [`Log::watch_all`], with the kept ephemeral lines
    /// seeded first: the kept `session_status`, `steering_queue` and
    /// `extension_ui` lines, in that order with `extension_ui` by key. The
    /// watcher is registered and its seed queued under the one log lock
    /// that `append` takes, so no later line can be queued before an older
    /// snapshot.
    pub fn watch_all_seeded(&self) -> Watcher {
        let armed = self.arm(true, |inner, queue| {
            for line in inner.kept_seed() {
                queue.push_kept(line);
            }
        });
        self.finish(armed)
    }

    /// Registers a queue and runs `seed` under the one log lock that
    /// `append` takes, after the queue is registered (and after `fail` on
    /// a stopped log), so no later line can be queued before an older
    /// snapshot. `from_start` is [`Log::watch_all`]: the watcher begins at
    /// `seq` 0. [`Log::watch`] begins at the next line.
    fn arm(&self, from_start: bool, seed: impl FnOnce(&Inner, &Queue)) -> Armed {
        let mut inner = self.lock();
        let queue = Arc::new(Queue::default());
        if let Some(cause) = &inner.failed {
            queue.fail(inner.session_id.as_str(), cause);
        }
        if inner.ended {
            queue.close();
        }
        // Forget watchers already dropped, so attaching and leaving while
        // idle keeps nothing.
        inner.watchers.retain(|w| w.strong_count() > 0);
        inner.watchers.push(Arc::downgrade(&queue));
        seed(&inner, &queue);
        Armed {
            queue,
            offsets: Arc::clone(&inner.offsets),
            next: if from_start { 0 } else { inner.next },
        }
    }

    /// Reads the log's first page into the watcher `armed` registered. The
    /// table's line count is taken first and bounds every backlog page, so
    /// a line appended after it arrives through the watcher's queue, behind
    /// the kept lines already in it, and is deduplicated by `seq` when a
    /// page also holds it.
    fn finish(&self, armed: Armed) -> Watcher {
        let end = armed.offsets.count();
        let first = armed.offsets.page(0, end);
        Watcher::starting(armed.queue, armed.offsets, first, end)
    }

    /// Sets whether the `read` tool is off, which [`Log::cut_notice`]
    /// follows (`docs/tools.md`, "Which tools the model sees"). The loop
    /// sets it from its preamble.
    pub fn set_read_off(&self, off: bool) {
        self.read_off.store(off, Ordering::Release);
    }

    /// Whether [`Log::set_read_off`] last said `read` is off.
    pub fn read_off(&self) -> bool {
        self.read_off.load(Ordering::Acquire)
    }

    /// [`cut_notice`] for this session's `read` setting.
    pub fn cut_notice(&self, removed: u64, saved: Result<&Path, &str>) -> String {
        cut_notice(removed, saved, self.read_off())
    }

    /// `full` cut to `bound`, with a notice of how many bytes were cut and
    /// where the whole text is, and the artifact's path relative to the
    /// session directory. `name` is the artifact's file name. Doors cuts a
    /// driver `shell` the same way the loop cuts a tool call, and doors
    /// cannot depend on the loop (`docs/architecture.md`, "The call rules").
    pub fn cut_output(&self, full: &str, bound: Bound, name: &str) -> (String, Option<String>) {
        let (head, tail) = Self::cut_points(full, bound);
        let removed = tail.saturating_sub(head);
        let removed = u64::try_from(removed).unwrap_or(u64::MAX);
        let (notice, artifact) = match self.write_artifact(name, full.as_bytes()) {
            Ok((relative, path)) => (self.cut_notice(removed, Ok(&path)), Some(relative)),
            Err(e) => (self.cut_notice(removed, Err(&e.to_string())), None),
        };
        let kept = cut_joined(
            full.get(..head).unwrap_or_default(),
            &notice,
            full.get(tail..).unwrap_or_default(),
        );
        (kept, artifact)
    }

    /// The exclusive head end and inclusive tail start of a UTF-8-safe cut.
    pub fn cut_points(full: &str, bound: Bound) -> (usize, usize) {
        let head = full.floor_char_boundary(bound.start);
        let tail = full.ceil_char_boundary(full.len().saturating_sub(bound.end).max(head));
        (head, tail)
    }

    /// Replaces the file at absolute `path` with `bytes`, which must name
    /// exactly one file directly under this log's `artifacts/`. A path
    /// anywhere else inside the session directory — a nested artifact
    /// path, a traversal, or a session file — is [`Error::Io`] naming the
    /// supplied path, so the caller never falls back to writing it
    /// directly. A name that is not one plain file name is refused.
    pub fn replace_artifact_at(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        let name = self.direct_child(path)?;
        self.write_artifact(&name, bytes).map(|_| ())
    }

    /// Removes the file at absolute `path`, which must name exactly one
    /// file directly under this log's `artifacts/`. A path anywhere else
    /// inside the session directory is [`Error::Io`] naming the supplied
    /// path, so the caller never falls back to removing it directly.
    pub fn remove_artifact_at(&self, path: &Path) -> Result<(), Error> {
        let _name = self.direct_child(path)?;
        fs::remove_file(path).map_err(io_at(path))
    }

    /// The file name when absolute `path` names exactly one file directly
    /// under this log's `artifacts/`: [`Error::Io`] naming `path`
    /// otherwise.
    fn direct_child(&self, path: &Path) -> Result<String, Error> {
        let name = path
            .strip_prefix(&self.dir)
            .ok()
            .and_then(crate::artifact::direct_artifact_name);
        name.ok_or_else(|| {
            io_at(path)(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not one file directly under the session's `artifacts/`",
            ))
        })
    }

    /// Writes `bytes` to the file `name` in the session's `artifacts/`,
    /// replacing any file of that name, and returns its path relative to the
    /// session directory (`docs/events.md`, "The session directory") and its absolute
    /// path. A name that is not one plain file name is refused.
    pub fn write_artifact(&self, name: &str, bytes: &[u8]) -> Result<(String, PathBuf), Error> {
        let dir = self.lock().dir.join(ARTIFACTS);
        let path = dir.join(name);
        if Path::new(name).file_name() != Some(name.as_ref()) {
            return Err(io_at(&path)(io::Error::new(
                io::ErrorKind::InvalidInput,
                "an artifact's name is one plain file name",
            )));
        }
        support::private_fs::write_private_file(&path, bytes).map_err(io_at(&path))?;
        Ok((format!("{ARTIFACTS}/{name}"), path))
    }

    /// The session directory: what an `image` part's path is relative to
    /// (`docs/events.md`, "The session directory").
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How many fsyncs this log has made, counted where they are made
    /// (`docs/performance.md`, "Measuring").
    pub fn fsyncs(&self) -> u64 {
        self.lock().fsyncs
    }

    /// The clock this log was built with, stamping `ts` (`docs/tools.md`,
    /// "Progress"): the loop paces a running call's `tool_call_delta`
    /// lines on it.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        support::lock(&self.inner)
    }
}

impl Log {
    fn from_parts(inner: Inner, clock: Arc<dyn Clock>) -> Self {
        Self {
            read_off: AtomicBool::new(false),
            dir: inner.dir.clone(),
            offsets: Arc::clone(&inner.offsets),
            inner: Mutex::new(inner),
            clock,
            diag: OnceLock::new(),
            replayed_rate: RateFold::default(),
        }
    }

    /// Installs the diagnostic writer timing writes as `log.append` and
    /// `log.fsync`. The first install wins. Both production callers gate
    /// on the existing debug check, so at info the cell stays empty and
    /// an append costs one `OnceLock::get`.
    pub fn install_timing(&self, diag: Arc<crate::diag::Diag>) {
        // A second install is ignored: the first wins.
        self.diag.get_or_init(|| diag);
    }
}

impl Emit for Log {
    fn emit(&self, event: &Event) {
        if event.class() != Class::Ephemeral {
            return;
        }
        // A poisoned log has already stopped. The line is ephemeral, so
        // dropping it loses nothing the log was keeping.
        match self.append(event, None, None) {
            Ok(_) | Err(_) => {}
        }
    }
}

/// A cut's notice: how many bytes were cut and where the whole text is.
/// `Ok(path)` is the saved file's path, shown as given; `Err(message)`
/// is why it could not be saved. With `read_off`, the model is not told to
/// call `read`.
pub fn cut_notice(removed: u64, saved: Result<&Path, &str>, read_off: bool) -> String {
    match saved {
        Ok(path) => {
            let read = if read_off {
                ""
            } else {
                "; read it with `read`"
            };
            format!(
                "[{removed} bytes cut. The full output is in {}{read}.]",
                path.display()
            )
        }
        Err(message) => {
            format!("[{removed} bytes cut. The full output could not be saved: {message}.]")
        }
    }
}

/// `head`, the cut `notice` and `tail` joined: the notice sits between
/// the ends, and an empty tail adds no trailing newline.
pub fn cut_joined(head: &str, notice: &str, tail: &str) -> String {
    let mut kept = head.to_owned();
    kept.push('\n');
    kept.push_str(notice);
    if !tail.is_empty() {
        kept.push('\n');
        kept.push_str(tail);
    }
    kept
}

/// A queue registered on a log, before [`Log::watch_all`] reads the file.
struct Armed {
    queue: Arc<Queue>,
    offsets: Arc<Offsets>,
    next: u64,
}

impl Log {
    /// Ends every watcher's stream and writes nothing more: each watcher
    /// returns the lines already queued, then `None`, a watcher registered
    /// afterwards starts ended, and every later append returns
    /// [`Error::Ended`]. The session lock stays held. Idempotent. A
    /// process that keeps its `Arc<Log>` until it exits calls this when its
    /// session ends, since only dropping the log would close the queues.
    pub fn end_watchers(&self) {
        let mut inner = self.lock();
        inner.ended = true;
        for queue in inner.watchers.iter().filter_map(Weak::upgrade) {
            queue.close();
        }
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        self.end_watchers();
    }
}

/// One append's pending timers: stamped at each I/O call's completion
/// under the session lock, emitted when dropped after the lock is
/// released. Field order is emission order: the write, then the sync.
#[derive(Default)]
struct Spans {
    append: Option<Timer>,
    fsync: Option<Timer>,
}

impl Inner {
    fn new(
        session_id: SessionId,
        dir: PathBuf,
        events: File,
        lock: Lock,
        next: u64,
        offsets: Offsets,
    ) -> Self {
        Self {
            session_id,
            dir,
            events,
            _lock: lock,
            next,
            offsets: Arc::new(offsets),
            fsyncs: 0,
            watchers: Vec::new(),
            subscribers: Vec::new(),
            latest: BTreeMap::new(),
            failed: None,
            ended: false,
            terminal_written: false,
        }
    }

    /// Appends one line in one write, and fsyncs it when `sync` says. A write
    /// that stops short is a failure, not retried: the part written is
    /// already a torn tail, which reopening truncates. Each timer starts
    /// immediately before its I/O call and is stamped as soon as that call
    /// returns, while the lock is held; the holder emits them after the
    /// lock is released. No diagnostic write happens under this lock.
    fn write(
        &mut self,
        bytes: &[u8],
        sync: bool,
        diag: Option<&Diag>,
        spans: &mut Spans,
    ) -> Result<(), Error> {
        let path = self.dir.join(EVENTS);
        spans.append = diag.and_then(|diag| timed(diag, Op::LogAppend, None, None));
        let written = self.events.write(bytes);
        if let Some(timer) = spans.append.as_mut() {
            timer.stop();
        }
        let written = written.map_err(io_at(&path))?;
        if written < bytes.len() {
            let short = format!("wrote {written} of {} bytes", bytes.len());
            return Err(io_at(&path)(io::Error::new(
                io::ErrorKind::WriteZero,
                short,
            )));
        }
        self.next += 1;
        self.offsets
            .push(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        if sync {
            self.sync_file(diag, spans)?;
        }
        Ok(())
    }

    /// Fsyncs the events file, counting the fsync and running the test
    /// sync hooks: the pause point stays outside the fsync scope, and a
    /// hook failure replaces the sync result.
    fn sync_file(&mut self, diag: Option<&Diag>, spans: &mut Spans) -> Result<(), Error> {
        let path = self.dir.join(EVENTS);
        #[cfg(test)]
        BEFORE_SYNC.with(|cell| {
            if let Some(hook) = cell.borrow().as_ref() {
                hook();
            }
        });
        // The pause point above stays outside the fsync scope.
        spans.fsync = diag.and_then(|diag| timed(diag, Op::LogFsync, None, None));
        self.fsyncs += 1;
        let synced = self.events.sync_data().map_err(io_at(&path));
        #[cfg(test)]
        let synced = AFTER_SYNC.with(|cell| {
            let replacement = cell.borrow().as_ref().and_then(|hook| hook());
            match replacement {
                Some(error) => Err(io_at(&path)(error)),
                None => synced,
            }
        });
        if let Some(timer) = spans.fsync.as_mut() {
            timer.stop();
        }
        synced
    }

    /// Stops the log after `error`, and ends every watcher with it.
    fn stop(&mut self, error: &Error) {
        let cause = error.to_string();
        for queue in self.watchers.drain(..).filter_map(|w| w.upgrade()) {
            queue.fail(self.session_id.as_str(), &cause);
        }
        self.failed = Some(cause);
    }

    /// The kept ephemeral lines, seeded first on a full subscriber: the
    /// kept `session_status`, then `steering_queue`, then every
    /// `extension_ui:` key in `BTreeMap` order (already sorted, so no
    /// explicit sort).
    fn kept_seed(&self) -> impl Iterator<Item = &Envelope> {
        let status = self.latest.get("session_status");
        let steering = self.latest.get("steering_queue");
        let ui = self
            .latest
            .iter()
            .filter(|(key, _)| key.starts_with("extension_ui:"))
            .map(|(_, line)| line);
        status.into_iter().chain(steering).chain(ui)
    }
}

/// The two fields `Log::open` reads from every line: what decides
/// whether the line is fully parsed. Every other field is skipped, but
/// its JSON syntax is still checked. `kind` parses once through the
/// typed vocabulary, borrowing the line's bytes and allocating only
/// for an escaped kind or an unrecognized name; `seq` is required.
#[derive(serde::Deserialize)]
struct Head {
    #[serde(deserialize_with = "crate::escalations::kind_field")]
    kind: contract::events::EventKind,
    seq: u64,
}

/// Whether `keep_latest` keeps a line of this kind: the latest-wins kinds.
/// `Log::open` fully parses these, the pending-offer pair, and the kinds
/// the rate fold reads.
fn latest_wins(kind: &contract::events::EventKind) -> bool {
    matches!(
        kind,
        contract::events::EventKind::SessionStatus
            | contract::events::EventKind::ExtensionsLoaded
            | contract::events::EventKind::SteeringQueue
            | contract::events::EventKind::Clients
            | contract::events::EventKind::ExtensionUi
    )
}

/// Whether `Log::open` fully parses a line of this kind: the kinds a fold
/// reads. An unfamiliar kind parses to its retained variant and is never
/// folded, so it skips the full parse exactly as an unfolded kind does.
fn folded(kind: &contract::events::EventKind) -> bool {
    latest_wins(kind) || offer_kind(kind) || RateFold::reads(kind.name())
}

/// The event kinds that maintain the pending repository offer.
fn offer_kind(kind: &contract::events::EventKind) -> bool {
    matches!(
        kind,
        contract::events::EventKind::RepositoryCodeOffered
            | contract::events::EventKind::RepositoryCodeResolved
    )
}

/// Fully parses one line open folds. The one full-parse helper on the open
/// path, so the counted-work test counts through it.
fn envelope(bytes: &[u8]) -> Result<Envelope, serde_json::Error> {
    #[cfg(test)]
    FULL_PARSES.with(|count| count.set(count.get().saturating_add(1)));
    serde_json::from_slice(bytes)
}

// Counts the full parses on the open path, on the calling thread: the full
// parse happens inside `Log::open` and its result is folded and dropped
// there, so nothing a caller sees tells a full parse from a kind-and-seq
// read. Test-only; non-test builds never call it.
#[cfg(test)]
thread_local! {
    static FULL_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many full parses the open path has made on the calling thread
/// (`docs/testing.md`, "What a test asserts"). The counted-work test
/// reads it before and after `Log::open`.
#[cfg(test)]
pub(crate) fn full_parses() -> usize {
    FULL_PARSES.with(|count| count.get())
}

/// Keeps `line` in `latest` when its kind is one whose latest wins
/// (`session_status`, `extensions_loaded`, `steering_queue`, `clients`, and
/// `extension_ui`). `extension_ui` is kept per extension and per widget id:
/// one key for the status line and one per widget; a clearing line (`status`
/// `""`, or empty `lines`) removes its key.
fn keep_latest(latest: &mut BTreeMap<String, Envelope>, line: &Envelope) {
    if offer_kind(&line.kind()) {
        match contract::events::Event::from_envelope(line) {
            Ok(Some(contract::events::Event::RepositoryCodeOffered(_))) => {
                latest.insert(line.kind.name().to_owned(), line.clone());
            }
            Ok(Some(contract::events::Event::RepositoryCodeResolved(resolved))) => {
                if let Some(pending) = latest.get("repository_code_offered")
                    && let Ok(Some(contract::events::Event::RepositoryCodeOffered(offered))) =
                        contract::events::Event::from_envelope(pending)
                    && offered.request_id == resolved.request_id
                {
                    latest.remove("repository_code_offered");
                }
            }
            _ => {}
        }
    } else if line.kind() == contract::events::EventKind::PreambleBuilt {
        latest.remove("repository_code_offered");
    }
    if latest_wins(&line.kind()) && line.kind() != contract::events::EventKind::ExtensionUi {
        latest.insert(line.kind.name().to_owned(), line.clone());
        return;
    }
    if line.kind() == contract::events::EventKind::ExtensionUi {
        let ui: Result<contract::events::ExtensionUi, _> =
            serde_json::from_value(serde_json::Value::Object(line.payload.clone()));
        let Ok(ui) = ui else { return };
        match &ui.ui {
            contract::events::Ui::Status { status } => {
                let key = format!("extension_ui:{}:status", ui.extension);
                if status.is_empty() {
                    latest.remove(&key);
                } else {
                    latest.insert(key, line.clone());
                }
            }
            contract::events::Ui::Widget { widget, lines } => {
                let key = format!("extension_ui:{}:widget:{}", ui.extension, widget);
                if lines.is_empty() {
                    latest.remove(&key);
                } else {
                    latest.insert(key, line.clone());
                }
            }
        }
    }
}

/// Makes the directory `dir`, private to the person (`docs/state.md`), and
/// fsyncs its entry in its parent. `exists_ok` lets another process have
/// made it first.
fn make_dir(dir: &Path, exists_ok: bool, fsyncs: &mut u64) -> Result<(), Error> {
    if exists_ok {
        support::private_fs::create_private_dir(dir).map_err(io_at(dir))?;
    } else {
        DirBuilder::new()
            .recursive(false)
            .mode(0o700)
            .create(dir)
            .map_err(io_at(dir))?;
    }
    support::private_fs::ensure_owned_by_me(dir).map_err(io_at(dir))?;
    support::private_fs::normalize_private_dir(dir).map_err(io_at(dir))?;
    sync_dir(dir.parent().unwrap_or(dir), fsyncs)
}

/// Makes the entries in the directory `dir` durable, counting the fsync.
fn sync_dir(dir: &Path, fsyncs: &mut u64) -> Result<(), Error> {
    *fsyncs += 1;
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(io_at(dir))
}

/// Whether appending `event` ends with an fsync. `docs/events.md`,
/// "Writing": "Fsync the record of a side effect after it happens and before
/// causing the next one", except `assistant_message_started`,
/// `tool_call_started` and `shell_command_started`, fsynced before their
/// effect. A side effect costs money or touches the world: a model call, a
/// tool call, or a process run outside one. Every other durable line is made
/// durable by the next fsync.
/// Every kind is listed, so a new one does not compile until it is placed.
fn fsyncs(event: &Event, in_action: bool) -> bool {
    match event {
        // Before the model request is sent, before the tool runs, and
        // before the person's command starts.
        Event::AssistantMessageStarted(_)
        | Event::ToolCallStarted(_)
        | Event::ShellCommandStarted(_) => true,
        // A model call and a tool call, once they have happened; a command
        // the person ran, and a program an extension ran.
        Event::AssistantMessageCompleted(_)
        | Event::ToolCallCompleted(_)
        | Event::ShellCommand(_)
        // An added folder is fsynced before its ack, so a later call
        // judges against it.
        | Event::DirectoryAdded(_)
        | Event::ExtensionExec(_) => true,
        // A reviewer's or an extension's model call belongs to no action, and
        // no other line records it. The conversation's own call is recorded
        // by `assistant_message_completed`.
        Event::UsageRecorded(_) => !in_action,
        // `moved` is the last line the process writes, and the hub starts
        // the child from it: the write is fsynced before publication, so no
        // crash leaves a published move without its line.
        Event::Moved(_) => true,
        // A job and a delegate start inside a tool call, whose two fsyncs
        // bracket the start, and their news reaches the model at a step
        // boundary, ahead of a model request's fsync. The rest record no
        // effect.
        Event::FiberStarted(_)
        | Event::FiberExited(_)
        | Event::Archived(_)
        | Event::SessionStarted(_)
        | Event::ReviewerDisabled(_)
        | Event::WorkspaceIdentified(_)
        | Event::Rewound(_)
        | Event::TurnStarted(_)
        | Event::StepStarted(_)
        | Event::TurnCompleted(_)
        | Event::SteeringApplied(_)
        | Event::SessionNamed(_)
        | Event::ContextAdded(_)
        | Event::ReasoningStarted(_)
        | Event::ReasoningCompleted(_)
        | Event::TextCompleted(_)
        | Event::ToolCallRequested(_)
        | Event::PermissionRequested(_)
        | Event::PermissionResolved(_)
        | Event::InteractionRequested(_)
        | Event::InteractionResolved(_)
        | Event::RepositoryCodeOffered(_)
        | Event::RepositoryCodeResolved(_)
        | Event::QuotaNoticed(_)
        | Event::QuotaRearmed(_)
        | Event::PreambleBuilt(_)
        | Event::ModelChanged(_)
        | Event::OpeningMessage(_)
        | Event::InstructionFile(_)
        | Event::DateChanged(_)
        | Event::SkillsChanged(_)
        | Event::SkillsResent(_)
        | Event::CompactionStarted(_)
        | Event::CompactionCompleted(_)
        | Event::ContextNudged(_)
        | Event::ReviewerKept(_)
        | Event::McpServerFailed(_)
        | Event::McpServerReady(_)
        | Event::Reloaded(_)
        | Event::ExtensionsLoaded(_)
        | Event::ExtensionStateSet(_)
        | Event::ExtensionStateUnset(_)
        | Event::JobStarted(_)
        | Event::DelegateStarted(_)
        | Event::JobLine(_)
        | Event::DelegateFinished(_)
        | Event::JobCompleted(_)
        | Event::JobsPendingNotified(_)
        | Event::KeeperStarted(_)
        | Event::KeeperBound(_) => false,
        // Ephemeral: never written.
        Event::SteeringQueue(_)
        | Event::Clients(_)
        | Event::SessionStatus(_)
        | Event::AssistantMessageDelta(_)
        | Event::ToolCallArgumentsDelta(_)
        | Event::ReasoningDelta(_)
        | Event::ToolCallDelta(_)
        | Event::ShellCommandDelta(_)
        | Event::RetryScheduled(_)
        | Event::Notice(_)
        | Event::ExtensionUi(_)
        | Event::ExtensionMessage(_)
        | Event::ExtensionLog(_)
        | Event::ExtensionHello(_)
        | Event::ExtensionRequest(_)
        | Event::JobDelta(_)
        | Event::CommandAccepted(_)
        | Event::CommandRejected(_) => false,
    }
}

/// The session's lock, held while the file is open. Letting go clears the
/// holder's pid, so a later refusal never names a process that let go.
struct Lock(crate::scan::SessionLock);

// Pause point between publishing a line's offset and fsyncing it
// (`docs/testing.md`, "Waits and timeouts"): the reader-during-fsync test
// installs a hook to hold the appender there, so the race between the
// offset being visible and the fsync happens on every run instead of being
// waited for. Test-only; non-test builds never call it.
#[cfg(test)]
thread_local! {
    static BEFORE_SYNC: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        std::cell::RefCell::new(None);
}

/// Installs the pause-point hook run after a line's offset is published and
/// before its fsync (`docs/testing.md`, "Waits and timeouts"), on the
/// current thread. The reader-during-fsync test uses it to hold the appender
/// with the line visible, so the race happens on every run.
#[cfg(test)]
pub(crate) fn before_sync(hook: impl Fn() + 'static) {
    BEFORE_SYNC.with(|cell| *cell.borrow_mut() = Some(Box::new(hook)));
}

// Failure and emission hooks beside `BEFORE_SYNC`, following its pattern.
// Test-only; non-test builds never call them.
#[cfg(test)]
type SyncHook = Box<dyn Fn() -> Option<io::Error>>;
#[cfg(test)]
thread_local! {
    static AFTER_SYNC: std::cell::RefCell<Option<SyncHook>> = std::cell::RefCell::new(None);
    static BEFORE_EMIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// Installs the hook run after `sync_data` returns and before the fsync
/// timer stops, on the current thread. `Some` replaces the sync result
/// with a failure. It stays installed, like `BEFORE_SYNC`.
#[cfg(test)]
pub(crate) fn after_sync(hook: impl Fn() -> Option<io::Error> + 'static) {
    AFTER_SYNC.with(|cell| *cell.borrow_mut() = Some(Box::new(hook)));
}

/// Installs the hook run when one append's timers are emitted, after the
/// session lock is released, on the current thread. One-shot: the drop
/// takes it out before running it, so a nested or poisoned append made
/// inside the hook finds no hook and cannot recurse.
#[cfg(test)]
pub(crate) fn before_emit(hook: impl FnOnce() + 'static) {
    BEFORE_EMIT.with(|cell| *cell.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
impl Drop for Spans {
    fn drop(&mut self) {
        let hook = BEFORE_EMIT.with(|cell| cell.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }
}

impl Log {
    /// Whether the session lock is held: true exactly when `try_lock`
    /// reports `WouldBlock`. Test-only.
    #[cfg(test)]
    pub(crate) fn held(&self) -> bool {
        matches!(
            self.inner.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    /// Replaces the event file with a read-only handle on it, so the next
    /// write fails for real. Test-only.
    #[cfg(any(test, feature = "fault-hooks"))]
    #[allow(
        clippy::expect_used,
        reason = "test-only fault hook; a failure is the test's"
    )]
    pub fn break_writes(&self) {
        let mut inner = self.lock();
        let path = inner.dir.join(EVENTS);
        inner.events = OpenOptions::new()
            .read(true)
            .open(&path)
            .expect("reopening events.jsonl read-only");
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Clear the label while the inner session lock is still held.
        self.0._file.set_len(0).unwrap_or(());
    }
}

fn write_lock_label(file: &File, path: &Path, label: &str) -> Result<(), Error> {
    file.set_len(0).map_err(io_at(path))?;
    let mut file = file;
    file.write_all(format!("{label}\n").as_bytes())
        .map_err(io_at(path))
}

/// Takes the session's lock and writes the holder's label into it, or names
/// who holds it.
fn lock(dir: &Path, id: &SessionId, clock: &dyn Clock, label: &str) -> Result<Lock, Error> {
    let path = dir.join(LOCK);
    match crate::scan::try_lock_file(dir)? {
        Some(file) => {
            write_lock_label(&file, &path, label)?;
            Ok(Lock(crate::scan::SessionLock { _file: file }))
        }
        None => Err(Error::Held {
            session: id.as_str().to_owned(),
            holder: holder(&path, clock),
        }),
    }
}

/// Reads the holder's label without taking the lock. Stale text remains a
/// label; a new writer relabels before binding the session socket. Missing,
/// empty and unreadable files return no label, including during a relabel.
pub fn lock_label(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join(LOCK)).ok()?;
    let label = text.trim();
    (!label.is_empty()).then(|| label.to_owned())
}

// debt: a holder that crashed leaves its pid, and a new holder that has
// not yet replaced it is misnamed for those microseconds; a liveness check on
// the pid if that ever matters.
/// Names the holder of the lock at `path`. A holder writes its pid just
/// after taking the lock, so the file may still be empty; it is read again
/// for up to 50 ms before giving up.
fn holder(path: &Path, clock: &dyn Clock) -> String {
    for _ in 0..50 {
        let pid = fs::read_to_string(path).unwrap_or_default();
        if !pid.trim().is_empty() {
            return format!("process {}", pid.trim());
        }
        clock.sleep(Duration::from_millis(1));
    }
    "a process whose pid is not yet recorded".to_owned()
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "write_timing_tests.rs"]
mod timing_tests;
