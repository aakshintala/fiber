//! Tests for the attention state on the app: an `attention` line queues
//! its bytes once, from home's settings.

use std::path::PathBuf;

use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};

use super::super::App;
use crate::Attention;
use crate::link::Line;

/// An app with home state at 80x24, holding `attention`.
fn home(attention: Attention) -> App {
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
            project: "-w".to_owned(),
            git: false,
        };
        test_value.hover = true;
        test_value.version = "0.0.1".to_owned();
        test_value.model = None;
        test_value.thinking = None;
        test_value.logo_glyph = "⌇".to_owned();
        test_value.keys = crate::KeysSetup::default();
        test_value.rail_share = 15.0;
        test_value.panel_share = 21.0;
        test_value.panel_cards = Vec::new();
        test_value.attention = attention;
        test_value
    });
    app.set_size(80, 24);
    app
}

/// One waiting `attention` line for `s_aaaaaaaaaaaaaaaa`.
fn waiting() -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::Attention,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({
            "session_id": "s_aaaaaaaaaaaaaaaa",
            "name": "fix tests",
            "workspace": "/w",
            "reason": "waiting",
            "summary": "approval: Run cargo test",
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    })
}

#[test]
fn an_attention_line_queues_its_bytes_once() {
    let mut app = home(Attention::default());
    app.set_osc9(true);
    assert!(app.on_line(waiting()).is_empty());
    let body = "Fiber: fix tests needs you: approval: Run cargo test";
    let mut osc9 = format!("\x1b]9;{body}").into_bytes();
    osc9.push(0x07);
    assert_eq!(app.take_alerts(), osc9);
    assert_eq!(app.take_alerts(), Vec::<u8>::new());
}

#[test]
fn without_osc9_a_line_rings_the_bell() {
    let mut app = home(Attention::default());
    assert!(app.on_line(waiting()).is_empty());
    assert_eq!(app.take_alerts(), vec![0x07]);
}

#[test]
fn settings_come_from_home() {
    let off = Attention {
        notification: false,
        bell: false,
        title: true,
    };
    let mut app = home(off);
    assert!(app.on_line(waiting()).is_empty());
    assert_eq!(app.take_alerts(), Vec::<u8>::new());
    // Without home state the defaults ring the bell.
    let mut plain = App::new(PathBuf::from("/w"));
    plain.set_size(80, 24);
    assert!(plain.on_line(waiting()).is_empty());
    assert_eq!(plain.take_alerts(), vec![0x07]);
}

#[test]
fn a_line_that_does_not_parse_queues_nothing() {
    let mut app = home(Attention::default());
    let broken = Line::Hub(contract::HubLine {
        kind: HubEventKind::Attention,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"session_id": "s_aaaaaaaaaaaaaaaa"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    });
    assert!(app.on_line(broken).is_empty());
    assert_eq!(app.take_alerts(), Vec::<u8>::new());
}

/// A live `session_status` for `session` in `state`.
fn live(session: &str, state: serde_json::Value) -> Line {
    let mut payload = serde_json::json!({
        "name": "fix tests",
        "workspace": "/w",
        "project": "-w",
        "started": 0, "calls": 0, "since": 0,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
    });
    for (key, value) in state.as_object().cloned().unwrap_or_default() {
        payload[key] = value;
    }
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::SessionStatus,
            contract::SessionId(session.to_owned()),
            0,
            None,
            None,
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    })
}

/// A waiting `session_status` for `session` with `kind`.
fn waiting_row(session: &str, kind: &str) -> Line {
    live(
        session,
        serde_json::json!({"state": "waiting", "waiting": {"request_id": "r_1",
            "kind": kind, "summary": "Run cargo test"}}),
    )
}

/// A waiting `session_status` that began at `since`.
fn waiting_row_since(session: &str, kind: &str, since: u64) -> Line {
    live(
        session,
        serde_json::json!({"state": "waiting", "started": 0, "calls": 0, "since": since,
            "waiting": {"request_id": "r_1", "kind": kind, "summary": "Run cargo test"}}),
    )
}

