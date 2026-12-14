//! Tests for `start`: workspace checks, the wait for `run/<id>`, the
//! process that exits first, and the `content` handshake.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use contract::ErrorCode;
use contract::clock::Clock;
use contract::{CommandId, SessionId};
use serde_json::{Value, json};

use super::*;
use crate::connection::Hub;
use crate::fake::{FakeStarter, Handshake, failure};
use crate::{Started, Starter};
use fakes::Deadline;

/// One named deadline per wait: `start` answers before it.
const DEADLINE: Duration = Duration::from_secs(30);

/// The handshake tests' wall-clock deadline: under ten seconds, below the
/// twenty a stuck acknowledgement would hang, so a mutant that never
/// matches the ack fails here instead of at the harness.
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);

struct Temp {
    dir: PathBuf,
    #[expect(dead_code, reason = "Drop removes the directory")]
    held: fakes::TempDir,
    clock: Arc<fakes::clock::FakeClock>,
}

impl Temp {
    fn new() -> Self {
        let (held, dir) = crate::testkit::home("hs");
        support::private_fs::normalize_private_dir(&dir).unwrap();
        Self {
            dir,
            held,
            clock: fakes::clock::FakeClock::new(),
        }
    }

    fn hub(&self, starter: FakeStarter) -> Hub {
        self.hub_with(starter)
    }

    fn hub_with(&self, starter: impl crate::Starter + 'static) -> Hub {
        let clock = Arc::clone(&self.clock);
        let timed: Arc<dyn Clock> = clock;
        crate::testkit::hub(&self.dir, Arc::new(starter), timed)
    }

    fn workspace(&self) -> String {
        let workspace = self.dir.join("w");
        fs::create_dir_all(&workspace).unwrap();
        workspace.to_string_lossy().into_owned()
    }
}

/// A starter that writes one exact final exit event before returning an
/// already-exited process, as the session does before the hub reads its log.
struct LoggedExitStarter {
    home: PathBuf,
    inner: FakeStarter,
    raw: Arc<std::sync::Mutex<Option<String>>>,
}

impl LoggedExitStarter {
    fn new(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            inner: FakeStarter::exit_with(
                home,
                failure(
                    ErrorCode::McpRequiredServerFailed,
                    "The required MCP server failed to start.",
                ),
            ),
            raw: Arc::new(std::sync::Mutex::new(None)),
        }
    }
}

impl Starter for LoggedExitStarter {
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
    ) -> io::Result<Box<dyn Started>> {
        let raw = format!(
            r#"{{ "kind" : "fiber_exited", "seq" : 1, "session_id" : "{}", "ts" : 2, "schema_version" : 1, "payload" : {{ "exit_code" : 1, "usage" : {{ "tokens" : {{ "input" : 0, "cache_read" : 0, "cache_write" : {{}}, "output" : 0 }}, "cost" : 0.0, "subscription_cost" : 0.0 }}, "error" : {{ "code" : "mcp_required_server_failed", "message" : "The required MCP server failed to start." }} }} }}"#,
            id.as_str()
        );
        let dir = self
            .home
            .join("projects")
            .join("-w")
            .join("sessions")
            .join(id.as_str());
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("events.jsonl"),
            format!(
                "{}\n{raw}\n",
                crate::testkit::started_line(id.as_str(), &workspace.to_string_lossy(), None)
            ),
        )?;
        *support::lock(&self.raw) = Some(raw);
        Starter::start(
            &self.inner,
            id,
            workspace,
            model,
            overrides,
            env,
            worktree,
            continues,
            supervised,
        )
    }

    fn resume(
        &self,
        id: &SessionId,
        workspace: &Path,
        credential: Option<&str>,
    ) -> io::Result<Box<dyn Started>> {
        Starter::resume(&self.inner, id, workspace, credential)
    }

    fn rewind(
        &self,
        id: &SessionId,
        workspace: &Path,
        from: &SessionId,
    ) -> io::Result<Box<dyn Started>> {
        Starter::rewind(&self.inner, id, workspace, from)
    }
}

fn is_hex_id(id: &str) -> bool {
    id.len() == 18
        && id.starts_with("s_")
        && id.bytes().skip(2).all(|byte| byte.is_ascii_hexdigit())
}

