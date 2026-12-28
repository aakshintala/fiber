//! The extension case runner (`docs/testing.md`, "Testing an extension"):
//! discovery, child isolation, exit mapping and process-group cleanup.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "linux"))]
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contract::clock::{Clock, Wake};
use fakes::Deadline;
use fakes::{Watchdog, group_empties, matching_exits};
use rustix::process::Signal;
use serde_json::json;

use super::{
    ChildEnvironment, MAX_SOCKET_PATH, RunDirectory, RunOptions, RunTimeouts, WaitSignal,
    child_command, discover_cases, extension_test, extension_test_with, longest_planned_socket,
};

const TEST_WAIT: Duration = Duration::from_secs(15);
const WAIT: Duration = TEST_WAIT;
const PID_EXIT_POLL: Duration = Duration::from_millis(50);
const WAIT_SIGNAL_BOUND: Duration = Duration::from_millis(50);

fn empty_group(_group: u32) -> bool {
    false
}

struct Setup {
    root: fakes::TempDir,
    package: PathBuf,
}

impl Setup {
    fn new() -> Self {
        let root = fakes::TempDir::new("fiber-extension-test");
        let package = root.path().join("package");
        fs::create_dir_all(package.join("tests")).unwrap();
        fs::write(
            package.join("extension.json"),
            json!({"name":"github.com/acme/runner-fixture","version":"v1.0.0","fiber":"0.0.0","api":1}).to_string(),
        )
        .unwrap();
        Self { root, package }
    }

    fn case(&self, name: &str) -> PathBuf {
        let path = self.package.join("tests").join(name);
        fs::write(&path, "{}").unwrap();
        path
    }

    fn options(&self, clock: Arc<dyn Clock>, fiber_prefix: Vec<OsString>) -> RunOptions {
        RunOptions {
            clock,
            timeouts: RunTimeouts {
                case: Duration::from_secs(60),
                second_sigterm: Duration::from_secs(1),
                term_grace: Duration::from_secs(5),
                reap: Duration::from_secs(5),
            },
            environment: ChildEnvironment {
                path: Some(OsString::from("/bin:/usr/bin")),
                home: Some(OsString::from("/tmp/fiber-test-home")),
            },
            temp_root: PathBuf::from("/tmp"),
            fiber_prefix,
            group_signal: Arc::new(support::group::signal),
            group_probe: support::group::alive,
        }
    }
}

fn write_case(package: &Path, name: &str) {
    let path = package.join("tests").join(name);
    fs::write(&path, "{}").unwrap();
}

#[test]
fn discovery_sorts_direct_json_cases_and_ignores_other_files_and_directories() {
    let setup = Setup::new();
    write_case(&setup.package, "b.json");
    write_case(&setup.package, "a.json");
    fs::write(setup.package.join("tests/notes.md"), "not a case").unwrap();
    fs::create_dir_all(setup.package.join("tests/sub")).unwrap();
    write_case(&setup.package, "sub/c.json");
    fs::create_dir(setup.package.join("tests/ignored.json")).unwrap();

    let cases = discover_cases(&setup.package).unwrap();
    let names: Vec<_> = cases
        .iter()
        .map(|path| path.file_name().unwrap().as_bytes())
        .collect();
    assert_eq!(names, [b"a.json", b"b.json"]);
}

#[test]
fn a_missing_manifest_is_a_usage_error_naming_the_path() {
    let setup = Setup::new();
    fs::remove_file(setup.package.join("extension.json")).unwrap();
    let options = setup.options(fakes::clock::FakeClock::new(), Vec::new());
    let mut out = Vec::new();
    let mut err = Vec::new();

    let code = extension_test_with(
        Some(&setup.package),
        Path::new("/bin/false"),
        env!("CARGO_PKG_VERSION"),
        &options,
        &mut out,
        &mut err,
    );

    assert_eq!(code, 2);
    assert!(out.is_empty());
    let error = String::from_utf8(err).unwrap();
    assert!(
        error.contains(&setup.package.display().to_string()),
        "{error}"
    );
    assert_eq!(error.lines().count(), 1, "{error}");
}

#[test]
fn discover_cases_ignores_a_missing_tests_directory_but_rejects_a_file() {
    let setup = Setup::new();
    let tests = setup.package.join("tests");
    fs::remove_dir(&tests).unwrap();
    assert_eq!(
        discover_cases(&setup.package).unwrap(),
        Vec::<PathBuf>::new()
    );

    fs::write(&tests, "not a directory").unwrap();
    let error = discover_cases(&setup.package).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
}

#[test]
fn a_package_without_a_tests_directory_has_no_cases() {
    let setup = Setup::new();
    fs::remove_dir(setup.package.join("tests")).unwrap();
    let options = setup.options(fakes::clock::FakeClock::new(), Vec::new());
    let mut out = Vec::new();
    let mut err = Vec::new();

    let code = extension_test_with(
        Some(&setup.package),
        Path::new("/bin/false"),
        env!("CARGO_PKG_VERSION"),
        &options,
        &mut out,
        &mut err,
    );

    assert_eq!(code, 1);
    assert!(err.is_empty());
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!(
            "no cases in {}/tests\n",
            setup.package.canonicalize().unwrap().display()
        )
    );
}

