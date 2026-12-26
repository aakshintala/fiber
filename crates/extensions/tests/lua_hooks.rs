//! A session's hooks under their timeouts, on the fake clock
//! (`docs/extensions.md`, "When a hook fails" and "How an extension runs").

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use common::{Setup, go_module, install_lua, write};
use config::{Config, ProjectKey, Sources};
use contract::ErrorCode;
use contract::clock::Clock;
use contract::events::{CallStatus, CompactionTrigger, ExtensionExec, ExtensionLog};
use contract::hook::{
    AfterToolAnswer, AfterToolCall, AfterToolOutcome, BeforeCompaction, BeforeCompactionAnswer,
    BeforeCompactionOutcome, BeforeMessage, BeforeMessageAnswer, BeforeMessageOutcome,
    BeforeModelCall, BeforeToolAnswer, BeforeToolCall, BeforeToolOutcome, CheckAnswer,
    CheckOutcome, Context, ContextAnswer, ContextOutcome, Hooks, SessionStart, StartReason,
    TurnEnd,
};
use contract::inbox::Delivery;
use contract::provider::Input;
use contract::shapes::{ContentPart, DeclaredEffects};
use extensions::{LuaExtension, SessionExtensions};
use fakes::clock::FakeClock;
use fakes::{Deadline, MUST_SUCCEED_WITHIN, NoLock};
use serde_json::{Map, json};
use support::group;

/// A hook at `point` that spins on its first call, after reading the signal
/// module `go_spin`, and returns `returned` on every later call.
fn spinning_at(point: &str, on_failure: &str, timeout: u64, returned: &str) -> String {
    format!(
        "local calls = 0\n\
         fiber.hook(\"{point}\", {{ timeout = {timeout}, on_failure = \"{on_failure}\",\n\
           run = function(call)\n\
             calls = calls + 1\n\
             if calls == 1 then require(\"go_spin\") while true do end end\n\
             return {returned} end }})\n"
    )
}

/// A hook that spins on its first call, after reading the signal module
/// `go_spin`, and appends `|<short>` on every later call.
fn spinning(on_failure: &str, timeout: u64, short: &str) -> String {
    spinning_at(
        "after_tool",
        on_failure,
        timeout,
        &format!("{{ content = call.content .. \"|{short}\" }}"),
    )
}

#[allow(clippy::unwrap_used, reason = "a test helper; a failure is the test's")]
#[allow(clippy::expect_used, reason = "a test helper; a failure is the test's")]
#[track_caller]
fn load(setup: &Setup, overrides: &[&str], clock: Arc<FakeClock>) -> Arc<SessionExtensions> {
    let config = Config::load(Sources {
        home: setup.home(),
        workspace: setup.workspace(),
        project: ProjectKey::new("p").unwrap(),
        overrides: overrides.iter().map(|s| (*s).to_owned()).collect(),
    })
    .unwrap();
    // On its own thread under `MUST_SUCCEED_WITHIN`: the fake clock never ends a wait the
    // runtime does not end itself.
    let home = setup.home();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let locks: Arc<dyn contract::files::PathLock> = Arc::new(NoLock);
        let _sent = tx.send(SessionExtensions::load(&home, &config, clock, locks, None));
    });
    Arc::new(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .expect("waited for the extensions to load"),
    )
}