/// An `attention` line for `session` with `reason` (`waiting` carries the
/// approval summary).
fn attention(session: &str, reason: &str) -> Line {
    let mut payload = serde_json::json!({
        "session_id": session,
        "name": "fix tests",
        "workspace": "/w",
        "reason": reason,
    });
    if reason == "waiting" {
        payload["summary"] = serde_json::json!("approval: Run cargo test");
    }
    Line::Hub(contract::HubLine {
        kind: HubEventKind::Attention,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: payload.as_object().cloned().unwrap_or_default(),
    })
}

/// A hub `session_left` for `session`, ending `how`.
fn left(session: &str, how: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({"session_id": session, "how": how})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    })
}

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
const OTHER: &str = "s_bbbbbbbbbbbbbbbb";

fn attached_session(session: &str) -> App {
    let mut app = home(Attention::default());
    app.attach(contract::SessionId(session.to_owned()));
    app.on_line(live(session, serde_json::json!({"state": "streaming"})));
    app
}

fn turn_started(app: &mut App, session: &str) {
    app.on_line(Line::Session(crate::app::testkit::envelope(
        session,
        "turn_started",
        serde_json::json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "prompt"}]}]}),
    )));
}

fn turn_completed(app: &mut App, session: &str) {
    app.on_line(Line::Session(crate::app::testkit::envelope(
        session,
        "turn_completed",
        serde_json::json!({"outcome": "completed"}),
    )));
}

#[test]
fn finished_attention_waits_for_the_turn_to_complete() {
    let mut app = attached_session(SESSION);
    turn_started(&mut app, SESSION);
    let normal = app.title();
    assert_ne!(normal, "✓ fiber · finished");

    app.on_line(attention(SESSION, "finished"));

    assert_eq!(app.title(), normal);
}

#[test]
fn finished_attention_waits_for_the_latest_turn() {
    let mut app = attached_session(SESSION);
    turn_started(&mut app, SESSION);
    turn_completed(&mut app, SESSION);
    turn_started(&mut app, SESSION);
    let normal = app.title();

    app.on_line(attention(SESSION, "finished"));

    assert_eq!(app.title(), normal);
}

#[test]
fn finished_attention_does_not_title_a_cut_short_turn() {
    let mut app = attached_session(SESSION);
    turn_started(&mut app, SESSION);
    app.on_line(Line::Session(crate::app::testkit::envelope(
        SESSION,
        "fiber_started",
        serde_json::json!({"version": "0.0.1", "resumed": true}),
    )));
    let normal = app.title();

    app.on_line(attention(SESSION, "finished"));

    assert_eq!(app.title(), normal);
}

#[test]
fn a_finished_attention_for_another_session_keeps_the_normal_title() {
    let mut app = attached_session(SESSION);
    turn_started(&mut app, SESSION);
    turn_completed(&mut app, SESSION);
    let normal = app.title();

    app.on_line(attention(OTHER, "finished"));

    assert_eq!(app.title(), normal);
}

#[test]
fn finished_attention_titles_after_the_turn_completes() {
    let mut app = attached_session(SESSION);
    turn_started(&mut app, SESSION);
    turn_completed(&mut app, SESSION);

    app.on_line(attention(SESSION, "finished"));

    assert_eq!(app.title(), "✓ fiber · finished");
}

#[test]
fn waiting_sets_bang_fiber_approval() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · approval");
}

#[test]
fn a_question_says_question() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "question"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · question");
}

#[test]
fn an_offer_says_waiting() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "offer"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · waiting");
}

#[test]
fn no_row_says_waiting() {
    let mut app = home(Attention::default());
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · waiting");
}

#[test]
fn a_row_arriving_after_the_line_names_its_kind() {
    let mut app = home(Attention::default());
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · waiting");
    app.on_line(waiting_row(SESSION, "approval"));
    assert_eq!(app.title(), "! fiber · approval");
}