#[test]
fn a_package_with_no_case_files_prints_the_no_cases_line_and_fails() {
    let setup = Setup::new();
    fs::write(setup.package.join("tests/notes.md"), "not a case").unwrap();
    fs::create_dir(setup.package.join("tests/sub")).unwrap();
    let options = setup.options(fakes::clock::FakeClock::new(), Vec::new());
    let mut out = Vec::new();
    let mut err = Vec::new();

    let code = extension_test_with(
        Some(&setup.package),
        Path::new("/bin/false"),
        env!("CARGO_PKG_VERSION"),
        &options,
        &mut out,
        &mut err,
    );

    assert_eq!(code, 1);
    assert!(err.is_empty());
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!(
            "no cases in {}/tests\n",
            setup.package.canonicalize().unwrap().display()
        )
    );
}

#[test]
fn planned_case_sockets_fit_a_fifty_byte_temp_root() {
    let root = PathBuf::from("r".repeat(50));
    let socket = longest_planned_socket(&root);
    assert!(
        socket.as_os_str().len() < MAX_SOCKET_PATH,
        "{socket:?} leaves no room for a 50-byte temp root"
    );
}

#[test]
fn a_temp_root_without_room_for_sockets_is_a_usage_error() {
    let setup = Setup::new();
    let mut options = setup.options(fakes::clock::FakeClock::new(), Vec::new());
    options.temp_root = PathBuf::from("r".repeat(60));
    let mut out = Vec::new();
    let mut err = Vec::new();

    let code = extension_test_with(
        Some(&setup.package),
        Path::new("/bin/false"),
        env!("CARGO_PKG_VERSION"),
        &options,
        &mut out,
        &mut err,
    );

    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            "fiber: {} would need a {}-byte session socket path, past the 100-byte limit; set TMPDIR to a shorter directory\n",
            options.temp_root.display(),
            longest_planned_socket(&options.temp_root).as_os_str().len(),
        )
    );
}

#[test]
fn a_case_child_uses_the_running_binary_and_only_the_explicit_environment() {
    let setup = Setup::new();
    let case = setup.case("one.json");
    let home = setup.root.path().join("case-home");
    let workspace = setup.root.path().join("case-workspace");
    let environment = ChildEnvironment {
        path: Some(OsString::from("/bin:/usr/bin")),
        home: Some(OsString::from("/home/owner")),
    };

    let command = child_command(
        Path::new("/opt/fiber"),
        &case,
        &home,
        &workspace,
        &environment,
        &[],
    );

    assert_eq!(command.get_program(), "/opt/fiber");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [
            OsString::from("extension-case"),
            case.as_os_str().to_owned()
        ]
    );
    assert_eq!(command.get_current_dir(), Some(workspace.as_path()));
    let environment: Vec<_> = command
        .get_envs()
        .map(|(key, value)| (key.to_owned(), value.map(OsString::from)))
        .collect();
    assert_eq!(
        environment,
        [
            (
                OsString::from("FIBER_HOME"),
                Some(home.as_os_str().to_owned())
            ),
            (OsString::from("HOME"), Some(OsString::from("/home/owner"))),
            (
                OsString::from("PATH"),
                Some(OsString::from("/bin:/usr/bin"))
            ),
        ]
    );
}

fn script_prefix(script: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-c"),
        fs::read_to_string(script).unwrap().into(),
        OsString::from("stand-in"),
    ]
}

fn run_in_thread(
    package: PathBuf,
    fiber: PathBuf,
    options: RunOptions,
) -> mpsc::Receiver<(i32, String, String)> {
    run_in_thread_with_version(package, fiber, env!("CARGO_PKG_VERSION"), options)
}

fn run_in_thread_with_version(
    package: PathBuf,
    fiber: PathBuf,
    fiber_version: &'static str,
    options: RunOptions,
) -> mpsc::Receiver<(i32, String, String)> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = extension_test_with(
            Some(&package),
            &fiber,
            fiber_version,
            &options,
            &mut out,
            &mut err,
        );
        let _sent = send.send((
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        ));
    });
    receive
}

#[test]
fn child_exit_codes_map_to_ok_and_fail_with_stdout_reasons() {
    let setup = Setup::new();
    setup.case("pass.json");
    setup.case("pass-again.json");
    setup.case("fail.json");
    let script = setup.root.path().join("stand-in.sh");
    fs::write(
        &script,
        "case \"$2\" in *pass.json) printf 'ok pass\\n'; exit 0;; *pass-again.json) printf 'ok pass again\\n'; exit 0;; *) printf 'FAIL fail\\nstand-in reason\\n'; exit 1;; esac\n",
    )
    .unwrap();
    let options = setup.options(fakes::clock::FakeClock::new(), script_prefix(&script));
    let receive = run_in_thread(setup.package.clone(), PathBuf::from("/bin/sh"), options);

    let (code, out, err) = Deadline::after(TEST_WAIT).recv(&receive).unwrap();
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "FAIL fail\n  stand-in reason\nok pass again\nok pass\n2 passed, 1 failed\n"
    );
    assert!(err.is_empty());
}

#[test]
fn a_failed_case_prints_what_the_child_wrote_to_stderr() {
    let setup = Setup::new();
    setup.case("setup.json");
    let script = setup.root.path().join("stand-in.sh");
    fs::write(
        &script,
        "printf 'fiber: keeper_missing\\n' >&2; printf 'FAIL setup\\nsession setup failed\\n'; exit 1\n",
    )
    .unwrap();
    let options = setup.options(fakes::clock::FakeClock::new(), script_prefix(&script));
    let receive = run_in_thread(setup.package.clone(), PathBuf::from("/bin/sh"), options);

    let (code, out, _err) = Deadline::after(WAIT).recv(&receive).unwrap();
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "FAIL setup\n  session setup failed\n  fiber: keeper_missing\n0 passed, 1 failed\n"
    );
}

