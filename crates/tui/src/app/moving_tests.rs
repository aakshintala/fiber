//! Tests for the working line's state: when it shows, what it says
//! across a page cut, and what its click sends.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use contract::ErrorCode;
use contract::Seq;
use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};
use fakes::clock::FakeClock;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

use super::super::{App, Effect};
use crate::app::testkit::{SESSION, hello, session_line};
use crate::link::Line;
use crate::mouse::TargetId;

const WALL: u64 = 1_700_000_000_000;

/// An app with home state, attached to [`SESSION`], at 80x24, its
/// panel showing the default cards so the Session card paints.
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
            project: "-w".to_owned(),
            git: false,
        };
        test_value.panel_cards = ["session", "changed_files", "delegates", "jobs", "quota"]
            .map(str::to_owned)
            .to_vec();
        test_value
    });
    app.attach(contract::SessionId(SESSION.to_owned()));
    app.set_size(80, 24);
    app
}

/// A `session_status` for the attached session in `state`.
fn status(state: Value) -> Line {
    let mut payload = json!({
        "name": "fix the parser", "workspace": "/w",
        "project": "-w", "state": "idle", "started": 0, "calls": 0, "since": WALL,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
    });
    for (key, value) in state.as_object().cloned().unwrap_or_default() {
        payload[key] = value;
    }
    session_line(SESSION, "session_status", payload, None)
}

/// Renders `app` into an 80x24 frame and takes the wake the drawn
/// frame asked for, as the loop does after a draw.
fn rendered_wake(app: &App) -> Option<std::time::Instant> {
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    app.take_wake()
}

/// A turn running since `ts` milliseconds.
fn running(app: &mut App, ts: u64) {
    let Line::Session(mut env) = session_line(
        SESSION,
        "turn_started",
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "go"}]}]}),
        None,
    ) else {
        unreachable!("shared session_line builds a session envelope");
    };
    env.ts = ts;
    app.on_line(Line::Session(env));
}

/// The attached session's feed row reads `state`.
fn fed(app: &mut App, state: Value) {
    app.on_line(hello());
    app.on_line(status(state));
}

#[test]
fn the_line_shows_only_with_home_a_busy_turn_and_no_wait() {
    // No home: attached and busy, but no home state.
    let mut homeless = App::new(PathBuf::from("/w"));
    homeless.attach(contract::SessionId(SESSION.to_owned()));
    running(&mut homeless, 0);
    assert!(homeless.working_line().is_none());
    // Idle: home and attached, but no turn runs.
    let mut idle = app();
    fed(&mut idle, json!({"state": "idle"}));
    assert!(idle.working_line().is_none());
    // Busy: home, a running turn, and a working feed row.
    let mut busy = app();
    fed(&mut busy, json!({"state": "streaming"}));
    running(&mut busy, 0);
    let line = busy.working_line().expect("the working line");
    assert_eq!(line.started_ms, Some(0));
    assert!(line.retry.is_none());
    // Busy with a waiting feed row: the wait's own line shows instead.
    let mut waiting = app();
    fed(
        &mut waiting,
        json!({"state": "waiting", "waiting": {"request_id": "r_1",
            "kind": "approval", "summary": "shell cargo test"}}),
    );
    running(&mut waiting, 0);
    assert!(waiting.working_line().is_none());
    // Busy with a waiting row that left: a stale waiting state with an
    // exited row still shows the line while the phase stays busy.
    let mut left = app();
    fed(
        &mut left,
        json!({"state": "waiting", "waiting": {"request_id": "r_1",
            "kind": "approval", "summary": "shell cargo test"}}),
    );
    running(&mut left, 0);
    left.on_line(Line::Hub(contract::HubLine {
        kind: HubEventKind::SessionLeft,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"session_id": SESSION, "how": "exited"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    }));
    assert!(left.working_line().is_some());
    // Busy with the banner: the banner wins the row.
    let mut bannered = app();
    fed(&mut bannered, json!({"state": "streaming"}));
    running(&mut bannered, 0);
    bannered.connect_failed("Could not reach the hub: refused".to_owned());
    bannered.next_retry();
    assert!(bannered.working_line().is_none());
    assert!(bannered.working_row_shown());
}

