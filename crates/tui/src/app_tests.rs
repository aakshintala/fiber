//! Tests for terminal state.

use super::top::tests::{home_app, session_app};
use super::{App, Effect, QUIT_WINDOW};
use crate::app::testkit::{SESSION as S_A, sent, session_line};
use crate::configure::{ConfigureError, NotesFile, ReviewerNotes};
use crate::configure_fake::Fake;
use crate::keys::{Edit, Key, Parser};
use crate::link::Line;
use contract::clock::Clock;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// The app's lines as text.
fn texts(app: &App) -> Vec<String> {
    app.lines().iter().map(ToString::to_string).collect()
}

impl App {
    /// The draft's text, its tokens expanded.
    pub(crate) fn draft(&self) -> String {
        self.draft.expand()
    }
}

/// Creates an app in `/w` whose home has a model chosen, so Enter sends a
/// `start` instead of opening the model picker.
fn app() -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: String::new(),
            git: false,
        };
        test_value.model = Some("test/model".to_owned());
        test_value
    });
    app
}

/// Connects the app to the hub.
fn connect(app: &mut App) {
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: Default::default(),
    };
    app.on_line(Line::Hub(hello));
}

/// Types `text` and presses Enter, returning the effect.
fn send(app: &mut App, text: &str, now: std::time::Instant) -> Effect {
    for ch in text.chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    app.on_key(Key::Enter, now)
}

/// The single line an effect sends.
fn one_line(effect: Effect) -> String {
    let mut lines =
        crate::app::testkit::sent_lines(effect).unwrap_or_else(|_| panic!("expected one line"));
    assert_eq!(lines.len(), 1);
    lines.pop().map(|(_, line)| line).unwrap_or_default()
}

/// Parses one command line.
fn parse(line: &str) -> serde_json::Value {
    serde_json::from_str(line).unwrap_or_default()
}

/// Starts the app and sends `hi`, returning the `start` id.
fn started(app: &mut App, now: std::time::Instant) -> String {
    connect(app);
    let line = one_line(send(app, "hi", now));
    let value = parse(&line);
    assert_eq!(value.get("command"), Some(&serde_json::json!("start")));
    assert_eq!(
        value
            .get("args")
            .and_then(|args| args.get("workspace"))
            .and_then(serde_json::Value::as_str),
        Some("/w")
    );
    value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Accepts `start` for `session`, returning the subscribe line. The
/// `commands` line and the first `prompt` sent after it are checked and
/// dropped.
fn accept_start(app: &mut App, command_id: &str, session: &str) -> String {
    let mut lines = accept_start_lines(app, command_id, session);
    assert_eq!(lines.len(), 3);
    assert_eq!(parse(&lines[1])["command"], "commands");
    assert_eq!(parse(&lines[2])["command"], "prompt");
    lines.swap_remove(0)
}

/// Accepts `start` for `session`, returning every line the app sends.
fn accept_start_lines(app: &mut App, command_id: &str, session: &str) -> Vec<String> {
    let hello = contract::HubLine {
        kind: contract::HubEventKind::CommandAccepted,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({
            "command_id": command_id,
            "result": {"session_id": session},
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    };
    app.on_line(Line::Hub(hello))
}

/// Attaches the app to `session`.
fn attach(app: &mut App, now: std::time::Instant, session: &str) {
    let id = started(app, now);
    let sub = accept_start(app, &id, session);
    let value = parse(&sub);
    assert_eq!(value.get("command"), Some(&serde_json::json!("subscribe")));
    assert_eq!(
        value.get("session_id").and_then(serde_json::Value::as_str),
        Some(session)
    );
}

/// A `turn_started` line with one message.
fn turn_started(session: &str, text: &str) -> Line {
    session_line(
        session,
        "turn_started",
        serde_json::json!({"input": [{
            "type": "message",
            "source": "driver",
            "content": [{"type": "text", "text": text}],
        }]}),
        None,
    )
}

/// A `turn_completed` line.
fn turn_completed(session: &str, outcome: &str) -> Line {
    let payload = if outcome == "failed" {
        serde_json::json!({"outcome": outcome, "error": {"code": "io_failed", "message": "boom"}})
    } else {
        serde_json::json!({"outcome": outcome})
    };
    session_line(session, "turn_completed", payload, None)
}

#[test]
fn first_enter_sends_start() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    let id = started(&mut app, now);
    assert!(id.starts_with("c_"));
    assert_eq!(app.draft(), "");
}

#[test]
fn start_accepted_sends_subscribe_full() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    assert!(app.session().is_some());
}

#[test]
fn startup_subscribe_rejections_end_progress_only_for_the_matching_session() {
    for name in ["closing", "session_not_found"] {
        for (refused_session, should_end) in [(S_A, true), ("s_bbbbbbbbbbbbbbbb", false)] {
            let clock = fakes::clock::FakeClock::new();
            let now = clock.now();
            let mut app = app();
            app.set_now(now, 0);
            let start_id = started(&mut app, now);
            let subscribe = accept_start_lines(&mut app, &start_id, S_A)
                .iter()
                .map(|line| parse(line))
                .find(|line| line["command"] == "subscribe")
                .unwrap_or_else(|| panic!("the start did not send its subscribe"))["id"]
                .as_str()
                .expect("the startup subscribe id")
                .to_owned();
            let waiting = app
                .outbox
                .waiting(&subscribe)
                .expect("the startup subscribe owns its wait");
            assert!(app.outbox.startup_mcp.is_some());

            app.rejected_session(
                &subscribe,
                contract::ErrorCode::from_name(name),
                "the hub refused the startup subscribe".to_owned(),
                Some(contract::SessionId(refused_session.to_owned())),
                Some(waiting),
            );

            assert_eq!(
                app.outbox.startup_mcp.is_none(),
                should_end,
                "{name} naming {refused_session} must match the subscribed session"
            );
        }
    }
}

#[test]
fn enter_idle_sends_prompt() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let line = one_line(send(&mut app, "again", now));
    let value = parse(&line);
    assert_eq!(value.get("command"), Some(&serde_json::json!("prompt")));
    assert_eq!(
        value.get("session_id").and_then(serde_json::Value::as_str),
        Some("s_aaaaaaaaaaaaaaaa")
    );
}

#[test]
fn enter_busy_sends_steer() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    let line = one_line(send(&mut app, "use x", now));
    let value = parse(&line);
    assert_eq!(value.get("command"), Some(&serde_json::json!("steer")));
}

#[test]
fn esc_busy_sends_cancel() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    match app.on_key(Key::Esc, now) {
        Effect::Send(lines) => {
            assert_eq!(lines.len(), 1);
            let value = parse(&lines[0]);
            assert_eq!(value.get("command"), Some(&serde_json::json!("cancel")));
        }
        Effect::SendTracked(_)
        | Effect::None
        | Effect::Quit
        | Effect::ListFiles
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::FindPause { .. }
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::ExitTracked(_)
        | Effect::Copy(_)
        | Effect::OpenLink(_)
        | Effect::OpenFile(_) => {
            panic!("expected cancel")
        }
    }
}

#[test]
fn esc_idle_does_nothing() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
}

#[test]
fn empty_enter_does_nothing() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    connect(&mut app);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    for ch in "   ".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
}

#[test]
fn enter_while_start_pending_does_nothing() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    connect(&mut app);
    let line = one_line(send(&mut app, "hi", now));
    assert_eq!(
        parse(&line).get("command"),
        Some(&serde_json::json!("start"))
    );
    for ch in "more".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(app.draft(), "more");
}

#[test]
fn enter_before_connect_holds_start_until_hub_hello() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    assert_eq!(send(&mut app, "hi", now), Effect::None);
    assert_eq!(app.draft(), "");
    // A second Enter while `start` is held does nothing.
    assert_eq!(send(&mut app, "more", now), Effect::None);
    assert_eq!(app.draft(), "more");
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: Default::default(),
    };
    // The held `start` goes first, then home's startup reads.
    let lines = app.on_line(Line::Hub(hello));
    let commands: Vec<String> = lines
        .iter()
        .map(|line| {
            parse(line)["command"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(commands, ["start", "feed", "recent"]);
    let value = parse(&lines[0]);
    assert!(value["args"].get("content").is_none());
}

#[test]
fn a_failed_connect_returns_a_held_start_to_the_draft() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    assert_eq!(send(&mut app, "hi", now), Effect::None);
    app.connect_failed("Could not reach the hub: gone".to_owned());
    assert_eq!(app.notice(), Some("Could not reach the hub: gone"));
    assert_eq!(app.draft(), "hi");
    // Enter with no hub to send to keeps the draft.
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(app.draft(), "hi");
    // Nothing is held any more: a hub that speaks later gets no `start`.
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: Default::default(),
    };
    assert!(
        app.on_line(Line::Hub(hello))
            .iter()
            .all(|line| parse(line)["command"] != "start")
    );
    // Back to no session: the next Enter sends `start` again.
    let line = one_line(app.on_key(Key::Enter, now));
    assert_eq!(parse(&line)["command"], "start");
}

#[test]
fn a_schema_mismatch_keeps_a_held_start_back() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    assert_eq!(send(&mut app, "hi", now), Effect::None);
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION + 1,
        payload: Default::default(),
    };
    assert!(app.on_line(Line::Hub(hello)).is_empty());
    assert_eq!(app.draft(), "hi");
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(app.draft(), "hi");
}

#[test]
fn after_the_connection_is_lost_enter_and_esc_keep_still() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    app.disconnected();
    assert_eq!(send(&mut app, "more", now), Effect::None);
    assert_eq!(app.draft(), "more");
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
}

#[test]
fn ctrl_c_clears_the_draft() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    for ch in "hi".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    assert_eq!(app.on_key(Key::CtrlC, now), Effect::None);
    assert_eq!(app.draft(), "");
    assert!(!app.hint());
}

#[test]
fn ctrl_c_twice_within_the_window_quits() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert!(app.hint());
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(
        QUIT_WINDOW
            .checked_sub(Duration::from_millis(1))
            .unwrap_or(QUIT_WINDOW),
    );
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::Quit);
}

#[test]
fn ctrl_c_at_the_window_edge_rearms() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(QUIT_WINDOW);
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert!(app.hint());
}

#[test]
fn ctrl_c_then_another_key_disarms() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
    assert_eq!(app.on_key(Key::Char('a'), clock.now()), Effect::None);
    assert!(!app.hint());
    assert_eq!(app.on_key(Key::CtrlC, clock.now()), Effect::None);
}

#[test]
fn rejection_restores_the_draft_only_when_empty() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let line = one_line(send(&mut app, "again", now));
    let id = parse(&line)
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let rejected = session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "busy turn"}),
        None,
    );
    assert!(app.on_line(rejected).is_empty());
    assert_eq!(app.draft(), "again");
    assert!(app.notice().is_some());

    let line = one_line(send(&mut app, "next", now));
    let id = parse(&line)
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    for ch in "typed".chars() {
        assert_eq!(app.on_key(Key::Char(ch), now), Effect::None);
    }
    let rejected = session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "busy again"}),
        None,
    );
    assert!(app.on_line(rejected).is_empty());
    assert_eq!(app.draft(), "typed");
}

#[test]
fn rejected_cancel_shows_nothing() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    let id = match app.on_key(Key::Esc, now) {
        Effect::Send(lines) => parse(&lines[0])
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        Effect::SendTracked(_)
        | Effect::None
        | Effect::Quit
        | Effect::ListFiles
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::FindPause { .. }
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::ExitTracked(_)
        | Effect::Copy(_)
        | Effect::OpenLink(_)
        | Effect::OpenFile(_) => {
            panic!("expected cancel")
        }
    };
    let rejected = session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "stale_request", "message": "no turn"}),
        None,
    );
    assert!(app.on_line(rejected).is_empty());
    assert!(app.notice().is_none());
}

#[test]
fn rejected_start_returns_to_connected() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    let id = started(&mut app, now);
    let rejected = contract::HubLine {
        kind: contract::HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"command_id": id, "code": "io_failed", "message": "no hub"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    };
    assert!(app.on_line(Line::Hub(rejected)).is_empty());
    assert!(app.notice().is_some());
    let line = one_line(send(&mut app, "retry", now));
    assert_eq!(
        parse(&line).get("command"),
        Some(&serde_json::json!("start"))
    );
}

