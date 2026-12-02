//! Tests for the delegate subscription reconciler and its retry: one
//! wish per delegate session, resent only on `session_not_found` while the
//! parent lists it running (`docs/tui.md`, "Swapped views").

use std::path::PathBuf;
use std::time::Duration;

use contract::SessionId;
use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};
use serde_json::{Value, json};

use super::super::{App, Effect};
use super::{RETRY, retry_due};
use crate::home::Launch;
use crate::link::Line;

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";
const DELEGATE_A: &str = "s_dddddddddddddddd";
const DELEGATE_B: &str = "s_eeeeeeeeeeeeeeee";

/// An app on home at 80x24, drawing the default cards.
fn home() -> App {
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
        __fiber_test_value.panel_cards = ["session", "changed_files", "delegates", "jobs", "quota"]
            .map(str::to_owned)
            .to_vec();
        __fiber_test_value
    });
    app.set_size(80, 24);
    app
}

/// A `hub_hello` this terminal reads.
fn hello() -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    })
}

/// One envelope of the attached session.
fn session_line(kind: &str, payload: Value) -> Line {
    Line::Session({
        let mut __fiber_test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        __fiber_test_value.kind = EventKind::from_name(kind);
        __fiber_test_value.session_id = SessionId(SESSION.to_owned());
        __fiber_test_value.ts = 0;
        __fiber_test_value.schema_version = contract::SCHEMA_VERSION;
        __fiber_test_value.turn_id = None;
        __fiber_test_value.action_id = Some(contract::ActionId("a_1".to_owned()));
        __fiber_test_value.seq = None;
        __fiber_test_value.payload = payload.as_object().cloned().unwrap_or_default();
        __fiber_test_value
    })
}

/// Parses command lines going out.
fn commands(lines: Vec<String>) -> Vec<Value> {
    lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

/// The `subscribe` lines among `out`.
fn subscribes(out: &[Value]) -> Vec<Value> {
    out.iter()
        .filter(|line| line["command"] == "subscribe")
        .cloned()
        .collect()
}

/// Links the app and opens the attached session through home.
fn opened(app: &mut App) {
    let lines = commands(app.on_line(hello()));
    assert_eq!(lines.len(), 2);
    app.on_line(live(SESSION, json!({"state": "streaming"})));
    let key = app
        .home_screen()
        .map(|screen| {
            crate::home::home_test_rows(&screen)
                .into_iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>()
        })
        .and_then(|keys| keys.into_iter().next())
        .unwrap_or_else(|| panic!("a row"));
    let out = match app.on_click(crate::mouse::TargetId::Home(crate::home::Spot::Entry(key))) {
        Effect::Send(lines) => commands(lines),
        Effect::SendTracked(sents) => commands(sents.into_iter().map(|sent| sent.line).collect()),
        Effect::None
        | Effect::Quit
        | Effect::ListFiles
        | Effect::FindPause { .. }
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::ExitTracked(_)
        | Effect::Copy(_)
        | Effect::OpenLink(_)
        | Effect::OpenFile(_)
        | Effect::ReadImage(_)
        | Effect::Feedback { .. } => panic!("opening sends"),
    };
    let id = out
        .iter()
        .rfind(|line| line["command"] == "subscribe")
        .and_then(|line| line["id"].as_str())
        .unwrap_or_else(|| panic!("a subscribe"))
        .to_owned();
    app.on_line(session_accepted(SESSION, &id));
    // The staged open holds the gate past the first ack: the first
    // frame releases the `full` raise, whose ack ends the gate.
    let line = app.take_raise().unwrap_or_else(|| panic!("a raise"));
    let raise: Value = serde_json::from_str(&line).unwrap_or_else(|err| panic!("{line}: {err}"));
    let raise_id = raise["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a raise id"))
        .to_owned();
    app.on_line(session_accepted(SESSION, &raise_id));
}

/// A live `session_status` for `session` in `state`.
fn live(session: &str, state: Value) -> Line {
    let mut payload = json!({
        "name": "fix the parser", "workspace": "/w", "project": "-w",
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
        let mut __fiber_test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        __fiber_test_value.kind = EventKind::SessionStatus;
        __fiber_test_value.session_id = SessionId(session.to_owned());
        __fiber_test_value.ts = 0;
        __fiber_test_value.schema_version = contract::SCHEMA_VERSION;
        __fiber_test_value.turn_id = None;
        __fiber_test_value.action_id = None;
        __fiber_test_value.seq = None;
        __fiber_test_value.payload = payload.as_object().cloned().unwrap_or_default();
        __fiber_test_value
    })
}