#[test]
fn it_clears_when_the_row_stops_waiting() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · approval");
    app.on_line(live(
        SESSION,
        serde_json::json!({"state": "streaming", "started": 0, "calls": 0, "since": 1}),
    ));
    assert_eq!(app.title(), "fiber");
}

#[test]
fn it_clears_when_the_session_leaves() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · approval");
    // The row keeps `Waiting`, but it left.
    app.on_line(left(SESSION, "exited"));
    assert_eq!(app.title(), "fiber");
}

#[test]
fn finished_holds_until_a_stroke() {
    let mut app = attached_session(SESSION);
    turn_started(&mut app, SESSION);
    turn_completed(&mut app, SESSION);
    let normal = app.title();
    app.on_line(attention(SESSION, "finished"));
    assert_eq!(app.title(), "✓ fiber · finished");
    // An unrelated hub line keeps it.
    app.on_line(live(OTHER, serde_json::json!({"state": "idle"})));
    assert_eq!(app.title(), "✓ fiber · finished");
    let stroke = crate::stroke::Stroke {
        code: crate::stroke::Code::Char('x'),
        mods: crate::stroke::Mods::NONE,
    };
    app.on_press(stroke, fakes::clock::FakeClock::new().now());
    assert_eq!(app.title(), normal);
}

#[test]
fn a_stroke_keeps_a_waiting_title() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    let stroke = crate::stroke::Stroke {
        code: crate::stroke::Code::Char('x'),
        mods: crate::stroke::Mods::NONE,
    };
    app.on_press(stroke, fakes::clock::FakeClock::new().now());
    assert_eq!(app.title(), "! fiber · approval");
}

#[test]
fn the_latest_attention_wins() {
    let mut app = home(Attention::default());
    app.attach(contract::SessionId(OTHER.to_owned()));
    turn_started(&mut app, OTHER);
    turn_completed(&mut app, OTHER);
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · waiting");
    app.on_line(attention(OTHER, "finished"));
    assert_eq!(app.title(), "✓ fiber · finished");
    app.on_line(attention(OTHER, "waiting"));
    assert_eq!(app.title(), "! fiber · waiting");
}

#[test]
fn title_off_keeps_the_normal_title() {
    let mut app = home(Attention {
        title: false,
        ..Attention::default()
    });
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "fiber");
    assert!(!app.take_alerts().is_empty());
}

#[test]
fn an_attention_before_its_row_still_titles_waiting() {
    let mut app = home(Attention::default());
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · waiting");
    app.on_line(waiting_row(SESSION, "approval"));
    assert_eq!(app.title(), "! fiber · approval");
}

#[test]
fn a_deleted_session_clears_its_waiting_title() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · approval");
    // An accepted delete drops the feed row; the next hub line folds the
    // rows in and clears the title.
    app.home
        .sessions
        .remove(&contract::SessionId(SESSION.to_owned()));
    app.on_line(live(OTHER, serde_json::json!({"state": "idle"})));
    assert_eq!(app.title(), "fiber");
    // The id waiting again without a new attention line never re-shows.
    app.on_line(waiting_row(SESSION, "approval"));
    assert_eq!(app.title(), "fiber");
}

#[test]
fn a_seen_row_that_stops_waiting_stays_cleared() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · approval");
    app.on_line(live(
        SESSION,
        serde_json::json!({"state": "streaming", "started": 0, "calls": 0, "since": 1}),
    ));
    assert_eq!(app.title(), "fiber");
    // Waiting again without a new attention line never re-shows.
    app.on_line(waiting_row_since(SESSION, "question", 2));
    assert_eq!(app.title(), "fiber");
    // A new attention line titles again.
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · question");
}

