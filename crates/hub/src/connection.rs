//! One client connection: `hub_hello` first, hub-command dispatch for
//! `start`, `fork`, `status`, `prompt_history`, `feed`, `dismiss`, `recent`,
//! `sessions`, `delete`, `directories`, `read_file`, `pairing_code`, `devices`
//! and `revoke`, the machine's `configure`, `read_config`, `write_config`,
//! `read_workspace_file`, `write_workspace_file`,
//! `search_files`, `device_login`, `device_login_result` and `device_login_cancel`,
//! and the relay to session sockets. Every connection also hears
//! `attention` and `device_changed` (`crate::attention`) after its hello.
//!
//! A command with a `session_id` is for that session: the relay passes it
//! to the session's socket (`crate::relay`). A command without one is for
//! the hub. Every connection
//! opens with `hub_hello`, before any acknowledgement.

use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use contract::clock::{Clock, Wake, wall_ms};
use contract::commands::SentPart;
use contract::diag::DebugLog;
use contract::events::CommandResult;
use contract::events::VariablesSource;
use contract::{CommandId, ErrorCode, HubEventKind, HubLine, SCHEMA_VERSION, SessionId};
use log::diag::Severity;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::Starter;
use crate::feed::{Feed, answer, on_feed};
use crate::first::{FIRST_PROMPT_WAIT, First};
use crate::relay::Relays;
use crate::start::{self, Outcome};
use crate::tick::Tick;

/// One recorded child's start guard and whether its single old-exit
/// retry is already claimed. The guard serializes starts of that child;
/// the flag makes the relay-end `follow` and the feed's `on_rewound`
/// paths attempt at most one retry between them, even when that attempt
/// fails. The move-time `reach` never consults the flag.
pub(crate) struct StartSlot {
    pub(crate) guard: Arc<Mutex<()>>,
    retry_claimed: bool,
}

impl StartSlot {
    pub(crate) fn new() -> Self {
        Self {
            guard: Arc::new(Mutex::new(())),
            retry_claimed: false,
        }
    }
}

/// What the hub shares across its connections: home, the version it
/// reports, how it starts sessions, the clock, the diagnostic log, and the
/// open connections `status` answers with.
pub(crate) struct Hub {
    /// Fiber home: `run/<session_id>` is resolved under it.
    pub(crate) home: PathBuf,
    /// The version `hub_hello` and `status` report.
    pub(crate) fiber_version: String,
    /// The commit the hub was built from, when the build recorded one:
    /// sent in `hub_hello` beside the version.
    pub(crate) fiber_commit: Option<String>,
    /// How `start` runs the session command.
    pub(crate) starter: Arc<dyn Starter>,
    /// The injected clock, for `ts`, `start`'s deadline and the idle wait.
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) diag: log::diag::Diag,
    /// Exited sessions retained per project before automatic archival.
    pub(crate) keep_exited: usize,
    /// The feed `feed`, `dismiss` and `recent` answer from.
    pub(crate) feed: Arc<Feed>,
    /// Pending pairing codes and authenticated connections.
    pub(crate) pairing: crate::pairing::Pairing,
    pub(crate) machine: Option<Arc<dyn crate::Machine>>,
    /// The keepers of gone sessions on this hub's machine, for the feed
    /// and `stop_keepers`: `None` probes nothing and counts none.
    pub(crate) keeper_probe: Option<Arc<dyn crate::KeeperProbe>>,
    next_client: AtomicU64,
    /// The per-connection unanswered command trackers, keyed by the
    /// connection writer used by direct and relayed answer paths.
    unanswered: Mutex<HashMap<usize, Arc<Mutex<Unanswered>>>>,
    /// The open connections and the idle timer, under one lock.
    conns: Mutex<Conns>,
    /// Woken on every clock move, every change to `conns` and every signal.
    pub(crate) tick: Arc<Tick>,
    /// Set while a `stop` with `sessions` runs: admission refuses new
    /// binds with `the hub is stopping.` No store without the exit after
    /// it: only the serving thread sets it, and the hub exits after
    /// answering.
    pub(crate) sessions_stopping: AtomicBool,
    /// Binds in flight: incremented before the `sessions_stopping` load
    /// in admission, decremented after the bind lands or the starter is
    /// killed. The sessions stop waits for zero before each scan, so no
    /// session admitted before the store escapes it.
    pub(crate) inflight_binds: AtomicUsize,
    /// `stop` commands with `sessions` now answering: incremented on
    /// entry, before `sessions_stopping` is stored, decremented only
    /// after the answer is written and, on a websocket, its drain
    /// barrier ends. The Signal arm aborts the sessions stop only while
    /// this is above 0, and waits only for its flush.
    pub(crate) sessions_answering: AtomicUsize,
    /// Set by a local `stop`: the idle wait ends the hub as SIGTERM does.
    stop: AtomicBool,
    /// `tick` as the clock's subscriber: kept alive so advances wake the
    /// idle wait.
    wake: Arc<dyn Wake>,
    /// Held across a resume: one at a time per hub, so two commands for
    /// one exited session start one process.
    pub(crate) resume_gate: Mutex<()>,
    /// The environment the hub's sessions start with: the login-shell
    /// capture's publish, once the first capture ends (`docs/invocation.md`,
    /// "A session's environment").
    pub(crate) environments: Arc<crate::Environments>,
    /// Every served connection's writer and relays, for the rejoin sweep.
    pub(crate) rejoins: crate::rejoin::Connections,
    /// One start at a time per next session, and whether its single
    /// old-exit retry is already claimed: a slow rewind start blocks
    /// only the threads starting that same session, never a resume, which
    /// takes the shared gate instead (`docs/invocation.md`, "Lifecycle").
    pub(crate) starting: Mutex<HashMap<SessionId, StartSlot>>,
    /// Sessions whose relayed `close` was accepted, until one resumes:
    /// after its `fiber_exited` only a `prompt`, a `full` `subscribe`,
    /// `rewind` or `change_workspace` resumes such a session
    /// (`docs/invocation.md`, "Lifecycle"). Held in
    /// memory only; never held with another lock.
    closed: Mutex<HashSet<SessionId>>,
    /// Tests only: a one-shot pause run before `hub_hello` is sent. It
    /// parks a connection between its attention registration and its
    /// `hub_hello`, the window the waiting-attention delivery test needs.
    /// No socket, starter, or clock the test controls pauses the hub
    /// between those two steps of one serving thread.
    #[cfg(test)]
    pub(crate) before_hello: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: a one-shot pause before the next forwarded session line.
    /// It parks the relay thread between the wait's end and the forward,
    /// so the test stages the session state the forward must see. Sockets
    /// and channels move session lines but cannot hold the thread on that
    /// boundary.
    #[cfg(test)]
    pub(crate) before_forward: ForwardHook,
    /// Tests only: observes and pauses after the relay filters a session line.
    /// It pauses the relay thread between the replay-filter decision and
    /// the line's forward or drop, so the rewind choreography stages the
    /// next line in that gap. No outside seam reaches inside the relay
    /// thread between the decision and the write.
    #[cfg(test)]
    pub(crate) after_replay_filter: ReplayFilterHook,
    /// Tests only: a one-shot pause before an accepted `subscribe` is kept.
    /// It pauses the relay thread between accepting a subscribe and keeping
    /// it, so the resume choreography runs the reconnect while the
    /// acceptance is still unrecorded. Ending or rewiring the session from
    /// outside lands before the accept or after the keep, never in between.
    #[cfg(test)]
    pub(crate) before_accepted: ForwardHook,
    /// Tests only: runs after a client command's route returns. It pauses
    /// the serving thread between the route's return and the
    /// acknowledgement, so the test orders the acknowledgement against the
    /// pass-on. No socket or starter pauses the serving thread between
    /// those two steps.
    #[cfg(test)]
    pub(crate) after_relay: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: a one-shot pause in `route` after its opening is taken
    /// and before the connect. It pauses the opener in that gap so the
    /// race choreography stages the session there. Closing the session
    /// socket or exiting the session acts before the take or after the
    /// connect, never in between.
    #[cfg(test)]
    pub(crate) before_open: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: a one-shot pause in `route` after the opener connects
    /// and before the pending command is written. The stranded-command
    /// tests end the session in that gap. No outside seam holds the opener
    /// between the connect and the write.
    #[cfg(test)]
    pub(crate) after_connect: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: a one-shot hook in `route`'s resumed-session retry,
    /// after the retry connects and before its command is written. A test
    /// shuts the retry stream here so the retry write fails on every run.
    /// No outside seam shuts the retry stream between the connect and the
    /// write; the window spans two steps of one opener thread.
    #[cfg(test)]
    pub(crate) after_resume_connect: AfterResumeConnectHook,
    /// Tests only: runs handing a queued command over, or clearing it. It
    /// pauses the relay thread at the handover, so the choreography orders
    /// the forwarded acknowledgement against the pass-on. No outside seam
    /// reaches the handover between the relay thread's own steps.
    #[cfg(test)]
    pub(crate) on_pass_on: PassOnHook,
    /// Tests only: a one-shot pause run after the read loop ends and
    /// before the write shutdown, with its own mutex released: the forced
    /// overflow races hold it to order connection teardown against the
    /// bound report. No other race hook is required: queue fullness, EOF
    /// and joins need none. No outside seam holds the serving thread on
    /// that boundary: closing the socket from outside ends the read loop
    /// earlier or races the shutdown, but cannot pause the thread there.
    #[cfg(test)]
    pub(crate) before_disconnect_cleanup: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: a one-shot pause in admission after the increment and
    /// before the flag load. It orders the increment before a sessions
    /// stop stored in the gap, so the start is refused. `FakeStarter`
    /// parks only at admission, after the store, too late for this window.
    #[cfg(test)]
    pub(crate) between_admit_steps: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: a one-shot pause in a bare `stop` after the
    /// acknowledgement is written and before the store. It holds the
    /// serving thread there so the test asserts the store untouched. No
    /// outside seam pauses the serving thread between those two writes.
    #[cfg(test)]
    pub(crate) bare_stop_pause: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: fired when a sessions-stop zero-wait first finds a
    /// nonzero bind count. It names the exact waiting thread the test's
    /// clock advance must release; the fake clock cannot tell waiting
    /// threads apart under load.
    #[cfg(test)]
    pub(crate) on_inflight_wait: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: fired on the serving thread when the sessions-stop
    /// fan-out wait first parks with a session unconfirmed. It names the
    /// exact parked serving thread the test must release; the fake clock
    /// cannot disambiguate parked threads under load.
    #[cfg(test)]
    pub(crate) on_fanout_wait: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: fired on the serving thread after the sessions-stop
    /// scan lists `run/`, before any connect: a test starts or exits a
    /// session in the window between enumeration and connect. No outside
    /// seam pauses the hub's run between listing and fan-out: socket
    /// removal or starter operations change the state but cannot force
    /// this exact boundary.
    #[cfg(test)]
    pub(crate) on_scan_listed: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: fired when the Signal arm's flush wait first finds
    /// `sessions_answering` above 0. It names the exact flush wait the
    /// test holds while it drives the serving thread's abort answer. No
    /// socket, starter, or clock pauses the signal arm between the count
    /// check and the answer.
    #[cfg(test)]
    pub(crate) on_abort_flush: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: fired on the serving thread after it sees the abort
    /// and before it writes the answer. It holds the serving thread there
    /// so the flush choreography lands in between. No outside seam reaches
    /// the serving thread between those two steps.
    #[cfg(test)]
    pub(crate) before_abort_answer: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: names `hub-ws-*` threads whose spawns fail, so the
    /// port's spawn-failure paths run without an outside seam.
    /// Thread-spawn failure has no deterministic outside trigger:
    /// resource exhaustion cannot be staged per test without breaking the
    /// harness itself. The pinned paths are degraded modes with wire
    /// effects, 1011 closes and `io_failed` answers, not thrift.
    #[cfg(test)]
    pub(crate) fail_spawn: Mutex<Option<&'static str>>,
    /// Tests only: refuses the next first-prompt thread creation.
    #[cfg(test)]
    pub(crate) fail_first_later: AtomicBool,
    /// Tests only: a one-shot signal fired after a competing old-exit
    /// callback sees this child's start guard already held, before it
    /// blocks on that guard. The retry test arms it to prove the second
    /// callback reached the shared retry decision point while the first
    /// retry still runs inside the starter.
    #[cfg(test)]
    pub(crate) on_retry_contended: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: a one-shot signal fired after the relay thread's
    /// successful canonical reroute claim and before it takes the relays
    /// lock to hand the command over. The forced-race tests arm it to
    /// prove the acknowledgement won before the paused write publishes
    /// its late outcome. No outside seam pauses the relay thread between
    /// the claim and the handover.
    #[cfg(test)]
    pub(crate) after_reroute_claim: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: scripted process reads for the session-socket refusal
    /// paths; production always reads the kernel. The seam makes the
    /// kernel report a false ancestry for the connecting peer, pinning the
    /// session-caller and target-session refusal matrices. No outside seam
    /// makes `getpeereid` or `/proc` report a false ancestry from the test
    /// process: real session processes as callers would need live sessions
    /// with forged logs, a new harness, not a seam.
    #[cfg(test)]
    pub(crate) test_read:
        Mutex<Option<std::sync::Arc<dyn support::peer::ProcessRead + Send + Sync>>>,
    /// The longest client line the read loop takes, in bytes
    /// before its line feed: tests lower it so the cap is reachable
    /// without a 64 MiB line, production takes `MAX_LINE`. One field
    /// and one function, so the mutation check pins the production
    /// value through the test seam instead of leaving a fallback
    /// no test compiles.
    pub(crate) line_cap: AtomicUsize,
}