#[test]
fn startup_mcp_progress_polls_once_per_acknowledged_tick() {
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.set_reduced_motion(true);
    app.set_now(origin, WALL);
    app.on_line(hello());

    let sent = app.start_mcp_progress(&contract::SessionId(SESSION.to_owned()));
    assert_eq!(sent.len(), 1);
    let query: Value = serde_json::from_str(&sent[0]).unwrap();
    assert_eq!(query["command"], "mcp_servers");
    let id = query["id"].as_str().unwrap_or_default().to_owned();
    assert!(app.poll_mcp_progress().is_empty(), "one query is in flight");
    assert_eq!(app.take_wake(), None);

    app.on_line_inner(session_line(
        SESSION,
        "command_accepted",
        json!({"command_id": id, "result": {"servers": [
            {"name": "alpha", "layer": "global", "state": "starting",
             "reason": "", "tools": 0, "approved": true, "auth_url": null},
            {"name": "beta", "layer": "project", "state": "starting",
             "reason": "", "tools": 0, "approved": true, "auth_url": null}
        ]}}),
        Some("a_1"),
    ));
    assert_eq!(
        app.outbox.waiting(&id),
        None,
        "the status query tag settled"
    );
    assert_eq!(app.working_line().and_then(|line| line.connecting), Some(2));
    let at = app.take_wake().expect("the next poll has a deadline");
    assert_eq!(at, origin.checked_add(crate::tick::TICK).unwrap());

    let (tx, rx) = std::sync::mpsc::channel();
    let mut ticker = crate::tick::TickThread::idle();
    let shared: Arc<dyn Clock> = clock.clone();
    ticker.start(shared, tx).unwrap();
    ticker.arm(Some(at));
    assert!(clock.await_parked(at, fakes::Deadline::after(Duration::from_secs(10))));
    clock.advance_when_parked(
        Some(at),
        None,
        crate::tick::TICK,
        &fakes::Deadline::after(Duration::from_secs(10)),
    );
    assert!(matches!(
        fakes::Deadline::after(Duration::from_secs(10)).recv(&rx),
        Ok(crate::Input::Tick)
    ));
    ticker.ack();
    app.set_now(clock.now(), WALL + 120);
    let next = app.settle_and_find_outgoing_if_up();
    assert_eq!(next.len(), 1);
    assert!(
        app.settle_and_find_outgoing_if_up().is_empty(),
        "no overlapping polls"
    );
    ticker.arm(app.take_wake());
    assert_eq!(ticker.armed(), None, "an in-flight query has no next poll");
    ticker.stop();
}

#[test]
fn startup_mcp_progress_shows_the_line_before_the_turn_is_busy() {
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.set_reduced_motion(true);
    app.set_now(origin, WALL);
    app.on_line(hello());
    assert!(matches!(
        &app.phase,
        super::super::Phase::Attached { busy: false, .. }
    ));

    let sent = app.start_mcp_progress(&contract::SessionId(SESSION.to_owned()));
    let query: Value = serde_json::from_str(&sent[0]).unwrap();
    let id = query["id"].as_str().unwrap_or_default();
    app.on_line_inner(session_line(
        SESSION,
        "command_accepted",
        json!({"command_id": id, "result": {"servers": [
            {"name": "alpha", "layer": "global", "state": "starting",
             "reason": "", "tools": 0, "approved": true, "auth_url": null}
        ]}}),
        Some("a_1"),
    ));

    let super::super::Phase::Attached { session, busy } = &app.phase else {
        panic!("startup progress keeps the app attached");
    };
    assert_eq!(session, &contract::SessionId(SESSION.to_owned()));
    assert!(!busy, "the first turn has not started");
    let startup = app
        .outbox
        .startup_mcp
        .as_ref()
        .filter(|progress| progress.session == *session && progress.starting.is_some());
    assert!(
        !startup.is_none(),
        "the attached session is still starting MCP"
    );

    let line = app
        .working_line()
        .expect("startup MCP progress shows the working line before a turn starts");
    assert_eq!(line.connecting, Some(1));
}

