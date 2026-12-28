//! Tests for the hub's session starter: the command lines, the exit
//! code of a failed start, what `exited` reports, the stdout drain
//! keeping the last `fiber_exited` line, and parsing that line.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contract::events::VariablesSource;
use contract::{ErrorCode, SessionId};
use fakes::Deadline;
use serde_json::Value;

use super::*;
use crate::testkit::await_true;
use crate::{Environment, Environments, Started, Starter};

/// One named deadline per wait: the drain finishes before it.
const DRAIN_DEADLINE: Duration = Duration::from_secs(10);
const WAIT: Duration = DRAIN_DEADLINE;

static KILL_SIGNAL_TEST_LOCK: Mutex<()> = Mutex::new(());

struct KillSignalHookCleanup;

impl Drop for KillSignalHookCleanup {
    fn drop(&mut self) {
        support::lock(&KILL_SIGNAL).take();
    }
}

fn exited_line(code: &str, message: &str) -> String {
    serde_json::json!({
        "kind": "fiber_exited",
        "ts": 1,
        "schema_version": 1,
        "payload": {"error": {"code": code, "message": message}},
    })
    .to_string()
}

fn pre_session_exit_line() -> String {
    serde_json::to_string(&contract::PreSessionExit::new(
        1,
        crate::fake::failure(ErrorCode::IoFailed, "recorded"),
    ))
    .unwrap()
}