/// Runs `start` on a thread: calling code that blocks is a wait, so the
/// test receives its result with a wall-clock deadline.
#[track_caller]
fn started(
    hub: Hub,
    workspace: String,
    model: Option<String>,
    worktree: bool,
    content: Option<Value>,
) -> Outcome {
    started_before(hub, workspace, model, worktree, content, DEADLINE)
}

/// Receives `start`'s answer with the deadline, failing at the caller's
/// line.
#[track_caller]
fn started_before(
    hub: Hub,
    workspace: String,
    model: Option<String>,
    worktree: bool,
    content: Option<Value>,
    deadline: Duration,
) -> Outcome {
    let (done_tx, done_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-start".to_owned())
        .spawn(move || {
            let outcome = run_with_pre_session_exit(
                &hub,
                &CommandId("c_start".to_owned()),
                &workspace,
                model.as_deref(),
                &[],
                &[],
                worktree,
                content.as_ref(),
                None,
                false,
                None,
            );
            done_tx.send(outcome).unwrap_or(());
        })
        .unwrap();
    Deadline::after(deadline)
        .recv(&done_rx)
        .expect("start answers before its deadline")
}

/// Runs `start` with `continues` on a thread: calling code that blocks
/// is a wait, so the test receives its result with a wall-clock
/// deadline.
#[track_caller]
fn started_with_continues(hub: Hub, workspace: String, continues: Option<SessionId>) -> Outcome {
    let (done_tx, done_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-start".to_owned())
        .spawn(move || {
            let outcome = run_with_pre_session_exit(
                &hub,
                &CommandId("c_start".to_owned()),
                &workspace,
                None,
                &[],
                &[],
                false,
                None,
                continues.as_ref(),
                false,
                None,
            );
            done_tx.send(outcome).unwrap_or(());
        })
        .unwrap();
    Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("start answers before its deadline")
}

/// The old session the `continues` tests name.
const OLD: &str = "s_aaaaaaaaaaaaaaaa";

/// A session id that is never the old session, for the self-naming check.
fn other() -> SessionId {
    SessionId::parse(("s_bbbbbbbbbbbbbbbb".to_owned()).as_str()).expect("canonical session ID")
}

#[test]
fn a_start_forwards_the_logged_final_exit_before_its_rejection() {
    let temp = Temp::new();
    let starter = LoggedExitStarter::new(&temp.dir);
    let raw = Arc::clone(&starter.raw);
    let hub = temp.hub_with(starter);
    let workspace = temp.workspace();
    let (line_tx, line_rx) = mpsc::channel();

    let outcome = run_with_pre_session_exit(
        &hub,
        &CommandId("c_start".to_owned()),
        &workspace,
        None,
        &[],
        &[],
        false,
        None,
        None,
        false,
        Some(Box::new(move |line| {
            line_tx.send(line).unwrap_or(());
        })),
    );

    let Outcome::Rejected(refused) = outcome else {
        panic!("the process exits before binding");
    };
    assert_eq!(refused.code, ErrorCode::McpRequiredServerFailed);
    let expected = support::lock(&raw)
        .clone()
        .expect("the starter wrote the final log line");
    let forwarded = Deadline::after(DEADLINE)
        .recv(&line_rx)
        .expect("the logged final event reaches the callback");
    assert_eq!(
        forwarded,
        format!("{expected}\n"),
        "the callback preserves the log bytes"
    );
}

#[test]
fn a_start_without_a_logged_exit_keeps_its_rejection_fallback() {
    let temp = Temp::new();
    let hub = temp.hub(FakeStarter::exit_with(
        &temp.dir,
        failure(ErrorCode::IoFailed, "the session exited without a log"),
    ));
    let workspace = temp.workspace();
    let (line_tx, line_rx) = mpsc::channel();
    let outcome = run_with_pre_session_exit(
        &hub,
        &CommandId("c_start".to_owned()),
        &workspace,
        None,
        &[],
        &[],
        false,
        None,
        None,
        false,
        Some(Box::new(move |line| {
            line_tx.send(line).unwrap_or(());
        })),
    );

    let Outcome::Rejected(refused) = outcome else {
        panic!("the process exits before binding");
    };
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert!(matches!(
        line_rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn the_logged_exit_lookup_does_not_skip_a_final_other_or_malformed_line() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let session = SessionId::parse(OLD).expect("canonical session ID");
    let session_dir = temp
        .dir
        .join("projects")
        .join("-w")
        .join("sessions")
        .join(OLD);
    fs::create_dir_all(&session_dir).unwrap();
    let started = crate::testkit::started_line(OLD, &workspace, None);
    let exit = json!({
        "kind": "fiber_exited",
        "seq": 1,
        "session_id": OLD,
        "ts": 2,
        "schema_version": contract::SCHEMA_VERSION,
        "payload": {},
    });
    let later = json!({
        "kind": "turn_started",
        "seq": 2,
        "session_id": OLD,
        "ts": 3,
        "schema_version": contract::SCHEMA_VERSION,
        "payload": {},
    });

    fs::write(
        session_dir.join("events.jsonl"),
        format!("{started}\n{exit}\n{later}\n"),
    )
    .unwrap();
    assert_eq!(
        crate::resume::last_fiber_exited_line(&temp.dir, &session),
        None,
        "a final other event must not reveal an earlier exit"
    );

    fs::write(
        session_dir.join("events.jsonl"),
        format!("{started}\n{exit}\n{{malformed}}\n"),
    )
    .unwrap();
    assert_eq!(
        crate::resume::last_fiber_exited_line(&temp.dir, &session),
        None,
        "a malformed final line must not reveal an earlier exit"
    );
}

#[test]
fn a_start_admitted_before_the_store_binds_then_the_next_is_refused() {
    let temp = Temp::new();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let workspace = temp.workspace();
    let Outcome::Accepted { session_id, .. } = run_with_pre_session_exit(
        &hub,
        &CommandId("c_first".to_owned()),
        &workspace,
        None,
        &[],
        &[],
        false,
        None,
        None,
        false,
        None,
    ) else {
        panic!("the start admitted before the store binds");
    };
    assert!(
        temp.dir.join("run").join(session_id.as_str()).exists(),
        "the admitted start bound its socket"
    );
    hub.sessions_stopping.store(true, Ordering::SeqCst);
    let Outcome::Rejected(refused) = run_with_pre_session_exit(
        &hub,
        &CommandId("c_second".to_owned()),
        &workspace,
        None,
        &[],
        &[],
        false,
        None,
        None,
        false,
        None,
    ) else {
        panic!("the start after the store is refused");
    };
    assert_eq!(refused, crate::connection::stopping());
    // Only the admitted start ran a process.
    assert_eq!(starter.started_continues().len(), 1);
    assert_eq!(hub.inflight_binds.load(Ordering::SeqCst), 0);
}

#[test]
fn a_continues_naming_the_new_session_is_invalid_arguments() {
    let temp = Temp::new();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    // No log for the new session: the self check fires before any log
    // is read, so a missing log still refuses `invalid_arguments`.
    let workspace = temp.workspace();
    let new = other();
    let Err(Outcome::Rejected(refused)) = check_continues(&hub, &new, &workspace, &new) else {
        panic!("a session continuing itself is refused");
    };
    assert_eq!(refused.code, ErrorCode::InvalidArguments);
    assert!(
        refused.message.contains(new.as_str()),
        "the refusal names the session: {}",
        refused.message
    );
    assert!(starter.started_continues().is_empty());
    assert!(starter.started_worktrees().is_empty());
}

#[test]
fn an_accepted_continues_reaches_the_starter() {
    let temp = Temp::new();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let workspace = temp.workspace();
    crate::testkit::write_log_with_worktree(&temp.dir, OLD, &workspace, &workspace);
    let outcome = started_with_continues(
        hub,
        workspace,
        Some(SessionId::parse((OLD.to_owned()).as_str()).expect("canonical session ID")),
    );
    let Outcome::Accepted { session_id, .. } = outcome else {
        panic!("a known worktree session is continued");
    };
    assert!(is_hex_id(session_id.as_str()));
    assert_eq!(
        starter.started_continues(),
        [Some(
            SessionId::parse((OLD.to_owned()).as_str()).expect("canonical session ID")
        )]
    );
}

#[test]
fn a_bad_workspace_answers_before_continues_is_checked() {
    let temp = Temp::new();
    let starter = FakeStarter::hang(&temp.dir);
    let hub = temp.hub(starter.clone());
    let outcome = started_with_continues(
        hub,
        "relative/path".to_owned(),
        Some(SessionId::parse((OLD.to_owned()).as_str()).expect("canonical session ID")),
    );
    let Outcome::Rejected(refused) = outcome else {
        panic!("a relative workspace is rejected");
    };
    assert_eq!(refused.code, ErrorCode::InvalidArguments);
    assert_eq!(refused.message, "The workspace is not an absolute path.");
    assert!(starter.started_continues().is_empty());
}

#[test]
fn a_relative_workspace_is_invalid_arguments() {
    let temp = Temp::new();
    let hub = temp.hub(FakeStarter::hang(&temp.dir));
    let outcome = started(hub, "relative/path".to_owned(), None, false, None);
    let Outcome::Rejected(refused) = outcome else {
        panic!("a relative workspace is rejected");
    };
    assert_eq!(refused.code, ErrorCode::InvalidArguments);
}

#[test]
fn a_workspace_that_is_no_directory_is_invalid_arguments() {
    let temp = Temp::new();
    fs::write(temp.dir.join("file"), b"x").unwrap();
    for workspace in [
        "/absent/fiber-hub-test".to_owned(),
        temp.dir.join("file").display().to_string(),
    ] {
        let outcome = started(
            temp.hub(FakeStarter::hang(&temp.dir)),
            workspace.clone(),
            None,
            false,
            None,
        );
        let Outcome::Rejected(refused) = outcome else {
            panic!("{workspace} is rejected");
        };
        assert_eq!(refused.code, ErrorCode::InvalidArguments);
    }
}

#[test]
fn an_accepted_start_mints_a_session_id_and_binds_its_socket() {
    let temp = Temp::new();
    let hub = temp.hub(FakeStarter::bind_and_hold(&temp.dir));
    let workspace = temp.workspace();
    let outcome = started(hub, workspace, None, false, None);
    let Outcome::Accepted { session_id, first } = outcome else {
        panic!("the start is accepted");
    };
    assert!(first.is_none(), "a start without content holds no prompt");
    assert!(is_hex_id(session_id.as_str()));
    assert!(temp.dir.join("run").join(session_id.as_str()).exists());
}

#[test]
fn worktree_reaches_the_starter() {
    let temp = Temp::new();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let workspace = temp.workspace();
    let outcome = started(temp.hub(starter.clone()), workspace, None, true, None);
    let Outcome::Accepted { .. } = outcome else {
        panic!("the start is accepted");
    };
    assert_eq!(starter.started_worktrees(), [true]);
}

#[test]
fn a_session_that_exits_first_rejects_with_its_fiber_exited() {
    let temp = Temp::new();
    let exited = failure(ErrorCode::NoModel, "No model is configured.");
    let hub = temp.hub(FakeStarter::exit_with(&temp.dir, exited));
    let workspace = temp.workspace();
    let outcome = started(hub, workspace, None, false, None);
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start is rejected");
    };
    assert_eq!(refused.code, ErrorCode::NoModel);
    assert_eq!(refused.message, "No model is configured.");
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(log.contains("cause=child_no_model."), "{log}");
}

#[test]
fn a_start_that_exits_without_a_report_logs_ack_cause() {
    const DETAIL: &str = "private starter detail";
    let temp = Temp::new();
    let hub = temp.hub(FakeStarter::exit_unreported(&temp.dir));
    let outcome = started(hub, temp.workspace(), None, false, None);
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start without an exit report is rejected");
    };
    assert_eq!(refused.code, ErrorCode::IoFailed);
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(log.contains("cause=ack."), "{log}");
    assert!(!log.contains(DETAIL), "no starter detail in the log: {log}");
}

/// A start that times out kills its starter: the stop arriving just
/// after the timeout must find the child already dead, so it can never
/// bind after the stop's scans and escape shutdown.
#[test]
fn a_start_that_times_out_kills_its_starter() {
    let temp = Temp::new();
    let starter = FakeStarter::hang(&temp.dir);
    let hub = temp.hub(starter.clone());
    let workspace = temp.workspace();
    let Outcome::Rejected(refused) = run_with_pre_session_exit(
        &hub,
        &CommandId("c_start".to_owned()),
        &workspace,
        None,
        &[],
        &[],
        false,
        None,
        None,
        false,
        None,
    ) else {
        panic!("the start that binds nothing is rejected");
    };
    assert_eq!(refused.code, ErrorCode::IoFailed);
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(
        log.contains("cause=timed_out child_alive=true elapsed_ms=30000."),
        "{log}"
    );
    hub.request_stop();
    // Exactly the timed-out session dies; a live child would bind its
    // socket after the scans below, escaping the stop.
    let kills = starter.kills();
    assert_eq!(kills.len(), 1, "the timed-out start kills its starter");
    for id in &kills {
        assert!(
            !temp.dir.join("run").join(id.as_str()).exists(),
            "the killed starter never binds"
        );
    }
}

#[test]
fn a_session_that_neither_binds_nor_exits_is_rejected_io_failed() {
    let temp = Temp::new();
    let hub = temp.hub(FakeStarter::hang(&temp.dir));
    let workspace = temp.workspace();
    let outcome = started(hub, workspace, None, false, None);
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start is rejected");
    };
    assert_eq!(refused.code, ErrorCode::IoFailed);
    // The waitout lasts the whole deadline: returning at once would fail
    // the start before the session could bind.
    assert!(temp.clock.now() >= temp.clock.origin() + START_DEADLINE);
}

#[test]
fn an_unreachable_socket_error_fails_without_retrying() {
    let temp = Temp::new();
    // `run/` is a file, so connecting fails before any bind: not a missing
    // socket, so there is nothing to wait for.
    fs::write(temp.dir.join("run"), b"x").unwrap();
    let hub = temp.hub(FakeStarter::hang(&temp.dir));
    let workspace = temp.workspace();
    let outcome = started(hub, workspace, None, false, None);
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start is rejected");
    };
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert!(temp.clock.now() < temp.clock.origin() + START_DEADLINE);
}

