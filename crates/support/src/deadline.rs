//! A test's hang guard and each wait's own bound (`docs/testing.md`, "Waits
//! and timeouts"): the root deadline caps every wait, and each wait gets a
//! fresh bound made when it starts, so one slow step does not use up a
//! later step's time.

use std::ffi::OsStr;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs::File;
use std::io;
#[cfg(target_os = "linux")]
use std::io::Write;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::{Read, Seek};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{
    process,
    sync::{Arc, Mutex},
};

use crate::clock::Clock;

use crate::clock::System;

/// nextest kills a test at 120 s (`.config/nextest.toml`): one wait's
/// longest single bound doubled still fits. The relations between the four
/// bounds are pinned in `deadline_tests.rs`.
pub const BUDGET: Duration = Duration::from_secs(110); // ruling: #3662
/// One wait's fresh bound, measured from the wait's start.
pub const WAIT: Duration = Duration::from_secs(40); // ruling: #3662
/// From the test's start, when its success-path waits must be over: the
/// hang guard every wait is capped by.
pub const WAITS: Duration = Duration::from_secs(90); // ruling: #3662
/// From the test's start, when cleanup waits must be over. `BUDGET -
/// CLEANUP` holds the fixed bounds inside `fakes` that take no deadline.
pub const CLEANUP: Duration = Duration::from_secs(100); // ruling: #3662

static PROCESS_CLOCK: System = System;

fn timeout_note(setting: Option<&OsStr>, sampler: impl FnOnce() -> String) -> Option<String> {
    if setting == Some(OsStr::new("1")) {
        Some(sampler())
    } else {
        None
    }
}