/// A child printing `lines` on stdout, then exiting 0.
fn printing(lines: &[String]) -> Child {
    let mut script = String::from("printf '%s\\n'");
    for line in lines {
        script.push_str(" '");
        script.push_str(&line.replace('\'', "'\\''"));
        script.push('\'');
    }
    Command::new("sh")
        .arg("-c")
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// What `drained` hands back: the shared child and its drain state.
type Drained = (Arc<Mutex<Child>>, Arc<(Mutex<State>, Condvar)>);

#[track_caller]
fn drained(child: Child) -> Drained {
    let state: Arc<(Mutex<State>, Condvar)> =
        Arc::new((Mutex::new(State::default()), Condvar::new()));
    let child = Arc::new(Mutex::new(child));
    // `drain` blocks reading stdout to EOF and reaping the child: a wait,
    // so the test receives it with a wall-clock deadline.
    let (done_tx, done_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-drain".to_owned())
        .spawn({
            let child = Arc::clone(&child);
            let state = Arc::clone(&state);
            move || {
                drain(&child, &state);
                done_tx.send(()).unwrap_or(());
            }
        })
        .unwrap();
    Deadline::after(WAIT)
        .recv(&done_rx)
        .expect("drain finishes before its deadline");
    (child, state)
}

fn failure_of(state: &Arc<(Mutex<State>, Condvar)>) -> Option<Failure> {
    support::lock(&state.0).failure.clone()
}

/// Starts a test drain with the same reading acknowledgement as `spawn`.
fn drained_started(id: &SessionId, child: Child) -> Spawned {
    let process_group = child.id();
    let process_group_identity = support::group::start_time(process_group);
    let reading = support::lock(&DRAIN_READING)
        .take_if(|(wanted, _)| *wanted == *id)
        .map(|(_, sender)| sender);
    let state = Arc::new((
        Mutex::new(State {
            process_group: Some(process_group),
            process_group_identity,
            reading,
            ..State::default()
        }),
        Condvar::new(),
    ));
    let child = Arc::new(Mutex::new(child));
    let drain_child = Arc::clone(&child);
    let drain_state = Arc::clone(&state);
    thread::Builder::new()
        .name("hub-test-drain".to_owned())
        .spawn(move || drain(&drain_child, &drain_state))
        .unwrap();
    Spawned {
        id: id.clone(),
        child,
        state,
    }
}

#[test]
fn exited_is_none_while_the_session_runs() {
    let spawned = Spawned {
        id: SessionId::parse(("s_0123456789abcdef".to_owned()).as_str())
            .expect("canonical session ID"),
        child: Arc::new(Mutex::new(printing(&[]))),
        state: Arc::new((Mutex::new(State::default()), Condvar::new())),
    };
    assert!(spawned.exited().is_none());
    // Reap the only child this test made: it printed nothing and exited.
    support::lock(&spawned.child).wait().unwrap();
}

#[test]
fn pre_session_exit_candidate_requires_the_exact_pre_session_shape() {
    let valid = pre_session_exit_line();
    assert_eq!(strict_pre_session_line(&valid), Some(valid.clone()));
    for marker in ["session_id", "ts", "seq"] {
        let mut value: Value = serde_json::from_str(&valid).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert(marker.to_owned(), Value::Null);
        assert_eq!(
            strict_pre_session_line(&value.to_string()),
            None,
            "{marker}"
        );
    }
    for (key, value) in [
        ("kind", serde_json::json!("other")),
        ("schema_version", serde_json::json!(99)),
    ] {
        let mut altered: Value = serde_json::from_str(&valid).unwrap();
        altered[key] = value;
        assert_eq!(strict_pre_session_line(&altered.to_string()), None, "{key}");
    }
    let mut value: Value = serde_json::from_str(&valid).unwrap();
    value["payload"]["future"] = Value::Null;
    assert_eq!(strict_pre_session_line(&value.to_string()), None);
}

#[test]
fn pre_session_callback_runs_once_when_registered_before_reap() {
    let line = pre_session_exit_line();
    let child = Arc::new(Mutex::new(printing(std::slice::from_ref(&line))));
    let state = Arc::new((Mutex::new(State::default()), Condvar::new()));
    let spawned = Spawned {
        id: SessionId::parse(("s_0123456789abcdef".to_owned()).as_str())
            .expect("canonical session ID"),
        child: Arc::clone(&child),
        state: Arc::clone(&state),
    };
    let (sent, received) = mpsc::channel();
    spawned.watch_pre_session_exit(Box::new(move |line| {
        sent.send(line).unwrap_or(());
    }));
    drain(&child, &state);
    assert_eq!(
        Deadline::after(WAIT) // Bounded wait for child drain completion.
            .recv_or_fail(&received, "the registered pre-session verdict"),
        format!("{line}\n")
    );
    assert!(support::lock(&state.0).pre_session_line.is_none());
}

#[test]
fn pre_session_callback_runs_once_when_registered_after_reap() {
    let line = pre_session_exit_line();
    let (child, state) = drained(printing(std::slice::from_ref(&line)));
    let spawned = Spawned {
        id: SessionId::parse(("s_0123456789abcdef".to_owned()).as_str())
            .expect("canonical session ID"),
        child,
        state,
    };
    let (sent, received) = mpsc::channel();
    spawned.watch_pre_session_exit(Box::new(move |line| {
        sent.send(line).unwrap_or(());
    }));
    assert_eq!(
        Deadline::after(WAIT) // Bounded wait for child drain completion.
            .recv_or_fail(&received, "the stored pre-session verdict"),
        format!("{line}\n")
    );
    let (duplicate, duplicates) = mpsc::channel();
    spawned.watch_pre_session_exit(Box::new(move |line| {
        duplicate.send(line).unwrap_or(());
    }));
    assert!(matches!(
        duplicates.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn exited_reports_the_drained_failure() {
    let child = printing(&[exited_line("no_model", "No model is configured.")]);
    let (child, state) = drained(child);
    assert!(support::lock(&state.0).exited);
    let spawned = Spawned {
        id: SessionId::parse(("s_0123456789abcdef".to_owned()).as_str())
            .expect("canonical session ID"),
        child,
        state,
    };
    let failure = spawned.exited().expect("the drained failure");
    assert_eq!(failure.code, ErrorCode::NoModel);
    assert_eq!(failure.message, "No model is configured.");
}

#[test]
fn exited_without_a_verdict_is_io_failed() {
    let child = printing(&["not a verdict".to_owned()]);
    let (child, state) = drained(child);
    let spawned = Spawned {
        id: SessionId::parse(("s_0123456789abcdef".to_owned()).as_str())
            .expect("canonical session ID"),
        child,
        state,
    };
    let failure = spawned.exited().expect("the fallback failure");
    assert_eq!(failure.code, ErrorCode::IoFailed);
    assert!(failure.message.contains("s_0123456789abcdef"));
}

/// `docs/invocation.md`, "What a caller gets back": `fiber_exited` is "the
/// last line".
#[test]
fn drain_keeps_the_last_fiber_exited_line() {
    let child = printing(&[
        exited_line("no_model", "No model is configured."),
        exited_line("invalid_request", "The request was bad."),
    ]);
    let (_, state) = drained(child);
    assert!(support::lock(&state.0).exited);
    let failure = failure_of(&state).expect("the last verdict");
    assert_eq!(failure.code, ErrorCode::InvalidRequest);
    assert_eq!(failure.message, "The request was bad.");
}

/// `docs/invocation.md`, "What a caller gets back": `fiber_exited` is "the
/// last line", so an earlier one is not the verdict.
#[test]
fn drain_ignores_a_fiber_exited_line_that_is_not_last() {
    let child = printing(&[
        exited_line("no_model", "No model is configured."),
        "noise".to_owned(),
    ]);
    let (_, state) = drained(child);
    assert!(support::lock(&state.0).exited);
    assert!(failure_of(&state).is_none());
}

/// `docs/invocation.md`, "What a caller gets back": `fiber_exited` is "the
/// last line", so an earlier one is not the verdict when the last is malformed.
#[test]
fn drain_ignores_a_malformed_last_line() {
    let child = printing(&[
        exited_line("no_model", "No model is configured."),
        "{\"kind\":\"fiber_exited\"".to_owned(),
    ]);
    let (_, state) = drained(child);
    assert!(support::lock(&state.0).exited);
    assert!(failure_of(&state).is_none());
}

/// `docs/invocation.md`, "What a caller gets back": `fiber_exited` is "the
/// last line", so an earlier one is not the verdict when the last cannot be read.
#[test]
fn drain_ignores_an_unreadable_last_line() {
    let verdict = exited_line("no_model", "No model is configured.").replace('\'', "'\\''");
    let child = Command::new("sh")
        .arg("-c")
        .arg(format!("printf '%s\\n' '{verdict}'; printf '\\377\\n'"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let (_, state) = drained(child);
    assert!(support::lock(&state.0).exited);
    assert!(failure_of(&state).is_none());
}

#[test]
fn drain_marks_exited_once_stdout_closes() {
    let child = printing(&[]);
    let (_, state) = drained(child);
    assert!(support::lock(&state.0).exited);
    assert!(failure_of(&state).is_none());
}

#[test]
fn fiber_exited_error_parses_code_and_message() {
    let failure = fiber_exited_error(&exited_line("no_model", "No model is configured."))
        .expect("the verdict");
    assert_eq!(failure.code, ErrorCode::NoModel);
    assert_eq!(failure.message, "No model is configured.");
    assert_eq!(failure.retry_after_ms, None);
    assert_eq!(failure.provider, None);
}

#[test]
fn fiber_exited_error_rejects_anything_but_a_verdict() {
    for line in [
        "not json".to_owned(),
        serde_json::json!({"kind": "turn_completed", "payload": {}}).to_string(),
        serde_json::json!({
            "kind": "fiber_exited",
            "payload": {"error": {"code": 7, "message": "x"}},
        })
        .to_string(),
        serde_json::json!({
            "kind": "fiber_exited",
            "payload": {"error": {"code": "no_model"}},
        })
        .to_string(),
        serde_json::json!({"kind": "fiber_exited", "payload": {}}).to_string(),
    ] {
        assert!(fiber_exited_error(&line).is_none(), "{line}");
    }
}

fn args_of(command: &Command) -> Vec<String> {
    command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn the_session_command_starts_with_a_model_and_never_a_prompt() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let command = session_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        Some("fake/m"),
        false,
        false,
        None,
        None,
        false,
    );
    assert_eq!(command.get_program(), "/bin/fiber");
    assert_eq!(
        args_of(&command),
        [
            "session",
            "--id=s_0123456789abcdef",
            "--workspace=/w",
            "--model=fake/m"
        ]
    );
}

#[test]
fn the_session_command_passes_worktree_only_when_set() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let with = session_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        true,
        false,
        None,
        None,
        false,
    );
    assert!(args_of(&with).contains(&"--worktree".to_owned()));
    let without = session_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        false,
        false,
        None,
        None,
        false,
    );
    assert!(!args_of(&without).contains(&"--worktree".to_owned()));
}

#[test]
fn the_session_command_resumes_with_the_recorded_workspace_and_no_model() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let command = session_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        false,
        true,
        None,
        None,
        false,
    );
    assert_eq!(
        args_of(&command),
        [
            "session",
            "--id=s_0123456789abcdef",
            "--workspace=/w",
            "--resume"
        ]
    );
}

/// The failure a started session reports once it has exited.
#[track_caller]
fn exit_of(started: Box<dyn Started>) -> Failure {
    let (done_tx, done_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-exit".to_owned())
        .spawn(move || {
            done_tx.send(started.wait_exited()).unwrap_or(());
        })
        .unwrap();
    // `wait_exited` blocks: a wait, so the test receives it with a
    // wall-clock deadline.
    Deadline::after(WAIT)
        .recv(&done_rx)
        .expect("the session exits before its deadline")
        .expect("the session exits before its deadline")
}

#[test]
fn wait_exited_blocks_until_the_child_exits() {
    // The stub blocks reading stdin until the test releases it, so a
    // `wait_exited` that answers without waiting returns `None` and a
    // `wait_exited` that never wakes misses the deadline: both fail here.
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("read line; printf '%s\\n' \"$line\"")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let state: Arc<(Mutex<State>, Condvar)> =
        Arc::new((Mutex::new(State::default()), Condvar::new()));
    let child = Arc::new(Mutex::new(child));
    thread::Builder::new()
        .name("hub-test-drain".to_owned())
        .spawn({
            let child = Arc::clone(&child);
            let state = Arc::clone(&state);
            move || drain(&child, &state)
        })
        .unwrap();
    let spawned = Spawned {
        id: SessionId::parse("s_431ca28e1fed1ac6").expect("canonical session ID"),
        child: Arc::clone(&child),
        state,
    };
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-exit".to_owned())
        .spawn(move || {
            started_tx.send(()).unwrap_or(());
            done_tx.send(spawned.wait_exited()).unwrap_or(());
        })
        .unwrap();
    Deadline::after(WAIT)
        .recv(&started_rx)
        .expect("the waiter reports before it waits");
    // The child still holds stdin, so the waiter must still be blocked:
    // a `wait_exited` that answers without waiting has sent by now.
    assert!(
        Deadline::after(Duration::from_millis(500))
            .recv(&done_rx)
            .is_err(),
        "wait_exited answered while stdin was held"
    );
    std::io::Write::write_all(&mut stdin, b"go\n").unwrap();
    drop(stdin);
    let failure = Deadline::after(WAIT)
        .recv(&done_rx)
        .expect("the session exits before its deadline")
        .expect("the session exits before its deadline");
    assert_eq!(failure.code, ErrorCode::IoFailed);
}

#[test]
fn kill_returns_while_the_drain_still_holds_the_pipe_open() {
    // `cat` holds stdout open until killed or stdin closes: stdin stays
    // open here, so even a panic leaves no sleeper behind.
    let id =
        SessionId::parse(("s_aaaabbbbccccdddd".to_owned()).as_str()).expect("canonical session ID");
    let (reading_tx, reading_rx) = mpsc::channel();
    *DRAIN_READING.lock().unwrap() = Some((id.clone(), reading_tx));
    let mut command = Command::new("cat");
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let spawned = spawn(&id, command).expect("cat spawns");
    // The drain fires just before its first read, the pipe still open:
    // a `kill` that waited on the drain's lock would hang here.
    Deadline::after(WAIT)
        .recv(&reading_rx)
        .expect("the drain reaches its first read");
    // `kill` returns while the drain still holds the pipe: received
    // through a deadline, so a lock-scoped regression fails here.
    // The kill thread hands the session back; the test thread then
    // reaps it directly.
    let (killed_tx, killed_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-kill".to_owned())
        .spawn(move || {
            spawned.kill();
            killed_tx.send(spawned).unwrap_or(());
        })
        .unwrap();
    let spawned = Deadline::after(WAIT)
        .recv(&killed_rx)
        .expect("kill returns while the drain reads");
    // The kill ends `cat`: the drain sees EOF, reaps, and notifies.
    // Polled to a deadline, so a `kill` that never signals fails here
    // instead of hanging the shard: `exited` is set only by the drain
    // after it reaps.
    await_true("the drain to reap the killed child", move || {
        spawned.exited().is_some()
    });
}

/// Killing a drained session stops the stdout wait even when an escaped
/// descendant keeps the pipe open after the leader exits.
#[test]
fn wait_exited_after_kill_returns_error_within_bound() {
    let root = fakes::TempDir::new("hub-drain-foreign-stdout");
    let id =
        SessionId::parse(("s_0123456789abcd01".to_owned()).as_str()).expect("canonical session ID");
    let escaped = root.path().join("escaped");
    let marker = "hub-drain-foreign-stdout-holder";
    let foreign = fakes::Watchdog::matching(marker);
    let (reading_tx, reading_rx) = mpsc::channel();
    *DRAIN_READING.lock().unwrap() = Some((id.clone(), reading_tx));
    let script = format!(
        "sleep 600 &\n\
         perl -MPOSIX -e 'POSIX::setsid() or die $!; open(my $F, \">\", $ARGV[0]) or die $!; print $F \"ready\\n\"; close $F; sleep 600; # {marker}' '{}' &\n\
         while [ ! -e '{}' ]; do :; done\n\
         exit 0\n",
        escaped.display(),
        escaped.display()
    );
    let mut command = Command::new("sh");
    command
        .args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let spawned = drained_started(&id, command.spawn().unwrap());
    let pid = support::lock(&spawned.child).id();
    let group = fakes::Watchdog::group(pid);
    Deadline::after(WAIT).recv_or_fail(&reading_rx, "the drain to begin reading stdout");
    let leader = Arc::clone(&spawned.child);
    await_true("the session leader to exit", move || {
        support::lock(&leader)
            .try_wait()
            .is_ok_and(|status| status.is_some())
    });
    spawned.kill();
    let (done_tx, done_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-exit".to_owned())
        .spawn(move || {
            done_tx.send(spawned.wait_exited()).unwrap_or(());
        })
        .unwrap();
    let failure = Deadline::after(WAIT)
        .recv_or_fail(&done_rx, "the killed drain to finish")
        .expect("the stopped drain has an error verdict");
    assert_eq!(failure.code, ErrorCode::IoFailed);
    fakes::kill_group(pid, "KILL").expect("the remaining group id is valid");
    assert!(
        fakes::group_empties(pid, fakes::Deadline::after(WAIT)),
        "the same-group child is cleaned up"
    );
    group.stand_down(fakes::Deadline::after(WAIT));
    drop(foreign);
    assert!(
        fakes::matching_exits(marker, fakes::Deadline::after(WAIT)),
        "the foreign stdout holder is gone"
    );
}

#[test]
fn foreign_spawn_leaves_another_sessions_kill_signal_hook_armed() {
    let _serial = support::lock(&KILL_SIGNAL_TEST_LOCK);
    let _cleanup = KillSignalHookCleanup;
    let root = fakes::TempDir::new("hub-foreign-spawn-kill-hook");
    let ready = fakes::children::Ready::new(root.path());
    let marker = "hub-foreign-spawn-kill-hook-holder";
    let foreign = fakes::Watchdog::matching(marker);
    let wanted_id = SessionId::parse("s_0123456789abcd04").expect("canonical session ID");
    let foreign_id = SessionId::parse("s_0123456789abcd05").expect("canonical session ID");
    let (signal_tx, signal_rx) = mpsc::channel();
    *support::lock(&KILL_SIGNAL) = Some((wanted_id, signal_tx));
    let (reading_tx, reading_rx) = mpsc::channel();
    *support::lock(&DRAIN_READING) = Some((foreign_id.clone(), reading_tx));
    let script = format!(
        "echo $$ > '{}'; exec sleep 600 # {marker}",
        ready.path().display()
    );
    let mut command = Command::new("sh");
    command
        .args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let started = spawn(&foreign_id, command).expect("the foreign session starts");
    let pid = ready.wait(Deadline::after(WAIT))[0];
    let group = fakes::Watchdog::group(pid);
    Deadline::after(WAIT).recv_or_fail(&reading_rx, "the foreign drain to begin reading stdout");
    assert!(
        started.exited().is_none(),
        "the foreign session is unreaped"
    );

    started.kill();
    let hook = Deadline::after(Duration::from_millis(100)).recv(&signal_rx);
    fakes::wait_until(
        "the foreign session to be reaped",
        Deadline::after(WAIT),
        move || started.exited().is_some(),
    );
    assert!(
        fakes::group_empties(pid, Deadline::after(WAIT)),
        "the foreign process group is empty"
    );
    group.stand_down(Deadline::after(WAIT));
    drop(foreign);
    assert!(
        fakes::matching_exits(marker, Deadline::after(WAIT)),
        "the foreign session command is gone"
    );
    assert!(
        matches!(hook, Err(mpsc::RecvTimeoutError::Timeout)),
        "the foreign spawn must leave the other session's hook silent, got {hook:?}"
    );
}

#[test]
fn kill_after_reap_sends_no_signal() {
    let _serial = support::lock(&KILL_SIGNAL_TEST_LOCK);
    let _cleanup = KillSignalHookCleanup;
    let id =
        SessionId::parse(("s_0123456789abcd03".to_owned()).as_str()).expect("canonical session ID");
    let (signal_tx, signal_rx) = mpsc::channel();
    *support::lock(&KILL_SIGNAL) = Some((id.clone(), signal_tx));
    let mut command = Command::new("sh");
    command
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let started = Arc::new(Mutex::new(
        spawn(&id, command).expect("the session command starts"),
    ));
    let reaped = Arc::clone(&started);
    fakes::wait_until(
        "the session child to be reaped",
        Deadline::after(WAIT),
        move || support::lock(&reaped).exited().is_some(),
    );

    support::lock(&started).kill();

    match Deadline::after(Duration::from_millis(100)).recv(&signal_rx) {
        Ok(process_group) => {
            panic!("kill emitted SIGKILL for reaped process group {process_group}")
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {}
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the signal hook was disconnected"),
    }
}

#[test]
fn process_group_identity_requires_the_same_start_time() {
    assert!(matches_process_group_identity(Some(42), Some(42)));
    assert!(!matches_process_group_identity(Some(42), Some(41)));
    assert!(!matches_process_group_identity(Some(42), Some(43)));
    assert!(!matches_process_group_identity(None, None));
}

#[test]
fn kill_signals_the_spawned_process_group_and_waits_for_exit() {
    let root = fakes::TempDir::new("hub-spawn-kill-group");
    let id =
        SessionId::parse(("s_0123456789abcd02".to_owned()).as_str()).expect("canonical session ID");
    let ready = fakes::children::Ready::new(root.path());
    let marker = "hub-spawn-kill-group-holder";
    let foreign = fakes::Watchdog::matching(marker);
    let (reading_tx, reading_rx) = mpsc::channel();
    *DRAIN_READING.lock().unwrap() = Some((id.clone(), reading_tx));
    let script = format!(
        "echo $$ > '{}'; exec sleep 600 # {marker}",
        ready.path().display()
    );
    let mut command = Command::new("sh");
    command
        .args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let spawned = spawn(&id, command).expect("the session command starts");
    let pid = ready.wait(Deadline::after(WAIT))[0];
    let group = fakes::Watchdog::group(pid);
    Deadline::after(WAIT).recv_or_fail(&reading_rx, "the drain to begin reading stdout");

    spawned.kill();
    assert!(
        fakes::group_empties(pid, fakes::Deadline::after(WAIT)),
        "the killed session process group is empty"
    );
    let (done_tx, done_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-exit".to_owned())
        .spawn(move || {
            done_tx.send(spawned.wait_exited()).unwrap_or(());
        })
        .unwrap();
    let failure = Deadline::after(WAIT)
        .recv_or_fail(&done_rx, "the killed session to finish draining")
        .expect("the killed session has an error verdict");
    assert_eq!(failure.code, ErrorCode::IoFailed);

    group.stand_down(fakes::Deadline::after(WAIT));
    drop(foreign);
    assert!(
        fakes::matching_exits(marker, fakes::Deadline::after(WAIT)),
        "the session command is gone"
    );
}

#[test]
fn start_runs_the_recorded_path() {
    let root = fakes::TempDir::new("hstart");
    let workspace = workspace(&root);
    let starter = starter_with(stub_fixture(), VariablesSource::Inherited, &root);
    let started = Starter::start(
        &starter,
        &SessionId::parse("s_4feb542c35f23647").expect("canonical session ID"),
        &workspace,
        None,
        &[],
        &[],
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "s_4feb542c35f23647");
}

#[test]
fn start_command_passes_each_override_as_its_own_dash_c_in_order() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let command = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        Some("fake/m"),
        &["retry.attempts=2", "model=fake/m2"],
        &[],
        false,
        None,
        false,
        false,
    );
    assert_eq!(command.get_program(), "/bin/fiber");
    assert_eq!(
        args_of(&command),
        [
            "session",
            "--id=s_0123456789abcdef",
            "--workspace=/w",
            "--model=fake/m",
            "-c",
            "retry.attempts=2",
            "-c",
            "model=fake/m2",
        ]
    );
    let bare = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        &[],
        &[],
        false,
        None,
        false,
        false,
    );
    assert_eq!(
        args_of(&bare),
        ["session", "--id=s_0123456789abcdef", "--workspace=/w"]
    );
}

#[test]
fn start_command_passes_each_client_environment_pair_in_order() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let command = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        &[],
        &["FIRST=one=tail", "SECOND="],
        false,
        None,
        false,
        false,
    );

    assert_eq!(
        args_of(&command),
        [
            "session",
            "--id=s_0123456789abcdef",
            "--workspace=/w",
            "--env=FIRST=one=tail",
            "--env=SECOND=",
        ]
    );
}

#[test]
fn resume_runs_the_recorded_path() {
    let root = fakes::TempDir::new("hresume");
    let workspace = workspace(&root);
    let starter = starter_with(stub_fixture(), VariablesSource::Inherited, &root);
    let started = Starter::resume(
        &starter,
        &SessionId::parse("s_2b041e472044509b").expect("canonical session ID"),
        &workspace,
        None,
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "s_2b041e472044509b");
}

/// The checked-in stand-in for the session binary: it reports the
/// arguments and the environment it ran with, then ends the drain.
fn recorder_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/fixtures/fiber-recorder")
}