#[test]
fn a_seen_row_that_leaves_stays_cleared() {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · approval");
    app.on_line(left(SESSION, "exited"));
    assert_eq!(app.title(), "fiber");
    // A status resumes the session live, but without a new attention line
    // the title stays normal.
    app.on_line(waiting_row(SESSION, "approval"));
    assert_eq!(app.title(), "fiber");
}

#[test]
fn an_attention_before_the_waiting_status_of_a_listed_row_titles_its_kind() {
    let mut app = home(Attention::default());
    app.on_line(live(SESSION, serde_json::json!({"state": "streaming"})));
    app.on_line(attention(SESSION, "waiting"));
    app.on_line(waiting_row(SESSION, "approval"));
    assert_eq!(app.title(), "! fiber · approval");
}

#[test]
fn a_waiting_status_before_the_attention_titles_its_kind() {
    let mut app = home(Attention::default());
    app.on_line(live(SESSION, serde_json::json!({"state": "streaming"})));
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "! fiber · approval");
}

#[test]
fn a_late_copy_of_an_earlier_status_keeps_the_waiting_title() {
    let mut app = home(Attention::default());
    app.on_line(live(
        SESSION,
        serde_json::json!({"state": "streaming", "started": 0, "calls": 0, "since": 5}),
    ));
    app.on_line(waiting_row_since(SESSION, "approval", 9));
    app.on_line(attention(SESSION, "waiting"));
    // The `full` subscription's copy of the earlier status arrives late.
    app.on_line(live(
        SESSION,
        serde_json::json!({"state": "streaming", "started": 0, "calls": 0, "since": 5}),
    ));
    app.on_line(waiting_row_since(SESSION, "approval", 9));
    assert_eq!(app.title(), "! fiber · approval");
}

#[test]
fn a_listed_row_that_never_waits_titles_nothing() {
    let mut app = home(Attention::default());
    app.on_line(live(SESSION, serde_json::json!({"state": "streaming"})));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.title(), "fiber");
}

/// The row change folds in without a hub line: no `on_line` after it,
/// so the sync hook cannot clear `latest` first and the read pins
/// `waiting_title`'s own answer.
fn seen_waiting() -> App {
    let mut app = home(Attention::default());
    app.on_line(waiting_row(SESSION, "approval"));
    app.on_line(attention(SESSION, "waiting"));
    assert_eq!(app.attention_title(), Some("! fiber · approval".to_owned()));
    app
}

fn session_id() -> contract::SessionId {
    contract::SessionId(SESSION.to_owned())
}

#[test]
fn a_seen_session_removed_titles_nothing() {
    let mut app = seen_waiting();
    app.home.sessions.remove(&session_id());
    assert_eq!(app.attention_title(), None);
}

#[test]
fn a_waiting_row_with_no_left_titles_its_kind() {
    let app = seen_waiting();
    assert_eq!(app.attention_title(), Some("! fiber · approval".to_owned()));
}

#[test]
fn a_left_row_that_still_waits_titles_nothing() {
    let mut app = seen_waiting();
    app.home
        .sessions
        .left(&session_id(), crate::home::Left::Exited);
    assert_eq!(app.attention_title(), None);
}

#[test]
fn a_live_row_that_stopped_waiting_titles_nothing() {
    let mut app = seen_waiting();
    let mut row = app
        .home
        .sessions
        .row(&session_id())
        .cloned()
        .unwrap_or_else(|| panic!("row"));
    row.state = crate::home::State::Idle;
    app.home.sessions.status(row);
    assert_eq!(app.attention_title(), None);
}

#[test]
fn a_left_row_past_waiting_titles_nothing() {
    let mut app = seen_waiting();
    let mut row = app
        .home
        .sessions
        .row(&session_id())
        .cloned()
        .unwrap_or_else(|| panic!("row"));
    row.state = crate::home::State::Idle;
    app.home.sessions.status(row);
    app.home
        .sessions
        .left(&session_id(), crate::home::Left::Exited);
    assert_eq!(app.attention_title(), None);
}