/// A session `command_accepted` for `id` from `session`.
fn session_accepted(session: &str, id: &str) -> Line {
    let mut payload = serde_json::Map::new();
    payload.insert("command_id".to_owned(), Value::String(id.to_owned()));
    Line::Session({
        let mut __fiber_test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        __fiber_test_value.kind = EventKind::CommandAccepted;
        __fiber_test_value.session_id = SessionId(session.to_owned());
        __fiber_test_value.ts = 0;
        __fiber_test_value.schema_version = contract::SCHEMA_VERSION;
        __fiber_test_value.turn_id = None;
        __fiber_test_value.action_id = None;
        __fiber_test_value.seq = None;
        __fiber_test_value.payload = payload;
        __fiber_test_value
    })
}

/// A session `command_rejected` for `id` from `session` with `code`.
fn session_refused(session: &str, id: &str, code: &str) -> Line {
    Line::Session({
        let mut __fiber_test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        __fiber_test_value.kind = EventKind::CommandRejected;
        __fiber_test_value.session_id = SessionId(session.to_owned());
        __fiber_test_value.ts = 0;
        __fiber_test_value.schema_version = contract::SCHEMA_VERSION;
        __fiber_test_value.turn_id = None;
        __fiber_test_value.action_id = None;
        __fiber_test_value.seq = None;
        __fiber_test_value.payload = [
            ("command_id".to_owned(), Value::String(id.to_owned())),
            ("code".to_owned(), Value::String(code.to_owned())),
            (
                "message".to_owned(),
                Value::String("no such session".to_owned()),
            ),
        ]
        .into_iter()
        .collect();
        __fiber_test_value
    })
}

/// A hub refusal for an in-flight subscribe.
fn hub_refused(id: &str, code: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({
            "command_id": id,
            "code": code,
            "message": "no such session",
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    })
}

