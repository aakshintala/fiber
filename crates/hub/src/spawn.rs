//! Starts the hub's session processes: the internal session command
//! runs in its own process group with stdout piped for the drain.

use std::os::fd::AsFd as _;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;

use contract::session_argv::SessionArgv;
use contract::shapes::Failure;
use contract::{ErrorCode, SessionId};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use serde_json::Value;
use support::group::GROUP_POLL;

use crate::{Environment, Environments, Started, Starter};

/// Tests only: armed by a test before `spawn`, fired by the drain with
/// no lock held just before its first read, so the test proves `kill`
/// returns while the drain still holds the pipe open. Keyed by session
/// id: a concurrent foreign spawn leaves another test's sender alone.
#[cfg(test)]
static DRAIN_READING: Mutex<Option<(SessionId, std::sync::mpsc::Sender<()>)>> = Mutex::new(None);

/// Tests only: observes the process group at the exact point `kill` emits
/// its signal. Keyed by session id so concurrent foreign spawns leave a
/// different test's sender alone.
#[cfg(test)]
static KILL_SIGNAL: Mutex<Option<(SessionId, std::sync::mpsc::Sender<u32>)>> = Mutex::new(None);

/// Starts the internal session command: `<exe> session --id <id>
/// --workspace <workspace> [--model <model>]`, never `--prompt`, or with
/// `--resume` for a session the log holds. Whoever starts a session
/// generates its id and passes it on that command's line, so the starter
/// knows the id before the process runs and nothing is read back
/// (`docs/invocation.md`, "The hub").
pub struct SpawnStarter {
    /// This process's path, read once when the hub starts.
    exe: PathBuf,
    /// The environment every session starts with: the login-shell
    /// capture's publish, once the first capture ends.
    environments: Arc<Environments>,
}

impl SpawnStarter {
    /// Starts sessions with `exe`, and every session's environment from
    /// `environments`.
    #[must_use]
    pub fn new(exe: PathBuf, environments: Arc<Environments>) -> Self {
        Self { exe, environments }
    }
}

impl Starter for SpawnStarter {
    fn start(
        &self,
        id: &SessionId,
        workspace: &Path,
        model: Option<&str>,
        overrides: &[&str],
        env: &[&str],
        worktree: bool,
        continues: Option<&SessionId>,
        supervised: bool,
    ) -> std::io::Result<Box<dyn Started>> {
        let environment = self.environments.get();
        let mut command = start_command(
            &self.exe,
            id,
            workspace,
            model,
            overrides,
            env,
            worktree,
            continues,
            supervised,
            login_shell(&environment),
        );
        apply(
            &mut command,
            &environment,
            #[cfg(debug_assertions)]
            std::env::var_os("FIBER_TEST_CLOCK").as_deref(),
        );
        apply_session_id(&mut command, id);
        spawn(id, command)
    }

    fn resume(
        &self,
        id: &SessionId,
        workspace: &Path,
        credential: Option<&str>,
    ) -> std::io::Result<Box<dyn Started>> {
        // A resume whose launch target is gone cannot bind: refuse before
        // spawning, naming the path, so the hub's wrap names it too. Only
        // a missing target refuses, as the hub's launch choice does.
        if crate::resume::missing(workspace) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} no longer exists", workspace.display()),
            ));
        }
        let environment = self.environments.get();
        let args = SessionArgv {
            id: id.clone(),
            workspace: workspace.to_path_buf(),
            resume: true,
            credential: credential.map(str::to_owned),
            login_shell: login_shell(&environment),
            ..SessionArgv::default()
        };
        let mut command = session_command_from(&self.exe, args);
        apply(
            &mut command,
            &environment,
            #[cfg(debug_assertions)]
            std::env::var_os("FIBER_TEST_CLOCK").as_deref(),
        );
        apply_session_id(&mut command, id);
        spawn(id, command)
    }

    fn rewind(
        &self,
        id: &SessionId,
        workspace: &Path,
        from: &SessionId,
    ) -> std::io::Result<Box<dyn Started>> {
        let environment = self.environments.get();
        let mut command = session_command(
            &self.exe,
            id,
            workspace,
            None,
            false,
            false,
            Some(from),
            None,
            login_shell(&environment),
        );
        apply(
            &mut command,
            &environment,
            #[cfg(debug_assertions)]
            std::env::var_os("FIBER_TEST_CLOCK").as_deref(),
        );
        apply_session_id(&mut command, id);
        spawn(id, command)
    }

    fn fork(
        &self,
        id: &SessionId,
        workspace: &Path,
        from: &SessionId,
        seq: u64,
    ) -> std::io::Result<Box<dyn Started>> {
        let environment = self.environments.get();
        let mut command = session_command_from(
            &self.exe,
            SessionArgv {
                id: id.clone(),
                workspace: workspace.to_path_buf(),
                login_shell: login_shell(&environment),
                ..SessionArgv::default()
            },
        );
        command.arg(format!("--forked-from={}", from.0));
        command.arg(format!("--forked-seq={seq}"));
        apply(
            &mut command,
            &environment,
            #[cfg(debug_assertions)]
            std::env::var_os("FIBER_TEST_CLOCK").as_deref(),
        );
        apply_session_id(&mut command, id);
        spawn(id, command)
    }
}

