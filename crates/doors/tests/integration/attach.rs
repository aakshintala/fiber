//! `doors::attach` through its public API (`docs/testing.md`, "Levels"): a
//! client on a running session's socket that prints only its own turn.
//!
//! Every wait in this file has a named deadline: `attach` runs on a helper
//! thread and its result is awaited with `Deadline::after(DEADLINE)`, so a hung
//! attach fails the test instead of hanging it, and the session's inbox
//! thread and close are bounded the same way.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use support::*;

use ::support::mint;
use contract::events::EventKind;
use contract::events::{
    Clients, Empty, Event, FiberExited, InputItem, TurnCompleted, TurnOutcome, TurnStarted,
};
use contract::inbox::{Ack, Delivery, Rejection};
use contract::shapes::{ContentPart, Failure, Origin, Sender, Tokens, Usage};
use contract::{CommandId, ErrorCode, SCHEMA_VERSION, SessionId, TurnId};
use doors::{Session, SessionError, attach, failure};
use fakes::Deadline;
use log::Log;
use serde_json::Value;

/// Runs `session` with `behave` on its inbox, on a thread, while the
/// test attaches. Returns what the inbox thread sends back, bounded by
/// [`DEADLINE`]: a hung loop fails the test instead of hanging it.
fn run(
    session: Session,
    behave: impl FnOnce(Receiver<Delivery>) -> Result<(), Failure> + Send + 'static,
) -> Receiver<(Result<(), Failure>, Session)> {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let ran = session.run(Vec::new(), Arc::new(|| false), behave);
        match done.send((ran, session)) {
            Ok(()) | Err(_) => {}
        }
    });
    finished
}

/// Takes the inbox thread's result within [`DEADLINE`], then closes the
/// session on a thread, bounded the same way. `log` moves in so the last
/// handle drops: [`Session::close`] joins the printer, which wakes only
/// once the log is gone.
#[track_caller]
fn close(log: Arc<Log>, inbox: Receiver<(Result<(), Failure>, Session)>) -> Result<(), Failure> {
    let (ran, session) = Deadline::after(DEADLINE)
        .recv(&inbox)
        .expect("waited for the inbox thread to finish");
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        session
            .close(log, support::ignore_directory_decision)
            .unwrap_or(());
        match done.send(()) {
            Ok(()) | Err(_) => {}
        }
    });
    Deadline::after(DEADLINE)
        .recv(&finished)
        .expect("waited for the session to close");
    ran
}

/// Runs `attach` on a helper thread: a hung attach fails the test at the
/// `recv_timeout` below instead of hanging it.
fn attach_on_thread<W: Write + Send + 'static>(
    home: PathBuf,
    id: SessionId,
    credential: Option<String>,
    prompt: String,
    out: W,
    refused: Failure,
) -> Receiver<(Result<i32, SessionError>, W)> {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let mut out = out;
        let code = attach(&home, &id, credential.as_deref(), prompt, &mut out, refused);
        match done.send((code, out)) {
            Ok(()) | Err(_) => {}
        }
    });
    finished
}

/// The helper thread's result, waited for within [`DEADLINE`].
#[track_caller]
fn attached<T>(
    finished: Receiver<(Result<i32, SessionError>, T)>,
    operation: &str,
) -> (Result<i32, SessionError>, T) {
    match Deadline::after(DEADLINE).recv(&finished) {
        Ok(value) => value,
        Err(_) => panic!("waited {DEADLINE:?} for {operation}"),
    }
}

/// The refusal `attach` returns when nothing accepts: the holder names it,
/// which attach never reads.
fn refused(id: &SessionId) -> Failure {
    failure(
        ErrorCode::SessionHeld,
        format!(
            "session {} is held by process 42; only one Fiber process may write a session",
            id.as_str()
        ),
    )
}

fn turn_input(text: &str, command: &CommandId) -> Vec<InputItem> {
    vec![InputItem::Message {
        content: vec![ContentPart::Text { text: text.into() }],
        sender: Sender {
            origin: Origin::Driver,
            command_id: Some(command.clone()),
        },
        changed_by: None,
        git: None,
    }]
}

