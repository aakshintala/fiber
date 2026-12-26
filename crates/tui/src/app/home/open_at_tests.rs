//! Tests for the terminal's launch open: the session `fiber resume <id>`
//! and `fiber continue` name, or the session list `fiber resume` with no
//! id names.

use super::super::{App, Effect};
use crate::OpenAt;
use crate::app::testkit::{hello, home_with};
use crate::home::Spot;
use crate::link::Line;
use contract::HubEventKind;
use contract::SessionId;
use contract::clock::Clock;
use contract::commands::{HistoryArgs, SubscribeLevel};
use serde_json::{Value, json};

fn id(session: &str) -> SessionId {
    SessionId(session.to_owned())
}

/// An app on home at 80x24, launched to open `open_at`.
fn home_at(open_at: OpenAt) -> App {
    home_with(80, 24, {
        let mut launch = crate::app::testkit::launch();
        launch.hover = false;
        launch.version = String::new();
        launch.logo_glyph = String::new();
        launch.rail_share = 0.0;
        launch.panel_share = 0.0;
        launch.model = None;
        launch.open_at = open_at;
        launch
    })
}

/// Whether the launch's open is spent: back to home.
fn spent(app: &App) -> bool {
    app.home.launch.open_at == OpenAt::Home
}

/// A hub `command_accepted` for `id` with `result`.
fn accepted(id: &str, result: Value) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), Value::String(id.to_owned())),
            ("result".to_owned(), result),
        ]
        .into_iter()
        .collect(),
    })
}

/// A hub `command_rejected` for `id` with `message`.
fn refused(id: &str, message: &str) -> Line {
    refused_code(id, "invalid_arguments", message)
}

/// A hub `command_rejected` for `id` with `code` and `message`.
fn refused_code(id: &str, code: &str, message: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), Value::String(id.to_owned())),
            ("code".to_owned(), Value::String(code.to_owned())),
            ("message".to_owned(), Value::String(message.to_owned())),
        ]
        .into_iter()
        .collect(),
    })
}

/// A `session_status` for `session`, idle and named.
fn status(session: &str) -> Line {
    crate::app::testkit::status(session)
}

/// One exited `recent` row for `session`.
fn exited(session: &str, name: &str) -> Value {
    json!({
        "session_id": session,
        "ts": 0,
        "project": "-w",
        "workspace": "/w",
        "name": name,
        "how": "exited",
    })
}

/// Parses outgoing command lines.
fn commands(lines: Vec<String>) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

/// Whether `line` is an archived scoped `recent` ask, riding beside
/// the exited scoped asks.
fn is_archived(line: &Value) -> bool {
    line["command"] == "recent"
        && line["args"]
            .get("archived")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// The keys of the rows home draws.
fn keys(app: &App) -> Vec<u64> {
    app.home_screen()
        .map(|screen| {
            crate::home::home_test_rows(&screen)
                .into_iter()
                .map(|(key, _)| key)
                .collect()
        })
        .unwrap_or_default()
}

/// Renders home at 80x24 and takes its targets, so keys move among drawn
/// stops.
fn drawn(app: &mut App) {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buf, None);
    app.drawn(&targets);
}

#[test]
fn a_session_launch_sends_nothing_before_the_link_is_up() {
    let mut app = home_at(OpenAt::Session(id("s_aaaaaaaaaaaaaaaa"), None));
    assert!(app.on_line(status("s_aaaaaaaaaaaaaaaa")).is_empty());
    assert!(app.session().is_none());
    assert!(!spent(&app));
}

#[test]
fn a_session_launch_opens_with_the_first_feed_and_recent() {
    let mut app = home_at(OpenAt::Session(id("s_aaaaaaaaaaaaaaaa"), None));
    let lines = commands(app.on_line(hello()));
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["command"], "feed");
    assert_eq!(lines[1]["command"], "recent");
    assert_eq!(lines[2]["command"], "subscribe");
    assert_eq!(lines[2]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[2]["args"]["level"], "summary");
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
    assert!(spent(&app));
}

#[test]
fn a_second_hello_sends_no_second_open() {
    let mut app = home_at(OpenAt::Session(id("s_aaaaaaaaaaaaaaaa"), None));
    assert_eq!(commands(app.on_line(hello())).len(), 3);
    assert!(app.on_line(hello()).is_empty());
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
}

#[test]
fn a_refused_launch_open_shows_the_refusal_on_home() {
    let mut app = home_at(OpenAt::Session(id("s_aaaaaaaaaaaaaaaa"), None));
    let lines = commands(app.on_line(hello()));
    let ack = lines[2]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    assert!(
        app.on_line(refused(ack, "held by another process"))
            .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(app.notice(), Some("held by another process"));
}

#[test]
fn a_prompt_entered_before_a_session_launch_attaches_starts_no_other_session() {
    let mut app = home_with(80, 24, {
        let mut launch = crate::app::testkit::launch();
        launch.open_at = OpenAt::Session(id("s_aaaaaaaaaaaaaaaa"), None);
        launch
    });
    let now = fakes::clock::FakeClock::new().now();
    for ch in "resume please".chars() {
        app.on_key(crate::keys::Key::Char(ch), now);
    }
    app.on_key(crate::keys::Key::Enter, now);
    let lines = commands(app.on_line(hello()));
    assert!(
        lines.iter().all(|line| line["command"] != "start"),
        "`fiber resume <id>` sent a `start` for a prompt typed before the attach: {lines:#?}"
    );
    // The prompt goes to the named session once its open is accepted
    // (`docs/tui.md`, "Rewind").
    let subscribe = lines
        .iter()
        .find(|line| line["command"] == "subscribe")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("the open's subscribe: {lines:#?}"));
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", subscribe));
    let raise = raise_line(&mut app);
    let full = raise["id"].as_str().unwrap_or_else(|| panic!("raise id"));
    let sent = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", full)));
    let prompts: Vec<&Value> = sent
        .iter()
        .filter(|line| line["command"] == "prompt")
        .collect();
    assert_eq!(prompts.len(), 1, "{sent:#?}");
    assert_eq!(prompts[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(
        prompts[0]["args"]["content"],
        json!([{"type": "text", "text": "resume please"}])
    );
}

#[test]
fn a_list_launch_focuses_the_list_after_the_first_recent_page() {
    let mut app = home_at(OpenAt::List);
    let lines = commands(app.on_line(hello()));
    // The hello fans out feed and an unscoped recent; no doc promises
    // their order or count, so take the unscoped recent by kind.
    let recent = lines
        .iter()
        .find(|line| line["command"] == "recent" && line.get("args") == Some(&json!({})))
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("unscoped recent id"));
    // The unscoped answer fans out the project's scoped asks, one of
    // each kind; this test follows the exited ask.
    let fanout: Vec<Value> = commands(app.on_line(accepted(
        recent,
        json!({"sessions": [exited("s_aaaaaaaaaaaaaaaa", "old work")]}),
    )))
    .into_iter()
    .filter(|line| !is_archived(line))
    .collect();
    // `docs/tui.md`, "The session list" (one ask in flight per project).
    assert_eq!(fanout.len(), 1);
    // `docs/tui.md`, "The session list" (scoped ask carries the project's key).
    assert_eq!(fanout[0]["args"]["project"], "-w");
    assert!(spent(&app));
    drawn(&mut app);
    let row = keys(&app)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("a row"));
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row)))
    );
    assert!(spent(&app));
}

#[test]
fn a_list_launch_with_no_rows_leaves_the_box_focused() {
    let mut app = home_at(OpenAt::List);
    let lines = commands(app.on_line(hello()));
    let recent = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("recent id"));
    assert!(
        app.on_line(accepted(recent, json!({"sessions": []})))
            .is_empty()
    );
    drawn(&mut app);
    assert_eq!(app.focused(), None);
    assert!(spent(&app));
}