/// A starter that fails with `message` as its io error text.
struct FailStarter {
    message: String,
}

impl crate::Starter for FailStarter {
    fn start(
        &self,
        _id: &SessionId,
        _workspace: &Path,
        _model: Option<&str>,
        _overrides: &[&str],
        _env: &[&str],
        _worktree: bool,
        _continues: Option<&SessionId>,
        _supervised: bool,
    ) -> io::Result<Box<dyn crate::Started>> {
        Err(io::Error::other(self.message.clone()))
    }

    fn resume(
        &self,
        _id: &SessionId,
        _workspace: &Path,
        _credential: Option<&str>,
    ) -> io::Result<Box<dyn crate::Started>> {
        Err(io::Error::other(self.message.clone()))
    }

    fn rewind(
        &self,
        _id: &SessionId,
        _workspace: &Path,
        _from: &SessionId,
    ) -> io::Result<Box<dyn crate::Started>> {
        Err(io::Error::other(self.message.clone()))
    }
}

#[test]
fn a_starter_error_keeps_its_detail_out_of_the_log() {
    const SECRET: &str = "the-volume-of-the-meeting-room";
    let temp = Temp::new();
    let starter = FailStarter {
        message: format!("starter blew up on {SECRET}."),
    };
    let hub = temp.hub_with(starter);
    let workspace = temp.workspace();
    let outcome = started(hub, workspace, Some(SECRET.to_owned()), false, None);
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start is rejected");
    };
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert!(
        refused.message.contains(SECRET),
        "the client keeps the starter detail"
    );
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(log.contains("\"code\":\"io_failed\""));
    assert!(log.contains("could not start: cause=spawn."));
    assert!(!log.contains(SECRET), "no starter text in the log");
}