#[test]
fn unknown_command_ids_are_ignored() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    let rejected = session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": "c_unknown", "code": "busy", "message": "busy"}),
        None,
    );
    assert!(app.on_line(rejected).is_empty());
    assert!(app.notice().is_none());
}

#[test]
fn lines_for_another_session_are_ignored() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_bbbbbbbbbbbbbbbb", "hi"));
    assert!(app.lines().is_empty());
    let line = one_line(send(&mut app, "again", clock.now()));
    assert_eq!(
        parse(&line).get("command"),
        Some(&serde_json::json!("prompt"))
    );
}

#[test]
fn schema_mismatch_is_a_notice() {
    let mut app = app();
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION + 1,
        payload: Default::default(),
    };
    assert!(app.on_line(Line::Hub(hello)).is_empty());
    assert_eq!(
        app.notice(),
        Some(format!(
            "The hub runs schema version {}; this terminal reads {}.",
            contract::SCHEMA_VERSION + 1,
            contract::SCHEMA_VERSION
        ))
        .as_deref()
    );
}

#[test]
fn connection_lost_is_a_notice() {
    let mut app = app();
    connect(&mut app);
    assert!(app.connected());
    app.disconnected();
    assert!(!app.connected());
    assert_eq!(app.notice(), Some("Connection lost."));
}

#[test]
fn a_refused_schema_keeps_its_notice_when_the_hub_hangs_up() {
    let mut app = app();
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION + 1,
        payload: Default::default(),
    };
    assert!(app.on_line(Line::Hub(hello)).is_empty());
    assert!(!app.connected());
    app.disconnected();
    assert!(
        app.notice()
            .is_some_and(|notice| notice.contains("schema version"))
    );
}

#[test]
fn a_failed_write_loses_the_connection_and_returns_the_draft() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let line = one_line(send(&mut app, "again", now));
    assert_eq!(app.draft(), "");
    app.write_failed(&[line]);
    assert!(!app.connected());
    assert_eq!(app.notice(), Some("Connection lost."));
    assert_eq!(app.draft(), "again");
    // Nothing goes out on a lost connection; the draft stays.
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(app.draft(), "again");
}

#[test]
fn a_rejection_after_acceptance_is_ignored() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let line = one_line(send(&mut app, "again", now));
    let id = parse(&line)
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let accepted = session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_accepted",
        serde_json::json!({"command_id": id}),
        None,
    );
    assert!(app.on_line(accepted).is_empty());
    let rejected = session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "busy"}),
        None,
    );
    assert!(app.on_line(rejected).is_empty());
    assert!(app.notice().is_none());
    assert_eq!(app.draft(), "");
}

#[test]
fn turn_started_sets_busy_and_completed_clears_it() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    let line = one_line(send(&mut app, "more", now));
    assert_eq!(
        parse(&line).get("command"),
        Some(&serde_json::json!("steer"))
    );
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "steering_applied",
        serde_json::json!({"content": [{"type": "text", "text": "more"}], "source": "driver"}),
        None,
    ));
    app.on_line(turn_completed("s_aaaaaaaaaaaaaaaa", "completed"));
    let line = one_line(send(&mut app, "next", now));
    assert_eq!(
        parse(&line).get("command"),
        Some(&serde_json::json!("prompt"))
    );
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "next"));
    assert_eq!(
        texts(&app),
        vec![
            "",
            "▄▄▄▄▄",
            " hi ▐",
            "▀▀▀▀▀",
            "you 00:00 ",
            "",
            "▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄",
            " steer · 00:00 ─────────────────────────────────────────────────────────────",
            " more",
            "",
            " ▣ completed",
            "▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
            "",
            "▄▄▄▄▄▄▄",
            " next ▐",
            "▀▀▀▀▀▀▀",
            "you 00:00 ",
            "",
        ]
    );
}

#[test]
fn failed_turn_says_why_before_it_closes() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    app.on_line(turn_completed("s_aaaaaaaaaaaaaaaa", "failed"));
    assert_eq!(
        texts(&app)[6..],
        [
            "▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄",
            " ✗ boom · io_failed",
            " ▣ failed",
            "▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
        ]
    );
}

#[test]
fn deltas_accumulate_and_completed_replaces() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "assistant_message_delta",
        serde_json::json!({"text": "Hel"}),
        Some("a_1"),
    ));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "assistant_message_delta",
        serde_json::json!({"text": "lo"}),
        Some("a_1"),
    ));
    assert!(texts(&app).contains(&" Hello".to_owned()));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "text_completed",
        serde_json::json!({"text": "Hi."}),
        Some("a_1"),
    ));
    assert!(texts(&app).contains(&" Hi.".to_owned()));
}

#[test]
fn each_action_streams_its_own_reply() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    for (action, text) in [("a_1", "one"), ("a_2", "two"), ("a_1", " more")] {
        app.on_line(session_line(
            "s_aaaaaaaaaaaaaaaa",
            "assistant_message_delta",
            serde_json::json!({ "text": text }),
            Some(action),
        ));
    }
    assert_eq!(
        texts(&app),
        vec![
            "",
            "▄▄▄▄▄",
            " hi ▐",
            "▀▀▀▀▀",
            "you 00:00 ",
            "",
            "▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄",
            " one more",
            "",
            " two",
            "▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
        ]
    );
}

#[test]
fn steering_applied_is_a_line() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "steering_applied",
        serde_json::json!({"content": [{"type": "text", "text": "use x"}], "source": "driver"}),
        None,
    ));
    assert!(texts(&app).contains(&format!(" steer · 00:00 {}", "─".repeat(61))));
    assert!(texts(&app).contains(&" use x".to_owned()));
}

#[test]
fn keys_feed_into_the_draft() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut parser = Parser::default();
    let mut app = app();
    for event in parser.feed(b"hi\x7f!") {
        if let crate::keys::Event::Stroke(stroke) = event
            && let Some(crate::keys::Event::Key(key)) = crate::keys::default_event(&stroke)
        {
            assert_eq!(app.on_key(key, now), Effect::None);
        }
    }
    assert_eq!(app.draft(), "h!");
}

#[test]
fn closed_hooks_offer_counts_missing_hooks_refusal_in_both_layouts() {
    const REFUSAL: &str =
        "The `hooks` extension is not installed. Run `fiber extension install hooks`.";

    let mut app = app();
    app.set_size(80, 40);
    assert!(!app.hooks_offer_open());
    let width = app.column_width();
    let below_without_notice = app.below_rows_at(width);
    let overlay_without_notice = app.conversation_overlay_rows(40);

    app.push_notice(contract::ErrorCode::ExtensionMissing, REFUSAL.to_owned());

    assert_eq!(app.below_rows_at(width), below_without_notice + 1);
    assert_eq!(
        app.conversation_overlay_rows(40),
        overlay_without_notice + 1
    );
}

#[test]
fn conversation_overlay_rows_only_count_badge_and_hint_when_they_fit() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    app.attach(contract::SessionId(S_A.to_owned()));
    app.on_line(session_line(
        S_A,
        "repository_code_offered",
        serde_json::json!({"request_id": "r_1", "items": [{"kind": "mcp_server",
            "name": "a", "hash": "h", "required": false, "summary": "MCP server: a"}]}),
        None,
    ));
    app.on_key(Key::Esc, now);
    assert!(app.badge().is_some());
    app.push_notice(contract::ErrorCode::IoFailed, "notice".to_owned());
    let notices = app.notices.visible_drawn(|_, _| true);

    // With no room after notices, the badge cannot take a row.
    assert_eq!(app.conversation_overlay_rows(notices), notices);

    app.on_key(Key::CtrlC, now);
    assert!(app.hint());
    // One row after notices fits the badge but leaves none for the hint.
    assert_eq!(app.conversation_overlay_rows(notices + 1), notices + 1);
}

#[test]
fn the_conversation_gives_up_a_row_each_for_input_hint_and_steering() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    app.attach(contract::SessionId(S_A.to_owned()));
    assert_eq!(app.conversation_height(), 7);
    app.on_key(Key::CtrlC, now);
    assert_eq!(app.conversation_height(), 6);
    // A notice takes its row above the working line.
    connect(&mut app);
    app.disconnected();
    assert_eq!(app.conversation_height(), 5);
    app.on_key(Key::Char('x'), now);
    assert_eq!(app.conversation_height(), 6);
    app.attach(contract::SessionId(S_A.to_owned()));
    app.on_line(steering_queue(S_A, &[("a", Some("c_1")), ("b", None)]));
    // Two queued entries on the card with the title above, the hint
    // below and an edge row on each side, above the notice's row
    // (`docs/tui.md`, "Steering": card; `docs/tui.md`, "The panel": panel).
    assert_eq!(app.conversation_height(), 0); // `docs/tui.md`, "Steering": card takes its rows.
    app.set_size(60, 1);
    assert_eq!(app.conversation_height(), 0);
}

#[test]
fn command_ids_are_c_and_sixteen_fresh_hex_digits() {
    let first = support::mint("c_");
    let second = support::mint("c_");
    for id in [&first, &second] {
        let hex = id.strip_prefix("c_").unwrap_or_default();
        assert_eq!(hex.len(), 16, "{id}");
        assert!(
            hex.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "{id}"
        );
    }
    assert_ne!(first, second);
}

/// The `/` panel's rows for `query`, typed into an empty draft and then
/// cleared.
fn slash_rows(app: &mut App, query: &str, now: std::time::Instant) -> Vec<String> {
    for ch in format!("/{query}").chars() {
        app.on_key(Key::Char(ch), now);
    }
    let rows = app
        .completions()
        .map(|completions| completions.lines())
        .unwrap_or_default();
    app.on_key(Key::CtrlC, now);
    rows
}

/// A session `command_accepted` for `id` answering `commands` with `rows`.
fn commands_answer(id: &str, rows: serde_json::Value) -> Line {
    session_line(
        S_A,
        "command_accepted",
        serde_json::json!({"command_id": id, "result": {"commands": rows}}),
        None,
    )
}

/// A `steering_queue` line for `session`: each row its text and its
/// `steer` id, `None` for Fiber's own message.
fn steering_queue(session: &str, rows: &[(&str, Option<&str>)]) -> Line {
    let messages: Vec<serde_json::Value> = rows
        .iter()
        .map(|(text, id)| {
            let mut message = serde_json::json!({
                "content": [{"type": "text", "text": text}],
                "source": "driver",
            });
            if let (Some(id), Some(object)) = (id, message.as_object_mut()) {
                object.insert("command_id".to_owned(), serde_json::json!(id));
            }
            message
        })
        .collect();
    session_line(
        session,
        "steering_queue",
        serde_json::json!({ "messages": messages }),
        None,
    )
}

/// Attaches through `start` and returns the `commands` line's id.
fn attached_asking(app: &mut App, now: std::time::Instant) -> String {
    let start = started(app, now);
    let lines = accept_start_lines(app, &start, S_A);
    let commands = parse(&lines[1]);
    assert_eq!(commands["session_id"], S_A);
    assert!(commands.get("args").is_none());
    commands["id"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn attaching_sends_subscribe_then_commands() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    let start = started(&mut app, now);
    let lines = accept_start_lines(&mut app, &start, S_A);
    let commands: Vec<serde_json::Value> = lines.iter().map(|line| parse(line)).collect();
    assert_eq!(commands.len(), 3);
    assert_eq!(commands[0]["command"], "subscribe");
    assert_eq!(commands[1]["command"], "commands");
    assert_eq!(commands[2]["command"], "prompt");
    assert_ne!(commands[0]["id"], commands[1]["id"]);
}

#[test]
fn the_commands_answer_fills_the_list_with_hints_and_tags() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    let id = attached_asking(&mut app, now);
    // Until the answer arrives, the built-ins only: `/td` finds no
    // row, so the panel holds only its dim row.
    assert_eq!(slash_rows(&mut app, "td", now), ["no matches"]);
    let answer = commands_answer(
        &id,
        serde_json::json!([
            {"name": "review", "description": "Review a diff.", "argument_hint": "[base]",
             "tag": "template"},
            {"name": "tdd", "description": "Test first.", "tag": "skill"},
            {"name": "reload", "description": "Not the built-in.", "tag": "skill"}]),
    );
    assert!(app.on_line(answer).is_empty());
    assert_eq!(
        slash_rows(&mut app, "rev", now),
        ["/review [base]  Review a diff.  template"]
    );
    assert_eq!(
        slash_rows(&mut app, "td", now),
        ["/tdd  Test first.  skill"]
    );
    assert_eq!(
        slash_rows(&mut app, "relo", now),
        ["/reload  Reloads configuration, MCP servers and extensions.  command"]
    );
}