#[test]
fn settled_startup_progress_does_not_show_a_zero_connecting_count() {
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.set_reduced_motion(true);
    app.set_now(origin, WALL);
    app.on_line(hello());

    let sent = app.start_mcp_progress(&contract::SessionId(SESSION.to_owned()));
    let query: Value = serde_json::from_str(&sent[0]).unwrap();
    let id = query["id"].as_str().unwrap_or_default();
    app.on_line_inner(session_line(
        SESSION,
        "command_accepted",
        json!({"command_id": id, "result": {"servers": []}}),
        Some("a_1"),
    ));

    let line = app.working_line().expect("the settled startup line");
    assert_eq!(line.connecting, None);
}

#[test]
fn ending_the_matching_startup_clears_its_status_request() {
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.set_reduced_motion(true);
    app.set_now(origin, WALL);
    app.on_line(hello());

    let sent = app.start_mcp_progress(&contract::SessionId(SESSION.to_owned()));
    let query: Value = serde_json::from_str(&sent[0]).unwrap();
    let id = query["id"].as_str().unwrap_or_default().to_owned();
    assert!(app.outbox.waiting(&id).is_some());

    app.end_mcp_progress(&contract::SessionId(SESSION.to_owned()));

    assert!(app.outbox.startup_mcp.is_none());
    assert_eq!(app.outbox.waiting(&id), None);
}

#[test]
fn ending_another_session_keeps_startup_polling_and_its_request() {
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.set_reduced_motion(true);
    app.set_now(origin, WALL);
    app.on_line(hello());

    let sent = app.start_mcp_progress(&contract::SessionId(SESSION.to_owned()));
    let query: Value = serde_json::from_str(&sent[0]).unwrap();
    let id = query["id"].as_str().unwrap_or_default().to_owned();

    app.end_mcp_progress(&contract::SessionId("s_another".to_owned()));

    assert!(app.outbox.startup_mcp.is_some());
    assert!(app.outbox.waiting(&id).is_some());
}

#[test]
fn under_reduced_motion_the_line_asks_its_next_wall_second() {
    let clock = FakeClock::new();
    let origin = clock.origin();
    let started = WALL;
    let mut app = app();
    fed(&mut app, json!({"state": "streaming"}));
    running(&mut app, started);
    app.set_reduced_motion(true);
    // 400 ms into the turn: the next whole second is 600 ms out, not the
    // next 120 ms frame boundary.
    app.set_now(origin, started + 400);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(600))
    );
}

#[test]
fn working_row_shown_counts_the_banner_or_the_line() {
    let mut app = app();
    fed(&mut app, json!({"state": "idle"}));
    assert!(!app.working_row_shown());
    running(&mut app, 0);
    // Idle feed row with a busy turn: the line shows.
    fed(&mut app, json!({"state": "streaming"}));
    assert!(app.working_row_shown());
    // The banner shows without the line.
    app.connect_failed("Could not reach the hub: refused".to_owned());
    app.next_retry();
    assert!(app.working_row_shown());
    assert!(app.working_line().is_none());
}

#[test]
fn conversation_height_loses_one_row_while_the_line_shows() {
    let mut app = app();
    fed(&mut app, json!({"state": "idle"}));
    let idle = app.conversation_height();
    fed(&mut app, json!({"state": "streaming"}));
    running(&mut app, 0);
    assert!(app.working_line().is_some());
    assert_eq!(app.conversation_height(), idle.saturating_sub(1));
}