/// The prompt's delivery, with its acknowledgement for the test to answer
/// once the turn it starts is written, as the loop does: `turn_started`
/// first, then the accept (`loop`, `turn`).
#[track_caller]
fn prompt_of(inbox: &Receiver<Delivery>) -> (Vec<ContentPart>, CommandId, Ack) {
    match Deadline::after(DEADLINE)
        .recv(inbox)
        .expect("the prompt arrives")
    {
        Delivery::Prompt(message, ack) => (
            message.content,
            message
                .sender
                .command_id
                .expect("a driver prompt has a command_id"),
            ack,
        ),
        Delivery::Close(_)
        | Delivery::Rewind(..)
        | Delivery::ChangeWorkspace(..)
        | Delivery::Steer(..)
        | Delivery::SteerDrop(..)
        | Delivery::Name(..)
        | Delivery::AddDirectory(..)
        | Delivery::Sandbox(..)
        | Delivery::Compaction(..)
        | Delivery::Model(..)
        | Delivery::Reload(..)
        | Delivery::McpReconnect(..)
        | Delivery::Credential(..)
        | Delivery::Reply(..)
        | Delivery::Job(_)
        | Delivery::JobLine(_)
        | Delivery::Interaction(_)
        | Delivery::Resolved(..)
        | Delivery::ExtensionExec(_)
        | Delivery::Message(..)
        | Delivery::InnerCall(_)
        | Delivery::ExtensionLog(_)
        | Delivery::ProposeNotes(..)
        | Delivery::ExtensionJob(..)
        | Delivery::ExtensionUsage(_)
        | Delivery::DelegateUsage { .. }
        | Delivery::Shell(..)
        | Delivery::ShellStarted(..)
        | Delivery::Cancelled => panic!("the prompt arrives as a prompt"),
    }
}

fn append(log: &Log, event: &Event, turn: &str) {
    log.append(event, Some(TurnId(turn.into())), None).unwrap();
}

fn completed() -> Event {
    Event::TurnCompleted(TurnCompleted {
        outcome: TurnOutcome::Completed,
        error: None,
        questions: None,
    })
}

