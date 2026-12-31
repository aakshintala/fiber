//! Tests for the dropped connection through `run` on a pseudo-terminal,
//! and for the hub thread ending with the loop (`docs/tui.md`, "A dropped
//! connection").

use std::collections::{BTreeSet, VecDeque};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use contract::HubEventKind;
use contract::HubLine;
use contract::clock::Clock;
use fakes::Deadline;
use fakes::clock::FakeClock;
use ratatui::backend::TestBackend;

use super::Input;
use super::tests::{
    DEADLINE, Pair, command, command_past_mcp_progress, hello, launch, new_loop, open,
};
use crate::pty_watch::{watch, watched};
use crate::retry::Retry;
use crate::sources::spawn_hub;

/// The first delay after a failure.
const HALF: Duration = Duration::from_millis(500);

/// How long a test watches for something that must not happen.
const QUIET: Duration = Duration::from_millis(200);

/// A connect for tests: hands out its streams in order and fails once
/// they are used, reports each call, and reports being dropped, which
/// happens when the hub thread that owns it returns.
struct Dial {
    streams: VecDeque<(UnixStream, HubLine)>,
    calls: Sender<()>,
    gone: Sender<()>,
}

impl Dial {
    fn next(&mut self) -> io::Result<(UnixStream, HubLine)> {
        self.calls.send(()).unwrap_or(());
        self.streams
            .pop_front()
            .ok_or_else(|| io::Error::other("refused"))
    }
}

impl Drop for Dial {
    fn drop(&mut self) {
        self.gone.send(()).unwrap_or(());
    }
}

/// The connect over `streams`, a receiver of its calls, and one of its
/// drop.
fn dial(streams: Vec<(UnixStream, HubLine)>) -> (crate::Connect, Receiver<()>, Receiver<()>) {
    let (calls, called) = mpsc::channel();
    let (gone, ended) = mpsc::channel();
    let mut dial = Dial {
        streams: streams.into(),
        calls,
        gone,
    };
    (Box::new(move || dial.next()), called, ended)
}

/// A socket pair: the terminal's end and the hub's.
fn pair() -> (UnixStream, UnixStream) {
    UnixStream::pair().unwrap_or_else(|err| panic!("pair: {err}"))
}

/// Waits for one signal on `rx` within [`DEADLINE`].
#[track_caller]
fn signalled(rx: &Receiver<()>, what: &str, wait: &Deadline) {
    match wait.recv(rx) {
        Ok(()) => {}
        Err(err) => panic!("waited {DEADLINE:?} for {what}: {err}"),
    }
}

/// The names in an unordered group of hub commands.
fn command_names(commands: &[serde_json::Value]) -> BTreeSet<&str> {
    commands
        .iter()
        .filter_map(|line| line["command"].as_str())
        .collect()
}

/// Reads an unordered command group, answering any MCP progress query en route.
#[track_caller]
fn commands_past_mcp_progress(
    reader: BufReader<UnixStream>,
    count: usize,
    what: &str,
) -> (BufReader<UnixStream>, Vec<serde_json::Value>) {
    let (reader, commands) = fakes::within(what, Deadline::after(DEADLINE), move || {
        let mut reader = reader;
        let mut commands = Vec::with_capacity(count);
        while commands.len() < count {
            let mut line = String::new();
            assert_ne!(
                reader
                    .read_line(&mut line)
                    .unwrap_or_else(|err| panic!("read command: {err}")),
                0,
                "command stream ended"
            );
            let value = serde_json::from_str::<serde_json::Value>(&line)
                .unwrap_or_else(|err| panic!("parse command {line:?}: {err}"));
            if value["command"] == "mcp_servers" {
                let session = value["session_id"]
                    .as_str()
                    .unwrap_or_else(|| panic!("MCP query has no session: {value}"));
                let accepted = crate::app::testkit::envelope_with_metadata(
                    contract::events::EventKind::CommandAccepted,
                    contract::SessionId(session.to_owned()),
                    0,
                    None,
                    None,
                    None,
                    serde_json::json!({
                        "command_id": value["id"],
                        "result": {"servers": []},
                    })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                );
                let mut bytes = serde_json::to_vec(&accepted)
                    .unwrap_or_else(|err| panic!("serialize MCP progress answer: {err}"));
                bytes.push(b'\n');
                reader
                    .get_mut()
                    .write_all(&bytes)
                    .unwrap_or_else(|err| panic!("write MCP progress answer: {err}"));
            } else {
                commands.push(value);
            }
        }
        (reader, commands)
    });
    (reader, commands)
}

