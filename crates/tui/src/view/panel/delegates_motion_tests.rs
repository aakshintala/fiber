//! Tests for the Delegates card's motion: spinning state rows and the
//! asks for the frames they draw, read from the rows and the wake.

use std::path::PathBuf;

use fakes::clock::FakeClock;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;

use super::{ask, rows};
use crate::app::App;
use crate::home::Launch;
use crate::link::Line;
use crate::motion::SPINNER;
use crate::view::{render, text};
use contract::events::EventKind;

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
const CARDS: [&str; 5] = ["session", "changed_files", "delegates", "jobs", "quota"];

/// An app with home state, attached, at `width` by `height`.
fn attached(width: u16, height: u16) -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut __fiber_test_value = crate::app::testkit::launch();
        __fiber_test_value = Default::default();
        __fiber_test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        __fiber_test_value.rail_share = 15.0;
        __fiber_test_value.panel_share = 21.0;
        __fiber_test_value.panel_cards = CARDS.map(str::to_owned).to_vec();
        __fiber_test_value
    });
    app.attach(contract::SessionId(SESSION.to_owned()));
    app.set_size(width, height);
    app
}

/// One envelope of the attached session.
fn session_line(kind: &str, payload: serde_json::Value) -> Line {
    Line::Session({
        let mut __fiber_test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        __fiber_test_value.kind = EventKind::from_name(kind);
        __fiber_test_value.session_id = contract::SessionId(SESSION.to_owned());
        __fiber_test_value.ts = 0;
        __fiber_test_value.schema_version = contract::SCHEMA_VERSION;
        __fiber_test_value.turn_id = None;
        __fiber_test_value.action_id = Some(contract::ActionId("a_1".to_owned()));
        __fiber_test_value.seq = None;
        __fiber_test_value.payload = payload.as_object().cloned().unwrap_or_default();
        __fiber_test_value
    })
}