#[test]
fn a_case_the_runner_could_not_supervise_still_prints_its_stderr() {
    let setup = Setup::new();
    setup.case("setup.json");
    let ready = fakes::children::Ready::new(setup.root.path());
    let block = setup.root.path().join("release.fifo");
    let script = setup.root.path().join("stand-in.sh");
    fs::write(
        &script,
        "printf 'fiber: keeper_missing\\n' >&2; mkfifo \"$2\"; printf '%s\\n' \"$$\" > \"$1\"; read -r _ < \"$2\"\n",
    )
    .unwrap();
    let mut prefix = script_prefix(&script);
    prefix.extend([
        ready.path().as_os_str().to_owned(),
        block.as_os_str().to_owned(),
    ]);
    let clock = fakes::clock::FakeClock::new();
    let mut options = setup.options(Arc::clone(&clock) as Arc<dyn Clock>, prefix);
    let case_limit = options.timeouts.case;
    // The group dies, but the runner is told its signal failed.
    options.group_signal = Arc::new(|group, _signal| {
        support::group::signal(group, Signal::KILL)?;
        Err(support::group::Error::Refused(group))
    });
    let receive = run_in_thread(setup.package.clone(), PathBuf::from("/bin/sh"), options);
    let group = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let watchdog = Watchdog::group(group);

    clock.advance_when_parked(
        Some(clock.origin() + case_limit),
        None,
        case_limit,
        &Deadline::after(WAIT),
    );

    let (code, out, _err) = Deadline::after(WAIT).recv(&receive).unwrap();
    assert_eq!(code, 1);
    assert_eq!(
        out,
        format!(
            "FAIL setup\n  sending SIGTERM to case group: refusing to signal process group or process {group}\n  fiber: keeper_missing\n0 passed, 1 failed\n"
        )
    );
    watchdog.stand_down(fakes::Deadline::after(WAIT));
}

#[test]
fn all_passing_cases_exit_zero() {
    let setup = Setup::new();
    setup.case("pass.json");
    let script = setup.root.path().join("pass.sh");
    fs::write(&script, "printf 'ok pass\\n'; exit 0\n").unwrap();
    let options = setup.options(fakes::clock::FakeClock::new(), script_prefix(&script));

    let (code, out, err) = Deadline::after(TEST_WAIT)
        .recv(&run_in_thread(
            setup.package.clone(),
            PathBuf::from("/bin/sh"),
            options,
        ))
        .unwrap();

    assert_eq!(code, 0);
    assert_eq!(out, "ok pass\n1 passed, 0 failed\n");
    assert!(err.is_empty());
}

#[test]
fn extension_test_accepts_a_nonzero_requirement_at_the_running_version() {
    let setup = Setup::new();
    fs::write(
        setup.package.join("extension.json"),
        json!({
            "name": "github.com/acme/runner-fixture",
            "version": "v1.0.0",
            "fiber": "1.0.0",
            "api": 1
        })
        .to_string(),
    )
    .unwrap();
    setup.case("pass.json");
    let script = setup.root.path().join("pass.sh");
    fs::write(&script, "printf 'ok pass\\n'; exit 0\n").unwrap();
    let options = setup.options(fakes::clock::FakeClock::new(), script_prefix(&script));
    let receive = run_in_thread_with_version(
        setup.package.clone(),
        PathBuf::from("/bin/sh"),
        "1.0.0",
        options,
    );

    let (code, out, err) = Deadline::after(WAIT).recv(&receive).unwrap();
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(out, "ok pass\n1 passed, 0 failed\n");
    assert!(err.is_empty());
}

#[test]
fn zero_exit_requires_one_ok_verdict_and_no_reason_lines() {
    let setup = Setup::new();
    setup.case("reason.json");
    setup.case("wrong-verdict.json");
    let script = setup.root.path().join("verdict.sh");
    fs::write(
        &script,
        r#"case "$2" in *reason.json) printf 'ok reason\nextra reason\n';; *) printf 'FAIL wrong verdict\n';; esac; exit 0
"#,
    )
    .unwrap();
    let options = setup.options(fakes::clock::FakeClock::new(), script_prefix(&script));

    let (code, out, err) = Deadline::after(TEST_WAIT)
        .recv(&run_in_thread(
            setup.package.clone(),
            PathBuf::from("/bin/sh"),
            options,
        ))
        .unwrap();

    assert_eq!(code, 1);
    assert_eq!(
        out,
        "FAIL reason\n  extra reason\nFAIL wrong verdict\n  case child exited with exit code 0 without a successful verdict\n0 passed, 2 failed\n"
    );
    assert!(err.is_empty());
}

#[test]
fn the_public_entry_maps_package_and_fiber_outcomes_to_exit_codes() {
    const CHILD: &str = "FIBER_EXTENSION_TEST_ENTRY_CHILD";
    if std::env::var_os(CHILD).is_some() {
        public_entry_exit_codes();
        return;
    }

    let name = module_path!().split_once("::").unwrap().1;
    let test = format!("{name}::the_public_entry_maps_package_and_fiber_outcomes_to_exit_codes");
    let output = fakes::rerun_prepared(
        &test,
        &[(CHILD, "1"), ("TMPDIR", "/tmp")],
        Deadline::after(TEST_WAIT),
        |_| {},
    );
    assert!(
        output.status.success(),
        "public entry test child exited {}",
        output.status
    );
}