/// Folds a Fiber delegate as job `job` with session `delegate`.
fn start_delegate(app: &mut App, job: &str, delegate: &str) {
    app.on_line(session_line(
        "job_started",
        json!({"job_id": job, "description": format!("task {job}"),
            "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        "delegate_started",
        json!({"job_id": job,
            "delegate_session_id": delegate,
            "harness": "fiber", "model": "test/model", "workspace": "/w"}),
    ));
}

/// Folds the attached session's `job_completed` for `job`.
fn complete(app: &mut App, job: &str) {
    app.on_line(session_line(
        "job_completed",
        json!({"job_id": job, "status": "completed"}),
    ));
}

/// Opens `job`'s item view, returning the parsed lines going out.
fn open(app: &mut App, job: &str) -> Vec<Value> {
    match app.open_item(&contract::JobId(job.to_owned())) {
        Effect::Send(lines) => commands(lines),
        Effect::SendTracked(sents) => commands(sents.into_iter().map(|sent| sent.line).collect()),
        Effect::None => Vec::new(),
        Effect::Quit
        | Effect::ListFiles
        | Effect::FindPause { .. }
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::ExitTracked(_)
        | Effect::Copy(_)
        | Effect::OpenLink(_)
        | Effect::OpenFile(_)
        | Effect::ReadImage(_)
        | Effect::Feedback { .. } => panic!("opening sends or nothing"),
    }
}

/// Folds one assistant turn saying `text` into the open delegate's view.
fn delegate_turn(app: &mut App, text: &str) {
    for (kind, payload) in [
        ("turn_started", json!({"input": []})),
        ("assistant_message_started", json!({})),
        ("text_completed", json!({"text": text})),
        (
            "assistant_message_completed",
            json!({"outcome": "completed"}),
        ),
        ("turn_completed", json!({"outcome": "completed"})),
    ] {
        app.on_line(crate::app::testkit::session_line(
            DELEGATE_A,
            kind,
            payload,
            Some("a_1"),
        ));
    }
}

/// Renders `app` whole at 80 by 24: the buffer, for full-view text and
/// style asserts, so the fallback, the card and the outcome draw
/// together.
fn rendered(app: &mut App) -> ratatui::buffer::Buffer {
    app.set_size(80, 24);
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let _ = crate::view::render(app, area, &mut buf, None);
    buf
}

/// Asserts `needle` draws on its own dim row in `buf`, directly under
/// the path line.
fn assert_dim_line(buf: &ratatui::buffer::Buffer, needle: &str) {
    let text = crate::view::text(buf);
    let rows: Vec<&str> = text.lines().collect();
    let path = rows
        .iter()
        .position(|row| row.contains("Output since this terminal attached"))
        .unwrap_or_else(|| panic!("a path line"));
    let line = rows
        .iter()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("a row with {needle}"));
    assert_eq!(line, path + 1, "the fallback sits under the path line");
    let row = u16::try_from(line).unwrap_or(u16::MAX);
    for x in 0..buf.area.width {
        let cell = &buf[(x, row)];
        if cell.symbol() != " " {
            assert_eq!(
                cell.fg,
                crate::theme::Role::Muted.color(),
                "dim fallback {x}"
            );
        }
    }
}

/// Asserts the finished delegate's full view: the fallback, the card
/// and the outcome.
fn assert_finished_fallback(view: &str, fallback: &str) {
    assert!(view.contains(fallback), "the fallback:\n{view}");
    assert!(view.contains("◆ task j_1"), "the card:\n{view}");
    assert!(view.contains("completed"), "the outcome:\n{view}");
}

/// Opens `j_1`, completes it, then refuses the in-flight subscribe: the
/// terminal post-completion refusal path.
fn refused_finished(app: &mut App, code: &str) {
    start_delegate(app, "j_1", DELEGATE_A);
    let out = open(app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    complete(app, "j_1");
    app.on_line(session_refused(DELEGATE_A, &id, code));
}

#[test]
fn finished_open_refused_draws_one_dim_fallback() {
    let mut app = home();
    opened(&mut app);
    refused_finished(&mut app, "session_not_found");
    let buf = rendered(&mut app);
    let view = crate::view::text(&buf);
    assert_finished_fallback(&view, "No transcript: no such session");
    assert_dim_line(&buf, "No transcript: no such session");
}

#[test]
fn finished_open_refused_log_corrupt_draws_one_dim_fallback() {
    let mut app = home();
    opened(&mut app);
    refused_finished(&mut app, "log_corrupt");
    let buf = rendered(&mut app);
    let view = crate::view::text(&buf);
    assert_finished_fallback(&view, "No transcript: no such session");
    assert_dim_line(&buf, "No transcript: no such session");
}

#[test]
fn a_resume_clears_the_open_refusal() {
    let mut app = home();
    opened(&mut app);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    app.on_line(session_refused(DELEGATE_A, &id, "log_corrupt"));
    let running = crate::view::text(&rendered(&mut app));
    assert!(
        running.contains("Could not open"),
        "the refusal shows while running:\n{running}"
    );
    // A resume under the same job id turns the view live again, so the
    // stale refusal clears with the outcome.
    app.on_line(session_line(
        "job_started",
        json!({"job_id": "j_1", "description": "task j_1",
            "output_path": "/tmp/out"}),
    ));
    let view = crate::view::text(&rendered(&mut app));
    assert!(
        !view.contains("Could not open"),
        "the resume clears it:\n{view}"
    );
    assert!(view.contains("■ stop"), "the view runs again:\n{view}");
}

#[test]
fn running_open_refused_keeps_live_view() {
    let mut app = home();
    opened(&mut app);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    delegate_turn(&mut app, "live one");
    app.on_line(session_refused(DELEGATE_A, &id, "log_corrupt"));
    let buf = rendered(&mut app);
    let view = crate::view::text(&buf);
    assert!(
        view.contains("live one"),
        "the live transcript stays:\n{view}"
    );
    assert!(
        !view.contains("No transcript"),
        "no fallback on a running view:\n{view}"
    );
}

#[test]
fn finished_open_refused_after_running_draws_one_dim_fallback() {
    // The race, not a post-finish open: opened-while-running, refused
    // subscribe, then `JobCompleted` — with the parent rows present and
    // with an empty screen.
    for with_rows in [false, true] {
        let mut app = home();
        opened(&mut app);
        start_delegate(&mut app, "j_1", DELEGATE_A);
        let out = open(&mut app, "j_1");
        let id = subscribes(&out)
            .into_iter()
            .next()
            .and_then(|line| line["id"].as_str().map(str::to_owned))
            .unwrap_or_else(|| panic!("an id"));
        if with_rows {
            delegate_turn(&mut app, "live one");
        }
        app.on_line(session_refused(DELEGATE_A, &id, "log_corrupt"));
        complete(&mut app, "j_1");
        let buf = rendered(&mut app);
        let view = crate::view::text(&buf);
        assert_finished_fallback(&view, "No transcript: no such session");
        assert_dim_line(&buf, "No transcript: no such session");
    }
}

#[test]
fn refused_then_replayed_draws_the_transcript() {
    let mut app = home();
    opened(&mut app);
    refused_finished(&mut app, "session_not_found");
    let refused = crate::view::text(&rendered(&mut app));
    assert!(
        refused.contains("No transcript: no such session"),
        "the refusal hides the replay first:\n{refused}"
    );
    // The hub answers after the refusal: the replay folds into the open
    // view and clears the stale refusal with it, so the transcript draws.
    delegate_turn(&mut app, "late replay");
    let buf = rendered(&mut app);
    let view = crate::view::text(&buf);
    assert!(view.contains("late replay"), "the replay draws:\n{view}");
    assert!(
        !view.contains("No transcript"),
        "no stale fallback:\n{view}"
    );
    assert!(
        app.item_view().is_some_and(|item| item.has_transcript),
        "the gate follows the replay:\n{view}"
    );
}

/// Drives the clock: the frame time `now` reads from `clock`.
fn tick(app: &mut App, clock: &std::sync::Arc<fakes::clock::FakeClock>) {
    app.set_now(clock.now(), contract::clock::wall_ms(clock.wall()));
}

#[test]
fn retry_due_fires_at_its_moment() {
    let clock = fakes::clock::FakeClock::new();
    let at = clock.now();
    assert_eq!(RETRY, Duration::from_millis(500));
    let moment = at + RETRY;
    let before = moment
        .checked_sub(Duration::from_millis(1))
        .unwrap_or(moment);
    assert!(!retry_due(before, moment));
    assert!(retry_due(moment, moment));
    assert!(retry_due(moment + Duration::from_millis(1), moment));
}

#[test]
fn hub_session_not_found_refusal_retries_the_open_delegate_subscribe() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    let refused_at = clock.now();
    app.on_line(hub_refused(&id, "session_not_found"));
    assert_eq!(app.items_wake(), Some(refused_at + RETRY));
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY);
    tick(&mut app, &clock);
    let retry = subscribes(&commands(app.items_due(clock.now())));
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0]["session_id"], DELEGATE_A);
    assert_eq!(retry[0]["args"]["level"], "full");
}