/// Asks the hooks about a completed call whose output is `x`, on its own
/// thread.
fn ask(session: &Arc<SessionExtensions>) -> mpsc::Receiver<AfterToolAnswer> {
    let (tx, rx) = mpsc::channel();
    let session = Arc::clone(session);
    std::thread::spawn(move || {
        let arguments = Map::new();
        let answer = session.after_tool(&AfterToolCall {
            tool: "read",
            arguments: &arguments,
            status: CallStatus::Completed,
            content: "x",
            details: None,
            process: None,
            spilled: None,

            not_regular: false,
            delivery: None,
        });
        match tx.send(answer) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    rx
}

/// Asks once with the first hook spinning: waits for the spin to start and
/// the caller to park at `timeout`, moves the clock by
/// `timeout`, and returns the answer.
#[allow(clippy::expect_used, reason = "a test helper; a failure is the test's")]
#[track_caller]
fn timed_out<T>(
    ask: impl FnOnce() -> mpsc::Receiver<T>,
    clock: &Arc<FakeClock>,
    went: &mpsc::Receiver<()>,
    timeout: Duration,
    wait: &Deadline,
) -> T {
    let asked = clock.now();
    let answer = ask();
    wait.recv(went).expect("waited for the hook to start");
    let parked = clock
        .mark_parked(asked + timeout, fakes::Deadline::after(MUST_SUCCEED_WITHIN))
        .expect("the caller parks at the hook's deadline");
    let parked = parked.threads();
    assert_eq!(
        parked.len(),
        1,
        "only the caller parks at the hook's deadline"
    );
    let caller = parked.into_iter().next().expect("the caller thread");
    clock.advance_when_parked(
        Some(asked + timeout),
        Some(caller),
        timeout,
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&answer)
        .expect("waited for the answer")
}

fn content(answer: &AfterToolAnswer) -> Option<&str> {
    match &answer.outcome {
        AfterToolOutcome::Changed { content, .. } => content.as_deref(),
        AfterToolOutcome::Unchanged
        | AfterToolOutcome::Withheld { .. }
        | AfterToolOutcome::Failed(_) => None,
    }
}

#[test]
fn a_non_blocking_hook_past_its_timeout_is_dropped_and_the_next_extension_still_runs() {
    let setup = Setup::new();
    let dir = install_lua(&setup, "a", &json!({}), &spinning("non-blocking", 50, "a"));
    install_lua(
        &setup,
        "b",
        &json!({}),
        "fiber.hook(\"after_tool\", { timeout = 1000, on_failure = \"blocking\",\n\
           run = function(call) return { content = call.content .. \"|b\" } end })\n",
    );
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let answer = timed_out(
        || ask(&session),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(content(&answer), Some("x|b"));
    assert_eq!(answer.changed_by, ["fiber.test/b"]);
    assert_eq!(answer.notices.len(), 1);
    assert_eq!(answer.notices[0].code, ErrorCode::HookFailed);
    assert_eq!(answer.notices[0].extension.as_deref(), Some("fiber.test/a"));
    assert!(
        answer.notices[0].message.contains("50 ms timeout"),
        "{}",
        answer.notices[0].message
    );
    // The hook stopped the loop and left the VM up: the next call runs it.
    let again = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&ask(&session))
        .expect("waited for the second answer");
    assert_eq!(content(&again), Some("x|a|b"));
    assert!(again.notices.is_empty(), "{:?}", again.notices);
}

#[test]
fn a_blocking_hook_past_its_timeout_withholds_the_output() {
    let setup = Setup::new();
    let dir = install_lua(&setup, "a", &json!({}), &spinning("blocking", 50, "a"));
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let answer = timed_out(
        || ask(&session),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        answer.outcome,
        AfterToolOutcome::Withheld {
            extension: "fiber.test/a".into()
        }
    );
    assert_eq!(answer.changed_by, ["fiber.test/a"]);
}

#[test]
fn hook_timeout_ms_is_the_timeout_the_hook_is_stopped_at() {
    let setup = Setup::new();
    let dir = install_lua(&setup, "a", &json!({}), &spinning("blocking", 60_000, "a"));
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(
        &setup,
        &["extensions.\"fiber.test/a\".hook_timeout_ms=20"],
        clock.clone(),
    );
    let answer = timed_out(
        || ask(&session),
        &clock,
        &went,
        Duration::from_millis(20),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        answer.outcome,
        AfterToolOutcome::Withheld {
            extension: "fiber.test/a".into()
        }
    );
}

/// Asks the `before_tool` hooks about a call, on its own thread.
fn ask_tool(session: &Arc<SessionExtensions>) -> mpsc::Receiver<BeforeToolAnswer> {
    let (tx, rx) = mpsc::channel();
    let session = Arc::clone(session);
    std::thread::spawn(move || {
        let arguments = Map::new();
        let declared = DeclaredEffects {
            effects: Vec::new(),
            reversible: false,
            paths: None,
            confined: false,
        };
        let answer = session.before_tool(&BeforeToolCall {
            tool: "read",
            arguments: &arguments,
            declared: &declared,
        });
        match tx.send(answer) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    rx
}

/// Asks the `before_message` hooks about a text message, on its own thread.
fn ask_message(session: &Arc<SessionExtensions>) -> mpsc::Receiver<BeforeMessageAnswer> {
    let (tx, rx) = mpsc::channel();
    let session = Arc::clone(session);
    std::thread::spawn(move || {
        let content = vec![ContentPart::Text { text: "x".into() }];
        let answer = session.before_message(&BeforeMessage {
            content: &content,
            sender: None,
        });
        match tx.send(answer) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    rx
}

/// Asks the `turn_end` hooks about a reply, on its own thread. The cancel
/// never fires, so the chain runs every hook.
fn ask_end(session: &Arc<SessionExtensions>) -> mpsc::Receiver<ContextAnswer> {
    let (tx, rx) = mpsc::channel();
    let session = Arc::clone(session);
    std::thread::spawn(move || {
        let cancel = fakes::CancelToken::new();
        let answer = session.turn_end(&TurnEnd {
            reply: "Done.",
            cancel: &cancel,
        });
        match tx.send(answer) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    rx
}

/// Asks the `session_start` hooks about a start, on its own thread. The
/// cancel never fires, so the chain runs every hook.
fn ask_start(
    session: &Arc<SessionExtensions>,
    workspace: PathBuf,
    id: contract::SessionId,
) -> mpsc::Receiver<ContextAnswer> {
    let (tx, rx) = mpsc::channel();
    let session = Arc::clone(session);
    std::thread::spawn(move || {
        let cancel = fakes::CancelToken::new();
        let answer = session.session_start(&SessionStart {
            reason: StartReason::Start,
            session_id: &id,
            workspace: &workspace.display().to_string(),
            cancel: &cancel,
        });
        match tx.send(answer) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    rx
}

/// Asks the `before_model_call` hooks about a request, on its own thread.
/// The cancel never fires, so the chain runs every hook.
fn ask_call(session: &Arc<SessionExtensions>) -> mpsc::Receiver<CheckAnswer> {
    let (tx, rx) = mpsc::channel();
    let session = Arc::clone(session);
    std::thread::spawn(move || {
        let usage = contract::shapes::Usage::default();
        let cancel = fakes::CancelToken::new();
        let answer = session.before_model_call(&BeforeModelCall {
            model: "anthropic/claude-x",
            usage: &usage,
            cancel: &cancel,
        });
        match tx.send(answer) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    rx
}

#[test]
fn a_blocking_before_tool_hook_past_its_timeout_fails_the_call() {
    let setup = Setup::new();
    let dir = install_lua(
        &setup,
        "a",
        &json!({}),
        &spinning_at("before_tool", "blocking", 50, "{ arguments = {} }"),
    );
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let answer = timed_out(
        || ask_tool(&session),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let BeforeToolOutcome::Failed(failure) = answer.outcome else {
        panic!("the hook fails: {:?}", answer.outcome);
    };
    assert_eq!(failure.extension, "fiber.test/a");
    assert!(
        failure.message.contains("50 ms timeout"),
        "{}",
        failure.message
    );
}

#[test]
fn a_non_blocking_before_message_hook_past_its_timeout_is_dropped() {
    let setup = Setup::new();
    let dir = install_lua(
        &setup,
        "a",
        &json!({}),
        &spinning_at(
            "before_message",
            "non-blocking",
            50,
            "{ context = \"late\" }",
        ),
    );
    install_lua(
        &setup,
        "b",
        &json!({}),
        "fiber.hook(\"before_message\", { timeout = 1000, on_failure = \"blocking\",\n\
           run = function(call) return { context = \"early\" } end })\n",
    );
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let answer = timed_out(
        || ask_message(&session),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let BeforeMessageOutcome::Passed { replaced, context } = answer.outcome else {
        panic!("the message passes: {:?}", answer.outcome);
    };
    assert_eq!(replaced, None);
    assert_eq!(
        context,
        vec![Context {
            state: Vec::new(),
            extension: "fiber.test/b".into(),
            text: "early".into(),
        }]
    );
    assert_eq!(answer.notices.len(), 1);
    assert_eq!(answer.notices[0].code, ErrorCode::HookFailed);
    assert_eq!(answer.notices[0].extension.as_deref(), Some("fiber.test/a"));
    assert!(
        answer.notices[0].message.contains("50 ms timeout"),
        "{}",
        answer.notices[0].message
    );
}

// `host.exec` through Lua and the log (`docs/extensions.md`, "Host calls"):
// a command callback runs a program in its own process group and gets
// `{ exit_code, signal, stdout, stderr }` back, while the session log gets
// one `extension_exec` line per started run.

/// Writes `init` as the entry script of `fiber.test/<short>` and returns a
/// `LuaExtension` started in a session on the setup's workspace.
#[allow(clippy::unwrap_used, reason = "a test helper; a failure is the test's")]
fn exec_extension(
    setup: &Setup,
    short: &str,
    init: &str,
    clock: Arc<FakeClock>,
) -> Arc<LuaExtension> {
    let dir = setup.home().join(short);
    write(&dir.join("init.lua"), init);
    let config = Config::load(Sources {
        home: setup.home(),
        workspace: setup.workspace(),
        project: ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap();
    Arc::new(
        LuaExtension::new(format!("fiber.test/{short}"), dir, setup.home(), clock).with_session(
            extensions::Session {
                config,
                repo_settings: Vec::new(),
                locks: Arc::new(NoLock),
            },
        ),
    )
}

/// Runs `command` on its own thread under `MUST_SUCCEED_WITHIN`, so a callback the runtime
/// fails to stop fails the test instead of hanging it.
#[allow(clippy::panic, reason = "a test helper; a hang is the test's failure")]
#[track_caller]
fn exec_call(ext: &Arc<LuaExtension>, command: &str) -> Result<String, extensions::Error> {
    let (tx, rx) = mpsc::channel();
    let ext = Arc::clone(ext);
    let name = command.to_owned();
    std::thread::spawn(move || tx.send(ext.command(&name, "")));
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&rx) {
        Ok(result) => result,
        Err(_) => panic!("`{command}` did not return within {MUST_SUCCEED_WITHIN:?}"),
    }
}

/// The next `extension_exec` delivery on `inbox` under `MUST_SUCCEED_WITHIN`.
#[allow(
    clippy::panic,
    reason = "a test helper; a missing line is the test's failure"
)]
#[track_caller]
fn next_exec(inbox: &mpsc::Receiver<Delivery>, wait: &Deadline) -> ExtensionExec {
    match wait.recv(inbox) {
        Ok(Delivery::ExtensionExec(exec)) => exec,
        Ok(other) => panic!("expected extension_exec, got {other:?}"),
        Err(_) => panic!("waited {MUST_SUCCEED_WITHIN:?} for extension_exec"),
    }
}

/// The next `extension_log` delivery on `inbox` under `MUST_SUCCEED_WITHIN`.
#[allow(
    clippy::panic,
    reason = "a test helper; a missing line is the test's failure"
)]
#[track_caller]
fn next_log(inbox: &mpsc::Receiver<Delivery>, wait: &Deadline) -> ExtensionLog {
    match wait.recv(inbox) {
        Ok(Delivery::ExtensionLog(log)) => log,
        Ok(other) => panic!("expected extension_log, got {other:?}"),
        Err(_) => panic!("waited {MUST_SUCCEED_WITHIN:?} for extension_log"),
    }
}

const PWD_INIT: &str = r#"
fiber.command("pwd", { timeout = 5000, run = function()
  return json.encode(host.exec("sh", {"-c", "pwd"}))
end })
"#;

#[test]
fn exec_pwd_returns_the_workspace() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let ext = exec_extension(&setup, "exec", PWD_INIT, clock);
    let body: serde_json::Value =
        serde_json::from_str(&exec_call(&ext, "pwd").expect("the pwd command runs")).unwrap();
    assert_eq!(body["exit_code"], 0, "pwd exits 0");
    let stdout = body["stdout"].as_str().unwrap();
    let expected = setup.workspace().canonicalize().unwrap();
    assert_eq!(Path::new(stdout.trim()), expected.as_path());
    assert_eq!(body["stderr"], "");
}

#[test]
fn exec_sends_one_extension_exec_to_the_inbox() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let ext = exec_extension(&setup, "exec", PWD_INIT, clock);
    let (tx, rx) = mpsc::channel();
    ext.deliver_to(tx);
    exec_call(&ext, "pwd").expect("the pwd command runs");
    let exec = next_exec(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(exec.extension, "fiber.test/exec");
    assert_eq!(exec.program, "sh");
    assert_eq!(exec.args, vec!["-c".to_owned(), "pwd".to_owned()]);
    assert!(Path::new(&exec.cwd).is_absolute(), "the cwd is absolute");
    assert_eq!(Path::new(&exec.cwd), setup.workspace().as_path());
    assert_eq!(exec.process.exit_code, Some(0));
    assert_eq!(exec.process.signal, None);
    assert!(!exec.process.timed_out);
}

#[test]
fn a_run_before_deliver_to_is_delivered_after_it() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let ext = exec_extension(&setup, "exec", PWD_INIT, clock);
    let (tx, rx) = mpsc::channel();
    exec_call(&ext, "pwd").expect("the pwd command runs");
    ext.deliver_to(tx);
    let exec = next_exec(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(exec.program, "sh");
    assert_eq!(exec.process.exit_code, Some(0));
}

const LOG_INIT: &str = r#"
fiber.command("note", { timeout = 5000, run = function()
  host.log("seen")
  return json.encode({ ok = true })
end })
"#;

#[test]
fn log_from_a_command_callback_reaches_the_inbox_as_extension_log() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let ext = exec_extension(&setup, "log", LOG_INIT, clock);
    let (tx, rx) = mpsc::channel();
    ext.deliver_to(tx);
    exec_call(&ext, "note").expect("the note command runs");
    let log = next_log(&rx, &Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(log.extension, "fiber.test/log");
    assert_eq!(log.message, "seen");
}

#[test]
fn log_in_init_is_buffered_and_delivered_in_order_with_a_later_exec() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let init = "host.log(\"early\")\n\
        fiber.command(\"pwd\", { timeout = 5000, run = function()\n\
          host.log(\"late\")\n\
          return json.encode(host.exec(\"sh\", {\"-c\", \"pwd\"}))\n\
        end })\n";
    let ext = exec_extension(&setup, "log", init, clock);
    let (tx, rx) = mpsc::channel();
    exec_call(&ext, "pwd").expect("the pwd command runs");
    ext.deliver_to(tx);
    // One deadline for the whole wait: the three takes drain one stream.
    let wait = Deadline::after(MUST_SUCCEED_WITHIN);
    assert_eq!(next_log(&rx, &wait).message, "early");
    assert_eq!(next_log(&rx, &wait).message, "late");
    assert_eq!(next_exec(&rx, &wait).program, "sh");
}

#[test]
fn exec_in_init_fails_loading_with_the_entry_script_error() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let ext = exec_extension(
        &setup,
        "exec",
        "local ok, err = pcall(host.exec, \"sh\", {\"-c\", \"true\"})\n\
         error(tostring(ok) .. \"/\" .. tostring(err.code) .. \"/\" .. tostring(err), 0)\n",
        clock,
    );
    let err = exec_call(&ext, "pwd").unwrap_err();
    let extensions::Error::Lua { message, .. } = &err else {
        panic!("{err:?}")
    };
    assert!(
        message.contains("false/not_available/host.exec: not available while init.lua runs"),
        "{message}"
    );
}

#[test]
fn a_bad_argument_list_raises() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let ext = exec_extension(
        &setup,
        "exec",
        r#"
fiber.command("bad", { timeout = 5000, run = function()
  return host.exec("sh", {"-c", 42})
end })
"#,
        clock,
    );
    let err = exec_call(&ext, "bad").unwrap_err();
    let extensions::Error::Lua { message, .. } = &err else {
        panic!("{err:?}")
    };
    assert!(
        message.contains("host.exec: every argument must be a string"),
        "{message}"
    );
}

/// A session's `deliver_to` reaches each loaded extension: a hook's run is
/// logged on the sender the session was given.
#[test]
fn a_session_hooks_run_reaches_the_inbox_deliver_to_gave() {
    let setup = Setup::new();
    install_lua(
        &setup,
        "deliv",
        &json!({}),
        "fiber.hook(\"after_tool\", { timeout = 5000, on_failure = \"blocking\",\n\
           run = function(call) host.exec(\"sh\", {\"-c\", \"true\"}) end })\n",
    );
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock);
    let (tx, inbox) = mpsc::channel();
    session.deliver_to(tx);
    let answered = ask(&session);
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&answered) {
        Ok(answer) => assert_eq!(answer.outcome, AfterToolOutcome::Unchanged),
        Err(_) => panic!("the hook did not return within {MUST_SUCCEED_WITHIN:?}"),
    }
    let exec = next_exec(&inbox, &Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(exec.extension, "fiber.test/deliv");
    assert_eq!(exec.program, "sh");
}

/// A run that ends after its extension is dropped is never logged, even
/// with a live receiver: the drop stops the extension, and the run that
/// outlives it ends unseen. A timer starts the run, so no caller holds the
/// extension; the program ignores the stop's SIGTERM and ends only when the
/// test releases it, after the drop. The inbox disconnects only once the
/// run's thread, the last holder of the extension's state, has ended: that
/// is the run's end signal, and nothing may arrive before it.
#[test]
fn a_run_ending_after_the_extension_is_dropped_is_not_logged() {
    use std::io::Write as _;
    let setup = Setup::new();
    let dir = setup.workspace();
    let started = read_fifo(timer_fifo(&dir, "started.fifo"));
    let release = timer_fifo(&dir, "release.fifo");
    let mut hold = fakes::Hold::on(&release, &release.display().to_string());
    let init = format!(
        "local dir = '{}'\n\
         host.after(0, function()\n\
           host.exec(\"sh\", {{\"-c\", \"trap '' TERM; echo x > '\" .. dir .. \"/started.fifo'; \
             read x < '\" .. dir .. \"/release.fifo'\"}})\n\
         end, {{ timeout = 60000 }})\n\
         fiber.command(\"nop\", {{ timeout = 5000, run = function() return \"nop\" end }})\n",
        dir.display(),
    );
    let ext = exec_extension(&setup, "dropped", &init, FakeClock::new());
    let (tx, inbox) = mpsc::channel();
    ext.deliver_to(tx);
    // Loading fires the timer at once; the worker lets go of its handle
    // before it answers, so the test's handle is the last one.
    let (loaded_tx, loaded_rx) = mpsc::channel();
    let caller = Arc::clone(&ext);
    std::thread::spawn(move || {
        let result = caller.command("nop", "");
        drop(caller);
        let _sent = loaded_tx.send(result);
    });
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&loaded_rx) {
        Ok(result) => assert_eq!(result.unwrap(), "nop"),
        Err(_) => panic!("loading did not return within {MUST_SUCCEED_WITHIN:?}"),
    }
    assert_eq!(
        next_line(
            &started,
            "the run the timer started",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x\n"
    );
    assert_eq!(Arc::strong_count(&ext), 1, "the test holds the last handle");
    drop(ext);
    hold.release()
        .write_all(b"x\n")
        .expect("the release reaches the parked holder");
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&inbox) {
        Err(mpsc::RecvTimeoutError::Disconnected) => {}
        Ok(delivery) => panic!("a run ending after the drop was logged: {delivery:?}"),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("waited {MUST_SUCCEED_WITHIN:?} for the run to end and release the inbox")
        }
    }
    hold.stand_down(Deadline::after(MUST_SUCCEED_WITHIN).cleanup_phase());
}

// Timers (`docs/extensions.md`, "Host calls"): `host.after` and `host.every`
// fire in the gaps of the session's stream, on the extension's injected
// clock, and stop on `:cancel()`.

/// A timer that never fires inside a test: set beside the timers under
/// test, it keeps the extension's thread parked at a known due once nothing
/// else waits, the signal that the thread waits on the clock.
const SENTINEL: Duration = Duration::from_secs(60);

/// Makes `dir/name` a fifo the timer callbacks below write to signal they
/// fired: `host.fs.write` blocks until the test opens it for reading.
fn timer_fifo(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    fakes::fifo(&path);
    path
}

/// Reads one fifo write on a worker under `MUST_SUCCEED_WITHIN`: opening for read blocks
/// until a firing's `host.fs.write` opens it for writing, so a received
/// line proves the firing reached its write.
fn read_fifo(path: PathBuf) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut content = Vec::new();
        let result = std::fs::File::open(&path)
            .and_then(|mut file| std::io::Read::read_to_end(&mut file, &mut content));
        match result {
            Ok(_) => tx.send(content),
            Err(_) => tx.send(Vec::new()),
        }
    });
    rx
}

/// The next fifo line under `MUST_SUCCEED_WITHIN`.
#[allow(
    clippy::panic,
    reason = "a test helper; a missing firing is the test's failure"
)]
#[track_caller]
fn next_line(rx: &mpsc::Receiver<Vec<u8>>, what: &str, wait: &Deadline) -> Vec<u8> {
    match wait.recv(rx) {
        Ok(line) => line,
        Err(_) => panic!("waited {MUST_SUCCEED_WITHIN:?} for {what}"),
    }
}