#[test]
fn a_list_launch_with_an_empty_first_page_but_a_live_row_focuses_the_list() {
    let mut app = home_at(OpenAt::List);
    // `docs/invocation.md`, "What the hub speaks" (the hub speaks first on each connection).
    let lines = commands(app.on_line(hello()));
    let recent = lines
        .iter()
        .find(|line| line["command"] == "recent" && line.get("args") == Some(&json!({})))
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("unscoped recent id"));
    // A newly appearing project earns one scoped ask of each kind;
    // this test follows the exited ask.
    let scoped: Vec<Value> = commands(app.on_line(status("s_aaaaaaaaaaaaaaaa")))
        .into_iter()
        .filter(|line| !is_archived(line))
        .collect();
    // `docs/tui.md`, "The session list" (a newly appearing project earns one scoped ask).
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0]["command"], "recent");
    assert_eq!(scoped[0]["args"]["project"], "-w");
    // The empty first page must not duplicate the already-sent scoped ask.
    assert!(
        app.on_line(accepted(recent, json!({"sessions": []})))
            .is_empty()
    );
    assert!(spent(&app));
    drawn(&mut app);
    let row = keys(&app)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("a row"));
    assert_eq!(
        app.focused(),
        Some(crate::mouse::TargetId::Home(Spot::Entry(row)))
    );
}

#[test]
fn a_list_launch_on_a_rejected_first_page_leaves_the_box_focused() {
    let mut app = home_at(OpenAt::List);
    let lines = commands(app.on_line(hello()));
    let recent = lines[1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("recent id"));
    assert!(app.on_line(refused(recent, "no recent")).is_empty());
    assert_eq!(app.notice(), Some("no recent"));
    drawn(&mut app);
    assert_eq!(app.focused(), None);
    assert!(spent(&app));
}

#[test]
fn a_home_launch_never_focuses_the_list() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.on_line(hello()));
    // The hello fans out feed and an unscoped recent; no doc promises
    // their order or count, so take the unscoped recent by kind.
    let recent = lines
        .iter()
        .find(|line| line["command"] == "recent" && line.get("args") == Some(&json!({})))
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("unscoped recent id"));
    // The unscoped answer fans out the project's scoped asks, one of
    // each kind; this test follows the exited ask.
    let fanout: Vec<Value> = commands(app.on_line(accepted(
        recent,
        json!({"sessions": [exited("s_aaaaaaaaaaaaaaaa", "old work")]}),
    )))
    .into_iter()
    .filter(|line| !is_archived(line))
    .collect();
    // `docs/tui.md`, "The session list" (one ask in flight per project).
    assert_eq!(fanout.len(), 1);
    // `docs/tui.md`, "The session list" (scoped ask carries the project's key).
    assert_eq!(fanout[0]["args"]["project"], "-w");
    drawn(&mut app);
    assert_eq!(app.focused(), None);
}

#[test]
fn a_later_recent_page_never_focuses_the_list() {
    let mut app = home_at(OpenAt::List);
    app.list_answered(false, true);
    assert!(!spent(&app));
    drawn(&mut app);
    assert_eq!(app.focused(), None);
}

/// A session `notice` line, as the hub forwards a refused switch.
fn notice(session: &str, message: &str) -> Line {
    let mut payload = serde_json::Map::new();
    payload.insert(
        "code".to_owned(),
        Value::String("credential_missing".to_owned()),
    );
    payload.insert("message".to_owned(), Value::String(message.to_owned()));
    Line::Session(crate::app::testkit::envelope(
        session,
        "notice",
        Value::Object(payload),
    ))
}

/// One durable tail line numbered `seq`, for the open's tail read.
fn tail_line(
    seq: contract::Seq,
    kind: &str,
    action: Option<contract::ActionId>,
    payload: Value,
) -> contract::Envelope {
    let mut envelope = crate::app::testkit::envelope("s_aaaaaaaaaaaaaaaa", kind, payload);
    envelope.action_id = action;
    envelope.seq = Some(seq);
    envelope
}

/// One turn of durable lines from the log's start: a single tail
/// window fills the read, so one answer installs the preview.
fn tail_log() -> Vec<contract::Envelope> {
    vec![
        tail_line(
            contract::Seq(0),
            "turn_started",
            None,
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": "prompt"}]}]}),
        ),
        tail_line(contract::Seq(1), "step_started", None, json!({})),
        tail_line(
            contract::Seq(2),
            "assistant_message_started",
            Some(contract::ActionId("a_m".to_owned())),
            json!({}),
        ),
        tail_line(
            contract::Seq(3),
            "text_completed",
            Some(contract::ActionId("a_m".to_owned())),
            json!({"text": "the last reply holds quokkas"}),
        ),
        tail_line(
            contract::Seq(4),
            "assistant_message_completed",
            Some(contract::ActionId("a_m".to_owned())),
            json!({"outcome": "completed"}),
        ),
        tail_line(
            contract::Seq(5),
            "turn_completed",
            None,
            json!({"outcome": "completed"}),
        ),
    ]
}

/// A tail `history` answer arriving after the last draw still raises
/// `full`: the raise waits on the installed tail, never on another
/// draw or input. A late answer changes nothing, and the `full`
/// subscribe goes out with no further input.
#[test]
fn a_history_answer_after_the_last_draw_still_raises_full() {
    let mut app = home_at(OpenAt::Session(id("s_aaaaaaaaaaaaaaaa"), None));
    let lines = commands(app.on_line(hello()));
    let first = lines[2]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let sent = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(sent.len(), 1, "the ack releases commands, got {sent:?}");
    assert_eq!(sent[0]["command"], "commands");
    assert!(app.tail_due().is_some(), "the tail read starts");
    // The tail's window: the read is requested but unanswered.
    assert_eq!(
        app.tail_next(),
        Some(HistoryArgs {
            session_id: None,
            from_seq: None,
            to_seq: None,
        }),
        "the first window reads the tail"
    );
    drawn(&mut app);
    // The tail's `history` answer arrives after the last draw, with
    // no further input: installing it still raises `full`.
    app.tail_lines(tail_log());
    assert_eq!(app.notice(), None);
    app.install_tail();
    let raise = raise_line(&mut app);
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(raise["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(raise["args"], json!({"level": "full"}));
    assert!(app.take_raise().is_none(), "one raise only");
}

/// A session `command_accepted` line for `id`.
fn session_accepted(session: &str, command: &str) -> Line {
    Line::Session(crate::app::testkit::envelope(
        session,
        "command_accepted",
        json!({"command_id": command}),
    ))
}

#[test]
fn a_session_launch_with_a_label_puts_it_on_the_first_subscribe() {
    let mut app = home_at(OpenAt::Session(
        id("s_aaaaaaaaaaaaaaaa"),
        Some("work".to_owned()),
    ));
    let lines = commands(app.on_line(hello()));
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2]["command"], "subscribe");
    assert_eq!(
        lines[2]["args"],
        json!({"level": "summary", "credential": "work"}),
        "the complete args ride on the first subscribe"
    );
    assert!(spent(&app), "the launch carries the label once");
    // Spent: a second hello sends no second open, label or not.
    assert!(app.on_line(hello()).is_empty());
}

#[test]
fn a_session_launch_without_a_label_sends_no_credential_key() {
    let mut app = home_at(OpenAt::Session(id("s_aaaaaaaaaaaaaaaa"), None));
    let lines = commands(app.on_line(hello()));
    assert_eq!(lines[2]["command"], "subscribe");
    assert_eq!(lines[2]["args"], json!({"level": "summary"}));
    assert!(
        lines[2]["args"].get("credential").is_none(),
        "an absent label leaves the key out, never null"
    );
}