/// The open connections and the idle timer. `zero_since` is `Some` exactly
/// while `open` is empty: the instant the count last reached 0.
struct Conns {
    /// Every connection the idle wait counts, and its shutdown handle.
    open: Vec<(u64, Closer)>,
    zero_since: Option<Instant>,
}

const MAX_CONNECTIONS: usize = 32;
pub(crate) const MAX_UNANSWERED: usize = 4096;

#[derive(Clone, Copy)]
enum TrackedCommand {
    Ordinary,
    Feed,
    Subscribe,
}

struct PendingCommand {
    kind: TrackedCommand,
    session: Option<String>,
}

#[derive(Default)]
struct Unanswered {
    count: usize,
    pending: HashMap<String, PendingCommand>,
    feed: Option<String>,
    subscriptions: HashMap<String, String>,
}

impl Unanswered {
    fn receive(&mut self, id: &str, command: &str, session: Option<&str>) -> bool {
        if self.count == MAX_UNANSWERED {
            return false;
        }
        let kind = match command {
            "feed" => TrackedCommand::Feed,
            "subscribe" => TrackedCommand::Subscribe,
            _ => TrackedCommand::Ordinary,
        };
        self.count += 1;
        self.pending.insert(
            id.to_owned(),
            PendingCommand {
                kind,
                session: session.map(str::to_owned),
            },
        );
        true
    }

    fn answer(&mut self, id: &str, accepted: bool) {
        let Some(command) = self.pending.remove(id) else {
            return;
        };
        match (command.kind, accepted) {
            (TrackedCommand::Feed, true) => {
                if let Some(previous) = self.feed.replace(id.to_owned())
                    && previous != id
                {
                    self.count -= 1;
                }
                // The accepted subscription keeps this command's slot.
            }
            (TrackedCommand::Subscribe, true) => {
                if let Some(session) = command.session {
                    if let Some(previous) = self.subscriptions.insert(session, id.to_owned())
                        && previous != id
                    {
                        self.count -= 1;
                    }
                } else {
                    self.count -= 1;
                }
            }
            _ => self.count -= 1,
        }
    }

    fn stream_closed(&mut self, session: &str) {
        if self.subscriptions.remove(session).is_some() {
            self.count -= 1;
        }
    }
}

/// How one counted connection shuts down: a local socket, or a
/// websocket's shared sink.
pub(crate) enum Closer {
    Local(UnixStream),
    Web(Arc<crate::port::Web>),
}

/// What one pass of [`Hub::idle_wait`] found.
pub(crate) enum Idle {
    /// A signal arrived, or a local `stop`: its number, SIGTERM for a
    /// stop, which ends the hub as a SIGTERM does.
    Signal(i32),
    /// No client for the whole `idle_exit`: the exit is claimed.
    Expired,
    /// Woken by a clock move or a change: check again.
    Woken,
}

impl Hub {
    /// Marks `session` closed: the session accepted a `close` the hub
    /// relayed.
    pub(crate) fn mark_closed(&self, session: SessionId) {
        lock(&self.closed).insert(session);
    }

    /// Whether `session`'s relayed `close` was accepted and no resume
    /// followed.
    pub(crate) fn closed(&self, session: &SessionId) -> bool {
        lock(&self.closed).contains(session)
    }

    /// Forgets the mark: `session` resumed.
    pub(crate) fn reopened(&self, session: &SessionId) {
        lock(&self.closed).remove(session);
    }

    /// Opens the hub in `home`: the diagnostic log, pruned, before the
    /// caller writes `hub_started`. The open count starts at 0, so the idle
    /// timer starts now.
    pub(crate) fn new(
        home: &Path,
        fiber_version: &str,
        starter: Arc<dyn Starter>,
        clock: Arc<dyn Clock>,
        diag: log::diag::Diag,
    ) -> Self {
        let tick = Arc::new(Tick::default());
        let wake = Arc::clone(&tick);
        let wake: Arc<dyn Wake> = wake;
        clock.subscribe(Arc::downgrade(&wake));
        let zero_since = Some(clock.now());
        let feed = Arc::new(Feed::new(home, Arc::clone(&clock)));
        Self {
            home: home.to_path_buf(),
            fiber_version: fiber_version.to_owned(),
            fiber_commit: None,
            starter,
            clock,
            diag,
            keep_exited: 10,
            feed,
            pairing: crate::pairing::Pairing::new(),
            machine: None,
            keeper_probe: None,
            next_client: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            sessions_stopping: AtomicBool::new(false),
            inflight_binds: AtomicUsize::new(0),
            sessions_answering: AtomicUsize::new(0),
            unanswered: Mutex::new(HashMap::new()),
            conns: Mutex::new(Conns {
                open: Vec::new(),
                zero_since,
            }),
            tick,
            wake,
            resume_gate: Mutex::new(()),
            environments: crate::Environments::ready(crate::Environment {
                vars: Vec::new(),
                source: VariablesSource::Inherited,
            }),
            rejoins: crate::rejoin::Connections::default(),
            starting: Mutex::new(HashMap::new()),
            closed: Mutex::new(HashSet::new()),
            #[cfg(test)]
            before_hello: Mutex::new(None),
            #[cfg(test)]
            before_forward: Mutex::new(None),
            #[cfg(test)]
            after_replay_filter: Mutex::new(None),
            #[cfg(test)]
            before_accepted: Mutex::new(None),
            #[cfg(test)]
            after_relay: Mutex::new(None),
            #[cfg(test)]
            before_open: Mutex::new(None),
            #[cfg(test)]
            after_connect: Mutex::new(None),
            #[cfg(test)]
            after_resume_connect: Mutex::new(None),
            #[cfg(test)]
            on_pass_on: Mutex::new(None),
            #[cfg(test)]
            before_disconnect_cleanup: Mutex::new(None),
            #[cfg(test)]
            between_admit_steps: Mutex::new(None),
            #[cfg(test)]
            bare_stop_pause: Mutex::new(None),
            #[cfg(test)]
            on_inflight_wait: Mutex::new(None),
            #[cfg(test)]
            on_fanout_wait: Mutex::new(None),
            #[cfg(test)]
            on_scan_listed: Mutex::new(None),
            #[cfg(test)]
            test_read: Mutex::new(None),
            #[cfg(test)]
            on_abort_flush: Mutex::new(None),
            #[cfg(test)]
            before_abort_answer: Mutex::new(None),
            #[cfg(test)]
            fail_spawn: Mutex::new(None),
            #[cfg(test)]
            fail_first_later: AtomicBool::new(false),
            #[cfg(test)]
            on_retry_contended: Mutex::new(None),
            #[cfg(test)]
            after_reroute_claim: Mutex::new(None),
            line_cap: AtomicUsize::new(support::framing::MAX_LINE),
        }
    }

    /// The environment the hub's sessions start with: `serve` sets the
    /// shared capture, and every other caller keeps the published default.
    pub(crate) fn with_environments(mut self, environments: Arc<crate::Environments>) -> Self {
        self.environments = environments;
        self
    }

    /// The configured per-project retention count for exited sessions.
    pub(crate) fn with_keep_exited(mut self, keep_exited: usize) -> Self {
        self.keep_exited = keep_exited;
        self
    }

    /// Supplies configuration on this hub's machine.
    pub(crate) fn with_machine(mut self, machine: Arc<dyn crate::Machine>) -> Self {
        self.machine = Some(machine);
        self
    }

    /// Supplies the keepers of gone sessions on this hub's machine.
    pub(crate) fn with_keeper_probe(mut self, probe: Arc<dyn crate::KeeperProbe>) -> Self {
        self.keeper_probe = Some(probe);
        self
    }

    /// Records the commit this hub was built from; an empty one is no commit.
    pub(crate) fn with_commit(mut self, commit: Option<&str>) -> Self {
        self.fiber_commit = commit
            .filter(|commit| !commit.is_empty())
            .map(str::to_owned);
        self
    }

    fn writer_key(writer: &Arc<Mutex<UnixStream>>) -> usize {
        Arc::as_ptr(writer) as usize
    }

    fn tracker(&self, writer: &Arc<Mutex<UnixStream>>) -> Option<Arc<Mutex<Unanswered>>> {
        lock(&self.unanswered)
            .get(&Self::writer_key(writer))
            .cloned()
    }