fn kinds_of_text(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// Parses every line of `text`, failing on a line that is not JSON.
fn parse(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn attach_prints_only_its_turn_and_leaves_the_session_up() {
    let opened = Opened::open(Vec::new());
    // An earlier turn, and the `fiber_exited` of the process before the
    // holder: both are in the fold, and neither is printed.
    let old = CommandId("c_old".into());
    append(
        &opened.log,
        &Event::TurnStarted(TurnStarted {
            input: turn_input("before", &old),
        }),
        "t_old",
    );
    append(&opened.log, &Event::StepStarted(Empty {}), "t_old");
    append(&opened.log, &completed(), "t_old");
    opened
        .log
        .append(
            &Event::FiberExited(FiberExited {
                exit_code: 0,
                usage: Usage {
                    tokens: Tokens {
                        input: 0,
                        cache_read: 0,
                        cache_write: std::collections::BTreeMap::new(),
                        output: 0,
                    },
                    cost: Some(0.0),
                    subscription_cost: 0.0,
                },
                final_message: None,
                error: None,
                suspended_on: None,
                questions: None,
            }),
            None,
            None,
        )
        .unwrap();
    let log = Arc::clone(&opened.log);
    let inbox = run(opened.session, move |inbox| {
        let (_, command, ack) = prompt_of(&inbox);
        append(
            &log,
            &Event::TurnStarted(TurnStarted {
                input: turn_input("during", &command),
            }),
            "t_new",
        );
        // The loop accepts the prompt once its `turn_started` is written:
        // the acknowledgement arrives mid-turn and is never printed.
        ack.0(Ok(None));
        // A `clients` line inside the turn's range is part of what `ask`
        // prints, so attach prints it too.
        append(&log, &Event::Clients(Clients { count: 2 }), "t_new");
        append(&log, &Event::StepStarted(Empty {}), "t_new");
        append(&log, &completed(), "t_new");
        assert!(
            inbox.try_recv().is_err(),
            "attach sent no `close`: nothing follows the prompt"
        );
        Ok(())
    });

    let finished = attach_on_thread(
        opened.home.clone(),
        opened.id.clone(),
        None,
        "during".into(),
        Vec::new(),
        refused(&opened.id),
    );
    let (code, out) = attached(finished, "attach to return");
    let code = code.unwrap();

    assert_eq!(code, 0);
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        kinds_of_text(&text),
        ["turn_started", "clients", "step_started", "turn_completed"].map(String::from)
    );
    let lines = parse(&text);
    assert_eq!(
        lines[0]["payload"]["input"][0]["content"][0]["text"],
        "during"
    );
    let command = lines[0]["payload"]["input"][0]["command_id"]
        .as_str()
        .unwrap();
    assert!(command.starts_with("c_"), "attach minted the command id");
    assert_ne!(command, "c_old");
    for line in &lines {
        assert_eq!(line["session_id"], opened.id.as_str());
    }
    // The turn's own lines are durable; the `clients` line in their midst
    // is ephemeral, as `ask` prints it.
    for line in &lines {
        if line["kind"] == "clients" {
            assert!(line.get("seq").is_none(), "{line}");
        } else {
            assert!(line.get("seq").is_some(), "{line}");
        }
    }
    // Attach sent no `close`, and the session is still up: its socket
    // accepts a connection while the inbox thread is still serving.
    UnixStream::connect(&opened.socket).expect("the session is still up");
    assert_eq!(close(opened.log, inbox), Ok(()));
}

#[test]
fn a_failed_turn_prints_its_lines_and_returns_1() {
    let opened = Opened::open(Vec::new());
    let log = Arc::clone(&opened.log);
    let inbox = run(opened.session, move |inbox| {
        let (_, command, ack) = prompt_of(&inbox);
        append(
            &log,
            &Event::TurnStarted(TurnStarted {
                input: turn_input("doomed", &command),
            }),
            "t_1",
        );
        ack.0(Ok(None));
        append(
            &log,
            &Event::TurnCompleted(TurnCompleted {
                outcome: TurnOutcome::Failed,
                error: Some(Failure {
                    code: ErrorCode::ToolError,
                    message: "the tool failed".into(),
                    retry_after_ms: None,
                    provider: None,
                }),
                questions: None,
            }),
            "t_1",
        );
        Ok(())
    });

    let finished = attach_on_thread(
        opened.home.clone(),
        opened.id.clone(),
        None,
        "doomed".into(),
        Vec::new(),
        refused(&opened.id),
    );
    let (code, out) = attached(finished, "attach to return");
    let code = code.unwrap();

    assert_eq!(code, 1);
    assert_eq!(
        kinds_of_text(&String::from_utf8(out).unwrap()),
        ["turn_started", "turn_completed"].map(String::from)
    );
    assert_eq!(close(opened.log, inbox), Ok(()));
}

#[test]
fn a_prompt_rejected_busy_is_a_failure_printing_nothing() {
    let opened = Opened::open(Vec::new());
    let inbox = run(opened.session, move |inbox| {
        match Deadline::after(DEADLINE)
            .recv(&inbox)
            .expect("the prompt arrives")
        {
            Delivery::Prompt(_, ack) => ack.0(Err(Rejection {
                code: ErrorCode::Busy,
                message: "A turn is running; send `steer` to add to it.".into(),
            })),
            Delivery::Steer(..)
            | Delivery::SteerDrop(..)
            | Delivery::Name(..)
            | Delivery::AddDirectory(..)
            | Delivery::Sandbox(..)
            | Delivery::Compaction(..)
            | Delivery::Model(..)
            | Delivery::Reload(..)
            | Delivery::McpReconnect(..)
            | Delivery::Credential(..)
            | Delivery::Reply(..)
            | Delivery::Rewind(..)
            | Delivery::ChangeWorkspace(..)
            | Delivery::Cancelled
            | Delivery::Job(_)
            | Delivery::JobLine(_)
            | Delivery::Interaction(_)
            | Delivery::Resolved(..)
            | Delivery::ExtensionExec(_)
            | Delivery::Message(..)
            | Delivery::InnerCall(_)
            | Delivery::ExtensionLog(_)
            | Delivery::ProposeNotes(..)
            | Delivery::ExtensionJob(..)
            | Delivery::ExtensionUsage(_)
            | Delivery::DelegateUsage { .. }
            | Delivery::Close(_)
            | Delivery::ShellStarted(..)
            | Delivery::Shell(..) => panic!("the prompt arrives as a prompt"),
        }
        Ok(())
    });

    let finished = attach_on_thread(
        opened.home.clone(),
        opened.id.clone(),
        None,
        "late".into(),
        Vec::new(),
        refused(&opened.id),
    );
    let (failed, out) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();

    assert!(
        matches!(
            &failed,
            SessionError::Rejected { code, message }
            if *code == ErrorCode::Busy
                && message == "A turn is running; send `steer` to add to it."
        ),
        "a busy turn is a rejection: {failed:?}"
    );
    assert_eq!(failed.code(), ErrorCode::Busy);
    assert!(out.is_empty(), "a rejection prints nothing");
    assert_eq!(close(opened.log, inbox), Ok(()));
}

#[test]
fn the_session_ending_before_the_turn_completes_is_a_failure_not_a_hang() {
    let opened = Opened::open(Vec::new());
    let log = Arc::clone(&opened.log);
    let inbox = run(opened.session, move |inbox| {
        let (_, command, ack) = prompt_of(&inbox);
        append(
            &log,
            &Event::TurnStarted(TurnStarted {
                input: turn_input("cut", &command),
            }),
            "t_1",
        );
        ack.0(Ok(None));
        log.append(
            &Event::FiberExited(FiberExited {
                exit_code: 0,
                usage: Usage {
                    tokens: Tokens {
                        input: 0,
                        cache_read: 0,
                        cache_write: std::collections::BTreeMap::new(),
                        output: 0,
                    },
                    cost: Some(0.0),
                    subscription_cost: 0.0,
                },
                final_message: None,
                error: None,
                suspended_on: None,
                questions: None,
            }),
            None,
            None,
        )
        .unwrap();
        Ok(())
    });

    let finished = attach_on_thread(
        opened.home.clone(),
        opened.id.clone(),
        None,
        "cut".into(),
        Vec::new(),
        refused(&opened.id),
    );
    let (failed, out) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();

    assert!(
        matches!(&failed, SessionError::SessionEnded { id } if *id == opened.id),
        "the ended session is named: {failed:?}"
    );
    assert_eq!(failed.code(), ErrorCode::Closing);
    let text = String::from_utf8(out).unwrap();
    assert!(text.is_empty() || kinds_of_text(&text) == ["turn_started"].map(String::from));
    assert_eq!(close(opened.log, inbox), Ok(()));
}

/// A stand-in session socket: answers `subscribe`, then `prompt`, then
/// `behave` writes the rest before `drop` closes the connection. Returns
/// the thread with the lines it received, through a channel bounded by
/// [`DEADLINE`] at the join below.
fn stand_in(
    socket: &Path,
    schema_version: u32,
    behave: impl FnOnce(BufReader<UnixStream>, Value, Value, &mut UnixStream) + Send + 'static,
) -> (JoinHandle<()>, Receiver<Vec<String>>) {
    let listener = UnixListener::bind(socket).unwrap();
    let (done, finished) = mpsc::channel();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("attach connected");
        stream
            .set_read_timeout(Some(DEADLINE))
            .expect("a read timeout is set");
        let mut reader = BufReader::new(stream.try_clone().expect("the stream clones"));
        let mut writer = stream;
        let mut received = Vec::new();
        let mut line = String::new();
        reader.read_line(&mut line).expect("the subscribe arrives");
        received.push(line.clone());
        let sub: Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(sub["command"], "subscribe");
        write_line(
            &mut writer,
            &accepted(
                &sub,
                schema_version,
                &SessionId::parse("s_0000000000000001").expect("valid session ID"),
            ),
        );
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                match done.send(received) {
                    Ok(()) | Err(_) => {}
                }
                return;
            }
            Ok(_) => received.push(line.clone()),
            Err(_) => {
                match done.send(received) {
                    Ok(()) | Err(_) => {}
                }
                return;
            }
        }
        let prompted: Value = serde_json::from_str(line.trim_end()).unwrap();
        if prompted["command"] == "prompt" {
            write_line(
                &mut writer,
                &accepted(
                    &prompted,
                    schema_version,
                    &SessionId::parse("s_0000000000000001").expect("valid session ID"),
                ),
            );
        }
        behave(reader, sub, prompted, &mut writer);
        match done.send(received) {
            Ok(()) | Err(_) => {}
        }
    });
    (handle, finished)
}