/// Marks a hub-spawned session's process: set beside the startup snapshot
/// in [`apply`], so the session knows its process already holds its fixed
/// environment (`docs/invocation.md`, "A session's environment"). The
/// value is the names-only `"1"`, never a secret. `placeholders::lookup`
/// (`crates/main/src/placeholders.rs`) keys off its presence: present →
/// the process environment is the snapshot, and no hub query runs;
/// absent → an in-process `fiber ask`, which queries the hub so the
/// session agrees with `fiber models` (issue #2909).
pub use contract::HUB_SESSION_MARKER;

/// Overlay the launched session's identity after applying the inherited snapshot.
fn apply_session_id(command: &mut Command, id: &SessionId) {
    command.env("FIBER_SESSION_ID", id.as_str());
}

/// The hub's current environment onto the session command: exactly its
/// variables (`docs/invocation.md`, "A session's environment"), with the
/// session marker riding beside the snapshot it marks.
fn apply(
    command: &mut Command,
    environment: &Environment,
    #[cfg(debug_assertions)] test_clock: Option<&std::ffi::OsStr>,
) {
    command.env_clear();
    command.envs(environment.vars.iter().map(|(name, value)| (name, value)));
    command.env(HUB_SESSION_MARKER, "1");
    #[cfg(debug_assertions)]
    if let Some(directory) = test_clock {
        command.env("FIBER_TEST_CLOCK", directory);
    }
}

/// Whether the session command carries `--login-shell`: only when the
/// environment came from the login-shell capture.
fn login_shell(environment: &Environment) -> bool {
    environment.source == contract::events::VariablesSource::LoginShell
}

/// The session command a `start` spawns: one `-c` per override, and one
/// hidden `--env` per pair, both in order. Overrides travel through
/// `to_argv`, which keeps a value starting with `-` attached to its flag.
#[allow(
    clippy::too_many_arguments,
    reason = "the spawn call takes each launch option once"
)]
fn start_command(
    exe: &Path,
    id: &SessionId,
    workspace: &Path,
    model: Option<&str>,
    overrides: &[&str],
    env: &[&str],
    worktree: bool,
    continues: Option<&SessionId>,
    supervised: bool,
    login_shell: bool,
) -> Command {
    session_command_from(
        exe,
        SessionArgv {
            id: id.clone(),
            workspace: workspace.to_path_buf(),
            model: model.map(str::to_owned),
            overrides: overrides.iter().map(|text| (*text).to_owned()).collect(),
            env: env.iter().map(|text| (*text).to_owned()).collect(),
            worktree,
            continues: continues.cloned(),
            supervised,
            login_shell,
            ..SessionArgv::default()
        },
    )
}

/// `exe` plus the argv of `args`, in its own process group with stdout
/// piped for the drain.
fn session_command_from(exe: &Path, args: SessionArgv) -> Command {
    let mut command = Command::new(exe);
    command.args(args.to_argv());
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    command
}

/// `exe session --id <id> --workspace <workspace>`, with `--model` when
/// one is named, `--worktree` for a new worktree, `--resume` for a resume,
/// `--rewound-from` for a rewind's new session and `--continues` for a
/// session continuing another's worktree, in its own process
/// group with stdout piped for the drain.
#[allow(
    clippy::too_many_arguments,
    reason = "the spawn call takes each launch option once"
)]
fn session_command(
    exe: &Path,
    id: &SessionId,
    workspace: &Path,
    model: Option<&str>,
    worktree: bool,
    resume: bool,
    rewound_from: Option<&SessionId>,
    continues: Option<&SessionId>,
    login_shell: bool,
) -> Command {
    session_command_from(
        exe,
        SessionArgv {
            id: id.clone(),
            workspace: workspace.to_path_buf(),
            model: model.map(str::to_owned),
            resume,
            worktree,
            rewound_from: rewound_from.cloned(),
            continues: continues.cloned(),
            login_shell,
            ..SessionArgv::default()
        },
    )
}