#[test]
fn clicking_interrupt_sends_cancel() {
    let mut app = app();
    fed(&mut app, json!({"state": "streaming"}));
    running(&mut app, 0);
    match app.on_click(TargetId::Interrupt) {
        Effect::Send(lines) => assert!(
            lines
                .iter()
                .any(|line| line.contains("\"command\":\"cancel\"")),
            "{lines:?}"
        ),
        Effect::SendTracked(_)
        | Effect::None
        | Effect::Quit
        | Effect::ExitTracked(_)
        | Effect::ListFiles
        | Effect::Search { .. }
        | Effect::Editor { .. }
        | Effect::Copy(_)
        | Effect::FindPause { .. }
        | Effect::OpenLink(_)
        | Effect::ReadImage(_)
        | Effect::Feedback { .. }
        | Effect::OpenFile(_) => panic!("interrupt sent nothing"),
    }
}

#[test]
fn clicking_interrupt_when_idle_or_disconnected_sends_nothing() {
    // Idle: nothing to interrupt.
    let mut idle = app();
    fed(&mut idle, json!({"state": "idle"}));
    assert_eq!(idle.on_click(TargetId::Interrupt), Effect::None);
    // Busy but disconnected: the cancel would go nowhere.
    let mut down = app();
    down.on_line(status(json!({"state": "streaming"})));
    running(&mut down, 0);
    assert_eq!(down.on_click(TargetId::Interrupt), Effect::None);
}

#[test]
fn elapsed_holds_across_a_page_cut_in_a_long_running_turn() {
    let started = 5_000;
    let mut app = app();
    fed(&mut app, json!({"state": "streaming"}));
    let mut seq = 0;
    let mut next = move || {
        seq += 1;
        Seq(seq - 1)
    };
    app.on_line(seq_line(
        "turn_started",
        None,
        json!({"input": [{
        "type": "message", "source": "driver",
        "content": [{"type": "text", "text": "go"}]}]}),
        started,
        next(),
    ));
    // Seventy replies: past the page's sixty-four lines, so the next
    // step cuts a page inside the running turn.
    for reply in 0..70 {
        app.on_line(seq_line(
            "text_completed",
            Some(&format!("a_m{reply}")),
            json!({"text": "line"}),
            started,
            next(),
        ));
    }
    app.on_line(seq_line("step_started", None, json!({}), started, next()));
    app.on_line(seq_line(
        "text_completed",
        Some("a_mx"),
        json!({"text": "more"}),
        started,
        next(),
    ));
    assert!(app.pages().index().pages().len() > 1, "no page cut");
    // The elapsed time reads the turn's start, not the open part's.
    let line = app.working_line().expect("the working line");
    assert_eq!(line.started_ms, Some(started));
}

/// One session envelope with its durable sequence number.
fn seq_line(kind: &str, action: Option<&str>, payload: Value, ts: u64, seq: contract::Seq) -> Line {
    Line::Session({
        let mut test_value = crate::app::testkit::envelope("", "", serde_json::json!({}));
        test_value.kind = EventKind::from_name(kind);
        test_value.session_id = contract::SessionId(SESSION.to_owned());
        test_value.ts = ts;
        test_value.schema_version = contract::SCHEMA_VERSION;
        test_value.turn_id = None;
        test_value.action_id = action.map(|id| contract::ActionId(id.to_owned()));
        test_value.seq = Some(seq);
        test_value.payload = payload.as_object().cloned().unwrap_or_default();
        test_value
    })
}

