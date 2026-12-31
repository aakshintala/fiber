//! The keeper process (`docs/tools.md`, "The keeper"). No providers or hooks.

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use contract::SessionId;
use contract::clock::{Clock, Wake};
use contract::events::EventKind;
use contract::keeper::{Exit, FromKeeper, KeptJob, Spawn, Stream, ToKeeper};
use jobs::keeper::{Step, Supervisor};
use log::Log;
use rustix::process::Signal;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Appends one takeover marker to the held log. A failed append stops the
/// log like any other failed write, and the takeover carries on: the error
/// is bound to a name and dropped because the log is already stopped, and
/// the keeper's next durable append reports it through the path it already
/// has.
fn append_marker(log: &Log, event: contract::events::Event) {
    if let Err(error) = log
        .append(&event, None, None)
        .map_err(|error| io::Error::other(error.to_string()))
    {
        // The log is already stopped, and the next durable append reports it.
        drop(error);
    }
}

/// How long after a crash the keeper holds its jobs before stopping them
/// shutdown-style (`docs/tools.md`, "The keeper").
const KEEPER_BOUND: Duration = Duration::from_secs(7_200);

/// The keeper's post-crash hold bound: 2 hours, or the debug-only
/// millisecond hook when it parses. Release builds always enforce 2 hours.
#[cfg(debug_assertions)]
fn keeper_bound() -> Duration {
    std::env::var("FIBER_KEEPER_BOUND_MS")
        .ok()
        .and_then(|text| text.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(KEEPER_BOUND)
}

/// The keeper's post-crash hold bound: 2 hours.
#[cfg(not(debug_assertions))]
fn keeper_bound() -> Duration {
    KEEPER_BOUND
}

/// The exact bytes `fiber stop` and `/close all` write on a crashed
/// session's socket to stop its keeper (`docs/invocation.md`, "Commands and
/// flags"). Only this line acts; anything else is dropped unread, so a
/// probe's read sees EOF exactly as before.
const CRASHED_STOP_LINE: &str = "{\"shutdown\":true}";

enum Sink {
    Control,
    Hold(Vec<(Stream, Vec<u8>)>),
    Files {
        /// `None` once the file failed: every stream writing to it is
        /// skipped, while a separate healthy errors file keeps
        /// receiving stderr. `errors_declared` remembers a declared
        /// errors file, so its death discards stderr instead of
        /// falling back to the output file.
        output: Option<File>,
        errors: Option<File>,
        errors_declared: bool,
    },
    Discard,
}
struct Adoption {
    output: PathBuf,
    errors: Option<PathBuf>,
    lines: bool,
}
struct State {
    sink: Sink,
    adoption: Option<Adoption>,
    count: u64,
    cap: u64,
    timed_out: bool,
    output_cap: bool,
    write_failure: Option<(PathBuf, io::Error)>,
    stopping: Option<Instant>,
    ended: bool,
    readers: usize,
    seq: u64,
}
struct Process {
    pgid: u32,
    state: Mutex<State>,
    cv: Condvar,
    input: Option<contract::jobs::Input>,
    _lifeline: Option<UnixStream>,
}
impl Wake for Process {
    fn wake(&self) {
        let mut state = lock(&self.state);
        state.seq = state.seq.wrapping_add(1);
        self.cv.notify_all();
    }
}
// The socket belongs to this writer. Unlink before Log's field drop clears
// the label and releases the session lock (`docs/state.md`, "What each part holds").
struct HeldLog {
    socket: PathBuf,
    log: Log,
}

impl Drop for HeldLog {
    fn drop(&mut self) {
        std::fs::remove_file(&self.socket).unwrap_or(());
    }
}

/// The socket the keeper accepts resuming sessions on while it holds the log.
struct Listening {
    stop: Arc<AtomicBool>,
    socket: PathBuf,
}

/// Kills the handle for the failed file: stdout always writes the output
/// file; stderr writes the errors file when the job declared one, else
/// the output file. A separate healthy file keeps its stream; a declared
/// but dead errors file discards stderr instead of falling back.
/// `destinations` is always `Some` here: `files()` builds `Sink::Files`
/// only for an adopted process, and the reader passes `None` only when
/// there is no adoption, where the sink is never `Files` and there is
/// nothing to kill.
fn fail_handle(
    sink: &mut Sink,
    destinations: Option<(PathBuf, Option<PathBuf>)>,
    failed: Option<PathBuf>,
) {
    let (Some((output, errors)), Some(failed)) = (destinations, failed) else {
        return;
    };
    let errors_path = errors.as_deref().unwrap_or(&output);
    if let Sink::Files {
        output: live_output,
        errors: live_errors,
        errors_declared,
    } = sink
    {
        if failed == output {
            *live_output = None;
        }
        if failed == *errors_path {
            *live_errors = None;
            *errors_declared = true;
        }
    }
}

/// A candidate that asked for the handover and awaits the serialized decision.
struct Candidate {
    ticket: u64,
    stream: UnixStream,
}

/// The predecessor closes the lifeline before the kernel releases its flock.
/// The five-second limit is not a measured value.
pub(crate) const TAKEOVER_LOCK_WAIT: Duration = Duration::from_secs(5);
pub(super) const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(1);

/// Test-only pause and notification points, each with the race it forces.
#[cfg(test)]
#[derive(Default)]
struct Hooks {
    /// Runs just before a recovery opens the log, so a test decides which
    /// of two recoveries reaches the lock first (the lock-loss race).
    before_open: Option<Box<dyn Fn() + Send + Sync>>,
    /// Injects an accept error, when set, to test the acceptor's backoff.
    accept_error: Option<Box<dyn Fn() -> Option<io::ErrorKind> + Send + Sync>>,
    /// Runs once a recovery holds the log and accepts candidates.
    held: Option<Box<dyn Fn() + Send + Sync>>,
    /// Runs after a takeover opens the log and before it appends its start
    /// record, so a test fails that append.
    #[allow(clippy::type_complexity, reason = "the hook takes the just-opened log")]
    before_start_append: Option<Box<dyn Fn(&Log) + Send + Sync>>,
    /// Runs after a takeover appends its start record and before it binds,
    /// so a test lands keeper death in that window.
    before_bind: Option<Box<dyn Fn() + Send + Sync>>,
    /// Runs after a candidate registered and before it contends for the log,
    /// so a test lands the last job's exit in that window.
    registered: Option<Box<dyn Fn() + Send + Sync>>,
    /// Runs once a candidate holds the log, before it decides, so a test
    /// reads what had happened by then.
    acquired: Option<Box<dyn Fn() + Send + Sync>>,
    /// Runs immediately before a handover switches each job's sink from its
    /// files to the session, so a test lands a write in that window.
    before_switch: Option<Box<dyn Fn() + Send + Sync>>,
    /// Runs once a runner stores its first output write failure, so a test
    /// waits on the store instead of spinning on the runner's state.
    write_failed: Option<Box<dyn Fn() + Send + Sync>>,
    /// Runs as a bound watcher ends, with its generation.
    watcher_done: Option<Box<dyn Fn(u64) + Send + Sync>>,
}

struct Runtime {
    home: PathBuf,
    id: SessionId,
    clock: Arc<dyn Clock>,
    out: Mutex<UnixStream>,
    /// Whether the active session-control connection is live. Access is
    /// serialized with `out`, including handover replacement.
    control_active: AtomicBool,
    log: Mutex<Option<HeldLog>>,
    supervisor: Mutex<Supervisor>,
    processes: Mutex<BTreeMap<String, Arc<Process>>>,
    logged: Mutex<HashSet<String>>,
    done: mpsc::Sender<io::Result<()>>,
    listening: Mutex<Option<Listening>>,
    candidate: Mutex<Option<Candidate>>,
    tickets: AtomicU64,
    /// The current takeover's generation: a bound watcher acts only while it
    /// still holds this value, and a handover moves it on.
    bound: AtomicU64,
    watcher: Mutex<Option<Arc<support::clock::Parker>>>,
    #[cfg(test)]
    hooks: Hooks,
}
fn session_peer_is_live(stream: &UnixStream) -> bool {
    let mut byte = [0];
    match rustix::net::recv(
        stream,
        &mut byte,
        rustix::net::RecvFlags::PEEK.union(rustix::net::RecvFlags::DONTWAIT),
    ) {
        Ok((0, _)) => false,
        Ok((_, _)) => true,
        Err(error) => error == rustix::io::Errno::AGAIN,
    }
}

// A session may die with starts queued or replies unread. Losing its
// control transport must not bypass the lifeline's crash/shutdown decision.
fn disconnected(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            | io::ErrorKind::UnexpectedEof
    )
}