#[test]
fn an_unexpected_connect_error_keeps_its_detail_out_of_the_log() {
    const SECRET: &str = "the-volume-of-the-meeting-room";
    let temp = Temp::new();
    // `run/` is a file, so connecting fails NotADirectory on every
    // platform: not a missing socket, so there is nothing to wait for.
    // The workspace name plants a path secret the log must never hold.
    fs::write(temp.dir.join("run"), b"x").unwrap();
    let workspace = temp.dir.join(format!("w-{SECRET}"));
    fs::create_dir_all(&workspace).unwrap();
    let hub = temp.hub(FakeStarter::hang(&temp.dir));
    let outcome = started(
        hub,
        workspace.to_string_lossy().into_owned(),
        Some(SECRET.to_owned()),
        false,
        None,
    );
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start is rejected");
    };
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert!(
        refused.message.contains("could not start:"),
        "the client keeps the connect detail"
    );
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(log.contains("\"code\":\"io_failed\""));
    assert!(log.contains("cause=bind_failed."));
    assert!(!log.contains(SECRET), "no path or model text in the log");
    let detail = refused.message.split_once(": ").unwrap().1;
    assert!(
        !log.contains(detail),
        "no OS connect detail in the log: {detail}"
    );
}

#[test]
fn a_failed_start_logs_the_code_and_a_fixed_sentence() {
    let temp = Temp::new();
    let exited = failure(ErrorCode::NoModel, "No model is configured.");
    let hub = temp.hub(FakeStarter::exit_with(&temp.dir, exited));
    let workspace = temp.workspace();
    let outcome = started(hub, workspace, None, false, None);
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start is rejected");
    };
    assert_eq!(refused.code, ErrorCode::NoModel);
    assert_eq!(refused.message, "No model is configured.");
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(log.contains("\"code\":\"no_model\""));
    assert!(!log.contains("No model is configured."));
}