fn public_entry_exit_codes() {
    let passing = Setup::new();
    passing.case("pass.json");
    let failing = Setup::new();
    failing.case("fail.json");
    let missing_manifest = fakes::TempDir::new("fiber-extension-test-no-manifest");
    let stand_in =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/extension-test-stand-in.sh");
    let watchdog = Watchdog::matching(&stand_in.display().to_string());

    assert_eq!(
        public_entry(passing.package.clone(), Ok(stand_in.clone())),
        0
    );
    assert_eq!(
        public_entry(failing.package.clone(), Ok(stand_in.clone())),
        1
    );
    assert_eq!(
        public_entry(passing.package.clone(), Err("fiber is missing".to_owned())),
        1
    );
    assert_eq!(
        public_entry(missing_manifest.path().to_path_buf(), Ok(stand_in)),
        2
    );

    watchdog.stand_down(fakes::Deadline::after(TEST_WAIT));
}

#[track_caller]
fn public_entry(path: PathBuf, fiber: Result<PathBuf, String>) -> i32 {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let _sent = send.send(extension_test(
            Some(&path),
            fiber,
            env!("CARGO_PKG_VERSION"),
            fakes::clock::FakeClock::new(),
        ));
    });
    Deadline::after(TEST_WAIT)
        .recv(&receive)
        .expect("public extension test entry did not return")
}

#[track_caller]
fn pid_exits_or_is_zombie(pid: u32, deadline: Duration) -> bool {
    let (exited, result) = mpsc::channel();
    let (stop, stopped) = mpsc::channel::<()>();
    thread::spawn(move || {
        while fakes::kill_pid(pid, "0").unwrap() && !pid_is_zombie(pid) {
            if !matches!(
                Deadline::after(PID_EXIT_POLL).recv(&stopped),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                return;
            }
        }
        match exited.send(()) {
            Ok(()) | Err(_) => {}
        }
    });
    let finished = Deadline::after(deadline).recv(&result).is_ok();
    drop(stop);
    finished
}

#[cfg(target_os = "linux")]
fn pid_is_zombie(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(") ")
            .map(|(_, fields)| fields.starts_with('Z'))
            .unwrap_or(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => panic!("reading /proc/{pid}/stat: {error}"),
    }
}

#[cfg(not(target_os = "linux"))]
fn pid_is_zombie(pid: u32) -> bool {
    match Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
    {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .any(|state| state.starts_with('Z')),
        Ok(output) => panic!("ps to read the state of {pid} failed: {}", output.status),
        Err(error) => panic!("ps to read the state of {pid}: {error}"),
    }
}

/// A `ps` that exits non-success is a listing failure, never a kept
/// wait: the parent shadows `ps` with a stub that exits 1 for the
/// re-executed child alone, and the child drives the probe against a
/// live pid and asserts the failure names the `ps` read. The full
/// `module_path!` pins the rerun: a shortened path matches no test and
/// the parent would pass without the child ever running.
#[cfg(not(target_os = "linux"))]
#[test]
fn ps_failure_in_the_zombie_probe_names_the_ps_read() {
    const CHILD: &str = "FIBER_EXTENSION_TEST_PS_CHILD";
    if std::env::var_os(CHILD).is_some() {
        ps_failure_names_the_ps_read();
        return;
    }
    let dir = fakes::TempDir::new("fiber-extension-test-ps-stub");
    fakes::script(dir.path(), "ps", "exit 1\n");
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let name = module_path!().split_once("::").unwrap().1;
    let test = format!("{name}::ps_failure_in_the_zombie_probe_names_the_ps_read");
    let output = fakes::rerun_prepared(
        &test,
        &[(CHILD, "1"), ("PATH", path.as_str())],
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        |_| {},
    );
    assert!(
        output.status.success(),
        "ps-stub child exited {}:\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("ps_failure_in_the_zombie_probe_names_the_ps_read"),
        "the child ran exactly the ps-stub test:\nstdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(not(target_os = "linux"))]
fn ps_failure_names_the_ps_read() {
    // A live pid: nothing about the process is missing, only `ps` fails,
    // so a non-success status without an error is the case that bites.
    let pid = std::process::id();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pid_is_zombie(pid)));
    let failure = outcome.expect_err("the zombie probe fails when ps exits non-success");
    let message = failure
        .downcast_ref::<String>()
        .expect("the failure carries its message");
    assert!(
        message.contains("ps to read the state of"),
        "the failure names the ps read, not the outer wait: {message}"
    );
    assert!(
        message.contains("exit status: 1"),
        "the failure carries the non-success status: {message}"
    );
}

#[test]
fn run_directory_cleanup_removes_it_and_reports_removal_errors() {
    let root = fakes::TempDir::new("fiber-extension-test-cleanup");
    let directory = RunDirectory::new(root.path()).unwrap();
    let path = directory.path.clone();
    directory.cleanup().unwrap();
    assert!(!path.exists());

    let directory = RunDirectory::new(root.path()).unwrap();
    let path = directory.path.clone();
    fs::remove_dir_all(&path).unwrap();
    fs::write(&path, "not a directory").unwrap();
    assert_eq!(
        directory.cleanup().unwrap_err().kind(),
        io::ErrorKind::NotADirectory
    );
}