/// Spawns `command` for session `id` and drains its stdout on a thread.
fn spawn(id: &SessionId, mut command: Command) -> std::io::Result<Box<dyn Started>> {
    // The child starts first, then the drain thread takes it: a thread
    // that never starts leaves the child behind, so it is killed and
    // reaped here.
    let child = support::spawn::spawn(&mut command)?;
    #[cfg(test)]
    let reading = support::lock(&DRAIN_READING)
        .take_if(|(wanted, _)| *wanted == *id)
        .map(|(_, sender)| sender);
    #[cfg(test)]
    let kill_signal = support::lock(&KILL_SIGNAL)
        .take_if(|(wanted, _)| *wanted == *id)
        .map(|(_, sender)| sender);
    let process_group = child.id();
    let process_group_identity = support::group::start_time(process_group);
    let shared: Arc<(Mutex<State>, Condvar)> = Arc::new((
        Mutex::new(State {
            process_group: Some(process_group),
            process_group_identity,
            #[cfg(test)]
            reading,
            #[cfg(test)]
            kill_signal,
            ..State::default()
        }),
        Condvar::new(),
    ));
    let child = Arc::new(Mutex::new(child));
    let watch = Arc::clone(&shared);
    match thread::Builder::new().name("hub-drain".to_owned()).spawn({
        let child = Arc::clone(&child);
        move || drain(&child, &watch)
    }) {
        Ok(_) => Ok(Box::new(Spawned {
            id: id.clone(),
            #[cfg(test)]
            child,
            state: shared,
        })),
        Err(error) => {
            let mut child = support::lock(&child);
            match child.kill() {
                Ok(()) | Err(_) => {}
            }
            match child.wait() {
                Ok(_) | Err(_) => {}
            }
            Err(std::io::Error::new(
                error.kind(),
                format!("hub drain: {error}"),
            ))
        }
    }
}

/// A session process the hub started: its stdout drained to EOF on a thread
/// that then reaps it, so no zombie. Closing the hub's end of the pipe ends
/// the drain; the session keeps running.
struct Spawned {
    id: SessionId,
    /// The child handle for tests to inspect and clean up.
    #[cfg(test)]
    child: Arc<Mutex<Child>>,
    /// `drain` notifies the `Condvar` once it sets `State::exited`.
    state: Arc<(Mutex<State>, Condvar)>,
}

#[derive(Default)]
struct State {
    exited: bool,
    /// Process group of the session child, so `kill` needs no child lock.
    process_group: Option<u32>,
    /// Identity of the process-group leader when it started.
    process_group_identity: Option<u64>,
    /// `kill` asked the drain to stop reading its stdout.
    killed: bool,
    /// The last line on stdout, when it parsed as a `fiber_exited` verdict.
    failure: Option<Failure>,
    /// The exact final line when it has the strict pre-session shape.
    pre_session_line: Option<String>,
    /// A one-shot observer registered before the drain settles.
    pre_session_watch: Option<Box<dyn FnOnce(String) + Send>>,
    /// Tests only: receives the group id exactly when `kill` emits its signal.
    #[cfg(test)]
    kill_signal: Option<std::sync::mpsc::Sender<u32>>,
    /// Tests only: fired by the drain with no lock held just before its
    /// first read.
    #[cfg(test)]
    reading: Option<std::sync::mpsc::Sender<()>>,
}

/// Whether the current process still has the recorded leader identity.
fn matches_process_group_identity(recorded: Option<u64>, current: Option<u64>) -> bool {
    matches!((recorded, current), (Some(recorded), Some(current)) if recorded == current)
}

impl Started for Spawned {
    fn exited(&self) -> Option<Failure> {
        let state = support::lock(&self.state.0);
        if !state.exited {
            return None;
        }
        Some(state.failure.clone().unwrap_or_else(|| Failure {
            code: ErrorCode::IoFailed,
            message: format!("Session {} exited without a verdict.", self.id.as_str()),
            retry_after_ms: None,
            provider: None,
        }))
    }

    fn watch_pre_session_exit(&self, callback: Box<dyn FnOnce(String) + Send>) {
        let (callback, line) = {
            let mut state = support::lock(&self.state.0);
            if state.exited {
                (Some(callback), state.pre_session_line.take())
            } else {
                state.pre_session_watch = Some(callback);
                return;
            }
        };
        if let (Some(callback), Some(line)) = (callback, line) {
            callback(line);
        }
    }

    fn kill(&self) {
        // Keep the group check and signal under the state lock, so the drain
        // cannot clear its identity between them. A changed start time means
        // this numeric id now identifies a different process group leader.
        let mut state = support::lock(&self.state.0);
        state.killed = true;
        let group = if state.exited {
            None
        } else {
            state.process_group.filter(|group| {
                matches_process_group_identity(
                    state.process_group_identity,
                    support::group::start_time(*group),
                )
            })
        };
        if let Some(group) = group {
            #[cfg(test)]
            if let Some(sender) = state.kill_signal.as_ref() {
                sender.send(group).unwrap_or(());
            }
            support::group::signal(group, rustix::process::Signal::KILL).unwrap_or(());
        }
        drop(state);
        self.state.1.notify_all();
    }