/// The first arrival while waiting for a held hook: the `started` fifo
/// line, or the chain's answer when the hook's write fails before it ever
/// opens the fifo for writing.
enum HeldArrival {
    Line(Vec<u8>),
    Answer(ContextAnswer),
}

/// Waits for the held hook's `started` fifo line under `wait`, and names
/// what the chain answered when the hook never reaches its write. The
/// caller sends both the fifo line and the chain's answer into `merged`,
/// so one deadline covers both: a line returns, leaving the answer in
/// `merged` for the caller's later assert; an answer panics with what it
/// said; expiry panics still pending.
#[allow(
    clippy::panic,
    reason = "a test helper; a held hook that is not held is the test's failure"
)]
#[track_caller]
fn await_held_hook(merged: &mpsc::Receiver<HeldArrival>, wait: &Deadline, what: &str) {
    match wait.recv(merged) {
        Ok(HeldArrival::Line(line)) if line == b"x" => (),
        Ok(HeldArrival::Line(_)) => panic!("{what} still pending"),
        Ok(HeldArrival::Answer(answer)) => panic!(
            "{what} answered: outcome {:?}, notices {:?}",
            answer.outcome, answer.notices
        ),
        Err(_) => panic!("{what} still pending"),
    }
}

/// Asserts no fifo line arrives: a timer that must not have fired.
/// `QUIET` names the listen, so the wait has one named deadline.
const QUIET: Duration = Duration::from_millis(100);