impl Runtime {
    fn new(
        home: PathBuf,
        id: SessionId,
        clock: Arc<dyn Clock>,
        out: UnixStream,
        done: mpsc::Sender<io::Result<()>>,
        #[cfg(test)] hooks: Hooks,
    ) -> Arc<Self> {
        Arc::new(Self {
            home,
            id,
            clock,
            out: Mutex::new(out),
            control_active: AtomicBool::new(true),
            log: Mutex::new(None),
            supervisor: Mutex::new(Supervisor::new()),
            processes: Mutex::new(BTreeMap::new()),
            logged: Mutex::new(HashSet::new()),
            done,
            listening: Mutex::new(None),
            candidate: Mutex::new(None),
            tickets: AtomicU64::new(0),
            bound: AtomicU64::new(0),
            watcher: Mutex::new(None),
            #[cfg(test)]
            hooks,
        })
    }

    fn watch_lifeline(self: &Arc<Self>, mut lifeline: UnixStream) {
        let runtime = Arc::clone(self);
        let _spawned = thread::Builder::new()
            .name("keeper-lifeline".to_owned())
            .spawn(move || {
                loop {
                    let mut request = [0; contract::keeper::LIFELINE_QUERY.len()];
                    match lifeline.read_exact(&mut request) {
                        Ok(()) => {}
                        Err(_) => return,
                    }
                    let mut reply = [b'N', 0, 0, 0, 0];
                    {
                        let out = lock(&runtime.out);
                        if request == *contract::keeper::LIFELINE_QUERY
                            && runtime.control_active.load(Ordering::Acquire)
                            && let Ok(peer_pid) = support::peer::peer_pid(&out)
                            && session_peer_is_live(&out)
                        {
                            reply[0] = b'P';
                            reply[1..].copy_from_slice(&peer_pid.0.to_le_bytes());
                        }
                        if lifeline.write_all(&reply).is_err() {
                            return;
                        }
                    }
                }
            });
    }