/// The checked-in stub for the session binary: it exits with the session
/// id as its message.
fn stub_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/fixtures/fiber-stub")
}

/// A workspace under a temporary root.
fn workspace(root: &fakes::TempDir) -> PathBuf {
    let workspace = root.path().join("w");
    std::fs::create_dir_all(&workspace).unwrap();
    workspace
}

/// The starter over a published environment holding `MARK`, with the
/// record directory published for the recorder fixture.
fn starter_with(exe: PathBuf, source: VariablesSource, root: &fakes::TempDir) -> SpawnStarter {
    SpawnStarter::new(
        exe,
        Environments::ready(Environment {
            vars: vec![
                (OsString::from("MARK"), OsString::from("start")),
                (
                    OsString::from("FIBER_SESSION_ID"),
                    OsString::from("s_stale"),
                ),
                (OsString::from("FIBER_HOME"), OsString::from("/h")),
                (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
                (
                    OsString::from("RECORD_DIR"),
                    root.path().as_os_str().to_owned(),
                ),
            ],
            source,
        }),
    )
}

/// A session shares only the clock explicitly selected by the hub.
#[cfg(debug_assertions)]
#[test]
fn apply_forwards_only_the_selected_test_clock() {
    for directory in [None, Some(std::ffi::OsStr::new("clock-directory"))] {
        let mut command = Command::new("fiber");
        apply(
            &mut command,
            &Environment {
                vars: Vec::new(),
                source: VariablesSource::Inherited,
            },
            directory,
        );
        let clock = command
            .get_envs()
            .find(|(key, _)| *key == "FIBER_TEST_CLOCK")
            .and_then(|(_, value)| value);
        assert_eq!(clock, directory);
    }
}

/// The marker rides beside the snapshot it marks, with the names-only
/// value `1`, so the session keys its fixed startup environment off it
/// instead of querying the hub again.
#[test]
fn apply_marks_the_session_for_the_startup_snapshot() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let mut command = Command::new("fiber");
    apply(
        &mut command,
        &Environment {
            vars: vec![
                (OsString::from("MARK"), OsString::from("start")),
                (
                    OsString::from("FIBER_SESSION_ID"),
                    OsString::from("s_stale"),
                ),
            ],
            source: VariablesSource::Inherited,
        },
        #[cfg(debug_assertions)]
        None,
    );
    apply_session_id(&mut command, &id);
    let env: Vec<_> = command
        .get_envs()
        .map(|(name, value)| (name.to_owned(), value.map(ToOwned::to_owned)))
        .collect();
    assert!(env.contains(&(
        OsString::from("FIBER_SESSION_ID"),
        Some(OsString::from(id.as_str()))
    )));
    assert!(!env.contains(&(
        OsString::from("FIBER_SESSION_ID"),
        Some(OsString::from("s_stale"))
    )));
    let marked = env
        .iter()
        .find(|(name, _)| name == HUB_SESSION_MARKER)
        .map(|(_, value)| value.clone());
    assert_eq!(marked, Some(Some(OsString::from("1"))));
}