/// The stand-in thread's received lines, waited for within [`DEADLINE`].
/// The thread sends its lines as its last act; the handle is dropped,
/// never joined, so only the deadline bounds its end.
#[track_caller]
fn stood_in(server: (JoinHandle<()>, Receiver<Vec<String>>), operation: &str) -> Vec<String> {
    let (_handle, finished) = server;
    match Deadline::after(DEADLINE).recv(&finished) {
        Ok(value) => value,
        Err(_) => panic!("waited {DEADLINE:?} for {operation}"),
    }
}

/// A full envelope line of `kind` with `payload`, as a session writes
/// it: every line a session writes is an envelope (`docs/events.md`,
/// "The envelope").
fn enveloped(kind: &str, payload: Value) -> String {
    serde_json::to_string(&serde_json::json!({
        "kind": kind,
        "session_id": "s_0000000000000001",
        "ts": 0,
        "schema_version": SCHEMA_VERSION,
        "payload": payload,
    }))
    .unwrap()
}

fn accepted(command: &Value, schema_version: u32, session: &SessionId) -> String {
    serde_json::to_string(&serde_json::json!({
        "kind": "command_accepted",
        "session_id": session.as_str(),
        "ts": 0,
        "schema_version": schema_version,
        "payload": {"command_id": command["id"]},
    }))
    .unwrap()
}