#[test]
fn the_retry_clears_when_the_call_gets_through() {
    for (kind, action, payload) in [
        (
            "assistant_message_delta",
            Some("a_m"),
            json!({"text": "Hi"}),
        ),
        ("text_completed", Some("a_m"), json!({"text": "Hi"})),
        ("reasoning_started", Some("a_r"), json!({})),
        ("turn_completed", None, json!({"outcome": "completed"})),
        (
            "tool_call_requested",
            Some("a_1"),
            json!({"name": "read", "arguments": {"path": "a"}}),
        ),
    ] {
        let mut app = app();
        fed(&mut app, json!({"state": "streaming"}));
        running(&mut app, 0);
        app.on_line(session_line(SESSION, "step_started", json!({}), None));
        app.on_line(session_line(
            SESSION,
            "retry_scheduled",
            json!({"code": "rate_limited", "attempt": 2,
                "delay_ms": 1_000, "last_attempt": 4}),
            Some("a_m"),
        ));
        assert!(app.working_line().is_some_and(|line| line.retry.is_some()));
        app.on_line(session_line(SESSION, kind, payload, action));
        if kind == "turn_completed" {
            // The turn ended with the call: no line, no retry.
            assert!(app.working_line().is_none(), "{kind}");
        } else {
            assert!(
                app.working_line().is_some_and(|line| line.retry.is_none()),
                "{kind}"
            );
        }
    }
}

#[test]
fn jobs_alone_ask_nothing() {
    let clock = FakeClock::new();
    let mut app = app();
    fed(&mut app, json!({"state": "jobs"}));
    app.set_now(clock.origin(), WALL);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    // The feed row works jobs with no busy turn: no line, no wake.
    assert!(app.working_line().is_none());
    assert_eq!(app.take_wake(), None);
}

#[test]
fn a_painted_animated_notice_asks_its_animation_wake() {
    use crate::ext::tests::AnimatedRenderer;
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.push_notice(ErrorCode::IoFailed, "a read failed".to_owned());
    let fake = std::rc::Rc::new(AnimatedRenderer::filling(
        "notice",
        Duration::from_millis(500),
        1,
    ));
    app.install_renderer(fake.clone());
    app.set_now(origin, WALL);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    // The notice paints frame 0 through the shared exit, so its key
    // marks and the frame asks its animation wake beside the fade wake.
    // `docs/tui.md`, "Animation": frame 0 is the notice's still form.
    assert_eq!(fake.frames.borrow().clone(), vec![0]);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(500))
    );
}

#[test]
fn a_notice_raised_during_a_drag_waits_for_the_release() {
    use crate::ext::tests::AnimatedRenderer;
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.notices.hold();
    app.push_notice(ErrorCode::IoFailed, "a read failed".to_owned());
    let fake = std::rc::Rc::new(AnimatedRenderer::filling(
        "notice",
        Duration::from_millis(500),
        1,
    ));
    app.install_renderer(fake.clone());
    app.set_now(origin, WALL);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    // A notice waiting for the drag's release is not on screen: no row,
    // no renderer call, and no animation wake.
    // `docs/tui.md`, "Notices": a notice that arrives during a drag waits for the release.
    assert!(fake.frames.borrow().is_empty());
    assert!(!crate::view::text(&buf).contains("a read failed"));
    assert_eq!(app.take_wake(), None);
    // After the release the row paints and starts at frame 0.
    app.notices.release();
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(fake.frames.borrow().clone(), vec![0]);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(500))
    );
}

#[test]
fn a_dismissed_notice_drops_its_animation_state_and_wake() {
    use crate::ext::tests::AnimatedRenderer;
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.push_notice(ErrorCode::IoFailed, "a read failed".to_owned());
    let fake = std::rc::Rc::new(AnimatedRenderer::filling(
        "notice",
        Duration::from_millis(500),
        1,
    ));
    app.install_renderer(fake.clone());
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    // Each frame closes through `take_wake`, as the loop does: the mark
    // rotates into the next frame's painted set, scheduling the advance.
    app.set_now(origin, WALL);
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(500))
    );
    app.set_now(
        origin.checked_add(Duration::from_millis(500)).expect("due"),
        WALL,
    );
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(1000))
    );
    app.set_now(
        origin
            .checked_add(Duration::from_millis(1000))
            .expect("due"),
        WALL,
    );
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(1500))
    );
    assert_eq!(fake.frames.borrow().clone(), vec![0, 1, 2]);
    // Dismissing drops the instance: the next render prunes every
    // per-notice store before painting, makes no further renderer call,
    // and arms no wake.
    // `docs/tui.md`, "Animation": a notice's animation state goes when the notice does.
    let id = app.notices.live_ids();
    assert_eq!(id.len(), 1);
    app.notices.dismiss(id[0]);
    app.set_now(
        origin
            .checked_add(Duration::from_millis(1500))
            .expect("due"),
        WALL,
    );
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(fake.frames.borrow().clone(), vec![0, 1, 2]);
    assert!(!app.pages().ext.cache.has_notice_state(id[0]));
    assert_eq!(app.take_wake(), None);
    // The same code and text raised again is a new item: frame 0, then 1.
    app.push_notice(ErrorCode::IoFailed, "a read failed".to_owned());
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(fake.frames.borrow().clone(), vec![0, 1, 2, 0]);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(2000))
    );
    app.set_now(
        origin
            .checked_add(Duration::from_millis(2000))
            .expect("due"),
        WALL,
    );
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(fake.frames.borrow().clone(), vec![0, 1, 2, 0, 1]);
}