/// The stand-in's reported arguments and environment.
fn reported(root: &fakes::TempDir) -> (Vec<String>, String) {
    let args = std::fs::read_to_string(root.path().join("args")).unwrap_or_default();
    let env = std::fs::read_to_string(root.path().join("env")).unwrap_or_default();
    (
        args.lines().map(str::to_owned).collect(),
        env.trim_end().to_owned(),
    )
}

#[test]
fn start_runs_with_the_published_environment_and_the_flag() {
    let root = fakes::TempDir::new("hstartenv");
    let workspace = workspace(&root);
    let starter = starter_with(recorder_fixture(), VariablesSource::LoginShell, &root);
    let started = Starter::start(
        &starter,
        &SessionId::parse("s_e8bc163c82eee187").expect("canonical session ID"),
        &workspace,
        None,
        &[],
        &[],
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "recorded");
    let (args, env) = reported(&root);
    assert_eq!(args.last().map(String::as_str), Some("--login-shell"));
    assert_eq!(env, "start /h unset");
    assert_eq!(
        std::fs::read_to_string(root.path().join("session-id"))
            .unwrap()
            .trim(),
        "s_e8bc163c82eee187"
    );
}

#[test]
fn resume_runs_with_the_published_environment_and_the_flag() {
    let root = fakes::TempDir::new("hresumeenv");
    let workspace = workspace(&root);
    let starter = starter_with(recorder_fixture(), VariablesSource::LoginShell, &root);
    let started = Starter::resume(
        &starter,
        &SessionId::parse("s_e8bc163c82eee187").expect("canonical session ID"),
        &workspace,
        None,
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "recorded");
    let (args, env) = reported(&root);
    assert_eq!(args.last().map(String::as_str), Some("--login-shell"));
    assert!(args.contains(&"--resume".to_owned()));
    assert!(
        !args.iter().any(|arg| arg.starts_with("--credential")),
        "no credential argument without a label: {args:?}"
    );
    assert_eq!(env, "start /h unset");
    assert_eq!(
        std::fs::read_to_string(root.path().join("session-id"))
            .unwrap()
            .trim(),
        "s_e8bc163c82eee187"
    );
}