#[track_caller]
fn no_line(rx: &mpsc::Receiver<Vec<u8>>, what: &str) {
    assert!(
        Deadline::after(QUIET).recv(rx).is_err(),
        "{what} fired, and it must not have"
    );
}

/// A timer extension in `setup` whose timers write `dir/` fifos, with a
/// `nop` command that also triggers loading its entry script.
fn timer_extension(
    setup: &Setup,
    init: &str,
    clock: Arc<FakeClock>,
) -> (Arc<LuaExtension>, PathBuf) {
    let dir = setup.home().join("tim");
    let init = format!(
        "local dir = [[{}]]\n\
         fiber.command(\"nop\", {{ timeout = 5000, run = function() return \"nop\" end }})\n\
         {init}",
        dir.display(),
    );
    (exec_extension(setup, "tim", &init, clock), dir)
}

#[test]
fn a_timer_set_in_init_fires_after_load() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        "host.after(50, function() host.fs.write(dir .. \"/fired.fifo\", \"x\") end, \
         { timeout = 1000 })\n",
        clock.clone(),
    );
    let fired = read_fifo(timer_fifo(&dir, "fired.fifo"));
    exec_call(&ext, "nop").expect("loading runs the entry script");
    // The thread parks at the timer's due: the signal it waits on the
    // clock before the advance.
    let due = clock.now() + Duration::from_millis(50);
    clock.advance_when_parked(
        Some(due),
        None,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &fired,
            "the init timer",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
}

#[test]
fn after_fires_once() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        "local n = 0\n\
         fiber.command(\"arm\", { timeout = 5000, run = function()\n\
           host.after(50, function()\n\
             n = n + 1\n\
             host.fs.write(dir .. \"/fired.fifo\", \"x\")\n\
           end, { timeout = 1000 })\n\
           host.after(60000, function() end, { timeout = 1000 })\n\
           return \"armed\"\n\
         end })\n\
         fiber.command(\"count\", { timeout = 5000, run = function() return tostring(n) end })\n",
        clock.clone(),
    );
    let fired = read_fifo(timer_fifo(&dir, "fired.fifo"));
    let due = clock.now() + Duration::from_millis(50);
    let sentinel = clock.now() + SENTINEL;
    assert_eq!(exec_call(&ext, "arm").unwrap(), "armed");
    // Follow the scheduler after the first due: an abandonment worker may
    // also park on this clock while a timer callback runs.
    let scheduler = clock
        .mark_parked(due, Deadline::after(MUST_SUCCEED_WITHIN))
        .expect("the timer scheduler parks at its first due")
        .threads()
        .into_iter()
        .next()
        .expect("the timer scheduler thread");
    clock.advance_when_parked(
        Some(due),
        Some(scheduler),
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &fired,
            "the after timer",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    // Once the one-shot has ended only the sentinel waits: the thread parks
    // at its due, the signal that it waits on the clock before the advance.
    clock.advance_when_parked(
        Some(sentinel),
        Some(scheduler),
        Duration::from_secs(10),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(exec_call(&ext, "count").unwrap(), "1");
}

/// A fired `after` leaves the timer table: its Lua function is released.
/// A weak table holds the only other reference, so it empties once the
/// function is collected.
#[test]
fn a_fired_after_releases_its_function() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        "local weak = setmetatable({}, { __mode = \"v\" })\n\
         fiber.command(\"arm\", { timeout = 5000, run = function()\n\
           local f = function() host.fs.write(dir .. \"/fired.fifo\", \"x\") end\n\
           weak.f = f\n\
           host.after(50, f, { timeout = 1000 })\n\
           return \"armed\"\n\
         end })\n\
         fiber.command(\"held\", { timeout = 5000, run = function()\n\
           collectgarbage()\n\
           collectgarbage()\n\
           return tostring(weak.f ~= nil)\n\
         end })\n",
        clock.clone(),
    );
    let fired = read_fifo(timer_fifo(&dir, "fired.fifo"));
    let due = clock.now() + Duration::from_millis(50);
    assert_eq!(exec_call(&ext, "arm").unwrap(), "armed");
    assert_eq!(
        exec_call(&ext, "held").unwrap(),
        "true",
        "a waiting timer holds its function"
    );
    clock.advance_when_parked(
        Some(due),
        None,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &fired,
            "the after timer",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    // `held` runs only after the firing ended and the thread freed it.
    assert_eq!(
        exec_call(&ext, "held").unwrap(),
        "false",
        "the fired `after` released its function"
    );
}