#[test]
fn reloaded_asks_again_and_only_the_latest_answer_fills_the_list() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    let first = attached_asking(&mut app, now);
    let reloaded = session_line(
        S_A,
        "reloaded",
        serde_json::json!({"servers": {"kept": [], "restarted": [], "started": [],
            "stopped": []}, "extensions": []}),
        None,
    );
    let lines = app.on_line(reloaded);
    assert_eq!(lines.len(), 1);
    let again = parse(&lines[0]);
    assert_eq!(again["command"], "commands");
    assert_eq!(again["session_id"], S_A);
    let second = again["id"].as_str().unwrap_or_default().to_owned();
    assert_ne!(first, second);
    let row = |name: &str| serde_json::json!([{"name": name, "description": "d", "tag": "skill"}]);
    // The older answer arrives after the reload: ignored.
    assert!(
        app.on_line(commands_answer(&first, row("older")))
            .is_empty()
    );
    // The older answer arrives after the reload: ignored, so `/older`
    // finds no row and the panel holds only its dim row.
    assert_eq!(slash_rows(&mut app, "older", now), ["no matches"]);
    assert!(
        app.on_line(commands_answer(&second, row("latest")))
            .is_empty()
    );
    assert_eq!(slash_rows(&mut app, "latest", now), ["/latest  d  skill"]);
    // Its answer is used once: a repeat of the first id still changes nothing.
    assert!(
        app.on_line(commands_answer(&first, row("older")))
            .is_empty()
    );
    assert_eq!(slash_rows(&mut app, "latest", now), ["/latest  d  skill"]);
}

#[test]
fn turn_started_asks_again_and_the_latest_answer_fills_the_list() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    let first = attached_asking(&mut app, now);
    let lines = app.on_line(turn_started(S_A, "hi"));
    // `docs/tui.md`, "Slash commands": one `commands` request per `turn_started` (`docs/testing.md`, "Event streams").
    assert_eq!(lines.len(), 1);
    let again = parse(&lines[0]);
    assert_eq!(again["command"], "commands");
    assert_eq!(again["session_id"], S_A);
    let second = again["id"].as_str().unwrap_or_default().to_owned();
    assert_ne!(first, second);
    let row = |name: &str| serde_json::json!([{"name": name, "description": "d", "tag": "skill"}]);
    // The older answer arrives after the turn start: ignored.
    assert!(
        app.on_line(commands_answer(&first, row("older")))
            .is_empty()
    );
    assert_eq!(slash_rows(&mut app, "older", now), ["no matches"]);
    assert!(
        app.on_line(commands_answer(&second, row("latest")))
            .is_empty()
    );
    assert_eq!(slash_rows(&mut app, "latest", now), ["/latest  d  skill"]);
}

#[test]
fn each_replayed_turn_started_asks_commands_again() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    let first = attached_asking(&mut app, now);
    // Replayed history carries the same lines with sequence numbers: each
    // replayed turn start asks `commands` again.
    let mut ids = Vec::new();
    for (at, text) in [(1u64, "first"), (2, "second")] {
        let mut line = turn_started(S_A, text);
        if let Line::Session(envelope) = &mut line {
            envelope.seq = Some(contract::Seq(at));
        }
        let lines = app.on_line(line);
        // `docs/tui.md`, "Slash commands": one `commands` request per `turn_started` (`docs/testing.md`, "Event streams").
        assert_eq!(lines.len(), 1, "replayed turn {at}");
        let asked = parse(&lines[0]);
        assert_eq!(asked["command"], "commands");
        assert_eq!(asked["session_id"], S_A);
        ids.push(asked["id"].as_str().unwrap_or_default().to_owned());
    }
    assert_ne!(first, ids[0]);
    assert_ne!(ids[0], ids[1]);
    let row = |name: &str| serde_json::json!([{"name": name, "description": "d", "tag": "skill"}]);
    assert!(
        app.on_line(commands_answer(&ids[1], row("latest")))
            .is_empty()
    );
    assert_eq!(slash_rows(&mut app, "latest", now), ["/latest  d  skill"]);
}

#[test]
fn the_opening_messages_skills_no_longer_feed_the_list() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attached_asking(&mut app, now);
    let opening = session_line(
        S_A,
        "opening_message",
        serde_json::json!({
            "environment": {"date": "2026-10-06", "os": "macos", "arch": "aarch64",
                "shell": "zsh", "workspace": "/w", "session_log": "/l"},
            "instruction_files": [],
            "skills": [{"name": "tdd", "description": "d", "path": "/s/tdd/SKILL.md",
                "source": "repository"}],
        }),
        None,
    );
    assert!(app.on_line(opening).is_empty());
    // The opening message's skills never feed the list: `/td` finds
    // no row, so the panel holds only its dim row.
    assert_eq!(slash_rows(&mut app, "td", now), ["no matches"]);
}

#[test]
fn a_commands_answer_from_another_session_is_ignored() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    let id = attached_asking(&mut app, now);
    let mut answer = commands_answer(
        &id,
        serde_json::json!([{"name": "tdd", "description": "d", "tag": "skill"}]),
    );
    if let Line::Session(envelope) = &mut answer {
        envelope.session_id = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    }
    assert!(app.on_line(answer).is_empty());
    // The foreign answer fills nothing: `/td` finds no row, so the
    // panel holds only its dim row.
    assert_eq!(slash_rows(&mut app, "td", now), ["no matches"]);
}

/// A command line's `command` and its `args`.
fn command_of(line: &serde_json::Value) -> (String, serde_json::Value) {
    (
        line.get("command")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        line.get("args").cloned().unwrap_or_default(),
    )
}

/// An app attached to `S_A`, busy, with two queued rows `c_1` and `c_2`.
fn queued(now: std::time::Instant) -> App {
    let mut app = app();
    attach(&mut app, now, S_A);
    app.on_line(turn_started(S_A, "hi"));
    app.on_line(steering_queue(
        S_A,
        &[("first", Some("c_1")), ("second", Some("c_2"))],
    ));
    app
}

#[test]
fn the_latest_steering_queue_wins_and_another_sessions_is_ignored() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = queued(clock.now());
    assert_eq!(app.steering(), ["↳ first", "↳ second"]);
    app.on_line(steering_queue(
        "s_bbbbbbbbbbbbbbbb",
        &[("other", Some("c_9"))],
    ));
    assert_eq!(app.steering(), ["↳ first", "↳ second"]);
    app.on_line(steering_queue(S_A, &[("second", Some("c_2"))]));
    assert_eq!(app.steering(), ["↳ second"]);
    // A turn ending leaves the queue; only a `steering_queue` changes it.
    app.on_line(turn_completed(S_A, "completed"));
    assert_eq!(app.steering(), ["↳ second"]);
    app.on_line(steering_queue(S_A, &[]));
    assert!(app.steering().is_empty());
}

#[test]
fn alt_arrows_select_rows_stashing_and_restoring_the_draft() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = queued(now);
    for ch in "draft".chars() {
        app.on_key(Key::Char(ch), now);
    }
    assert_eq!(app.on_key(Key::AltUp, now), Effect::None);
    assert_eq!(app.draft(), "second");
    assert_eq!(app.steering(), ["↳ first", "▸ second"]);
    app.on_key(Key::AltUp, now);
    assert_eq!(app.draft(), "first");
    app.on_key(Key::AltDown, now);
    app.on_key(Key::AltDown, now);
    assert_eq!(app.draft(), "draft");
    assert_eq!(app.steering(), ["↳ first", "↳ second"]);
}

#[test]
fn enter_on_a_selected_row_drops_it_then_steers_the_edit() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = queued(now);
    for ch in "draft".chars() {
        app.on_key(Key::Char(ch), now);
    }
    app.on_key(Key::AltUp, now);
    app.on_key(Key::Backspace, now);
    app.on_key(Key::Char('D'), now);
    let lines = sent(app.on_key(Key::Enter, now));
    assert_eq!(lines.len(), 2);
    assert_eq!(
        command_of(&lines[0]),
        (
            "steer_drop".to_owned(),
            serde_json::json!({"command_id": "c_2"})
        )
    );
    assert_eq!(
        command_of(&lines[1]),
        (
            "steer".to_owned(),
            serde_json::json!({"content": [{"type": "text", "text": "seconD"}]})
        )
    );
    assert_eq!(
        lines[1]
            .get("session_id")
            .and_then(serde_json::Value::as_str),
        Some(S_A)
    );
    assert_ne!(lines[0].get("id"), lines[1].get("id"));
    // The stash is back, and the selection is gone.
    assert_eq!(app.draft(), "draft");
    assert_eq!(app.steering(), ["↳ first", "↳ second"]);

    // Another client dropped the row first: the rejected `steer_drop`
    // changes nothing and shows nothing.
    let rejected = |line: &serde_json::Value| {
        session_line(
            S_A,
            "command_rejected",
            serde_json::json!({
                "command_id": line.get("id"),
                "code": "stale_request",
                "message": "gone",
            }),
            None,
        )
    };
    app.on_line(rejected(&lines[0]));
    assert_eq!(app.draft(), "draft");
    assert!(app.notice().is_none());
    // A rejected `steer` puts its edited text back into an empty draft.
    app.on_key(Key::CtrlC, now);
    app.on_line(rejected(&lines[1]));
    assert_eq!(app.draft(), "seconD");
}

#[test]
fn alt_x_drops_the_selected_row_or_every_row() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = queued(now);
    let lines = sent(app.on_key(Key::AltX, now));
    let drops: Vec<_> = lines.iter().map(command_of).collect();
    assert_eq!(
        drops,
        [
            (
                "steer_drop".to_owned(),
                serde_json::json!({"command_id": "c_1"})
            ),
            (
                "steer_drop".to_owned(),
                serde_json::json!({"command_id": "c_2"})
            ),
        ]
    );
    app.on_key(Key::AltUp, now);
    app.on_key(Key::AltUp, now);
    let lines = sent(app.on_key(Key::AltX, now));
    assert_eq!(lines.len(), 1);
    assert_eq!(
        command_of(&lines[0]).1,
        serde_json::json!({"command_id": "c_1"})
    );
    // The row leaving the queue restores the draft.
    app.on_line(steering_queue(S_A, &[("second", Some("c_2"))]));
    assert_eq!(app.draft(), "");
    // An empty queue sends nothing.
    app.on_line(steering_queue(S_A, &[]));
    assert_eq!(app.on_key(Key::AltX, now), Effect::None);
}

#[test]
fn esc_with_a_row_selected_clears_it_and_does_not_cancel() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = queued(now);
    app.on_key(Key::AltUp, now);
    assert_eq!(app.on_key(Key::Esc, now), Effect::None);
    assert_eq!(app.draft(), "");
    assert_eq!(app.steering(), ["↳ first", "↳ second"]);
    // With nothing selected, Esc cancels again.
    let lines = sent(app.on_key(Key::Esc, now));
    assert_eq!(command_of(&lines[0]).0, "cancel");
}

#[test]
fn select_and_drop_steering_by_index() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = queued(now);
    app.on_line(steering_queue(
        S_A,
        &[("first", Some("c_1")), ("fiber's", None)],
    ));
    app.select_steering(1);
    assert_eq!(app.draft(), "");
    app.select_steering(0);
    assert_eq!(app.draft(), "first");
    assert_eq!(app.drop_steering(1), Effect::None);
    assert_eq!(app.drop_steering(5), Effect::None);
    let lines = sent(app.drop_steering(0));
    assert_eq!(lines.len(), 1);
    assert_eq!(
        command_of(&lines[0]),
        (
            "steer_drop".to_owned(),
            serde_json::json!({"command_id": "c_1"})
        )
    );
}

#[test]
fn steering_keys_send_nothing_without_a_connection() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = queued(now);
    app.disconnected();
    assert_eq!(app.on_key(Key::AltX, now), Effect::None);
    app.on_key(Key::AltUp, now);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(app.draft(), "second");
    assert_eq!(app.steering(), ["↳ first", "▸ second"]);
}