#[test]
fn resume_with_a_label_passes_it_as_one_credential_argument() {
    let root = fakes::TempDir::new("hresumecred");
    let workspace = workspace(&root);
    let starter = starter_with(recorder_fixture(), VariablesSource::Inherited, &root);
    let started = Starter::resume(
        &starter,
        &SessionId::parse("s_e8bc163c82eee187").expect("canonical session ID"),
        &workspace,
        Some("work"),
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "recorded");
    let (args, _) = reported(&root);
    assert!(args.contains(&"--resume".to_owned()), "{args:?}");
    let credential: Vec<String> = args
        .iter()
        .filter(|arg| arg.starts_with("--credential"))
        .cloned()
        .collect();
    assert_eq!(credential, ["--credential=work"], "{args:?}");
}

#[test]
fn resume_with_a_flag_looking_label_passes_it_as_one_value() {
    let root = fakes::TempDir::new("hresumecredflag");
    let workspace = workspace(&root);
    let starter = starter_with(recorder_fixture(), VariablesSource::Inherited, &root);
    let started = Starter::resume(
        &starter,
        &SessionId::parse("s_e8bc163c82eee187").expect("canonical session ID"),
        &workspace,
        Some("--resume"),
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "recorded");
    let (args, _) = reported(&root);
    let credential: Vec<String> = args
        .iter()
        .filter(|arg| arg.starts_with("--credential"))
        .cloned()
        .collect();
    assert_eq!(credential, ["--credential=--resume"], "{args:?}");
}