    fn track_command(
        &self,
        writer: &Arc<Mutex<UnixStream>>,
        id: &CommandId,
        command: &str,
        session: Option<&str>,
    ) -> bool {
        self.tracker(writer)
            .is_none_or(|tracker| lock(&tracker).receive(&id.0, command, session))
    }

    fn complete_command(&self, writer: &Arc<Mutex<UnixStream>>, id: &str, accepted: bool) {
        if let Some(tracker) = self.tracker(writer) {
            lock(&tracker).answer(id, accepted);
        }
    }

    /// Records a client-bound response after its write completes, releasing
    /// the matching unanswered command or subscription slot.
    pub(crate) fn response_written(
        &self,
        writer: &Arc<Mutex<UnixStream>>,
        kind: HubEventKind,
        payload: &Map<String, Value>,
    ) {
        if kind == HubEventKind::StreamClosed {
            if let Some(session) = payload.get("session_id").and_then(Value::as_str)
                && let Some(tracker) = self.tracker(writer)
            {
                lock(&tracker).stream_closed(session);
            }
            return;
        }
        let accepted = match kind {
            HubEventKind::CommandAccepted => true,
            HubEventKind::CommandRejected => false,
            HubEventKind::HubHello
            | HubEventKind::Attention
            | HubEventKind::DeviceChanged
            | HubEventKind::SessionLeft
            | HubEventKind::SessionDeleted
            | HubEventKind::SessionArchived
            | HubEventKind::StreamClosed
            | HubEventKind::StreamReopened
            | HubEventKind::Keepers
            | HubEventKind::Unknown(_) => return,
        };
        if let Some(id) = payload.get("command_id").and_then(Value::as_str) {
            self.complete_command(writer, id, accepted);
        }
    }

    #[cfg(test)]
    pub(crate) fn unanswered_count(&self) -> usize {
        lock(&self.unanswered)
            .values()
            .map(|tracker| lock(tracker).count)
            .sum()
    }

    /// The open client connections, this connection's asker included.
    pub(crate) fn clients(&self) -> usize {
        lock(&self.conns).open.len()
    }

    /// Wakes the idle wait: the signal arm calls it after recording a
    /// signal.
    pub(crate) fn waker(&self) -> Arc<dyn Wake> {
        Arc::clone(&self.wake)
    }

    /// Counts a connection the accept loop holds: under the connection
    /// lock, so the idle exit's claim sees it. Exiting once the hub is
    /// exiting: the caller drops the stream unanswered, EOF with no
    /// `hub_hello`, and the client retries. Dropped when the shutdown clone
    /// fails: count nothing, serve nothing, and continue accepting.
    pub(crate) fn poll_accept(&self, stream: &UnixStream, stop: &AtomicBool) -> Accept {
        let mut conns = lock(&self.conns);
        // Either flag ends the hub: the run loop sets its own once it
        // observes the hub flag, and an accept racing the exit is dropped
        // unanswered under this lock, EOF with no `hub_hello`.
        if stop.load(Ordering::SeqCst) || self.stop.load(Ordering::SeqCst) {
            return Accept::Exiting;
        }
        let counted = self.register_with(|| stream.try_clone().map(Closer::Local), &mut conns);
        drop(conns);
        // Woken after the connection lock is released: the idle wait takes
        // the tick lock before the connection lock.
        self.tick.wake();
        match counted {
            Some(n) => Accept::Counted(n),
            None => Accept::Dropped,
        }
    }

    /// Counts a websocket the port acceptor holds: under the connection
    /// lock, so the idle exit's claim sees it. Exiting once the hub is
    /// exiting: the caller shuts the stream down unanswered, EOF with no
    /// `hub_hello`, and the client retries.
    pub(crate) fn poll_accept_web(&self, web: &Arc<crate::port::Web>, stop: &AtomicBool) -> Accept {
        let mut conns = lock(&self.conns);
        if stop.load(Ordering::SeqCst) || self.stop.load(Ordering::SeqCst) {
            return Accept::Exiting;
        }
        let remote = conns
            .open
            .iter()
            .filter(|(_, closer)| matches!(closer, Closer::Web(_)))
            .count();
        if remote >= MAX_CONNECTIONS {
            drop(conns);
            let hello = line(self, HubEventKind::HubHello, hello_payload(self));
            web.text(&hello).unwrap_or(());
            let refusal = rejection(
                None,
                &ErrorCode::Busy,
                "The hub is at its connection limit.",
            );
            let refusal = line(self, HubEventKind::CommandRejected, refusal);
            web.text(&refusal).unwrap_or(());
            web.close(1008, "busy");
            web.shut();
            return Accept::Dropped;
        }
        let counted = self.register_with(|| Ok(Closer::Web(Arc::clone(web))), &mut conns);
        drop(conns);
        // Woken after the connection lock is released: the idle wait takes
        // the tick lock before the connection lock.
        self.tick.wake();
        match counted {
            Some(n) => Accept::Counted(n),
            None => Accept::Dropped,
        }
    }

    /// Tests only: every websocket's shared sink, oldest first. It lists
    /// the port's live server-side sinks for the stop-answer wait. No
    /// outside seam lists them: clients observe only their own close, and
    /// the signal path collects them internally only after the test must
    /// already hold one.
    #[cfg(test)]
    pub(crate) fn webs(&self) -> Vec<Arc<crate::port::Web>> {
        lock(&self.conns)
            .open
            .iter()
            .filter_map(|(_, closer)| match closer {
                Closer::Local(_) => None,
                Closer::Web(web) => Some(Arc::clone(web)),
            })
            .collect()
    }

    fn register_with(
        &self,
        clone: impl FnOnce() -> std::io::Result<Closer>,
        conns: &mut Conns,
    ) -> Option<u64> {
        // Clone first: a failure counts nothing, serves nothing, and
        // consumes no client number.
        let Ok(shutdown) = clone() else {
            return None;
        };
        let n = self.next_client.fetch_add(1, Ordering::SeqCst) + 1;
        conns.open.push((n, shutdown));
        conns.zero_since = None;
        Some(n)
    }

    /// Rolls back a counted connection whose serving thread never started.
    /// Never connected, so no `client_disconnected` line.
    pub(crate) fn rollback(&self, n: u64) {
        self.release(n);
    }

    /// Removes connection `n`; when the count reaches 0 the idle timer
    /// starts now. Wakes the idle wait.
    fn release(&self, n: u64) {
        let mut conns = lock(&self.conns);
        if let Some(at) = conns.open.iter().position(|(id, _)| *id == n) {
            conns.open.remove(at);
            if conns.open.is_empty() {
                conns.zero_since = Some(self.clock.now());
            }
        }
        drop(conns);
        self.tick.wake();
    }

    /// One pass of the idle wait. A pending signal returns it. With no
    /// client open since `zero_since` for the whole `idle_exit`, claims the
    /// exit under the connection lock: sets `stop`, so an accept racing the
    /// claim sees it and drops its stream unanswered. Otherwise parks on the
    /// clock until `zero_since + idle_exit`, or with no deadline while a
    /// client is open, woken by clock moves, changes and signals.
    pub(crate) fn idle_wait(
        &self,
        idle_exit: Duration,
        stop: &AtomicBool,
        got: &AtomicI32,
    ) -> Idle {
        // Taken before the checks and held into the wait: a change or a
        // signal that lands in between blocks in `Tick::wake` until this
        // thread waits, instead of waking nobody.
        let guard = self.tick.hold();
        // A local `stop` ends the hub as a SIGTERM does, checked before
        // the signal so the order of arrival decides nothing.
        if self.stop.load(Ordering::SeqCst) {
            return Idle::Signal(signal_hook::consts::SIGTERM);
        }
        let signal = got.swap(0, Ordering::SeqCst);
        if signal != 0 {
            return Idle::Signal(signal);
        }
        let until = {
            let conns = lock(&self.conns);
            // An `idle_exit` past the end of time never expires.
            match conns
                .zero_since
                .and_then(|since| since.checked_add(idle_exit))
            {
                Some(until) if self.clock.now() >= until => {
                    stop.store(true, Ordering::SeqCst);
                    return Idle::Expired;
                }
                until => until,
            }
        };
        // Held into the park: a change or a signal that lands after the
        // checks wakes this thread instead of nobody.
        self.tick.park(self.clock.as_ref(), guard, until);
        Idle::Woken
    }

    /// Whether a signal or a bare `stop` asked the hub to exit: every
    /// wait the sessions-stop loop makes ends on it, so a stop with
    /// `sessions` answers inside the signal bound instead of waiting the
    /// loop out.
    pub(crate) fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Admits one bind: the increment always precedes the
    /// `sessions_stopping` load, so a sessions stop stored before this
    /// call refuses it, and one stored after waits for it in its
    /// zero-wait. The guard drops only after the bind lands or the
    /// starter is killed.
    pub(crate) fn admit(&self) -> Result<Admitted<'_>, Refused> {
        self.inflight_binds.fetch_add(1, Ordering::SeqCst);
        #[cfg(test)]
        if let Some(step) = lock(&self.between_admit_steps).take() {
            step();
        }
        if self.sessions_stopping.load(Ordering::SeqCst) {
            self.inflight_binds.fetch_sub(1, Ordering::SeqCst);
            self.tick.wake();
            return Err(stopping());
        }
        Ok(Admitted { hub: self })
    }

    /// Claims the single old-exit retry of the recorded child `next`:
    /// true for the first old-exit callback to ask, false after. Both
    /// old-exit paths consult it while holding the child's start guard,
    /// so the first to lock starts and the loser blocks until that start
    /// finishes before connecting; the two callbacks make at most one
    /// retry attempt even when that attempt fails. The move-time `reach`
    /// never claims.
    pub(crate) fn claim_retry(&self, next: &SessionId) -> bool {
        let mut starting = lock(&self.starting);
        let slot = starting.entry(next.clone()).or_insert_with(StartSlot::new);
        if slot.retry_claimed {
            return false;
        }
        slot.retry_claimed = true;
        true
    }

    /// Records a local `stop`: under the tick hold, so a waiter that has
    /// checked and not yet parked blocks until the store lands instead of
    /// missing it. Returns unwoken: the `stop` arm wakes after writing the
    /// acknowledgement, so the client always reads the acceptance before
    /// the exit closes its socket. Joins as a waker, never as a waiter.
    /// In tests, tells the armed `attempt` sender once this call reaches
    /// the hold, so a test proves its stop thread arrived before asserting
    /// the store is blocked.
    pub(crate) fn request_stop(&self) {
        #[cfg(test)]
        let attempt = self.tick.tell_if_contended();
        let _held = self.tick.hold();
        self.stop.store(true, Ordering::SeqCst);
        #[cfg(test)]
        if let Some(attempt) = attempt {
            attempt.send(()).unwrap_or(());
        }
    }

    /// Shuts down every client connection: each session sees its clients
    /// leave. Local sockets shut down under the connection lock; each
    /// websocket gets its stopping close once its sink is free, then every
    /// stream is shut down, inside the 5 s bound. Sessions are untouched.
    pub(crate) fn shutdown_clients(&self) {
        let webs = {
            let conns = lock(&self.conns);
            let mut webs = Vec::new();
            for (_, closer) in &conns.open {
                match closer {
                    Closer::Local(stream) => {
                        stream.shutdown(Shutdown::Both).unwrap_or(());
                    }
                    Closer::Web(web) => webs.push(Arc::clone(web)),
                }
            }
            webs
        };
        crate::port::stop_all(self, webs);
    }
}