#[test]
fn a_notice_expiring_after_its_paint_arms_no_animation_wake() {
    use crate::ext::tests::AnimatedRenderer;
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.push_notice(ErrorCode::IoFailed, "a read failed".to_owned());
    let fake = std::rc::Rc::new(AnimatedRenderer::filling(
        "notice",
        Duration::from_millis(500),
        1,
    ));
    app.install_renderer(fake.clone());
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    // The pre-draw sweep births the notice; two frames paint 0 then 1,
    // each closing through `take_wake` as the loop does.
    app.sweep_notices(origin);
    app.set_now(origin, WALL);
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(500))
    );
    app.set_now(
        origin.checked_add(Duration::from_millis(500)).expect("due"),
        WALL,
    );
    crate::view::render(&app, area, &mut buf, None);
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(1000))
    );
    assert_eq!(fake.frames.borrow().clone(), vec![0, 1]);
    // The post-draw sweep expires it past its fade: the still-painted
    // key is filtered, so no animation instant is armed, and with the
    // stack empty there is no fade instant either.
    // `docs/tui.md`, "Animation": an animation never holds a notice on screen.
    app.sweep_notices(origin.checked_add(crate::app::FADE).expect("fade"));
    assert_eq!(app.take_wake(), None);
}

#[test]
fn an_empty_replacement_stays_hidden_without_advancing_or_scheduling() {
    use crate::ext::tests::{SlotRenderer, SlotScript};
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.push_notice(ErrorCode::IoFailed, "a read failed".to_owned());
    let fake = std::rc::Rc::new(SlotRenderer::filling(
        &["notice"],
        SlotScript::Replace(vec![]),
    ));
    app.install_renderer(fake.clone());
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    app.set_now(origin, WALL);
    crate::view::render(&app, area, &mut buf, None);
    // Empty output hides the notice: no row, one hidden probe, no wake.
    // `docs/tui.md`, "Animation": no replacement lines stay hidden without advancing.
    assert!(!crate::view::text(&buf).contains("io_failed"));
    assert_eq!(fake.calls.borrow().len(), 1);
    assert_eq!(app.take_wake(), None);
    // A later frame reuses the hidden probe with no recall and no wake.
    app.set_now(
        origin.checked_add(Duration::from_millis(500)).expect("due"),
        WALL,
    );
    crate::view::render(&app, area, &mut buf, None);
    assert!(!crate::view::text(&buf).contains("io_failed"));
    assert_eq!(fake.calls.borrow().len(), 1);
    assert_eq!(app.take_wake(), None);
}