/// Runs the terminal on `pair`'s pty with `connect` and `clock`: the exit
/// code once it quits. The hub thread starts once the first frame is
/// read. The caller opens the pair and watches it first, so every watch
/// precedes the thread start.
#[track_caller]
fn spawn_run(connect: crate::Connect, clock: &Arc<FakeClock>, pair: &Pair) -> Receiver<i32> {
    let slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let clock: Arc<dyn Clock> = clock.clone();
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("lib-run".to_owned())
        .spawn(move || {
            let code = super::run(
                slave,
                launch(),
                connect,
                Box::new(|_| {}),
                clock,
                crate::timing::info_diag(),
                None,
            )
            .unwrap_or_else(|error| panic!("run: {error}"));
            done.send(code).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    finished
}

/// Ctrl+C twice, then the exit code within [`DEADLINE`].
#[track_caller]
fn quit(pair: &mut Pair, finished: &Receiver<i32>, wait: &Deadline) -> i32 {
    pair.main
        .write_all(&[0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    match wait.recv(finished) {
        Ok(code) => code,
        Err(err) => panic!("waited {DEADLINE:?} for run to return: {err}"),
    }
}

#[test]
fn run_reconnects_after_a_drop_with_backoff_on_the_fake_clock() {
    let (ours, theirs) = pair();
    let (again, theirs_again) = pair();
    let clock = FakeClock::new();
    let (connect, called, _gone) = dial(vec![(ours, hello()), (again, hello())]);
    let mut pair = open();
    let frames = watch(&pair.main, vec![b"shortcuts" as &[u8], b"lost" as &[u8]]);
    let finished = spawn_run(connect, &clock, &pair);
    watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    signalled(&called, "the first connect", &Deadline::after(DEADLINE));
    let reader = BufReader::new(
        theirs
            .try_clone()
            .unwrap_or_else(|err| panic!("dup: {err}")),
    );
    let (reader, feed) = command(reader, "the first feed");
    assert_eq!(feed["command"], "feed");
    // The hub hangs up: home has no working line, so its notice says so.
    drop(reader);
    drop(theirs);
    watched(&frames, "the drop notice", &Deadline::after(DEADLINE));
    assert!(
        clock.await_parked(clock.origin() + HALF, fakes::Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the backoff to park on the clock"
    );
    assert!(called.try_recv().is_err());
    clock.advance_when_parked(
        Some(clock.origin() + HALF),
        None,
        HALF,
        &Deadline::after(DEADLINE),
    );
    signalled(&called, "the reconnect", &Deadline::after(DEADLINE));
    let (_, feed) = command(BufReader::new(theirs_again), "the feed after reconnecting");
    assert_eq!(feed["command"], "feed");
    assert_eq!(quit(&mut pair, &finished, &Deadline::after(DEADLINE)), 0);
}

/// A hub `command_accepted` for `id` starting `session`, as a line.
fn started(id: &serde_json::Value, session: &str) -> String {
    let line = HubLine {
        kind: HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": id, "result": {"session_id": session}})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    };
    format!(
        "{}\n",
        serde_json::to_string(&line).unwrap_or_else(|err| panic!("line: {err}"))
    )
}

#[test]
fn a_prompt_in_flight_is_resent_after_reconnecting() {
    let (ours, mut theirs) = pair();
    let (again, theirs_again) = pair();
    let clock = FakeClock::new();
    let (connect, called, _gone) = dial(vec![(ours, hello()), (again, hello())]);
    let mut pair = open();
    let frames = watch(&pair.main, vec![b"shortcuts" as &[u8]]);
    let finished = spawn_run(connect, &clock, &pair);
    watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    signalled(&called, "the first connect", &Deadline::after(DEADLINE));
    let reader = BufReader::new(
        theirs
            .try_clone()
            .unwrap_or_else(|err| panic!("dup: {err}")),
    );
    let (reader, initial) =
        commands_past_mcp_progress(reader, 2, "the initial feed and recent commands");
    assert_eq!(command_names(&initial), BTreeSet::from(["feed", "recent"]));
    pair.main
        .write_all(b"hi\r")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (reader, start) = command(reader, "the start");
    assert_eq!(start["command"], "start");
    theirs
        .write_all(started(&start["id"], "s_aaaaaaaaaaaaaaaa").as_bytes())
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (reader, _) = command(reader, "the subscribe");
    let (reader, _) = command(reader, "the commands");
    let (reader, progress) = command(reader, "the startup MCP progress query");
    assert_eq!(progress["command"], "mcp_servers");
    let (reader, prompt) = command(reader, "the prompt");
    assert_eq!(prompt["command"], "prompt");
    // Leave both session commands unanswered; the reconnect helper answers
    // the resent progress query before the prompt is checked again.
    // The hub hangs up before it answers the prompt.
    drop(reader);
    drop(theirs);
    // The unanswered prompt's silence deadline stays parked until the loop
    // handles the hang-up, so wait past it for the retry's park.
    let wait = Deadline::after(DEADLINE);
    while let Err(miss) = clock.try_advance_when_parked(
        Some(clock.origin() + HALF),
        None,
        HALF,
        Duration::from_millis(10),
    ) {
        assert!(!wait.left().is_zero(), "no retry park: {miss}");
        std::thread::yield_now();
    }
    signalled(&called, "the reconnect", &Deadline::after(DEADLINE));
    let mut replies = theirs_again
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let reader = BufReader::new(theirs_again);
    let (reader, reconnect) = commands_past_mcp_progress(reader, 5, "the reconnect commands");
    assert_eq!(
        command_names(&reconnect),
        BTreeSet::from(["subscribe", "prompt", "feed", "recent", "sessions"])
    );
    // `subscribe` is the first command for this session on the hub connection
    // (`docs/invocation.md`, "Driver commands"); the others have no promised
    // relative order (`docs/tui.md`, "A dropped connection").
    let command_at = |name| {
        reconnect
            .iter()
            .position(|line| line["command"] == name)
            .unwrap_or_else(|| panic!("{name} is among {reconnect:?}"))
    };
    assert!(command_at("subscribe") < command_at("prompt"));
    let subscribe = &reconnect[command_at("subscribe")];
    assert_eq!(subscribe["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(subscribe["args"]["level"], "summary");
    let resent = &reconnect[command_at("prompt")];
    assert_eq!(resent, &prompt);
    writeln!(
        replies,
        "{}",
        serde_json::json!({
            "kind": "command_accepted", "ts": 0, "schema_version": contract::SCHEMA_VERSION,
            "session_id": "s_aaaaaaaaaaaaaaaa", "payload": {"command_id": subscribe["id"]}
        })
    )
    .unwrap_or_else(|err| panic!("summary acceptance: {err}"));
    let (_, commands) = command_past_mcp_progress(reader, "commands after subscribe acceptance");
    assert_eq!(commands["command"], "commands");
    assert_eq!(quit(&mut pair, &finished, &Deadline::after(DEADLINE)), 0);
}

#[test]
fn a_hub_that_goes_silent_shows_the_lost_connection_banner() {
    let (ours, mut theirs) = pair();
    let clock = FakeClock::new();
    let (connect, called, _gone) = dial(vec![(ours, hello())]);
    let mut pair = open();
    let frames = watch(&pair.main, vec![b"shortcuts" as &[u8], b"lost" as &[u8]]);
    let finished = spawn_run(connect, &clock, &pair);
    watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    signalled(&called, "the first connect", &Deadline::after(DEADLINE));
    let reader = BufReader::new(
        theirs
            .try_clone()
            .unwrap_or_else(|err| panic!("dup: {err}")),
    );
    let (reader, _) = commands_past_mcp_progress(reader, 2, "the initial feed and recent commands");
    pair.main
        .write_all(b"hi\r")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (reader, start) = command(reader, "the start");
    theirs
        .write_all(started(&start["id"], "s_aaaaaaaaaaaaaaaa").as_bytes())
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (reader, _) = command(reader, "the subscribe");
    let (reader, _) = command(reader, "the commands");
    let (reader, _) = command(reader, "the startup MCP progress query");
    let (_reader, prompt) = command(reader, "the prompt");
    assert_eq!(prompt["command"], "prompt");

    // The hub now says nothing more and keeps the socket open, as a
    // stalled proxy does.
    let limit = Duration::from_secs(10);
    clock.advance_when_parked(
        Some(clock.origin() + limit),
        None,
        limit,
        &Deadline::after(DEADLINE),
    );
    watched(
        &frames,
        "the lost-connection banner",
        &Deadline::after(DEADLINE),
    );
    assert_eq!(quit(&mut pair, &finished, &Deadline::after(DEADLINE)), 0);
}

#[test]
fn explicit_stop_waits_for_a_prompt_before_one_reconnect() {
    let (ours, mut theirs) = pair();
    let (again, theirs_again) = pair();
    let clock = FakeClock::new();
    let (connect, called, _gone) = dial(vec![(ours, hello()), (again, hello())]);
    let mut pair = open();
    let stopped = b"Fiber was stopped \xc2\xb7 send a prompt to start it again";
    let frames = watch(&pair.main, vec![b"shortcuts" as &[u8], stopped]);
    let finished = spawn_run(connect, &clock, &pair);
    watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    signalled(&called, "the first connect", &Deadline::after(DEADLINE));
    let reader = BufReader::new(
        theirs
            .try_clone()
            .unwrap_or_else(|err| panic!("dup: {err}")),
    );
    let (reader, initial) =
        commands_past_mcp_progress(reader, 2, "the initial feed and recent commands");
    assert_eq!(command_names(&initial), BTreeSet::from(["feed", "recent"]));
    pair.main
        .write_all(b"hi\r")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (reader, start) = command(reader, "the start");
    assert_eq!(start["command"], "start");
    theirs
        .write_all(started(&start["id"], "s_aaaaaaaaaaaaaaaa").as_bytes())
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (reader, subscribe) = command(reader, "the attached-session subscribe");
    assert_eq!(subscribe["session_id"], "s_aaaaaaaaaaaaaaaa");
    let (reader, commands) = command(reader, "the attached-session commands");
    assert_eq!(commands["command"], "commands");
    let (reader, _) = command(reader, "the startup MCP progress query");
    let (reader, prompt) = command(reader, "the first prompt");
    assert_eq!(prompt["command"], "prompt");

    // Keep the hub open until the TUI's `commands` refresh arrives: the
    // request acknowledges that `turn_started` was folded, and closing
    // earlier can race its write against the final process line.
    theirs
        .write_all(
            session_event(
                "s_aaaaaaaaaaaaaaaa",
                "turn_started",
                0,
                serde_json::json!({"input":[{"type":"message","source":"driver","content":[{"type":"text","text":"hi"}]}]}),
            )
            .as_bytes(),
        )
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (_, commands) = command_past_mcp_progress(reader, "the turn's commands refresh");
    assert_eq!(commands["command"], "commands");
    assert_eq!(commands["session_id"], "s_aaaaaaaaaaaaaaaa");

    // Leave visible conversation and an unsubmitted draft in place before
    // the final process line and the ordered hub disconnect.
    pair.main
        .write_all(b"draft text")
        .unwrap_or_else(|err| panic!("write: {err}"));
    for line in [
        session_event(
            "s_aaaaaaaaaaaaaaaa",
            "text_completed",
            1,
            serde_json::json!({"text":"hello"}),
        ),
        session_event(
            "s_aaaaaaaaaaaaaaaa",
            "fiber_exited",
            2,
            serde_json::json!({"exit_code":0,"usage":contract::shapes::Usage::default()}),
        ),
    ] {
        theirs
            .write_all(line.as_bytes())
            .unwrap_or_else(|err| panic!("write: {err}"));
    }
    drop(theirs);
    watched(
        &frames,
        "the explicit-stop banner",
        &Deadline::after(DEADLINE),
    );
    assert!(
        called.try_recv().is_err(),
        "the reconnect waits for the next prompt"
    );

    pair.main
        .write_all(b"\r")
        .unwrap_or_else(|err| panic!("write: {err}"));
    signalled(
        &called,
        "the prompt-triggered reconnect",
        &Deadline::after(DEADLINE),
    );
    let reader = BufReader::new(theirs_again);
    let (_reader, reconnect) = commands_past_mcp_progress(reader, 6, "the reconnect commands");
    assert_eq!(
        command_names(&reconnect),
        BTreeSet::from(["subscribe", "prompt", "feed", "recent", "sessions"])
    );
    // `subscribe` is the first command for this session on the hub connection
    // (`docs/invocation.md`, "Driver commands"); the other commands have no
    // promised relative order (`docs/tui.md`, "A dropped connection").
    let command_at = |name| {
        reconnect
            .iter()
            .position(|line| line["command"] == name)
            .unwrap_or_else(|| panic!("{name} is among {reconnect:?}"))
    };
    assert!(command_at("subscribe") < command_at("prompt"));
    let subscribe = &reconnect[command_at("subscribe")];
    assert_eq!(subscribe["session_id"], "s_aaaaaaaaaaaaaaaa");
    // The unanswered first prompt is resent, then the one Enter's draft.
    let prompts: Vec<_> = reconnect
        .iter()
        .filter(|line| line["command"] == "prompt")
        .collect();
    assert_eq!(prompts.len(), 2, "{reconnect:?}");
    assert_eq!(prompts[0], &prompt);
    assert_eq!(prompts[1]["args"]["content"][0]["text"], "draft text");
    pair.main
        .write_all(&[0x03, 0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    match Deadline::after(DEADLINE).recv(&finished) {
        Ok(code) => assert_eq!(code, 0),
        Err(err) => panic!("waited {DEADLINE:?} for run to return: {err}"),
    }
}

#[test]
fn one_enter_after_an_explicit_stop_sends_the_draft() {
    let (ours, mut theirs) = pair();
    let (again, theirs_again) = pair();
    let clock = FakeClock::new();
    let (connect, called, _gone) = dial(vec![(ours, hello()), (again, hello())]);
    let mut pair = open();
    let stopped = b"Fiber was stopped \xc2\xb7 send a prompt to start it again";
    let frames = watch(
        &pair.main,
        vec![b"shortcuts" as &[u8], b"zebra" as &[u8], stopped],
    );
    let finished = spawn_run(connect, &clock, &pair);
    watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    signalled(&called, "the first connect", &Deadline::after(DEADLINE));
    let reader = BufReader::new(
        theirs
            .try_clone()
            .unwrap_or_else(|err| panic!("dup: {err}")),
    );
    let (reader, _) = commands_past_mcp_progress(reader, 2, "the initial feed and recent commands");
    pair.main
        .write_all(b"hi\r")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (reader, start) = command(reader, "the start");
    theirs
        .write_all(started(&start["id"], "s_aaaaaaaaaaaaaaaa").as_bytes())
        .unwrap_or_else(|err| panic!("write: {err}"));
    let (reader, _) = commands_past_mcp_progress(reader, 2, "subscribe and commands");
    let (_, prompt) = commands_past_mcp_progress(reader, 1, "the first prompt");
    assert_eq!(prompt[0]["command"], "prompt");

    // The first prompt is answered, so nothing is left to resend.
    theirs
        .write_all(
            session_event(
                "s_aaaaaaaaaaaaaaaa",
                "command_accepted",
                0,
                serde_json::json!({"command_id": prompt[0]["id"]}),
            )
            .as_bytes(),
        )
        .unwrap_or_else(|err| panic!("write: {err}"));
    pair.main
        .write_all(b"zebra")
        .unwrap_or_else(|err| panic!("write: {err}"));
    watched(&frames, "the typed draft", &Deadline::after(DEADLINE));
    theirs
        .write_all(
            session_event(
                "s_aaaaaaaaaaaaaaaa",
                "fiber_exited",
                1,
                serde_json::json!({"exit_code":0,"usage":contract::shapes::Usage::default()}),
            )
            .as_bytes(),
        )
        .unwrap_or_else(|err| panic!("write: {err}"));
    drop(theirs);
    watched(&frames, "the stop banner", &Deadline::after(DEADLINE));

    // One Enter.
    pair.main
        .write_all(b"\r")
        .unwrap_or_else(|err| panic!("write: {err}"));
    signalled(&called, "the reconnect", &Deadline::after(DEADLINE));
    let (_, sent) = commands_past_mcp_progress(
        BufReader::new(theirs_again),
        5,
        "subscribe, feed, recent, sessions and the draft's prompt",
    );
    assert!(
        command_names(&sent).contains("prompt"),
        "the draft is sent: {sent:?}"
    );
    pair.main
        .write_all(&[0x03, 0x03, 0x03])
        .unwrap_or_else(|err| panic!("write: {err}"));
    assert_eq!(Deadline::after(DEADLINE).recv(&finished).ok(), Some(0));
}

#[test]
fn explicit_stop_disconnect_leaves_no_retry_permit() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let retry = Retry::new(&lp.clock);
    lp.hub.set_retry(Arc::clone(&retry));
    drop(lp.app.on_line(crate::app::testkit::hello()));
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    drop(
        lp.app
            .on_line(crate::link::Line::Session(crate::app::testkit::envelope(
                "s_aaaaaaaaaaaaaaaa",
                "fiber_exited",
                serde_json::json!({
                    "exit_code": 0,
                    "usage": contract::shapes::Usage::default(),
                }),
            ))),
    );

    // `handle_inner` returns only after it has handled the disconnect and
    // made its retry decision; without a worker, any permit stays observable.
    assert_eq!(
        lp.handle_inner(Input::Disconnected)
            .expect("disconnect handling succeeds"),
        None
    );
    assert_eq!(
        lp.app.banner().as_deref(),
        Some("Fiber was stopped · send a prompt to start it again")
    );
    assert_eq!(retry.held(), None, "no retry permit or dial was scheduled");
}

/// A session event written through the hub stream.
fn session_event(session: &str, kind: &str, seq: u64, payload: serde_json::Value) -> String {
    let envelope = crate::app::testkit::envelope_with_metadata(
        contract::events::EventKind::from_name(kind),
        contract::SessionId(session.to_owned()),
        0,
        None,
        Some(contract::ActionId("a_m".to_owned())),
        Some(contract::Seq(seq)),
        payload.as_object().cloned().unwrap_or_default(),
    );
    format!(
        "{}\n",
        serde_json::to_string(&envelope).unwrap_or_else(|err| panic!("line: {err}"))
    )
}

#[test]
fn run_stops_retrying_after_a_refused_schema() {
    let (ours, _theirs) = pair();
    let mut newer = hello();
    newer.schema_version = contract::SCHEMA_VERSION + 1;
    let clock = FakeClock::new();
    let (connect, called, gone) = dial(vec![(ours, newer)]);
    let mut pair = open();
    let frames = watch(&pair.main, vec![b"shortcuts" as &[u8], b"schema" as &[u8]]);
    let finished = spawn_run(connect, &clock, &pair);
    watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    signalled(&called, "the first connect", &Deadline::after(DEADLINE));
    watched(&frames, "the refusal notice", &Deadline::after(DEADLINE));
    // No permit: the thread never waits on the clock or connects again.
    assert!(!clock.await_parked(clock.origin() + HALF, fakes::Deadline::after(QUIET)));
    assert!(clock.parked().is_empty());
    assert!(called.try_recv().is_err());
    assert_eq!(quit(&mut pair, &finished, &Deadline::after(DEADLINE)), 0);
    signalled(&gone, "the hub thread to end", &Deadline::after(DEADLINE));
    assert!(called.try_recv().is_err());
}

#[test]
fn quitting_during_backoff_ends_the_hub_thread() {
    let clock = FakeClock::new();
    let (connect, called, gone) = dial(Vec::new());
    let mut pair = open();
    let frames = watch(&pair.main, vec![b"shortcuts" as &[u8]]);
    let finished = spawn_run(connect, &clock, &pair);
    watched(&frames, "the first frame", &Deadline::after(DEADLINE));
    signalled(&called, "the first connect", &Deadline::after(DEADLINE));
    assert!(
        clock.await_parked(clock.origin() + HALF, fakes::Deadline::after(DEADLINE)),
        "waited {DEADLINE:?} for the backoff to park on the clock"
    );
    assert_eq!(quit(&mut pair, &finished, &Deadline::after(DEADLINE)), 0);
    signalled(&gone, "the hub thread to end", &Deadline::after(DEADLINE));
    assert_eq!(clock.now(), clock.origin());
    assert!(called.try_recv().is_err());
}

#[test]
fn dropping_the_loop_ends_a_hub_thread_that_waits_for_a_permit() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let retry = Retry::new(&lp.clock);
    lp.hub.set_retry(Arc::clone(&retry));
    let (tx, rx) = mpsc::channel();
    let (connect, _called, gone) = dial(Vec::new());
    spawn_hub(connect, tx, retry, Arc::clone(&lp.clock));
    match Deadline::after(DEADLINE).recv(&rx) {
        Ok(Input::ConnectFailed(_)) => {}
        Ok(_) => panic!("the first input is the failed connect"),
        Err(err) => panic!("waited {DEADLINE:?} for the failed connect: {err}"),
    }
    drop(lp);
    signalled(&gone, "the hub thread to end", &Deadline::after(DEADLINE));
}

#[test]
fn dropping_the_loop_ends_a_hub_thread_that_reads() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let retry = Retry::new(&lp.clock);
    lp.hub.set_retry(Arc::clone(&retry));
    let (ours, _theirs) = pair();
    let (tx, rx) = mpsc::channel();
    let (connect, _called, gone) = dial(vec![(ours, hello())]);
    spawn_hub(connect, tx, retry, Arc::clone(&lp.clock));
    let connected = match Deadline::after(DEADLINE).recv(&rx) {
        Ok(input @ Input::Connected(..)) => input,
        Ok(_) => panic!("the first input is the connection"),
        Err(err) => panic!("waited {DEADLINE:?} for the connection: {err}"),
    };
    assert_eq!(
        (lp.step(connected, &rx)).expect("event loop result succeeds"),
        None
    );
    assert!(lp.app.connected());
    // The hub's end stays open: only the loop's hang-up ends the read.
    drop(lp);
    signalled(&gone, "the hub thread to end", &Deadline::after(DEADLINE));
}

#[test]
fn dropping_the_loop_before_the_connect_is_stepped_ends_the_read() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let retry = Retry::new(&lp.clock);
    lp.hub.set_retry(Arc::clone(&retry));
    let (ours, _theirs) = pair();
    let (tx, rx) = mpsc::channel();
    let (connect, _called, gone) = dial(vec![(ours, hello())]);
    spawn_hub(connect, tx, retry, Arc::clone(&lp.clock));
    match Deadline::after(DEADLINE).recv(&rx) {
        Ok(Input::Connected(..)) => {}
        Ok(_) => panic!("the first input is the connection"),
        Err(err) => panic!("waited {DEADLINE:?} for the connection: {err}"),
    }
    // The queued connection is never stepped, so the loop holds no
    // stream: only the permit's stop of the watched read ends it.
    // The hub's end stays open throughout.
    drop(lp);
    signalled(&gone, "the hub thread to end", &Deadline::after(DEADLINE));
}

#[test]
fn watch_matches_a_marker_only_at_its_full_length() {
    let mut pty = open();
    let frames = watch(&pty.main, vec![b"lost" as &[u8]]);
    pty.slave
        .write_all(b"los")
        .unwrap_or_else(|err| panic!("write: {err}"));
    match Deadline::after(QUIET).recv(&frames) {
        Ok(chunk) => panic!("a marker one byte short matched: {chunk:?}"),
        Err(mpsc::RecvTimeoutError::Timeout) => {}
        Err(err) => panic!("the watcher ended before the marker: {err}"),
    }
    pty.slave
        .write_all(b"t")
        .unwrap_or_else(|err| panic!("write: {err}"));
    assert_eq!(
        watched(
            &frames,
            "the marker at its full length",
            &Deadline::after(DEADLINE)
        ),
        b"lost",
        "the chunk ends with the marker and starts at the first byte"
    );
}

#[test]
fn watch_cuts_a_chunk_at_each_marker_in_one_write() {
    let mut pty = open();
    let frames = watch(&pty.main, vec![b"one" as &[u8], b"two" as &[u8]]);
    pty.slave
        .write_all(b"one two")
        .unwrap_or_else(|err| panic!("write: {err}"));
    let wait = Deadline::after(DEADLINE);
    assert_eq!(
        watched(&frames, "the first marker", &wait),
        b"one",
        "the first chunk ends with the first marker"
    );
    assert_eq!(
        watched(&frames, "the second marker", &wait),
        b" two",
        "the second chunk starts after the first marker"
    );
}

#[test]
fn watch_keeps_draining_after_its_last_marker() {
    let pair = open();
    let frames = watch(&pair.main, vec![b"mark" as &[u8]]);
    let mut slave = pair
        .slave
        .try_clone()
        .unwrap_or_else(|err| panic!("dup: {err}"));
    let (done, written) = mpsc::channel();
    std::thread::Builder::new()
        .name("reconnect-write-past-marker".to_owned())
        .spawn(move || {
            slave
                .write_all(b"mark")
                .unwrap_or_else(|err| panic!("write: {err}"));
            slave
                .write_all(&vec![b'x'; 256 * 1024])
                .unwrap_or_else(|err| panic!("write: {err}"));
            done.send(()).unwrap_or(());
        })
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    assert_eq!(
        watched(&frames, "the marker", &Deadline::after(DEADLINE)),
        b"mark",
        "the chunk ends with the marker and starts at the first byte"
    );
    match Deadline::after(DEADLINE).recv(&written) {
        Ok(()) => {}
        Err(err) => panic!("waited {DEADLINE:?} for the writer past the last marker: {err}"),
    }
}

#[test]
#[should_panic(expected = "an empty marker")]
fn watch_refuses_an_empty_marker() {
    let pair = open();
    let _ = watch(&pair.main, vec![b"ok" as &[u8], b"" as &[u8]]);
}