/// The longest client line the read loop takes: the test seam lowers it
/// so the cap is reachable without a 64 MiB line.
fn line_cap(hub: &Hub) -> usize {
    hub.line_cap.load(Ordering::SeqCst)
}

/// Tests only: a one-shot pause before the next forwarded session line:
/// the line about to be written, and the relays, with no lock held.
/// Shared by `before_forward` and `before_accepted`, which pause the
/// forwarding path carrying the line and the relays.
#[cfg(test)]
type ForwardHook = Mutex<Option<Box<dyn FnOnce(&[u8], &Arc<Mutex<Relays>>) + Send>>>;

/// Tests only: a one-shot pause after a session line's replay-filter decision.
/// Carried by `after_replay_filter`, which pauses after the decision
/// carrying the line and whether it was kept.
#[cfg(test)]
type ReplayFilterHook = Mutex<Option<Box<dyn FnOnce(&[u8], bool) + Send>>>;

/// Tests only: a relay thread's handover hook. Carried by `on_pass_on`,
/// which pauses the relay thread at the handover carrying what was passed on.
#[cfg(test)]
type PassOnHook = Mutex<Option<Box<dyn FnOnce(crate::retire::PassOn) + Send>>>;

/// Tests only: a one-shot hook in `route`'s resumed-session retry, after
/// the retry connects: the retry stream, shut down by the test so the
/// retry write fails. Carried by `after_resume_connect`, which pauses the
/// retry carrying the stream it must shut.
#[cfg(test)]
type AfterResumeConnectHook = Mutex<Option<Box<dyn FnOnce(&UnixStream) + Send>>>;
/// What `poll_accept` decided for one accepted stream.
pub(crate) enum Accept {
    /// Counted under the connection lock: serve it as `n`.
    Counted(u64),
    /// The shutdown clone failed: count nothing, serve nothing.
    Dropped,
    /// The hub is exiting: drop unanswered.
    Exiting,
}

/// The `hub_hello` payload: the hub's Fiber version, then its commit when
/// the build recorded one. The socket and the port send the same payload.
pub(crate) fn hello_payload(hub: &Hub) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert(
        "fiber_version".to_owned(),
        Value::String(hub.fiber_version.clone()),
    );
    if let Some(commit) = &hub.fiber_commit {
        payload.insert("fiber_commit".to_owned(), Value::String(commit.clone()));
    }
    payload
}

/// Serves an accepted connection already counted by [`Hub::poll_accept`].
pub(crate) fn serve_counted(stream: UnixStream, hub: Arc<Hub>, n: u64) {
    serve_from(stream, hub, n, true, crate::pairing::Who::Local, None);
}

/// Serves an authenticated websocket's pair end, already counted by
/// [`Hub::poll_accept_web`]: no second `hub_hello`, since the port sent
/// one before authentication.
pub(crate) fn serve_authenticated(
    stream: UnixStream,
    hub: Arc<Hub>,
    n: u64,
    who: crate::pairing::Who,
    web: Option<Arc<crate::port::Web>>,
) {
    serve_from(stream, hub, n, false, who, web);
}

/// Serves a counted connection: with `hello`, `hub_hello` first, then one
/// acknowledgement per hub command and a relay thread per session
/// commanded on it.
fn serve_from(
    stream: UnixStream,
    hub: Arc<Hub>,
    n: u64,
    hello: bool,
    who: crate::pairing::Who,
    web: Option<Arc<crate::port::Web>>,
) {
    hub.diag.line(
        Severity::Info,
        None,
        "client_connected",
        &format!("Client {n} connected."),
    );
    let writer = match stream.try_clone() {
        Ok(writer) => Arc::new(Mutex::new(writer)),
        Err(_) => {
            hub.pairing.forget(&hub, &who);
            disconnect(&hub, n);
            return;
        }
    };
    let tracker = Arc::new(Mutex::new(Unanswered::default()));
    lock(&hub.unanswered).insert(Hub::writer_key(&writer), tracker);
    // Each registration's own shutdown, cloned from the connection
    // stream before it is read from, without the shared writer mutex:
    // cleanup never clones at the moment it runs. A bridged connection
    // also carries its websocket's TCP shutdown.
    let shutdown_of = |stream: &UnixStream| {
        stream.try_clone().ok().map(|stream| crate::feed::Closer {
            stream,
            web: web.clone(),
        })
    };
    let (Some(feed_closer), Some(heard_closer), Some(heard_retired)) = (
        shutdown_of(&stream),
        shutdown_of(&stream),
        shutdown_of(&stream),
    ) else {
        hub.pairing.forget(&hub, &who);
        lock(&hub.unanswered).remove(&Hub::writer_key(&writer));
        disconnect(&hub, n);
        return;
    };
    hub.pairing.attach(&who, &writer);
    // Caller attribution before `hub_hello`: every command on this
    // connection is judged by the same session-process pids. A websocket
    // or port connection stays remote.
    let attribution = match &who {
        crate::pairing::Who::Local => attribute_peer(
            support::peer::peer_pid(&stream),
            read_for(&hub).as_ref(),
            hub.clock.as_ref(),
        ),
        crate::pairing::Who::Device(_) => Attribution::Remote,
    };
    if let Attribution::Incomplete {
        walk: Some(incomplete),
        ..
    } = &attribution
    {
        hub.diag.line(
            Severity::Error,
            None,
            "caller_walk_incomplete",
            &format!(
                "Caller process walk stopped at pid={} what={} error_kind={:?} raw_os_error={:?} depth={} child={}",
                incomplete.pid,
                incomplete.what,
                incomplete.error_kind,
                incomplete.raw_os_error,
                incomplete.depth,
                incomplete.child,
            ),
        );
    }
    if hello {
        #[cfg(test)]
        if let Some(pause) = lock(&hub.before_hello).take() {
            pause();
        }
        send(&writer, &hub, HubEventKind::HubHello, hello_payload(&hub));
    }
    let mut fresh = Relays {
        attribution: Some(attribution.clone()),
        ..Relays::default()
    };
    // Replay timing rides this connection's hub: at debug the transfer
    // path stamps failures on its writer, at info nothing is kept.
    if hub.diag.debugging() {
        fresh.timing_hub = Some(Arc::downgrade(&hub));
    }
    let relays: Arc<Mutex<Relays>> = Arc::new(Mutex::new(fresh));
    hub.rejoins.register(n, &writer, &relays);
    let Some(heard) = hub
        .feed
        .attention
        .listen(Arc::clone(&writer), heard_closer, heard_retired)
    else {
        stream.shutdown(Shutdown::Both).unwrap_or(());
        hub.rejoins.unregister(n);
        hub.pairing.forget(&hub, &who);
        lock(&hub.unanswered).remove(&Hub::writer_key(&writer));
        disconnect(&hub, n);
        return;
    };
    hub.pairing.announce_owed(&hub, &who);
    let mut read = BufReader::new(stream);
    let mut remote = Remote::default();
    loop {
        match support::framing::read_line(&mut read, line_cap(&hub)) {
            Ok(None) | Err(_) => break,
            Ok(Some(buf)) => {
                let classified = classify(&buf);
                let over_limit = match &classified {
                    Ok(command) => !hub.track_command(
                        &writer,
                        &command.id,
                        &command.command,
                        command.session_id.as_deref(),
                    ),
                    Err(_) => false,
                };
                if over_limit {
                    let id = classified.ok().map(|command| command.id);
                    let refusal = rejection(
                        id.as_ref(),
                        &ErrorCode::Busy,
                        "The hub has too many unanswered commands.",
                    );
                    if let Some(web) = web.as_ref() {
                        let bytes = line(&hub, HubEventKind::CommandRejected, refusal);
                        web.text(&bytes).unwrap_or(());
                        web.close(1008, "busy");
                        web.shut();
                    } else {
                        send(&writer, &hub, HubEventKind::CommandRejected, refusal);
                    }
                    hub.diag.line(
                        Severity::Info,
                        None,
                        "client_rate_limited",
                        &format!("Client {n} exceeded its unanswered-command limit."),
                    );
                    break;
                }
                on_command(
                    &buf,
                    &hub,
                    &writer,
                    &feed_closer,
                    &relays,
                    &who,
                    &mut remote,
                    web.as_ref(),
                    &attribution,
                );
            }
        }
    }
    // The test pause runs after the read loop and before the write
    // shutdown, with its mutex released: taking it out drops the guard
    // before the callback runs.
    #[cfg(test)]
    let before_disconnect_cleanup = lock(&hub.before_disconnect_cleanup).take();
    #[cfg(test)]
    if let Some(cleanup) = before_disconnect_cleanup {
        cleanup();
    }
    // Fails a blocked writer: the write half only, since a client that
    // half-closed already disconnected the socket, and shutting down a
    // disconnected read half fails without unblocking anything.
    read.get_ref().shutdown(Shutdown::Write).unwrap_or(());
    let fed = remote.fed.take();
    drop(remote);
    if let Some(fed) = fed {
        hub.feed.unsubscribe(fed);
    }
    hub.feed.attention.unlisten(heard);
    hub.pairing.forget(&hub, &who);
    lock(&hub.unanswered).remove(&Hub::writer_key(&writer));
    // A first prompt still waiting for this connection's subscription goes
    // out now: the connection will never subscribe. Released once the
    // relays lock is dropped.
    hub.rejoins.unregister(n);
    let waiting = {
        let mut held = lock(&relays);
        held.close_all();
        std::mem::take(&mut held.awaiting)
    };
    for (_, first) in waiting {
        first.release();
    }
    disconnect(&hub, n);
}

/// What a connection is, for the session-socket refusals
/// (`docs/permissions.md`, "Sessions on the sockets"): a local connection
/// carries the kernel peer pid and every session-process pid on its walk,
/// a remote websocket or port connection carries nothing, and a local
/// connection whose peer credential or walk could not be read carries what
/// is known. An incomplete walk keeps a known peer pid so the keeper
/// parent-of-parent exception can be checked; `None` never stands for a
/// remote connection.
#[derive(Clone)]
pub(crate) enum Attribution {
    /// A local connection with its kernel peer pid and matching
    /// session-process pids.
    Local {
        /// The kernel-reported peer pid.
        peer_pid: support::peer::Pid,
        /// Every session-process pid on the peer's strict-ancestor walk,
        /// nearest first.
        session_process_pids: Vec<support::peer::Pid>,
    },
    /// A local connection whose peer credential or walk could not be
    /// read, failing closed.
    Incomplete {
        /// The kernel-reported peer pid, when the credential read held.
        peer_pid: Option<support::peer::Pid>,
        /// The unreadable pid, when the walk failed; `None` when the peer
        /// credential itself could not be read.
        pid: Option<support::peer::Pid>,
        /// The peer-credential read's error text, when the credential
        /// itself could not be read; the refusal names it.
        peer_error: Option<String>,
        /// The failed process read and its position in the caller walk.
        walk: Option<support::peer::IncompleteWalk>,
    },
    /// A websocket or port connection: unchanged behavior.
    Remote,
}