#[test]
fn slash_name_sends_name_and_clears_the_draft() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, S_A);
    let lines = sent(send(&mut app, "/name  Fix the parser ", now));
    assert_eq!(lines.len(), 1);
    assert_eq!(
        command_of(&lines[0]),
        (
            "name".to_owned(),
            serde_json::json!({"text": "Fix the parser"})
        )
    );
    assert_eq!(
        lines[0]
            .get("session_id")
            .and_then(serde_json::Value::as_str),
        Some(S_A)
    );
    assert_eq!(app.draft(), "");
    // Alone it clears the name; during a turn it is still `name`.
    app.on_line(turn_started(S_A, "hi"));
    let lines = sent(send(&mut app, "/name", now));
    assert_eq!(
        command_of(&lines[0]),
        ("name".to_owned(), serde_json::json!({"text": ""}))
    );
    // A word that only starts with it is refused, keeping the draft.
    assert_eq!(send(&mut app, "/named", now), Effect::None);
    assert_eq!(
        app.notice(),
        Some("Unknown command /named. Type / for the list.")
    );
    assert_eq!(app.draft(), "/named");
}

#[test]
fn a_rejected_name_is_a_notice_and_returns_the_draft() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    attach(&mut app, now, S_A);
    let lines = sent(send(&mut app, "/name x", now));
    let rejected = session_line(
        S_A,
        "command_rejected",
        serde_json::json!({"command_id": lines[0].get("id"), "code": "closing",
            "message": "The session is closing."}),
        None,
    );
    app.on_line(rejected);
    assert_eq!(app.notice(), Some("The session is closing."));
    assert_eq!(app.draft(), "/name x");
}

#[test]
fn slash_name_with_no_session_clears_the_draft_with_a_notice() {
    let clock = fakes::clock::FakeClock::new();
    let now = clock.now();
    let mut app = app();
    connect(&mut app);
    assert_eq!(send(&mut app, "/name x", now), Effect::None);
    assert_eq!(app.notice(), Some("No session on screen."));
    assert_eq!(app.draft(), "");
}

#[test]
fn session_named_sets_the_name_and_null_clears_it() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), S_A);
    assert_eq!(app.name(), None);
    let named = |session: &str, name: serde_json::Value| {
        session_line(
            session,
            "session_named",
            serde_json::json!({"name": name, "by": "person"}),
            None,
        )
    };
    app.on_line(named(S_A, serde_json::json!("Fix the parser")));
    assert_eq!(app.name(), Some("Fix the parser"));
    app.on_line(named("s_bbbbbbbbbbbbbbbb", serde_json::json!("Other")));
    assert_eq!(app.name(), Some("Fix the parser"));
    app.on_line(session_line(
        S_A,
        "session_named",
        serde_json::json!({"name": "Parser work", "by": "model"}),
        None,
    ));
    assert_eq!(app.name(), Some("Parser work"));
    app.on_line(named(S_A, serde_json::Value::Null));
    assert_eq!(app.name(), None);
}

/// `n` numbered lines joined by line breaks.
fn numbered(n: usize) -> String {
    (1..=n)
        .map(|at| format!("l{at}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text part a prompt or steer line carries.
fn content_text(line: &str) -> String {
    parse(line)
        .pointer("/args/content/0/text")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn enter_sends_the_draft_with_its_tokens_expanded() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_key(Key::Char('a'), now);
    app.on_edit(Edit::Paste(numbered(11)));
    assert_eq!(app.input().rows(80), vec!["› a[Pasted text #1 · 11 lines]"]);
    let line = one_line(app.on_key(Key::Enter, now));
    assert_eq!(content_text(&line), format!("a{}", numbered(11)));
    assert!(app.input().is_empty());
    // The next draft numbers its tokens from 1 again.
    app.on_edit(Edit::Paste(numbered(11)));
    assert_eq!(app.input().rows(80), vec!["› [Pasted text #1 · 11 lines]"]);
}

#[test]
fn shift_enter_and_ctrl_j_insert_line_breaks() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_key(Key::Char('a'), now);
    app.on_edit(Edit::ShiftEnter);
    app.on_key(Key::Char('b'), now);
    app.on_edit(Edit::CtrlJ);
    app.on_key(Key::Char('c'), now);
    assert_eq!(app.draft(), "a\nb\nc");
    let line = one_line(app.on_key(Key::Enter, now));
    assert_eq!(content_text(&line), "a\nb\nc");
}

#[test]
fn editing_keys_move_and_delete_in_the_draft() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    for ch in "one two".chars() {
        app.on_key(Key::Char(ch), now);
    }
    app.on_edit(Edit::WordLeft);
    app.on_edit(Edit::Left);
    app.on_key(Key::Char('!'), now);
    assert_eq!(app.draft(), "one! two");
    app.on_edit(Edit::WordRight);
    app.on_edit(Edit::DeleteWord);
    assert_eq!(app.draft(), "one! ");
    app.on_edit(Edit::LineStart);
    app.on_edit(Edit::Delete);
    app.on_edit(Edit::Right);
    app.on_key(Key::Backspace, now);
    assert_eq!(app.draft(), "e! ");
    app.on_edit(Edit::LineEnd);
    app.on_key(Key::Char('x'), now);
    assert_eq!(app.draft(), "e! x");
}

#[test]
fn up_and_down_move_through_a_draft_of_several_lines() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    for ch in "ab".chars() {
        app.on_key(Key::Char(ch), now);
    }
    app.on_edit(Edit::ShiftEnter);
    app.on_key(Key::Char('c'), now);
    assert_eq!(app.on_key(Key::Up, now), Effect::None);
    app.on_key(Key::Char('!'), now);
    assert_eq!(app.draft(), "a!b\nc");
    app.on_key(Key::Down, now);
    app.on_key(Key::Char('?'), now);
    assert_eq!(app.draft(), "a!b\nc?");
}

#[test]
fn ctrl_c_clears_a_draft_with_tokens() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.on_edit(Edit::Paste(numbered(11)));
    app.on_edit(Edit::Paste(numbered(11)));
    assert_eq!(app.on_key(Key::CtrlC, now), Effect::None);
    assert!(app.input().is_empty());
    assert!(!app.hint());
    app.on_edit(Edit::Paste(numbered(11)));
    assert_eq!(app.input().rows(80), vec!["› [Pasted text #1 · 11 lines]"]);
}

#[test]
fn an_editing_key_disarms_ctrl_c() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.on_key(Key::CtrlC, now);
    assert!(app.hint());
    app.on_edit(Edit::Left);
    assert!(!app.hint());
    assert_eq!(app.on_key(Key::CtrlC, now), Effect::None);
}

#[test]
fn the_input_box_grows_to_a_third_of_the_screen() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    app.attach(contract::SessionId(S_A.to_owned()));
    assert_eq!(app.input_height_at(app.column_width()), 1);
    assert_eq!(app.conversation_height(), 7);
    for _ in 0..2 {
        app.on_edit(Edit::ShiftEnter);
    }
    assert_eq!(app.input_height_at(app.column_width()), 3);
    assert_eq!(app.conversation_height(), 5);
    for _ in 0..5 {
        app.on_edit(Edit::ShiftEnter);
    }
    // 12 / 3 rows at most.
    assert_eq!(app.input_height_at(app.column_width()), 4);
    assert_eq!(app.conversation_height(), 4);
    app.set_size(60, 14);
    assert_eq!(app.input_height_at(app.column_width()), 4);
    app.set_size(60, 15);
    assert_eq!(app.input_height_at(app.column_width()), 5);
    // A screen under 3 rows still shows one.
    app.set_size(60, 2);
    assert_eq!(app.input_height_at(app.column_width()), 1);
    // Wrapped rows count.
    let mut app = self::app();
    app.set_size(10, 12);
    for _ in 0..9 {
        app.on_key(Key::Char('x'), now);
    }
    assert_eq!(app.input_height_at(app.column_width()), 2);
}

#[test]
fn the_panel_takes_editing_keys_first_and_a_paste_goes_to_its_feedback() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_key(Key::Char('d'), now);
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "permission_requested",
        serde_json::json!({"request_id": "r_1", "effects": ["executes"],
            "reversible": true, "step": "review"}),
        Some("a_1"),
    ));
    assert!(app.panel().is_some());
    for edit in [
        Edit::Left,
        Edit::WordLeft,
        Edit::LineStart,
        Edit::Delete,
        Edit::DeleteWord,
        Edit::ShiftEnter,
        Edit::CtrlJ,
    ] {
        app.on_edit(edit);
    }
    app.on_edit(Edit::Paste("no\nway".to_owned()));
    assert_eq!(app.draft(), "d");
    let feedback = app
        .panel()
        .and_then(|panel| panel.lines.get(4).cloned())
        .unwrap_or_default();
    assert_eq!(feedback, "▸ 2 Deny  no way");
}

/// The `args` of a command line.
fn args(line: &str) -> serde_json::Value {
    parse(line).get("args").cloned().unwrap_or_default()
}

#[test]
fn one_bang_sends_shell_with_send_true() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let line = one_line(send(&mut app, "!ls", now));
    let value = parse(&line);
    assert_eq!(value["command"], "shell");
    assert_eq!(value["session_id"], "s_aaaaaaaaaaaaaaaa");
    assert_eq!(
        args(&line),
        serde_json::json!({"command": "ls", "send": true})
    );
    assert!(app.input().is_empty());
}

#[test]
fn two_bangs_send_shell_with_send_false() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let line = one_line(send(&mut app, "!!git status", now));
    assert_eq!(
        args(&line),
        serde_json::json!({"command": "git status", "send": false})
    );
}

#[test]
fn a_bang_alone_is_a_prompt() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let line = one_line(send(&mut app, "!", now));
    assert_eq!(parse(&line)["command"], "prompt");
    assert_eq!(content_text(&line), "!");
}

#[test]
fn a_bang_command_expands_its_tokens() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_key(Key::Char('!'), now);
    app.on_edit(Edit::Paste(numbered(11)));
    let line = one_line(app.on_key(Key::Enter, now));
    assert_eq!(args(&line)["command"], numbered(11).as_str());
    assert_eq!(args(&line)["send"], true);
}

#[test]
fn a_bang_command_before_a_session_says_start_one_first() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    connect(&mut app);
    assert_eq!(send(&mut app, "!!ls", now), Effect::None);
    assert_eq!(app.notice(), Some("Start a session first."));
    assert_eq!(app.draft(), "!!ls");
    // While `start` waits for its answer, the same.
    let mut app = self::app();
    started(&mut app, now);
    assert_eq!(send(&mut app, "!ls", now), Effect::None);
    assert_eq!(app.notice(), Some("Start a session first."));
    assert_eq!(app.draft(), "!ls");
}

#[test]
fn a_bang_command_during_a_turn_is_shell_not_steer() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    let line = one_line(send(&mut app, "!!ls", now));
    assert_eq!(parse(&line)["command"], "shell");
    let line = one_line(send(&mut app, "!ls", now));
    assert_eq!(parse(&line)["command"], "shell");
}

/// A `command_accepted` on the session stream for `id` with `result`.
fn accepted(id: &str, result: Option<serde_json::Value>) -> Line {
    let mut payload = serde_json::json!({"command_id": id});
    if let (Some(result), Some(object)) = (result, payload.as_object_mut()) {
        object.insert("result".to_owned(), result);
    }
    session_line("s_aaaaaaaaaaaaaaaa", "command_accepted", payload, None)
}

/// The id of a command line.
fn id_of(line: &str) -> String {
    parse(line)["id"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn a_show_only_result_is_one_item() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!!git status", now)));
    let result = serde_json::json!({"output": "clean\n",
        "process": {"exit_code": 0, "timed_out": false}});
    app.on_line(accepted(&id, Some(result.clone())));
    assert_eq!(
        texts(&app),
        vec!["! git status", "only you see this", "clean", "exit 0"]
    );
    // A repeat of the answer shows nothing more.
    app.on_line(accepted(&id, Some(result)));
    assert_eq!(app.lines().len(), 4);
}

#[test]
fn a_sent_command_shows_once_from_its_event() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!ls", now)));
    // Even an answer carrying a result shows nothing for `send` true.
    app.on_line(accepted(
        &id,
        Some(serde_json::json!({"output": "a",
            "process": {"exit_code": 0, "timed_out": false}})),
    ));
    assert!(app.lines().is_empty());
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "shell_command",
        serde_json::json!({"command": "ls", "output": "a\n",
            "process": {"exit_code": 2, "timed_out": false}}),
        None,
    ));
    assert_eq!(
        texts(&app),
        vec!["! ls", "sent with your next prompt", "a", "exit 2"]
    );
}