#[test]
fn an_exited_failure_keeps_session_text_out_of_the_log() {
    const SECRET: &str = "the-volume-of-the-meeting-room";
    let temp = Temp::new();
    let exited = failure(ErrorCode::NoModel, &format!("No model for {SECRET}."));
    let hub = temp.hub(FakeStarter::exit_with(&temp.dir, exited));
    let workspace = temp.workspace();
    let outcome = started(hub, workspace, Some(SECRET.to_owned()), false, None);
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start is rejected");
    };
    assert_eq!(refused.code, ErrorCode::NoModel);
    assert!(
        refused.message.contains(SECRET),
        "the client keeps what the session said"
    );
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(log.contains("\"code\":\"no_model\""));
    assert!(!log.contains(SECRET), "no session text in the log");
}

#[test]
fn session_started_keeps_workspace_and_model_out_of_the_log() {
    const SECRET: &str = "the-volume-of-the-meeting-room";
    let temp = Temp::new();
    let hub = temp.hub(FakeStarter::bind_and_hold(&temp.dir));
    let workspace = temp.dir.join(format!("w-{SECRET}"));
    fs::create_dir_all(&workspace).unwrap();
    let outcome = started(
        hub,
        workspace.to_string_lossy().into_owned(),
        Some(SECRET.to_owned()),
        false,
        None,
    );
    let Outcome::Accepted { .. } = outcome else {
        panic!("the start is accepted");
    };
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(log.contains("\"code\":\"session_started\""));
    assert!(
        !log.contains(SECRET),
        "no workspace or model text in the log"
    );
}