impl Attribution {
    /// Whether the connection may belong to a session: an owned local
    /// connection, or an incomplete local one, failing closed.
    fn session_owned(&self, _read: &dyn support::peer::ProcessRead) -> bool {
        match self {
            Attribution::Local {
                session_process_pids,
                ..
            } => !session_process_pids.is_empty(),
            Attribution::Incomplete { .. } => true,
            Attribution::Remote => false,
        }
    }

    /// The kernel peer pid, when the credential read held.
    pub(crate) fn peer_pid(&self) -> Option<support::peer::Pid> {
        match self {
            Attribution::Local { peer_pid, .. } => Some(*peer_pid),
            Attribution::Incomplete { peer_pid, .. } => *peer_pid,
            Attribution::Remote => None,
        }
    }
}

/// The attribution of one accepted local connection: the kernel peer pid
/// first, then every session-process pid on its walk. A failed peer
/// credential or walk reads as [`Attribution::Incomplete`], never as
/// remote. The accepted socket peer's own arguments are never read: only
/// strict ancestors are walked.
pub(crate) fn process_boundary_pid() -> support::peer::Pid {
    #[cfg(test)]
    {
        // Unit-test hubs use PID 1 as their scripted process-tree boundary.
        support::peer::Pid(1)
    }
    #[cfg(not(test))]
    {
        support::peer::Pid(std::process::id())
    }
}

pub(crate) fn attribute_peer(
    peer: Result<support::peer::Pid, support::peer::PeerCredentialError>,
    read: &dyn support::peer::ProcessRead,
    clock: &dyn support::clock::Clock,
) -> Attribution {
    attribute_peer_at_boundary(peer, process_boundary_pid(), read, clock)
}

pub(crate) fn attribute_peer_at_boundary(
    peer: Result<support::peer::Pid, support::peer::PeerCredentialError>,
    boundary: support::peer::Pid,
    read: &dyn support::peer::ProcessRead,
    clock: &dyn support::clock::Clock,
) -> Attribution {
    match peer {
        Err(error) => Attribution::Incomplete {
            peer_pid: None,
            pid: None,
            peer_error: Some(error.to_string()),
            walk: None,
        },
        Ok(peer_pid) => {
            match support::peer::walk_ancestors_until(
                peer_pid,
                boundary,
                read,
                clock,
                contract::session_process::is_session_process,
                contract::session_process::is_keeper_process,
            ) {
                Ok(walk) => Attribution::Local {
                    peer_pid,
                    session_process_pids: if walk.reached_boundary {
                        walk.walk.matched_pids
                    } else {
                        Vec::new()
                    },
                },
                Err(incomplete) => Attribution::Incomplete {
                    peer_pid: Some(peer_pid),
                    pid: Some(incomplete.pid),
                    peer_error: None,
                    walk: Some(incomplete),
                },
            }
        }
    }
}

/// The process reads the refusal paths use: the test seam when set,
/// otherwise the kernel.
pub(crate) fn read_for(_hub: &Hub) -> std::sync::Arc<dyn support::peer::ProcessRead + Send + Sync> {
    #[cfg(test)]
    if let Some(read) = lock(&_hub.test_read).clone() {
        return read;
    }
    std::sync::Arc::new(support::peer::KernelProcessRead)
}

/// Logs the departure, then releases the count: once the count shows it
/// gone, the line is written, and the idle exit's `hub_stopped` follows it.
fn disconnect(hub: &Hub, n: u64) {
    hub.diag.line(
        Severity::Info,
        None,
        "client_disconnected",
        &format!("Client {n} disconnected."),
    );
    hub.release(n);
}

#[derive(Default)]
struct Remote {
    search: crate::file_search::Search,
    login: crate::device_login::Login,
    fed: Option<u64>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "the dispatch threads every serving context to each command arm; the stop arm needs the web drain"
)]
fn on_command(
    bytes: &[u8],
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    closer: &crate::feed::Closer,
    relays: &Arc<Mutex<Relays>>,
    who: &crate::pairing::Who,
    remote: &mut Remote,
    web: Option<&Arc<crate::port::Web>>,
    attribution: &Attribution,
) {
    if who.revoked() {
        return;
    }
    let line = match classify(bytes) {
        Ok(line) => line,
        Err(id) => {
            reject(
                writer,
                hub,
                id.as_ref(),
                &ErrorCode::Malformed,
                "A command is one JSON object per line, with a string `id` and `command`.",
            );
            return;
        }
    };
    if line.command == "fork" {
        on_fork(
            &line.id,
            line.session_id.as_deref(),
            &line.args,
            hub,
            writer,
        );
        return;
    }
    if let Some(session) = line.session_id {
        crate::relay::relay_command(
            &line.id,
            &session,
            &line.value,
            hub,
            writer,
            relays,
            attribution,
        );
        return;
    }
    match line.command.as_str() {
        "device_login" if hub.machine.is_some() => {
            remote.login.start(&line.id, &line.args, hub, writer)
        }
        "device_login_result" if hub.machine.is_some() => {
            remote.login.result(&line.id, &line.args, hub, writer)
        }
        "device_login_cancel" if hub.machine.is_some() => {
            remote.login.cancel(&line.id, &line.args, hub, writer)
        }
        "search_files" if hub.machine.is_some() => {
            remote.search.submit(&line.id, &line.args, hub, writer)
        }
        "configure" if hub.machine.is_some() => answer(
            writer,
            hub,
            &line.id,
            crate::machine::on_configure(hub, &line.args),
        ),
        "read_config" if hub.machine.is_some() => answer(
            writer,
            hub,
            &line.id,
            crate::machine::on_read_config(hub, &line.args),
        ),
        "write_config" if hub.machine.is_some() => answer(
            writer,
            hub,
            &line.id,
            crate::machine::on_write_config(hub, &line.args),
        ),
        "read_workspace_file" if hub.machine.is_some() => answer(
            writer,
            hub,
            &line.id,
            crate::machine::on_read_workspace_file(hub, &line.args),
        ),
        "write_workspace_file" if hub.machine.is_some() => answer(
            writer,
            hub,
            &line.id,
            crate::machine::on_write_workspace_file(hub, &line.args),
        ),
        "pairing_code" => {
            let read = read_for(hub);
            if attribution.session_owned(read.as_ref()) {
                reject(
                    writer,
                    hub,
                    Some(&line.id),
                    &ErrorCode::FromSession,
                    &crate::relay::from_session_message(
                        attribution,
                        crate::relay::FromSessionRefusal::PairingCode,
                    ),
                );
            } else {
                match hub.pairing.mint(hub, who, &line.args) {
                    Ok(crate::pairing::Outcome::Done(result)) => {
                        let _ = accept_result(writer, hub, &line.id, result);
                    }
                    Ok(crate::pairing::Outcome::Dropped) => {}
                    Err(refused) => {
                        reject(writer, hub, Some(&line.id), &refused.code, &refused.message)
                    }
                }
            }
        }
        "devices" => answer(writer, hub, &line.id, hub.pairing.devices(hub, &line.args)),
        "revoke" => match hub.pairing.revoke(hub, who, &line.args) {
            Ok(crate::pairing::Outcome::Done(revoked)) => {
                answer(writer, hub, &line.id, Ok(None));
                hub.pairing.finish(hub, revoked);
            }
            Ok(crate::pairing::Outcome::Dropped) => {}
            Err(refused) => reject(writer, hub, Some(&line.id), &refused.code, &refused.message),
        },
        "start" => on_start(&line.id, &line.args, hub, writer, relays),
        "status" => on_status(&line.id, &line.args, hub, writer),
        "placeholder_env" => on_placeholder_env(&line.id, &line.args, hub, writer),
        "refresh" => answer(
            writer,
            hub,
            &line.id,
            crate::environment::refresh(hub, &line.args),
        ),
        "stop" => on_stop(&line.id, &line.args, hub, writer, web),
        "stop_keepers" => on_stop_keepers(&line.id, &line.args, hub, writer, web),
        "prompt_history" => answer(
            writer,
            hub,
            &line.id,
            crate::prompt_history::answer(&hub.home, &line.args).map(Some),
        ),
        "feed" => {
            let accepted = line.args.is_empty();
            on_feed(&line.id, &line.args, hub, writer, closer, &mut remote.fed);
            hub.complete_command(writer, &line.id.0, accepted);
        }
        "dismiss" => answer(writer, hub, &line.id, hub.feed.dismiss(&line.args)),
        "recent" => answer(
            writer,
            hub,
            &line.id,
            crate::feed::recent_for_hub(hub, &line.args),
        ),
        "sessions" => {
            // The hub's own writer and clock travel as one pair, and only
            // at debug: at info no callable is built and no stamp is taken.
            let timing = hub.diag.debugging().then(|| hub.diag.timings());
            match crate::sessions::answer(hub, &line.args, hub.clock.as_ref(), timing.as_ref()) {
                Ok(listed) => accept_listed(writer, hub, &line.id, &listed),
                Err(refused) => {
                    reject(writer, hub, Some(&line.id), &refused.code, &refused.message)
                }
            }
        }
        "archive" => answer(
            writer,
            hub,
            &line.id,
            crate::archive::archive(hub, &line.args),
        ),
        "delete" => match crate::delete::delete(hub, &line.args) {
            Ok(result) => answer(writer, hub, &line.id, Ok(result)),
            Err(refused) => {
                let mut payload = rejection(Some(&line.id), &refused.code(), refused.message());
                if let Some(held) = refused.held() {
                    payload.insert(
                        "held".to_owned(),
                        Value::Array(held.iter().cloned().map(Value::String).collect()),
                    );
                }
                send(writer, hub, HubEventKind::CommandRejected, payload);
            }
        },
        "prune" if hub.machine.is_some() => {
            answer(writer, hub, &line.id, crate::prune::prune(hub, &line.args))
        }
        "import" if hub.machine.is_some() => answer(
            writer,
            hub,
            &line.id,
            crate::machine::on_import(hub, &line.args),
        ),
        "directories" => answer(
            writer,
            hub,
            &line.id,
            crate::directories::directories(hub.environments.user_home().as_deref(), &line.args),
        ),
        "read_file" => answer(
            writer,
            hub,
            &line.id,
            crate::read_file::read_file(&hub.home, &line.args),
        ),
        command => {
            let message = format!("`{command}` is not a hub command.");
            reject(
                writer,
                hub,
                Some(&line.id),
                &ErrorCode::UnknownCommand,
                &message,
            );
        }
    }
}