#[test]
fn every_fires_again_ms_after_each_firing_ends() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        "local n = 0\n\
         fiber.command(\"arm\", { timeout = 5000, run = function()\n\
           host.every(50, function()\n\
             n = n + 1\n\
             host.fs.write(dir .. \"/f\" .. n .. \".fifo\", \"x\")\n\
           end, { timeout = 1000 })\n\
           return \"armed\"\n\
         end })\n",
        clock.clone(),
    );
    let first = read_fifo(timer_fifo(&dir, "f1.fifo"));
    let second = read_fifo(timer_fifo(&dir, "f2.fifo"));
    assert_eq!(exec_call(&ext, "arm").unwrap(), "armed");
    // Follow the scheduler rather than a callback's abandonment worker.
    let due = clock.now() + Duration::from_millis(50);
    let scheduler = clock
        .mark_parked(due, Deadline::after(MUST_SUCCEED_WITHIN))
        .expect("the timer scheduler parks at its first due")
        .threads()
        .into_iter()
        .next()
        .expect("the timer scheduler thread");
    clock.advance_when_parked(
        Some(due),
        Some(scheduler),
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &first,
            "the first firing",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    // The fifo proves the write, not that the firing ended: the thread
    // parks at the rescheduled due only after the firing ends, so awaiting
    // it proves the end before the advance. Advancing earlier would shift
    // the rescheduling and make this test flaky.
    let rescheduled = clock.now() + Duration::from_millis(50);
    assert!(
        clock.await_parked(rescheduled, fakes::Deadline::after(MUST_SUCCEED_WITHIN)),
        "waited {MUST_SUCCEED_WITHIN:?} for the first firing to end and park at its every"
    );
    // The first firing ended at the frozen now, so its `every` is due 50 ms
    // later: 49 ms must not fire it, 1 ms more must.
    clock.advance_when_parked(
        Some(rescheduled),
        Some(scheduler),
        Duration::from_millis(49),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    no_line(&second, "the second firing 1 ms early");
    assert!(
        clock.await_parked(rescheduled, fakes::Deadline::after(MUST_SUCCEED_WITHIN)),
        "waited {MUST_SUCCEED_WITHIN:?} for the thread to park again at the every's due"
    );
    clock.advance_when_parked(
        Some(rescheduled),
        Some(scheduler),
        Duration::from_millis(1),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &second,
            "the second firing",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
}

#[test]
fn cancel_before_the_due_time_stops_it_and_twice_is_a_no_op() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        "local t = nil\n\
         fiber.command(\"arm\", { timeout = 5000, run = function()\n\
           t = host.after(10000, function()\n\
             host.fs.write(dir .. \"/fired.fifo\", \"x\")\n\
           end, { timeout = 1000 })\n\
           host.after(60000, function() end, { timeout = 1000 })\n\
           return \"armed\"\n\
         end })\n\
         fiber.command(\"cancel\", { timeout = 5000, run = function()\n\
           t:cancel()\n\
           t:cancel()\n\
           return \"cancelled\"\n\
         end })\n",
        clock.clone(),
    );
    let fired = read_fifo(timer_fifo(&dir, "fired.fifo"));
    let sentinel = clock.now() + SENTINEL;
    assert_eq!(exec_call(&ext, "arm").unwrap(), "armed");
    assert_eq!(exec_call(&ext, "cancel").unwrap(), "cancelled");
    // With the timer gone only the sentinel waits: the thread parks at its
    // due, the signal that it waits on the clock before the advance.
    clock.advance_when_parked(
        Some(sentinel),
        None,
        Duration::from_secs(20),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    no_line(&fired, "the cancelled timer");
}

#[test]
fn cancel_inside_its_own_every_callback_stops_it() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        "local n = 0\n\
         local t = nil\n\
         t = host.every(50, function()\n\
           n = n + 1\n\
           host.fs.write(dir .. \"/f\" .. n .. \".fifo\", \"x\")\n\
           if n == 2 then t:cancel() end\n\
         end, { timeout = 1000 })\n\
         host.after(60000, function() end, { timeout = 1000 })\n\
         fiber.command(\"nop\", { timeout = 5000, run = function() return \"nop\" end })\n",
        clock.clone(),
    );
    let first = read_fifo(timer_fifo(&dir, "f1.fifo"));
    let second = read_fifo(timer_fifo(&dir, "f2.fifo"));
    let third = read_fifo(timer_fifo(&dir, "f3.fifo"));
    let sentinel = clock.now() + SENTINEL;
    exec_call(&ext, "nop").expect("loading sets the timer");
    // Follow the scheduler rather than a callback's abandonment worker.
    let due = clock.now() + Duration::from_millis(50);
    let scheduler = clock
        .mark_parked(due, Deadline::after(MUST_SUCCEED_WITHIN))
        .expect("the timer scheduler parks at its first due")
        .threads()
        .into_iter()
        .next()
        .expect("the timer scheduler thread");
    clock.advance_when_parked(
        Some(due),
        Some(scheduler),
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &first,
            "the first firing",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    // The second firing is due 50 ms after the first one ended: await the
    // rescheduled park, which proves the first firing ended, before the
    // advance.
    let rescheduled = clock.now() + Duration::from_millis(50);
    clock.advance_when_parked(
        Some(rescheduled),
        Some(scheduler),
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &second,
            "the second firing",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    // The fifo proves the write, not that the cancelling firing ended: once
    // it has, only the sentinel waits and the thread parks at its due, the
    // signal that it waits on the clock before the advance.
    clock.advance_when_parked(
        Some(sentinel),
        Some(scheduler),
        Duration::from_secs(10),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    no_line(&third, "a third firing after the cancel");
}

#[test]
fn a_missing_or_bad_timeout_raises_at_the_call() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, _) = timer_extension(
        &setup,
        "fiber.command(\"bad\", { timeout = 5000, run = function(kind)\n\
           if kind == \"missing\" then return host.after(10, function() end) end\n\
           if kind == \"zero\" then return host.after(10, function() end, { timeout = 0 }) end\n\
           return host.every(10, function() end, { timeout = \"soon\" })\n\
         end })\n",
        clock,
    );
    for (kind, call) in [
        ("missing", "host.after"),
        ("zero", "host.after"),
        ("string", "host.every"),
    ] {
        let (tx, rx) = mpsc::channel();
        let ext = Arc::clone(&ext);
        std::thread::spawn(move || tx.send(ext.command("bad", kind)));
        let err = match Deadline::after(MUST_SUCCEED_WITHIN).recv(&rx) {
            Ok(result) => result.unwrap_err(),
            Err(_) => panic!("`bad {kind}` did not return within {MUST_SUCCEED_WITHIN:?}"),
        };
        let extensions::Error::Lua { message, .. } = &err else {
            panic!("{err:?}")
        };
        assert!(
            message.contains(&format!(
                "{call}: `timeout` must be a whole number of milliseconds above 0"
            )),
            "{message}"
        );
    }
}