fn bounded_sampler(
    deadline: Deadline,
    start: impl FnOnce(SyncSender<Result<String, String>>) -> io::Result<JoinHandle<()>>,
    stop: impl FnOnce() -> Result<(), String>,
) -> String {
    let (tx, rx) = sync_channel(1);
    let worker = match start(tx) {
        Ok(worker) => worker,
        Err(error) => {
            return format!("thread backtrace unavailable (sampler thread spawn failed: {error})");
        }
    };
    match deadline.recv(&rx) {
        Ok(result) => match worker.join() {
            Ok(()) => match result {
                Ok(output) => output,
                Err(error) => error,
            },
            Err(_) => "thread backtrace unavailable (sampler thread failed after reporting)".into(),
        },
        Err(RecvTimeoutError::Timeout) => {
            let cleanup = stop();
            let joined = worker.join();
            match (cleanup, joined) {
                (Ok(()), Ok(())) => {
                    "thread backtrace unavailable (sampler timed out)".into()
                }
                (Err(error), Ok(())) => format!(
                    "thread backtrace unavailable (sampler timed out; process-group cleanup failed: {error})"
                ),
                (Ok(()), Err(_)) => {
                    "thread backtrace unavailable (sampler timed out; sampler thread failed to stop)"
                        .into()
                }
                (Err(error), Err(_)) => format!(
                    "thread backtrace unavailable (sampler timed out; process-group cleanup failed: {error}; sampler thread failed to stop)"
                ),
            }
        }
        Err(RecvTimeoutError::Disconnected) => match worker.join() {
            Ok(()) => {
                "thread backtrace unavailable (sampler thread exited without a result)".into()
            }
            Err(_) => {
                "thread backtrace unavailable (sampler thread panicked without a result)".into()
            }
        },
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Default)]
struct SamplerState {
    cancelled: bool,
    group: Option<u32>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn register_sampler_group(state: &Arc<Mutex<SamplerState>>, group: u32) -> bool {
    let mut state = crate::lock(state);
    if state.cancelled {
        false
    } else {
        state.group = Some(group);
        true
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stop_sampler(
    state: &Arc<Mutex<SamplerState>>,
    signal: impl FnOnce(u32) -> Result<(), String>,
) -> Result<(), String> {
    let mut state = crate::lock(state);
    state.cancelled = true;
    match state.group {
        Some(group) => signal(group),
        None => Ok(()),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn clear_sampler_group(state: &Arc<Mutex<SamplerState>>) {
    crate::lock(state).group = None;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kill_and_reap(child: &mut std::process::Child, group: u32) -> Result<(), String> {
    let signal = crate::group::signal(group, rustix::process::Signal::KILL)
        .map_err(|error| error.to_string());
    let wait = child.wait().map(|_| ()).map_err(|error| error.to_string());
    match (signal, wait) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(signal), Ok(())) => Err(format!("process-group kill failed: {signal}")),
        (Ok(()), Err(wait)) => Err(format!("child reap failed: {wait}")),
        (Err(signal), Err(wait)) => Err(format!(
            "process-group kill failed: {signal}; child reap failed: {wait}"
        )),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sampler_start_failure(tool: &str, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        format!("thread backtrace unavailable ({tool} not found)")
    } else {
        format!("thread backtrace unavailable ({tool} failed to start: {error})")
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sampler_output(tool: &str, output: std::process::Output) -> Result<String, String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "thread backtrace unavailable ({tool} exited with {}: {})",
            output.status,
            stderr.trim()
        ));
    }
    let trace = String::from_utf8_lossy(&output.stdout);
    if trace.trim().is_empty() {
        return Err(format!(
            "thread backtrace unavailable ({tool} returned no backtrace: {})",
            stderr.trim()
        ));
    }
    Ok(trace.chars().take(32_768).collect())
}

/// An unnamed file the sampler writes to. A sampler stops the process it
/// samples, so when that is this process nothing here reads until the sampler
/// ends: a pipe would fill and block it for ever.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sampler_file() -> io::Result<File> {
    let (path, file) = crate::git::create_output_file("fiber-backtrace-")?;
    std::fs::remove_file(path)?;
    Ok(file)
}

/// The start of what the sampler wrote: enough for the report's limit.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_sampler_file(mut file: File) -> io::Result<Vec<u8>> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(4 * 32_768).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_sampler_command(
    state: &Arc<Mutex<SamplerState>>,
    command: &mut std::process::Command,
    tool: &str,
    prepare: impl FnOnce(u32, &mut std::process::Child) -> Result<(), String>,
) -> Result<String, String> {
    use std::os::unix::process::CommandExt;

    let files = sampler_file().and_then(|stdout| {
        let stderr = sampler_file()?;
        command
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?);
        Ok((stdout, stderr))
    });
    let (stdout, stderr) = files.map_err(|error| {
        format!("thread backtrace unavailable ({tool} output file failed: {error})")
    })?;
    command.stdin(std::process::Stdio::piped()).process_group(0);
    let mut child =
        crate::spawn::spawn(command).map_err(|error| sampler_start_failure(tool, &error))?;
    let group = child.id();
    if !register_sampler_group(state, group) {
        let cleanup = kill_and_reap(&mut child, group);
        return Err(match cleanup {
            Ok(()) => "thread backtrace unavailable (sampler timed out before starting)".into(),
            Err(error) => {
                format!("thread backtrace unavailable (sampler timed out before starting; {error})")
            }
        });
    }
    if let Err(error) = prepare(group, &mut child) {
        let cleanup = kill_and_reap(&mut child, group);
        clear_sampler_group(state);
        return Err(match cleanup {
            Ok(()) => format!("thread backtrace unavailable ({error})"),
            Err(cleanup) => {
                format!("thread backtrace unavailable ({error}; cleanup failed: {cleanup})")
            }
        });
    }
    let output = child.wait().and_then(|status| {
        Ok(std::process::Output {
            status,
            stdout: read_sampler_file(stdout)?,
            stderr: read_sampler_file(stderr)?,
        })
    });
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            let cleanup = crate::group::signal(group, rustix::process::Signal::KILL)
                .map_err(|cleanup| cleanup.to_string());
            clear_sampler_group(state);
            return Err(match cleanup {
                Ok(()) => format!("thread backtrace unavailable ({tool} output failed: {error})"),
                Err(cleanup) => format!(
                    "thread backtrace unavailable ({tool} output failed: {error}; group cleanup failed: {cleanup})"
                ),
            });
        }
    };
    clear_sampler_group(state);
    sampler_output(tool, output)
}