#[test]
fn dropping_a_run_directory_removes_it() {
    let root = fakes::TempDir::new("fiber-extension-test-drop");
    let path = {
        let directory = RunDirectory::new(root.path()).unwrap();
        directory.path.clone()
    };
    assert!(!path.exists());
}

#[test]
fn prepare_wait_clears_an_earlier_wake_and_a_later_wake_releases_the_wait() {
    let signal = Arc::new(WaitSignal::default());
    signal.wake();
    signal.prepare_wait();

    let guard = super::lock(&signal.notified);
    let (guard, timeout) = signal
        .changed
        .wait_timeout_while(guard, WAIT_SIGNAL_BOUND, |notified| !*notified)
        .unwrap();
    assert!(timeout.timed_out(), "a prior wake released the wait");
    assert!(!*guard, "the cleared wake remained set");
    drop(guard);

    signal.prepare_wait();
    let waiting = Arc::clone(&signal);
    let (ready, started) = mpsc::channel();
    let (finished, result) = mpsc::channel();
    thread::spawn(move || {
        let guard = super::lock(&waiting.notified);
        ready.send(()).unwrap();
        let (guard, timeout) = waiting
            .changed
            .wait_timeout_while(guard, WAIT_SIGNAL_BOUND, |notified| !*notified)
            .unwrap();
        finished.send((timeout.timed_out(), *guard)).unwrap();
    });
    Deadline::after(TEST_WAIT)
        .recv(&started)
        .expect("waiter holds the signal lock before waiting");
    signal.wake();
    assert_eq!(
        Deadline::after(TEST_WAIT)
            .recv(&result)
            .expect("wake releases the bounded wait"),
        (false, true)
    );
}