#[test]
fn an_animation_due_joins_the_wake_minimum() {
    use crate::ext::anim::AnimKey;
    let clock = FakeClock::new();
    let origin = clock.origin();
    let mut app = app();
    app.set_now(origin, WALL);
    // A painted animation due on the resident cache.
    let cache = app.pages().ext.cache.clone();
    let input = crate::ext::Input::Notice(crate::ext::Notice {
        code: "io_failed",
        text: "x",
        flat: false,
    });
    cache.begin_anim_frame(Some(origin), false);
    let fitted = cache
        .lines_animated(
            crate::ext::cache::PageKey::home(),
            "notice",
            "animated-test",
            None,
            &input,
            80,
            Duration::from_millis(500),
            |frame| {
                assert_eq!(frame, 0);
                (
                    crate::ext::Decision::Draw {
                        extension: "animated-test".into(),
                        lines: vec![vec![crate::ext::RawSpan {
                            text: "anim".into(),
                            ..crate::ext::RawSpan::default()
                        }]],
                    },
                    true,
                )
            },
        )
        .expect("frame 0");
    let key: AnimKey = fitted
        .first()
        .expect("one line")
        .anim
        .clone()
        .expect("tagged");
    cache.mark_painted(&[key]);
    // With no other moving item, the animation alone asks for its next
    // frame.
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(500))
    );
    // The spinner's ask: the next frame boundary, earlier than the
    // animation's next frame. The earliest wake wins.
    app.motion().ask_frame();
    assert_eq!(
        app.take_wake(),
        origin.checked_add(Duration::from_millis(120))
    );
}

#[test]
fn a_still_frame_takes_no_wake() {
    let clock = FakeClock::new();
    let mut app = app();
    app.set_now(clock.origin(), WALL);
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    // Nothing painted, nothing moving: no wake, no timer.
    assert_eq!(app.take_wake(), None);
}

/// The countdown wake arms at the next text change: the minute
/// rollover while minutes show, every second under the last minute
/// with the 60-second crossover first, and the expiry itself last
/// (`docs/tui.md`, "The panel"; WAKE-RULED).
#[test]
fn the_countdown_wake_arms_at_the_next_text_boundary() {
    let clock = FakeClock::new();
    let now = clock.now();
    // Minutes: 2_550_000 ms left reads "42m"; the 42-minute rollover
    // sits 30_001 ms out.
    let mut minutes = app();
    fed(&mut minutes, json!({"cache_expires": WALL + 2_550_000}));
    minutes.set_now(now, WALL);
    assert_eq!(
        rendered_wake(&minutes),
        Some(now + Duration::from_millis(30_001))
    );
    // The 60-second crossover: 61_000 ms left reads "1m" for 1_001 ms.
    let mut crossover = app();
    fed(&mut crossover, json!({"cache_expires": WALL + 61_000}));
    crossover.set_now(now, WALL);
    assert_eq!(
        rendered_wake(&crossover),
        Some(now + Duration::from_millis(1_001))
    );
    // Seconds: 59_999 ms left ticks every second.
    let mut seconds = app();
    fed(&mut seconds, json!({"cache_expires": WALL + 59_999}));
    seconds.set_now(now, WALL);
    assert_eq!(
        rendered_wake(&seconds),
        Some(now + Duration::from_millis(1_000))
    );
    // The last second wakes at the expiry itself.
    let mut last = app();
    fed(&mut last, json!({"cache_expires": WALL + 999}));
    last.set_now(now, WALL);
    assert_eq!(
        rendered_wake(&last),
        Some(now + Duration::from_millis(1_000))
    );
}

