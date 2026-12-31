//! Run-level tests for the tick: what a frame arms, what a tick draws,
//! and how ticks queue behind keys and history fetches, on the fake
//! clock beds `new_loop` lays (no home, so the working line never draws).

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use contract::clock::Clock;
use contract::{HubEventKind, events::EventKind};
use fakes::Deadline;
use fakes::clock::FakeClock;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::super::{Input, Loop};
use super::new_loop;
use crate::link::Line;

const SESSION: &str = "s_aaaaaaaaaaaaaaaa";

/// One named wall-clock deadline for every blocking wait.
const DEADLINE: Duration = Duration::from_secs(10);

/// One session envelope for `session`.
fn session_line_for(
    session: &str,
    kind: &str,
    payload: serde_json::Value,
    action: Option<&str>,
) -> Line {
    Line::Session({
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            contract::SessionId(session.to_owned()),
            0,
            None,
            action.map(|id| contract::ActionId(id.to_owned())),
            None,
            payload.as_object().cloned().unwrap_or_default(),
        )
    })
}

/// One session envelope.
fn session_line(kind: &str, payload: serde_json::Value, action: Option<&str>) -> Line {
    session_line_for(SESSION, kind, payload, action)
}

/// A loop with a running group: a turn, its step and its requested call.
/// No home, so the working line never draws; only the group line moves.
fn running() -> (Loop<TestBackend>, Arc<FakeClock>) {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    lp.app.attach(contract::SessionId(SESSION.to_owned()));
    lp.app.on_line(session_line(
        "turn_started",
        serde_json::json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "go"}]}]}),
        None,
    ));
    lp.app
        .on_line(session_line("step_started", serde_json::json!({}), None));
    lp.app.on_line(session_line(
        "tool_call_requested",
        serde_json::json!({"name": "read", "arguments": {"path": "a.rs"}}),
        Some("a_1"),
    ));
    (lp, clock)
}

/// Steps `input` with nowhere to fetch from: with no hub no history is
/// asked for.
fn step(lp: &mut Loop<TestBackend>, input: Input) -> Option<i32> {
    let (_hub, idle) = mpsc::channel();
    lp.step(input, &idle)
        .expect("loop step completes without terminal failure")
}

/// The drawn screen as text.
fn screen(lp: &Loop<TestBackend>) -> String {
    let area = Rect::new(0, 0, 60, 12);
    let mut buf = Buffer::empty(area);
    crate::view::render(&lp.app, area, &mut buf, None);
    crate::view::text(&buf)
}

/// Stops the loop's ticker, which joins its thread, under a deadline.
#[track_caller]
fn stop_ticker(mut lp: Loop<TestBackend>) {
    fakes::within("the ticker to stop", Deadline::after(DEADLINE), move || {
        lp.tick.stop();
    });
}

#[test]
fn a_running_group_arms_the_next_boundary() {
    let (mut lp, clock) = running();
    let origin = clock.origin();
    assert_eq!(step(&mut lp, Input::Resize), None);
    assert_eq!(
        lp.tick.armed(),
        origin.checked_add(Duration::from_millis(120))
    );
}

#[test]
fn an_idle_terminal_arms_nothing() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    assert_eq!(step(&mut lp, Input::Resize), None);
    assert_eq!(lp.tick.armed(), None);
}

#[test]
fn under_reduced_motion_a_running_group_arms_its_next_second() {
    let (mut lp, clock) = running();
    let origin = clock.origin();
    lp.app.set_reduced_motion(true);
    assert_eq!(step(&mut lp, Input::Resize), None);
    // The group's time is a wall-clock display, so it keeps its one-second
    // wake under reduced motion, as the working line does. No frame
    // boundary is armed: reduced motion stops the 120 ms ticks.
    assert_eq!(
        lp.tick.armed(),
        origin.checked_add(Duration::from_millis(1_000))
    );
}

#[test]
fn a_tick_through_the_thread_draws_the_next_frame() {
    let (mut lp, clock) = running();
    let origin = clock.origin();
    let at = origin
        .checked_add(Duration::from_millis(120))
        .expect("after the origin");
    let shared: Arc<dyn Clock> = clock.clone();
    let (tx, rx) = mpsc::channel();
    lp.tick
        .start(shared, tx)
        .unwrap_or_else(|err| panic!("tick start: {err}"));
    assert_eq!(step(&mut lp, Input::Resize), None);
    clock.advance_when_parked(
        Some(at),
        None,
        Duration::from_millis(120),
        &Deadline::after(DEADLINE),
    );
    assert!(matches!(
        Deadline::after(DEADLINE)
            .recv(&rx)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the tick: {err}")),
        Input::Tick
    ));
    assert_eq!(step(&mut lp, Input::Tick), None);
    assert!(screen(&lp).contains("⠙"), "{}", screen(&lp));
    stop_ticker(lp);
}