#[test]
fn rewind_runs_with_the_published_environment_and_the_flag() {
    let root = fakes::TempDir::new("hrewindenv");
    let workspace = workspace(&root);
    let starter = starter_with(recorder_fixture(), VariablesSource::LoginShell, &root);
    let started = Starter::rewind(
        &starter,
        &SessionId::parse("s_e8bc163c82eee187").expect("canonical session ID"),
        &workspace,
        &SessionId::parse("s_ec18eac8d758b1eb").expect("canonical session ID"),
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "recorded");
    let (args, env) = reported(&root);
    assert_eq!(args.last().map(String::as_str), Some("--login-shell"));
    assert!(args.contains(&"--rewound-from=s_ec18eac8d758b1eb".to_owned()));
    assert_eq!(env, "start /h unset");
    assert_eq!(
        std::fs::read_to_string(root.path().join("session-id"))
            .unwrap()
            .trim(),
        "s_e8bc163c82eee187"
    );
}

#[test]
fn fork_runs_with_the_published_environment_and_the_point_flags() {
    let root = fakes::TempDir::new("hforkenv");
    let workspace = workspace(&root);
    let starter = starter_with(recorder_fixture(), VariablesSource::LoginShell, &root);
    let started = Starter::fork(
        &starter,
        &SessionId("s1".to_owned()),
        &workspace,
        &SessionId("s0".to_owned()),
        41,
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "recorded");
    let (args, env) = reported(&root);
    assert!(args.contains(&"--id=s1".to_owned()), "{args:?}");
    assert!(args.contains(&"--login-shell".to_owned()), "{args:?}");
    assert!(args.contains(&"--forked-from=s0".to_owned()), "{args:?}");
    assert!(args.contains(&"--forked-seq=41".to_owned()), "{args:?}");
    for forbidden in ["--parent", "--delegate-id", "--prompt", "--model"] {
        assert!(
            !args.iter().any(|arg| arg.starts_with(forbidden)),
            "{args:?}"
        );
    }
    assert_eq!(
        args.iter().find_map(|arg| arg.strip_prefix("--workspace=")),
        Some(workspace.to_str().unwrap())
    );
    assert_eq!(env, "start /h unset");
}