pub(crate) struct Classified {
    pub(crate) id: CommandId,
    pub(crate) command: String,
    pub(crate) session_id: Option<String>,
    pub(crate) value: Value,
    pub(crate) args: Map<String, Value>,
}

/// `Err` carries `command_id` when the line had a string `id`.
pub(crate) fn classify(bytes: &[u8]) -> Result<Classified, Option<CommandId>> {
    let text = std::str::from_utf8(bytes).map_err(|_| None)?;
    let value: Value = serde_json::from_str(text).map_err(|_| None)?;
    let Some(map) = value.as_object() else {
        return Err(None);
    };
    let id = match map.get("id") {
        Some(Value::String(id)) => Some(CommandId(id.clone())),
        _ => None,
    };
    if map
        .keys()
        .any(|key| key != "id" && key != "command" && key != "session_id" && key != "args")
    {
        return Err(id);
    }
    let Some(id) = id else {
        return Err(None);
    };
    let Some(Value::String(command)) = map.get("command") else {
        return Err(Some(id));
    };
    let args = match map.get("args") {
        None => Map::new(),
        Some(Value::Object(args)) => args.clone(),
        Some(_) => return Err(Some(id)),
    };
    let session_id = match map.get("session_id") {
        None => None,
        Some(Value::String(session)) => Some(session.clone()),
        Some(_) => return Err(Some(id)),
    };
    Ok(Classified {
        id,
        command: command.clone(),
        session_id,
        value,
        args,
    })
}

#[derive(Default)]
struct PreSessionForwardState {
    pending: Option<String>,
    acknowledged: bool,
    cancelled: Option<bool>,
}

struct PreSessionForwarder {
    writer: Arc<Mutex<UnixStream>>,
    hub: Arc<Hub>,
    state: Mutex<PreSessionForwardState>,
}

impl PreSessionForwarder {
    fn deliver(&self, line: String) {
        let mut state = lock(&self.state);
        let cancelled = state.cancelled;
        match cancelled {
            Some(_) => {
                drop(state);
                self.log_line(&line, Severity::Warn);
            }
            None if state.acknowledged => {
                drop(state);
                self.write_line(&line);
            }
            None => state.pending = Some(line),
        }
    }

    fn acknowledged(&self) {
        let pending = {
            let mut state = lock(&self.state);
            state.acknowledged = true;
            state.pending.take()
        };
        if let Some(line) = pending {
            self.write_line(&line);
        }
    }

    fn cancel(&self, log_closed: bool) {
        let pending = {
            let mut state = lock(&self.state);
            state.cancelled = Some(log_closed);
            state.pending.take()
        };
        if log_closed && let Some(line) = pending {
            self.log_line(&line, Severity::Warn);
        }
    }

    fn reject_or_forward(&self) -> bool {
        let pending = {
            let mut state = lock(&self.state);
            state.cancelled = Some(false);
            state.pending.take()
        };
        if let Some(line) = pending {
            self.write_line(&line);
            true
        } else {
            false
        }
    }

    fn write_line(&self, line: &str) {
        let bytes = line.as_bytes();
        let mut writer = lock(&self.writer);
        let severity = match writer.write_all(bytes) {
            Ok(()) => Severity::Error,
            Err(_) => Severity::Warn,
        };
        drop(writer);
        self.log_line(line, severity);
    }

    fn log_line(&self, line: &str, severity: Severity) {
        let Ok(verdict) = serde_json::from_str::<contract::PreSessionExit>(line) else {
            return;
        };
        let error = verdict.payload.error;
        self.hub
            .diag
            .line(severity, None, error.code.name(), &error.message);
    }
}

/// Routes the hub-started `fork` command. Its `session_id` names the
/// source, not a session socket; malformed requests and sources without
/// a readable log are refused before the source or starter can be touched.
fn on_fork(
    id: &CommandId,
    source: Option<&str>,
    args: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
) {
    let Some(source) = source.and_then(|source| SessionId::parse(source).ok()) else {
        reject(
            writer,
            hub,
            Some(id),
            &ErrorCode::InvalidArguments,
            "The arguments do not fit this command.",
        );
        return;
    };
    let Some(workspace) = fork_workspace(args) else {
        reject(
            writer,
            hub,
            Some(id),
            &ErrorCode::InvalidArguments,
            "The arguments do not fit this command.",
        );
        return;
    };
    let Some((_, source_dir)) = crate::recent::lookup_logged(&hub.home, &source) else {
        reject(
            writer,
            hub,
            Some(id),
            &ErrorCode::SessionNotFound,
            "The source session could not be found.",
        );
        return;
    };
    let Some(seq) = log::last_line(&source_dir).and_then(|line| line.seq) else {
        reject(
            writer,
            hub,
            Some(id),
            &ErrorCode::LogCorrupt,
            "The source session has no readable last line.",
        );
        return;
    };
    match crate::start::run_fork(hub, workspace, &source, seq.0) {
        crate::start::Outcome::Accepted { session_id, .. } => {
            let result = CommandResult::Start { session_id };
            accept_result(
                writer,
                hub,
                id,
                serde_json::to_value(&result).unwrap_or(Value::Null),
            );
        }
        crate::start::Outcome::Rejected(refused) => {
            reject(writer, hub, Some(id), &refused.code, &refused.message);
        }
    }
}

/// `fork`'s only argument is an absolute workspace path.
fn fork_workspace(args: &Map<String, Value>) -> Option<&str> {
    if args.len() != 1 {
        return None;
    }
    let workspace = args.get("workspace")?.as_str()?;
    Path::new(workspace).is_absolute().then_some(workspace)
}

/// Answers `start` (`docs/invocation.md`, "What the hub speaks"). With
/// `content`, the answer comes first: the release entry is registered and
/// the `hub-first-prompt` thread started, unarmed, before the answer is
/// written, and its bound is armed only once the write returns, whether it
/// succeeded or not. So the prompt never precedes the answer, and a
/// release can only follow it.
fn on_start(
    id: &CommandId,
    args: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
) {
    let args = match start_args(args) {
        Ok(args) => args,
        Err(refused) => {
            reject(writer, hub, Some(id), &refused.code, &refused.message);
            return;
        }
    };
    let continues = args.continues;
    let forwarder = Arc::new(PreSessionForwarder {
        writer: Arc::clone(writer),
        hub: Arc::clone(hub),
        state: Mutex::new(PreSessionForwardState::default()),
    });
    let callback: Box<dyn FnOnce(String) + Send> = {
        let forwarder = Arc::clone(&forwarder);
        Box::new(move |line| forwarder.deliver(line))
    };
    let (session_id, held) = match start::run_with_pre_session_exit(
        hub,
        id,
        args.workspace,
        args.model,
        &args.overrides,
        &args.env,
        args.worktree,
        args.content,
        continues.as_ref(),
        args.supervised,
        Some(callback),
    ) {
        Outcome::Accepted { session_id, first } => (session_id, first),
        Outcome::Rejected(refused) => {
            if !forwarder.reject_or_forward() {
                reject(writer, hub, Some(id), &refused.code, &refused.message);
            }
            return;
        }
    };
    let first = match held {
        Some(held) => {
            let first = First::new(Arc::clone(&hub.tick));
            lock(relays)
                .awaiting
                .push((session_id.as_str().to_owned(), Arc::clone(&first)));
            if crate::first::later(hub, relays, *held, Arc::clone(&first)).is_err() {
                let forwarded = forwarder.reject_or_forward();
                crate::first::forget(relays, &first);
                let failed = start::io_failed(
                    hub,
                    &session_id,
                    start::Cause::FirstPromptHandoff,
                    "its first prompt could not be sent.",
                    None,
                );
                if !forwarded && let Outcome::Rejected(refused) = failed {
                    reject(writer, hub, Some(id), &refused.code, &refused.message);
                }
                return;
            }
            Some(first)
        }
        None => None,
    };
    let result = CommandResult::Start { session_id };
    let acknowledged = accept_result(
        writer,
        hub,
        id,
        serde_json::to_value(&result).unwrap_or(Value::Null),
    );
    if acknowledged {
        forwarder.acknowledged();
    } else {
        forwarder.cancel(true);
    }
    if let Some(first) = first {
        first.arm(hub.clock.now() + FIRST_PROMPT_WAIT);
    }
}

fn on_status(
    id: &CommandId,
    args: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
) {
    if !args.is_empty() {
        reject(
            writer,
            hub,
            Some(id),
            &ErrorCode::InvalidArguments,
            "The arguments do not fit this command.",
        );
        return;
    }
    let result = CommandResult::Status {
        running: true,
        fiber_version: hub.fiber_version.clone(),
        clients: hub.clients(),
        variables: hub.environments.get().variables(),
    };
    accept_result(
        writer,
        hub,
        id,
        serde_json::to_value(&result).unwrap_or(Value::Null),
    );
}