#[test]
fn a_queued_command_starts_before_a_due_timer() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        // `slow` sets a timer due at once, then holds the thread in a
        // blocking write to `gate.fifo` until the test reads it: no clock
        // move is needed for the timer to be due.
        "fiber.command(\"slow\", { timeout = 60000, run = function()\n\
           host.after(0, function()\n\
             host.fs.write(dir .. \"/tick.fifo\", \"x\")\n\
           end, { timeout = 1000 })\n\
           host.fs.write(dir .. \"/gate.fifo\", \"x\")\n\
           return \"slow\"\n\
         end })\n\
         fiber.command(\"quick\", { timeout = 50000, run = function()\n\
           host.fs.write(dir .. \"/bstarted.fifo\", \"x\")\n\
           return \"done\"\n\
         end })\n",
        clock.clone(),
    );
    // No reader yet: whichever of the timer and `quick` reaches its write
    // first blocks, so the test's read order proves the run order.
    timer_fifo(&dir, "tick.fifo");
    timer_fifo(&dir, "bstarted.fifo");
    let gate = timer_fifo(&dir, "gate.fifo");
    exec_call(&ext, "nop").expect("loading runs the entry script");
    // A started call's caller parks at its deadline; a queued one at its
    // timeout. The first park proves `slow` holds the thread before `quick`
    // is asked.
    let slow_started = clock.now() + Duration::from_millis(60000);
    let (slow_tx, slow_rx) = mpsc::channel();
    let slow_caller = Arc::clone(&ext);
    std::thread::spawn(move || slow_tx.send(slow_caller.command("slow", "")));
    assert!(
        clock.await_parked(slow_started, fakes::Deadline::after(MUST_SUCCEED_WITHIN)),
        "waited {MUST_SUCCEED_WITHIN:?} for `slow` to start and hold the thread"
    );
    // `quick` is queued while `slow` holds the thread and the timer is due.
    // Its caller parks at its own timeout from when it asked only once the
    // call is in the queue: that park is the signal, not a spin.
    let quick_queued = clock.now() + Duration::from_millis(50000);
    let (quick_tx, quick_rx) = mpsc::channel();
    let quick_caller = Arc::clone(&ext);
    std::thread::spawn(move || quick_tx.send(quick_caller.command("quick", "")));
    assert!(
        clock.await_parked(quick_queued, fakes::Deadline::after(MUST_SUCCEED_WITHIN)),
        "waited {MUST_SUCCEED_WITHIN:?} for `quick` to wait in the queue"
    );
    // Releasing `slow` frees the thread with `quick` queued and the timer
    // due: `quick` starts first.
    assert_eq!(
        next_line(
            &read_fifo(gate),
            "the slow command's gate",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&slow_rx) {
        Ok(result) => assert_eq!(result.unwrap(), "slow"),
        Err(_) => panic!("the slow command did not return within {MUST_SUCCEED_WITHIN:?}"),
    }
    let bstarted = read_fifo(dir.join("bstarted.fifo"));
    assert_eq!(
        next_line(
            &bstarted,
            "the quick command",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&quick_rx) {
        Ok(result) => assert_eq!(result.unwrap(), "done"),
        Err(_) => panic!("the quick command did not return within {MUST_SUCCEED_WITHIN:?}"),
    }
    let tick = read_fifo(dir.join("tick.fifo"));
    assert_eq!(
        next_line(
            &tick,
            "the timer after the commands",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
}

#[test]
fn a_timer_callback_past_its_timeout_ends_and_every_keeps_firing() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        // The first firing parks on a long `host.exec`, so the thread waits
        // on the clock for the firing's deadline.
        "local n = 0\n\
         fiber.command(\"arm\", { timeout = 5000, run = function()\n\
           host.every(50, function()\n\
             n = n + 1\n\
             if n == 1 then host.exec(\"sleep\", {\"30\"}) end\n\
             host.fs.write(dir .. \"/f\" .. n .. \".fifo\", \"x\")\n\
           end, { timeout = 200 })\n\
           return \"armed\"\n\
         end })\n\
         fiber.command(\"count\", { timeout = 5000, run = function() return tostring(n) end })\n",
        clock.clone(),
    );
    let first = read_fifo(timer_fifo(&dir, "f1.fifo"));
    let second = read_fifo(timer_fifo(&dir, "f2.fifo"));
    assert_eq!(exec_call(&ext, "arm").unwrap(), "armed");
    // The thread parks at the `every` due before the advance.
    let due = clock.now() + Duration::from_millis(50);
    clock.advance_when_parked(
        Some(due),
        None,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    // The firing starts at the frozen now and parks in its exec: the thread
    // parks at the firing's 200 ms deadline, the signal before the advance.
    let deadline = clock.now() + Duration::from_millis(200);
    let parked = clock
        .mark_parked(deadline, fakes::Deadline::after(MUST_SUCCEED_WITHIN))
        .expect("the firing parks at its deadline");
    let parked = parked.threads();
    assert_eq!(parked.len(), 1, "only the firing parks at its deadline");
    let firing = parked.into_iter().next().expect("the firing thread");
    clock.advance_when_parked(
        Some(deadline),
        Some(firing),
        Duration::from_millis(200),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    // At its timeout the firing ends, and its `every` is due 50 ms after
    // that end: the park there proves the end before the next advance.
    let rescheduled = clock.now() + Duration::from_millis(50);
    assert!(
        clock.await_parked(rescheduled, fakes::Deadline::after(MUST_SUCCEED_WITHIN)),
        "waited {MUST_SUCCEED_WITHIN:?} for the timed-out firing to park at its every"
    );
    clock.advance_when_parked(
        Some(rescheduled),
        Some(firing),
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &second,
            "the second firing",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    assert_eq!(exec_call(&ext, "count").unwrap(), "2");
    // The first firing never reached its write.
    no_line(&first, "the timed-out firing's write");
}

#[test]
fn a_timer_has_no_provider_credential_to_refresh() {
    let setup = Setup::new();
    let clock = FakeClock::new();
    let (ext, dir) = timer_extension(
        &setup,
        // A refresh from a timer is refused: it raises inside the firing,
        // which ends silently, and the `every` keeps firing.
        "host.after(50, function()\n\
         host.oauth.refresh(function() return nil end)\n\
         end, { timeout = 1000 })\n\
         local n = 0\n\
         host.every(50, function()\n\
           n = n + 1\n\
           host.fs.write(dir .. \"/f\" .. n .. \".fifo\", \"again\")\n\
         end, { timeout = 1000 })\n\
         fiber.command(\"nop\", { timeout = 5000, run = function() return \"nop\" end })\n",
        clock.clone(),
    );
    let first = read_fifo(timer_fifo(&dir, "f1.fifo"));
    exec_call(&ext, "nop").expect("loading sets the timers");
    // Both timers come due 50 ms after load: await the park, which proves
    // the thread waits on the clock, before the advance.
    let due = clock.now() + Duration::from_millis(50);
    clock.advance_when_parked(
        Some(due),
        None,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    // The refused refresh ends the firing silently (`docs/extensions.md`:
    // a timer failure is reported nowhere); the `every` keeps firing.
    assert_eq!(
        next_line(
            &first,
            "the every after the refusal",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"again"
    );
}

// The acceptance case (`docs/extensions.md`, "Host calls"): an `after_tool`
// hook runs `host.exec` on a program that blocks until the test releases it,
// while a timer set in `init.lua` fires in the gap and the hook returns.

#[test]
fn a_timer_fires_while_a_hook_waits_on_host_exec() {
    let setup = Setup::new();
    let dir = setup.workspace();
    let init = format!(
        "local dir = '{}'\n\
         host.after(50, function()\n\
           host.fs.write(dir .. \"/tick.fifo\", \"x\")\n\
         end, {{ timeout = 1000 }})\n\
         fiber.hook(\"after_tool\", {{ timeout = 5000, on_failure = \"blocking\",\n\
           run = function(call)\n\
             host.fs.write(dir .. \"/started.fifo\", \"x\")\n\
             host.exec(\"sh\", {{\"-c\", \"read x < '\" .. dir .. \"/hook.fifo'\"}})\n\
           end }})\n",
        dir.display(),
    );
    install_lua(&setup, "acc", &json!({}), &init);
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let started = read_fifo(timer_fifo(&dir, "started.fifo"));
    let tick = read_fifo(timer_fifo(&dir, "tick.fifo"));
    // Created with no reader: the shell's read blocks until the test opens
    // the fifo for writing, holding the hook parked meanwhile.
    timer_fifo(&dir, "hook.fifo");
    let answered = ask(&session);
    // The hook runs first and parks in its exec; the timer comes due while
    // it waits and fires in the gap. The `started` fifo proves the hook
    // parked; awaiting the timer due proves the extension thread waits on
    // the clock before the advance. The exec's own parks use `GROUP_POLL`,
    // so the timer due names the thread's wait.
    assert_eq!(
        next_line(
            &started,
            "the parked hook",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    let due = clock.now() + Duration::from_millis(50);
    let parked = clock
        .mark_parked(due, fakes::Deadline::after(MUST_SUCCEED_WITHIN))
        .expect("the extension thread parks at the timer due");
    let parked = parked.threads();
    assert_eq!(
        parked.len(),
        1,
        "only the extension thread parks at the timer due"
    );
    let extension = parked.into_iter().next().expect("the extension thread");
    clock.advance_when_parked(
        Some(due),
        Some(extension),
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert_eq!(
        next_line(
            &tick,
            "the timer while the hook waits",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    // Releasing the shell ends the exec, and the hook returns unchanged.
    // Opening for writing blocks until the shell's read opens its reader:
    // on a worker under `MUST_SUCCEED_WITHIN`, so a run that never opens it fails the
    // test instead of hanging it.
    let hook_fifo = dir.join("hook.fifo");
    let (release_tx, release_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = std::fs::File::create(&hook_fifo).and_then(|mut released| {
            use std::io::Write as _;
            released.write_all(b"x\n")
        });
        match release_tx.send(result) {
            Ok(()) | Err(_) => {}
        }
    });
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&release_rx) {
        Ok(Ok(())) => {}
        Ok(Err(_)) => panic!("opening hook.fifo for writing"),
        Err(_) => panic!("waited {MUST_SUCCEED_WITHIN:?} for hook.fifo to release the hook"),
    }
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&answered) {
        Ok(answer) => assert_eq!(answer.outcome, AfterToolOutcome::Unchanged),
        Err(_) => panic!("the hook did not return within {MUST_SUCCEED_WITHIN:?}"),
    }
}

/// The child's marker: set, a test that signals every listed group runs its
/// body in this process, which holds no other test's group.
const CHILD: &str = "FIBER_EXTENSIONS_LUA_HOOKS_TEST_CHILD";

/// Runs the test `name` alone in a child process and asserts it passed:
/// `kill_every_group` reaches every group this process lists, so it runs
/// where no other test's group is listed.
#[allow(clippy::unwrap_used, reason = "a test helper; a failure is the test's")]
#[allow(clippy::panic, reason = "a test helper; a hang is the test's failure")]
#[track_caller]
fn in_child(name: &str) {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(child.wait_with_output().unwrap()));
    let Ok(output) = Deadline::after(MUST_SUCCEED_WITHIN).recv(&rx) else {
        fakes::within(
            "kill -KILL on the child",
            Deadline::after(MUST_SUCCEED_WITHIN),
            move || {
                drop(fakes::kill_pid(pid, "KILL"));
            },
        );
        panic!("waited {MUST_SUCCEED_WITHIN:?} for the child running {name}");
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{name} failed in its child: {stdout}"
    );
    assert!(
        stdout.contains("1 passed"),
        "the child ran exactly {name}: {stdout}"
    );
}

#[test]
fn kill_every_group_stops_a_hook_parked_on_a_long_exec() {
    if std::env::var_os(CHILD).is_none() {
        in_child("kill_every_group_stops_a_hook_parked_on_a_long_exec");
        return;
    }
    let setup = Setup::new();
    let dir = setup.workspace();
    let init = format!(
        "local dir = '{}'\n\
         fiber.hook(\"after_tool\", {{ timeout = 60000, on_failure = \"blocking\",\n\
           run = function(call)\n\
             host.exec(\"sh\", {{\"-c\", \"echo $$ > '\" .. dir .. \"/pid'; echo x > '\" .. dir .. \"/started.fifo'; exec sleep 600\"}})\n\
           end }})\n",
        dir.display(),
    );
    install_lua(&setup, "acc", &json!({}), &init);
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock);
    let started = read_fifo(timer_fifo(&dir, "started.fifo"));
    let answered = ask(&session);
    assert_eq!(
        next_line(
            &started,
            "the parked hook",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x\n"
    );
    // The pid file names the shell, whose pid is its group's id.
    let pid: u32 = std::fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid > 1);
    let watchdog = fakes::Watchdog::group(pid);
    group::kill_every_group();
    // The killed run ends the hook: its signal, not an error. The run
    // returns only once it has reaped the shell and seen the group empty,
    // so the probe below cannot meet an unreaped member.
    match Deadline::after(MUST_SUCCEED_WITHIN).recv(&answered) {
        Ok(_) => {}
        Err(_) => panic!("the hook did not return within {MUST_SUCCEED_WITHIN:?}"),
    }
    assert!(
        !fakes::within(
            "kill -0 on the group",
            Deadline::after(MUST_SUCCEED_WITHIN),
            move || fakes::kill_group(pid, "0").unwrap_or(true)
        ),
        "the exec group is gone after the kill"
    );
    watchdog.stand_down(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
}

// The lifecycle points under their timeouts, on the fake clock
// (`docs/extensions.md`, "When a hook fails" and "How an extension runs").

#[test]
fn a_blocking_turn_end_hook_past_its_timeout_fails() {
    let setup = Setup::new();
    let dir = install_lua(
        &setup,
        "a",
        &json!({}),
        &spinning_at("turn_end", "blocking", 50, "{ message = \"late\" }"),
    );
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let answer = timed_out(
        || ask_end(&session),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let ContextOutcome::Failed(failure) = answer.outcome else {
        panic!("the hook fails: {:?}", answer.outcome);
    };
    assert_eq!(failure.extension, "fiber.test/a");
    assert!(
        failure.message.contains("50 ms timeout"),
        "{}",
        failure.message
    );
}

#[test]
fn a_non_blocking_session_start_hook_past_its_timeout_adds_no_context() {
    let setup = Setup::new();
    let dir = install_lua(
        &setup,
        "a",
        &json!({}),
        &spinning_at(
            "session_start",
            "non-blocking",
            50,
            "{ context = \"late\" }",
        ),
    );
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let workspace = setup.workspace();
    let id = contract::SessionId::parse("s_0000000000004c1d").expect("valid session ID");
    let answer = timed_out(
        || ask_start(&session, workspace, id.clone()),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let ContextOutcome::Added(context) = answer.outcome else {
        panic!("the chain goes on: {:?}", answer.outcome);
    };
    assert!(context.is_empty(), "{context:?}");
    assert_eq!(answer.notices.len(), 1);
    assert_eq!(answer.notices[0].code, ErrorCode::HookFailed);
    assert_eq!(answer.notices[0].extension.as_deref(), Some("fiber.test/a"));
    assert!(
        answer.notices[0].message.contains("50 ms timeout"),
        "{}",
        answer.notices[0].message
    );
}

#[test]
fn a_blocking_before_model_call_hook_past_its_timeout_fails() {
    let setup = Setup::new();
    let dir = install_lua(
        &setup,
        "a",
        &json!({}),
        &spinning_at("before_model_call", "blocking", 50, "{ refuse = \"late\" }"),
    );
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let answer = timed_out(
        || ask_call(&session),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let CheckOutcome::Failed(failure) = answer.outcome else {
        panic!("the hook fails: {:?}", answer.outcome);
    };
    assert_eq!(failure.extension, "fiber.test/a");
    assert!(
        failure.message.contains("50 ms timeout"),
        "{}",
        failure.message
    );
}

/// A `turn_end` chain whose first hook holds in a fifo write: cancelling
/// while it holds and then releasing it never starts the second hook, and
/// the first hook's message is dropped.
#[test]
fn a_cancel_between_turn_end_hooks_drops_the_first_hooks_message() {
    held_turn_end("started.fifo");
}

#[test]
#[should_panic(expected = "turn_end answered: outcome")]
fn a_blocked_started_fifo_reports_the_turn_end_hooks_error() {
    held_turn_end("blocker/started.fifo");
}

/// The body both `turn_end` cancel tests share: the held hook writes
/// `started`, `"started.fifo"` on the normal path or
/// `"blocker/started.fifo"` past a regular file that fails the write,
/// while the reader always opens the real `started.fifo`.
#[allow(clippy::expect_used, reason = "a failure is the test's")]
#[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
fn held_turn_end(started: &str) {
    let setup = Setup::new();
    let dir = setup.workspace();
    let init = format!(
        "local dir = '{}'\n\
         fiber.hook(\"turn_end\", {{ timeout = 60000, on_failure = \"non-blocking\",\n\
           run = function(call)\n\
             require(\"go_hold\")\n\
             host.fs.write(dir .. \"/{started}\", \"x\")\n\
             host.fs.write(dir .. \"/release.fifo\", \"x\")\n\
             return {{ message = \"first\" }}\n\
           end }})\n\
         fiber.hook(\"turn_end\", {{ timeout = 60000, on_failure = \"non-blocking\",\n\
           run = function(call)\n\
             host.fs.write(dir .. \"/b_ran\", \"x\")\n\
             return {{ message = \"second\" }}\n\
           end }})\n",
        dir.display(),
    );
    let installed = install_lua(&setup, "hold", &json!({}), &init);
    let went = go_module(&installed, "hold");
    // The reader always opens the real `started.fifo`; on the blocked path
    // the hook writes to `blocker/started.fifo` past a regular file, so its
    // write fails while the reader blocks.
    timer_fifo(&dir, "started.fifo");
    if started != "started.fifo" {
        write(&dir.join("blocker"), "");
    }
    timer_fifo(&dir, "release.fifo");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock);
    let cancel = fakes::CancelToken::new();
    let (tx, rx) = mpsc::channel::<HeldArrival>();
    {
        let tx = tx.clone();
        let path = dir.join("started.fifo");
        std::thread::spawn(move || {
            let mut content = Vec::new();
            let result = std::fs::File::open(&path)
                .and_then(|mut file| std::io::Read::read_to_end(&mut file, &mut content));
            let line = match result {
                Ok(_) => content,
                Err(_) => Vec::new(),
            };
            match tx.send(HeldArrival::Line(line)) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            }
        });
    }
    {
        let tx = tx.clone();
        let asking = Arc::clone(&session);
        let signal = cancel.clone();
        std::thread::spawn(move || {
            let answer = asking.turn_end(&TurnEnd {
                reply: "Done.",
                cancel: &signal,
            });
            match tx.send(HeldArrival::Answer(answer)) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            }
        });
    }
    drop(tx);
    // The require proves the first hook started; the `started` fifo proves
    // it is held in its writes before the cancel lands.
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&went)
        .expect("waited for the hook to start");
    let wait = Deadline::after(MUST_SUCCEED_WITHIN);
    await_held_hook(&rx, &wait, "turn_end");
    cancel.cancel();
    assert_eq!(
        next_line(
            &read_fifo(dir.join("release.fifo")),
            "the released hook",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    let answer = match Deadline::after(MUST_SUCCEED_WITHIN).recv(&rx) {
        Ok(HeldArrival::Answer(answer)) => answer,
        Ok(HeldArrival::Line(line)) => {
            panic!("unexpected started line after the hold: {line:?}")
        }
        Err(_) => panic!("waited {MUST_SUCCEED_WITHIN:?} for the answer"),
    };
    let ContextOutcome::Added(context) = answer.outcome else {
        panic!("the cancel drops the messages: {:?}", answer.outcome);
    };
    assert!(context.is_empty(), "{context:?}");
    assert!(answer.notices.is_empty(), "{:?}", answer.notices);
    assert!(!dir.join("b_ran").exists(), "the second hook never started");
}

/// A `session_start` chain whose first hook holds in a fifo write: the same
/// cancel between its hooks drops the first hook's context.
#[test]
fn a_cancel_between_session_start_hooks_drops_the_first_hooks_context() {
    held_session_start("started.fifo");
}

#[test]
#[should_panic(expected = "session_start answered: outcome")]
fn a_blocked_started_fifo_reports_the_session_start_hooks_error() {
    held_session_start("blocker/started.fifo");
}

/// The body both `session_start` cancel tests share: the held hook writes
/// `started`, `"started.fifo"` on the normal path or
/// `"blocker/started.fifo"` past a regular file that fails the write,
/// while the reader always opens the real `started.fifo`.
#[allow(clippy::expect_used, reason = "a failure is the test's")]
#[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
fn held_session_start(started: &str) {
    let setup = Setup::new();
    let dir = setup.workspace();
    let init = format!(
        "local dir = '{}'\n\
         fiber.hook(\"session_start\", {{ timeout = 60000, on_failure = \"non-blocking\",\n\
           run = function(call)\n\
             require(\"go_hold\")\n\
             host.fs.write(dir .. \"/{started}\", \"x\")\n\
             host.fs.write(dir .. \"/release.fifo\", \"x\")\n\
             return {{ context = \"first\" }}\n\
           end }})\n\
         fiber.hook(\"session_start\", {{ timeout = 60000, on_failure = \"non-blocking\",\n\
           run = function(call)\n\
             host.fs.write(dir .. \"/b_ran\", \"x\")\n\
             return {{ context = \"second\" }}\n\
           end }})\n",
        dir.display(),
    );
    let installed = install_lua(&setup, "hold", &json!({}), &init);
    let went = go_module(&installed, "hold");
    // The reader always opens the real `started.fifo`; on the blocked path
    // the hook writes to `blocker/started.fifo` past a regular file, so its
    // write fails while the reader blocks.
    timer_fifo(&dir, "started.fifo");
    if started != "started.fifo" {
        write(&dir.join("blocker"), "");
    }
    timer_fifo(&dir, "release.fifo");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock);
    let id = contract::SessionId::parse("s_0000000000004c1d").expect("valid session ID");
    let workspace = dir.display().to_string();
    let cancel = fakes::CancelToken::new();
    let (tx, rx) = mpsc::channel::<HeldArrival>();
    {
        let tx = tx.clone();
        let path = dir.join("started.fifo");
        std::thread::spawn(move || {
            let mut content = Vec::new();
            let result = std::fs::File::open(&path)
                .and_then(|mut file| std::io::Read::read_to_end(&mut file, &mut content));
            let line = match result {
                Ok(_) => content,
                Err(_) => Vec::new(),
            };
            match tx.send(HeldArrival::Line(line)) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            }
        });
    }
    {
        let tx = tx.clone();
        let asking = Arc::clone(&session);
        let signal = cancel.clone();
        std::thread::spawn(move || {
            let answer = asking.session_start(&SessionStart {
                reason: StartReason::Start,
                session_id: &id,
                workspace: &workspace,
                cancel: &signal,
            });
            match tx.send(HeldArrival::Answer(answer)) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            }
        });
    }
    drop(tx);
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&went)
        .expect("waited for the hook to start");
    let wait = Deadline::after(MUST_SUCCEED_WITHIN);
    await_held_hook(&rx, &wait, "session_start");
    cancel.cancel();
    assert_eq!(
        next_line(
            &read_fifo(dir.join("release.fifo")),
            "the released hook",
            &Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        b"x"
    );
    let answer = match Deadline::after(MUST_SUCCEED_WITHIN).recv(&rx) {
        Ok(HeldArrival::Answer(answer)) => answer,
        Ok(HeldArrival::Line(line)) => {
            panic!("unexpected started line after the hold: {line:?}")
        }
        Err(_) => panic!("waited {MUST_SUCCEED_WITHIN:?} for the answer"),
    };
    let ContextOutcome::Added(context) = answer.outcome else {
        panic!("the cancel drops the contexts: {:?}", answer.outcome);
    };
    assert!(context.is_empty(), "{context:?}");
    assert!(answer.notices.is_empty(), "{:?}", answer.notices);
    assert!(!dir.join("b_ran").exists(), "the second hook never started");
}

/// Asks the `before_compaction` hooks about a short conversation, on its own
/// thread. The cancel never fires, so the chain runs every hook.
fn ask_compaction(session: &Arc<SessionExtensions>) -> mpsc::Receiver<BeforeCompactionAnswer> {
    let (tx, rx) = mpsc::channel();
    let session = Arc::clone(session);
    std::thread::spawn(move || {
        let cancel = fakes::CancelToken::new();
        let conversation = vec![Input::User {
            text: "hi".into(),
            images: Vec::new(),
        }];
        let answer = session.before_compaction(&BeforeCompaction {
            trigger: CompactionTrigger::Auto,
            instructions: None,
            conversation: &conversation,
            cancel: &cancel,
        });
        match tx.send(answer) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    rx
}

#[test]
fn a_blocking_before_compaction_hook_past_its_timeout_fails() {
    let setup = Setup::new();
    let dir = install_lua(
        &setup,
        "a",
        &json!({}),
        &spinning_at("before_compaction", "blocking", 50, "{ note = \"late\" }"),
    );
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let answer = timed_out(
        || ask_compaction(&session),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let BeforeCompactionOutcome::Failed(failure) = answer.outcome else {
        panic!("the hook fails: {:?}", answer.outcome);
    };
    assert_eq!(failure.extension, "fiber.test/a");
    assert!(
        failure.message.contains("50 ms timeout"),
        "{}",
        failure.message
    );
}

#[test]
fn a_non_blocking_before_compaction_hook_past_its_timeout_is_dropped() {
    let setup = Setup::new();
    let dir = install_lua(
        &setup,
        "a",
        &json!({}),
        &spinning_at(
            "before_compaction",
            "non-blocking",
            50,
            "{ note = \"late\" }",
        ),
    );
    install_lua(
        &setup,
        "b",
        &json!({}),
        "fiber.hook(\"before_compaction\", { timeout = 1000, on_failure = \"blocking\",\n\
           run = function(call) return { note = (call.note or \"none\") .. \"|b\" } end })\n",
    );
    let went = go_module(&dir, "spin");
    let clock = FakeClock::new();
    let session = load(&setup, &[], clock.clone());
    let answer = timed_out(
        || ask_compaction(&session),
        &clock,
        &went,
        Duration::from_millis(50),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let BeforeCompactionOutcome::Note { text, extension } = answer.outcome else {
        panic!("the chain goes on: {:?}", answer.outcome);
    };
    assert_eq!(text, "none|b");
    assert_eq!(extension, "fiber.test/b");
    assert_eq!(answer.notices.len(), 1);
    assert_eq!(answer.notices[0].code, ErrorCode::HookFailed);
    assert_eq!(answer.notices[0].extension.as_deref(), Some("fiber.test/a"));
    assert!(
        answer.notices[0].message.contains("50 ms timeout"),
        "{}",
        answer.notices[0].message
    );
    // The hook stopped the loop and left the VM up: the next call runs it.
    let again = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&ask_compaction(&session))
        .expect("waited for the second answer");
    let BeforeCompactionOutcome::Note { text, extension } = again.outcome else {
        panic!("the hook runs again: {:?}", again.outcome);
    };
    assert_eq!(text, "late|b");
    assert_eq!(extension, "fiber.test/b");
    assert!(again.notices.is_empty(), "{:?}", again.notices);
}