#[test]
fn an_inherited_environment_runs_without_the_flag() {
    let root = fakes::TempDir::new("hstartinh");
    let workspace = workspace(&root);
    let starter = starter_with(recorder_fixture(), VariablesSource::Inherited, &root);
    let started = Starter::start(
        &starter,
        &SessionId::parse("s_e8bc163c82eee187").expect("canonical session ID"),
        &workspace,
        None,
        &[],
        &[],
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "recorded");
    let (args, env) = reported(&root);
    assert!(!args.contains(&"--login-shell".to_owned()));
    assert_eq!(env, "start /h unset");
}

#[test]
fn the_session_command_rewinds_with_the_old_session_and_no_model() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let from =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let command = session_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        false,
        false,
        Some(&from),
        None,
        false,
    );
    assert_eq!(
        args_of(&command),
        [
            "session",
            "--id=s_0123456789abcdef",
            "--workspace=/w",
            "--rewound-from=s_aaaaaaaaaaaaaaaa"
        ]
    );
}

#[test]
fn resume_of_a_missing_target_fails_naming_the_path_before_binding() {
    let root = fakes::TempDir::new("hresumegone");
    // The target is never created: the resume fails before spawning, so
    // the recorder fixture never runs and writes nothing.
    let target = root.path().join("gone");
    let starter = starter_with(recorder_fixture(), VariablesSource::Inherited, &root);
    let error = match Starter::resume(
        &starter,
        &SessionId::parse("s_e8bc163c82eee187").expect("canonical session ID"),
        &target,
        None,
    ) {
        Ok(_) => panic!("a missing launch target fails before binding"),
        Err(error) => error,
    };
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(
        error.to_string(),
        format!("{} no longer exists", target.display())
    );
    assert!(
        !root.path().join("args").exists(),
        "no process spawned behind the refusal"
    );
}