/// Ends the hub as SIGTERM does; with `sessions` true, first shuts down
/// every running session the hub knows of, each through its own
/// shutdown, then exits (`docs/invocation.md`, "What the hub speaks").
/// Any authenticated connection may send it. Without `sessions` the
/// answer carries the `command_id` only, on local and websocket paths,
/// and the hub ends at once. With `sessions` the answer carries
/// `{"sessions_stopped": N}`, or `command_rejected` `io_failed` naming
/// each session unconfirmed at the bound or the abort, and the hub exits
/// after answering. On a websocket the answer goes out behind the drain
/// barrier: a `hub-stop-out` thread writes under the connection writer
/// lock and shuts the bridge write side; the serving thread parks on the
/// tick until written and `web.drained()`, or `STOP_CLOSE_WAIT`. A
/// `sessions` that is not a boolean, an explicit null, or any unknown
/// key is `invalid_arguments` and the hub keeps running. Both paths write
/// the answer first, then store under the tick hold, then wake, so the
/// client always reads the acceptance before the exit closes its socket,
/// and a waiter that has checked and not yet parked cannot miss the
/// store. A waiter already parked wakes on the wake alone and may return
/// `Woken` once before the next pass sees the store.
fn on_stop(
    id: &CommandId,
    args: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    web: Option<&Arc<crate::port::Web>>,
) {
    let sessions = match stop_sessions(args) {
        Ok(sessions) => sessions,
        Err(()) => {
            reject(
                writer,
                hub,
                Some(id),
                &ErrorCode::InvalidArguments,
                "The arguments do not fit this command.",
            );
            return;
        }
    };
    if !sessions.unwrap_or(false) {
        let payload = Map::from_iter([("command_id".to_owned(), Value::String(id.0.clone()))]);
        match web {
            Some(web) => drain_web(hub, writer, web, HubEventKind::CommandAccepted, payload),
            None => {
                let _ = send(writer, hub, HubEventKind::CommandAccepted, payload);
            }
        }
        #[cfg(test)]
        if let Some(pause) = lock(&hub.bare_stop_pause).take() {
            pause();
        }
        hub.request_stop();
        hub.tick.wake();
        return;
    }
    let _answering = Answering::take(hub);
    hub.sessions_stopping.store(true, Ordering::SeqCst);
    hub.tick.wake();
    let outcome = crate::sessions_stop::run(hub);
    if hub.stop_requested() {
        #[cfg(test)]
        if let Some(hook) = lock(&hub.before_abort_answer).take() {
            hook();
        }
    }
    match outcome {
        crate::sessions_stop::Outcome::ListFailed => {
            let message = "The session list could not be read.";
            match web {
                Some(web) => drain_web(
                    hub,
                    writer,
                    web,
                    HubEventKind::CommandRejected,
                    rejection(Some(id), &ErrorCode::IoFailed, message),
                ),
                None => reject(writer, hub, Some(id), &ErrorCode::IoFailed, message),
            }
        }
        crate::sessions_stop::Outcome::Listed {
            confirmed,
            keepers,
            unconfirmed,
            unconfirmed_keepers,
        } if unconfirmed.is_empty() && unconfirmed_keepers.is_empty() => {
            let result = CommandResult::Stop {
                sessions_stopped: confirmed.len(),
                keepers_stopped: keepers.len(),
            };
            let result = serde_json::to_value(&result).unwrap_or(Value::Null);
            match web {
                Some(web) => {
                    let mut payload =
                        Map::from_iter([("command_id".to_owned(), Value::String(id.0.clone()))]);
                    payload.insert("result".to_owned(), result);
                    drain_web(hub, writer, web, HubEventKind::CommandAccepted, payload);
                }
                None => {
                    let _ = accept_result(writer, hub, id, result);
                }
            }
        }
        crate::sessions_stop::Outcome::Listed {
            confirmed: _,
            keepers: _,
            unconfirmed,
            unconfirmed_keepers,
        } => {
            let message = unconfirmed_message(&unconfirmed, &unconfirmed_keepers);
            match web {
                Some(web) => drain_web(
                    hub,
                    writer,
                    web,
                    HubEventKind::CommandRejected,
                    rejection(Some(id), &ErrorCode::IoFailed, &message),
                ),
                None => reject(writer, hub, Some(id), &ErrorCode::IoFailed, &message),
            }
        }
    }
    hub.request_stop();
    drop(_answering);
    hub.tick.wake();
}

/// Answers `stop_keepers` (`docs/invocation.md`, "What the hub
/// speaks"): stops exactly the named keepers through their stop,
/// bounded, and answers how many confirmed — without closing any
/// session and without exiting. An unknown key, a wrong type, an
/// explicit null or an empty array is refused `invalid_arguments`; a
/// keeper that answers the verify is left running and reported; one
/// whose socket is gone is skipped. The command stores nothing, so the
/// hub keeps running and keeps admitting binds after answering.
fn on_stop_keepers(
    id: &CommandId,
    args: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    web: Option<&Arc<crate::port::Web>>,
) {
    let ids = match stop_keepers_ids(args) {
        Ok(ids) => ids,
        Err(()) => {
            reject(
                writer,
                hub,
                Some(id),
                &ErrorCode::InvalidArguments,
                "The arguments do not fit this command.",
            );
            return;
        }
    };
    let _answering = Answering::take(hub);
    let outcome = crate::sessions_stop::stop_keepers(hub, &ids);
    if hub.stop_requested() {
        #[cfg(test)]
        if let Some(hook) = lock(&hub.before_abort_answer).take() {
            hook();
        }
    }
    if !outcome.live.is_empty() || !outcome.unconfirmed.is_empty() {
        let message = unconfirmed_message(&outcome.live, &outcome.unconfirmed);
        match web {
            Some(web) => drain_web(
                hub,
                writer,
                web,
                HubEventKind::CommandRejected,
                rejection(Some(id), &ErrorCode::IoFailed, &message),
            ),
            None => reject(writer, hub, Some(id), &ErrorCode::IoFailed, &message),
        }
    } else {
        let result = CommandResult::StopKeepers {
            keepers_stopped: outcome.confirmed.len(),
        };
        let result = serde_json::to_value(&result).unwrap_or(Value::Null);
        match web {
            Some(web) => {
                let mut payload =
                    Map::from_iter([("command_id".to_owned(), Value::String(id.0.clone()))]);
                payload.insert("result".to_owned(), result);
                drain_web(hub, writer, web, HubEventKind::CommandAccepted, payload);
            }
            None => {
                let _ = accept_result(writer, hub, id, result);
            }
        }
    }
    drop(_answering);
    hub.tick.wake();
}

/// The `keepers` request: exactly one `keepers` key holding a nonempty
/// array of session ids. An explicit null, a wrong type, an unknown
/// key, an empty array or an id no session socket can have is `Err`:
/// the caller refuses it `invalid_arguments` and the hub keeps
/// running. There is no bare form: unlike `stop`, no hub-exit default
/// waits behind it.
fn stop_keepers_ids(args: &Map<String, Value>) -> Result<Vec<SessionId>, ()> {
    if args.len() != 1 {
        return Err(());
    }
    let Some(Value::Array(keepers)) = args.get("keepers") else {
        return Err(());
    };
    if keepers.is_empty() {
        return Err(());
    }
    let mut ids = Vec::new();
    for keeper in keepers {
        let Value::String(id) = keeper else {
            return Err(());
        };
        let Ok(id) = SessionId::parse(id) else {
            return Err(());
        };
        ids.push(id);
    }
    Ok(ids)
}

/// The `sessions` request: `None` when absent (a bare stop), `Some`
/// when exactly one `sessions` boolean key. A `sessions` that is not a
/// boolean, an explicit null, or any unknown key is `Err`: the caller
/// refuses it `invalid_arguments` and the hub keeps running.
fn stop_sessions(args: &Map<String, Value>) -> Result<Option<bool>, ()> {
    if args.is_empty() {
        return Ok(None);
    }
    if contains_null(&Value::Object(args.clone())) {
        return Err(());
    }
    if args.len() != 1 {
        return Err(());
    }
    match args.get("sessions") {
        Some(Value::Bool(sessions)) => Ok(Some(*sessions)),
        _ => Err(()),
    }
}

/// What a partial sessions stop tells the asker: `io_failed` naming each
/// session unconfirmed at the bound or the abort, in id order, with each
/// unconfirmed keeper appended after a semicolon, in id order. With no
/// session unconfirmed, the keepers take the leading part in the same
/// singular/plural shape.
fn unconfirmed_message(unconfirmed: &[SessionId], keepers: &[SessionId]) -> String {
    let ids: Vec<&str> = unconfirmed.iter().map(|id| id.as_str()).collect();
    let held: Vec<&str> = keepers.iter().map(|id| id.as_str()).collect();
    if ids.is_empty() {
        return match held.as_slice() {
            [only] => format!("Keeper {only} is still running."),
            _ => format!("Keepers {} are still running.", held.join(", ")),
        };
    }
    let sessions = match ids.as_slice() {
        [only] => format!("Session {only} is still running."),
        _ => format!("Sessions {} are still running.", ids.join(", ")),
    };
    match held.as_slice() {
        [] => sessions,
        [only] => format!("{sessions}; keeper {only} still running."),
        _ => format!("{sessions}; keepers {} still running.", held.join(", ")),
    }
}

/// A `stop` with `sessions`, or a `stop_keepers`, now answering: the
/// Signal arm aborts the loop only while one is held, and waits only
/// for its flush. Held across the answer and, on a websocket, its
/// drain barrier: the drop's wake ends the arm's flush wait.
struct Answering<'a> {
    hub: &'a Hub,
}

impl<'a> Answering<'a> {
    fn take(hub: &'a Hub) -> Self {
        hub.sessions_answering.fetch_add(1, Ordering::SeqCst);
        Self { hub }
    }
}

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        self.hub.sessions_answering.fetch_sub(1, Ordering::SeqCst);
        self.hub.tick.wake();
    }
}

/// Writes one stop answer on a websocket behind the drain barrier: a
/// `hub-stop-out` thread writes under the connection writer lock and
/// shuts the bridge write side, so the pump forwards the answer, then
/// its close, then drains; the serving thread parks on the tick until
/// written and `web.drained()`, or `STOP_CLOSE_WAIT`.
fn drain_web(
    hub: &Hub,
    writer: &Arc<Mutex<UnixStream>>,
    web: &Arc<crate::port::Web>,
    kind: HubEventKind,
    payload: Map<String, Value>,
) {
    let written = Arc::new(AtomicBool::new(false));
    let line = Arc::new(line(hub, kind, payload));
    let wrote = spawn(hub, "hub-stop-out", {
        let writer = Arc::clone(writer);
        let written = Arc::clone(&written);
        let tick = Arc::clone(&hub.tick);
        let line = Arc::clone(&line);
        move || {
            let mut writer = lock(&writer);
            support::framing::write_line(&mut *writer, &line).unwrap_or(());
            writer.shutdown(Shutdown::Write).unwrap_or(());
            written.store(true, Ordering::SeqCst);
            tick.wake();
        }
    });
    if wrote.is_err() {
        // A thread that cannot be spawned writes on the serving thread:
        // the answer still goes out before the exit.
        let mut writer = lock(writer);
        support::framing::write_line(&mut *writer, &line).unwrap_or(());
        writer.shutdown(Shutdown::Write).unwrap_or(());
        written.store(true, Ordering::SeqCst);
    }
    let end = hub.clock.now() + crate::port::STOP_CLOSE_WAIT;
    hub.tick.wait_for(&*hub.clock, &mut |now| {
        if written.load(Ordering::SeqCst) && web.drained() {
            return crate::tick::Wait::Done;
        }
        if now >= end {
            return crate::tick::Wait::Done;
        }
        crate::tick::Wait::Until(Some(end))
    });
}

/// Answers `placeholder_env` with the hub's captured values for the
/// requested placeholder variable names, absent names omitted: the names
/// cross, never the whole environment, and the values are never logged.
fn on_placeholder_env(
    id: &CommandId,
    args: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
) {
    let Some(names) = placeholder_names(args) else {
        reject(
            writer,
            hub,
            Some(id),
            &ErrorCode::InvalidArguments,
            "The arguments do not fit this command.",
        );
        return;
    };
    let environment = hub.environments.get();
    let mut values = std::collections::BTreeMap::new();
    for name in &names {
        if let Some(value) = environment.value(name) {
            values.insert(name.clone(), value);
        }
    }
    let result = CommandResult::PlaceholderEnv { values };
    accept_result(
        writer,
        hub,
        id,
        serde_json::to_value(&result).unwrap_or(Value::Null),
    );
}

/// The requested placeholder variable names: `names`, an array of
/// strings, and no other key. A missing or misshaped `names`, an extra
/// key or an explicit `null` is `None`.
fn placeholder_names(args: &Map<String, Value>) -> Option<Vec<String>> {
    if contains_null(&Value::Object(args.clone())) {
        return None;
    }
    if args.len() != 1 {
        return None;
    }
    let names = args.get("names")?;
    let names = names.as_array()?;
    names
        .iter()
        .map(|name| name.as_str().map(str::to_owned))
        .collect()
}