    fn send(&self, line: FromKeeper) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&line)?;
        bytes.push(b'\n');
        match lock(&self.out).write_all(&bytes) {
            Err(error) if disconnected(&error) => Ok(()),
            result => result,
        }
    }

    fn decide(
        self: &Arc<Self>,
        choose: impl FnOnce(&mut Supervisor) -> Vec<Step>,
    ) -> io::Result<()> {
        let mut log = lock(&self.log);
        let steps = choose(&mut lock(&self.supervisor));
        self.apply(&mut log, steps)
    }

    fn apply(self: &Arc<Self>, log: &mut Option<HeldLog>, steps: Vec<Step>) -> io::Result<()> {
        for step in steps {
            match step {
                Step::Stop { id } => {
                    if let Some(process) = lock(&self.processes).get(&id) {
                        self.stop(process);
                    }
                }
                Step::HoldLog => {
                    let Some((_, dir)) = log::find_session(&self.home, &self.id) else {
                        let steps = lock(&self.supervisor).lock_lost();
                        return self.apply(log, steps);
                    };
                    let sessions = dir
                        .parent()
                        .ok_or_else(|| io::Error::other("session has no parent"))?;
                    #[cfg(test)]
                    if let Some(pause) = &self.hooks.before_open {
                        pause();
                    }
                    let until = self.clock.now() + TAKEOVER_LOCK_WAIT;
                    let _waiting = support::clock::waiting("keeper.takeover", until);
                    match Log::open_as_takeover(
                        sessions,
                        self.id.clone(),
                        Arc::clone(&self.clock),
                        &format!("keeper {}", std::process::id()),
                        until,
                    ) {
                        Ok(Some(held)) => {
                            #[cfg(test)]
                            if let Some(hook) = &self.hooks.before_start_append {
                                hook(&held);
                            }
                            let completed = log::read(&dir)
                                .map_err(|error| io::Error::other(error.to_string()))?;
                            *lock(&self.logged) = completed
                                .into_iter()
                                .filter(|line| line.kind() == EventKind::JobCompleted)
                                .filter_map(|line| {
                                    line.payload
                                        .get("job_id")
                                        .and_then(|value| value.as_str())
                                        .map(str::to_owned)
                                })
                                .collect();
                            append_marker(
                                &held,
                                contract::events::Event::KeeperStarted(contract::events::Empty {}),
                            );
                            #[cfg(test)]
                            if let Some(pause) = &self.hooks.before_bind {
                                pause();
                            }
                            let (socket, listener) = doors::bind(&self.home, &dir)
                                .map_err(|error| io::Error::other(error.to_string()))?;
                            *log = Some(HeldLog {
                                socket: socket.clone(),
                                log: held,
                            });
                            self.listen(socket, listener);
                            if let Some(log) = log.as_ref() {
                                append_marker(
                                    &log.log,
                                    contract::events::Event::KeeperBound(
                                        contract::events::Empty {},
                                    ),
                                );
                            }
                            self.files()?;
                            #[cfg(test)]
                            if let Some(held) = &self.hooks.held {
                                held();
                            }
                        }
                        Ok(None) | Err(log::Error::Held { .. }) => {
                            self.discard();
                            let steps = lock(&self.supervisor).lock_lost();
                            return self.apply(log, steps);
                        }
                        Err(error) => return Err(io::Error::other(error.to_string())),
                    }
                }
                Step::WriteJobCompleted {
                    job_id,
                    exit,
                    unless_logged,
                    ..
                } => {
                    if unless_logged && lock(&self.logged).contains(&job_id.0) {
                        continue;
                    }
                    if let Some(log) = log.as_ref() {
                        log.log
                            .append(
                                &contract::events::Event::JobCompleted(tools::kept_end(
                                    job_id, &exit,
                                )),
                                None,
                                None,
                            )
                            .map_err(|error| io::Error::other(error.to_string()))?;
                    }
                }
                Step::WriteKeeperTimeout { job_id, exit, .. } => {
                    if lock(&self.logged).contains(&job_id.0) {
                        continue;
                    }
                    if let Some(log) = log.as_ref() {
                        // The timeout end is selected before the write
                        // override, so `kept_end` must not apply it on this
                        // path: strip the stored failure, overwrite the
                        // timeout status and error, then invoke the shared
                        // helper once so a stored failure stays reported as
                        // `failed` `io_failed` with `replaced end:
                        // keeper_timeout`.
                        let mut without_failure = exit.clone();
                        without_failure.output_write_failure = None;
                        let mut completed = tools::kept_end(job_id, &without_failure);
                        completed.status = contract::events::Outcome::Failed;
                        completed.error = Some(contract::shapes::Failure {
                            code: contract::ErrorCode::KeeperTimeout,
                            message: "The session stayed gone for 2 hours after a crash, so its keeper stopped the job.".into(),
                            retry_after_ms: None,
                            provider: None,
                        });
                        if let Some(path) = &exit.output_write_failure {
                            completed.error = Some(tools::override_write_failure(
                                tools::ReplacedEnd::KeeperTimeout,
                                path,
                                false,
                            ));
                        }
                        log.log
                            .append(
                                &contract::events::Event::JobCompleted(completed),
                                None,
                                None,
                            )
                            .map_err(|error| io::Error::other(error.to_string()))?;
                    }
                }
                Step::Exit => {
                    self.discard();
                    self.release(log);
                    // A candidate still waiting for its answer learns the
                    // keeper holds nothing: the log is already released.
                    if let Some(candidate) = lock(&self.candidate).take() {
                        let mut stream = &candidate.stream;
                        match write_frame(
                            &mut stream,
                            &FromKeeper::Handover {
                                running: Vec::new(),
                            },
                        ) {
                            Ok(()) | Err(_) => {}
                        }
                    }
                    match self.done.send(Ok(())) {
                        Ok(()) | Err(_) => {}
                    }
                }
            }
        }
        Ok(())
    }

    fn discard(&self) {
        for process in lock(&self.processes).values() {
            lock(&process.state).sink = Sink::Discard;
        }
    }

    fn files(&self) -> io::Result<()> {
        // One job's bad file never stops the keeper ending every other
        // job: each process stores its own first path-bearing failure,
        // discards every stream writing to that file, and the sweep
        // moves on and returns `Ok(())`.
        for process in lock(&self.processes).values() {
            let mut state = lock(&process.state);
            let old = std::mem::replace(&mut state.sink, Sink::Discard);
            let Some(adoption) = state.adoption.as_ref() else {
                continue;
            };
            let output_path = adoption.output.clone();
            let errors_path = adoption.errors.clone();
            let output = match OpenOptions::new().append(true).open(&output_path) {
                Ok(file) => Some(file),
                Err(error) => {
                    state
                        .write_failure
                        .get_or_insert_with(|| (output_path.clone(), error));
                    None
                }
            };
            let errors = match &errors_path {
                None => None,
                Some(path) => match OpenOptions::new().append(true).open(path) {
                    Ok(file) => Some(file),
                    Err(error) => {
                        state
                            .write_failure
                            .get_or_insert_with(|| (path.clone(), error));
                        // The errors file is dead: stderr is discarded,
                        // never redirected into the output file.
                        None
                    }
                },
            };
            let mut sink = Sink::Files {
                output,
                errors,
                errors_declared: errors_path.is_some(),
            };
            if let Sink::Hold(held) = old {
                for (stream, bytes) in held {
                    if let Err(error) = write_sink(&mut sink, stream, &bytes) {
                        let destinations = Some((output_path.clone(), errors_path.clone()));
                        let failed = match stream {
                            Stream::Out => output_path.clone(),
                            Stream::Err => {
                                errors_path.clone().unwrap_or_else(|| output_path.clone())
                            }
                        };
                        state
                            .write_failure
                            .get_or_insert_with(|| (failed.clone(), error));
                        fail_handle(&mut sink, destinations, Some(failed));
                    }
                }
            }
            state.sink = sink;
        }
        Ok(())
    }

    fn stop(&self, process: &Process) {
        let mut state = lock(&process.state);
        if state.stopping.is_none() && !state.ended {
            state.stopping = Some(self.clock.now());
            match support::group::signal(process.pgid, Signal::TERM) {
                Ok(()) | Err(_) => {}
            }
            state.seq = state.seq.wrapping_add(1);
            process.cv.notify_all();
        }
    }

    fn start(self: &Arc<Self>, spec: Spawn) -> io::Result<()> {
        if lock(&self.processes).contains_key(&spec.id) {
            return self.send(FromKeeper::Failed {
                id: spec.id,
                error: "duplicate hosted call".into(),
            });
        }
        let (mut child, listing, streams) = match tools::keeper_spawn(&spec) {
            Ok(started) => started,
            Err(error) => {
                return self.send(FromKeeper::Failed {
                    id: spec.id,
                    error: error.to_string(),
                });
            }
        };
        let pgid = child.id();
        let Some(start_time) = support::group::start_time(pgid) else {
            // The group: a confined child is a relay above the command.
            let _kill = support::group::signal(pgid, Signal::KILL);
            let _wait = child.wait();
            support::group::live().unlist(listing);
            return self.send(FromKeeper::Failed {
                id: spec.id,
                error: "cannot read child start time".into(),
            });
        };
        let start = self.clock.now();
        let process = Arc::new(Process {
            pgid,
            input: streams.input,
            _lifeline: streams.lifeline,
            state: Mutex::new(State {
                sink: Sink::Control,
                adoption: None,
                count: 0,
                cap: spec.output_cap,
                timed_out: false,
                output_cap: false,
                write_failure: None,
                stopping: None,
                ended: false,
                readers: if streams.errors.is_some() { 2 } else { 1 },
                seq: 0,
            }),
            cv: Condvar::new(),
        });
        let wake: Arc<dyn Wake> = process.clone();
        self.clock.subscribe(Arc::downgrade(&wake));
        lock(&self.processes).insert(spec.id.clone(), Arc::clone(&process));
        if let Some(lifeline) = process
            ._lifeline
            .as_ref()
            .and_then(|lifeline| lifeline.try_clone().ok())
        {
            self.watch_lifeline(lifeline);
        }
        self.decide(|sup| {
            sup.started(spec.id.clone());
            Vec::new()
        })?;
        self.send(FromKeeper::Started {
            id: spec.id.clone(),
            pgid: process.pgid,
            start_time,
        })?;
        self.reader(
            spec.id.clone(),
            Arc::clone(&process),
            Stream::Out,
            streams.read,
        );
        if let Some(errors) = streams.errors {
            self.reader(
                spec.id.clone(),
                Arc::clone(&process),
                Stream::Err,
                Box::new(errors),
            );
        }
        let runtime = Arc::clone(self);
        let timed = Arc::clone(&process);
        let timeout_at = spec
            .timeout_ms
            .and_then(|ms| start.checked_add(std::time::Duration::from_millis(ms)));
        thread::spawn(move || runtime.timer(&timed, timeout_at));
        let runtime = Arc::clone(self);
        thread::spawn(move || {
            let status = child.wait();
            let result = status.and_then(|status| {
                // Reap first: a zombie must not keep the group looking occupied.
                loop {
                    let state = lock(&process.state);
                    if !support::group::alive(process.pgid) {
                        break;
                    }
                    let kill_bound = state.stopping.and_then(|at| {
                        at.checked_add(support::group::GRACE + support::group::DRAIN)
                    });
                    if kill_bound.is_some_and(|at| runtime.clock.now() >= at) {
                        break;
                    }
                    let seen = state.seq;
                    drop(support::clock::park(
                        &*runtime.clock,
                        kill_bound,
                        Some(support::group::GROUP_POLL),
                        &process.cv,
                        state,
                        |state| state.seq != seen,
                    ));
                }
                support::group::live().unlist(listing);
                let until = runtime.clock.now().checked_add(support::group::DRAIN);
                let mut state = lock(&process.state);
                while state.readers > 0 && until.is_none_or(|at| runtime.clock.now() < at) {
                    let seen = state.seq;
                    state = support::clock::park(
                        &*runtime.clock,
                        until,
                        None,
                        &process.cv,
                        state,
                        |state| state.seq != seen,
                    )
                    .unwrap_or_else(|| lock(&process.state));
                }
                state.ended = true;
                state.seq = state.seq.wrapping_add(1);
                process.cv.notify_all();
                let exit = Exit {
                    code: status.code(),
                    signal: status.signal(),
                    timed_out: state.timed_out,
                    output_cap: state.output_cap,
                    stopped: state.stopping.is_some(),
                    output_write_failure: state
                        .write_failure
                        .as_ref()
                        .map(|(path, _)| path.clone()),
                };
                drop(state);
                // Reader completion precedes exit, and the log mutex precedes sup.
                // The frame goes out under the log mutex: a handover that
                // swaps the connection decides which one carries the exit,
                // and the ending is then written by exactly one side.
                let mut log = lock(&runtime.log);
                match runtime.send(FromKeeper::Exit {
                    id: spec.id.clone(),
                    exit: exit.clone(),
                }) {
                    Ok(()) | Err(_) => {}
                }
                let steps = lock(&runtime.supervisor).exited(&spec.id, exit);
                runtime.apply(&mut log, steps)
            });
            if let Err(error) = result {
                match runtime.done.send(Err(error)) {
                    Ok(()) | Err(_) => {}
                }
            }
        });
        Ok(())
    }

    fn reader(
        self: &Arc<Self>,
        id: String,
        process: Arc<Process>,
        stream: Stream,
        mut read: Box<dyn Read + Send>,
    ) {
        let runtime = Arc::clone(self);
        thread::spawn(move || {
            let result = (|| -> io::Result<()> {
                let mut buffer = [0; 8192];
                loop {
                    let count = match read.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => count,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => return Err(error),
                    };
                    let mut state = lock(&process.state);
                    let room = usize::try_from(state.cap.saturating_sub(state.count))
                        .unwrap_or(usize::MAX);
                    let kept = buffer.get(..count.min(room)).unwrap_or_default();
                    state.count = state
                        .count
                        .saturating_add(u64::try_from(kept.len()).unwrap_or(u64::MAX));
                    if count > room {
                        state.output_cap = true;
                    }
                    let write_result = match &mut state.sink {
                        Sink::Control => {
                            match runtime.send(FromKeeper::Output {
                                id: id.clone(),
                                stream,
                                bytes: base64::engine::general_purpose::STANDARD.encode(kept),
                            }) {
                                Ok(()) | Err(_) => {}
                            }
                            Ok(())
                        }
                        Sink::Hold(held) => {
                            held.push((stream, kept.to_vec()));
                            Ok(())
                        }
                        sink @ (Sink::Files { .. } | Sink::Discard) => {
                            write_sink(sink, stream, kept)
                        }
                    };
                    if let Err(error) = write_result {
                        // The first failure wins, with its destination
                        // path; every stream writing to that file is
                        // discarded, while a separate healthy file keeps
                        // its stream.
                        let destinations = state
                            .adoption
                            .as_ref()
                            .map(|adoption| (adoption.output.clone(), adoption.errors.clone()));
                        let failed = destinations.as_ref().map(|(output, errors)| match stream {
                            Stream::Out => output.clone(),
                            Stream::Err => errors.clone().unwrap_or_else(|| output.clone()),
                        });
                        if let (Some(path), true) = (&failed, state.write_failure.is_none()) {
                            state.write_failure = Some((path.clone(), error));
                            #[cfg(test)]
                            if let Some(write_failed) = &runtime.hooks.write_failed {
                                write_failed();
                            }
                        }
                        fail_handle(&mut state.sink, destinations, failed);
                    }
                    let capped = state.output_cap;
                    drop(state);
                    if capped {
                        runtime.stop(&process);
                    }
                }
                Ok(())
            })();
            let mut state = lock(&process.state);
            state.readers = state.readers.saturating_sub(1);
            state.seq = state.seq.wrapping_add(1);
            process.cv.notify_all();
            drop(state);
            if let Err(error) = result {
                match runtime.done.send(Err(error)) {
                    Ok(()) | Err(_) => {}
                }
            }
        });
    }

    fn timer(&self, process: &Process, timeout: Option<Instant>) {
        let mut state = lock(&process.state);
        loop {
            if state.ended {
                return;
            }
            let now = self.clock.now();
            if state.stopping.is_none() && timeout.is_some_and(|at| now >= at) {
                state.timed_out = true;
                drop(state);
                self.stop(process);
                state = lock(&process.state);
                continue;
            }
            let kill_at = state
                .stopping
                .and_then(|at| at.checked_add(support::group::GRACE));
            if kill_at.is_some_and(|at| now >= at) {
                match support::group::signal(process.pgid, Signal::KILL) {
                    Ok(()) | Err(_) => {}
                }
                return;
            }
            let until = if state.stopping.is_some() {
                kill_at
            } else {
                timeout
            };
            let seen = state.seq;
            state = support::clock::park(&*self.clock, until, None, &process.cv, state, |state| {
                state.seq != seen
            })
            .unwrap_or_else(|| lock(&process.state));
        }
    }

    /// Parks until the post-crash bound, then stops every held job. After
    /// each return the clock is re-read and the bound decides only when it
    /// has passed, so an early wake re-parks instead of firing. The watcher
    /// belongs to one takeover generation: a handover moves the generation
    /// on and wakes it, and it then ends without acting, so an old crash's
    /// bound never expires jobs a later takeover holds.
    fn bound_watch(
        self: &Arc<Self>,
        generation: u64,
        bound_at: Instant,
        parker: &Arc<support::clock::Parker>,
    ) {
        let wake: Arc<dyn contract::clock::Wake> = parker.clone();
        self.clock.subscribe(Arc::downgrade(&wake));
        // Names the limit for a test that moves the clock of the real program.
        let _waiting = support::clock::waiting("keeper.bound", bound_at);
        loop {
            let seen = parker.generation();
            if self.bound.load(Ordering::Acquire) != generation {
                break;
            }
            if self.clock.now() >= bound_at {
                let mut log = lock(&self.log);
                // The log mutex orders this against a handover's move.
                if self.bound.load(Ordering::Acquire) == generation {
                    let steps = lock(&self.supervisor).bound_elapsed();
                    match self.apply(&mut log, steps) {
                        Ok(()) | Err(_) => {}
                    }
                }
                break;
            }
            parker.park(&*self.clock, Some(bound_at), seen);
        }
        #[cfg(test)]
        if let Some(done) = &self.hooks.watcher_done {
            done(generation);
        }
    }

    /// Starts the bound watcher for a takeover that holds the log.
    fn watch_bound(self: &Arc<Self>, crash_at: Instant) {
        let log = lock(&self.log);
        if log.is_none() {
            return;
        }
        // Moved under the log mutex, as a handover moves it.
        let generation = self.bound.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let parker = Arc::new(support::clock::Parker::new());
        *lock(&self.watcher) = Some(Arc::clone(&parker));
        drop(log);
        let bound_at = crash_at + keeper_bound();
        let watcher = Arc::clone(self);
        thread::spawn(move || watcher.bound_watch(generation, bound_at, &parker));
    }

    /// Output of a job whose session is gone waits in memory until the log
    /// is held and its files can take it.
    fn hold_output(&self) {
        for process in lock(&self.processes).values() {
            let mut state = lock(&process.state);
            if matches!(state.sink, Sink::Control) {
                state.sink = Sink::Hold(Vec::new());
            }
        }
    }

    /// The session behind a control connection is gone: hold what the jobs
    /// write, take the log back and watch the bound.
    fn crashed(self: &Arc<Self>) -> io::Result<()> {
        self.hold_output();
        self.takeover()
    }

    fn takeover(self: &Arc<Self>) -> io::Result<()> {
        let crash_at = self.clock.now();
        self.decide(Supervisor::lifeline_eof)?;
        // The crash left jobs behind: watch the bound from the crash instant.
        self.watch_bound(crash_at);
        Ok(())
    }

    /// Accepts resuming sessions on the keeper's socket until released.
    fn listen(self: &Arc<Self>, socket: PathBuf, listener: UnixListener) {
        let stop = Arc::new(AtomicBool::new(false));
        *lock(&self.listening) = Some(Listening {
            stop: Arc::clone(&stop),
            socket,
        });
        let runtime = Arc::clone(self);
        thread::spawn(move || {
            let backoff = Arc::new(support::clock::Parker::new());
            let waker: Arc<dyn Wake> = backoff.clone();
            runtime.clock.subscribe(Arc::downgrade(&waker));
            let mut delay = Duration::from_millis(10);
            let mut incoming = listener.incoming();
            loop {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                #[cfg(test)]
                let injected = runtime.hooks.accept_error.as_ref().and_then(|hook| hook());
                #[cfg(not(test))]
                let injected: Option<io::ErrorKind> = None;
                let accepted = injected.map_or_else(
                    || {
                        incoming
                            .next()
                            .unwrap_or_else(|| Err(io::Error::other("listener ended")))
                    },
                    |kind| Err(io::Error::from(kind)),
                );
                let Ok(stream) = accepted else {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let seen = backoff.generation();
                    let until = runtime.clock.now() + delay;
                    backoff.park(&*runtime.clock, Some(until), seen);
                    delay = delay.saturating_mul(2).min(ACCEPT_BACKOFF_MAX);
                    continue;
                };
                delay = Duration::from_millis(10);
                // One thread per candidate: a stalled one holds up nothing.
                let runtime = Arc::clone(&runtime);
                thread::spawn(move || runtime.candidate(stream));
            }
        });
    }

    /// Stops accepting, unlinks the socket and releases the log, in that
    /// order, while still owning it: the socket never outlives the lock.
    fn release(&self, log: &mut Option<HeldLog>) {
        if let Some(listening) = lock(&self.listening).take() {
            listening.stop.store(true, Ordering::Release);
            // `accept` only returns for a connection: make one, so the
            // acceptor ends and drops its listener.
            match UnixStream::connect(&listening.socket) {
                Ok(_) | Err(_) => {}
            }
        }
        *log = None;
    }

    /// One connection on the keeper's socket: a frozen stop line stops
    /// the keeper, and anything else may identify the session and ask
    /// for the handover, within one deadline. The stop message predates
    /// versioning, so its bytes are checked before any parse
    /// (`docs/invocation.md`, "Commands and flags").
    fn candidate(self: &Arc<Self>, stream: UnixStream) {
        let Ok(reader) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(reader);
        let expiry =
            crate::keeper::Expiry::start(&self.clock, &stream, crate::keeper::KEEPER_START);
        let asked = (|| -> io::Result<bool> {
            let Some(frame) = crate::keeper::read_frame(&mut reader)? else {
                return Ok(false);
            };
            if frame == CRASHED_STOP_LINE.as_bytes() {
                self.discard();
                match self.decide(Supervisor::shutdown_requested) {
                    Ok(()) | Err(_) => {}
                }
                match self.decide(|_| vec![Step::Exit]) {
                    Ok(()) | Err(_) => {}
                }
                return Ok(false);
            }
            let Some(ToKeeper::Identify(asked)) =
                serde_json::from_slice(&frame).map_err(io::Error::from)?
            else {
                return Ok(false);
            };
            if asked != self.id {
                return Ok(false);
            }
            write_frame(
                &mut &stream,
                &FromKeeper::Identity {
                    session_id: self.id.clone(),
                },
            )?;
            Ok(matches!(
                crate::keeper::read_request(&mut reader)?,
                Some(ToKeeper::Handover(true))
            ))
        })();
        let expired = expiry.finish();
        if matches!(asked, Ok(true)) && !expired {
            self.hand_over(stream, reader);
        }
    }

    /// The decision, serialized with every append and exit: either this
    /// candidate takes the log and the jobs, or the last job's exit won and
    /// has already answered it with none.
    fn hand_over(self: &Arc<Self>, stream: UnixStream, mut reader: BufReader<UnixStream>) {
        let ticket = self.tickets.fetch_add(1, Ordering::AcqRel);
        {
            let mut candidate = lock(&self.candidate);
            let Ok(reply) = stream.try_clone() else {
                return;
            };
            if candidate.is_some() {
                return;
            }
            *candidate = Some(Candidate {
                ticket,
                stream: reply,
            });
        }
        #[cfg(test)]
        if let Some(registered) = &self.hooks.registered {
            registered();
        }
        let kept = {
            let mut log = lock(&self.log);
            #[cfg(test)]
            if let Some(acquired) = &self.hooks.acquired {
                acquired();
            }
            {
                let mut candidate = lock(&self.candidate);
                if candidate.as_ref().map(|waiting| waiting.ticket) != Some(ticket) {
                    return;
                }
                candidate.take();
            }
            let mut writer = &stream;
            if log.is_none() {
                // The keeper released everything before this candidate asked.
                match write_frame(
                    &mut writer,
                    &FromKeeper::Handover {
                        running: Vec::new(),
                    },
                ) {
                    Ok(()) | Err(_) => {}
                }
                return;
            }
            let Some(jobs) = lock(&self.supervisor).hand_over() else {
                return;
            };
            let Ok(kept) = self.snapshot(&jobs) else {
                return;
            };
            // The crash's bound ends with the crash: move its generation on
            // and wake the watcher.
            self.bound.fetch_add(1, Ordering::AcqRel);
            if let Some(parker) = lock(&self.watcher).take() {
                parker.bump();
            }
            self.release(&mut log);
            let Ok(reply) = stream.try_clone() else {
                return;
            };
            {
                let mut out = lock(&self.out);
                *out = reply;
                self.control_active.store(false, Ordering::Release);
            }
            match write_frame(
                &mut writer,
                &FromKeeper::Handover {
                    running: kept.clone(),
                },
            ) {
                Ok(()) | Err(_) => {}
            }
            kept
        };
        // Until the session says it is ready, the jobs keep writing their
        // files. A session that goes away first is a crash again.
        let ready = matches!(
            crate::keeper::read_request(&mut reader),
            Ok(Some(ToKeeper::Adopted(true)))
        );
        let result = if ready {
            // No runtime or job lock is held here: the handover's log was
            // released above, and the switch takes the locks itself.
            #[cfg(test)]
            if let Some(pause) = &self.hooks.before_switch {
                pause();
            }
            self.switch(&kept);
            {
                let _out = lock(&self.out);
                self.control_active.store(true, Ordering::Release);
            }
            self.send(FromKeeper::AdoptDone(true))
                .and_then(|()| self.control_until_end(reader))
        } else {
            Ok(())
        };
        match result.and_then(|()| self.crashed()) {
            Ok(()) => {}
            Err(error) => match self.done.send(Err(error)) {
                Ok(()) | Err(_) => {}
            },
        }
    }

    /// The jobs to hand over, with the files each one keeps writing.
    fn snapshot(&self, jobs: &[(String, contract::JobId)]) -> io::Result<Vec<KeptJob>> {
        let processes = lock(&self.processes);
        jobs.iter()
            .map(|(id, job_id)| {
                let process = processes
                    .get(id)
                    .ok_or_else(|| io::Error::other("an adopted job has no process"))?;
                let state = lock(&process.state);
                let adoption = state
                    .adoption
                    .as_ref()
                    .ok_or_else(|| io::Error::other("an adopted job has no files"))?;
                Ok(KeptJob {
                    id: id.clone(),
                    job_id: job_id.clone(),
                    output_path: adoption.output.clone(),
                    errors_path: adoption.errors.clone(),
                    tty: process.input.is_some(),
                    lines: adoption.lines,
                })
            })
            .collect()
    }

    /// Each job's reader takes the same state lock for every write, so
    /// every byte read before this is in the file and every one after goes
    /// out as a frame.
    fn switch(&self, kept: &[KeptJob]) {
        let processes = lock(&self.processes);
        for job in kept {
            if let Some(process) = processes.get(&job.id) {
                let mut state = lock(&process.state);
                if matches!(state.sink, Sink::Files { .. }) {
                    state.sink = Sink::Control;
                }
            }
        }
    }

    fn control(self: &Arc<Self>, control: UnixStream) -> io::Result<()> {
        self.control_until_end(BufReader::new(control))
    }

    fn control_until_end(self: &Arc<Self>, reader: BufReader<UnixStream>) -> io::Result<()> {
        let outcome = self.control_from(reader);
        let _out = lock(&self.out);
        self.control_active.store(false, Ordering::Release);
        outcome
    }

    /// Serves a session's control connection until it ends. The reader may
    /// already hold bytes read ahead of the handshake.
    fn control_from(self: &Arc<Self>, mut reader: BufReader<UnixStream>) -> io::Result<()> {
        let mut chunk = Vec::new();
        loop {
            chunk.clear();
            match reader.read_until(b'\n', &mut chunk) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if disconnected(&error) => break,
                Err(error) => return Err(error),
            }
            // A chunk without the framing newline is a torn tail: the session
            // died mid-write. Break and proceed to takeover, never parse it.
            if chunk.last() != Some(&b'\n') {
                break;
            }
            chunk.pop();
            let line = String::from_utf8(std::mem::take(&mut chunk))
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            let request: ToKeeper = serde_json::from_str(&line)?;
            match request {
                ToKeeper::Start(spec) => self.start(spec)?,
                ToKeeper::Stop(id) => {
                    if let Some(process) = lock(&self.processes).get(&id) {
                        self.stop(process);
                    }
                }
                ToKeeper::Write { id, text } => {
                    if let Some(process) = lock(&self.processes).get(&id)
                        && let Some(input) = &process.input
                    {
                        (input.0)(
                            text.as_bytes(),
                            &*self.clock,
                            &support::cancel::Token::new(),
                        )?;
                    }
                }
                ToKeeper::Adopt {
                    id,
                    job_id,
                    output_path,
                    errors_path,
                    lines,
                } => {
                    let _log = lock(&self.log);
                    if lock(&self.supervisor).adopt(&id, job_id.clone())
                        && let Some(process) = lock(&self.processes).get(&id)
                    {
                        lock(&process.state).adoption = Some(Adoption {
                            output: output_path,
                            errors: errors_path,
                            lines,
                        });
                    }
                }
                ToKeeper::Confirmed(id) => {
                    self.decide(|sup| sup.confirmed(&id))?;
                }
                ToKeeper::Shutdown(true) => {
                    self.discard();
                    self.decide(Supervisor::shutdown_requested)?;
                }
                ToKeeper::Shutdown(false) => return Err(io::Error::other("shutdown must be true")),
                // Only a candidate on the keeper's socket may negotiate; the
                // session's own control connection never does.
                ToKeeper::Identify(_) | ToKeeper::Handover(_) | ToKeeper::Adopted(_) => {
                    return Err(io::Error::other("handshake frame on the session's control"));
                }
            }
        }
        Ok(())
    }
}