    fn wait_exited(&self) -> Option<Failure> {
        let mut state = support::lock(&self.state.0);
        while !state.exited {
            state = self
                .state
                .1
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(state);
        self.exited()
    }
}

/// Reads the session's stdout until EOF or a kill request, parsing only its
/// last complete UTF-8 line. Polling before each nonblocking-sized read lets
/// the kill flag end a pipe wait held open by a foreign descriptor.
fn drain_stdout(
    stdout: std::process::ChildStdout,
    shared: &Arc<(Mutex<State>, Condvar)>,
) -> String {
    let timeout = Timespec {
        tv_sec: i64::try_from(GROUP_POLL.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: GROUP_POLL.subsec_nanos().into(),
    };
    let stdout_fd = stdout.as_fd();
    let mut fds = [PollFd::new(&stdout_fd, PollFlags::IN)];
    let mut last = String::new();
    let mut partial = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if support::lock(&shared.0).killed {
            break;
        }
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => continue,
            Ok(_) => {
                if support::lock(&shared.0).killed {
                    break;
                }
                match rustix::io::read(stdout_fd, &mut chunk) {
                    Ok(0) => {
                        if !partial.is_empty() {
                            match String::from_utf8(partial) {
                                Ok(line) => last = line,
                                Err(_) => last.clear(),
                            }
                        }
                        break;
                    }
                    Ok(read) => {
                        let Some(bytes) = chunk.get(..read) else {
                            last.clear();
                            break;
                        };
                        for byte in bytes {
                            partial.push(*byte);
                            if *byte == b'\n' {
                                match String::from_utf8(std::mem::take(&mut partial)) {
                                    Ok(line) => last = line,
                                    Err(_) => return String::new(),
                                }
                            }
                        }
                    }
                    Err(Errno::INTR | Errno::AGAIN) => {}
                    Err(_) => {
                        last.clear();
                        break;
                    }
                }
            }
            Err(Errno::INTR) => {}
            Err(_) => {
                last.clear();
                break;
            }
        }
    }
    last
}

/// Reads the session's stdout to EOF or a kill request, parsing only its last
/// line as a `fiber_exited` verdict, then reaps the child. The child lock is
/// held only to take stdout and across the final `wait()`, never a read.
fn drain(child: &Arc<Mutex<Child>>, shared: &Arc<(Mutex<State>, Condvar)>) {
    let stdout = support::lock(child).stdout.take();
    let mut last = String::new();
    if let Some(stdout) = stdout {
        #[cfg(test)]
        if let Some(reading) = support::lock(&shared.0).reading.take() {
            reading.send(()).unwrap_or(());
        }
        last = drain_stdout(stdout, shared);
    }
    let pre_session_line = {
        let mut state = support::lock(&shared.0);
        if state.killed {
            None
        } else {
            if let Some(failure) = fiber_exited_error(&last) {
                state.failure = Some(failure);
            }
            strict_pre_session_line(&last)
        }
    };
    match support::lock(child).wait() {
        Ok(_) | Err(_) => {}
    }
    let callback = {
        let mut state = support::lock(&shared.0);
        state.process_group = None;
        state.process_group_identity = None;
        state.pre_session_line = pre_session_line;
        state.exited = true;
        state
            .pre_session_watch
            .take()
            .and_then(|callback| state.pre_session_line.take().map(|line| (callback, line)))
    };
    shared.1.notify_all();
    if let Some((callback, line)) = callback {
        callback(line);
    }
}

/// Whether the line is exactly the pre-session wire shape, retaining its bytes.
fn strict_pre_session_line(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    let object = value.as_object()?;
    if object.len() != 3
        || object.get("schema_version")?.as_u64()? != u64::from(contract::SCHEMA_VERSION)
    {
        return None;
    }
    let payload = object.get("payload")?.as_object()?;
    if payload.len() != 2 {
        return None;
    }
    let _: contract::PreSessionExit = serde_json::from_value(value).ok()?;
    Some(line.to_owned())
}

/// The `code` and `message` of a `fiber_exited` line's `payload.error`.
fn fiber_exited_error(line: &str) -> Option<Failure> {
    let line: Value = serde_json::from_str(line).ok()?;
    if contract::events::EventKind::from_name(line.get("kind")?.as_str()?)
        != contract::events::EventKind::FiberExited
    {
        return None;
    }
    let error = line.get("payload")?.get("error")?;
    let code: ErrorCode = serde_json::from_value(error.get("code")?.clone()).ok()?;
    let message = error.get("message")?.as_str()?.to_owned();
    Some(Failure {
        code,
        message,
        retry_after_ms: None,
        provider: None,
    })
}

#[cfg(test)]
#[path = "spawn_tests.rs"]
mod tests;
