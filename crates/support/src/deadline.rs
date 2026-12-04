//! A test's hang guard and each wait's own bound (`docs/testing.md`, "Waits
//! and timeouts"): the root deadline caps every wait, and each wait gets a
//! fresh bound made when it starts, so one slow step does not use up a
//! later step's time.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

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
        match self.recv(rx) {
            Ok(value) => value,
            Err(RecvTimeoutError::Timeout) => {
                panic!("waited until the deadline for {what}")
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("the sender for {what} hung up before sending")
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test fixtures"
    )]

    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::Deadline;

    /// The floor bound used by tests that wait for a helper to succeed.
    pub(crate) const MUST_SUCCEED_WITHIN: Duration = Duration::from_secs(10);

    /// A unique temporary directory removed when the fixture is dropped.
    pub(crate) struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        pub(crate) fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(crate::mint(prefix));
            std::fs::create_dir(&path)
                .unwrap_or_else(|error| panic!("creating {}: {error}", path.display()));
            Self { path }
        }

        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            match std::fs::remove_dir_all(&self.path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) if std::thread::panicking() => {}
                Err(error) => panic!("removing {}: {error}", self.path.display()),
            }
        }
    }

    const MATCHING_WATCHDOG_SCRIPT: &str = r#"[ -n "$FIBER_SUPPORT_WATCHDOG_PATTERN" ] || exit 2; read -r line || { out="${TMPDIR:-/tmp}/fiber-support-watchdog-$$"; pgrep -f -- "$FIBER_SUPPORT_WATCHDOG_PATTERN" > "$out" 2>/dev/null & lookup=$!; (trap 'kill -9 "$timer" 2>/dev/null; wait "$timer" 2>/dev/null; exit 0' TERM; sleep 3 & timer=$!; wait "$timer" 2>/dev/null; kill -9 "$lookup" 2>/dev/null) & killer=$!; wait "$lookup" 2>/dev/null; kill -TERM "$killer" 2>/dev/null; wait "$killer" 2>/dev/null; wait "$lookup" 2>/dev/null; for p in $(cat "$out" 2>/dev/null); do [ "$p" -gt 1 ] || continue; kill -s KILL -- "-$p"; kill -s KILL "$p"; done; rm -f "$out"; }"#;

    /// Kills a test child process group if its test unwinds before reaping it.
    pub(crate) struct Watchdog {
        child: Child,
        stdin: ChildStdin,
    }

    impl Watchdog {
        pub(crate) fn group(group: u32) -> Self {
            if crate::group::refused(group) || i32::try_from(group).is_err() {
                panic!("refusing invalid watchdog process group {group}");
            }
            let mut command = Command::new("sh");
            command
                .args([
                    "-c",
                    "[ \"$1\" -gt 1 ] || exit 2; read -r _ || kill -s KILL -- \"-$1\"",
                    "fiber-support-test-watchdog",
                ])
                .arg(group.to_string());
            Self::spawn(command).unwrap_or_else(|error| {
                let _killed = crate::group::signal(group, rustix::process::Signal::KILL);
                panic!("starting process-group watchdog for {group}: {error}");
            })
        }

        /// Kills every process carrying a unique marker on its command line
        /// if the test unwinds before it learns the process-group id.
        pub(crate) fn matching() -> (Self, String) {
            const PREFIX: &str = "fiber-support-child-";
            const PATTERN_VAR: &str = "FIBER_SUPPORT_WATCHDOG_PATTERN";

            let marker = crate::mint(PREFIX);
            let suffix = marker
                .strip_prefix('f')
                .expect("the marker starts with the fixed prefix");
            let pattern = format!("[f]{suffix}");
            let mut command = Command::new("sh");
            command
                .args([
                    "-c",
                    MATCHING_WATCHDOG_SCRIPT,
                    "fiber-support-matching-watchdog",
                ])
                .env(PATTERN_VAR, pattern);
            (
                Self::spawn(command)
                    .unwrap_or_else(|error| panic!("starting matching process watchdog: {error}")),
                marker,
            )
        }

        fn spawn(mut command: Command) -> std::io::Result<Self> {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0);
            let mut child = command.spawn()?;
            let stdin = child.stdin.take().expect("watchdog stdin is piped");
            Ok(Self { child, stdin })
        }

        pub(crate) fn stand_down(self, deadline: Deadline) {
            let Self {
                mut child,
                mut stdin,
            } = self;
            if let Err(error) = writeln!(stdin) {
                panic!("standing down a process-group watchdog: {error}");
            }
            drop(stdin);

            let (done, finished) = mpsc::channel();
            std::thread::spawn(move || {
                let _sent = done.send(child.wait());
            });
            let left = deadline.left();
            match deadline.recv(&finished) {
                Ok(Ok(status)) if status.success() => {}
                Ok(Ok(status)) => panic!("process-group watchdog exited with {status}"),
                Ok(Err(error)) => panic!("waiting for process-group watchdog: {error}"),
                Err(_) => panic!("waited {left:?} for process-group watchdog to exit"),
            }
        }
    }
}

#[cfg(test)]
#[path = "deadline_tests.rs"]
mod tests;