/// `start`'s `args`: `workspace` (required string), `env` (optional array
/// of `NAME=value` pairs, validated before starting a session), `model`
/// (optional string), `overrides` (optional array of strings, each one a
/// `key=value` the session takes as `-c`), `worktree` (optional boolean,
/// absent is false), `continues` (optional string, the id of the session
/// whose worktree the new session runs in), `supervised` (optional
/// boolean, absent is false: the session is driven by a program),
/// `content` (optional, passed through as JSON once it fits `prompt`'s
/// `content`). A wrong, missing or extra key, or an explicit `null`, is
/// `InvalidArguments`.
struct StartArgs<'a> {
    workspace: &'a str,
    model: Option<&'a str>,
    overrides: Vec<&'a str>,
    env: Vec<&'a str>,
    worktree: bool,
    continues: Option<SessionId>,
    supervised: bool,
    content: Option<&'a Value>,
}

fn invalid_start_arguments(message: impl Into<String>) -> Refused {
    Refused {
        code: ErrorCode::InvalidArguments,
        message: message.into(),
    }
}

fn start_args(args: &Map<String, Value>) -> Result<StartArgs<'_>, Refused> {
    let invalid = || invalid_start_arguments("The arguments do not fit this command.");
    if contains_null(&Value::Object(args.clone())) {
        return Err(invalid());
    }
    if args.keys().any(|key| {
        key != "workspace"
            && key != "env"
            && key != "model"
            && key != "overrides"
            && key != "worktree"
            && key != "continues"
            && key != "supervised"
            && key != "content"
    }) {
        return Err(invalid());
    }
    let workspace = args
        .get("workspace")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let model = match args.get("model") {
        None => None,
        Some(Value::String(model)) => Some(model.as_str()),
        Some(_) => return Err(invalid()),
    };
    let overrides = match args.get("overrides") {
        None => Vec::new(),
        Some(Value::Array(items)) => {
            let mut overrides = Vec::with_capacity(items.len());
            for item in items {
                overrides.push(item.as_str().ok_or_else(invalid)?);
            }
            overrides
        }
        Some(_) => return Err(invalid()),
    };
    let env = match args.get("env") {
        None => Vec::new(),
        Some(Value::Array(items)) => {
            let mut env = Vec::with_capacity(items.len());
            let mut names = HashSet::with_capacity(items.len());
            for item in items {
                let Some(pair) = item.as_str() else {
                    return Err(invalid());
                };
                let Some((name, value)) = pair.split_once('=') else {
                    return Err(invalid_start_arguments(
                        "Each environment entry must have the form NAME=value.",
                    ));
                };
                if name.is_empty() {
                    return Err(invalid_start_arguments(
                        "Each environment entry must name a variable.",
                    ));
                }
                if name.contains('\0') {
                    return Err(invalid_start_arguments(
                        "Environment variable names cannot contain NUL.",
                    ));
                }
                if value.contains('\0') {
                    return Err(invalid_start_arguments(format!(
                        "The value for environment variable {name:?} cannot contain NUL."
                    )));
                }
                if !names.insert(name) {
                    return Err(invalid_start_arguments(format!(
                        "The environment variable {name:?} is duplicated."
                    )));
                }
                env.push(pair);
            }
            env
        }
        Some(_) => return Err(invalid()),
    };
    let worktree = match args.get("worktree") {
        None => false,
        Some(Value::Bool(worktree)) => *worktree,
        Some(_) => return Err(invalid()),
    };
    let continues = match args.get("continues") {
        None => None,
        Some(Value::String(continues)) => Some(SessionId::parse(continues).map_err(|_| invalid())?),
        Some(_) => return Err(invalid()),
    };
    let supervised = match args.get("supervised") {
        None => false,
        Some(Value::Bool(supervised)) => *supervised,
        Some(_) => return Err(invalid()),
    };
    let content = args.get("content");
    if let Some(content) = content
        && serde_json::from_value::<Vec<SentPart>>(content.clone()).is_err()
    {
        return Err(invalid());
    }
    Ok(StartArgs {
        workspace,
        model,
        overrides,
        env,
        worktree,
        continues,
        supervised,
        content,
    })
}

pub(crate) fn accept_result(
    writer: &Arc<Mutex<UnixStream>>,
    hub: &Hub,
    id: &CommandId,
    result: Value,
) -> bool {
    let mut payload = Map::new();
    payload.insert("command_id".to_owned(), Value::String(id.0.clone()));
    payload.insert("result".to_owned(), result);
    send(writer, hub, HubEventKind::CommandAccepted, payload)
}

/// [`accept_result`] for a result that writes itself into the line, with
/// no `Value` tree of it.
fn accept_listed(
    writer: &Arc<Mutex<UnixStream>>,
    hub: &Hub,
    id: &CommandId,
    result: &impl Serialize,
) {
    #[derive(Serialize)]
    struct Accepted<'a, T> {
        command_id: &'a str,
        result: &'a T,
    }
    let payload = Accepted {
        command_id: &id.0,
        result,
    };
    let accounting = Map::from_iter([("command_id".to_owned(), Value::String(id.0.clone()))]);
    let kind = HubEventKind::CommandAccepted;
    write_counted(writer, hub, kind, payload, &accounting);
}

/// Why a hub command is rejected: its code and Fiber's own sentence.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refused {
    /// The rejection code.
    pub(crate) code: ErrorCode,
    /// What the client is told.
    pub(crate) message: String,
}

/// One admitted bind: decrements `inflight_binds` on drop, then wakes
/// the tick, so a sessions stop parked in its zero-wait sees the count
/// reach zero. Dropping follows the bind on every path: on any arm but
/// `Connected`, after `started.kill()`.
pub(crate) struct Admitted<'a> {
    hub: &'a Hub,
}

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        self.hub.inflight_binds.fetch_sub(1, Ordering::SeqCst);
        self.hub.tick.wake();
    }
}

/// Why a start, resume or rewind is refused while a sessions stop runs:
/// `io_failed`, with the sentence every stopping refusal carries.
pub(crate) fn stopping() -> Refused {
    Refused {
        code: ErrorCode::IoFailed,
        message: "the hub is stopping.".to_owned(),
    }
}

pub(crate) fn reject(
    writer: &Arc<Mutex<UnixStream>>,
    hub: &Hub,
    id: Option<&CommandId>,
    code: &ErrorCode,
    message: &str,
) {
    send(
        writer,
        hub,
        HubEventKind::CommandRejected,
        rejection(id, code, message),
    );
}

/// A `command_rejected` payload for `code` and `message`, with `id` when
/// one was readable: the port answers refusals the same way.
pub(crate) fn rejection(
    id: Option<&CommandId>,
    code: &ErrorCode,
    message: &str,
) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert(
        "code".to_owned(),
        serde_json::to_value(code).unwrap_or(Value::String("io_failed".to_owned())),
    );
    if let Some(id) = id {
        payload.insert("command_id".to_owned(), Value::String(id.0.clone()));
    }
    payload.insert("message".to_owned(), Value::String(message.to_owned()));
    payload
}

pub(crate) fn send(
    writer: &Arc<Mutex<UnixStream>>,
    hub: &Hub,
    kind: HubEventKind,
    payload: Map<String, Value>,
) -> bool {
    // `response_written` reads only these ids. They are taken here, so the
    // payload, a whole listing at its largest, moves into the line uncopied.
    let mut accounting = Map::new();
    for key in ["command_id", "session_id"] {
        if let Some(Value::String(id)) = payload.get(key) {
            accounting.insert(key.to_owned(), Value::String(id.clone()));
        }
    }
    write_counted(writer, hub, kind, payload, &accounting)
}

/// Writes one line, then completes the command `accounting` names.
fn write_counted(
    writer: &Arc<Mutex<UnixStream>>,
    hub: &Hub,
    kind: HubEventKind,
    payload: impl Serialize,
    accounting: &Map<String, Value>,
) -> bool {
    let bytes = line(hub, kind.clone(), payload);
    let mut guard = lock(writer);
    let written = support::framing::write_line(&mut *guard, &bytes).is_ok();
    drop(guard);
    if written {
        hub.response_written(writer, kind, accounting);
    }
    written
}

/// Serialises one hub line, without its trailing newline: the port sends
/// it as one websocket text message.
pub(crate) fn line(hub: &Hub, kind: HubEventKind, payload: impl Serialize) -> Vec<u8> {
    let line = HubLine {
        kind,
        ts: wall_ms(hub.clock.wall()),
        schema_version: SCHEMA_VERSION,
        payload,
    };
    serde_json::to_vec(&line).unwrap_or_default()
}

/// Whether `value` holds an explicit `null`: an optional key is absent,
/// never `null`.
// exempted: every explicit null this scan rejects is rejected again in
// `start_args` below: `workspace`, `model`, `overrides`, `worktree`,
// `continues` and `supervised` take no null through their typed checks,
// and `content` must parse as
// `Vec<SentPart>`, whose fields are all required strings. Forcing this
// scan to false changes no answer `start` gives.
#[cfg_attr(false, mutants::skip)]
fn contains_null(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.iter().any(contains_null),
        Value::Object(map) => map.values().any(contains_null),
        Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

pub(crate) fn spawn(
    hub: &Hub,
    name: &str,
    run: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    #[cfg(not(test))]
    let _ = hub;
    #[cfg(test)]
    if lock(&hub.fail_spawn).as_deref() == Some(name) {
        return Err(std::io::Error::other(format!(
            "the test refused to spawn {name}"
        )));
    }
    std::thread::Builder::new()
        .name(name.into())
        .spawn(run)
        .map(|_| ())
}

pub(crate) use support::lock;

/// Tests only: fires the hub's one-shot `on_retry_contended` signal when
/// `guard` is already held, before the caller blocks on it. A free guard
/// fires nothing. It proves a competing old-exit callback reached the
/// shared retry decision point while the first retry still runs.
#[cfg(test)]
pub(crate) fn probe_retry_contention(hub: &Hub, guard: &Mutex<()>) {
    if guard.try_lock().is_err()
        && let Some(fire) = lock(&hub.on_retry_contended).take()
    {
        fire();
    }
}

/// Locks an opener gate in tests, signaling only after `try_lock` proves
/// another opener still holds it. It serializes the two `race_openers`
/// jobs: the first holds its gate through reach-and-connect while the
/// second signals contention and blocks. No outside seam stages two
/// openers onto one session gate on demand.
#[cfg(test)]
pub(crate) fn lock_gate<'a>(
    gate: &'a Mutex<()>,
    blocked: Option<Box<dyn FnOnce() + Send>>,
) -> std::sync::MutexGuard<'a, ()> {
    match gate.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::WouldBlock) => {
            if let Some(blocked) = blocked {
                blocked();
            }
            lock(gate)
        }
        Err(std::sync::TryLockError::Poisoned(_)) => lock(gate),
    }
}

#[cfg(test)]
#[path = "connection_tests.rs"]
mod tests;