#[test]
fn an_expected_full_open_puts_the_label_on_its_summary_subscribe() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(
        id("s_aaaaaaaaaaaaaaaa"),
        Some(contract::commands::SubscribeLevel::Full),
        Some("work".to_owned()),
        false,
    ));
    let subscribes: Vec<&Value> = lines
        .iter()
        .filter(|line| line["command"] == "subscribe")
        .collect();
    // The held-`full` open sends `summary` first; the `full` raise
    // follows the first frame.
    assert_eq!(subscribes.len(), 1);
    assert_eq!(
        subscribes[0]["args"],
        json!({"level": "summary", "credential": "work"})
    );
}

#[test]
fn a_row_open_and_a_reconnect_carry_no_label() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let subscribes: Vec<&Value> = lines
        .iter()
        .filter(|line| line["command"] == "subscribe")
        .collect();
    assert_eq!(subscribes.len(), 1);
    assert_eq!(subscribes[0]["args"], json!({"level": "summary"}));
    // An ordinary subscription carries none either.
    let line: Value = serde_json::from_str(&app.subscribe(
        &id("s_aaaaaaaaaaaaaaaa"),
        contract::commands::SubscribeLevel::Summary,
    ))
    .unwrap();
    assert_eq!(line["args"], json!({"level": "summary"}));
}

#[test]
fn a_refused_launch_open_with_a_label_fails_home_as_before() {
    let mut app = home_at(OpenAt::Session(
        id("s_aaaaaaaaaaaaaaaa"),
        Some("work".to_owned()),
    ));
    let lines = commands(app.on_line(hello()));
    assert_eq!(lines[2]["args"]["credential"], "work");
    let ack = lines[2]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    assert!(
        app.on_line(refused(ack, "held by another process"))
            .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(app.notice(), Some("held by another process"));
}

#[test]
fn a_running_refusal_notice_between_acceptances_keeps_the_screen_attached() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(
        id("s_aaaaaaaaaaaaaaaa"),
        Some(contract::commands::SubscribeLevel::Full),
        Some("work".to_owned()),
        false,
    ));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    // The first acceptance lands, releasing the `commands` line, then
    // the switch refusal as a notice.
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    assert!(
        app.on_line(notice("s_aaaaaaaaaaaaaaaa", "no credential named `nope`"))
            .is_empty()
    );
    assert_eq!(app.notice(), Some("no credential named `nope`"));
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
    // Historical lines are still gated behind the raise's acceptance.
    assert!(app.on_line(status("s_aaaaaaaaaaaaaaaa")).is_empty());
    assert!(app.gated(&id("s_aaaaaaaaaaaaaaaa")));
    // The first frame releases the raise; its acceptance ends the gate.
    let raise: Value = serde_json::from_str(&app.take_raise().unwrap_or_else(|| panic!("a raise")))
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(raise["args"]["level"], "full");
    let last = raise["id"].as_str().unwrap_or_else(|| panic!("last id"));
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", last));
    assert!(!app.gated(&id("s_aaaaaaaaaaaaaaaa")));
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
}

#[test]
fn a_gated_non_notice_line_is_dropped_without_a_notice() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(
        id("s_aaaaaaaaaaaaaaaa"),
        Some(contract::commands::SubscribeLevel::Full),
        Some("work".to_owned()),
        false,
    ));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    // A gated line that is not a notice is dropped without becoming
    // one: only an opening notice reports while the replay stays
    // gated, so `||` here would file a spurious `rejected` notice.
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", "unknown"))
            .is_empty()
    );
    assert_eq!(app.notice(), None);
    assert!(app.gated(&id("s_aaaaaaaaaaaaaaaa")));
}

#[test]
fn an_open_sends_summary_and_no_full() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "subscribe");
    assert_eq!(lines[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(lines[0]["args"], json!({"level": "summary"}));
    // The first stage is in flight: no `full` goes out before its ack.
    assert!(app.take_raise().is_none());
    assert!(app.gated(&id("s_aaaaaaaaaaaaaaaa")));
}

#[test]
fn an_open_with_summary_expected_sends_no_subscribe() {
    let mut app = home_at(OpenAt::Home);
    let subscribe = app.subscribe(&id("s_aaaaaaaaaaaaaaaa"), SubscribeLevel::Summary);
    let subscribe: Value = serde_json::from_str(&subscribe).unwrap_or_else(|err| panic!("{err}"));
    let ack = subscribe["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack));
    let lines = commands(app.open_session(
        id("s_aaaaaaaaaaaaaaaa"),
        Some(SubscribeLevel::Summary),
        None,
        false,
    ));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "commands");
    // The raise is due at once: the first frame releases it.
    let line = app.take_raise().unwrap_or_else(|| panic!("a raise"));
    let raise: Value = serde_json::from_str(&line).unwrap_or_else(|err| panic!("{line}: {err}"));
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(raise["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(raise["args"], json!({"level": "full"}));
    assert!(app.take_raise().is_none(), "one raise only");
}

/// A non-attached session held at `full` with nothing in flight and a
/// live row: reconcile's setup. The acceptance itself would reconcile
/// on a live link, so it goes out while the link is down; the setup
/// ends with the link up and queues no lowering line.
fn full_with_live_row(app: &mut App, session: &str) {
    app.on_line(status(session));
    let subscribe: Value = serde_json::from_str(&app.subscribe(&id(session), SubscribeLevel::Full))
        .unwrap_or_else(|err| panic!("{err}"));
    let ack = subscribe["id"]
        .as_str()
        .unwrap_or_else(|| panic!("full id"));
    app.outbox.link = crate::app::Link::Down;
    app.on_line(session_accepted(session, ack));
    app.outbox.link = crate::app::Link::Up;
    assert!(
        app.home.subs.take_outbox().is_empty(),
        "setup queues no lowering line"
    );
}

#[test]
fn reconcile_lowers_a_full_live_row_when_the_link_is_up() {
    let mut app = home_at(OpenAt::Home);
    app.on_line(hello());
    full_with_live_row(&mut app, "s_aaaaaaaaaaaaaaaa");
    // Past the gate: the id answers no open, so only the lowering
    // line can appear.
    app.subscribe_accepted(&id("s_aaaaaaaaaaaaaaaa"), "no-such-subscribe");
    let queued = app.home.subs.take_outbox();
    assert_eq!(queued.len(), 1);
    let line: Value = serde_json::from_str(&queued[0]).unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(line["command"], "subscribe");
    assert_eq!(line["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(line["args"], json!({"level": "summary"}));
}

#[test]
fn reconcile_queues_nothing_when_the_link_is_down() {
    let mut app = home_at(OpenAt::Home);
    app.on_line(hello());
    full_with_live_row(&mut app, "s_aaaaaaaaaaaaaaaa");
    app.outbox.link = crate::app::Link::Down;
    app.subscribe_accepted(&id("s_aaaaaaaaaaaaaaaa"), "no-such-subscribe");
    assert!(
        app.home.subs.take_outbox().is_empty(),
        "a lost connection lowers nothing"
    );
}

/// The raise a frame releases, parsed from its line.
fn raise_line(app: &mut App) -> Value {
    let line = app.take_raise().unwrap_or_else(|| panic!("a raise"));
    serde_json::from_str(&line).unwrap_or_else(|err| panic!("{line}: {err}"))
}

#[test]
fn the_first_stage_ack_keeps_the_gate_and_makes_the_raise_due() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(
        id("s_aaaaaaaaaaaaaaaa"),
        None,
        Some("work".to_owned()),
        false,
    ));
    assert_eq!(
        lines[0]["args"],
        json!({"level": "summary", "credential": "work"}),
        "the credential rides on the first subscribe only"
    );
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    assert!(app.gated(&id("s_aaaaaaaaaaaaaaaa")));
    assert!(
        !app.subscribe_pending(&id("s_aaaaaaaaaaaaaaaa")),
        "the answered first stage leaves nothing in flight"
    );
    let raise = raise_line(&mut app);
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(
        raise["args"],
        json!({"level": "full"}),
        "the raise never carries a credential"
    );
    assert!(
        app.subscribe_pending(&id("s_aaaaaaaaaaaaaaaa")),
        "Subs shows the raise in flight"
    );
    assert!(app.take_raise().is_none(), "one raise only");
}

#[test]
fn the_raise_ack_ends_the_gate_and_the_first_stage_ack_does_not() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    assert!(app.gated(&id("s_aaaaaaaaaaaaaaaa")));
    let raise = raise_line(&mut app);
    let last = raise["id"]
        .as_str()
        .unwrap_or_else(|| panic!("last id"))
        .to_owned();
    assert!(app.gated(&id("s_aaaaaaaaaaaaaaaa")));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &last))
            .is_empty()
    );
    assert!(!app.gated(&id("s_aaaaaaaaaaaaaaaa")));
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
}

