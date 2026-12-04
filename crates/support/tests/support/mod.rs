#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    dead_code,
    reason = "shared helpers have callers in separate test binaries"
)]

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use support::deadline::Deadline;

/// The floor bound used by tests that wait for a helper to succeed.
pub(crate) const MUST_SUCCEED_WITHIN: Duration = Duration::from_secs(10);

// debt: ceiling two implementations, one in each crate. Upgrade trigger: a third copy is
// needed; consolidate without restoring support's fakes dev edge.
/// A unique temporary directory removed when the fixture is dropped.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(support::mint(prefix));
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

// debt: ceiling two matching-watchdog scripts, one in each crate. Upgrade trigger: a third copy
// is needed; consolidate without restoring support's fakes dev edge.
const MATCHING_WATCHDOG_SCRIPT: &str = r#"[ -n "$FIBER_SUPPORT_WATCHDOG_PATTERN" ] || exit 2; read -r line || { out="${TMPDIR:-/tmp}/fiber-support-watchdog-$$"; pgrep -f -- "$FIBER_SUPPORT_WATCHDOG_PATTERN" > "$out" 2>/dev/null & lookup=$!; (trap 'kill -9 "$timer" 2>/dev/null; wait "$timer" 2>/dev/null; exit 0' TERM; sleep 3 & timer=$!; wait "$timer" 2>/dev/null; kill -9 "$lookup" 2>/dev/null) & killer=$!; wait "$lookup" 2>/dev/null; kill -TERM "$killer" 2>/dev/null; wait "$killer" 2>/dev/null; wait "$lookup" 2>/dev/null; for p in $(cat "$out" 2>/dev/null); do [ "$p" -gt 1 ] || continue; kill -s KILL -- "-$p"; kill -s KILL "$p"; done; rm -f "$out"; }"#;

// debt: ceiling two implementations, one in each crate. Upgrade trigger: a third copy is
// needed; consolidate without restoring support's fakes dev edge.
/// Kills a test child process group if its test unwinds before reaping it.
pub(crate) struct Watchdog {
    child: Child,
    stdin: ChildStdin,
}

impl Watchdog {
    pub(crate) fn group(group: u32) -> Self {
        if support::group::refused(group) || i32::try_from(group).is_err() {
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
            let _killed = support::group::signal(group, rustix::process::Signal::KILL);
            panic!("starting process-group watchdog for {group}: {error}");
        })
    }

    // debt: ceiling two implementations, one in each crate. Upgrade trigger: a third copy is
    // needed; consolidate without restoring support's fakes dev edge.
    /// Kills every process carrying a unique marker on its command line
    /// if the test unwinds before it learns the process-group id.
    pub(crate) fn matching() -> (Self, String) {
        const PREFIX: &str = "fiber-support-child-";
        const PATTERN_VAR: &str = "FIBER_SUPPORT_WATCHDOG_PATTERN";

        let marker = support::mint(PREFIX);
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
        thread::spawn(move || {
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

// debt: ceiling two implementations, one in each crate. Upgrade trigger: a third copy is
// needed; consolidate without restoring support's fakes dev edge.
pub(crate) fn group_empties(group: u32, deadline: Deadline) -> bool {
    while support::group::alive(group) {
        if deadline.left().is_zero() {
            return false;
        }
        thread::yield_now();
    }
    true
}
