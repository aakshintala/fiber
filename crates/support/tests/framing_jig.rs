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
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};

use rustix::process::Signal;
use support::deadline::Deadline;

const MUST_SUCCEED_WITHIN: Duration = Duration::from_secs(10);
const JIG_START_WITHIN: Duration = Duration::from_secs(50);

// debt: P3 support-fixture duplication, remove when #4972 adds shared integration test support.
/// A unique temporary directory removed when the fixture is dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(support::mint(prefix));
        std::fs::create_dir(&path)
            .unwrap_or_else(|error| panic!("creating {}: {error}", path.display()));
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        match std::fs::remove_dir_all(&self.0) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) if std::thread::panicking() => {}
            Err(error) => panic!("removing {}: {error}", self.0.display()),
        }
    }
}

/// A watchdog that kills a test's process group if the test unwinds.
struct Watchdog {
    child: Child,
    stdin: ChildStdin,
}

impl Watchdog {
    fn group(group: u32) -> Self {
        if support::group::refused(group) || i32::try_from(group).is_err() {
            panic!("refusing invalid watchdog process group {group}");
        }
        let mut command = Command::new("sh");
        let mut child = match command
            .args([
                "-c",
                "[ \"$1\" -gt 1 ] || exit 2; read -r line || kill -s KILL -- \"-$1\"",
                "framing-jig-watchdog",
            ])
            .arg(group.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                let _killed = support::group::signal(group, Signal::KILL);
                panic!("starting process-group watchdog for {group}: {error}");
            }
        };
        let stdin = child.stdin.take().expect("watchdog stdin is piped");
        Self { child, stdin }
    }

    fn stand_down(self, deadline: Deadline) {
        let Self {
            mut child,
            mut stdin,
        } = self;
        writeln!(stdin).expect("watchdog accepts its stand-down line");
        drop(stdin);
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            let _sent = done.send(child.wait());
        });
        deadline
            .recv(&finished)
            .expect("watchdog exits within its deadline")
            .expect("watchdog wait succeeds");
    }
}

/// Restores the leak-scan nonce and nextest identity to a cleared child env.
fn child_env() -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    ["FIBER_CHECK_RUN", "NEXTEST_BINARY_ID", "NEXTEST_TEST_NAME"]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
}

/// The built `framing` example beside the test binary: the jig the tests drive.
/// Warming before returning absorbs the first-exec stall before each test.
fn example_executable() -> PathBuf {
    let path = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples/framing");
    assert_jig_fresh(&path);
    warm_up(&path);
    path
}

/// Refuses a framing jig older than any source listed in its Cargo dep-info.
fn assert_jig_fresh(binary: &Path) {
    let Some(stale) = stale_evidence(binary) else {
        return;
    };
    panic!(
        "stale jig binary {}: {} is not older than the binary, missing, or unreadable; rebuild the examples with `cargo build --examples`",
        binary.display(),
        stale.display()
    );
}

fn stale_evidence(binary: &Path) -> Option<PathBuf> {
    let mut dep_info_name = binary.file_name()?.to_owned();
    dep_info_name.push(".d");
    let dep_info = binary.with_file_name(dep_info_name);
    let text = match std::fs::read_to_string(&dep_info) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(dep_info),
    };
    let dependencies = match dep_info_dependencies(&text) {
        Some(dependencies) => dependencies,
        None => return Some(dep_info),
    };
    let binary_mtime = std::fs::metadata(binary)
        .and_then(|metadata| metadata.modified())
        .ok()?;
    for dependency in dependencies {
        let dependency = PathBuf::from(dependency);
        if dependency
            .components()
            .any(|component| component.as_os_str() == ".git")
        {
            continue;
        }
        let stale = match std::fs::metadata(&dependency).and_then(|metadata| metadata.modified()) {
            Ok(modified) => modified >= binary_mtime,
            Err(_) => true,
        };
        if stale {
            return Some(dependency);
        }
    }
    None
}

fn dep_info_dependencies(text: &str) -> Option<Vec<String>> {
    let rule = text
        .lines()
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let (target, dependencies) = rule.split_once(':')?;
    if target.trim().is_empty() {
        return None;
    }
    let dependencies = make_words(dependencies);
    if dependencies.is_empty() {
        return None;
    }
    Some(dependencies)
}

fn make_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut escaped = false;
    for ch in input.chars() {
        if escaped {
            word.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch.is_whitespace() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        } else {
            word.push(ch);
        }
    }
    if escaped {
        word.push('\\');
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

fn group_empties(group: u32, deadline: Deadline) -> bool {
    while support::group::alive(group) {
        if deadline.left().is_zero() {
            return false;
        }
        thread::yield_now();
    }
    true
}

fn warm_up(path: &Path) {
    let child = Command::new(path)
        .arg("--bogus")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("the framing jig starts for warm-up");
    let group = child.id();
    let watchdog = Watchdog::group(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let _sent = done.send(child.wait_with_output());
    });
    let output = match Deadline::after(JIG_START_WITHIN).recv(&finished) {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => panic!("collecting framing jig warm-up output: {error}"),
        Err(_) => {
            let _killed = support::group::signal(group, Signal::KILL);
            let reaped = Deadline::after(MUST_SUCCEED_WITHIN).recv(&finished).is_ok();
            panic!("the framing jig did not start within {JIG_START_WITHIN:?} (reaped: {reaped})");
        }
    };
    assert!(
        group_empties(group, Deadline::after(MUST_SUCCEED_WITHIN)),
        "the framing jig warm-up left its process group behind"
    );
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(output.status.code(), Some(2));
}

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