fn accepting() -> Handshake {
    Handshake {
        accept: true,
        code: String::new(),
        message: String::new(),
    }
}

/// Runs `start` with `content` on a thread and returns the hub and the
/// held first prompt.
#[track_caller]
fn held(temp: &Temp, starter: FakeStarter, content: &Value) -> (Arc<Hub>, Box<Held>) {
    let hub = Arc::new(temp.hub(starter));
    let workspace = temp.workspace();
    let (done_tx, done_rx) = mpsc::channel();
    let running = Arc::clone(&hub);
    let content = content.clone();
    thread::Builder::new()
        .name("hub-test-start".to_owned())
        .spawn(move || {
            let outcome = run_with_pre_session_exit(
                &running,
                &CommandId("c_start".to_owned()),
                &workspace,
                None,
                &[],
                &[],
                false,
                Some(&content),
                None,
                false,
                None,
            );
            done_tx.send(outcome).unwrap_or(());
        })
        .unwrap();
    let outcome = Deadline::after(HANDSHAKE_DEADLINE)
        .recv(&done_rx)
        .expect("start answers before its deadline");
    let Outcome::Accepted {
        first: Some(held), ..
    } = outcome
    else {
        panic!("the start is accepted with its prompt held");
    };
    (hub, held)
}

/// Sends the held prompt on a thread, within the handshake deadline.
#[track_caller]
fn prompted(hub: Arc<Hub>, held: Held) -> Result<(), Outcome> {
    let (done_tx, done_rx) = mpsc::channel();
    thread::Builder::new()
        .name("hub-test-prompt".to_owned())
        .spawn(move || done_tx.send(prompt(held, &hub)).unwrap_or(()))
        .unwrap();
    Deadline::after(HANDSHAKE_DEADLINE)
        .recv(&done_rx)
        .expect("the prompt is answered before its deadline")
}