fn write_line(writer: &mut UnixStream, line: &str) {
    writer.write_all(line.as_bytes()).unwrap();
    writer.write_all(b"\n").unwrap();
    writer.flush().unwrap();
}

#[test]
fn a_different_schema_version_is_session_held_naming_both_versions() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    let server = stand_in(&socket, SCHEMA_VERSION + 1, |_, _, _, _| {});

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        None,
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (failed, out) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();

    assert!(
        matches!(
            &failed,
            SessionError::VersionMismatch { id: seen, version }
            if seen == &id && *version == u64::from(SCHEMA_VERSION) + 1
        ),
        "the mismatch names the session and its version: {failed:?}"
    );
    assert_eq!(failed.code(), ErrorCode::SessionHeld);
    let message = failed.to_string();
    assert!(
        message.contains(&SCHEMA_VERSION.to_string()),
        "the message names this build's version: {message}"
    );
    assert!(out.is_empty());
    // Attach sent no prompt after the version check: the stand-in saw the
    // subscribe alone, then the connection's end.
    let received = stood_in(server, "the stand-in to see the connection end");
    assert_eq!(received.len(), 1);
    assert!(received[0].contains("subscribe"));
}

#[test]
fn a_connection_closed_before_the_turn_completes_is_a_failure() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    // The stand-in answers both commands, then drops the connection with no
    // turn and no `fiber_exited`.
    let server = stand_in(&socket, SCHEMA_VERSION, |_, _, _, _| {});

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        None,
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (failed, out) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();

    assert!(
        matches!(&failed, SessionError::SessionEnded { id: seen } if seen == &id),
        "a closed connection ends the session: {failed:?}"
    );
    assert_eq!(failed.code(), ErrorCode::Closing);
    assert!(out.is_empty());
    stood_in(server, "the stand-in to see the connection end");
}

#[test]
fn a_socket_that_refuses_returns_the_refusal() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let sessions = home.join("projects/p/sessions");
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    // The lock is held, as a live session would hold it, but nothing
    // accepts on the socket.
    let _log = Log::create(&sessions, id.clone(), fakes::clock::FakeClock::new()).unwrap();

    let expected = refused(&id);
    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        None,
        "hi".into(),
        Vec::new(),
        expected.clone(),
    );
    let (failed, out) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();

    assert!(
        matches!(&failed, SessionError::Forwarded(failure) if failure == &expected),
        "nothing accepting returns the refusal: {failed:?}"
    );
    assert_eq!(failed.code(), expected.code);
    assert!(out.is_empty());
}

/// A writer that fails every write.
struct Broken;

impl Write for Broken {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("closed"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("closed"))
    }
}

struct FailsOnWrite {
    remaining: usize,
    kind: std::io::ErrorKind,
}

impl Write for FailsOnWrite {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Err(std::io::Error::from(self.kind));
        }
        self.remaining -= 1;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn attach_stdout_error_preserves_kind() {
    let opened = Opened::open(Vec::new());
    let log = Arc::clone(&opened.log);
    let inbox = run(opened.session, move |inbox| {
        let (_, command, ack) = prompt_of(&inbox);
        append(
            &log,
            &Event::TurnStarted(TurnStarted {
                input: turn_input("lost", &command),
            }),
            "t_1",
        );
        ack.0(Ok(None));
        append(&log, &completed(), "t_1");
        Ok(())
    });

    let finished = attach_on_thread(
        opened.home.clone(),
        opened.id.clone(),
        None,
        "lost".into(),
        Broken,
        refused(&opened.id),
    );
    let (failed, _) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();

    assert!(
        matches!(&failed, SessionError::StdoutFailed { source } if source.kind() == std::io::ErrorKind::Other),
        "the stdout error keeps its original kind: {failed:?}"
    );
    assert_eq!(failed.code(), ErrorCode::IoFailed);
    assert_eq!(close(opened.log, inbox), Ok(()));
}