#[test]
fn a_prompt_answer_with_a_shell_shaped_result_shows_nothing() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!!ls", now)));
    // The `!!` draws its running row when it is sent; no answer but its
    // own adds another.
    let running = vec!["! ls", "only you see this", "running"];
    assert_eq!(texts(&app), running);
    let line = one_line(send(&mut app, "hello", now));
    app.on_line(accepted(
        &id_of(&line),
        Some(serde_json::json!({"output": "a",
            "process": {"exit_code": 0, "timed_out": false}})),
    ));
    assert_eq!(texts(&app), running);
    app.on_line(accepted(&id, None));
    assert_eq!(texts(&app), running);
}

#[test]
fn a_rejected_bang_command_returns_to_an_empty_draft() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!!ls", now)));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "no"}),
        None,
    ));
    assert_eq!(app.notice(), Some("no"));
    assert_eq!(app.draft(), "!!ls");
}

#[test]
fn shell_answer_reaches_its_handler() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!!git status", now)));
    assert_eq!(app.outbox.waiting(&id), Some(crate::app::Waiting::Shell));
    let result = serde_json::json!({"output": "clean\n",
        "process": {"exit_code": 0, "timed_out": false}});
    app.on_line(accepted(&id, Some(result)));
    // The accept folds the run's output into the conversation.
    assert_eq!(
        texts(&app),
        vec!["! git status", "only you see this", "clean", "exit 0"]
    );
    assert_eq!(app.outbox.waiting(&id), None);
}

#[test]
fn shell_tag_is_gone_after_answer() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!ls", now)));
    let result = serde_json::json!({"output": "clean\n",
        "process": {"exit_code": 0, "timed_out": false}});
    app.on_line(accepted(&id, Some(result)));
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(!app.outbox.pending.contains_key(&id));
}

#[test]
fn shell_after_refusal() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!ls", now)));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "no"}),
        None,
    ));
    // The refusal names its error, puts the draft back, and settles
    // the run's wait with its entry.
    assert_eq!(app.notice(), Some("no"));
    assert_eq!(app.draft(), "!ls");
    assert_eq!(app.outbox.waiting(&id), None);
    assert!(!app.outbox.pending.contains_key(&id));
}

/// The box's top-edge row and first draft row in a whole rendered
/// screen, found from the rule between the draft and the chrome.
fn shell_box_rows(shown: &str) -> (String, String) {
    let rule = shown
        .lines()
        .position(|row| {
            let trimmed: String = row
                .chars()
                .filter(|cell| !matches!(cell, ' ' | '▌' | '│'))
                .collect();
            !trimmed.is_empty() && trimmed.chars().all(|cell| cell == '─')
        })
        .expect("a rule row");
    let edge = shown
        .lines()
        .nth(rule - 2)
        .expect("a top-edge row")
        .to_owned();
    let draft = shown
        .lines()
        .nth(rule - 1)
        .expect("a first draft row")
        .chars()
        // Past the grip's column.
        .skip(1)
        .collect();
    (edge, draft)
}

/// Renders `app` whole on an 80 by 12 screen as text.
fn shell_screen(app: &App) -> String {
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

#[test]
fn shell_row_rejection_draws_the_error_row() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!!ls", now)));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "no"}),
        None,
    ));
    assert_eq!(app.notice(), Some("no"));
    assert_eq!(app.draft(), "!!ls");
    assert_eq!(texts(&app), vec!["! ls", "busy: no"]);
}

#[test]
fn shell_row_non_shell_pending_draws_no_row() {
    // The error row needs a shell run: any other pending kind keeps
    // the notice and the draft alone, even with a shell-shaped draft.
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let mut draft = crate::input::Draft::default();
    draft.set("!ls");
    app.outbox
        .pending
        .insert("c_test".to_owned(), (crate::app::Kind::Prompt, draft));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": "c_test", "code": "busy", "message": "no"}),
        None,
    ));
    assert_eq!(app.notice(), Some("no"));
    assert!(app.lines().is_empty());
}

#[test]
fn shell_row_running_chrome_settles_into_the_noted_row() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(80, 12);
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!echo hi", now)));
    // While the run flies the box carries the sent label, and the
    // draft prompt stays plain: the run, not the empty draft, marks.
    assert_eq!(app.shell_running_send(), Some(true));
    let (edge, draft) = shell_box_rows(&shell_screen(&app));
    assert!(edge.ends_with("shell"), "running label, got {edge:?}");
    assert!(
        draft.starts_with("▌ ›"),
        "plain prompt while running, got {draft:?}"
    );
    // The answer settles the run before its event draws the row.
    app.on_line(accepted(
        &id,
        Some(serde_json::json!({"output": "hi\n",
            "process": {"exit_code": 0, "timed_out": false}})),
    ));
    assert_eq!(app.shell_running_send(), None);
    assert!(
        !shell_screen(&app).contains("shell"),
        "label settles with the run"
    );
    assert!(app.lines().is_empty());
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "shell_command",
        serde_json::json!({"command": "echo hi", "output": "hi\n",
            "process": {"exit_code": 0, "timed_out": false}}),
        None,
    ));
    assert_eq!(
        texts(&app),
        vec!["! echo hi", "sent with your next prompt", "hi", "exit 0"]
    );
}

#[test]
fn shell_row_mixed_pending_runs_read_as_sending() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(80, 12);
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let _ = one_line(send(&mut app, "!!a", now));
    let _ = one_line(send(&mut app, "!b", now));
    assert_eq!(app.shell_running_send(), Some(true));
    let (edge, _) = shell_box_rows(&shell_screen(&app));
    assert!(edge.ends_with("shell"), "sending wins, got {edge:?}");
}

/// A hub `command_rejected` naming `session`.
fn hub_refused(id: &str, session: Option<&str>) -> Line {
    let mut payload = serde_json::json!({"command_id": id, "code": "busy", "message": "no"});
    if let Some(session) = session {
        payload
            .as_object_mut()
            .expect("an object payload")
            .insert("session_id".to_owned(), serde_json::json!(session));
    }
    Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: payload.as_object().cloned().unwrap_or_default(),
    })
}

#[test]
fn shell_row_hub_rejection_after_a_switch_lands_on_attached() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, S_A);
    let id = id_of(&one_line(send(&mut app, "!!ls", now)));
    app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()));
    app.on_line(hub_refused(&id, Some(S_A)));
    assert_eq!(app.notice(), Some("no"));
    assert_eq!(app.draft(), "!!ls");
    // The row lands on the attached screen, beside its notice,
    // exactly once...
    assert_eq!(texts(&app), vec!["! ls", "busy: no"]);
    // ...and switching back stores nothing more for the old session.
    app.attach(contract::SessionId(S_A.to_owned()));
    assert_eq!(texts(&app), vec!["! ls", "busy: no"]);
}

#[test]
fn shell_row_hub_rejection_without_a_session_lands_attached() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, S_A);
    let id = id_of(&one_line(send(&mut app, "!!ls", now)));
    app.on_line(hub_refused(&id, None));
    assert_eq!(texts(&app), vec!["! ls", "busy: no"]);
}

#[test]
fn shell_output_marks_new_lines_while_scrolled_up() {
    // `shell_command` changes no card, so only the shell item marks the
    // scroll: `&=` would leave it unmarked.
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    for n in 0..30 {
        app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", &format!("hi {n}")));
        app.on_line(turn_completed("s_aaaaaaaaaaaaaaaa", "completed"));
    }
    app.on_key(Key::PageUp, now);
    assert!(app.top().is_some());
    assert!(!app.has_new());
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "shell_command",
        serde_json::json!({"command": "ls", "output": "a\n",
            "process": {"exit_code": 2, "timed_out": false}}),
        None,
    ));
    assert!(app.has_new());
}

#[test]
fn a_started_shell_row_marks_new_lines_while_scrolled_up() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    for n in 0..30 {
        app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", &format!("hi {n}")));
        app.on_line(turn_completed("s_aaaaaaaaaaaaaaaa", "completed"));
    }
    app.on_key(Key::PageUp, now);
    assert!(app.top().is_some());
    assert!(!app.has_new());

    // The start line is already folded; only its fresh live row marks the scroll.
    app.on_line(shell_started("c_fresh", "srv"));

    assert!(app.has_new());
}

#[test]
fn an_answered_shell_command_marks_new_lines_while_scrolled_up() {
    // `command_accepted` changes no card either: the answered shell item
    // alone marks the scroll.
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    for n in 0..30 {
        app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", &format!("hi {n}")));
        app.on_line(turn_completed("s_aaaaaaaaaaaaaaaa", "completed"));
    }
    let id = id_of(&one_line(send(&mut app, "!!ls", now)));
    app.on_key(Key::PageUp, now);
    assert!(app.top().is_some());
    assert!(!app.has_new());
    app.on_line(accepted(
        &id,
        Some(serde_json::json!({"output": "a",
            "process": {"exit_code": 0, "timed_out": false}})),
    ));
    assert!(app.has_new());
}

#[test]
fn a_shell_delta_marks_new_lines_while_scrolled_up() {
    // A streamed delta changes no card: only the live row marks the
    // scroll, so `&=` in its place would leave it unmarked.
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    for n in 0..30 {
        app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", &format!("hi {n}")));
        app.on_line(turn_completed("s_aaaaaaaaaaaaaaaa", "completed"));
    }
    app.on_line(shell_started("c_1", "srv"));
    app.on_key(Key::PageUp, now);
    assert!(app.top().is_some());
    assert!(!app.has_new());
    app.on_line(shell_delta("c_1", "a\n"));
    assert!(app.has_new());
}

#[test]
fn a_settled_live_row_marks_new_lines_while_scrolled_up() {
    // Settling a live row changes no card either: only the settle marks
    // the scroll, so `&=` in its place would leave it unmarked.
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    for n in 0..30 {
        app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", &format!("hi {n}")));
        app.on_line(turn_completed("s_aaaaaaaaaaaaaaaa", "completed"));
    }
    app.on_line(shell_started("c_1", "srv"));
    app.on_line(shell_delta("c_1", "up\n"));
    app.on_key(Key::PageUp, now);
    assert!(app.top().is_some());
    assert!(!app.has_new());
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "fiber_started",
        serde_json::json!({"version": "0.0.1", "resumed": true}),
        None,
    ));
    assert!(app.has_new());
}

#[test]
fn a_resumed_open_turn_marks_new_lines_while_scrolled_up_without_a_running_shell() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    app.set_size(60, 12);
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    for n in 0..30 {
        app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", &format!("hi {n}")));
        app.on_line(turn_completed("s_aaaaaaaaaaaaaaaa", "completed"));
    }
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "still running"));
    app.on_key(Key::PageUp, now);
    assert!(app.top().is_some());
    assert!(!app.has_new());

    // The open turn changes in the fold; with no shell row, settlement is false.
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "fiber_started",
        serde_json::json!({"version": "0.0.1", "resumed": true}),
        None,
    ));

    assert!(app.has_new());
}

/// A hub `stream_closed` for `session`.
fn stream_closed(session: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: contract::HubEventKind::StreamClosed,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"session_id": session})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

#[test]
fn stream_closed_for_the_open_session_is_one_notice_and_keeps_the_lines() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(turn_started("s_aaaaaaaaaaaaaaaa", "hi"));
    let before = texts(&app);
    assert!(app.on_line(stream_closed("s_aaaaaaaaaaaaaaaa")).is_empty());
    assert_eq!(
        app.notice(),
        Some("this session's log can't be read past here; reopen the session to try again")
    );
    assert_eq!(
        app.notices().into_iter().next(),
        Some(crate::app::NoticeLine::Notice {
            id: 0,
            code: ErrorCode::StreamClosed,
            text: "this session's log can't be read past here; reopen the session to try again"
                .to_owned(),
        })
    );
    assert_eq!(texts(&app), before);
}

#[test]
fn stream_closed_for_another_session_shows_no_notice() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    assert!(app.on_line(stream_closed("s_bbbbbbbbbbbbbbbb")).is_empty());
    assert!(app.notice().is_none());
}

#[test]
fn stream_closed_with_no_session_open_shows_no_notice() {
    let mut app = app();
    assert!(app.on_line(stream_closed("s_aaaaaaaaaaaaaaaa")).is_empty());
    assert!(app.notice().is_none());
}