/// The raise ack names its own session and ack: a wrong ack with the
/// right session, or the right ack with another session, acks
/// nothing, so only the raise's own answer folds the pass.
#[test]
fn the_raise_ack_needs_its_own_session_and_ack() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    let raise = raise_line(&mut app);
    let last = raise["id"]
        .as_str()
        .unwrap_or_else(|| panic!("last id"))
        .to_owned();
    assert!(app.raise_ack(&id("s_aaaaaaaaaaaaaaaa"), &last));
    assert!(
        !app.raise_ack(&id("s_aaaaaaaaaaaaaaaa"), "another-ack"),
        "the ack must match"
    );
    assert!(
        !app.raise_ack(&id("s_bbbbbbbbbbbbbbbb"), &last),
        "the session must match"
    );
}

/// Home showing one exited row, ready for a row open.
fn home_with_row() -> App {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.on_line(hello()));
    let feed = lines
        .iter()
        .find(|line| line["command"] == "feed")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("a feed id"));
    let recent = lines
        .iter()
        .find(|line| line["command"] == "recent")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("a recent id"));
    assert!(app.on_line(accepted(feed, json!({}))).is_empty());
    // The unscoped answer fans out the project's scoped asks, one of
    // each kind; this helper's callers follow the exited ask.
    let fanout: Vec<Value> = commands(app.on_line(accepted(
        recent,
        json!({"sessions": [exited("s_aaaaaaaaaaaaaaaa", "old work")]}),
    )))
    .into_iter()
    .filter(|line| !is_archived(line))
    .collect();
    // `docs/tui.md`, "The session list" (one ask in flight per project).
    assert_eq!(fanout.len(), 1);
    // `docs/tui.md`, "The session list" (scoped ask carries the project's key).
    assert_eq!(fanout[0]["args"]["project"], "-w");
    app
}

/// The home screen's text, so a failing open's row note is visible.
fn home_text(app: &mut App) -> String {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(app, area, &mut buf, None);
    app.drawn(&targets);
    crate::view::text(&buf)
}

#[test]
fn a_rejected_first_stage_or_raise_fails_the_open() {
    let mut app = home_with_row();
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    assert!(
        app.on_line(refused(first, "held by another process"))
            .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(app.notice(), Some("held by another process"));
    assert!(
        home_text(&mut app).contains("held by another process"),
        "the refusal is the row's note"
    );
    let mut app = home_with_row();
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    let raise = raise_line(&mut app);
    let last = raise["id"]
        .as_str()
        .unwrap_or_else(|| panic!("last id"))
        .to_owned();
    assert!(app.on_line(refused(&last, "already held")).is_empty());
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert_eq!(app.notice(), Some("already held"));
    assert!(
        home_text(&mut app).contains("already held"),
        "the refusal is the row's note"
    );
}

#[test]
fn home_during_the_open_sends_no_raise() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    assert_eq!(app.leave(), Effect::None, "the level is `summary`");
    assert!(app.on_home());
    assert!(app.take_raise().is_none(), "leaving drops the open");
    assert!(
        !app.subscribe_pending(&id("s_aaaaaaaaaaaaaaaa")),
        "no `full` in flight"
    );
}

#[test]
fn an_open_sends_commands_only_after_the_subscribe_ack() {
    // The `commands` line waits for the subscribe's acceptance: a
    // refused open sends nothing else, so no second process starts
    // behind the refusal.
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    assert!(
        lines.iter().all(|line| line["command"] != "commands"),
        "commands waits for the subscribe ack, got {lines:?}"
    );
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    assert_eq!(send[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    assert!(
        app.on_line(refused(first, "held by another process"))
            .is_empty(),
        "a refused subscribe sends no commands"
    );
}

#[test]
fn an_open_waits_for_an_existing_summary_subscribe() {
    for accepted in [true, false] {
        let mut app = home_at(OpenAt::Home);
        let session = id("s_aaaaaaaaaaaaaaaa");
        let subscribe = app.subscribe(&session, SubscribeLevel::Summary);
        let subscribe: Value =
            serde_json::from_str(&subscribe).unwrap_or_else(|err| panic!("{err}"));
        let ack = subscribe["id"]
            .as_str()
            .unwrap_or_else(|| panic!("summary id"));
        let lines = app.open_session(session.clone(), Some(SubscribeLevel::Summary), None, false);
        assert!(lines.is_empty(), "commands waits for acceptance: {lines:?}");
        assert!(app.take_raise().is_none());
        assert!(app.gated(&session));
        let answer = if accepted {
            session_accepted("s_aaaaaaaaaaaaaaaa", ack)
        } else {
            refused(ack, "held by another process")
        };
        let sent = commands(app.on_line(answer));
        if accepted {
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["command"], "commands");
            assert_eq!(sent[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
        } else {
            assert!(sent.is_empty(), "a refused subscribe sends no commands");
            assert!(app.on_home());
            assert!(app.take_raise().is_none());
        }
    }
}

#[test]
fn an_open_from_a_held_full_sends_summary_then_the_raise_later() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(
        id("s_aaaaaaaaaaaaaaaa"),
        Some(SubscribeLevel::Full),
        Some("work".to_owned()),
        false,
    ));
    let subscribes: Vec<_> = lines
        .iter()
        .filter(|line| line["command"] == "subscribe")
        .collect();
    // The held-`full` open sends `summary` first; the `full` raise
    // follows the first frame: two subscribes in total across the open.
    assert_eq!(subscribes.len(), 1);
    assert_eq!(
        subscribes[0]["args"],
        json!({"level": "summary", "credential": "work"})
    );
    let first = subscribes[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    let raise = raise_line(&mut app);
    assert_eq!(raise["args"], json!({"level": "full"}));
    let last = raise["id"]
        .as_str()
        .unwrap_or_else(|| panic!("last id"))
        .to_owned();
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &last))
            .is_empty()
    );
    assert!(!app.gated(&id("s_aaaaaaaaaaaaaaaa")));
}