#[test]
fn an_exited_child_does_not_leave_a_sigterm_ignoring_descendant_in_its_group() {
    let setup = Setup::new();
    setup.case("descendant.json");
    let ready = fakes::children::Ready::new(setup.root.path());
    let block = setup.root.path().join("descendant.fifo");
    let script = setup.root.path().join("descendant.pl");
    fs::write(
        &script,
        r#"exec perl - "$@" <<'PERL'
use strict;
use warnings;
use POSIX;
my ($ready, $block) = @ARGV;
POSIX::mkfifo($block, 0600) == 0 or die $!;
$SIG{TERM} = "IGNORE";
$| = 1;
sub emit {
    open my $file, ">", $ready or die $!;
    print {$file} "$_[0]\n";
    close $file;
}
emit($$);
my $descendant = fork();
die $! unless defined $descendant;
if ($descendant == 0) {
    $SIG{TERM} = "IGNORE";
    emit($$);
    open my $hold, "<", $block or die $!;
    while (<$hold>) {}
    exit 0;
}
open my $hold, "<", $block or die $!;
while (<$hold>) {}
PERL
"#,
    )
    .unwrap();
    let mut prefix = script_prefix(&script);
    prefix.extend([
        ready.path().as_os_str().to_owned(),
        block.as_os_str().to_owned(),
    ]);
    let clock = fakes::clock::FakeClock::new();
    let case_limit = Duration::from_millis(100);
    let options = setup.options(Arc::clone(&clock) as Arc<dyn Clock>, prefix);
    let options = RunOptions {
        timeouts: RunTimeouts {
            case: case_limit,
            ..options.timeouts
        },
        ..options
    };
    let receive = run_in_thread(setup.package.clone(), PathBuf::from("/bin/sh"), options);
    let group = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let descendant = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let watchdog = Watchdog::group(group);

    clock.advance_when_parked(
        Some(clock.origin() + case_limit),
        None,
        case_limit,
        &Deadline::after(TEST_WAIT),
    );
    let second_signal = clock.now() + Duration::from_secs(1);
    clock.advance_when_parked(
        Some(second_signal),
        None,
        Duration::from_secs(1),
        &Deadline::after(TEST_WAIT),
    );
    let grace_end = clock.now() + Duration::from_secs(4);
    let marked = clock
        .mark_parked(grace_end, fakes::Deadline::after(TEST_WAIT))
        .expect("runner did not wait through TERM_GRACE");
    assert!(fakes::kill_pid(group, "KILL").unwrap());
    assert!(
        clock.await_parked_since(&marked, Some(grace_end), fakes::Deadline::after(TEST_WAIT)),
        "child reaper did not wake the grace wait"
    );
    clock.advance_when_parked(
        Some(grace_end),
        None,
        Duration::from_secs(4),
        &Deadline::after(TEST_WAIT),
    );

    let (code, out, err) = Deadline::after(TEST_WAIT).recv(&receive).unwrap();
    assert_eq!(code, 1);
    assert!(
        out.contains("FAIL descendant\n  did not finish within"),
        "{out}"
    );
    assert!(err.is_empty());
    assert!(
        pid_exits_or_is_zombie(group, fakes::MUST_SUCCEED_WITHIN),
        "the process-group leader {group} did not exit"
    );
    assert!(
        group_empties(group, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "SIGKILL did not empty process group {group}"
    );
    assert!(
        pid_exits_or_is_zombie(descendant, fakes::MUST_SUCCEED_WITHIN),
        "SIGKILL did not stop descendant {descendant}"
    );
    watchdog.stand_down(fakes::Deadline::after(TEST_WAIT));
}

#[test]
fn an_unreaped_child_gets_sigkill_even_when_the_group_probe_is_empty() {
    let setup = Setup::new();
    setup.case("hang.json");
    let ready = fakes::children::Ready::new(setup.root.path());
    let block = setup.root.path().join("release.fifo");
    let script = setup.root.path().join("wait-for-release.sh");
    fs::write(
        &script,
        "printf '%s\\n' \"$$\" > \"$1\"; mkfifo \"$2\"; printf '%s\\n' \"$$\" >> \"$1\"; read -r _ < \"$2\"; printf 'ok late\\n'",
    )
    .unwrap();
    let mut prefix = script_prefix(&script);
    prefix.extend([
        ready.path().as_os_str().to_owned(),
        block.as_os_str().to_owned(),
    ]);
    let clock = fakes::clock::FakeClock::new();
    let case_limit = Duration::from_millis(100);
    let mut options = setup.options(Arc::clone(&clock) as Arc<dyn Clock>, prefix);
    options.timeouts = RunTimeouts {
        case: case_limit,
        ..options.timeouts
    };
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_by_signal = Arc::clone(&sent);
    options.group_signal = Arc::new(move |_group, signal| {
        sent_by_signal.lock().unwrap().push(signal);
        Ok(())
    });
    // Keep the child alive while presenting the empty-group outcome to run_child.
    options.group_probe = empty_group;
    let reap_timeout = options.timeouts.reap;
    let receive = run_in_thread(setup.package.clone(), PathBuf::from("/bin/sh"), options);
    let group = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let _child = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    let watchdog = Watchdog::group(group);

    clock.advance_when_parked(
        Some(clock.origin() + case_limit),
        None,
        case_limit,
        &Deadline::after(TEST_WAIT),
    );
    let second_signal = clock.now() + Duration::from_secs(1);
    clock.advance_when_parked(
        Some(second_signal),
        None,
        Duration::from_secs(1),
        &Deadline::after(TEST_WAIT),
    );
    let grace_end = clock.now() + Duration::from_secs(4);
    clock.advance_when_parked(
        Some(grace_end),
        None,
        Duration::from_secs(4),
        &Deadline::after(TEST_WAIT),
    );
    assert!(
        clock.await_parked(
            clock.now() + reap_timeout,
            fakes::Deadline::after(TEST_WAIT)
        ),
        "runner did not wait for the child to be reaped"
    );
    assert_eq!(
        *sent.lock().unwrap(),
        [Signal::TERM, Signal::TERM, Signal::KILL]
    );

    let (released, released_rx) = mpsc::channel();
    thread::spawn(move || {
        let result = fs::OpenOptions::new()
            .write(true)
            .open(block)
            .and_then(|mut writer| writeln!(writer, "release"));
        let _sent = released.send(result);
    });
    Deadline::after(TEST_WAIT)
        .recv(&released_rx)
        .expect("child opened its release fifo")
        .unwrap();

    let (code, out, err) = Deadline::after(TEST_WAIT).recv(&receive).unwrap();
    assert_eq!(code, 1);
    assert!(out.contains("did not finish within"), "{out}");
    assert!(err.is_empty());
    assert!(group_empties(
        group,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    watchdog.stand_down(fakes::Deadline::after(TEST_WAIT));
}

#[test]
fn a_child_that_ignores_term_is_killed_as_a_group_at_the_injected_deadline() {
    let setup = Setup::new();
    setup.case("hang.json");
    let ready = fakes::children::Ready::new(setup.root.path());
    let script = setup.root.path().join("hang.sh");
    fs::write(&script, fakes::children::ignores_sigterm(ready.path())).unwrap();
    let clock = fakes::clock::FakeClock::new();
    let case_limit = Duration::from_millis(100);
    let options = setup.options(Arc::clone(&clock) as Arc<dyn Clock>, script_prefix(&script));
    let options = RunOptions {
        timeouts: RunTimeouts {
            case: case_limit,
            ..options.timeouts
        },
        ..options
    };
    let tag = ready.path().to_string_lossy().into_owned();
    let watchdog = Watchdog::matching(&tag);
    let receive = run_in_thread(setup.package.clone(), PathBuf::from("/bin/sh"), options);
    let group = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    clock.advance_when_parked(
        Some(clock.origin() + case_limit),
        None,
        case_limit,
        &Deadline::after(TEST_WAIT),
    );
    let second_signal = clock.now() + Duration::from_secs(1);
    clock.advance_when_parked(
        Some(second_signal),
        None,
        Duration::from_secs(1),
        &Deadline::after(TEST_WAIT),
    );
    let grace_end = clock.now() + Duration::from_secs(4);
    clock.advance_when_parked(
        Some(grace_end),
        None,
        Duration::from_secs(4),
        &Deadline::after(TEST_WAIT),
    );

    let (code, out, err) = Deadline::after(TEST_WAIT).recv(&receive).unwrap();
    assert_eq!(code, 1);
    assert!(out.contains("FAIL hang\n  did not finish within"), "{out}");
    assert!(err.is_empty());
    assert!(
        group_empties(group, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "group {group} survived"
    );
    assert!(
        matching_exits(&tag, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "{tag} survived"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn the_second_sigterm_kills_escaped_work_and_the_parent_kills_its_group_after_grace() {
    let setup = Setup::new();
    setup.case("signals.json");
    let ready = fakes::children::Ready::new(setup.root.path());
    let trace = setup.root.path().join("signals.txt");
    let same_group_block = setup.root.path().join("same-group.fifo");
    let escaped_block = setup.root.path().join("escaped.fifo");
    let script = setup.root.path().join("signals.sh");
    fs::write(
        &script,
        r#"exec perl -MPOSIX - "$@" <<'PERL'
use strict;
use warnings;
$| = 1;
my ($ready, $trace, $same_block, $escaped_block) = @ARGV;
my $terms = 0;
my $escaped;
sub emit {
    my @ids = @_;
    open my $file, ">", $ready or die $!;
    print {$file} join(" ", @ids), "\n";
    close $file;
}
POSIX::mkfifo($same_block, 0600) == 0 or die $!;
POSIX::mkfifo($escaped_block, 0600) == 0 or die $!;
$SIG{TERM} = sub {
    $terms++;
    open my $file, ">>", $trace or die $!;
    print {$file} "$terms\n";
    close $file;
    if ($terms == 1) {
        emit($$);
    } else {
        kill "KILL", $escaped;
        emit($$);
        exit 0;
    }
};
emit($$);
pipe(my $same_read, my $same_write) or die $!;
my $same = fork();
die $! unless defined $same;
if ($same == 0) {
    close $same_read;
    $SIG{TERM} = "IGNORE";
    print {$same_write} "$$\n";
    close $same_write;
    open my $hold, "<", $same_block or die $!;
    while (<$hold>) {}
    exit 0;
}
close $same_write;
my $same_id = <$same_read>;
close $same_read;
die "same-group child did not start" unless defined $same_id;
pipe(my $escaped_read, my $escaped_write) or die $!;
$escaped = fork();
die $! unless defined $escaped;
if ($escaped == 0) {
    close $escaped_read;
    POSIX::setsid() or die $!;
    $SIG{TERM} = "IGNORE";
    print {$escaped_write} "$$\n";
    close $escaped_write;
    open my $hold, "<", $escaped_block or die $!;
    while (<$hold>) {}
    exit 0;
}
close $escaped_write;
my $escaped_id = <$escaped_read>;
close $escaped_read;
die "escaped child did not start" unless defined $escaped_id;
chomp $same_id;
chomp $escaped_id;
emit($same_id, $escaped_id);
while (1) {}
PERL
"#,
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    let case_limit = Duration::from_millis(100);
    let options = setup.options(
        Arc::clone(&clock) as Arc<dyn Clock>,
        vec![
            script.as_os_str().to_owned(),
            ready.path().as_os_str().to_owned(),
            trace.as_os_str().to_owned(),
            same_group_block.as_os_str().to_owned(),
            escaped_block.as_os_str().to_owned(),
        ],
    );
    let options = RunOptions {
        timeouts: RunTimeouts {
            case: case_limit,
            ..options.timeouts
        },
        ..options
    };
    let tag = ready.path().to_string_lossy().into_owned();
    let watchdog = Watchdog::matching(&tag);
    let receive = run_in_thread(setup.package.clone(), PathBuf::from("/bin/sh"), options);
    let group = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let children = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    let same_group_child = *children.first().unwrap();
    let escaped_child = *children.get(1).unwrap();
    let same_group_pid =
        rustix::process::Pid::from_raw(i32::try_from(same_group_child).unwrap()).unwrap();
    let escaped_pid =
        rustix::process::Pid::from_raw(i32::try_from(escaped_child).unwrap()).unwrap();
    assert_eq!(
        rustix::process::getpgid(Some(same_group_pid))
            .unwrap()
            .as_raw_pid(),
        i32::try_from(group).unwrap()
    );
    assert_ne!(
        rustix::process::getpgid(Some(escaped_pid))
            .unwrap()
            .as_raw_pid(),
        i32::try_from(group).unwrap()
    );
    clock.advance_when_parked(
        Some(clock.origin() + case_limit),
        None,
        case_limit,
        &Deadline::after(TEST_WAIT),
    );
    assert_eq!(
        ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        [group]
    );
    clock.advance_when_parked(
        Some(clock.now() + Duration::from_secs(1)),
        None,
        Duration::from_secs(1),
        &Deadline::after(TEST_WAIT),
    );
    assert_eq!(
        ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        [group]
    );
    let grace_deadline = clock.now() + Duration::from_secs(4);
    clock.advance_when_parked(
        Some(grace_deadline),
        None,
        Duration::from_secs(4),
        &Deadline::after(TEST_WAIT),
    );

    let (code, out, err) = Deadline::after(TEST_WAIT).recv(&receive).unwrap();
    assert_eq!(code, 1);
    assert!(
        out.contains("FAIL signals\n  did not finish within"),
        "{out}"
    );
    assert!(err.is_empty());
    assert_eq!(fs::read_to_string(&trace).unwrap(), "1\n2\n");
    assert!(
        group_empties(group, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "group {group} survived"
    );
    assert!(
        pid_exits_or_is_zombie(escaped_child, fakes::MUST_SUCCEED_WITHIN),
        "escaped child {escaped_child} survived"
    );
    assert!(
        pid_exits_or_is_zombie(same_group_child, fakes::MUST_SUCCEED_WITHIN),
        "same-group child {same_group_child} survived"
    );
    assert!(
        matching_exits(&tag, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "{tag} survived"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

const CREDENTIAL_LUA: &str = "fiber.provider('NAME', { credential = { timeout = 1000, run = function() error('called') end } })\n";
const MODELS_LUA: &str =
    "fiber.provider('NAME', { models = { timeout = 1000, run = function() return {} end } })\n";

/// Writes `providers/<name>.json` (the declaration plus the required model)
/// and, when given, `providers/<name>.lua` with `NAME` replaced.
fn provider(setup: &Setup, name: &str, declaration: serde_json::Value, lua: Option<&str>) {
    let dir = setup.package.join("providers");
    fs::create_dir_all(&dir).unwrap();
    let mut data = json!({
        "name": name,
        "models": [{
            "id": "m",
            "protocol": "google-generative-ai",
            "base_url": "https://example.test"
        }]
    });
    data.as_object_mut()
        .unwrap()
        .extend(declaration.as_object().unwrap().clone());
    fs::write(dir.join(format!("{name}.json")), data.to_string()).unwrap();
    if let Some(lua) = lua {
        fs::write(dir.join(format!("{name}.lua")), lua.replace("NAME", name)).unwrap();
    }
}

fn stored_key() -> serde_json::Value {
    json!({"credential": {"env": "ACME_KEY"}})
}

fn label() -> serde_json::Value {
    json!({"credential_label": {"names": "profile", "default": "the environment"}})
}

/// Runs the runner with one case present and `/bin/false` as the binary, so
/// a case that ran would print `FAIL` on stdout.
fn run_with_case(setup: &Setup) -> (i32, String, String) {
    setup.case("one.json");
    let options = setup.options(fakes::clock::FakeClock::new(), Vec::new());
    let receive = run_in_thread(setup.package.clone(), PathBuf::from("/bin/false"), options);
    Deadline::after(TEST_WAIT).recv_or_fail(&receive, "the extension test runner to finish")
}

#[test]
fn credential_without_a_declaration_names_the_field_to_add() {
    let setup = Setup::new();
    provider(&setup, "acme", stored_key(), Some(CREDENTIAL_LUA));

    let (code, out, err) = run_with_case(&setup);

    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "fiber: provider `acme` registers credential() but its data declares neither `login` nor `credential_label`: add `credential_label` to providers/acme.json\n"
    );
}

#[test]
fn credential_label_without_credential_names_the_field_to_remove() {
    let setup = Setup::new();
    provider(&setup, "acme", label(), Some(MODELS_LUA));

    let (code, out, err) = run_with_case(&setup);

    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "fiber: provider `acme` declares `credential_label` but does not register credential(): remove `credential_label` from providers/acme.json\n"
    );
}

#[test]
fn credential_label_with_no_provider_script_names_the_field_to_remove() {
    let setup = Setup::new();
    provider(&setup, "acme", label(), None);

    let (code, out, err) = run_with_case(&setup);

    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert!(err.contains("remove `credential_label` from providers/acme.json"));
}

#[test]
fn every_drift_prints_in_provider_order_before_any_case() {
    let setup = Setup::new();
    provider(&setup, "beta", label(), Some(MODELS_LUA));
    provider(&setup, "alpha", stored_key(), Some(CREDENTIAL_LUA));
    provider(&setup, "gamma", label(), Some(CREDENTIAL_LUA));

    let (code, out, err) = run_with_case(&setup);

    assert_eq!(code, 1);
    assert_eq!(out, "");
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 2, "{err}");
    assert!(
        lines[0].starts_with("fiber: provider `alpha` registers credential()"),
        "{err}"
    );
    assert!(
        lines[1].starts_with("fiber: provider `beta` declares `credential_label`"),
        "{err}"
    );
}

#[test]
fn consistent_providers_and_a_lua_only_provider_reach_the_cases() {
    let setup = Setup::new();
    // Declared login with credential(), a label with credential(), no
    // credential() with a stored key or a login, and a Lua-only provider with no data.
    provider(
        &setup,
        "browser",
        json!({"login": "browser"}),
        Some(CREDENTIAL_LUA),
    );
    provider(&setup, "labelled", label(), Some(CREDENTIAL_LUA));
    provider(&setup, "keyed", stored_key(), Some(MODELS_LUA));
    provider(
        &setup,
        "loginonly",
        json!({"login": "browser"}),
        Some(MODELS_LUA),
    );
    fs::write(
        setup.package.join("providers/luaonly.lua"),
        CREDENTIAL_LUA.replace("NAME", "luaonly"),
    )
    .unwrap();

    let (code, out, err) = run_with_case(&setup);

    assert_eq!(err, "");
    assert_eq!(code, 1);
    assert!(out.starts_with("FAIL "), "{out}");
}

#[test]
fn malformed_provider_data_fails_before_any_case() {
    let setup = Setup::new();
    fs::create_dir_all(setup.package.join("providers")).unwrap();
    fs::write(setup.package.join("providers/acme.json"), "{not json").unwrap();

    let (code, out, err) = run_with_case(&setup);

    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert!(err.starts_with("fiber: "), "{err}");
    assert!(err.contains("acme.json"), "{err}");
    assert_eq!(err.lines().count(), 1, "{err}");
}

#[test]
fn a_provider_script_that_fails_to_load_fails_before_any_case() {
    let setup = Setup::new();
    provider(&setup, "acme", stored_key(), Some("this is not lua(\n"));

    let (code, out, err) = run_with_case(&setup);

    assert_eq!(code, 1);
    assert_eq!(out, "");
    assert!(err.starts_with("fiber: provider `acme`: "), "{err}");
    assert_eq!(err.lines().count(), 1, "{err}");
}