#[cfg(target_os = "linux")]
fn grant_gdb_ptrace(result: Result<(), rustix::io::Errno>) -> Result<(), String> {
    result.map_err(|error| format!("gdb attach permission was refused: {error}"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn thread_backtrace(
    state: Arc<Mutex<SamplerState>>,
    deadline: Deadline,
    sample: impl FnOnce(Arc<Mutex<SamplerState>>) -> Result<String, String> + Send + 'static,
    signal_group: impl FnOnce(u32) -> Result<(), String> + Send + 'static,
) -> String {
    let worker_state = Arc::clone(&state);
    bounded_sampler(
        deadline,
        move |result_tx| {
            std::thread::Builder::new()
                .name("deadline-backtrace".to_owned())
                .spawn(move || {
                    let _sent = result_tx.send(sample(worker_state));
                })
        },
        move || stop_sampler(&state, signal_group),
    )
}

#[cfg(target_os = "linux")]
fn sample_linux(
    state: &Arc<Mutex<SamplerState>>,
    mut command: std::process::Command,
    target: u32,
    grant_ptrace: impl FnOnce(rustix::process::Pid) -> Result<(), String>,
    clear_ptrace: impl FnOnce() -> Result<(), String>,
) -> Result<String, String> {
    use rustix::process::Pid;

    let target = format!("attach {target}");
    command.args([
        "--batch",
        "--quiet",
        "--nx",
        "-ex",
        "shell read _",
        "-ex",
        &target,
        "-ex",
        "thread apply all bt",
        "-ex",
        "detach",
    ]);
    let sampled = run_sampler_command(state, &mut command, "gdb", move |group, child| {
        let raw = i32::try_from(group).map_err(|error| error.to_string())?;
        let pid = Pid::from_raw(raw).ok_or_else(|| "gdb has no valid process id".to_owned())?;
        // The shell read holds GDB until the ptrace grant is in place.
        grant_ptrace(pid)?;
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "gdb did not open its command input".to_owned())?;
        stdin.write_all(b"\n").map_err(|error| error.to_string())?;
        Ok(())
    });
    match (sampled, clear_ptrace()) {
        (Ok(trace), Ok(())) => Ok(trace),
        (Err(note), Ok(())) => Err(note),
        (Ok(trace), Err(error)) => Err(format!(
            "{trace}\nthread backtrace unavailable (could not clear gdb ptrace permission: {error})"
        )),
        (Err(note), Err(error)) => Err(format!(
            "{note}; could not clear gdb ptrace permission: {error}"
        )),
    }
}

// Exempt: macOS-only sampler; mutants run on Linux, where it is not compiled.
// The macOS test exercises this function through a fake command.
#[cfg(target_os = "macos")]
#[cfg_attr(false, mutants::skip)]
fn sample_macos(
    state: &Arc<Mutex<SamplerState>>,
    mut command: std::process::Command,
    target: u32,
) -> Result<String, String> {
    let target = target.to_string();
    command.args([target.as_str(), "1"]);
    run_sampler_command(state, &mut command, "sample", |_, _| Ok(()))
}

/// Sample a child process after a timeout when diagnostics are enabled.
/// On Linux the child must have granted this process ptrace permission before exec.
pub fn child_backtrace(pid: u32) -> Option<String> {
    let setting = std::env::var_os("FIBER_DEADLINE_BACKTRACE");
    timeout_note(setting.as_deref(), || {
        #[cfg(target_os = "linux")]
        {
            let state = Arc::new(Mutex::new(SamplerState::default()));
            let command = std::process::Command::new("gdb");
            thread_backtrace(
                state,
                Deadline::after(Duration::from_secs(10)),
                move |state| sample_linux(&state, command, pid, |_| Ok(()), || Ok(())),
                |group| {
                    crate::group::signal(group, rustix::process::Signal::KILL)
                        .map_err(|error| error.to_string())
                },
            )
        }
        #[cfg(target_os = "macos")]
        {
            let state = Arc::new(Mutex::new(SamplerState::default()));
            thread_backtrace(
                state,
                Deadline::after(Duration::from_secs(10)),
                move |state| {
                    sample_macos(&state, std::process::Command::new("/usr/bin/sample"), pid)
                },
                |group| {
                    crate::group::signal(group, rustix::process::Signal::KILL)
                        .map_err(|error| error.to_string())
                },
            )
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = pid;
            "thread backtrace unavailable (unsupported platform)".into()
        }
    })
}

/// A test's hang guard, started at its first operation, and the per-wait
/// bounds it mints. The root's [`left`](Deadline::left) is a fresh
/// [`WAIT`] measured at the call, capped by what remains of [`WAITS`];
/// [`start_wait`](Deadline::start_wait) fixes one wait's bound at the call,
/// still capped by the guard, and that bound never refreshes. The waits of
/// one test end by [`BUDGET`].
#[derive(Clone, Copy)]
pub struct Deadline {
    start: Instant,
    wait: Duration,
    waits: Duration,
    cleanup: Duration,
    clock: &'static dyn Clock,
    wait_start: Option<Instant>,
}

impl Deadline {
    /// A deadline on the process clock, starting now.
    pub fn start() -> Self {
        Self::on(&PROCESS_CLOCK)
    }

    /// A deadline on `clock`, starting at its `now()`. For arithmetic tests
    /// only: a receive through it waits the fake remaining time on the wall
    /// clock, at most [`WAIT`]. A clock whose `now()` moves backwards
    /// renews it; [`crate::clock::Manual`] moves backwards only past
    /// offset overflow.
    pub fn on(clock: &'static dyn Clock) -> Self {
        Self {
            start: clock.now(),
            wait: WAIT,
            waits: WAITS,
            cleanup: CLEANUP,
            clock,
            wait_start: None,
        }
    }

    /// A deadline on the process clock with `wait` for its wait and its
    /// guard. For one wait outside a test's own deadline, such as a fixed
    /// bound a fake keeps.
    pub fn after(wait: Duration) -> Self {
        Self {
            start: PROCESS_CLOCK.now(),
            wait,
            waits: wait,
            cleanup: wait,
            clock: &PROCESS_CLOCK,
            wait_start: None,
        }
    }

    /// A shorter deadline derived from this one, keeping this deadline's
    /// clock: it starts now on that clock, with `wait` for its wait, guard
    /// and cleanup alike, capped by what this deadline has
    /// [`left`](Deadline::left). Derived from a
    /// [`Manual`](crate::clock::Manual) root with a ten-second bound, it
    /// reads ten seconds at once and zero once the fake clock advances ten
    /// seconds.
    pub fn within(&self, wait: Duration) -> Self {
        let bound = wait.min(self.left());
        Self {
            start: self.clock.now(),
            wait: bound,
            waits: bound,
            cleanup: bound,
            clock: self.clock,
            wait_start: None,
        }
    }

    /// Starts one wait now: the returned deadline's
    /// [`left`](Deadline::left) is [`WAIT`] minus the span since this call
    /// (`wait` for an [`after`](Deadline::after) deadline), still capped by
    /// what remains of [`WAITS`], and never refreshes. Call it once at a
    /// wait's entry, before its first receive, and take every part of that
    /// wait through the result; one-off receives keep using the root.
    pub fn start_wait(&self) -> Self {
        Self {
            wait_start: Some(self.clock.now()),
            ..*self
        }
    }

    /// What remains for success-path waits: on the root, [`WAIT`] fresh at
    /// the call, capped by what remains of [`WAITS`]; on a started wait,
    /// what remains of the bound fixed when the wait started, still capped
    /// by the guard. Zero once either end passes. It never panics; a wait
    /// handed zero takes only an already-arrived result, then runs its own
    /// timeout branch. No `Instant + Duration` is computed anywhere, so no
    /// constructor or accessor panics for any [`Duration`], including
    /// [`Duration::MAX`].
    pub fn left(&self) -> Duration {
        let elapsed = self.clock.now().saturating_duration_since(self.start);
        let guard = self.waits.saturating_sub(elapsed);
        match self.wait_start {
            None => self.wait.min(guard),
            Some(fixed) => {
                let spent = self.clock.now().saturating_duration_since(fixed);
                self.wait.saturating_sub(spent).min(guard)
            }
        }
    }

    /// What remains for cleanup waits (a reap or group check after a wait
    /// expired, a watchdog's stand-down): zero from [`CLEANUP`] on.
    pub fn cleanup(&self) -> Duration {
        self.cleanup
            .saturating_sub(self.clock.now().saturating_duration_since(self.start))
    }

    /// A deadline whose [`left`](Deadline::left) is this one's
    /// [`cleanup`](Deadline::cleanup): a cleanup wait's own deadline.
    // Exempt: the phase sets wait and waits to cleanup together, so left's
    // guard term always dominates the wait term whether wait_start is kept
    // or reset; deleting the reset changes no bound any consumer sees, and
    // no test through left or cleanup can pin the difference
    // (`docs/testing/mutants.md`, "Proving a test bites").
    #[cfg_attr(false, mutants::skip)]
    pub fn cleanup_phase(&self) -> Self {
        Self {
            wait: self.cleanup,
            waits: self.cleanup,
            wait_start: None,
            ..*self
        }
    }

    /// What remains of the deadline from `rx`: exactly one
    /// [`Receiver::recv_timeout`] call with [`left`](Deadline::left). At
    /// zero it still returns a value that has already arrived, and
    /// `Err(Timeout)` otherwise. It never panics.
    #[allow(
        clippy::disallowed_methods,
        reason = "the one receive every test wait goes through"
    )]
    pub fn recv<T>(&self, rx: &Receiver<T>) -> Result<T, RecvTimeoutError> {
        rx.recv_timeout(self.left())
    }

    /// [`recv`](Deadline::recv), failing the test on expiry: `Timeout`
    /// panics naming what the test waited for, and `Disconnected` panics
    /// saying the sender hung up. Through [`#[track_caller]`](track_caller)
    /// the panic's `Location` is the caller's line.
    #[track_caller]
    #[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
    pub fn recv_or_fail<T>(&self, rx: &Receiver<T>, what: &str) -> T {
        self.recv_or_fail_with(rx, what, || {
            let setting = std::env::var_os("FIBER_DEADLINE_BACKTRACE");
            timeout_note(setting.as_deref(), || {
                #[cfg(target_os = "linux")]
                {
                    use rustix::process::{PTracer, Pid};

                    let state = Arc::new(Mutex::new(SamplerState::default()));
                    let command = std::process::Command::new("gdb");
                    thread_backtrace(
                        state,
                        Deadline::after(Duration::from_secs(10)),
                        move |state| {
                            sample_linux(
                                &state,
                                command,
                                process::id(),
                                |pid: Pid| {
                                    grant_gdb_ptrace(rustix::process::set_ptracer(
                                        PTracer::ProcessID(pid),
                                    ))
                                },
                                || {
                                    rustix::process::set_ptracer(PTracer::None)
                                        .map_err(|error| error.to_string())
                                },
                            )
                        },
                        |group| {
                            crate::group::signal(group, rustix::process::Signal::KILL)
                                .map_err(|error| error.to_string())
                        },
                    )
                }
                #[cfg(target_os = "macos")]
                {
                    let state = Arc::new(Mutex::new(SamplerState::default()));
                    let command = std::process::Command::new("/usr/bin/sample");
                    thread_backtrace(
                        state,
                        Deadline::after(Duration::from_secs(10)),
                        move |state| sample_macos(&state, command, process::id()),
                        |group| {
                            crate::group::signal(group, rustix::process::Signal::KILL)
                                .map_err(|error| error.to_string())
                        },
                    )
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                {
                    "thread backtrace unavailable (unsupported platform)".into()
                }
            })
        })
    }

    #[track_caller]
    #[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
    fn recv_or_fail_with<T>(
        &self,
        rx: &Receiver<T>,
        what: &str,
        timeout_note: impl FnOnce() -> Option<String>,
    ) -> T {
        match self.recv(rx) {
            Ok(value) => value,
            Err(RecvTimeoutError::Timeout) => match timeout_note() {
                Some(note) => panic!("waited until the deadline for {what}\n{note}"),
                None => panic!("waited until the deadline for {what}"),
            },
            Err(RecvTimeoutError::Disconnected) => {
                panic!("the sender for {what} hung up before sending")
            }
        }
    }
}

#[cfg(test)]
#[path = "deadline_tests.rs"]
mod tests;