#[test]
fn items_wake_stops_asking_once_the_retry_is_due() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    let refused_at = clock.now();
    app.on_line(hub_refused(&id, "session_not_found"));
    let retry_at = refused_at + RETRY;
    for (last_due, expected) in [
        (
            retry_at
                .checked_sub(Duration::from_millis(1))
                .expect("one millisecond before retry"),
            Some(retry_at),
        ),
        (retry_at, None),
        (retry_at + Duration::from_millis(1), None),
    ] {
        app.items.last_due = Some(last_due);
        assert_eq!(app.items_wake(), expected, "last due {last_due:?}");
    }
}

#[test]
fn a_view_refused_full_is_resent_once_at_the_retry() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    tick(&mut app, &clock);
    app.on_line(session_refused(DELEGATE_A, &id, "session_not_found"));
    assert!(commands(app.items_due(clock.now())).is_empty());
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY.checked_sub(Duration::from_millis(1)).unwrap_or(RETRY));
    assert!(commands(app.items_due(clock.now())).is_empty());
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_millis(1));
    let resent = subscribes(&commands(app.items_due(clock.now())));
    assert_eq!(resent.len(), 1);
    assert_eq!(resent[0]["session_id"], DELEGATE_A);
    assert_eq!(resent[0]["args"]["level"], "full");
    // Once resent, no second resend goes out on later steps.
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY);
    assert!(commands(app.items_due(clock.now())).is_empty());
}

#[test]
fn a_card_refused_summary_is_resent_likewise() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let card = commands(app.on_line(live(SESSION, json!({"state": "streaming"}))));
    let id = subscribes(&card)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    tick(&mut app, &clock);
    app.on_line(session_refused(DELEGATE_A, &id, "session_not_found"));
    // The card sends nothing more itself: the retry goes out through the
    // reconciler only.
    let again = commands(app.on_line(live(SESSION, json!({"state": "streaming"}))));
    assert!(subscribes(&again).is_empty());
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY);
    let resent = subscribes(&commands(app.items_due(clock.now())));
    assert_eq!(resent.len(), 1);
    assert_eq!(resent[0]["args"]["level"], "summary");
}