/// Opens the exited row and retries the exact missing-workspace refusal:
/// one `full` subscribe with a fresh id goes out instead of failing the
/// open.
fn retry_full(app: &mut App, message: &str) -> String {
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let retry = commands(app.on_line(refused_code(first, "io_failed", message)));
    assert_eq!(retry.len(), 1, "exactly one retry goes out: {retry:?}");
    assert_eq!(retry[0]["command"], "subscribe", "{retry:?}");
    assert_eq!(retry[0]["session_id"], "s_aaaaaaaaaaaaaaaa", "{retry:?}");
    assert_eq!(retry[0]["args"], json!({"level": "full"}), "{retry:?}");
    let second = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert_ne!(second, first, "the retry mints a fresh id");
    second.to_owned()
}

#[test]
fn a_missing_workspace_refusal_retries_full_and_opens_read_only() {
    // The hub sends one exact shape for the confirmed case, from its
    // guard and from a starter failure on an already-missing target:
    // no trailing period. The race keeps the wrapper's period and
    // renders verbatim, as the near-miss test pins.
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let second = retry_full(&mut app, message);
    // The open holds: still attached, no notice, the row untouched.
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
    assert!(!app.on_home());
    assert!(app.notice().is_none(), "no failure renders yet");
    assert!(
        app.subscribe_pending(&id("s_aaaaaaaaaaaaaaaa")),
        "the retry waits for its answer"
    );
    // The hub accept carrying the missing path opens read only.
    assert!(
        app.on_line(accepted(
            &second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    assert_eq!(
        app.unwritable(),
        Some("/w"),
        "the path lands beside the pass"
    );
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
    assert!(!app.on_home());
    assert!(!app.gated(&id("s_aaaaaaaaaaaaaaaa")), "the gate ends");
    assert!(
        !app.subscribe_pending(&id("s_aaaaaaaaaaaaaaaa")),
        "the answered retry leaves nothing in flight"
    );
    assert!(app.notice().is_none(), "no failure renders");
    let sessions = &app.home.sessions;
    let row = sessions
        .row(&id("s_aaaaaaaaaaaaaaaa"))
        .unwrap_or_else(|| panic!("the row stays: {message}"));
    assert!(
        matches!(row.left, Some(crate::home::Left::Exited)),
        "the row stays under exited: {message}"
    );
    assert!(row.note.is_none(), "no row note: {message}");
    assert!(sessions.cards().is_empty(), "no rail card: {message}");
}

#[test]
fn a_retry_accept_without_the_missing_path_renders_the_refusal_verbatim() {
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let second = retry_full(&mut app, message);
    // A hub accept for the retry without the path ends the read-only
    // open the way the refusal does: home with the message verbatim.
    assert!(
        app.on_line(accepted(&second, json!({"last_seq": 3})))
            .is_empty()
    );
    assert!(app.session().is_none());
    assert!(app.on_home());
    assert!(app.unwritable().is_none());
    assert_eq!(app.notice(), Some(message), "{message}");
    let row = app
        .home
        .sessions
        .row(&id("s_aaaaaaaaaaaaaaaa"))
        .unwrap_or_else(|| panic!("the row stays: {message}"));
    assert!(
        matches!(row.left, Some(crate::home::Left::Exited)),
        "the row stays under exited: {message}"
    );
    assert_eq!(
        row.note.as_deref(),
        Some(message),
        "the row's note renders verbatim: {message}"
    );
}

#[test]
fn esc_on_a_read_only_session_goes_home_with_the_row_in_place() {
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let second = retry_full(&mut app, message);
    assert!(
        app.on_line(accepted(
            &second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    assert_eq!(app.unwritable(), Some("/w"));
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(crate::keys::Key::Esc, now);
    assert!(app.session().is_none(), "Esc leaves the session");
    assert!(app.on_home(), "Esc goes home");
    assert!(
        app.unwritable().is_none(),
        "the mark clears on the way home"
    );
    let row = app
        .home
        .sessions
        .row(&id("s_aaaaaaaaaaaaaaaa"))
        .unwrap_or_else(|| panic!("the row stays"));
    assert!(
        matches!(row.left, Some(crate::home::Left::Exited)),
        "the row stays under exited"
    );
}

#[test]
fn option_zero_on_a_read_only_session_goes_home_like_esc() {
    // ⌥0 is the go-home action in conversation contexts
    // (`crates/tui/src/bindings.rs`, "go_home"): the keyboard adapter
    // resolves the stroke to the action, so the test invokes the action
    // itself — a raw `AltDigit` key would take the rail's digit path
    // instead. It leaves a read-only session the way Esc does.
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let second = retry_full(&mut app, message);
    assert!(
        app.on_line(accepted(
            &second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    assert_eq!(app.unwritable(), Some("/w"));
    app.on_action("go_home");
    assert!(app.session().is_none(), "⌥0 leaves the session");
    assert!(app.on_home(), "⌥0 goes home");
    let row = app
        .home
        .sessions
        .row(&id("s_aaaaaaaaaaaaaaaa"))
        .unwrap_or_else(|| panic!("the row stays"));
    assert!(
        matches!(row.left, Some(crate::home::Left::Exited)),
        "the row stays under exited"
    );
}

#[test]
fn enter_on_a_read_only_session_sends_nothing_and_keeps_the_draft() {
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let second = retry_full(&mut app, message);
    assert!(
        app.on_line(accepted(
            &second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(crate::keys::Key::Char('h'), now), Effect::None);
    assert_eq!(app.on_key(crate::keys::Key::Char('i'), now), Effect::None);
    // With the link down, Enter cannot start the fork picker.
    app.disconnected();
    assert_eq!(
        app.on_key(crate::keys::Key::Enter, now),
        Effect::None,
        "no prompt line leaves the terminal"
    );
    assert!(app.unwritable().is_some(), "still read only");
}

#[test]
fn typing_backspace_recall_and_at_search_change_nothing_while_read_only() {
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let second = retry_full(&mut app, message);
    assert!(
        app.on_line(accepted(
            &second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    assert_eq!(app.unwritable(), Some("/w"));
    assert!(app.input().expand().is_empty());
    let now = fakes::clock::FakeClock::new().now();
    // Typing, `@` search, Backspace and recall change nothing, so no
    // completion can open: `draft_key` takes nothing while unwritable.
    assert_eq!(app.on_key(crate::keys::Key::Char('h'), now), Effect::None);
    assert_eq!(app.on_key(crate::keys::Key::Char('@'), now), Effect::None);
    assert_eq!(app.on_key(crate::keys::Key::Backspace, now), Effect::None);
    assert_eq!(app.on_key(crate::keys::Key::Up, now), Effect::None);
    assert_eq!(app.on_key(crate::keys::Key::Down, now), Effect::None);
    assert!(app.input().expand().is_empty(), "the draft stays empty");
    assert!(app.completions().is_none(), "no completion opens");
    assert!(!app.files_open(), "no `@` panel opens");
}

#[test]
fn set_unwritable_clears_an_open_completion_panel() {
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    // The `/` panel opens before the read-only attach.
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(crate::keys::Key::Char('/'), now), Effect::None);
    assert!(
        app.completions().is_some(),
        "the `/` panel opens before the attach"
    );
    let retry = commands(app.on_line(refused_code(first, "io_failed", message)));
    assert_eq!(retry.len(), 1, "exactly one retry goes out: {retry:?}");
    let second = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert!(
        app.on_line(accepted(
            second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    assert_eq!(app.unwritable(), Some("/w"));
    assert!(
        app.completions().is_none(),
        "the panel closes on the read-only attach"
    );
}

#[test]
fn esc_with_an_open_completion_goes_home_from_read_only() {
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    // A panel open before the attach cannot linger to take Esc first:
    // `set_unwritable` clears it, so Esc reaches the go-home path.
    let now = fakes::clock::FakeClock::new().now();
    assert_eq!(app.on_key(crate::keys::Key::Char('/'), now), Effect::None);
    assert!(app.completions().is_some());
    let retry = commands(app.on_line(refused_code(first, "io_failed", message)));
    let second = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert!(
        app.on_line(accepted(
            second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    assert!(app.completions().is_none());
    app.on_key(crate::keys::Key::Esc, now);
    assert!(app.session().is_none(), "Esc leaves the session");
    assert!(app.on_home(), "Esc goes home");
    assert!(app.unwritable().is_none());
}

#[test]
fn a_read_only_accept_replaces_only_its_session_pass() {
    // A stale pass for the opening session and a live one for another
    // session: the hub accept replaces only its own, and the foreign
    // pass survives.
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    app.passes.push((
        id("s_bbbbbbbbbbbbbbbb"),
        crate::app::Pass::Until(contract::Seq(9)),
    ));
    app.passes.push((
        id("s_aaaaaaaaaaaaaaaa"),
        crate::app::Pass::Until(contract::Seq(99)),
    ));
    let second = retry_full(&mut app, message);
    assert!(
        app.on_line(accepted(
            &second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    let mut bounds: Vec<(String, u64)> = app
        .passes
        .iter()
        .map(|(held, pass)| match pass {
            crate::app::Pass::Until(last) => (held.0.clone(), last.0),
            crate::app::Pass::Pending => (held.0.clone(), u64::MAX),
        })
        .collect();
    bounds.sort();
    assert_eq!(
        bounds,
        [
            ("s_aaaaaaaaaaaaaaaa".to_owned(), 3),
            ("s_bbbbbbbbbbbbbbbb".to_owned(), 9),
        ],
        "its own pass is replaced, the foreign one survives"
    );
}

#[test]
fn a_session_stream_accept_for_the_retry_leaves_the_read_only_open_alone() {
    // A session-stream accept naming the retry id is not the hub retry
    // answer: the open stays gated with no mark and no notice.
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let retry = commands(app.on_line(refused_code(first, "io_failed", message)));
    let second = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert!(
        app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", second))
            .is_empty()
    );
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
    assert!(!app.on_home(), "the open stays gated");
    assert!(app.unwritable().is_none(), "no mark without the hub path");
    assert!(app.notice().is_none(), "no failure renders");
}

#[test]
fn a_second_read_only_open_starts_with_no_mark() {
    // Leaving clears the read-only mark: the next open starts with no
    // mark, so no stale bar gates its draft before its own accept.
    let message = "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists";
    let mut app = home_with_row();
    let second = retry_full(&mut app, message);
    assert!(
        app.on_line(accepted(
            &second,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    assert_eq!(app.unwritable(), Some("/w"));
    let now = fakes::clock::FakeClock::new().now();
    app.on_key(crate::keys::Key::Esc, now);
    assert!(app.on_home());
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    assert!(
        app.unwritable().is_none(),
        "leave cleared the mark for the next open"
    );
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let retry = commands(app.on_line(refused_code(first, "io_failed", message)));
    let third = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert!(
        app.on_line(accepted(
            third,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty()
    );
    assert_eq!(app.unwritable(), Some("/w"), "the next open marks anew");
}

#[test]
fn a_near_miss_io_failed_refusal_renders_verbatim() {
    for (code, message) in [
        (
            "io_failed",
            "Session s_aaaaaaaaaaaaaaaa could not resume: boom.",
        ),
        ("io_failed", "it did not bind its socket."),
        (
            "io_failed",
            "Session  could not resume: /w no longer exists",
        ),
        (
            "io_failed",
            "Session s_aaaaaaaaaaaaaaaa could not resume:  no longer exists",
        ),
        // The race keeps the starter-error wrapper's trailing period,
        // so it renders verbatim like any other refusal.
        (
            "io_failed",
            "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists.",
        ),
        (
            "session_not_found",
            "Session s_aaaaaaaaaaaaaaaa could not resume: /w no longer exists",
        ),
    ] {
        let mut app = home_with_row();
        let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
        let first = lines[0]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("first id"));
        assert!(app.on_line(refused_code(first, code, message)).is_empty());
        assert!(app.session().is_none());
        assert!(app.on_home());
        assert_eq!(app.notice(), Some(message), "{code}: {message}");
        let row = app
            .home
            .sessions
            .row(&id("s_aaaaaaaaaaaaaaaa"))
            .unwrap_or_else(|| panic!("the row stays: {code}: {message}"));
        assert_eq!(
            row.note.as_deref(),
            Some(message),
            "the row's note renders verbatim: {code}: {message}"
        );
    }
}

#[test]
fn an_openings_commands_answer_fills_the_slash_list_while_its_replay_is_gated() {
    let mut app = home_at(OpenAt::Home);
    let lines = commands(app.open_session(
        id("s_aaaaaaaaaaaaaaaa"),
        Some(SubscribeLevel::Full),
        None,
        false,
    ));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", first)));
    assert_eq!(send.len(), 1, "the ack releases commands, got {send:?}");
    assert_eq!(send[0]["command"], "commands");
    let answer = Line::Session(crate::app::testkit::envelope(
        "s_aaaaaaaaaaaaaaaa",
        "command_accepted",
        json!({"command_id": send[0]["id"], "result": {"commands": [
            {"name": "tdd", "description": "Runs tdd.", "tag": "skill"}]}}),
    ));
    assert!(app.on_line(answer).is_empty());
    // The replay stays gated, and the skill is on the list already.
    assert!(app.gated(&id("s_aaaaaaaaaaaaaaaa")));
    assert!(
        app.completion
            .slash_rows
            .iter()
            .any(|row| row.name == "tdd")
    );
}

#[test]
fn subscribes_register_a_tag_settled_by_their_answer() {
    use crate::app::Waiting;
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let line: Value = serde_json::from_str(&app.subscribe(&session, SubscribeLevel::Summary))
        .unwrap_or_else(|err| panic!("{err}"));
    let ack = line["id"]
        .as_str()
        .unwrap_or_else(|| panic!("subscribe id"));
    assert_eq!(
        app.outbox.waiting(ack),
        Some(Waiting::Subscribe {
            session: id("s_aaaaaaaaaaaaaaaa"),
            level: SubscribeLevel::Summary,
        })
    );
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack));
    assert_eq!(app.outbox.waiting(ack), None);
}

#[test]
fn a_refused_subscribe_settles_its_tag() {
    use crate::app::Waiting;
    let mut app = home_at(OpenAt::Session(id("s_aaaaaaaaaaaaaaaa"), None));
    let lines = commands(app.on_line(hello()));
    let ack = lines[2]["id"].as_str().unwrap_or_else(|| panic!("ack id"));
    assert_eq!(
        app.outbox.waiting(ack),
        Some(Waiting::Subscribe {
            session: id("s_aaaaaaaaaaaaaaaa"),
            level: SubscribeLevel::Summary,
        })
    );
    app.on_line(refused(ack, "held by another process"));
    assert_eq!(app.outbox.waiting(ack), None);
    assert!(app.on_home());
}

#[test]
fn a_subscribe_answer_for_another_session_changes_nothing_here() {
    use crate::app::Waiting;
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let line: Value = serde_json::from_str(&app.subscribe(&session, SubscribeLevel::Summary))
        .unwrap_or_else(|err| panic!("{err}"));
    let ack = line["id"]
        .as_str()
        .unwrap_or_else(|| panic!("subscribe id"));
    // The answer arrives on another session's stream: the levels and
    // the tag stay, as if the id were unknown.
    let notice = app.notice().map(str::to_owned);
    app.on_line(session_accepted("s_bbbbbbbbbbbbbbbb", ack));
    assert_eq!(
        app.outbox.waiting(ack),
        Some(Waiting::Subscribe {
            session: id("s_aaaaaaaaaaaaaaaa"),
            level: SubscribeLevel::Summary,
        })
    );
    assert_eq!(app.notice(), notice.as_deref());
    // The minting session's own answer still folds and settles.
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack));
    assert_eq!(app.outbox.waiting(ack), None);
}

#[test]
fn a_second_subscribe_answer_changes_nothing() {
    use crate::app::Waiting;
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let line: Value = serde_json::from_str(&app.subscribe(&session, SubscribeLevel::Summary))
        .unwrap_or_else(|err| panic!("{err}"));
    let ack = line["id"]
        .as_str()
        .unwrap_or_else(|| panic!("subscribe id"));
    assert_eq!(
        app.outbox.waiting(ack),
        Some(Waiting::Subscribe {
            session: id("s_aaaaaaaaaaaaaaaa"),
            level: SubscribeLevel::Summary,
        })
    );
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack));
    assert_eq!(app.outbox.waiting(ack), None);
    let notice = app.notice().map(str::to_owned);
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", ack));
    assert_eq!(app.notice(), notice.as_deref());
}

/// Sends a subscribe for `session` at `level` and returns its id.
fn subscribe_id(app: &mut App, session: &SessionId, level: SubscribeLevel) -> String {
    let line: Value =
        serde_json::from_str(&app.subscribe(session, level)).unwrap_or_else(|err| panic!("{err}"));
    line["id"]
        .as_str()
        .unwrap_or_else(|| panic!("subscribe id"))
        .to_owned()
}

/// Whether the connection holds `session` accepted at `full`.
fn holds_full(app: &App, session: &SessionId) -> bool {
    app.home.subs.full(session)
}

#[test]
fn the_subscribe_tag_is_the_only_record() {
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    assert_eq!(app.subscribed_level(&session), None);
    assert!(!app.subscribe_pending(&session));
    let full = subscribe_id(&mut app, &session, SubscribeLevel::Full);
    let summary = subscribe_id(&mut app, &session, SubscribeLevel::Summary);
    // The last subscribe sent is the level expected.
    assert_eq!(
        app.subscribed_level(&session),
        Some(SubscribeLevel::Summary)
    );
    // The Summary tag settles out of band: the Full ask is the last
    // one left, and a subscribe is still pending.
    app.outbox.settled(&summary);
    assert_eq!(app.subscribed_level(&session), Some(SubscribeLevel::Full));
    assert!(app.subscribe_pending(&session));
    app.outbox.settled(&full);
    assert!(!app.subscribe_pending(&session));
    assert_eq!(app.subscribed_level(&session), None);
}

#[test]
fn an_accepted_level_outlives_its_tag_and_the_last_tag_wins_over_it() {
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let full = subscribe_id(&mut app, &session, SubscribeLevel::Full);
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &full));
    assert!(holds_full(&app, &session));
    assert_eq!(app.subscribed_level(&session), Some(SubscribeLevel::Full));
    assert!(!app.subscribe_pending(&session));
    let summary = subscribe_id(&mut app, &session, SubscribeLevel::Summary);
    // The lowering is out: it is the level expected, though `full` is
    // still what the connection holds.
    assert_eq!(
        app.subscribed_level(&session),
        Some(SubscribeLevel::Summary)
    );
    assert!(holds_full(&app, &session));
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &summary));
    assert_eq!(
        app.subscribed_level(&session),
        Some(SubscribeLevel::Summary)
    );
    assert!(!holds_full(&app, &session));
}

#[test]
fn a_late_subscribe_answer_after_reset_matches_nothing() {
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let full = subscribe_id(&mut app, &session, SubscribeLevel::Full);
    assert!(app.outbox.waiting(&full).is_some());
    assert!(app.subscribe_pending(&session));
    assert_eq!(app.subscribed_level(&session), Some(SubscribeLevel::Full));
    app.home_reset();
    assert_eq!(app.outbox.waiting(&full), None);
    assert!(!app.subscribe_pending(&session));
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &full));
    assert!(!holds_full(&app, &session));
    assert_eq!(app.subscribed_level(&session), None);
}

#[test]
fn a_reset_forgets_a_lowering_sent_just_before_it() {
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let full = subscribe_id(&mut app, &session, SubscribeLevel::Full);
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &full));
    let summary = subscribe_id(&mut app, &session, SubscribeLevel::Summary);
    assert!(holds_full(&app, &session));
    assert!(app.outbox.waiting(&summary).is_some());
    assert!(app.subscribe_pending(&session));
    assert_eq!(
        app.subscribed_level(&session),
        Some(SubscribeLevel::Summary)
    );
    app.home_reset();
    assert_eq!(app.outbox.waiting(&summary), None);
    assert!(!app.subscribe_pending(&session));
    assert_eq!(app.subscribed_level(&session), None);
}

#[test]
fn a_session_answer_from_another_session_leaves_the_tag() {
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let full = subscribe_id(&mut app, &session, SubscribeLevel::Full);
    app.on_line(session_accepted("s_bbbbbbbbbbbbbbbb", &full));
    assert!(app.subscribe_pending(&session));
    assert!(!holds_full(&app, &session));
    assert!(app.outbox.waiting(&full).is_some());
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &full));
    assert!(holds_full(&app, &session));
    assert!(!app.subscribe_pending(&session));
}

#[test]
fn a_rejected_subscribe_keeps_the_accepted_level() {
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let full = subscribe_id(&mut app, &session, SubscribeLevel::Full);
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", &full));
    let summary = subscribe_id(&mut app, &session, SubscribeLevel::Summary);
    app.on_line(refused(&summary, "held by another process"));
    assert!(holds_full(&app, &session));
    assert!(!app.subscribe_pending(&session));
    assert_eq!(app.subscribed_level(&session), Some(SubscribeLevel::Full));
}

#[test]
fn pending_summary_ignores_a_full_ask() {
    let mut app = home_at(OpenAt::Home);
    let session = id("s_aaaaaaaaaaaaaaaa");
    let pending = |app: &App| {
        app.home
            .subs
            .pending_summary(&app.outbox, &id("s_aaaaaaaaaaaaaaaa"))
    };
    assert_eq!(pending(&app), None);
    let summary = subscribe_id(&mut app, &session, SubscribeLevel::Summary);
    assert_eq!(pending(&app), Some(summary.clone()));
    // A `full` ask after it is the last one out: no summary is pending.
    let full = subscribe_id(&mut app, &session, SubscribeLevel::Full);
    assert_eq!(pending(&app), None);
    // Another session's summary is not this session's.
    let other = id("s_bbbbbbbbbbbbbbbb");
    subscribe_id(&mut app, &other, SubscribeLevel::Summary);
    assert_eq!(pending(&app), None);
    app.outbox.settled(&full);
    assert_eq!(pending(&app), Some(summary));
}

#[test]
fn a_closing_first_stage_refusal_retries_full_and_resumes() {
    // `docs/invocation.md`, "Lifecycle": the hub refuses a closed
    // session's `summary` subscribe and resumes it for a `full` one.
    let mut app = home_with_row();
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let retry = commands(app.on_line(refused_code(
        first,
        "closing",
        "The session was closed; a prompt resumes it.",
    )));
    assert_eq!(retry.len(), 1, "exactly one retry goes out: {retry:?}");
    assert_eq!(retry[0]["command"], "subscribe", "{retry:?}");
    assert_eq!(retry[0]["args"], json!({"level": "full"}), "{retry:?}");
    let fresh = retry[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("retry id"));
    assert_ne!(fresh, first, "the retry has a fresh id: {retry:?}");
}

/// The hub's `closing` refusal of `id` (`docs/invocation.md`,
/// "Lifecycle").
fn refused_closed(id: &str) -> Line {
    refused_code(
        id,
        "closing",
        "The session was closed; a prompt resumes it.",
    )
}

/// Opens the row with `label` and refuses its first stage `closing`: the
/// `full` retry's line.
fn closing_retry(app: &mut App, label: Option<&str>) -> Value {
    let lines = commands(app.open_session(
        id("s_aaaaaaaaaaaaaaaa"),
        None,
        label.map(str::to_owned),
        false,
    ));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    let mut retry = commands(app.on_line(refused_closed(first)));
    assert_eq!(retry.len(), 1, "one retry goes out: {retry:?}");
    retry.remove(0)
}

#[test]
fn an_accepted_closing_retry_opens_the_session_and_asks_its_commands() {
    let mut app = home_with_row();
    let retry = closing_retry(&mut app, None);
    let full = retry["id"].as_str().unwrap_or_else(|| panic!("retry id"));
    assert!(app.gated(&id("s_aaaaaaaaaaaaaaaa")));
    assert!(app.take_raise().is_none(), "the retry is the raise");
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", full)));
    assert_eq!(send.len(), 1, "the skipped commands go out: {send:?}");
    assert_eq!(send[0]["command"], "commands");
    assert_eq!(send[0]["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert!(
        app.gated(&id("s_aaaaaaaaaaaaaaaa")),
        "history is read before opening"
    );
    assert_eq!(app.session(), Some(&id("s_aaaaaaaaaaaaaaaa")));
    assert_eq!(app.notice(), None);
}

#[test]
fn a_closed_session_full_retry_still_requests_conversation_history() {
    // The normal summary acceptance schedules the chain-aware tail read.
    let mut normal = home_with_row();
    let first = commands(normal.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, false));
    let summary = first[0]["id"].as_str().expect("summary id");
    normal.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", summary));
    assert_eq!(normal.tail_due(), Some(id("s_aaaaaaaaaaaaaaaa")));

    // A fresh terminal reopening a closed session receives a closing
    // refusal, then a full acceptance. It must request the same history:
    // the resumed session's replay alone lacks its predecessor's text.
    let mut resumed = home_with_row();
    let retry = closing_retry(&mut resumed, None);
    let full = retry["id"].as_str().expect("retry id");
    resumed.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", full));
    assert_eq!(
        resumed.tail_due(),
        Some(id("s_aaaaaaaaaaaaaaaa")),
        "a closed-session full retry must read the whole conversation chain"
    );
}

#[test]
fn a_closed_retry_reads_the_tail_then_recovers_an_already_held_full_level() {
    let mut app = home_with_row();
    let retry = closing_retry(&mut app, None);
    let full = retry["id"].as_str().expect("retry id");
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", full));
    assert!(app.tail_due().is_some());
    app.tail_lines(tail_log());
    app.install_tail();
    let raise = raise_line(&mut app);
    let raise_id = raise["id"].as_str().expect("raise id");
    let refusal = Line::Session(crate::app::testkit::envelope(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        json!({
            "command_id": raise_id,
            "code": "invalid_arguments",
            "message": "This connection is already subscribed at this level."
        }),
    ));
    let summary = commands(app.on_line(refusal));
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0]["args"], json!({"level": "summary"}));
    let summary_id = summary[0]["id"].as_str().expect("summary id");
    let full = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", summary_id)));
    assert_eq!(full[0]["args"], json!({"level": "full"}));
    let full_id = full[0]["id"].as_str().expect("full id");
    app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", full_id));
    assert!(!app.gated(&id("s_aaaaaaaaaaaaaaaa")));
}

#[test]
fn a_refused_closing_retry_fails_the_open_once() {
    let mut app = home_with_row();
    let retry = closing_retry(&mut app, None);
    let full = retry["id"].as_str().unwrap_or_else(|| panic!("retry id"));
    assert!(
        app.on_line(refused_closed(full)).is_empty(),
        "a refused retry sends nothing"
    );
    assert!(app.on_home());
    assert!(app.session().is_none());
    assert!(!app.subscribe_pending(&id("s_aaaaaaaaaaaaaaaa")));
    assert_eq!(
        app.notice(),
        Some("The session was closed; a prompt resumes it.")
    );
}

#[test]
fn a_closing_retry_carries_the_launch_label() {
    let mut app = home_with_row();
    let retry = closing_retry(&mut app, Some("work"));
    assert_eq!(
        retry["args"],
        json!({"level": "full", "credential": "work"}),
        "the retry is the subscribe that starts the process"
    );
}

/// The connection that closed the session still holds `full`, so the hub
/// subscribes the resumed session at it and refuses the retry as held
/// (`docs/invocation.md`, "What each command does").
#[test]
fn a_closing_retry_on_a_held_full_level_replays_through_summary() {
    let mut app = home_with_row();
    app.home
        .subs
        .accept(id("s_aaaaaaaaaaaaaaaa"), SubscribeLevel::Full);
    let retry = closing_retry(&mut app, None);
    let full = retry["id"].as_str().unwrap_or_else(|| panic!("retry id"));
    let refusal = Line::Session(crate::app::testkit::envelope(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        json!({
            "command_id": full,
            "code": "invalid_arguments",
            "message": "This connection is already subscribed at this level.",
        }),
    ));
    let summary = commands(app.on_line(refusal));
    assert_eq!(summary.len(), 1, "{summary:?}");
    assert_eq!(summary[0]["args"], json!({"level": "summary"}));
    let lowered = summary[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("summary id"));
    let raise = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", lowered)));
    assert_eq!(raise.len(), 1, "{raise:?}");
    assert_eq!(raise[0]["args"], json!({"level": "full"}));
    let last = raise[0]["id"].as_str().unwrap_or_else(|| panic!("full id"));
    let send = commands(app.on_line(session_accepted("s_aaaaaaaaaaaaaaaa", last)));
    assert_eq!(send.len(), 1, "{send:?}");
    assert_eq!(send[0]["command"], "commands");
    assert!(!app.gated(&id("s_aaaaaaaaaaaaaaaa")));
}

#[test]
fn a_closing_retry_for_a_gone_workspace_opens_read_only() {
    let mut app = home_with_row();
    let retry = closing_retry(&mut app, None);
    let full = retry["id"].as_str().unwrap_or_else(|| panic!("retry id"));
    assert!(
        app.on_line(accepted(
            full,
            json!({"last_seq": 3, "workspace_gone": "/w"})
        ))
        .is_empty(),
        "a read-only session is sent nothing"
    );
    assert!(app.unwritable().is_some());
    assert!(!app.gated(&id("s_aaaaaaaaaaaaaaaa")));
}

#[test]
fn a_subscribe_that_opens_nothing_never_retries_a_closed_session() {
    let mut app = home_with_row();
    let session = id("s_aaaaaaaaaaaaaaaa");
    let summary = subscribe_id(&mut app, &session, SubscribeLevel::Summary);
    assert!(app.on_line(refused_closed(&summary)).is_empty());
    assert!(!app.subscribe_pending(&session));
}

#[test]
fn a_reconnect_never_resumes_a_closed_session() {
    let mut app = home_with_row();
    let lines = commands(app.open_session(id("s_aaaaaaaaaaaaaaaa"), None, None, true));
    let first = lines[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("first id"));
    assert!(
        app.on_line(refused_closed(first)).is_empty(),
        "nobody asked for this open"
    );
    assert!(app.on_home());
}