#[test]
fn a_tick_behind_a_key_is_acked_before_the_next() {
    let (mut lp, clock) = running();
    let origin = clock.origin();
    let at = origin
        .checked_add(Duration::from_millis(120))
        .expect("after the origin");
    let shared: Arc<dyn Clock> = clock.clone();
    let (tx, rx) = mpsc::channel();
    lp.tick
        .start(shared, tx)
        .unwrap_or_else(|err| panic!("tick start: {err}"));
    assert_eq!(step(&mut lp, Input::Resize), None);
    clock.advance_when_parked(
        Some(at),
        None,
        Duration::from_millis(120),
        &Deadline::after(DEADLINE),
    );
    // Tick A arrives and is held: nothing is stepped yet.
    assert!(matches!(
        Deadline::after(DEADLINE)
            .recv(&rx)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for tick A: {err}")),
        Input::Tick
    ));
    // A key steps and re-arms; the clock moves past the new deadline
    // while tick A is still out. That nothing sends meanwhile lives in
    // `gate_step_table`'s in-flight row; no quiet wait proves it here.
    assert_eq!(step(&mut lp, Input::Bytes(b"x".to_vec())), None);
    // No code under test waits on the clock here; the ticker is idle on its condvar with tick A unacked (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_millis(240));
    // Stepping tick A acks it. The step re-arms the next boundary, so
    // the frame's re-arm is the only deadline the thread reads: disarm
    // first, leaving the thread idle on its condvar, so it parks at that
    // instant every run.
    lp.tick.arm(None);
    assert_eq!(step(&mut lp, Input::Tick), None);
    let next = lp.tick.armed().expect("the frame re-armed");
    assert!(next > clock.now());
    clock.advance_when_parked(
        Some(next),
        None,
        next.duration_since(clock.now()),
        &Deadline::after(DEADLINE),
    );
    assert!(matches!(
        Deadline::after(DEADLINE)
            .recv(&rx)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for tick B: {err}")),
        Input::Tick
    ));
    stop_ticker(lp);
}

#[test]
fn a_tick_while_a_frame_waits_for_history_is_acked() {
    let (mut lp, clock) = running();
    let origin = clock.origin();
    let at = origin
        .checked_add(Duration::from_millis(120))
        .expect("after the origin");
    let shared: Arc<dyn Clock> = clock.clone();
    let (tx, rx) = mpsc::channel();
    lp.tick
        .start(shared, tx.clone())
        .unwrap_or_else(|err| panic!("tick start: {err}"));
    assert_eq!(step(&mut lp, Input::Resize), None);
    clock.advance_when_parked(
        Some(at),
        None,
        Duration::from_millis(120),
        &Deadline::after(DEADLINE),
    );
    // The wait must meet the tick before the answer. The thread sends it
    // after the advance returns, so take it and queue it again, then send
    // the answer behind it.
    let tick = Deadline::after(DEADLINE)
        .recv(&rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the tick: {err}"));
    assert!(matches!(tick, Input::Tick));
    tx.send(tick).unwrap_or_else(|err| panic!("requeue: {err}"));
    tx.send(Input::Hub(session_line(
        "command_accepted",
        serde_json::json!({"command_id": "c_1", "result": {"lines": []}}),
        None,
    )))
    .unwrap_or_else(|err| panic!("send: {err}"));
    let target = lp.app.session().cloned().expect("attached");
    // The wait blocks, so it runs on a thread that hands the loop back.
    let (lines, lp, rx) =
        fakes::within("the answer to c_1", Deadline::after(DEADLINE), move || {
            let lines = lp.hub.answer(
                &rx,
                "c_1",
                &target,
                &mut lp.app,
                &lp.tick,
                lp.clock.as_ref(),
                lp.tick.armed(),
            );
            (lines, lp, rx)
        });
    assert_eq!(lines, Ok(super::super::hub::Answer::Lines(Vec::new())));
    // Without the ack the next armed tick would never come: a deadline
    // already past sends at once.
    lp.tick.arm(Some(origin));
    assert!(matches!(
        Deadline::after(DEADLINE)
            .recv(&rx)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the next tick: {err}")),
        Input::Tick
    ));
    stop_ticker(lp);
}

/// A hub `hub_hello` this terminal reads.
fn hello() -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    })
}