#[test]
fn an_approval_names_its_session_by_the_session_name() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "session_named",
        serde_json::json!({"name": "Fix the parser", "by": "person"}),
        None,
    ));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "permission_requested",
        serde_json::json!({"request_id": "r_1", "effects": ["executes"],
            "reversible": true, "step": "review"}),
        Some("a_1"),
    ));
    let header = app
        .panel()
        .map(|panel| panel.lines[0].clone())
        .unwrap_or_default();
    assert!(
        header.starts_with("Approval 1 of 1 · Fix the parser"),
        "{header}"
    );
}

#[test]
fn the_more_row_is_a_focus_stop() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = app();
    attach(&mut app, clock.now(), "s_aaaaaaaaaaaaaaaa");
    let session = "s_aaaaaaaaaaaaaaaa";
    app.on_line(turn_started(session, "hi"));
    app.on_line(session_line(
        session,
        "step_started",
        serde_json::json!({}),
        None,
    ));
    app.on_line(session_line(
        session,
        "tool_call_requested",
        serde_json::json!({"name": "read", "arguments": {"path": "notes.txt"}}),
        Some("a_1"),
    ));
    let text = (1..=25)
        .map(|n| format!("L{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.on_line(session_line(
        session,
        "tool_call_completed",
        serde_json::json!({"status": "completed",
            "content": [{"type": "text", "text": text}],
            "details": {"start_line": 1}}),
        Some("a_1"),
    ));
    // Open the ledger, then the call past its twenty lines.
    let group = app
        .targets()
        .into_iter()
        .find_map(|(_, target)| matches!(target, crate::app::Target::Group(_)).then_some(target))
        .expect("a group target");
    app.open(group);
    let call = app
        .targets()
        .into_iter()
        .find_map(|(_, target)| matches!(target, crate::app::Target::Call(_)).then_some(target))
        .expect("a call target");
    app.open(call);
    assert!(
        texts(&app)
            .iter()
            .any(|line| line.contains("… 5 more lines (Enter to view)")),
        "{:?}",
        texts(&app)
    );
    assert!(
        app.targets()
            .into_iter()
            .any(|(_, target)| matches!(target, crate::app::Target::CallView(_))),
        "the more row is a focus stop"
    );
}

/// An until wait is the session's own `Until` pass: another session's
/// boundary, or a pass that holds no boundary, waits for nothing.
#[test]
fn until_waited_needs_the_sessions_own_until_pass() {
    use super::Pass;
    let session = contract::SessionId(S_A.to_owned());
    let other = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    let mut app = app();
    assert!(!app.until_waited(&session), "no pass waits");
    app.passes.push((other, Pass::Until(contract::Seq(0))));
    assert!(
        !app.until_waited(&session),
        "another session's boundary waits"
    );
    app.passes.push((session.clone(), Pass::Pending));
    assert!(
        !app.until_waited(&session),
        "a pending pass holds no boundary"
    );
    app.passes
        .push((session.clone(), Pass::Until(contract::Seq(7))));
    assert!(app.until_waited(&session), "its own boundary waits");
}