#[test]
fn attach_turn_completed_stdout_error_obeys_turn_result() {
    for (kind, turn_code) in [
        (std::io::ErrorKind::BrokenPipe, 0),
        (std::io::ErrorKind::Other, 0),
        (std::io::ErrorKind::BrokenPipe, 1),
        (std::io::ErrorKind::Other, 1),
    ] {
        let opened = Opened::open(Vec::new());
        let log = Arc::clone(&opened.log);
        let inbox = run(opened.session, move |inbox| {
            let (_, command, ack) = prompt_of(&inbox);
            append(
                &log,
                &Event::TurnStarted(TurnStarted {
                    input: turn_input("lost", &command),
                }),
                "t_1",
            );
            ack.0(Ok(None));
            let event = if turn_code == 0 {
                completed()
            } else {
                Event::TurnCompleted(TurnCompleted {
                    outcome: TurnOutcome::Failed,
                    error: Some(failure(ErrorCode::IoFailed, "turn failed")),
                    questions: None,
                })
            };
            append(&log, &event, "t_1");
            Ok(())
        });
        // The first emitted turn line succeeds; the terminal line fails.
        let writer = FailsOnWrite { remaining: 1, kind };
        let finished = attach_on_thread(
            opened.home.clone(),
            opened.id.clone(),
            None,
            "lost".into(),
            writer,
            refused(&opened.id),
        );
        let (result, _) = attached(finished, "attach terminal write");
        if turn_code != 0 {
            assert_eq!(result.unwrap(), 1);
        } else if kind == std::io::ErrorKind::BrokenPipe {
            assert_eq!(result.unwrap(), 0);
        } else {
            assert!(
                matches!(result, Err(SessionError::StdoutFailed { source }) if source.kind() == kind)
            );
        }
        assert_eq!(close(opened.log, inbox), Ok(()));
    }
}

#[test]
fn attach_with_a_label_sends_credential_before_the_prompt() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    // The fake session answers the credential, then the prompt, then the
    // prompt's turn, as the loop would: the read sequence is the order
    // attach sends them in.
    let server = stand_in(
        &socket,
        SCHEMA_VERSION,
        |mut reader, sub, second, writer| {
            assert_eq!(second["command"], "credential");
            assert_eq!(second["args"], serde_json::json!({"label": "home"}));
            write_line(
                writer,
                &accepted(
                    &second,
                    SCHEMA_VERSION,
                    &SessionId::parse("s_0000000000000001").expect("valid session ID"),
                ),
            );
            let mut third = String::new();
            reader
                .read_line(&mut third)
                .expect("the prompt arrives after the accept");
            let prompted: Value = serde_json::from_str(third.trim_end()).unwrap();
            assert_eq!(prompted["command"], "prompt");
            for (seen, name) in [
                (&sub, "subscribe"),
                (&second, "credential"),
                (&prompted, "prompt"),
            ] {
                assert!(
                    seen["id"].as_str().is_some_and(|id| id.starts_with("c_")),
                    "{name}"
                );
            }
            assert_ne!(sub["id"], second["id"]);
            assert_ne!(second["id"], prompted["id"]);
            assert_ne!(sub["id"], prompted["id"]);
            write_line(
                writer,
                &accepted(
                    &prompted,
                    SCHEMA_VERSION,
                    &SessionId::parse("s_0000000000000001").expect("valid session ID"),
                ),
            );
            // The prompt's turn, as the loop writes it.
            let command = prompted["id"].as_str().unwrap();
            write_line(
                writer,
                &enveloped(
                    "turn_started",
                    serde_json::json!({"input": [{"command_id": command,
                        "content": [{"type": "text", "text": "hi"}]}]}),
                ),
            );
            write_line(
                writer,
                &enveloped(
                    "turn_completed",
                    serde_json::json!({"outcome": "completed"}),
                ),
            );
        },
    );

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        Some("home".into()),
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (code, out) = attached(finished, "attach to return");
    assert_eq!(code.unwrap(), 0);
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        kinds_of_text(&text),
        ["turn_started", "turn_completed"].map(String::from)
    );
    let received = stood_in(server, "the stand-in to see the connection end");
    assert_eq!(
        received.len(),
        2,
        "subscribe, then credential: {received:?}"
    );
}