#[test]
fn resume_spawns_with_the_given_workspace() {
    let root = fakes::TempDir::new("hresumews");
    let workspace = workspace(&root);
    let starter = starter_with(recorder_fixture(), VariablesSource::Inherited, &root);
    let started = Starter::resume(
        &starter,
        &SessionId::parse("s_e8bc163c82eee187").expect("canonical session ID"),
        &workspace,
        None,
    )
    .unwrap();
    assert_eq!(exit_of(started).message, "recorded");
    let (args, _) = reported(&root);
    assert!(
        args.contains(&format!("--workspace={}", workspace.display())),
        "{args:?}"
    );
}

#[test]
fn start_command_passes_continues_only_when_set() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let old =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let with = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        &[],
        &[],
        false,
        Some(&old),
        false,
        false,
    );
    assert_eq!(
        args_of(&with),
        [
            "session",
            "--id=s_0123456789abcdef",
            "--workspace=/w",
            "--continues=s_aaaaaaaaaaaaaaaa"
        ]
    );
    let without = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        &[],
        &[],
        false,
        None,
        false,
        false,
    );
    assert!(
        !args_of(&without)
            .iter()
            .any(|arg| arg.starts_with("--continues"))
    );
}

#[test]
fn start_command_passes_worktree_only_when_set() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let with = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        &[],
        &[],
        true,
        None,
        false,
        false,
    );
    assert!(args_of(&with).contains(&"--worktree".to_owned()));
    let without = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        &[],
        &[],
        false,
        None,
        false,
        false,
    );
    assert!(!args_of(&without).contains(&"--worktree".to_owned()));
}

#[test]
fn session_command_passes_continues_only_when_set() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let old =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let with = session_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        false,
        false,
        None,
        Some(&old),
        false,
    );
    assert_eq!(
        args_of(&with),
        [
            "session",
            "--id=s_0123456789abcdef",
            "--workspace=/w",
            "--continues=s_aaaaaaaaaaaaaaaa"
        ]
    );
    let without = session_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        false,
        false,
        None,
        None,
        false,
    );
    assert!(
        !args_of(&without)
            .iter()
            .any(|arg| arg.starts_with("--continues"))
    );
}

#[test]
fn start_command_passes_supervised_only_when_set() {
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let with = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        &[],
        &[],
        false,
        None,
        true,
        false,
    );
    assert!(args_of(&with).contains(&"--supervised".to_owned()));
    let without = start_command(
        Path::new("/bin/fiber"),
        &id,
        Path::new("/w"),
        None,
        &[],
        &[],
        false,
        None,
        false,
        false,
    );
    assert!(!args_of(&without).contains(&"--supervised".to_owned()));
}