fn write_sink(sink: &mut Sink, stream: Stream, bytes: &[u8]) -> io::Result<()> {
    if let Sink::Files {
        output,
        errors,
        errors_declared,
    } = sink
    {
        if stream == Stream::Err {
            if let Some(errors) = errors {
                return errors.write_all(bytes);
            }
            // A declared errors file died: stderr is discarded, never
            // redirected into the output file.
            if *errors_declared {
                return Ok(());
            }
        }
        if let Some(output) = output {
            output.write_all(bytes)?;
        }
    }
    Ok(())
}

pub(crate) fn serve(
    home: PathBuf,
    id: SessionId,
    clock: Arc<dyn Clock>,
    lifeline: impl Read,
    control: UnixStream,
) -> io::Result<()> {
    let (done, result) = mpsc::channel();
    let runtime = Runtime::new(
        home,
        id,
        clock,
        control.try_clone()?,
        done,
        #[cfg(test)]
        Hooks::default(),
    );
    drive(&runtime, lifeline, control, &result)
}

/// Serves the session's control connection until its lifeline ends, takes
/// the crash's decision, then waits for the keeper's ending.
fn drive(
    runtime: &Arc<Runtime>,
    mut lifeline: impl Read,
    control: UnixStream,
    result: &mpsc::Receiver<io::Result<()>>,
) -> io::Result<()> {
    let reader = Arc::clone(runtime);
    let control = thread::spawn(move || reader.control(control));
    let mut bytes = [0; 64];
    loop {
        match lifeline.read(&mut bytes) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    runtime.hold_output();
    control
        .join()
        .map_err(|_| io::Error::other("keeper control reader panicked"))??;
    runtime.takeover()?;
    result
        .recv()
        .map_err(|_| io::Error::other("keeper ending lost"))?
}

fn write_frame(writer: &mut impl Write, line: &FromKeeper) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(line)?;
    bytes.push(b'\n');
    writer.write_all(&bytes)
}

pub(crate) fn run(id: String, clock: Arc<dyn Clock>) -> i32 {
    let home = match config::fiber_home(std::env::var_os("FIBER_HOME"), std::env::var_os("HOME")) {
        Ok(home) => home,
        Err(_) => return 1,
    };
    let control = match rustix::io::dup(std::io::stdout()) {
        Ok(fd) => UnixStream::from(fd),
        Err(_) => return 1,
    };
    match serve(home, SessionId(id), clock, std::io::stdin().lock(), control) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[cfg(test)]
#[path = "keeper_child_tests.rs"]
mod tests;