#[test]
fn a_replayed_fiber_exit_does_not_stop_the_attached_session() {
    use super::Pass;

    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, S_A);
    let session = contract::SessionId(S_A.to_owned());
    let call = crate::app::testkit::envelope_with_metadata(
        contract::events::EventKind::from_name("tool_call_requested"),
        session.clone(),
        0,
        None,
        Some(contract::ActionId("a_1".to_owned())),
        None,
        serde_json::json!({"name": "shell", "arguments": {"command": "npm test"}})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    );
    app.on_line(Line::Session(call));
    let request = crate::app::testkit::envelope_with_metadata(
        contract::events::EventKind::from_name("permission_requested"),
        session.clone(),
        0,
        None,
        Some(contract::ActionId("a_1".to_owned())),
        None,
        serde_json::json!({
            "request_id": "r_1",
            "effects": ["executes"],
            "reversible": true,
            "step": "review",
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    );
    app.on_line(Line::Session(request));
    assert!(app.panel().is_some(), "the session has an approval request");
    app.passes
        .push((session.clone(), Pass::Until(contract::Seq(2))));
    let exit = crate::app::testkit::envelope_with_metadata(
        contract::events::EventKind::FiberExited,
        session,
        0,
        None,
        None,
        Some(contract::Seq(2)),
        serde_json::json!({
            "exit_code": 0,
            "usage": contract::shapes::Usage::default(),
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    );
    app.on_line(Line::Session(exit));
    assert!(
        app.panel().is_some(),
        "replaying the exit leaves the session's request in the queue"
    );
    app.disconnected();

    assert_eq!(
        app.next_retry(),
        Some(Duration::from_millis(500)),
        "a replayed exit is not the attached process's final live event"
    );
    assert_eq!(
        app.banner().as_deref(),
        Some("Connection lost · reconnecting (attempt 1)…")
    );
}

/// The borrowed `read_ref` seam reads `payload` exactly as the cloning
/// `read!` body does: the setup asserts the payload decodes through the
/// old body, then the parity assert compares the two.
fn read_parity<T>(payload: serde_json::Value)
where
    T: serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let map = payload.as_object().cloned().unwrap_or_default();
    let old = serde_json::from_value::<T>(serde_json::Value::Object(map.clone())).ok();
    assert!(old.is_some(), "setup: the payload decodes: {payload}");
    assert_eq!(super::read_ref::<T>(&map), old);
}

/// Both paths read `payload` as `None`: the payload is malformed for `T`.
fn read_none<T>(payload: serde_json::Value)
where
    T: serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let map = payload.as_object().cloned().unwrap_or_default();
    let old = serde_json::from_value::<T>(serde_json::Value::Object(map.clone())).ok();
    assert_eq!(old, None, "setup: the payload stays unreadable: {payload}");
    assert_eq!(super::read_ref::<T>(&map), None);
}

use contract::ErrorCode;
use contract::events::{
    AssistantMessageCompleted, CommandAccepted, CommandRejected, CompactionCompleted,
    CompactionStarted, ContextNudged, DelegateFinished, DelegateStarted, ExtensionUi, FiberExited,
    FiberStarted, InteractionRequested, InteractionResolved, JobCompleted, JobDelta, JobStarted,
    McpServerFailed, McpServerReady, ModelChanged, Notice, PermissionRequested, PreambleBuilt,
    ReasoningCompleted, RetryScheduled, Rewound, SessionNamed, SessionStarted, SessionStatus,
    ShellCommand, SteeringApplied, SteeringQueue, TextCompleted, TextDelta, ToolCallArgumentsDelta,
    ToolCallCompleted, ToolCallRequested, ToolCallStarted, TurnCompleted, TurnStarted,
    UsageRecorded,
};

#[test]
fn read_ref_matches_the_clone_for_command_outcomes() {
    read_parity::<CommandAccepted>(serde_json::json!({"command_id": "c_1"}));
    read_parity::<CommandAccepted>(
        serde_json::json!({"command_id": "c_1", "result": {"lines": []}}),
    );
    read_parity::<CommandRejected>(
        serde_json::json!({"command_id": "c_1", "code": "io_failed", "message": "no hub"}),
    );
    // An unknown field is ignored, like the old body.
    read_parity::<CommandAccepted>(serde_json::json!({"command_id": "c_1", "zzz_unknown": 1}));
    read_none::<CommandAccepted>(serde_json::json!({}));
    read_none::<CommandRejected>(serde_json::json!({"command_id": "c_1"}));
    read_none::<CommandRejected>(serde_json::json!({"command_id": "c_1", "code": 5}));
}

#[test]
fn read_ref_matches_the_clone_for_session_lines() {
    read_parity::<TurnStarted>(serde_json::json!({"input": []}));
    read_parity::<TurnStarted>(
        serde_json::json!({"input": [{"type": "message", "source": "driver", "content": [{"type": "text", "text": "hi"}]}]}),
    );
    read_parity::<TurnCompleted>(serde_json::json!({"outcome": "completed"}));
    read_parity::<ShellCommand>(
        serde_json::json!({"command": "ls", "output": "o", "process": {"timed_out": false}}),
    );
    read_parity::<SessionNamed>(serde_json::json!({"name": "n", "by": "person"}));
    read_parity::<SteeringQueue>(serde_json::json!({"messages": []}));
    read_parity::<Notice>(serde_json::json!({"code": "busy", "message": "m"}));
    read_none::<TurnStarted>(serde_json::json!({"input": "x"}));
    read_none::<TurnCompleted>(serde_json::json!({"outcome": "done"}));
    read_none::<SessionNamed>(serde_json::json!({"name": "n"}));
    read_none::<Notice>(serde_json::json!({"code": "busy"}));
}

#[test]
fn read_ref_matches_the_clone_for_approval_kinds() {
    // `try_from`: the line without repair keys converts.
    read_parity::<ToolCallRequested>(serde_json::json!({"name": "read", "arguments": {}}));
    read_parity::<PermissionRequested>(
        serde_json::json!({"request_id": "r_1", "effects": ["executes"], "reversible": true, "step": "standing_ask", "standing_rule": {"scope": "global", "prefix": "npm"}}),
    );
    read_parity::<InteractionRequested>(
        serde_json::json!({"request_id": "r_1", "kind": "confirm", "prompt": "P?"}),
    );
    read_parity::<InteractionResolved>(
        serde_json::json!({"request_id": "r_1", "by": "person", "confirmed": true}),
    );
    read_parity::<InteractionResolved>(
        serde_json::json!({"request_id": "r_1", "by": "fiber", "declined": true}),
    );
    read_none::<ToolCallRequested>(serde_json::json!({"name": "read"}));
    // `try_from`: a confirm carrying options is not a confirm.
    read_none::<InteractionRequested>(serde_json::json!({"request_id": "r_1", "kind": "confirm"}));
    read_none::<PermissionRequested>(
        serde_json::json!({"request_id": "r_1", "effects": ["executes"], "reversible": true, "step": "standing_ask"}),
    );
}

#[test]
fn read_ref_matches_the_clone_for_usage_and_retry() {
    read_parity::<UsageRecorded>(
        serde_json::json!({"generation_id": "g01w1", "model": "fake/m", "tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 2}, "input_bytes": 10, "cost": null}),
    );
    read_parity::<RetryScheduled>(
        serde_json::json!({"code": "busy", "attempt": 1, "last_attempt": 2, "delay_ms": 10}),
    );
    read_none::<UsageRecorded>(serde_json::json!({}));
    read_none::<RetryScheduled>(serde_json::json!({"code": "busy", "attempt": 1}));
}

#[test]
fn read_ref_matches_the_clone_for_jobs_and_delegates() {
    read_parity::<JobStarted>(
        serde_json::json!({"job_id": "j_1", "description": "d", "output_path": "/tmp/o"}),
    );
    read_parity::<DelegateStarted>(
        serde_json::json!({"job_id": "j_1", "delegate_session_id": "s_bbbbbbbbbbbbbbbb", "harness": "fiber", "model": "test/model", "workspace": "/w"}),
    );
    read_parity::<JobCompleted>(serde_json::json!({"job_id": "j_1", "status": "completed"}));
    read_parity::<JobDelta>(serde_json::json!({"job_id": "j_1"}));
    read_parity::<JobDelta>(serde_json::json!({"job_id": "j_1", "text": "out"}));
    read_parity::<DelegateFinished>(
        serde_json::json!({"job_id": "j_1", "text": "done", "usage": {"tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 2}, "cost": null, "subscription_cost": 0.0}}),
    );
    read_none::<JobStarted>(serde_json::json!({"job_id": "j_1"}));
    read_none::<JobCompleted>(serde_json::json!({"job_id": "j_1", "status": "won"}));
}

#[test]
fn read_ref_matches_the_clone_for_tool_call_progress() {
    // `flatten`: the declared effects ride beside the call's own keys.
    read_parity::<ToolCallStarted>(
        serde_json::json!({"effects": ["executes"], "reversible": true}),
    );
    read_parity::<ToolCallCompleted>(serde_json::json!({"status": "completed", "content": []}));
    read_parity::<ToolCallArgumentsDelta>(serde_json::json!({"index": 0, "text": "x"}));
    read_parity::<TextDelta>(serde_json::json!({"text": "t"}));
    read_parity::<TextCompleted>(serde_json::json!({"text": "t"}));
    read_parity::<ReasoningCompleted>(serde_json::json!({"text": "t"}));
    read_parity::<AssistantMessageCompleted>(serde_json::json!({"outcome": "completed"}));
    read_none::<ToolCallCompleted>(serde_json::json!({"status": "completed"}));
    read_none::<ToolCallStarted>(serde_json::json!({"reversible": true}));
}

#[test]
fn read_ref_matches_the_clone_for_session_lifecycle() {
    read_parity::<SessionStarted>(
        serde_json::json!({"workspace": "/w", "variables": {"path": "/bin", "names": [], "source": "inherited"}}),
    );
    read_parity::<SessionStatus>(
        serde_json::json!({"name": "fix", "workspace": "/w", "project": "-w", "started": 0, "calls": 0, "since": 0, "spend": {"tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 2}, "cost": 0.0, "subscription_cost": 0.0}, "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0, "state": "streaming"}),
    );
    read_parity::<FiberStarted>(serde_json::json!({"version": "0.0.1", "resumed": false}));
    read_parity::<FiberExited>(
        serde_json::json!({"exit_code": 0, "usage": {"tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 2}, "cost": null, "subscription_cost": 0.0}}),
    );
    read_parity::<Rewound>(serde_json::json!({"new_session_id": "s_bbbbbbbbbbbbbbbb", "seq": 1}));
    read_none::<SessionStarted>(serde_json::json!({"workspace": "/w"}));
    read_none::<FiberStarted>(serde_json::json!({"version": "0.0.1"}));
}

#[test]
fn read_ref_matches_the_clone_for_preamble_and_model() {
    read_parity::<PreambleBuilt>(
        serde_json::json!({"reason": "start", "model": "m", "context_window": 1000, "tool_choice": "auto", "cache_lifetime": "5m", "system_prompt": "s", "tools": []}),
    );
    read_parity::<ModelChanged>(
        serde_json::json!({"before": {"model": "a", "cache_lifetime": "5m"}, "after": {"model": "b", "cache_lifetime": "1h"}, "source": "driver"}),
    );
    read_none::<PreambleBuilt>(serde_json::json!({"reason": "start"}));
    read_none::<ModelChanged>(
        serde_json::json!({"before": {"model": "a", "cache_lifetime": "5m"}}),
    );
}

#[test]
fn read_ref_matches_the_clone_for_mcp_and_extension_ui() {
    read_parity::<McpServerFailed>(
        serde_json::json!({"server": "s", "reason": "died", "will_restart": true, "error": {"code": "busy", "message": "m"}}),
    );
    read_parity::<McpServerReady>(serde_json::json!({"server": "s"}));
    read_parity::<ExtensionUi>(serde_json::json!({"extension": "e", "status": "hi"}));
    read_parity::<ExtensionUi>(
        serde_json::json!({"extension": "e", "widget": "w", "lines": ["l"]}),
    );
    read_none::<McpServerReady>(serde_json::json!({}));
    read_none::<McpServerFailed>(serde_json::json!({"server": "s"}));
}

#[test]
fn read_ref_matches_the_clone_for_compaction_and_context() {
    read_parity::<CompactionStarted>(serde_json::json!({"trigger": "auto"}));
    read_parity::<CompactionCompleted>(
        serde_json::json!({"outcome": "completed", "tokens_before": 1000}),
    );
    read_parity::<ContextNudged>(serde_json::json!({"tokens": 1, "trigger_at": 2}));
    read_parity::<SteeringApplied>(
        serde_json::json!({"content": [{"type": "text", "text": "go"}], "source": "driver"}),
    );
    // A trigger outside the enum never decodes.
    read_none::<CompactionStarted>(serde_json::json!({"trigger": "manual"}));
    read_none::<ContextNudged>(serde_json::json!({"tokens": 1}));
}

// --------------------------------------- the first-block notice

/// Another session id, never the attached one.
const OTHER: &str = "s_cccccccccccccccc";

/// The session app with a fake seam answering empty notes.
fn notice_app() -> (App, Arc<Fake>) {
    let mut app = session_app();
    let fake = Arc::new(Fake::new(Vec::new()));
    set_notice_notes(&fake, "", "");
    app.set_configure(fake.clone() as Arc<dyn crate::Configure>);
    (app, fake)
}

fn notice_notes(global: &str, project: &str) -> ReviewerNotes {
    ReviewerNotes {
        global: NotesFile {
            file: PathBuf::from("/home/fiber/config.json"),
            text: global.to_owned(),
            version: "global-v1".to_owned(),
        },
        project: NotesFile {
            file: PathBuf::from("/home/fiber/projects/-w/config.json"),
            text: project.to_owned(),
            version: "project-v1".to_owned(),
        },
    }
}

fn set_notice_notes(fake: &Fake, global: &str, project: &str) {
    *fake.notes.lock().expect("notes lock") = Ok(notice_notes(global, project));
}

fn notice_failure(message: &str) -> ConfigureError {
    ConfigureError {
        code: contract::ErrorCode::IoFailed,
        message: message.to_owned(),
    }
}

/// A home row for `session`, so the trigger can bind its workspace.
fn notice_status(session: &str, workspace: &str, project: &str) -> Line {
    session_line(
        session,
        "session_status",
        serde_json::json!({
            "name": "work", "workspace": workspace, "project": project,
            "state": "idle", "since": 0, "started": 0, "calls": 0,
            "delegates": 0, "jobs": 0, "clients": 0, "model": "test/model",
            "spend": {"tokens": {"input": 1, "output": 2, "cache_read": 0,
                "cache_write": {}}, "cost": 0.0, "subscription_cost": 0.0},
        }),
        None,
    )
}

/// A deny verdict on the attached session, from `decided_by`.
fn notice_verdict(decided_by: &str, decision: &str) -> Line {
    session_line(
        S_A,
        "permission_resolved",
        serde_json::json!({"request_id": "r_9", "decision": decision, "decided_by": decided_by}),
        Some("a_1"),
    )
}

/// An escalation to the person on the attached session, with `cause` when
/// it has one.
fn notice_escalation(cause: Option<&str>) -> Line {
    let mut payload = serde_json::json!({"request_id": "r_8", "effects": ["executes"],
        "reversible": true, "step": "review"});
    if let (Some(cause), Some(map)) = (cause, payload.as_object_mut()) {
        map.insert(
            "escalation".to_owned(),
            serde_json::json!({"cause": cause, "reason": "it blocked three in a row"}),
        );
    }
    session_line(S_A, "permission_requested", payload, Some("a_1"))
}

#[test]
fn first_block_notice_deny_names_the_skill() {
    let (mut app, _) = notice_app();
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), Some(super::FIRST_BLOCK_NOTICE));
    assert!(
        app.notice()
            .is_some_and(|text| text.contains("reviewer-setup")),
        "the notice names the skill"
    );
    // The row shows the registry code (`docs/errors.md`, "Registry").
    assert!(
        matches!(
            app.notices().as_slice(),
            [crate::app::NoticeLine::Notice {
                code: ErrorCode::ReviewerSetup,
                ..
            }]
        ),
        "the notice carries the reviewer_setup code: {:?}",
        app.notices()
    );
}

#[test]
fn first_block_notice_second_block_stays_silent() {
    let (mut app, _) = notice_app();
    app.on_line(notice_verdict("reviewer", "deny"));
    assert!(app.notice().is_some());
    app.on_line(notice_verdict("reviewer", "deny"));
    // One notice per session (`docs/permissions.md`, "Setting up the notes").
    assert_eq!(app.notices().len(), 1, "no second notice");
}

#[test]
fn first_block_notice_each_block_escalation_cause_shows() {
    for cause in ["consecutive_blocks", "session_blocks", "reviewer_failed"] {
        let (mut app, _) = notice_app();
        app.on_line(notice_escalation(Some(cause)));
        assert_eq!(app.notice(), Some(super::FIRST_BLOCK_NOTICE), "{cause}");
    }
}

#[test]
fn first_block_notice_a_reviewer_failure_for_no_model_stays_silent() {
    let (mut app, _) = notice_app();
    app.on_line(session_line(
        S_A,
        "permission_requested",
        serde_json::json!({"request_id": "r_8", "effects": ["executes"],
            "reversible": true, "step": "review",
            "escalation": {"cause": "reviewer_failed",
                "error": {"code": "no_model", "message": "No reviewer model is set."}}}),
        Some("a_1"),
    ));
    assert_eq!(
        app.notice(),
        None,
        "no reviewer ran, so nothing was blocked"
    );
    // Other failures of the reviewer still count, and the silent line did
    // not mark the session done.
    app.on_line(session_line(
        S_A,
        "permission_requested",
        serde_json::json!({"request_id": "r_9", "effects": ["executes"],
            "reversible": true, "step": "review",
            "escalation": {"cause": "reviewer_failed",
                "error": {"code": "provider_unavailable", "message": "down"}}}),
        Some("a_2"),
    ));
    assert_eq!(app.notice(), Some(super::FIRST_BLOCK_NOTICE));
}

#[test]
fn first_block_notice_other_escalation_causes_stay_silent() {
    for cause in [Some("escalate_rule"), Some("not_a_block"), None] {
        let (mut app, _) = notice_app();
        app.on_line(notice_escalation(cause));
        assert_eq!(app.notice(), None, "{cause:?}");
    }
}

#[test]
fn first_block_notice_only_a_reviewer_deny_shows() {
    for (by, decision) in [
        ("person", "deny"),
        ("reviewer", "allow"),
        ("cancel", "deny"),
        ("rule", "deny"),
    ] {
        let (mut app, _) = notice_app();
        app.on_line(notice_verdict(by, decision));
        assert_eq!(app.notice(), None, "{by} {decision}");
    }
}

#[test]
fn first_block_notice_a_failed_review_deny_stays_silent() {
    let (mut app, _) = notice_app();
    app.on_line(session_line(
        S_A,
        "permission_resolved",
        serde_json::json!({"decision": "deny", "decided_by": "reviewer", "review_failed": true}),
        Some("a_1"),
    ));
    assert_eq!(app.notice(), None, "nothing was judged");
    // A later real block still raises it.
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), Some(super::FIRST_BLOCK_NOTICE));
}

#[test]
fn first_block_notice_opening_fold_replay_marks_nothing() {
    let (mut app, _) = notice_app();
    app.passes.push((
        contract::SessionId(S_A.to_owned()),
        crate::app::Pass::Pending,
    ));
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), None);
    app.passes.clear();
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(
        app.notice(),
        Some(super::FIRST_BLOCK_NOTICE),
        "the replayed block did not use the notice up"
    );
}

#[test]
fn first_block_notice_notes_in_either_layer_end_reads_for_the_session() {
    for (global, project) in [
        ("### Source control\n- g\n", ""),
        ("", "### Source control\n- p\n"),
    ] {
        let (mut app, fake) = notice_app();
        set_notice_notes(&fake, global, project);
        app.on_line(notice_verdict("reviewer", "deny"));
        assert_eq!(app.notice(), None, "{global:?} {project:?}");
        // The notes are fixed for the session: a later read is not made.
        set_notice_notes(&fake, "", "");
        app.on_line(notice_verdict("reviewer", "deny"));
        assert_eq!(app.notice(), None, "read again");
    }
}

#[test]
fn first_block_notice_failed_read_shows_nothing_and_reads_again() {
    let (mut app, fake) = notice_app();
    *fake.notes.lock().expect("notes lock") = Err(notice_failure("config.json: unreadable"));
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), None);
    set_notice_notes(&fake, "", "");
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), Some(super::FIRST_BLOCK_NOTICE));
}

#[test]
fn first_block_notice_whitespace_only_layers_count_as_empty() {
    let (mut app, fake) = notice_app();
    set_notice_notes(&fake, "  \n\t", " \n");
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), Some(super::FIRST_BLOCK_NOTICE));
}

#[test]
fn first_block_notice_whitespace_beside_notes_shows_none() {
    let (mut app, fake) = notice_app();
    set_notice_notes(&fake, "  \n", "### Source control\n- p\n");
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), None);
}

#[test]
fn first_block_notice_other_session_with_a_row_stays_silent() {
    let (mut app, _) = notice_app();
    app.on_line(notice_status(OTHER, "/w", "-w"));
    app.on_line(session_line(
        OTHER,
        "permission_resolved",
        serde_json::json!({"request_id": "r_9", "decision": "deny", "decided_by": "reviewer"}),
        Some("a_1"),
    ));
    assert_eq!(app.notice(), None);
    // The other session marked nothing: the attached session still shows.
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), Some(super::FIRST_BLOCK_NOTICE));
}