#[test]
fn attach_with_a_rejected_label_fails_printing_nothing() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    let server = stand_in(&socket, SCHEMA_VERSION, |mut reader, _, second, writer| {
        assert_eq!(second["command"], "credential");
        write_line(
            writer,
            &enveloped(
                "command_rejected",
                serde_json::json!({"command_id": second["id"],
                    "code": "credential_missing", "message": "no such label"}),
            ),
        );
        // No prompt follows: attach returns on the rejection, closing
        // the connection, so the next read is the EOF, within DEADLINE.
        let mut next = String::new();
        match reader.read_line(&mut next) {
            Ok(0) => {}
            Ok(_) => panic!("no prompt is sent after the rejection: {next}"),
            Err(error) => panic!("the connection ends after the rejection: {error}"),
        }
    });

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        Some("nope".into()),
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (failed, out) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();
    assert!(
        matches!(
            &failed,
            SessionError::Rejected { code, message }
            if *code == ErrorCode::CredentialMissing && message == "no such label"
        ),
        "a rejected label is a rejection: {failed:?}"
    );
    assert_eq!(failed.code(), ErrorCode::CredentialMissing);
    assert!(out.is_empty(), "a rejection prints nothing");
    stood_in(server, "the stand-in to see the connection end");
}

#[test]
fn a_different_schema_version_that_is_not_an_envelope_is_still_session_held() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    // Its own listener, not `stand_in`: the subscribe is answered with a
    // line that carries no `session_id` or `ts`, so it is not an envelope.
    // The version check runs on the raw line before any envelope parse,
    // so the answer still declines instead of closing.
    let listener = UnixListener::bind(&socket).unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("attach connected");
        stream
            .set_read_timeout(Some(DEADLINE))
            .expect("a read timeout is set");
        let mut reader = BufReader::new(stream.try_clone().expect("the stream clones"));
        let mut writer = stream;
        let mut line = String::new();
        reader.read_line(&mut line).expect("the subscribe arrives");
        let sub: Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(sub["command"], "subscribe");
        write_line(
            &mut writer,
            &serde_json::to_string(&serde_json::json!({
                "kind": "command_accepted",
                "schema_version": SCHEMA_VERSION + 1,
                "payload": {"command_id": sub["id"]},
            }))
            .unwrap(),
        );
    });

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        None,
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (failed, out) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();

    assert!(
        matches!(
            &failed,
            SessionError::VersionMismatch { id: seen, version }
            if seen == &id && *version == u64::from(SCHEMA_VERSION) + 1
        ),
        "the mismatch names the session and its version: {failed:?}"
    );
    assert_eq!(failed.code(), ErrorCode::SessionHeld);
    let message = failed.to_string();
    assert!(
        message.contains(&SCHEMA_VERSION.to_string()),
        "the message names this build's version: {message}"
    );
    assert!(out.is_empty());
    server.join().expect("the listener answered the subscribe");
}

#[test]
fn a_line_that_is_not_an_envelope_is_not_printed() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    let server = stand_in(&socket, SCHEMA_VERSION, |_, _, prompted, writer| {
        let command = prompted["id"].as_str().unwrap();
        write_line(
            writer,
            &enveloped(
                "turn_started",
                serde_json::json!({"input": [{"command_id": command,
                        "content": [{"type": "text", "text": "hi"}]}]}),
            ),
        );
        // JSON, but not an envelope: no `session_id`, `ts` or
        // `schema_version`. Every line a session writes is an
        // envelope, so none of the turn's own lines looks like this.
        write_line(writer, r#"{"kind":"note"}"#);
        write_line(
            writer,
            &enveloped(
                "turn_completed",
                serde_json::json!({"outcome": "completed"}),
            ),
        );
    });

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        None,
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (code, out) = attached(finished, "attach to return");
    assert_eq!(code.unwrap(), 0);
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        kinds_of_text(&text),
        ["turn_started", "turn_completed"].map(String::from)
    );
    stood_in(server, "the stand-in to see the connection end");
}