#[test]
fn content_is_held_until_the_hub_sends_it() {
    let temp = Temp::new();
    let starter = FakeStarter::with_handshake(&temp.dir, accepting());
    let content = json!([{"type": "text", "text": "hi"}]);
    let (hub, held) = held(&temp, starter.clone(), &content);
    let received = starter.received();
    assert_eq!(received.len(), 1, "only the subscription before the answer");
    let subscribe: Value = serde_json::from_str(&received[0]).unwrap();
    assert_eq!(subscribe.get("command"), Some(&json!("subscribe")));
    assert_eq!(subscribe.get("args"), Some(&json!({"level": "summary"})));
    assert!(prompted(hub, *held).is_ok());
    let received = starter.received();
    assert_eq!(received.len(), 2);
    let prompt: Value = serde_json::from_str(&received[1]).unwrap();
    assert_eq!(prompt.get("command"), Some(&json!("prompt")));
    assert_eq!(
        prompt.get("args").and_then(|args| args.get("content")),
        Some(&content)
    );
}

#[test]
fn a_rejected_first_prompt_returns_the_session_code() {
    let temp = Temp::new();
    let starter = FakeStarter::with_handshake(
        &temp.dir,
        Handshake {
            accept: false,
            code: "invalid_arguments".to_owned(),
            message: "The prompt is empty.".to_owned(),
        },
    );
    let content = json!([{"type": "text", "text": "hi"}]);
    let (hub, held) = held(&temp, starter, &content);
    let Err(Outcome::Rejected(refused)) = prompted(hub, *held) else {
        panic!("the prompt is rejected");
    };
    assert_eq!(refused.code, ErrorCode::InvalidArguments);
    assert_eq!(refused.message, "The prompt is empty.");
}

#[test]
fn a_rejected_first_prompt_keeps_session_text_out_of_the_log() {
    const SECRET: &str = "the-volume-of-the-meeting-room";
    let temp = Temp::new();
    let starter = FakeStarter::with_handshake(
        &temp.dir,
        Handshake {
            accept: false,
            code: "invalid_arguments".to_owned(),
            message: format!("The prompt {SECRET} is empty."),
        },
    );
    let content = json!([{"type": "text", "text": SECRET}]);
    let (hub, held) = held(&temp, starter, &content);
    let session = held.id.as_str().to_owned();
    let Err(Outcome::Rejected(refused)) = prompted(hub, *held) else {
        panic!("the prompt is rejected");
    };
    assert_eq!(refused.code, ErrorCode::InvalidArguments);
    assert!(
        refused.message.contains(SECRET),
        "the result keeps what the session said"
    );
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    assert!(!log.contains(SECRET), "no prompt text in the log");
    let line = log
        .lines()
        .find(|line| line.contains("first prompt"))
        .expect("the rejection is logged");
    assert!(line.contains("\"code\":\"invalid_arguments\""));
    assert!(line.contains(&session), "the line names the session");
    assert!(line.contains("c_start"), "the line names the start command");
}

#[test]
fn a_session_gone_before_the_first_prompt_logs_io_failed() {
    let temp = Temp::new();
    let starter = FakeStarter::with_handshake(&temp.dir, accepting());
    let content = json!([{"type": "text", "text": "hi"}]);
    let (hub, held) = held(&temp, starter.clone(), &content);
    let session = held.id.clone();
    assert!(starter.stop(&session, HANDSHAKE_DEADLINE));
    let Err(Outcome::Rejected(refused)) = prompted(hub, *held) else {
        panic!("the prompt is not taken");
    };
    assert_eq!(refused.code, ErrorCode::IoFailed);
    let log = fs::read_to_string(temp.dir.join("logs").join("hub.log")).unwrap();
    let line = log
        .lines()
        .find(|line| line.contains("did not take the first prompt of command c_start."))
        .expect("the lost prompt is logged");
    assert!(line.contains("\"code\":\"io_failed\""));
    assert!(line.contains(session.as_str()));
}

#[test]
fn a_start_whose_session_rejects_the_summary_subscribe_is_rejected_with_its_code() {
    let temp = Temp::new();
    // Every command, `subscribe` too, is answered `closing`: the hub's own
    // summary subscription is rejected at once.
    let hub = temp.hub(FakeStarter::closing_every_command(&temp.dir));
    let workspace = temp.workspace();
    let content = json!([{"type": "text", "text": "hi"}]);
    let outcome = started(hub, workspace, None, false, Some(content));
    let Outcome::Rejected(refused) = outcome else {
        panic!("the start is rejected with the session's answer");
    };
    assert_eq!(refused.code, ErrorCode::Closing);
    assert_eq!(refused.message, "The session is closing.");
    // Fast-fail: the rejection answers at once, with no clock wait.
    assert!(
        temp.clock.now() < temp.clock.origin() + START_DEADLINE,
        "no clock wait on a rejected subscription"
    );
}