#[test]
fn first_block_notice_session_with_no_project_waits_for_its_row() {
    let (mut app, _) = notice_app();
    app.on_line(notice_status(S_A, "/w", ""));
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), None);
    app.on_line(notice_status(S_A, "/w", "-w"));
    app.on_line(notice_verdict("reviewer", "deny"));
    assert_eq!(app.notice(), Some(super::FIRST_BLOCK_NOTICE));
}

#[test]
fn first_block_notice_session_with_no_row_shows_nothing() {
    let mut app = home_app();
    let fake = Arc::new(Fake::new(Vec::new()));
    app.set_configure(fake as Arc<dyn crate::Configure>);
    app.attach(contract::SessionId(OTHER.to_owned()));
    app.on_line(session_line(
        OTHER,
        "permission_resolved",
        serde_json::json!({"request_id": "r_9", "decision": "deny", "decided_by": "reviewer"}),
        Some("a_1"),
    ));
    assert_eq!(app.notice(), None);
}

#[test]
fn first_run_import_offer_waits_until_login_and_model_picker_close() {
    // `docs/tui.md`, "First run": the import offer shows on home once, and
    // only after the login overlay and the model picker have closed.
    let mut app = home_app();
    app.set_configure(Arc::new(Fake::new(Vec::new())));
    app.set_import_offer(true);
    app.open_first_run_login();
    assert!(shell_screen(&app).contains("Log in"));
    app.on_key(Key::Esc, fakes::clock::FakeClock::new().now());
    app.open_model_picker(crate::model_picker::Mode::Choose);
    assert!(app.model_picker_open());
    app.on_key(Key::Esc, fakes::clock::FakeClock::new().now());
    assert!(!app.model_picker_open());
    let screen = shell_screen(&app);
    assert!(screen.contains("Import"), "{screen}");
}

/// A `!` run of `seq 1 N` as its `shell_command` line.
fn shell_run(app: &mut App, lines: usize) {
    let output = (1..=lines)
        .map(|n| format!("out {n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "shell_command",
        serde_json::json!({"command": "seq", "output": output,
            "process": {"exit_code": 0, "timed_out": false}}),
        None,
    ));
}

/// The run's transcript rows with `shown` output lines then `tail`.
fn shell_rows_want(shown: usize, tail: &[&str]) -> Vec<String> {
    let mut want = vec!["! seq".to_owned(), "sent with your next prompt".to_owned()];
    want.extend((1..=shown).map(|n| format!("out {n:02}")));
    want.extend(tail.iter().map(|line| (*line).to_owned()));
    want
}

/// Renders `app` whole on an 80 by 60 screen as text.
fn shell_tall_screen(app: &App) -> String {
    let area = Rect::new(0, 0, 80, 60);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// A run with more than 20 output lines shows 20 and a "N more lines"
/// row; a click on it, or Enter while it is focused, opens the rest in
/// place with "show less", and the same again closes it. A run of 20
/// lines or fewer has no more row.
#[test]
fn shell_cap_screen_more_row() {
    use crate::app::Target;
    use crate::mouse::TargetId;
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.set_size(80, 60);
    shell_run(&mut app, 25);
    let closed = shell_rows_want(20, &["5 more lines", "exit 0"]);
    let open = shell_rows_want(25, &["show less", "exit 0"]);
    assert_eq!(texts(&app), closed);
    let screen = shell_tall_screen(&app);
    assert!(screen.contains("5 more lines"), "{screen}");
    assert!(!screen.contains("out 21"), "{screen}");
    let stops = app.targets();
    assert_eq!(stops.len(), 1, "the more row is the one focus stop");
    let (at, target) = stops[0];
    assert!(matches!(target, Target::Shell(_)));
    assert_eq!(
        texts(&app).get(at).map(String::as_str),
        Some("5 more lines")
    );
    // Click opens, click closes.
    assert_eq!(app.on_click(TargetId::Line(target)), Effect::None);
    assert_eq!(texts(&app), open);
    let screen = shell_tall_screen(&app);
    assert!(screen.contains("out 25") && screen.contains("show less"));
    assert!(!screen.contains("5 more lines"), "{screen}");
    assert_eq!(app.on_click(TargetId::Line(target)), Effect::None);
    assert_eq!(texts(&app), closed);
    // Enter on the focused row opens, and again closes.
    app.focus = Some(TargetId::Line(target));
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(texts(&app), open);
    assert_eq!(app.on_key(Key::Enter, now), Effect::None);
    assert_eq!(texts(&app), closed);
    // Twenty lines show whole, with no more row and no focus stop.
    let mut small = self::app();
    attach(&mut small, now, "s_aaaaaaaaaaaaaaaa");
    small.set_size(80, 60);
    shell_run(&mut small, 20);
    assert_eq!(texts(&small), shell_rows_want(20, &["exit 0"]));
    assert!(small.targets().is_empty());
}

/// A `shell_command_started` line for `id`.
fn shell_started(id: &str, command: &str) -> Line {
    session_line(
        "s_aaaaaaaaaaaaaaaa",
        "shell_command_started",
        serde_json::json!({"command_id": id, "command": command}),
        None,
    )
}

/// A `shell_command_delta` line for `id`.
fn shell_delta(id: &str, text: &str) -> Line {
    session_line(
        "s_aaaaaaaaaaaaaaaa",
        "shell_command_delta",
        serde_json::json!({"command_id": id, "text": text}),
        None,
    )
}

/// A `shell_command` line for `id` that exited 0 with `output`.
fn shell_ended(id: Option<&str>, command: &str, output: &str) -> Line {
    let mut payload = serde_json::json!({"command": command, "output": output,
        "process": {"exit_code": 0, "timed_out": false}});
    if let (Some(id), Some(object)) = (id, payload.as_object_mut()) {
        object.insert("command_id".to_owned(), serde_json::json!(id));
    }
    session_line("s_aaaaaaaaaaaaaaaa", "shell_command", payload, None)
}

const SENT_NOTE: &str = "sent with your next prompt";

/// A `!` run's row starts with its start line, grows with its deltas and
/// ends as one row when its `shell_command` lands.
#[test]
fn a_started_run_is_a_live_row_that_its_end_replaces() {
    // Order: the row shows the head, then the output so far, then `running`,
    // and the ending replaces it (`docs/tui.md`, "The input box"; `docs/events.md`,
    // "`shell_command_started`": a client folds it as a live row).
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(shell_started("c_1", "srv"));
    assert_eq!(texts(&app), vec!["! srv", SENT_NOTE, "running"]);
    app.on_line(shell_delta("c_1", "a\n"));
    app.on_line(shell_delta("c_1", "b\n"));
    assert_eq!(texts(&app), vec!["! srv", SENT_NOTE, "a", "b", "running"]);
    app.on_line(shell_ended(Some("c_1"), "srv", "a\nb\nc\n"));
    assert_eq!(
        texts(&app),
        vec!["! srv", SENT_NOTE, "a", "b", "c", "exit 0"]
    );
}

/// A `shell_command` without a `command_id` adds a row of its own, as an
/// older log's does, beside a live row it does not name.
#[test]
fn a_shell_command_without_an_id_adds_a_row() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(shell_started("c_1", "srv"));
    app.on_line(shell_ended(None, "old", "x\n"));
    assert_eq!(
        texts(&app),
        vec![
            "! srv", SENT_NOTE, "running", "! old", SENT_NOTE, "x", "exit 0"
        ]
    );
}

/// A `shell_command` whose start this terminal never saw adds its row.
#[test]
fn an_end_with_no_start_adds_its_row() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(shell_ended(Some("c_9"), "srv", "x\n"));
    assert_eq!(texts(&app), vec!["! srv", SENT_NOTE, "x", "exit 0"]);
}

/// The side panel's `!!git` commands stream deltas under ids that never
/// had a live row: they add nothing.
#[test]
fn a_delta_for_an_id_without_a_row_adds_nothing() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(shell_delta("c_panel", "On branch main\n"));
    assert!(app.lines().is_empty());
}

/// A new process for the session ends the runs the last one left
/// running, with the output they had and no ending.
#[test]
fn a_new_process_settles_a_live_row() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(shell_started("c_1", "srv"));
    app.on_line(shell_delta("c_1", "up\n"));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "fiber_started",
        serde_json::json!({"version": "0.0.1", "resumed": true}),
        None,
    ));
    assert_eq!(texts(&app), vec!["! srv", SENT_NOTE, "up"]);
}

/// A process that exits ends the runs it left running too.
#[test]
fn an_exiting_process_settles_a_live_row() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    app.on_line(shell_started("c_1", "srv"));
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "fiber_exited",
        serde_json::json!({"exit_code": 0, "usage": {}}),
        None,
    ));
    assert_eq!(texts(&app), vec!["! srv", SENT_NOTE]);
}

/// A `!!` submit draws its row at once; its answer replaces the row and
/// its refusal replaces it with the error row.
#[test]
fn a_show_only_submit_is_a_live_row_until_it_is_answered() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!!git status", now)));
    assert_eq!(
        texts(&app),
        vec!["! git status", "only you see this", "running"]
    );
    app.on_line(shell_delta(&id, "On branch main\n"));
    assert_eq!(
        texts(&app),
        vec![
            "! git status",
            "only you see this",
            "On branch main",
            "running"
        ]
    );
    app.on_line(accepted(
        &id,
        Some(serde_json::json!({"output": "On branch main\nclean\n",
            "process": {"exit_code": 0, "timed_out": false}})),
    ));
    assert_eq!(
        texts(&app),
        vec![
            "! git status",
            "only you see this",
            "On branch main",
            "clean",
            "exit 0"
        ]
    );
}

#[test]
fn a_refused_show_only_submit_replaces_its_live_row() {
    let now = fakes::clock::FakeClock::new().now();
    let mut app = app();
    attach(&mut app, now, "s_aaaaaaaaaaaaaaaa");
    let id = id_of(&one_line(send(&mut app, "!!ls", now)));
    assert_eq!(texts(&app), vec!["! ls", "only you see this", "running"]);
    app.on_line(session_line(
        "s_aaaaaaaaaaaaaaaa",
        "command_rejected",
        serde_json::json!({"command_id": id, "code": "busy", "message": "no"}),
        None,
    ));
    assert_eq!(texts(&app), vec!["! ls", "busy: no"]);
}

/// A spawn that fails after the start line is written ends with a
/// `shell_command` of `invalid_arguments: <message>`. Every client draws
/// the one row, and the sender draws its refusal's error row whichever of
/// the two arrives first.
#[test]
fn a_spawn_failure_end_draws_its_row() {
    for message in [
        "No such file or directory (os error 2)",
        "hosted call call_1: the keeper refused to start it",
    ] {
        let end = |id: &str| {
            session_line(
                "s_aaaaaaaaaaaaaaaa",
                "shell_command",
                serde_json::json!({"command_id": id, "command": "cmd",
                    "output": format!("invalid_arguments: {message}"),
                    "process": {"timed_out": false}}),
                None,
            )
        };
        let now = fakes::clock::FakeClock::new().now();

        // Another client: no pending command.
        let mut other = app();
        attach(&mut other, now, "s_aaaaaaaaaaaaaaaa");
        other.on_line(shell_started("c_1", "cmd"));
        assert_eq!(texts(&other), vec!["! cmd", SENT_NOTE, "running"]);
        other.on_line(end("c_1"));
        assert_eq!(
            texts(&other),
            vec![
                "! cmd".to_owned(),
                SENT_NOTE.to_owned(),
                format!("invalid_arguments: {message}")
            ]
        );

        // The sender: the refusal first, then the end line, and the reverse.
        let refusal = |id: &str| {
            session_line(
                "s_aaaaaaaaaaaaaaaa",
                "command_rejected",
                serde_json::json!({"command_id": id, "code": "invalid_arguments",
                    "message": message}),
                None,
            )
        };
        let want = vec!["! cmd".to_owned(), format!("invalid_arguments: {message}")];
        for refusal_first in [true, false] {
            let mut sender = app();
            attach(&mut sender, now, "s_aaaaaaaaaaaaaaaa");
            let id = id_of(&one_line(send(&mut sender, "!cmd", now)));
            sender.on_line(shell_started(&id, "cmd"));
            if refusal_first {
                sender.on_line(refusal(&id));
                sender.on_line(end(&id));
            } else {
                sender.on_line(end(&id));
                sender.on_line(refusal(&id));
            }
            assert_eq!(texts(&sender), want, "refusal first: {refusal_first}");
        }
    }
}