#[test]
fn no_resend_after_the_parent_lists_the_job_completed() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    tick(&mut app, &clock);
    app.on_line(session_refused(DELEGATE_A, &id, "session_not_found"));
    // The refusal, then the parent's `job_completed`, then the retry
    // moment: the wish is gone with the run.
    complete(&mut app, "j_1");
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY + Duration::from_secs(1));
    assert!(commands(app.items_due(clock.now())).is_empty());
}

#[test]
fn no_resend_with_the_link_down() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    tick(&mut app, &clock);
    app.on_line(session_refused(DELEGATE_A, &id, "session_not_found"));
    app.disconnected();
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY + Duration::from_secs(1));
    assert!(commands(app.items_due(clock.now())).is_empty());
}

#[test]
fn a_refusal_with_another_code_is_never_resent_and_leaves_no_wish() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    tick(&mut app, &clock);
    app.on_line(session_refused(DELEGATE_A, &id, "invalid_arguments"));
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY + Duration::from_secs(1));
    assert!(commands(app.items_due(clock.now())).is_empty());
    assert!(app.items_wake().is_none());
}

#[test]
fn the_wake_is_the_retry_then_nothing_once_in_flight() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    let refused_at = clock.now();
    tick(&mut app, &clock);
    app.on_line(session_refused(DELEGATE_A, &id, "session_not_found"));
    assert_eq!(app.items_wake(), Some(refused_at + RETRY));
    // The resend in flight asks no wake.
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY);
    let resent = commands(app.items_due(clock.now()));
    assert_eq!(subscribes(&resent).len(), 1);
    assert!(app.items_wake().is_none());
}

#[test]
fn a_close_while_full_is_in_flight_waits_for_its_acknowledgement() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let id = subscribes(&out)
        .into_iter()
        .next()
        .and_then(|line| line["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("an id"));
    app.close_item();
    // At several later instants the lowering waits and asks no wake.
    for _ in 0..3 {
        // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
        #[allow(
            clippy::disallowed_methods,
            reason = "no code under test waits on the clock (ruling 6179406086)"
        )]
        clock.advance(Duration::from_secs(1));
        assert!(commands(app.items_due(clock.now())).is_empty());
        assert!(app.items_wake().is_none());
    }
    app.on_line(session_accepted(DELEGATE_A, &id));
    let due = subscribes(&commands(app.items_due(clock.now())));
    assert_eq!(due.len(), 1);
    assert_eq!(due[0]["args"]["level"], "summary");
    // Once the lowering is acknowledged the wish is gone.
    let lowering = due[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("an id"))
        .to_owned();
    app.on_line(session_accepted(DELEGATE_A, &lowering));
    assert!(commands(app.items_due(clock.now())).is_empty());
    assert!(app.items_wake().is_none());
}

#[test]
fn two_refusals_keep_two_wishes() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    start_delegate(&mut app, "j_2", DELEGATE_B);
    let card = commands(app.on_line(live(SESSION, json!({"state": "streaming"}))));
    assert_eq!(subscribes(&card).len(), 2);
    tick(&mut app, &clock);
    for line in subscribes(&card) {
        let id = line["id"].as_str().unwrap_or_else(|| panic!("an id"));
        let session = line["session_id"]
            .as_str()
            .unwrap_or_else(|| panic!("a session"));
        app.on_line(session_refused(session, id, "session_not_found"));
    }
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(RETRY);
    let resent = subscribes(&commands(app.items_due(clock.now())));
    assert_eq!(resent.len(), 2);
}

#[test]
fn a_wish_the_connection_already_holds_is_dropped_with_nothing_sent() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = home();
    opened(&mut app);
    tick(&mut app, &clock);
    start_delegate(&mut app, "j_1", DELEGATE_A);
    let out = open(&mut app, "j_1");
    let acked: Vec<Value> = subscribes(&out);
    assert_eq!(acked.len(), 1);
    let id = acked[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("an id"))
        .to_owned();
    app.on_line(session_accepted(DELEGATE_A, &id));
    app.close_item();
    // The lowering goes out and is acknowledged: the held level is the
    // wanted one.
    let lowered = commands(app.items_due(clock.now()));
    assert_eq!(subscribes(&lowered).len(), 1);
    let lowering = subscribes(&lowered)[0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("an id"))
        .to_owned();
    app.on_line(session_accepted(DELEGATE_A, &lowering));
    assert!(commands(app.items_due(clock.now())).is_empty());
}
