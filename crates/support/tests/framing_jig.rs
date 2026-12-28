//! The built framing jig's old-mode journeys: what the wire line reader
//! returns for a torn fragment, a whole line, empty input, CRLF and an
//! over-long line.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};

use rustix::process::Signal;

#[path = "support/mod.rs"]
mod test_support;
use support::deadline::Deadline;
use test_support::{MUST_SUCCEED_WITHIN, TempDir, Watchdog};

/// Restores the leak-scan nonce and nextest identity to a cleared child env.
fn child_env() -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    ["FIBER_CHECK_RUN", "NEXTEST_BINARY_ID", "NEXTEST_TEST_NAME"]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
}

/// The built `framing` example in the Cargo profile's examples directory.
/// Warming before returning absorbs the first-exec stall before each test.
fn example_executable() -> PathBuf {
    test_support::jig::executable("framing")
}

use test_support::jig::{assert_jig_fresh, example_directory};

struct Jig {
    out: mpsc::Receiver<String>,
    exited: mpsc::Receiver<std::io::Result<ExitStatus>>,
    group: u32,
    watchdog: Option<Watchdog>,
    reaped: bool,
}

impl Jig {
    fn spawn(file: &Path, extra: &[&str]) -> Self {
        let warmed = example_executable();
        let mut child = Command::new(&warmed)
            .arg(file)
            .args(extra)
            .env_clear()
            .envs(child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .process_group(0)
            .spawn()
            .unwrap();
        let group = child.id();
        let watchdog = Some(Watchdog::group(group));
        let mut stdout = child.stdout.take().unwrap();
        let (out_tx, out) = mpsc::channel();
        thread::spawn(move || {
            let mut text = String::new();
            let _read = std::io::Read::read_to_string(&mut stdout, &mut text);
            let _sent = out_tx.send(text);
        });
        let (exit_tx, exited) = mpsc::channel();
        thread::spawn(move || {
            let _sent = exit_tx.send(child.wait());
        });
        Self {
            out,
            exited,
            group,
            watchdog,
            reaped: false,
        }
    }

    /// The jig's stdout, after it exits successfully.
    fn output(mut self) -> String {
        let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
        let text = deadline.recv_or_fail(&self.out, "the jig printed its lines");
        let status = deadline
            .recv_or_fail(&self.exited, "the jig exited")
            .unwrap();
        self.reaped = true;
        assert!(status.success(), "the jig ran its file: {status}");
        assert!(!support::group::alive(self.group));
        self.watchdog
            .take()
            .unwrap()
            .stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
        text
    }
}

impl Drop for Jig {
    fn drop(&mut self) {
        if !self.reaped {
            let _killed = support::group::signal(self.group, Signal::KILL);
            let _reaped = Deadline::after(MUST_SUCCEED_WITHIN).recv(&self.exited);
        }
        if let Some(watchdog) = self.watchdog.take() {
            if support::group::alive(self.group) {
                drop(watchdog);
            } else {
                watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
            }
        }
    }
}

/// Runs the jig over `bytes` with `extra` args and returns its stdout. The
/// temporary file lives until the jig exits.
fn run_case(bytes: &[u8], extra: &[&str]) -> String {
    let temp = TempDir::new("framing-jig");
    let file: PathBuf = temp.path().join("input");
    std::fs::write(&file, bytes).unwrap();
    Jig::spawn(&file, extra).output()
}

#[test]
fn example_directory_follows_both_cargo_test_executable_layouts() {
    let cases = [
        ("target/debug/deps/framing-1234", "target/debug/examples"),
        (
            "target/release/deps/framing-1234",
            "target/release/examples",
        ),
        (
            "target/debug/build/support-1234/out/framing-1234",
            "target/debug/examples",
        ),
        (
            "custom-target/release/build/support-1234/out/framing-1234",
            "custom-target/release/examples",
        ),
        (
            "target/debug/build/support/1234/out/framing-1234",
            "target/debug/examples",
        ),
        (
            "target/release/build/support/1234/out/framing-1234",
            "target/release/examples",
        ),
        (
            "custom-target/release/build/support/1234/out/framing-1234",
            "custom-target/release/examples",
        ),
        (
            "target/debug/build/build/1234/out/framing-1234",
            "target/debug/examples",
        ),
    ];
    for (executable, expected) in cases {
        assert_eq!(
            example_directory(Path::new(executable)),
            Some(PathBuf::from(expected)),
            "executable {executable}"
        );
    }
    for executable in [
        "target/debug/framing-1234",
        "target/debug/builds/support-1234/out/framing-1234",
    ] {
        assert_eq!(example_directory(Path::new(executable)), None);
    }
}

#[test]
fn freshness_check_refuses_stale_or_missing_inputs() {
    let temp = TempDir::new("framing-jig-freshness");
    let binary = temp.path().join("framing");
    let source = temp.path().join("source.rs");
    let dep_info = temp.path().join("framing.d");
    std::fs::write(&binary, b"binary").unwrap();
    assert_jig_fresh(&binary);
    std::fs::write(&source, b"source").unwrap();

    let older = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    let newer = SystemTime::UNIX_EPOCH + Duration::from_secs(2);
    set_modified(&binary, older);
    set_modified(&source, newer);
    std::fs::write(&dep_info, format!("target: {}\n", source.display())).unwrap();
    let stale = std::panic::catch_unwind(|| assert_jig_fresh(&binary));
    assert!(
        stale.is_err(),
        "a source newer than the binary refuses the jig"
    );

    let missing = temp.path().join("missing-source.rs");
    std::fs::write(&dep_info, format!("target: {}\n", missing.display())).unwrap();
    let absent = std::panic::catch_unwind(|| assert_jig_fresh(&binary));
    assert!(absent.is_err(), "a missing listed source refuses the jig");

    std::fs::write(&dep_info, "malformed dep-info\n").unwrap();
    let malformed = std::panic::catch_unwind(|| assert_jig_fresh(&binary));
    assert!(malformed.is_err(), "malformed dep-info refuses the jig");
}

fn set_modified(path: &Path, modified: SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
}

fn error_after_arg(cut: usize) -> String {
    cut.to_string()
}

#[test]
fn a_torn_fragment_is_lost_with_an_empty_follow_up() {
    let fragment = br#"{"id":"c_2","command":"prompt"}"#;
    let cut = error_after_arg(fragment.len() - 1);
    let out = run_case(fragment, &["--error-after", &cut]);
    assert_eq!(out, "first: err WouldBlock\nsecond: none\n");
}

#[test]
fn a_whole_line_reads_then_ends() {
    let line = br#"{"id":"c_2","command":"prompt"}"#.to_vec();
    let mut bytes = line.clone();
    bytes.push(b'\n');
    let cut = error_after_arg(bytes.len());
    let out = run_case(&bytes, &["--error-after", &cut]);
    assert_eq!(
        out,
        "first: ok {\"id\":\"c_2\",\"command\":\"prompt\"}\nsecond: none\n"
    );
}

#[test]
fn empty_input_ends_at_once() {
    let out = run_case(b"", &["--error-after", "0"]);
    assert_eq!(out, "first: none\nsecond: none\n");
}

#[test]
fn a_crlf_line_strips_the_cr() {
    let out = run_case(b"a\r\n", &["--error-after", "3"]);
    assert_eq!(out, "first: ok a\nsecond: none\n");
}

#[test]
fn an_over_long_line_errors_on_both_reads() {
    let out = run_case(b"abcd", &["--error-after", "4", "--max", "3"]);
    assert_eq!(out, "first: err InvalidData\nsecond: err InvalidData\n");
}

#[test]
fn the_new_mode_returns_the_torn_fragment_with_the_error() {
    let line = br#"{"id":"c_2","command":"prompt"}"#;
    let fragment = &line[..line.len() - 1];
    let cut = error_after_arg(fragment.len());
    let out = run_case(line, &["--error-after", &cut, "--mode", "new"]);
    assert_eq!(
        out,
        format!(
            "first: err WouldBlock partial {}\nsecond: none\n",
            String::from_utf8_lossy(fragment)
        )
    );
}

#[test]
fn the_new_mode_matches_the_old_mode_past_a_whole_line() {
    let mut bytes = br#"{"id":"c_2","command":"prompt"}"#.to_vec();
    bytes.push(b'\n');
    let cut = error_after_arg(bytes.len());
    let out = run_case(&bytes, &["--error-after", &cut, "--mode", "new"]);
    assert_eq!(
        out,
        "first: ok {\"id\":\"c_2\",\"command\":\"prompt\"}\nsecond: none\n"
    );
}

#[test]
fn the_new_mode_matches_the_old_mode_on_empty_input() {
    let out = run_case(b"", &["--error-after", "0", "--mode", "new"]);
    assert_eq!(out, "first: none\nsecond: none\n");
}

#[test]
fn the_new_mode_matches_the_old_mode_on_crlf() {
    let out = run_case(b"a\r\n", &["--error-after", "3", "--mode", "new"]);
    assert_eq!(out, "first: ok a\nsecond: none\n");
}

#[test]
fn the_new_mode_matches_the_old_mode_on_an_over_long_line() {
    let out = run_case(
        b"abcd",
        &["--error-after", "4", "--max", "3", "--mode", "new"],
    );
    assert_eq!(out, "first: err InvalidData\nsecond: err InvalidData\n");
}