/// Constructing or scrolling past the Session card cannot keep an idle
/// terminal awake; only its painted countdown requests a boundary.
#[test]
fn the_countdown_wake_follows_the_visible_panel_rows() {
    let clock = FakeClock::new();
    let now = clock.now();
    let mut app = app();
    fed(&mut app, json!({"cache_expires": WALL + 2_550_000}));
    app.on_line(session_line(
        SESSION,
        "extension_ui",
        json!({"extension": "test", "widget": "padding", "lines": vec!["padding"; 30]}),
        None,
    ));
    app.set_now(now, WALL);
    let rows = crate::view::panel::rows(&app, 34);
    assert!(rows.iter().any(|row| row.line.to_string().contains("42m")));
    assert_eq!(app.take_wake(), None, "measurement is not painting");
    let paint = |app: &App, height| {
        let area = Rect::new(0, 0, 34, height);
        let mut buf = Buffer::empty(area);
        crate::view::panel::draw(app, area, &mut buf, &mut Vec::new());
        (crate::view::text(&buf), app.take_wake())
    };
    let (shown, wake) = paint(&app, 24);
    assert!(shown.contains("42m"), "{shown}");
    assert_eq!(wake, Some(now + Duration::from_millis(30_001)));
    let (shown, wake) = paint(&app, 5);
    assert!(!shown.contains("42m"), "{shown}");
    assert_eq!(wake, None, "below the viewport");
    // Horizontal cuts must retain an actual digit, not just its ellipsis.
    for (width, visible) in [(0, false), (7, false), (8, true)] {
        let area = Rect::new(0, 0, width, 24);
        let mut buf = Buffer::empty(area);
        crate::view::panel::draw(&app, area, &mut buf, &mut Vec::new());
        assert_eq!(
            app.take_wake(),
            visible.then(|| now + Duration::from_millis(30_001)),
            "panel width {width}",
        );
    }
    app.set_size(160, 12);
    for _ in 0..8 {
        app.scroll_panel(false);
    }
    assert!(app.panel_state().scroll() > 16);
    let (shown, wake) = paint(&app, 5);
    assert!(shown.contains("padding"), "{shown}");
    assert!(!shown.contains("42m"), "{shown}");
    assert_eq!(wake, None, "scrolled above the viewport");
}

/// The countdown arms no wake with no future expiry on screen: no
/// status, no expiry, or already expired (WAKE-RULED).
#[test]
fn the_countdown_wake_stays_quiet_without_a_future_expiry() {
    let clock = FakeClock::new();
    // Attached with no status on screen.
    let mut bare = app();
    bare.set_now(clock.now(), WALL);
    assert_eq!(rendered_wake(&bare), None);
    // A status with no expiry: the row reads "—".
    let mut dash = app();
    fed(&mut dash, json!({}));
    dash.set_now(clock.now(), WALL);
    assert_eq!(rendered_wake(&dash), None);
    // Expired: the row reads "expired" and nothing further can change.
    let mut spent = app();
    fed(&mut spent, json!({"cache_expires": WALL}));
    spent.set_now(clock.now(), WALL + 1);
    assert_eq!(rendered_wake(&spent), None);
}

/// An idle tick that does not change the countdown text draws an
/// identical frame and re-arms the same due: one wake per text change
/// (RULING-3771-REDRAW).
#[test]
fn an_idle_tick_without_a_text_change_draws_an_identical_frame() {
    let clock = FakeClock::new();
    let now = clock.now();
    let mut app = app();
    fed(&mut app, json!({"cache_expires": WALL + 2_550_000}));
    app.set_now(now, WALL);
    let area = Rect::new(0, 0, 80, 24);
    let mut first = Buffer::empty(area);
    crate::view::render(&app, area, &mut first, None);
    let due = app.take_wake();
    assert_eq!(due, Some(now + Duration::from_millis(30_001)));
    // The tick the wake fires, with the text unchanged, repaints the
    // same rows and re-arms the same due.
    let mut second = Buffer::empty(area);
    crate::view::render(&app, area, &mut second, None);
    assert_eq!(second, first);
    assert_eq!(app.take_wake(), due);
}

#[test]
fn the_banner_replaces_the_line() {
    let mut app = app();
    fed(&mut app, json!({"state": "streaming"}));
    running(&mut app, 0);
    app.connect_failed("Could not reach the hub: refused".to_owned());
    app.next_retry();
    app.next_retry();
    assert!(app.working_line().is_none());
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    crate::view::render(&app, area, &mut buf, None);
    let shown = crate::view::text(&buf);
    assert!(shown.contains("reconnecting (attempt 2)"), "{shown}");
    assert!(!shown.contains("Working"), "{shown}");
}