/// A `session_status` for `session` in `state`.
fn status_for(session: &str, state: serde_json::Value) -> Line {
    let mut payload = serde_json::json!({
        "name": "fix the parser", "workspace": "/w",
        "project": "-w", "state": "idle", "started": 0, "calls": 0, "since": 1_700_000_000_000u64,
        "spend": {"tokens": {"input": 1, "cache_read": 0,
            "cache_write": {}, "output": 2},
            "cost": 0.0, "subscription_cost": 0.0},
        "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
    });
    for (key, value) in state.as_object().cloned().unwrap_or_default() {
        payload[key] = value;
    }
    session_line_for(session, "session_status", payload, None)
}

/// A `session_status` for the attached session in `state`.
fn status(state: serde_json::Value) -> Line {
    status_for(SESSION, state)
}

#[test]
fn under_reduced_motion_a_working_line_arms_its_next_second() {
    let (mut lp, clock) = running();
    let origin = clock.origin();
    // Home, a working feed row and a busy turn: the line draws.
    lp.app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value
    });
    lp.app.on_line(hello());
    lp.app
        .on_line(status(serde_json::json!({"state": "streaming"})));
    lp.app.set_reduced_motion(true);
    assert_eq!(step(&mut lp, Input::Resize), None);
    // The wall second is armed, not the next frame boundary.
    assert_eq!(
        lp.tick.armed(),
        origin.checked_add(Duration::from_millis(1_000))
    );
}

#[test]
fn a_waiting_card_arms_for_ten_seconds_then_stops() {
    let (mut lp, _) = super::new_loop(TestBackend::new(200, 40), None);
    let clock = FakeClock::new();
    lp.clock = clock.clone();
    let origin = clock.origin();
    // Home and two live sessions, one waiting since the wall time: the
    // rail draws at 200 columns.
    lp.app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: std::path::PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value
    });
    lp.app.attach(contract::SessionId(SESSION.to_owned()));
    lp.app.set_size(200, 40);
    lp.screen
        .resize(200, 40)
        .unwrap_or_else(|err| panic!("resize: {err:?}"));
    lp.app.on_line(status(serde_json::json!({"state": "waiting",
        "waiting": {"request_id": "r_1", "kind": "approval", "summary": "shell"}})));
    lp.app.on_line(status_for(
        "s_bbbbbbbbbbbbbbbb",
        serde_json::json!({"state": "idle"}),
    ));
    // Steps at T+0 and T+9 990 arm the pulse's next change.
    assert_eq!(step(&mut lp, Input::Resize), None);
    assert_eq!(
        lp.tick.armed(),
        origin.checked_add(Duration::from_millis(480))
    );
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_millis(9_990));
    assert_eq!(step(&mut lp, Input::Resize), None);
    assert_eq!(
        lp.tick.armed(),
        origin.checked_add(Duration::from_millis(10_000))
    );
    // At T+10 000 the pulse holds still: nothing arms.
    // No code under test waits on the clock here; it moves the frame time the app reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_millis(10));
    assert_eq!(step(&mut lp, Input::Resize), None);
    assert_eq!(lp.tick.armed(), None);
}

#[test]
fn quitting_stops_the_ticker() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    let clock = FakeClock::new();
    let shared: Arc<dyn Clock> = clock.clone();
    lp.clock = clock;
    let (tx, rx) = mpsc::channel();
    lp.tick
        .start(shared, tx.clone())
        .unwrap_or_else(|err| panic!("tick start: {err}"));
    drop(tx);
    // Quitting first ends the thread, dropping its sender; the loop then
    // sees every sender gone and returns.
    let mut lp = fakes::within("the ticker to stop", Deadline::after(DEADLINE), move || {
        lp.tick.stop();
        lp
    });
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("motion-quit".to_owned())
        .spawn(move || done.send(lp.run(&rx)).unwrap_or(()))
        .unwrap_or_else(|err| panic!("spawn: {err}"));
    assert_eq!(
        (Deadline::after(DEADLINE)
            .recv(&finished)
            .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the loop to quit: {err}")))
        .expect("event loop result succeeds"),
        0
    );
}