/// A running Fiber delegate `job`, described `description`.
fn delegate(app: &mut App, job: &str, description: &str) {
    app.on_line(session_line(
        "job_started",
        json!({"job_id": job, "description": description, "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        "delegate_started",
        json!({"job_id": job, "delegate_session_id": format!("s_{job:0>16}"),
            "harness": "fiber", "model": "test/model", "workspace": "/w"}),
    ));
}

/// The card's rows as text at `text` columns.
fn lines(app: &App, text: usize) -> Vec<String> {
    rows(app, text)
        .into_iter()
        .map(|row| row.line.to_string())
        .collect()
}

/// An app with one running delegate and its first row in the panel.
fn one_delegate() -> (App, usize) {
    let clock = FakeClock::new();
    let mut app = attached(200, 40);
    app.on_line(session_line(
        "session_status",
        json!({
            "name": "one", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0}),
    ));
    delegate(&mut app, "j_1", "alpha");
    app.set_now(clock.origin(), 0);
    let (_, span) = crate::view::panel::rows_and_delegates(&app, 200);
    (app, span.expect("a delegates span").start)
}

/// Draws the panel at `height` rows.
fn draw_panel(app: &App, height: u16) {
    let area = Rect::new(0, 0, 200, height);
    let mut buf = Buffer::empty(area);
    crate::view::panel::draw(app, area, &mut buf, &mut Vec::new());
}

/// Subscribes `job`'s delegate session in `state`.
fn subscribe(app: &mut App, job: &str, state: serde_json::Value) {
    let session = format!("s_{job:0>16}");
    let mut payload = json!({
        "name": "delegate", "workspace": "/w", "project": "-w",
        "started": 0, "calls": 0, "since": 0,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
        "parent": SESSION,
    });
    for (key, value) in state.as_object().cloned().unwrap_or_default() {
        payload[key] = value;
    }
    app.on_line(Line::Session({
        let mut __fiber_test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        __fiber_test_value.kind = EventKind::SessionStatus;
        __fiber_test_value.session_id = contract::SessionId(session);
        __fiber_test_value.ts = 0;
        __fiber_test_value.schema_version = contract::SCHEMA_VERSION;
        __fiber_test_value.turn_id = None;
        __fiber_test_value.action_id = None;
        __fiber_test_value.seq = None;
        __fiber_test_value.payload = payload.as_object().cloned().unwrap_or_default();
        __fiber_test_value
    }));
}

#[test]
fn progress_an_idle_delegate_asks_for_the_next_elapsed_second() {
    let clock = FakeClock::new();
    let mut app = attached(200, 40);
    delegate(&mut app, "j_1", "alpha");
    subscribe(&mut app, "j_1", json!({"state": "idle", "started": 1500}));
    app.set_now(clock.origin(), 10_750);
    app.motion().clear_wake();
    assert_eq!(lines(&app, 97)[1], "  0 calls · 9s · $0.00");
    assert_eq!(
        app.take_wake(),
        Some(clock.origin() + std::time::Duration::from_millis(750))
    );
}

#[test]
fn delegates_card_spinner() {
    let clock = FakeClock::new();
    let mut app = attached(200, 40);
    delegate(&mut app, "j_1", "alpha");
    subscribe(&mut app, "j_1", json!({"state": "streaming"}));
    delegate(&mut app, "j_2", "beta");
    app.set_now(clock.origin(), 0);
    let shown = lines(&app, 97).join("\n");
    insta::assert_snapshot!("delegates_card_spinner", shown);
    assert!(shown.contains(SPINNER[0]), "{shown}");
}

#[test]
fn delegates_rows_spinner_narrow() {
    let clock = FakeClock::new();
    let mut app = attached(100, 30);
    delegate(&mut app, "j_1", "alpha");
    app.set_now(clock.origin(), 0);
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = Buffer::empty(area);
    render(&app, area, &mut buf, None);
    let shown = text(&buf);
    insta::assert_snapshot!("delegates_rows_spinner_narrow", shown);
    assert!(shown.contains(SPINNER[0]), "{shown}");
}

#[test]
fn delegates_rows_collapsed_into_the_status_line_ask_nothing() {
    let clock = FakeClock::new();
    // At 11 rows the conversation would keep 5 of 11: the rows drop into
    // the status line.
    let mut app = attached(100, 11);
    app.on_line(session_line(
        "session_status",
        json!({
            "name": "one", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0}),
    ));
    delegate(&mut app, "j_1", "alpha");
    app.set_now(clock.origin(), 0);
    let area = Rect::new(0, 0, 100, 11);
    let mut buf = Buffer::empty(area);
    render(&app, area, &mut buf, None);
    assert!(text(&buf).contains("1 delegate running"));
    assert_eq!(app.take_wake(), None);
}

#[test]
fn a_delegates_card_scrolled_out_of_the_panel_asks_nothing() {
    let clock = FakeClock::new();
    let mut app = attached(200, 40);
    // The Session card draws first, so the Delegates card's span starts
    // past it.
    app.on_line(session_line(
        "session_status",
        json!({
            "name": "one", "workspace": "/w", "project": "-w", "state": "idle",
            "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 1, "cache_read": 0,
                "cache_write": {}, "output": 2},
                "cost": 0.0, "subscription_cost": 0.0},
            "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0}),
    ));
    delegate(&mut app, "j_1", "alpha");
    app.set_now(clock.origin(), 0);
    // A short panel ends before the Delegates card's span starts: the
    // drawn rows miss it, so no state row asks.
    let (_, span) = crate::view::panel::rows_and_delegates(&app, 200);
    let span = span.expect("a delegates span");
    assert!(span.start >= 1);
    let height = u16::try_from(span.start).unwrap_or(u16::MAX);
    let area = Rect::new(0, 0, 200, height);
    let mut buf = Buffer::empty(area);
    crate::view::panel::draw(&app, area, &mut buf, &mut Vec::new());
    assert_eq!(app.take_wake(), None);
}

#[test]
fn only_a_description_row_drawn_asks_nothing() {
    let clock = FakeClock::new();
    let mut app = attached(200, 40);
    delegate(&mut app, "j_1", "alpha");
    app.set_now(clock.origin(), 0);
    // The ask range counts from the combined window's first delegate
    // row: the description row alone asks nothing.
    ask(&app, 1..2);
    assert_eq!(app.take_wake(), None);
    // Its state row asks.
    ask(&app, 0..1);
    assert!(app.take_wake().is_some());
}

#[test]
fn panel_draw_ending_at_the_title_row_asks_nothing() {
    let (app, start) = one_delegate();
    // `height - 1` rows draw, ending where the title row is: the empty
    // delegate range past the card's edge and title asks nothing.
    let height = u16::try_from(start.saturating_add(3)).expect("panel height");
    draw_panel(&app, height);
    assert_eq!(app.take_wake(), None);
}

#[test]
fn panel_draw_asks_when_a_delegate_state_row_intersects_the_drawn_rows() {
    let (app, start) = one_delegate();
    // `height - 1` rows draw: this includes the delegate's first state
    // row, past the card's edge and title.
    let height = u16::try_from(start.saturating_add(4)).expect("panel height");
    draw_panel(&app, height);
    assert!(app.take_wake().is_some());
}

#[test]
fn panel_draw_does_not_ask_when_the_delegate_span_starts_at_the_drawn_end() {
    let (app, start) = one_delegate();
    // `height - 1` rows draw, ending exactly where the span starts. The
    // empty intersection must not schedule a frame.
    let height = u16::try_from(start.saturating_add(1)).expect("panel height");
    draw_panel(&app, height);
    assert_eq!(app.take_wake(), None);
}

#[test]
fn panel_draw_handles_a_delegate_span_two_rows_past_the_drawn_end() {
    let (app, start) = one_delegate();
    assert!(start >= 2);
    // Two fewer rows than needed to reach the delegate span: from > to.
    let height = u16::try_from(start.saturating_sub(1)).expect("panel height");
    draw_panel(&app, height);
    assert_eq!(app.take_wake(), None);
}

#[test]
fn delegates_ask_table() {
    let clock = FakeClock::new();
    // One spinning delegate (unsubscribed) and one still delegate
    // (subscribed idle): state rows 0 and 2, description rows 1 and 3.
    let mut app = attached(200, 40);
    delegate(&mut app, "j_1", "alpha");
    delegate(&mut app, "j_2", "beta");
    subscribe(&mut app, "j_2", json!({"state": "idle"}));
    app.set_now(clock.origin(), 0);
    for (drawn, asks) in [
        (0..0, false),
        (1..2, false),
        (0..1, true),
        (2..3, false),
        (0..4, true),
    ] {
        ask(&app, drawn.clone());
        assert_eq!(app.take_wake().is_some(), asks, "{drawn:?}");
    }
}

#[test]
fn counting_rows_for_the_fit_asks_nothing() {
    let clock = FakeClock::new();
    let mut app = attached(100, 30);
    delegate(&mut app, "j_1", "alpha");
    app.set_now(clock.origin(), 0);
    // Counting the rows for the fit builds them without drawing.
    let _ = app.narrow_fit();
    assert_eq!(app.take_wake(), None);
}

/// A still delegate keeps its dot past the epoch while a working one
/// spins: the still row reads `●`, the working row the frame's spinner.
#[test]
fn a_still_delegate_keeps_its_dot_while_a_working_one_spins() {
    use std::time::Duration;

    let clock = FakeClock::new();
    let mut app = attached(200, 40);
    delegate(&mut app, "j_1", "alpha");
    subscribe(&mut app, "j_1", json!({"state": "streaming"}));
    delegate(&mut app, "j_2", "beta");
    subscribe(&mut app, "j_2", json!({"state": "idle"}));
    // Midway through frame 1: the spinner differs from the still dot.
    let origin = clock.origin();
    app.set_now(origin, 0);
    app.set_now(
        origin
            .checked_add(Duration::from_millis(150))
            .expect("after the origin"),
        150,
    );
    assert_eq!(
        lines(&app, 97),
        vec![
            format!("{} alpha", SPINNER[1]),
            "  0 calls · 0s · $0.00".to_owned(),
            "● beta".to_owned(),
            "  0 calls · 0s · $0.00".to_owned(),
        ]
    );
}

#[test]
fn motion_tracks_only_visible_running_state_rows_at_each_offset() {
    let clock = FakeClock::new();
    let mut app = attached(200, 40);
    for n in 1..=4 {
        delegate(&mut app, &format!("j_{n}"), &format!("task {n}"));
    }
    app.set_now(clock.origin(), 0);
    for (drawn, wants) in [(0..1, true), (2..3, true), (4..5, true), (6..7, false)] {
        ask(&app, drawn.clone());
        assert_eq!(app.take_wake().is_some(), wants, "{drawn:?}");
    }
    let rect = app
        .chrome()
        .layout()
        .and_then(|layout| layout.panel())
        .unwrap();
    let (_, span) = crate::view::panel::rows_and_delegates(&app, rect.width);
    let row = rect.y + 1 + u16::try_from(span.unwrap().start).unwrap();
    assert!(rect.contains((rect.x + 4, row).into()));
    app.on_wheel(&crate::keys::Mouse {
        kind: crate::keys::MouseKind::WheelDown,
        col: rect.x + 4,
        row,
    });
    assert_eq!(app.panel_state().delegate_scroll(), 1);
    ask(&app, 4..5);
    assert!(app.take_wake().is_some());
    for n in 1..=3 {
        app.on_line(session_line(
            "job_completed",
            json!({"job_id": format!("j_{n}"), "status": "completed"}),
        ));
    }
    // The closed fold and the finished suffix never request spinner frames.
    ask(&app, 2..6);
    assert_eq!(app.take_wake(), None);
    app.on_click(crate::mouse::TargetId::Panel(
        crate::app::panel::Spot::DelegateFold,
    ));
    ask(&app, 2..6);
    assert_eq!(app.take_wake(), None);
    let rect = app
        .chrome()
        .layout()
        .and_then(|layout| layout.panel())
        .unwrap();
    let (_, span) = crate::view::panel::rows_and_delegates(&app, rect.width);
    let row = rect.y + 1 + u16::try_from(span.unwrap().start).unwrap();
    assert!(rect.contains((rect.x + 4, row).into()));
    for _ in 0..2 {
        app.on_wheel(&crate::keys::Mouse {
            kind: crate::keys::MouseKind::WheelDown,
            col: rect.x + 4,
            row,
        });
    }
    assert_eq!(app.panel_state().delegate_scroll(), 2);
    ask(&app, 0..6);
    assert_eq!(app.take_wake(), None);
}