#[test]
fn a_kind_from_a_newer_build_inside_the_turn_prints_through_with_its_name() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    // The stand-in answers both commands, then writes a turn holding one
    // line whose kind no released build knows, between `turn_started` and
    // `turn_completed`. Unknown is never a known case, so the turn still
    // completes and the line prints through with its name intact.
    let server = stand_in(&socket, SCHEMA_VERSION, |_, _, prompted, writer| {
        let command = prompted["id"].as_str().unwrap().to_owned();
        write_line(
            writer,
            &enveloped(
                "turn_started",
                serde_json::json!({"input": [{"command_id": command}]}),
            ),
        );
        write_line(
            writer,
            &enveloped("kind_from_a_newer_build", serde_json::json!({})),
        );
        write_line(
            writer,
            &enveloped(
                "turn_completed",
                serde_json::json!({"outcome": "completed"}),
            ),
        );
    });

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        None,
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (code, out) = attached(finished, "attach to return");
    assert_eq!(code.unwrap(), 0);
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        kinds_of_text(&text),
        ["turn_started", "kind_from_a_newer_build", "turn_completed"].map(String::from)
    );
    assert_eq!(
        EventKind::from_name("kind_from_a_newer_build"),
        EventKind::Unknown("kind_from_a_newer_build".to_owned()),
        "the unknown name parses to its own case, keeping its text"
    );
    stood_in(server, "the stand-in to see the connection end");
}

#[test]
fn answers_for_another_command_do_not_end_the_credential_wait() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    // The fake session answers the credential with two wrong-id lines
    // first: a rejection and an acceptance for another command. Only the
    // credential's own rejection ends the wait; the strangers are ignored.
    let server = stand_in(&socket, SCHEMA_VERSION, |mut reader, _, second, writer| {
        assert_eq!(second["command"], "credential");
        write_line(
            writer,
            &enveloped(
                "command_rejected",
                serde_json::json!({"command_id": "c_someone_else",
                    "code": "tool_error", "message": "not yours"}),
            ),
        );
        write_line(
            writer,
            &enveloped(
                "command_accepted",
                serde_json::json!({"command_id": "c_someone_else"}),
            ),
        );
        write_line(
            writer,
            &enveloped(
                "command_rejected",
                serde_json::json!({"command_id": second["id"],
                    "code": "credential_missing", "message": "no such label"}),
            ),
        );
        // Attach returns on the credential's own rejection, closing the
        // connection, so the next read is the EOF, within DEADLINE.
        let mut next = String::new();
        match reader.read_line(&mut next) {
            Ok(0) => {}
            Ok(_) => panic!("no prompt is sent after the rejection: {next}"),
            Err(error) => panic!("the connection ends after the rejection: {error}"),
        }
    });

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        Some("nope".into()),
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (failed, out) = attached(finished, "attach to return");
    let failed = failed.unwrap_err();
    assert!(
        matches!(
            &failed,
            SessionError::Rejected { code, message }
            if *code == ErrorCode::CredentialMissing && message == "no such label"
        ),
        "only the credential's own rejection ends the wait: {failed:?}"
    );
    assert!(out.is_empty(), "a rejection prints nothing");
    stood_in(server, "the stand-in to see the connection end");
}

#[test]
fn answers_for_another_command_do_not_end_the_prompt_wait() {
    let temp = Temp::new();
    let home = temp.0.join("h");
    let run = home.join("run");
    std::fs::create_dir_all(&run).unwrap();
    let id = SessionId::parse(&(mint("s_"))).expect("valid session ID");
    let socket = run.join(id.as_str());
    // The stand-in answers the prompt, then sends a rejection and an
    // acceptance for another command before the turn: the strangers are
    // skipped and the turn still completes.
    let server = stand_in(&socket, SCHEMA_VERSION, |_, _, prompted, writer| {
        let command = prompted["id"].as_str().unwrap().to_owned();
        write_line(
            writer,
            &enveloped(
                "command_rejected",
                serde_json::json!({"command_id": "c_someone_else",
                    "code": "tool_error", "message": "not yours"}),
            ),
        );
        write_line(
            writer,
            &enveloped(
                "command_accepted",
                serde_json::json!({"command_id": "c_someone_else"}),
            ),
        );
        write_line(
            writer,
            &enveloped(
                "turn_started",
                serde_json::json!({"input": [{"command_id": command}]}),
            ),
        );
        write_line(
            writer,
            &enveloped(
                "turn_completed",
                serde_json::json!({"outcome": "completed"}),
            ),
        );
    });

    let finished = attach_on_thread(
        home.clone(),
        id.clone(),
        None,
        "hi".into(),
        Vec::new(),
        refused(&id),
    );
    let (code, out) = attached(finished, "attach to return");
    assert_eq!(code.unwrap(), 0);
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        kinds_of_text(&text),
        ["turn_started", "turn_completed"].map(String::from)
    );
    stood_in(server, "the stand-in to see the connection end");
}
