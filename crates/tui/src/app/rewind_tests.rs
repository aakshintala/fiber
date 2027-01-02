//! Tests for `/rewind` (#680): the view listing the conversation's turns
//! back through the `forked_from` chain, the step boundaries each turn
//! opens into, and the rewind the person sends from the chosen point.

use std::sync::Arc;
use std::time::Duration;

use contract::ErrorCode;
use contract::HubEventKind;
use contract::clock::Clock;
use contract::events::EventKind;
use contract::{ActionId, Envelope, SessionId, TurnId};
use serde_json::{Value, json};

use crate::app::Effect;
use crate::app::commands::commands_testkit::{SESSION, attached, enter, sent, session_line};
use crate::app::testkit::session_rows as rows;

const OTHER: &str = "s_bbbbbbbbbbbbbbbb";
const ROOT: &str = "s_dddddddddddddddd";

/// One durable history line, as a `history` answer carries it.
fn history_line(
    session: &str,
    kind: &str,
    seq: u64,
    turn: Option<&str>,
    action: Option<&str>,
    payload: Value,
) -> Envelope {
    {
        crate::app::testkit::envelope_with_metadata(
            EventKind::from_name(kind),
            SessionId(session.to_owned()),
            0,
            turn.map(|id| TurnId(id.to_owned())),
            action.map(|id| ActionId(id.to_owned())),
            Some(contract::Seq(seq)),
            payload.as_object().cloned().unwrap_or_default(),
        )
    }
}

/// A `turn_started` input carrying one driver message.
fn message_input(text: &str) -> Value {
    json!({"input": [{"type": "message", "source": "driver",
        "content": [{"type": "text", "text": text}]}]})
}

/// A `turn_started` input for the summary turn a `rewind` asked for.
fn summary_input() -> Value {
    json!({"input": [{"type": "rewind", "command_id": "c_9"}]})
}

/// A `session_started` payload, forked from `parent` at `seq` when given.
fn started(parent: Option<(&str, u64)>) -> Value {
    let mut started = json!({
        "workspace": "/w",
        "variables": {
            "path": "/usr/bin:/bin",
            "names": [],
            "source": "inherited",
        },
    });
    if let Some((session, seq)) = parent {
        started["forked_from"] = json!({"session_id": session, "seq": seq});
    }
    started
}

/// A rewind's `session_started` payload, continuing `parent` at `seq`.
fn rewound_started(parent: &str, seq: u64) -> Value {
    let mut started = started(Some((parent, seq)));
    started["rewind"] = json!({
        "note": "None of it is undone.\n\nJobs that were running when this conversation was rewound were stopped:\n- j_2: beta task\n- j_1: alpha task",
        "summary": null,
    });
    started
}

/// The attached session's first history answer: A is a rewind of B at
/// B's seq 3, holding two turns of its own.
fn segment_a() -> Vec<Envelope> {
    vec![
        history_line(
            SESSION,
            "session_started",
            0,
            None,
            None,
            started(Some((OTHER, 3))),
        ),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            3,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            4,
            Some("t_2"),
            None,
            message_input("second"),
        ),
        history_line(SESSION, "step_started", 5, Some("t_2"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            6,
            Some("t_2"),
            None,
            json!({"outcome": "completed"}),
        ),
    ]
}

/// B's lines up to the point A continues from: one turn, then the root.
fn segment_b() -> Vec<Envelope> {
    vec![
        history_line(OTHER, "session_started", 0, None, None, started(None)),
        history_line(
            OTHER,
            "turn_started",
            1,
            Some("t_0"),
            None,
            message_input("older"),
        ),
        history_line(
            OTHER,
            "turn_completed",
            2,
            Some("t_0"),
            None,
            json!({"outcome": "completed"}),
        ),
    ]
}

/// B's lines forked from a root session, used to exercise a third page.
fn segment_b_with_parent() -> Vec<Envelope> {
    vec![
        history_line(
            OTHER,
            "session_started",
            0,
            None,
            None,
            started(Some((ROOT, 3))),
        ),
        history_line(
            OTHER,
            "turn_started",
            1,
            Some("t_0"),
            None,
            message_input("older"),
        ),
        history_line(
            OTHER,
            "turn_completed",
            2,
            Some("t_0"),
            None,
            json!({"outcome": "completed"}),
        ),
    ]
}

/// Feeds a `command_accepted` history answer for `id`, returning what the
/// app sends next.
fn accept(app: &mut crate::app::App, id: &Value, lines: Vec<Envelope>) -> Vec<String> {
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": id, "result": {"lines": lines}}),
    ))
}

fn accept_in(
    app: &mut crate::app::App,
    session: &str,
    id: &Value,
    lines: Vec<Envelope>,
) -> Vec<String> {
    app.on_line(crate::link::Line::Session(crate::app::testkit::envelope(
        session,
        "command_accepted",
        json!({"command_id": id, "result": {"lines": lines}}),
    )))
}

/// Opens `/rewind` at the fake clock's now, returning the command lines.
fn open(app: &mut crate::app::App, clock: &Arc<fakes::clock::FakeClock>) -> Vec<Value> {
    app.set_now(clock.now(), contract::clock::wall_ms(clock.wall()));
    let lines = sent(enter(app, "/rewind"));
    assert_eq!(app.draft(), "");
    assert!(app.session_view_screen(80).is_some());
    lines
}

/// The summary checkbox row, unchecked.
const CHECK: &str = "[ ] Summarise the path after the point";
/// The summary checkbox row, checked.
const CHECKED: &str = "[x] Summarise the path after the point";
/// The Rewind row.
const ACTION: &str = "Rewind";
/// The session an accepted `rewind` names.
const NEW: &str = "s_cccccccccccccccc";
/// The session a second consecutive accepted rewind names.
const NEWER: &str = "s_eeeeeeeeeeeeeeee";
/// A `summary_failed` refusal's first choice: try the summary again.
const RETRY: &str = "Retry with summary";
/// A `summary_failed` refusal's second choice: rewind with no summary.
const WITHOUT: &str = "Rewind without summary";
/// A `summary_failed` refusal's third choice: back to the list.
const CANCEL: &str = "Cancel";

/// A hub `command_rejected` for `id` with `code` and `message`.
fn hub_refused(id: &Value, code: &str, message: &str) -> crate::link::Line {
    crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [
            ("command_id".to_owned(), id.clone()),
            ("code".to_owned(), Value::String(code.to_owned())),
            ("message".to_owned(), Value::String(message.to_owned())),
        ]
        .into_iter()
        .collect(),
    })
}

/// A hub `stream_closed` naming `session`.
fn hub_closed(session: &str) -> crate::link::Line {
    crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::StreamClosed,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: [("session_id".to_owned(), Value::String(session.to_owned()))]
            .into_iter()
            .collect(),
    })
}

/// The selected point's holding session and seq, as the sent `rewind`
/// would name them: the selected row's first boundary.
fn point(app: &crate::app::App) -> Option<(String, u64)> {
    let frame = app.session_view_screen(80)?;
    let at = frame.list.selected();
    app.rewind.turn_bounds(at).first().cloned()
}

/// The rendered row containing `content`.
fn rendered_row(app: &crate::app::App, content: &str) -> usize {
    app.session_view_screen(80)
        .expect("the view is open")
        .rows
        .iter()
        .position(|cells| cells.iter().any(|(text, _, _)| text.contains(content)))
        .unwrap_or_else(|| panic!("no rendered row contains {content:?}"))
}

#[test]
fn rewind_history_answers_and_refusals_settle_their_tags() {
    use crate::app::Waiting;
    for accepted in [false, true] {
        let clock = fakes::clock::FakeClock::new();
        let mut app = attached();
        let requests = open(&mut app, &clock);
        let id = requests[0]["id"].as_str().unwrap();
        assert_eq!(app.outbox.waiting(id), Some(Waiting::RewindHistory));
        if accepted {
            let next = accept(&mut app, &requests[0]["id"], segment_a());
            let next: Value = serde_json::from_str(&next[0]).unwrap();
            assert_eq!(
                app.outbox.waiting(next["id"].as_str().unwrap()),
                Some(Waiting::RewindHistory)
            );
            assert!(rows(&app).iter().any(|row| row.contains("before: first")));
        } else {
            refuse(&mut app, &requests[0]["id"], "busy");
            assert_eq!(
                app.session_view_screen(80).unwrap().below,
                ["busy happened"]
            );
        }
        assert_eq!(app.outbox.waiting(id), None);
    }
}

#[test]
fn rewind_send_answers_and_refusals_settle_their_tags() {
    use crate::app::Waiting;
    for accepted in [false, true] {
        let clock = fakes::clock::FakeClock::new();
        let mut app = attached();
        let first = open(&mut app, &clock);
        let next = accept(&mut app, &first[0]["id"], segment_a());
        let next: Value = serde_json::from_str(&next[0]).unwrap();
        accept(&mut app, &next["id"], segment_b());
        let request = send_rewind(&mut app, &clock);
        let id = request[0]["id"].as_str().unwrap();
        assert_eq!(app.outbox.waiting(id), Some(Waiting::RewindSend));
        if accepted {
            app.on_line(session_line(
                "command_accepted",
                json!({"command_id":id,"result":{"new_session_id":NEW}}),
            ));
            assert_eq!(app.session(), Some(&contract::SessionId(NEW.to_owned())));
        } else {
            refuse(&mut app, &request[0]["id"], "busy");
            assert!(rows(&app).iter().any(|row| row.contains("busy happened")));
        }
        assert_eq!(app.outbox.waiting(id), None);
    }
}

#[test]
fn an_untagged_answer_with_the_rewind_view_open_changes_nothing() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let requests = open(&mut app, &clock);
    let before = rows(&app);
    accept(&mut app, &json!("c_unknown"), segment_a());
    assert_eq!(rows(&app), before);
    accept(&mut app, &requests[0]["id"], segment_a());
    assert!(rows(&app).iter().any(|row| row.contains("before: first")));
}

#[test]
fn an_untagged_refusal_with_the_rewind_view_open_changes_nothing() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let requests = open(&mut app, &clock);
    let before = rows(&app);
    refuse(&mut app, &json!("c_unknown"), "busy");
    assert_eq!(rows(&app), before);
    refuse(&mut app, &requests[0]["id"], "busy");
    assert_eq!(
        app.session_view_screen(80).unwrap().below,
        ["busy happened"]
    );
}

#[test]
fn rewind_asks_history_on_open() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "history");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({}));
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.title, "Rewind");
    assert_eq!(frame.command, "/rewind");
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app), [CHECK, ACTION]);
}

#[test]
fn two_segments_fold_with_the_default_on_the_latest_turn() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    // The first answer folds A's turns and pages B next, naming its
    // session and stopping at the point A continues from: one request
    // on the wire.
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        rows(&app),
        ["before: first", "before: second", CHECK, ACTION]
    );
    // The default is the latest turn's start: start boundaries resolve
    // before content rows, and a step's own session filters its fold.
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.selected(), 1);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert_eq!(next.len(), 1);
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert_eq!(asked["command"], "history");
    assert_eq!(asked["session_id"], SESSION);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert_eq!(asked["args"], json!({"session_id": OTHER, "to_seq": 3}));
    // B's answer folds its turn before A's, and the walk ends at the
    // root: nothing more goes out.
    let id = asked["id"].clone();
    let done = accept(&mut app, &id, segment_b());
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    assert_eq!(
        rows(&app),
        [
            "before: older",
            "before: first",
            "before: second",
            CHECK,
            ACTION
        ]
    );
    // The default is the start of the latest turn: turn-start seq minus
    // one, distinct from the after-input boundary at turn-start seq.
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 2);
    let out = send_rewind(&mut app, &clock);
    assert_eq!(out[0]["args"], json!({"seq": 3, "summarise": false}));
    let bounds = app.rewind.turn_bounds(2);
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(
        bounds,
        vec![
            (SESSION.to_owned(), 3),
            (SESSION.to_owned(), 4),
            (SESSION.to_owned(), 6),
        ]
    );
}

#[test]
fn a_summary_turn_lists_but_does_not_take_the_default() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(
            SESSION,
            "turn_completed",
            2,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            3,
            Some("t_2"),
            None,
            summary_input(),
        ),
        history_line(SESSION, "step_started", 4, Some("t_2"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            5,
            Some("t_2"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            6,
            Some("t_3"),
            None,
            message_input("third"),
        ),
        history_line(SESSION, "step_started", 7, Some("t_3"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            8,
            Some("t_3"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    assert_eq!(
        rows(&app),
        [
            "before: first",
            "before: rewind summary",
            "before: third",
            CHECK,
            ACTION
        ]
    );
    // The default is the latest turn that is not a summary's, while the
    // summary turn still lists its step boundaries.
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 2);
    let out = send_rewind(&mut app, &clock);
    assert_eq!(out[0]["args"], json!({"seq": 5, "summarise": false}));
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(
        app.rewind.turn_bounds(1),
        vec![
            (SESSION.to_owned(), 2),
            (SESSION.to_owned(), 3),
            (SESSION.to_owned(), 5),
        ]
    );
}

#[test]
fn an_empty_log_lists_no_turns() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    // No lines at all, and a log with no turn in it, both list nothing.
    for held in [
        Vec::new(),
        vec![history_line(
            SESSION,
            "session_started",
            0,
            None,
            None,
            started(None),
        )],
    ] {
        let done = accept(&mut app, &lines[0]["id"], held);
        // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
        assert!(done.is_empty());
        // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
        assert_eq!(rows(&app), [CHECK, ACTION]);
        let frame = app.session_view_screen(80).expect("the view is open");
        assert_eq!(frame.below, ["No turns to rewind."]);
    }
}

#[test]
fn post_point_lines_refuse_the_whole_segment() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert_eq!(next.len(), 1);
    // B's answer reaches past the point A continues from: the segment
    // is refused, so the cut-off turn never lists and the walk ends.
    let mut past = segment_b();
    past.push(history_line(
        OTHER,
        "turn_started",
        4,
        Some("t_cut"),
        None,
        message_input("cut off"),
    ));
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], past);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    assert_eq!(
        rows(&app),
        ["before: first", "before: second", CHECK, ACTION]
    );
}

#[test]
fn the_point_itself_belongs_to_the_parent() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    // B's answer ends exactly at the point A continues from: the line
    // counts in B's log, so the segment folds and the walk ends with no
    // further request.
    let at = vec![
        history_line(OTHER, "session_started", 0, None, None, started(None)),
        history_line(
            OTHER,
            "turn_started",
            1,
            Some("t_0"),
            None,
            message_input("older"),
        ),
        history_line(OTHER, "step_started", 2, Some("t_0"), None, json!({})),
        history_line(
            OTHER,
            "turn_completed",
            3,
            Some("t_0"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], at);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    assert_eq!(
        rows(&app),
        [
            "before: older",
            "before: first",
            "before: second",
            CHECK,
            ACTION
        ]
    );
    // Only points before lines that start a turn or step are offered
    // in an ancestor history (`docs/events.md`, "Rewind").
    assert_eq!(
        app.rewind.turn_bounds(0),
        vec![(OTHER.to_owned(), 0), (OTHER.to_owned(), 1)]
    );
}

#[test]
fn an_unreadable_answer_ends_the_walk_with_the_error() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    // A valid answer for another command carries no history lines: the
    // walk ends with the error, and a late answer for the dropped id
    // folds nowhere.
    let done = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": lines[0]["id"], "result": {"tools": []}}),
    ));
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.below, ["the answer could not be read"]);
    accept(&mut app, &lines[0]["id"], segment_a());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app), [CHECK, ACTION]);
}

#[test]
fn a_gapped_answer_ends_the_walk() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    // The first answer holds the two latest lines; the older answer
    // skips seq 4, so it leaves a gap, folds nowhere, and ends the walk
    // with the turns read so far.
    let mut first = segment_a();
    first.drain(..5);
    let next = accept(&mut app, &lines[0]["id"], first);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert_eq!(next.len(), 1);
    // The next page stops just below the lines read so far.
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert_eq!(asked["command"], "history");
    assert_eq!(asked["session_id"], SESSION);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert_eq!(asked["args"], json!({"to_seq": 4}));
    let mut older = segment_a();
    older.truncate(4);
    older.remove(1);
    let done = accept(&mut app, &asked["id"], older);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app), [CHECK, ACTION]);
}

#[test]
fn unanswered_calls_drop_later_boundaries() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    // The call starting at seq 3 never answers: the start and the
    // after-input boundary stand, while the boundaries at and past the
    // call do not.
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_started",
            3,
            Some("t_1"),
            Some("a_1"),
            json!({"effects": [], "reversible": true}),
        ),
        history_line(SESSION, "step_started", 4, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            5,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    assert_eq!(
        app.rewind.turn_bounds(0),
        vec![(SESSION.to_owned(), 0), (SESSION.to_owned(), 1)]
    );

    // An answered call keeps its boundaries: the one at its completion
    // and the ones past it.
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_started",
            3,
            Some("t_1"),
            Some("a_1"),
            json!({"effects": [], "reversible": true}),
        ),
        history_line(
            SESSION,
            "tool_call_completed",
            4,
            Some("t_1"),
            Some("a_1"),
            json!({"status": "completed", "content": []}),
        ),
        history_line(SESSION, "step_started", 5, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            6,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    assert_eq!(
        app.rewind.turn_bounds(0),
        vec![
            (SESSION.to_owned(), 0),
            (SESSION.to_owned(), 1),
            (SESSION.to_owned(), 4),
            (SESSION.to_owned(), 6),
        ]
    );
}

#[test]
fn history_wait_times_out_as_a_lost_connection() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let sent_at = clock.now();
    // The wait arms the frame's wake at its deadline: the signal the
    // test advances past.
    // A `history` wait ends as a lost connection after 10 s (`docs/tui.md`, "History and paging").
    assert_eq!(app.take_wake(), Some(sent_at + Duration::from_secs(10)));
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(11));
    app.set_now(clock.now(), contract::clock::wall_ms(clock.wall()));
    // A `history` wait ends as a lost connection after 10 s (`docs/tui.md`, "History and paging").
    assert!(app.rewind_due(clock.now()));
    // Past the bound the wait ends as a lost connection, and the late
    // answer finds no pending id, so it folds nowhere.
    app.disconnected();
    assert_eq!(app.notice(), Some("Connection lost."));
    // A `history` wait ends as a lost connection after 10 s (`docs/tui.md`, "History and paging").
    assert_eq!(app.take_wake(), None);
    accept(&mut app, &lines[0]["id"], segment_a());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app), [CHECK, ACTION]);
}

#[test]
fn the_history_wait_ends_exactly_at_ten_seconds() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    open(&mut app, &clock);
    let sent_at = clock.now();
    // A `history` wait ends as a lost connection after 10 s (`docs/tui.md`, "History and paging").
    assert!(!app.rewind_due(sent_at + Duration::from_secs(9)));
    let almost = (sent_at + Duration::from_secs(10))
        .checked_sub(Duration::from_nanos(1))
        .expect("one nanosecond in");
    // A `history` wait ends as a lost connection after 10 s (`docs/tui.md`, "History and paging").
    assert!(!app.rewind_due(almost));
    assert!(app.rewind_due(sent_at + Duration::from_secs(10)));
    // A `history` wait ends as a lost connection after 10 s (`docs/tui.md`, "History and paging").
    assert!(app.rewind_due(sent_at + Duration::from_secs(11)));
}

#[test]
fn stream_reopened_ends_the_wait_at_once() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    app.on_line(crate::link::Line::Hub(contract::HubLine {
        kind: HubEventKind::StreamReopened,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::Map::new(),
    }));
    // A `history` wait ends as a lost connection after 10 s (`docs/tui.md`, "History and paging").
    assert_eq!(app.take_wake(), None);
    // The late answer matches no pending id and folds nowhere.
    accept(&mut app, &lines[0]["id"], segment_a());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app), [CHECK, ACTION]);
}

#[test]
fn close_and_reopen_drops_the_old_answer() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let first = open(&mut app, &clock);
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    assert!(app.session_view_screen(80).is_none());
    let second = open(&mut app, &clock);
    assert_ne!(first[0]["id"], second[0]["id"]);
    // The old answer arrives after the reopen: it folds nowhere.
    accept(&mut app, &first[0]["id"], segment_a());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app), [CHECK, ACTION]);
    // The new answer folds.
    accept(&mut app, &second[0]["id"], segment_a());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        rows(&app),
        ["before: first", "before: second", CHECK, ACTION]
    );
}

/// A reopened view ignores the old history's rejection too: the old
/// tags are forgotten with the old view, so the old answer and the old
/// rejection fold nowhere and the new wait survives both.
#[test]
fn a_reopened_view_ignores_the_old_history_s_rejection() {
    use crate::app::Waiting;
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let first = open(&mut app, &clock);
    let id_a = first[0]["id"].clone();
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    assert!(app.session_view_screen(80).is_none());
    let second = open(&mut app, &clock);
    let id_b = second[0]["id"].clone();
    assert_ne!(id_a, id_b);
    // The old answer folds nowhere, and B's wait survives it.
    accept(&mut app, &id_a, segment_a());
    assert_eq!(rows(&app), [CHECK, ACTION]);
    assert_eq!(
        app.outbox.waiting(id_b.as_str().unwrap()),
        Some(Waiting::RewindHistory)
    );
    // The old rejection shows no failure, and B still waits.
    refuse(&mut app, &id_a, "busy");
    assert_eq!(rows(&app), [CHECK, ACTION]);
    assert_eq!(
        app.outbox.waiting(id_b.as_str().unwrap()),
        Some(Waiting::RewindHistory)
    );
    // B's answer still folds.
    accept(&mut app, &id_b, segment_a());
    assert!(rows(&app).iter().any(|row| row.contains("before: first")));
}

/// A repeat answer for one history id falls through: its tag settled
/// with the first answer, so nothing folds again and the next page's
/// wait survives.
#[test]
fn a_repeat_history_answer_falls_through_with_its_tag_gone() {
    use crate::app::Waiting;
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let id = lines[0]["id"].clone();
    let next = accept(&mut app, &id, segment_a());
    let next: Value = serde_json::from_str(&next[0]).unwrap();
    let waiting = next["id"].as_str().unwrap().to_owned();
    let before = rows(&app);
    accept(&mut app, &id, segment_a());
    assert_eq!(rows(&app), before);
    assert_eq!(app.outbox.waiting(&waiting), Some(Waiting::RewindHistory));
}

/// A send answer for an unknown id attaches nothing: the live send
/// still waits on its tag, and the real answer still attaches.
#[test]
fn a_stale_send_answer_attaches_nothing_and_keeps_the_send_waiting() {
    use crate::app::Waiting;
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    let id = out[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::RewindSend));
    // A stale send answer attaches nothing and leaves the wait alone.
    let answered = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": "c_stale", "result": {"new_session_id": NEW}}),
    ));
    assert!(answered.is_empty());
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    assert!(app.session_view_screen(80).is_some());
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::RewindSend));
    // The live send's answer still attaches and closes the view.
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": id, "result": {"new_session_id": NEW}}),
    ));
    assert_eq!(app.session(), Some(&contract::SessionId(NEW.to_owned())));
}

/// A `command_rejected` for an unknown id while a rewind send waits
/// leaves the live send waiting: flipping the `&&` to `||` settles the
/// unknown id and shows its refusal.
#[test]
fn an_unknown_send_refusal_leaves_the_live_send_waiting() {
    use crate::app::Waiting;
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    let id = out[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::RewindSend));
    let before = rows(&app);
    // The router drops an untagged id before it reaches rewind_refused,
    // so drive the handler directly: only the tag plus the send gate
    // together settle.
    app.rewind_refused(&contract::events::CommandRejected {
        command_id: Some(contract::CommandId("c_unknown".to_owned())),
        code: ErrorCode::Busy,
        message: "busy happened".to_owned(),
    });
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::RewindSend));
    assert_eq!(rows(&app), before);
    assert!(
        !rows(&app).iter().any(|row| row.contains("busy happened")),
        "an unknown refusal shows no refusal"
    );
}

/// An answer after the view closed folds nowhere: no pending entry
/// stands, so the lingering tag is left alone.
#[test]
fn an_answer_after_close_folds_nowhere_and_leaves_the_tag() {
    use crate::app::Waiting;
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let id = lines[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    assert!(app.session_view_screen(80).is_none());
    accept(&mut app, &lines[0]["id"], segment_a());
    assert!(app.session_view_screen(80).is_none());
    assert_eq!(app.outbox.waiting(&id), Some(Waiting::RewindHistory));
}

/// A hub refusal for a send tag with no send on the wire owns nothing:
/// the detail check still gates after the tag.
#[test]
fn a_hub_rejection_for_a_send_tag_without_a_send_changes_nothing() {
    use crate::app::Waiting;
    let mut app = attached();
    app.outbox.wait("c_send", Waiting::RewindSend);
    assert!(!app.rewind_hub_refused(
        "c_send",
        ErrorCode::Busy,
        "busy happened",
        &Waiting::RewindSend
    ));
    assert_eq!(app.outbox.waiting("c_send"), Some(Waiting::RewindSend));
}

/// A retry after refusal registers exactly one send tag for its new
/// id: the refused tag settles with the refusal.
#[test]
fn a_retry_after_refusal_registers_one_send_tag_for_its_new_id() {
    use crate::app::Waiting;
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    let first = out[0]["id"].clone();
    refuse(&mut app, &out[0]["id"], "summary_failed");
    let grown = rows(&app);
    goto(&mut app, &clock, grown.len() - 3);
    let retry = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    assert_eq!(retry.len(), 1);
    assert_ne!(retry[0]["id"], first);
    let new_id = retry[0]["id"].as_str().unwrap();
    assert_eq!(app.outbox.waiting(new_id), Some(Waiting::RewindSend));
    assert_eq!(app.outbox.waiting(first.as_str().unwrap()), None);
}

#[test]
fn a_rejected_history_keeps_the_error() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    app.on_line(session_line(
        "command_rejected",
        json!({"command_id": lines[0]["id"], "code": "invalid_arguments",
            "message": "from_session_id is off the chain"}),
    ));
    // A `history` wait ends as a lost connection after 10 s (`docs/tui.md`, "History and paging").
    assert_eq!(app.take_wake(), None);
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.below, ["from_session_id is off the chain"]);
    // A late answer for the dropped id folds nowhere.
    accept(&mut app, &lines[0]["id"], segment_a());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app), [CHECK, ACTION]);
}

/// Moves the list cursor onto visible row `at`, through the public keys.
fn goto(app: &mut crate::app::App, clock: &Arc<fakes::clock::FakeClock>, at: usize) {
    for _ in 0..64 {
        let selected = app
            .session_view_screen(80)
            .expect("the view is open")
            .list
            .selected();
        if selected == at {
            return;
        }
        let key = if selected < at {
            crate::keys::Key::Down
        } else {
            crate::keys::Key::Up
        };
        app.on_key(key, clock.now());
    }
    panic!("never reached row {at}");
}

/// Sends the rewind from the Rewind row, returning the command lines.
fn send_rewind(app: &mut crate::app::App, clock: &Arc<fakes::clock::FakeClock>) -> Vec<Value> {
    let at = app
        .session_view_screen(80)
        .expect("the view is open")
        .rows
        .len()
        - 1;
    goto(app, clock, at);
    sent(app.on_key(crate::keys::Key::Enter, clock.now()))
}

fn finish_rewind_attach(
    app: &mut crate::app::App,
    new: &str,
    commands: Vec<String>,
    parent: &str,
    point: u64,
    ancestors: Vec<Vec<Envelope>>,
) -> Value {
    use std::collections::VecDeque;

    let child_started = rewound_started(parent, point);
    let mut pending = VecDeque::from(commands);
    for _ in 0..8 {
        let Some(line) = pending.pop_front() else {
            break;
        };
        let command: Value = serde_json::from_str(&line).unwrap_or_default();
        let Some(id) = command["id"].as_str() else {
            continue;
        };
        let result = match command["command"].as_str() {
            Some("subscribe") => json!({}),
            Some("commands") => json!({"commands": []}),
            _ => continue,
        };
        let accepted = app.on_line(crate::link::Line::Session(crate::app::testkit::envelope(
            new,
            "command_accepted",
            json!({"command_id": id, "result": result}),
        )));
        pending.extend(accepted);
    }
    assert!(pending.is_empty(), "the standard open settled its commands");

    if app.tail_due().is_some() {
        assert!(
            app.tail_next().is_some(),
            "the opening starts its history read"
        );
        app.tail_lines(vec![history_line(
            new,
            "session_started",
            0,
            None,
            None,
            child_started.clone(),
        )]);
        let mut ancestors = VecDeque::from(ancestors);
        while app.tail_next().is_some() {
            app.tail_lines(
                ancestors
                    .pop_front()
                    .expect("the history chain has a parent"),
            );
        }
        assert!(ancestors.is_empty(), "the history chain reaches its root");
        assert!(app.tail_next().is_none(), "the history chain is complete");
        app.install_tail();
        if let Some(line) = app.take_raise() {
            let raise: Value = serde_json::from_str(&line).unwrap_or_default();
            app.on_line(crate::link::Line::Session(crate::app::testkit::envelope(
                new,
                "command_accepted",
                json!({"command_id": raise["id"]}),
            )));
        }
    }
    child_started
}

fn rendered_screen(app: &crate::app::App) -> String {
    crate::app::testkit::rendered_rows(app)
        .into_iter()
        .map(|row| row.trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Refuses the sent rewind with `code`, returning the view's rows.
fn refuse(app: &mut crate::app::App, id: &Value, code: &str) {
    app.on_line(session_line(
        "command_rejected",
        json!({"command_id": id, "code": code, "message": format!("{code} happened")}),
    ));
}

/// One turn holding a writing call, a shell call, and a step's text.
fn calls_segment() -> Vec<Envelope> {
    vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_requested",
            3,
            Some("t_1"),
            Some("a_w"),
            json!({"name": "write", "arguments": {"path": "/w/a.rs"}}),
        ),
        history_line(
            SESSION,
            "tool_call_started",
            4,
            Some("t_1"),
            Some("a_w"),
            json!({"effects": ["writes"], "paths": ["/w/a.rs"], "reversible": true}),
        ),
        history_line(
            SESSION,
            "tool_call_completed",
            5,
            Some("t_1"),
            Some("a_w"),
            json!({"status": "completed", "content": []}),
        ),
        history_line(
            SESSION,
            "tool_call_requested",
            6,
            Some("t_1"),
            Some("a_s"),
            json!({"name": "shell", "arguments": {"command": "make"}}),
        ),
        history_line(
            SESSION,
            "tool_call_started",
            7,
            Some("t_1"),
            Some("a_s"),
            json!({"effects": ["executes"], "reversible": false}),
        ),
        history_line(
            SESSION,
            "tool_call_completed",
            8,
            Some("t_1"),
            Some("a_s"),
            json!({"status": "completed", "content": []}),
        ),
        history_line(
            SESSION,
            "text_completed",
            9,
            Some("t_1"),
            Some("a_m"),
            json!({"text": "did things"}),
        ),
        history_line(SESSION, "step_started", 10, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            11,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
    ]
}

/// Folds one running job and one running delegate, neither completed.
fn run_jobs(app: &mut crate::app::App) {
    app.on_line(session_line(
        "job_started",
        json!({"job_id": "j_1", "description": "task one", "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        "job_started",
        json!({"job_id": "j_2", "description": "delegate work", "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        "delegate_started",
        json!({"job_id": "j_2", "delegate_session_id": "s_cccccccccccccccc",
            "harness": "fiber", "model": "test/model", "workspace": "/w"}),
    ));
}

/// The view's detail lines under the rows.
fn below(app: &crate::app::App) -> Vec<String> {
    app.session_view_screen(80).expect("the view is open").below
}

#[test]
fn rewind_lists_detached_jobs_separately_from_jobs_that_stop() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    app.on_line(session_line(
        "job_started",
        json!({"job_id": "j_job", "description": "build docs", "output_path": "/tmp/out",
            "kind": "job"}),
    ));
    app.on_line(session_line(
        "job_started",
        json!({"job_id": "j_legacy", "description": "inspect tests", "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        "job_started",
        json!({"job_id": "j_detached", "description": "sleep 300", "output_path": "/tmp/out",
            "kind": "detached"}),
    ));

    let history = open(&mut app, &clock);
    let _ = accept(&mut app, &history[0]["id"], segment_a());
    let frame = app
        .session_view_screen(80)
        .expect("the rewind view is open");

    // `/rewind` lists only jobs it stops and labels detached job starts that
    // it does not stop (`docs/tui.md`, "Rewind").
    assert!(
        frame
            .below
            .iter()
            .any(|line| line == "Jobs that stop: build docs, inspect tests"),
        "{}",
        frame.below.join("\n")
    );
    assert!(
        frame
            .below
            .iter()
            .any(|line| line == "Not stopped by rewind (detached): sleep 300"),
        "{}",
        frame.below.join("\n")
    );
}

#[test]
fn a_rewind_start_note_omits_an_empty_stopped_jobs_segment() {
    let mut app = attached();
    let mut started = rewound_started(OTHER, 3);
    started["rewind"]["note"] = json!("None of it is undone.");
    app.on_line(session_line("session_started", started));
    let lines: Vec<String> = app.lines().iter().map(ToString::to_string).collect();

    assert!(
        lines
            .iter()
            .any(|line| line.contains(&format!("⟲ {SESSION} · nothing restored"))),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains("jobs stopped:")),
        "{lines:?}"
    );
}

#[test]
fn enter_opens_the_selected_turn_into_its_boundaries() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    // Enter opens the selected turn: its step boundaries draw under it.
    app.on_key(crate::keys::Key::Enter, clock.now());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        rows(&app),
        [
            "before: first",
            "before: second",
            "  start of turn",
            "  after input",
            "  end of log",
            CHECK,
            ACTION,
        ]
    );
    // Enter again closes it back to the turn rows, sending nothing:
    // the turn row opens, it never sends.
    assert_eq!(
        app.on_key(crate::keys::Key::Enter, clock.now()),
        Effect::None
    );
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        rows(&app),
        ["before: first", "before: second", CHECK, ACTION]
    );
    // Space on a boundary chooses and sends that point.
    app.on_key(crate::keys::Key::Enter, clock.now());
    goto(&mut app, &clock, 3);
    let out = sent(app.on_key(crate::keys::Key::Char(' '), clock.now()));
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out.len(), 1);
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out[0]["command"], "rewind");
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out[0]["session_id"], SESSION);
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out[0]["args"], json!({"seq": 4, "summarise": false}));
}

/// Space follows Enter on a turn, choosing its first boundary
/// (`docs/tui.md`, "Rewind").
#[test]
fn space_on_a_turn_keeps_its_point_when_focus_moves_to_rewind() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert!(accept(&mut app, &asked["id"], segment_b()).is_empty());

    let first = rows(&app)
        .iter()
        .position(|row| row == "before: first")
        .expect("the first turn is listed");
    goto(&mut app, &clock, first);
    app.on_key(crate::keys::Key::Char(' '), clock.now());
    assert!(rows(&app).iter().any(|row| row == "  start of turn"));

    let out = send_rewind(&mut app, &clock);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["args"], json!({"seq": 0, "summarise": false}));
}

#[test]
fn the_send_names_an_ancestor_holding_session() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    accept(&mut app, &asked["id"], segment_b());
    // The default point is the latest turn's start on the attached
    // session: open the ancestor's turn and send from its start
    // Enter on the boundary sends the chosen point immediately. Focus
    // could also move to the Rewind row without changing that point.
    goto(&mut app, &clock, 0);
    app.on_key(crate::keys::Key::Enter, clock.now());
    goto(&mut app, &clock, 1);
    let out = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out.len(), 1);
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out[0]["command"], "rewind");
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out[0]["session_id"], SESSION);
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(
        out[0]["args"],
        json!({"from_session_id": OTHER, "seq": 0, "summarise": false})
    );
}

/// Moving focus across step boundaries does not move the detail point.
#[test]
fn moving_focus_across_boundaries_keeps_details_at_the_chosen_point() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], calls_segment());
    app.on_key(crate::keys::Key::Enter, clock.now());
    let detail = below(&app);
    // The detail names files, calls, no-undo and stopping jobs (`docs/tui.md`, "Rewind").
    assert_eq!(
        detail,
        [
            "Files written since the point: /w/a.rs",
            "Calls that may have changed files: shell",
            "None of it is undone.",
            "Jobs that stop: none",
        ]
    );
    goto(&mut app, &clock, 4);
    assert_eq!(rows(&app)[4], "  end of log");
    assert_eq!(below(&app), detail);
    goto(&mut app, &clock, 1);
    assert_eq!(rows(&app)[1], "  start of turn");
    assert_eq!(below(&app), detail);
}

/// A cursor point at the end boundary still details nothing past every call.
#[test]
fn a_cursor_point_past_every_call_details_nothing() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], calls_segment());
    app.on_key(crate::keys::Key::Enter, clock.now());

    let (session, seq) = app
        .rewind
        .turn_bounds(0)
        .last()
        .cloned()
        .expect("the turn has an end boundary");
    app.rewind
        .cursor
        .choose_point(Some((SessionId(session), seq)));

    assert_eq!(
        below(&app),
        [
            "Files written since the point: none",
            "Calls that may have changed files: none",
            "None of it is undone.",
            "Jobs that stop: none",
        ]
    );
}

#[test]
fn the_detail_names_files_calls_jobs_and_no_restore() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    run_jobs(&mut app);
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], calls_segment());
    // The default point is the turn's start: everything after it lists.
    app.on_key(crate::keys::Key::Enter, clock.now());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        rows(&app),
        [
            "before: first",
            "  start of turn",
            "  after input",
            "  after step 1 · did things",
            "  end of log",
            CHECK,
            ACTION,
        ]
    );
    // The detail names files, calls, no-undo and stopping jobs (`docs/tui.md`, "Rewind").
    assert_eq!(
        below(&app),
        [
            "Files written since the point: /w/a.rs",
            "Calls that may have changed files: shell",
            "None of it is undone.",
            "Jobs that stop: task one, delegate work",
        ]
    );
    // The detail stays at the chosen start point when focus moves past
    // the calls; the delegate still lists with no marker of its own.
    goto(&mut app, &clock, 4);
    // The detail names files, calls, no-undo and stopping jobs (`docs/tui.md`, "Rewind").
    assert_eq!(
        below(&app),
        [
            "Files written since the point: /w/a.rs",
            "Calls that may have changed files: shell",
            "None of it is undone.",
            "Jobs that stop: task one, delegate work",
        ]
    );
}

#[test]
fn the_final_steps_summary_shows_at_the_end_of_log() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    // One turn whose only step says something: the step's text has no
    // later step to close it, so it rides on the end boundary
    // (`docs/tui.md`, "Rewind": every step boundary shows its summary).
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "text_completed",
            3,
            Some("t_1"),
            Some("a_m"),
            json!({"text": "final words"}),
        ),
        history_line(
            SESSION,
            "turn_completed",
            4,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    app.on_key(crate::keys::Key::Enter, clock.now());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        rows(&app),
        [
            "before: first",
            "  start of turn",
            "  after input",
            "  end of log · final words",
            CHECK,
            ACTION,
        ]
    );
}

#[test]
fn space_on_the_end_of_log_checkbox_is_inert() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    assert!(rows(&app).contains(&CHECK.to_owned()));
    let before = shot(&app);
    // The selected turn opens into its boundaries, as Enter does.
    assert_eq!(
        app.on_key(crate::keys::Key::Char(' '), clock.now()),
        Effect::None
    );
    assert_ne!(shot(&app), before);
    assert!(rows(&app).iter().any(|row| row.contains("start of turn")));
    assert!(rows(&app).contains(&CHECK.to_owned()));
    assert!(!rows(&app).contains(&CHECKED.to_owned()));

    // The end boundary is attached-session EOF. Focus movement keeps the
    // chosen point fixed, so set it explicitly before checking the summary
    // control (`docs/tui.md`, "Rewind").
    let end = app
        .rewind
        .turn_bounds(1)
        .last()
        .cloned()
        .expect("the latest turn has an end-of-log boundary");
    assert!(rows(&app).iter().any(|row| row.contains("end of log")));
    app.rewind
        .cursor
        .choose_point(Some((SessionId(end.0.clone()), end.1)));
    assert_eq!(
        app.rewind
            .cursor
            .point()
            .map(|(session, seq)| (session.0, seq)),
        Some(end)
    );

    // The selected point is the attached log's end, so its disabled
    // checkbox does not toggle with Space.
    let check = app.rewind.row_count() - 2;
    goto(&mut app, &clock, check);
    app.on_key(crate::keys::Key::Char(' '), clock.now());
    assert!(rows(&app).contains(&CHECK.to_owned()));
    assert!(!rows(&app).contains(&CHECKED.to_owned()));
}

#[test]
fn selecting_the_attached_end_of_log_clears_summary() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());

    let latest_turn = rendered_row(&app, "before: second");
    goto(&mut app, &clock, latest_turn);
    app.on_key(crate::keys::Key::Char(' '), clock.now());
    let checkbox = rendered_row(&app, "Summarise the path after the point");
    goto(&mut app, &clock, checkbox);
    app.on_key(crate::keys::Key::Enter, clock.now());
    assert!(app.rewind.send.summarise(), "the checkbox starts enabled");
    assert!(rows(&app).contains(&CHECKED.to_owned()));

    let end_row = rendered_row(&app, "end of log");
    let end = app
        .rewind
        .turn_bounds(1)
        .last()
        .cloned()
        .expect("the latest turn has an end-of-log boundary");
    assert_eq!(
        app.rewind.fold.bound_kind(&SessionId(end.0.clone()), end.1),
        Some(super::fold::BoundKind::AtEnd)
    );
    assert_eq!(app.rewind.enter(end_row), super::EnterAction::Send);
    assert_eq!(
        app.rewind
            .cursor
            .point()
            .map(|(session, seq)| (session.0, seq)),
        Some(end.clone())
    );
    assert!(app.rewind.send.summarise());

    // Moving focus follows the normal selection path after the end point
    // is chosen, which must clear the now-disabled summary option.
    goto(&mut app, &clock, end_row);
    assert!(!app.rewind.send.summarise());
    assert!(rows(&app).contains(&CHECK.to_owned()));
    assert!(!rows(&app).contains(&CHECKED.to_owned()));
}

#[test]
fn each_refusal_replaces_the_rewind_button() {
    for code in [
        "busy",
        "not_step_boundary",
        "delegate_session",
        "invalid_arguments",
        "session_held",
    ] {
        let clock = fakes::clock::FakeClock::new();
        let mut app = attached();
        let lines = open(&mut app, &clock);
        accept(&mut app, &lines[0]["id"], segment_a());
        let out = send_rewind(&mut app, &clock);
        // The point names the holding session and seq (`docs/tui.md`, "Rewind").
        assert_eq!(out.len(), 1);
        // The point names the holding session and seq (`docs/tui.md`, "Rewind").
        assert_eq!(out[0]["command"], "rewind");
        refuse(&mut app, &out[0]["id"], code);
        // The refusal's text stands in place of the button, the view
        // stays open, and the error row sends nothing more.
        let grown = rows(&app);
        let want = format!("{code} happened");
        assert_eq!(grown.last(), Some(&want));
        assert!(app.session_view_screen(80).is_some());
        let again = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
        assert!(again.is_empty());
    }
}

#[test]
fn esc_closes_only_when_no_send_is_pending() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out.len(), 1);
    // Esc while the rewind is pending is ignored: the view stays open.
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    assert!(app.session_view_screen(80).is_some());
    // Once the refusal settles the send, Esc closes the view.
    refuse(&mut app, &out[0]["id"], "busy");
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    assert!(app.session_view_screen(80).is_none());
}

#[test]
fn one_rewind_at_a_time() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out.len(), 1);
    // A second Enter on the sending row sends nothing more.
    let again = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    assert!(again.is_empty());
}

#[test]
fn rewind_is_disabled_with_no_turns() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    open(&mut app, &clock);
    let frame = app.session_view_screen(80).expect("the view is open");
    let action = frame.rows.last().expect("the Rewind row");
    assert_eq!(action[0].0, "Rewind");
    assert_eq!(action[0].2, crate::swapped::Ink::Muted);
    // Enter on the disabled row sends nothing.
    goto(&mut app, &clock, frame.rows.len() - 1);
    let lines = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    assert!(lines.is_empty());
}

#[test]
fn clicking_a_turn_opens_it_while_control_cells_keep_their_actions() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let ready = accept(&mut app, &asked["id"], segment_b());
    assert!(
        ready.is_empty(),
        "the history walk is complete before clicking"
    );
    // The first turn follows the older ancestor row.
    // A click on a row does what Enter does on it (`docs/tui.md`, "Swapped views").
    app.session_view_click(crate::swapped::Spot::Row(1));
    let frame = app.session_view_screen(80).expect("the view is open");
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 1);
    assert!(rows(&app).iter().any(|row| row.contains("start of turn")));
    // The checkbox's explicit cell remains a direct toggle control.
    let at = app.rewind.row_count() - 2;
    app.session_view_click(crate::swapped::Spot::Cell(at, 0));
    assert!(rows(&app).contains(&CHECKED.to_owned()));
    // The footer's Esc action closes the view through app routing.
    app.on_click(crate::mouse::TargetId::View(crate::swapped::Spot::Esc));
    assert!(app.session_view_screen(80).is_none());
}

#[test]
fn clicking_a_boundary_sends_from_the_clicked_point() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    accept(&mut app, &asked["id"], segment_b());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        rows(&app),
        [
            "before: older",
            "before: first",
            "before: second",
            CHECK,
            ACTION
        ]
    );
    // Open the ancestor turn and click its second boundary: the point
    // becomes the ancestor's session at that boundary's seq.
    goto(&mut app, &clock, 0);
    app.on_key(crate::keys::Key::Enter, clock.now());
    let bounds = app.rewind.turn_bounds(0);
    let wanted = bounds.get(1).cloned().expect("a second boundary");
    let out = sent(app.session_view_click(crate::swapped::Spot::Row(2)));
    let frame = app
        .session_view_screen(80)
        .expect("the view stays open while sending");
    assert_eq!(frame.list.selected(), 2);
    // Clicking the boundary itself runs its Enter action immediately.
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["command"], "rewind");
    assert_eq!(out[0]["session_id"], SESSION);
    assert_eq!(
        out[0]["args"],
        json!({"from_session_id": wanted.0, "seq": wanted.1, "summarise": false})
    );
}

#[test]
fn repeated_empty_prompt_turns_remain_unlabeled() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let empty_message = json!({"input": [{"type": "message", "source": "driver",
        "content": [{"type": "text", "text": ""}]}]});
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            empty_message.clone(),
        ),
        history_line(
            SESSION,
            "turn_completed",
            2,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(SESSION, "turn_started", 3, Some("t_2"), None, empty_message),
        history_line(
            SESSION,
            "turn_completed",
            4,
            Some("t_2"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    accept(&mut app, &lines[0]["id"], held);
    let labels = rows(&app);
    assert_eq!(
        labels
            .iter()
            .filter(|row| row.contains("before: message"))
            .count(),
        2
    );
    assert!(
        labels
            .iter()
            .all(|row| !row.contains("(1)") && !row.contains("(2)")),
        "{labels:?}"
    );
}

#[test]
fn promptless_job_turn_and_repeated_prompts_have_distinct_labels() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let text = "same prompt";
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input(text),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            3,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "job_completed",
            4,
            None,
            None,
            json!({"job_id": "j_1", "status": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            5,
            Some("t_2"),
            None,
            json!({"input": [{"type": "jobs", "job_ids": ["j_1"]}]}),
        ),
        history_line(SESSION, "step_started", 6, Some("t_2"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            7,
            Some("t_2"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            8,
            Some("t_3"),
            None,
            message_input(text),
        ),
        history_line(SESSION, "step_started", 9, Some("t_3"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            10,
            Some("t_3"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    accept(&mut app, &lines[0]["id"], held);
    let labels = rows(&app);
    assert_eq!(labels.iter().filter(|row| row.contains(text)).count(), 2);
    assert!(
        labels.iter().any(|row| row.contains("1 job finished")),
        "{labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|row| row.contains("same prompt") && row.contains("1")),
        "{labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|row| row.contains("same prompt") && row.contains("2")),
        "{labels:?}"
    );
}

#[test]
fn the_opened_view_snapshot() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    run_jobs(&mut app);
    let lines = open(&mut app, &clock);
    let mut held = calls_segment();
    held.extend([
        history_line(
            SESSION,
            "job_completed",
            12,
            None,
            None,
            json!({"job_id": "j_done", "status": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            13,
            Some("t_2"),
            None,
            json!({"input": [{"type": "jobs", "job_ids": ["j_done"]}]}),
        ),
        history_line(SESSION, "step_started", 14, Some("t_2"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            15,
            Some("t_2"),
            None,
            json!({"outcome": "completed"}),
        ),
    ]);
    accept(&mut app, &lines[0]["id"], held);
    goto(&mut app, &clock, 0);
    app.on_key(crate::keys::Key::Enter, clock.now());
    let frame = app.session_view_screen(80).expect("the view is open");
    assert!(frame.list.has_surface_selection());
    assert_eq!(frame.list.selected(), 0);
    let checkbox = frame
        .rows
        .iter()
        .flat_map(|row| row.iter())
        .find(|(text, _, _)| text == "[ ]")
        .expect("summary checkbox control");
    assert_eq!(checkbox.1, Some(crate::swapped::Spot::Cell(5, 0)));
    assert_eq!(
        checkbox.2,
        crate::swapped::Ink::Bold(crate::theme::Role::Accent)
    );
    let action = frame
        .rows
        .iter()
        .flat_map(|row| row.iter())
        .find(|(text, _, _)| text == "Rewind")
        .expect("Rewind button control");
    assert_eq!(action.1, Some(crate::swapped::Spot::Cell(6, 1)));
    assert_eq!(
        action.2,
        crate::swapped::Ink::Bold(crate::theme::Role::Accent)
    );
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · Enter open/send · Space follows Enter · Esc close"
    );
    assert!(rows(&app).iter().any(|row| row.contains("before: first")));
    assert!(rows(&app).iter().any(|row| row.contains("after input")));
    assert!(
        rows(&app)
            .iter()
            .any(|row| row.contains("after step 1 · did things"))
    );
    assert!(rows(&app).iter().any(|row| row.contains("1 job finished")));
    assert_eq!(
        below(&app),
        [
            "Files written since the point: /w/a.rs",
            "Calls that may have changed files: shell",
            "None of it is undone.",
            "Jobs that stop: task one, delegate work",
        ]
    );
    insta::assert_snapshot!("rewind_opened_80x24", shot(&app));
}

#[test]
fn the_refused_view_snapshot() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    refuse(&mut app, &out[0]["id"], "session_held");
    insta::assert_snapshot!("rewind_refused_80x24", shot(&app));
}

#[test]
fn the_send_line_names_the_point_exactly() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out.len(), 1);
    let id = out[0]["id"].clone();
    // The whole line on the wire: the attached session, the point's
    // seq, and no holding session of its own.
    assert_eq!(
        out[0],
        json!({
            "id": id,
            "command": "rewind",
            "session_id": SESSION,
            "args": {"seq": 3, "summarise": false},
        })
    );
}

#[test]
fn rewind_with_summary_keeps_transferred_level_and_avoids_repeated_summary_subscribe() {
    use contract::commands::SubscribeLevel;

    const ALREADY: &str = "This connection is already subscribed at this level.";

    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let old = SessionId(SESSION.to_owned());
    let old_subscribe = app.subscribe(&old, SubscribeLevel::Summary);
    let old_subscribe: Value = serde_json::from_str(&old_subscribe).unwrap_or_default();
    assert_eq!(old_subscribe["command"], "subscribe");
    assert_eq!(old_subscribe["args"]["level"], "summary");
    assert!(
        app.on_line(session_line(
            "command_accepted",
            json!({"command_id": old_subscribe["id"]}),
        ))
        .is_empty()
    );
    assert!(
        !app.subscribe_pending(&old),
        "the hub accepted the old level"
    );
    assert_eq!(app.subscribed_level(&old), Some(SubscribeLevel::Summary));

    let history = open(&mut app, &clock);
    let next = accept(&mut app, &history[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert!(accept(&mut app, &asked["id"], segment_b()).is_empty());
    let checkbox = app.rewind.row_count() - 2;
    goto(&mut app, &clock, checkbox);
    app.on_key(crate::keys::Key::Char(' '), clock.now());
    assert!(rows(&app).contains(&CHECKED.to_owned()));

    let rewind = send_rewind(&mut app, &clock);
    assert_eq!(rewind[0]["command"], "rewind");
    assert_eq!(rewind[0]["args"]["summarise"], true);

    // `hub::rewind::follow` transfers the accepted subscription before it
    // forwards the rewind acknowledgement. The TUI sees no transfer event,
    // so keep the old accepted level until folding that acknowledgement.
    assert_eq!(
        app.subscribed_level(&old),
        Some(SubscribeLevel::Summary),
        "the old accepted level supplied to the transfer is summary"
    );

    // The rewind acknowledgement now opens the child with the transferred level.
    let child_open = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": rewind[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    let child_open: Vec<Value> = child_open
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(
        child_open.len(),
        1,
        "the child open starts with one request"
    );
    let first = &child_open[0];
    assert_eq!(first["command"], "commands");
    app.on_line(crate::link::Line::Session(crate::app::testkit::envelope(
        NEW,
        "command_accepted",
        json!({
            "command_id": first["id"],
            "result": {"commands": []},
        }),
    )));

    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(NEW),
        "the accepted rewind stays on the child when its open completes"
    );

    let summary = "The path through the earlier work was summarized.";
    let point = 3;
    assert_eq!(rewind[0]["args"]["seq"], json!(point));
    let mut child_started = rewound_started(SESSION, point);
    child_started["rewind"]["summary"] = json!(summary);
    assert_eq!(child_started["rewind"]["summary"], summary);
    assert!(
        app.tail_due().is_some(),
        "commands start the child history read"
    );
    assert!(
        app.tail_next().is_some(),
        "the open reads the child history"
    );
    let child_history = vec![history_line(
        NEW,
        "session_started",
        0,
        None,
        None,
        child_started,
    )];
    assert_eq!(
        child_history.len(),
        1,
        "the child begins with no turn_started line"
    );
    assert!(
        child_history
            .iter()
            .all(|line| { line.kind != EventKind::from_name("turn_started") })
    );
    app.tail_lines(child_history);

    let mut ancestors =
        std::collections::VecDeque::from([segment_a().into_iter().take(4).collect(), segment_b()]);
    while app.tail_next().is_some() {
        app.tail_lines(
            ancestors
                .pop_front()
                .expect("the child history follows its parent chain"),
        );
    }
    assert!(ancestors.is_empty(), "the parent history reaches its root");
    app.install_tail();

    let raise = app
        .take_raise()
        .expect("history installs before the full raise");
    let raise: Value = serde_json::from_str(&raise).unwrap_or_default();
    assert_eq!(raise["command"], "subscribe");
    assert_eq!(raise["session_id"], NEW);
    assert_eq!(raise["args"]["level"], "full");
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": raise["id"]}),
    ));
    assert_eq!(
        app.subscribed_level(&SessionId(NEW.to_owned())),
        Some(SubscribeLevel::Full)
    );

    let screen = rendered_screen(&app);
    assert!(
        screen.contains("first"),
        "the continued history is rendered:\n{screen}"
    );
    assert!(
        screen.contains(&format!("⟲ {NEW}")),
        "the child remains visible:\n{screen}"
    );
    assert!(
        !screen.contains(ALREADY),
        "the internal refusal is not shown:\n{screen}"
    );
}

#[test]
fn rewind_with_inherited_full_still_downgrades_to_summary_before_raising() {
    use contract::commands::SubscribeLevel;

    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let old = SessionId(SESSION.to_owned());
    let full = app.subscribe(&old, SubscribeLevel::Full);
    let full: Value = serde_json::from_str(&full).unwrap_or_default();
    assert_eq!(full["args"]["level"], "full");
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": full["id"]}),
    ));
    assert!(!app.subscribe_pending(&old));
    assert_eq!(app.subscribed_level(&old), Some(SubscribeLevel::Full));

    let history = open(&mut app, &clock);
    let next = accept(&mut app, &history[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert!(accept(&mut app, &asked["id"], segment_b()).is_empty());
    let rewind = send_rewind(&mut app, &clock);
    let point = rewind[0]["args"]["seq"].as_u64().unwrap_or_default();
    let child_open = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": rewind[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    let child_open: Vec<Value> = child_open
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(child_open.len(), 1);
    assert_eq!(child_open[0]["command"], "subscribe");
    assert_eq!(child_open[0]["args"]["level"], "summary");

    let commands = app.on_line(crate::link::Line::Session(crate::app::testkit::envelope(
        NEW,
        "command_accepted",
        json!({"command_id": child_open[0]["id"]}),
    )));
    let commands: Vec<Value> = commands
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(commands[0]["command"], "commands");
    finish_rewind_attach(
        &mut app,
        NEW,
        commands.iter().map(Value::to_string).collect(),
        SESSION,
        point,
        vec![segment_a().into_iter().take(4).collect(), segment_b()],
    );
    assert_eq!(
        app.subscribed_level(&SessionId(NEW.to_owned())),
        Some(SubscribeLevel::Full)
    );
}

#[test]
fn rewind_does_not_inherit_a_pending_summary_subscription() {
    use contract::commands::SubscribeLevel;

    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let old = SessionId(SESSION.to_owned());
    let pending = app.subscribe(&old, SubscribeLevel::Summary);
    let pending: Value = serde_json::from_str(&pending).unwrap_or_default();
    assert_eq!(pending["args"]["level"], "summary");
    assert!(app.subscribe_pending(&old));

    let history = open(&mut app, &clock);
    let next = accept(&mut app, &history[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert!(accept(&mut app, &asked["id"], segment_b()).is_empty());
    let rewind = send_rewind(&mut app, &clock);
    let child_open = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": rewind[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    let child_open: Vec<Value> = child_open
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(child_open.len(), 1);
    assert_eq!(child_open[0]["command"], "subscribe");
    assert_eq!(child_open[0]["args"]["level"], "summary");
}

#[test]
fn accepted_rewind_attaches_subscribes_and_closes_the_view() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    for line in segment_a() {
        app.on_line(crate::link::Line::Session(line));
    }
    assert_ne!(app.panel_state().turns(), 0);
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    let answered = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": out[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    let answered: Vec<Value> = answered
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    // The ordinary open starts with a summary subscribe; its acceptance
    // releases the commands request before the tail read and full raise.
    assert_eq!(answered.len(), 1);
    let subscribe = &answered[0];
    assert_eq!(subscribe["command"], "subscribe");
    assert_eq!(subscribe["session_id"], NEW);
    assert_eq!(subscribe["args"], json!({"level": "summary"}));
    let commands: Vec<Value> = app
        .on_line(crate::link::Line::Session(crate::app::testkit::envelope(
            NEW,
            "command_accepted",
            json!({"command_id": subscribe["id"]}),
        )))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["command"], "commands");
    assert_eq!(commands[0]["session_id"], NEW);
    // The terminal attaches to the new session; the view closes.
    assert_eq!(app.session().map(|session| session.0.as_str()), Some(NEW));
    assert!(app.session_view_screen(80).is_none());
    // The turns the new session inherited are not ones it started, before
    // or after its history loads.
    assert_eq!(app.panel_state().turns(), 0);
    let point = out[0]["args"]["seq"].as_u64().unwrap_or_default();
    finish_rewind_attach(
        &mut app,
        NEW,
        commands.iter().map(Value::to_string).collect(),
        SESSION,
        point,
        vec![segment_a().into_iter().take(4).collect(), segment_b()],
    );
    assert_eq!(app.panel_state().turns(), 0);
    app.on_line(crate::link::Line::Session(history_line(
        NEW,
        "turn_started",
        1,
        Some("t_new"),
        None,
        message_input("next"),
    )));
    assert_eq!(app.panel_state().turns(), 1);
}

#[test]
fn accepted_rewind_replaces_the_rendered_conversation_at_the_fork_point() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    app.set_size(80, 24);
    for line in segment_a() {
        app.on_line(crate::link::Line::Session(line));
    }
    let opened = open(&mut app, &clock);
    let next = accept(&mut app, &opened[0]["id"], segment_a());
    let next: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    accept(&mut app, &next["id"], segment_b());
    let request = send_rewind(&mut app, &clock);
    let point = request[0]["args"]["seq"].as_u64().unwrap_or_default();
    app.on_line(crate::link::Line::Session(history_line(
        SESSION,
        "rewound",
        7,
        None,
        None,
        json!({"new_session_id": NEW, "seq": point,
            "from_session_id": null, "summary": null}),
    )));
    let accepted = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": request[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    finish_rewind_attach(
        &mut app,
        NEW,
        accepted,
        SESSION,
        point,
        vec![segment_a().into_iter().take(4).collect(), segment_b()],
    );

    let screen = rendered_screen(&app);
    assert!(
        screen.contains("first"),
        "the turn at the fork point is visible:\n{screen}"
    );
    assert!(
        !screen.contains("second"),
        "the exact extra row from the cut turn is absent:\n{screen}"
    );
    assert!(
        screen.contains(&format!("⟲ {NEW}")),
        "the rewind line is visible:\n{screen}"
    );
    assert_eq!(screen.matches('⟲').count(), 1, "one rewind has one marker");
    assert!(
        screen.contains(&format!(
            "⟲ {NEW} · nothing restored · jobs stopped: alpha task, beta task"
        )),
        "the child start note preserves the stopped-job text from the parent fold:\n{screen}"
    );
    insta::assert_snapshot!("rewind_cut_turns_at_fork_point", screen);
}

#[test]
fn two_consecutive_rewinds_keep_the_forked_history_and_both_markers() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    app.set_size(80, 48);
    for line in segment_a() {
        app.on_line(crate::link::Line::Session(line));
    }
    let opened = open(&mut app, &clock);
    let next = accept(&mut app, &opened[0]["id"], segment_a());
    let next: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    accept(&mut app, &next["id"], segment_b());
    let first = send_rewind(&mut app, &clock);
    let first_point = first[0]["args"]["seq"].as_u64().unwrap_or_default();
    app.on_line(crate::link::Line::Session(history_line(
        SESSION,
        "rewound",
        7,
        None,
        None,
        json!({"new_session_id": NEW, "seq": first_point,
            "from_session_id": null, "summary": null}),
    )));
    let accepted = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": first[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    finish_rewind_attach(
        &mut app,
        NEW,
        accepted,
        SESSION,
        first_point,
        vec![segment_a().into_iter().take(4).collect(), segment_b()],
    );

    let new_history = vec![
        history_line(
            NEW,
            "session_started",
            0,
            None,
            None,
            rewound_started(SESSION, first_point),
        ),
        history_line(
            NEW,
            "turn_started",
            1,
            Some("t_new_1"),
            None,
            message_input("continued"),
        ),
        history_line(NEW, "step_started", 2, Some("t_new_1"), None, json!({})),
        history_line(
            NEW,
            "turn_completed",
            3,
            Some("t_new_1"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            NEW,
            "turn_started",
            4,
            Some("t_new_2"),
            None,
            message_input("cut after second rewind"),
        ),
        history_line(NEW, "step_started", 5, Some("t_new_2"), None, json!({})),
        history_line(
            NEW,
            "turn_completed",
            6,
            Some("t_new_2"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    for line in new_history.iter().skip(1) {
        app.on_line(crate::link::Line::Session(line.clone()));
    }
    let opened = open(&mut app, &clock);
    let next = accept_in(&mut app, NEW, &opened[0]["id"], new_history.clone());
    let next: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let next = accept_in(
        &mut app,
        NEW,
        &next["id"],
        segment_a().into_iter().take(4).collect(),
    );
    let next: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    accept_in(&mut app, NEW, &next["id"], segment_b());
    let second = send_rewind(&mut app, &clock);
    let second_point = second[0]["args"]["seq"].as_u64().unwrap_or_default();
    assert_eq!(second_point, 3, "the continued turn is the fork point");
    app.on_line(crate::link::Line::Session(history_line(
        NEW,
        "rewound",
        7,
        None,
        None,
        json!({"new_session_id": NEWER, "seq": second_point,
            "from_session_id": null, "summary": null}),
    )));
    let accepted = app.on_line(crate::link::Line::Session(crate::app::testkit::envelope(
        NEW,
        "command_accepted",
        json!({"command_id": second[0]["id"], "result": {"new_session_id": NEWER}}),
    )));
    finish_rewind_attach(
        &mut app,
        NEWER,
        accepted,
        NEW,
        second_point,
        vec![
            new_history.into_iter().take(4).collect(),
            segment_a().into_iter().take(4).collect(),
            segment_b(),
        ],
    );

    let screen = rendered_screen(&app);
    assert!(
        screen.contains("first"),
        "the ancestor turn remains:\n{screen}"
    );
    assert!(
        screen.contains("continued"),
        "the turn at the second point remains:\n{screen}"
    );
    assert!(
        !screen.contains("cut after second rewind"),
        "the exact extra row after the second fork point is absent:\n{screen}"
    );
    assert!(
        screen.contains(&format!("⟲ {NEW}")),
        "the first rewind line remains:\n{screen}"
    );
    assert!(
        screen.contains(&format!("⟲ {NEWER}")),
        "the second rewind line appears:\n{screen}"
    );
    assert_eq!(
        screen.matches('⟲').count(),
        2,
        "two consecutive rewinds have two markers"
    );
    insta::assert_snapshot!("two_consecutive_rewinds_cut_turns", screen);
}

#[test]
fn an_accept_for_another_command_or_shape_keeps_waiting() {
    for accept_result in [
        // Another command's accept carrying a new session.
        (json!("c_other"), json!({"new_session_id": NEW})),
        // The sent rewind answered with another command's shape.
        (json!("c_send"), json!({"commands": []})),
    ] {
        let clock = fakes::clock::FakeClock::new();
        let mut app = attached();
        let lines = open(&mut app, &clock);
        accept(&mut app, &lines[0]["id"], segment_a());
        let out = send_rewind(&mut app, &clock);
        let id = if accept_result.0 == "c_send" {
            out[0]["id"].clone()
        } else {
            accept_result.0.clone()
        };
        let answered = app.on_line(session_line(
            "command_accepted",
            json!({"command_id": id, "result": accept_result.1}),
        ));
        assert!(answered.is_empty());
        // No attach, no close: the send still waits, so Esc is ignored.
        assert_eq!(
            app.session().map(|session| session.0.as_str()),
            Some(SESSION)
        );
        assert!(app.session_view_screen(80).is_some());
        assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
        assert!(app.session_view_screen(80).is_some());
    }
}

#[test]
fn a_hub_relayed_rejection_settles_with_the_start_code() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    // The failed new-session start arrives relayed by the hub.
    let answered = app.on_line(hub_refused(&out[0]["id"], "busy", "start failed"));
    assert!(answered.is_empty());
    // The start's code stands in place of the button, the terminal
    // never moves, and the settled send lets Esc close the view.
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app).last(), Some(&"start failed".to_owned()));
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    assert!(app.session_view_screen(80).is_some());
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    assert!(app.session_view_screen(80).is_none());
}

#[test]
fn a_hub_rejection_for_another_command_leaves_the_send_pending() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    app.on_line(hub_refused(&json!("c_other"), "busy", "start failed"));
    // The rejection names another command: the rows still show the
    // sending state, and Esc stays ignored while the rewind waits.
    let _ = out;
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app).last(), Some(&"Sending…".to_owned()));
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    assert!(app.session_view_screen(80).is_some());
}

#[test]
fn summary_failed_offers_retry_without_summary_and_cancel() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    let first = out[0]["id"].clone();
    refuse(&mut app, &out[0]["id"], "summary_failed");
    // The reason stands with its three choices under it.
    let grown = rows(&app);
    assert_eq!(
        grown[grown.len() - 4..],
        [
            "summary_failed happened".to_owned(),
            RETRY.to_owned(),
            WITHOUT.to_owned(),
            CANCEL.to_owned(),
        ]
    );
    // Retry sends a fresh rewind with the summary on, whatever the
    // checkbox says: it is off here.
    goto(&mut app, &clock, grown.len() - 3);
    let out = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out.len(), 1);
    assert_ne!(out[0]["id"], first);
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(
        out[0]["args"],
        json!({"seq": 3, "summarise": true}),
        "retry keeps the summary on"
    );
    // Esc stays ignored while the fresh rewind waits.
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    // Rewind without summary sends a fresh rewind with it off, even
    // with the checkbox on.
    refuse(&mut app, &out[0]["id"], "summary_failed");
    let grown = rows(&app);
    goto(&mut app, &clock, grown.len() - 5);
    app.on_key(crate::keys::Key::Char(' '), clock.now());
    assert!(rows(&app).contains(&CHECKED.to_owned()));
    let grown = rows(&app);
    goto(&mut app, &clock, grown.len() - 2);
    let out = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    // The point names the holding session and seq (`docs/tui.md`, "Rewind").
    assert_eq!(out.len(), 1);
    assert_eq!(
        out[0]["args"],
        json!({"seq": 3, "summarise": false}),
        "without summary turns it off"
    );
    // Cancel closes the error: the view stays open on its point with
    // the button back.
    refuse(&mut app, &out[0]["id"], "summary_failed");
    let grown = rows(&app);
    goto(&mut app, &clock, grown.len() - 1);
    assert_eq!(
        app.on_key(crate::keys::Key::Enter, clock.now()),
        Effect::None
    );
    let grown = rows(&app);
    assert_eq!(
        grown[grown.len() - 2..],
        [CHECKED.to_owned(), ACTION.to_owned()]
    );
    assert!(app.session_view_screen(80).is_some());
}

#[test]
fn stream_closed_while_pending_keeps_the_old_session_with_its_notice() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    let _ = out;
    let answered = app.on_line(hub_closed(SESSION));
    assert!(answered.is_empty());
    // The terminal keeps the old session, the notice stands, and the
    // send still waits: Esc stays ignored.
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    assert!(app.notices().iter().any(|line| matches!(line,
        crate::app::NoticeLine::Notice { code, .. } if *code == ErrorCode::StreamClosed)));
    assert!(app.session_view_screen(80).is_some());
    assert_eq!(app.on_key(crate::keys::Key::Esc, clock.now()), Effect::None);
    assert!(app.session_view_screen(80).is_some());
}

/// A step from another session never joins the folding turn: only the
/// turn's own steps fold (`docs/tui.md`, "Rewind").
#[test]
fn a_step_from_another_session_does_not_join_the_turn() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(OTHER, "step_started", 3, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            4,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    assert!(done.is_empty());
    // Only the session's own step folds: no after-step boundary.
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        app.rewind.turn_bounds(0),
        vec![
            (SESSION.to_owned(), 0),
            (SESSION.to_owned(), 1),
            (SESSION.to_owned(), 4),
        ]
    );
}

/// A non-`session_started` line at seq zero never continues the chain,
/// even when its payload names a parent (`docs/tui.md`, "Rewind").
#[test]
fn a_non_session_started_line_at_seq_zero_never_continues_the_chain() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held = vec![
        history_line(
            SESSION,
            "turn_started",
            0,
            Some("t_f"),
            None,
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": "first"}]}],
                "forked_from": {"session_id": OTHER, "seq": 3}}),
        ),
        history_line(SESSION, "step_started", 1, Some("t_f"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            2,
            Some("t_f"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    // The chain stops at the held segment: no parent page goes out.
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    let done = accept(&mut app, &lines[0]["id"], held);
    assert!(done.is_empty());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app), ["before: first", CHECK, ACTION]);
}

/// The default skips a newest turn that is a rewind's summary turn.
#[test]
fn the_default_skips_a_newest_summary_turn() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(
            SESSION,
            "turn_completed",
            2,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            3,
            Some("t_2"),
            None,
            summary_input(),
        ),
        history_line(SESSION, "step_started", 4, Some("t_2"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            5,
            Some("t_2"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    assert!(done.is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 0);
    let out = send_rewind(&mut app, &clock);
    assert_eq!(out[0]["args"], json!({"seq": 0, "summarise": false}));
}

/// The default skips a newest turn left with no boundaries: an
/// unanswered call before it drops every one of its bounds.
#[test]
fn the_default_skips_a_newest_turn_with_no_boundaries() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(
            SESSION,
            "tool_call_started",
            2,
            Some("t_1"),
            Some("a_u"),
            json!({"effects": ["writes"], "paths": ["/w/old.rs"], "reversible": true}),
        ),
        history_line(
            SESSION,
            "turn_completed",
            3,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            4,
            Some("t_2"),
            None,
            message_input("second"),
        ),
        history_line(SESSION, "step_started", 5, Some("t_2"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            6,
            Some("t_2"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    assert!(done.is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 0);
    let out = send_rewind(&mut app, &clock);
    assert_eq!(out[0]["args"], json!({"seq": 0, "summarise": false}));
}

/// The cursor stays on the checkbox while the next page folds: a kept
/// row is never re-anchored to the default.
#[test]
fn the_cursor_stays_on_the_checkbox_across_a_second_page() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    // The checkbox row keeps the cursor while the next page folds.
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    goto(&mut app, &clock, 2);
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], segment_b());
    assert!(done.is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 3);
}

/// The Rewind row keeps the cursor when an older page adds a row above it.
#[test]
fn the_action_row_stays_selected_across_a_second_page() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let action = app.rewind.row_count() - 1;
    goto(&mut app, &clock, action);

    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert!(accept(&mut app, &asked["id"], segment_b()).is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.selected(), action + 1);
    assert_eq!(rows(&app)[action + 1], ACTION);
}

/// A selected end boundary survives the next page on its own row: the
/// row's identity is its turn, its start, and its seq.
#[test]
fn a_selected_end_boundary_survives_the_next_page() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    // Back onto the first turn, open it, then sit on its end boundary:
    // the next turn's start shares the seq, and only the end row
    // matches.
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    goto(&mut app, &clock, 0);
    app.on_key(crate::keys::Key::Enter, clock.now());
    let at = 3;
    goto(&mut app, &clock, at);
    let out = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    assert_eq!(out[0]["args"], json!({"seq": 3, "summarise": false}));
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], segment_b());
    assert!(done.is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 4);
}

/// A boundary's session and seq both identify it across a fork seam,
/// where different sessions can reuse the same sequence number.
#[test]
fn a_selected_parent_boundary_keeps_its_session_when_the_root_reuses_its_seq() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let root_request = accept(&mut app, &asked["id"], segment_b_with_parent());
    assert_eq!(root_request.len(), 1);

    // Open B's turn and select its after-input boundary at seq 1. The
    // root and A also have a boundary at seq 1.
    let older = rows(&app)
        .iter()
        .position(|row| row == "before: older")
        .expect("B's turn is listed");
    goto(&mut app, &clock, older);
    app.on_key(crate::keys::Key::Enter, clock.now());
    goto(&mut app, &clock, older + 2);
    // The selected after-input boundary is explicitly chosen, so its
    // holding session remains part of the outgoing point at the fork seam.
    let out = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    assert_eq!(
        out[0]["args"],
        json!({"from_session_id": OTHER, "seq": 1, "summarise": false})
    );
    let asked: Value = serde_json::from_str(&root_request[0]).unwrap_or_default();
    let root = vec![
        history_line(ROOT, "session_started", 0, None, None, started(None)),
        history_line(
            ROOT,
            "turn_started",
            1,
            Some("t_root"),
            None,
            message_input("root"),
        ),
        history_line(ROOT, "step_started", 2, Some("t_root"), None, json!({})),
        history_line(
            ROOT,
            "turn_completed",
            3,
            Some("t_root"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    assert!(accept(&mut app, &asked["id"], root).is_empty());
    // The selected after-input boundary stays on B's row, not the root's
    // same-numbered boundary, after the older page is folded in.
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    let rows = rows(&app);
    let older = rows
        .iter()
        .position(|row| row == "before: older")
        .expect("B's turn is listed");
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.selected(), older + 2);
    assert_eq!(rows[older + 2], "  after input");
}

/// Reselecting a turn row survives the next page on that turn's row.
#[test]
fn reselecting_a_turn_row_survives_the_next_page() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    // Choose the first turn before paging, then keep it focused as the
    // older turn is inserted above it.
    goto(&mut app, &clock, 0);
    app.on_key(crate::keys::Key::Enter, clock.now());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], segment_b());
    assert!(done.is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.selected(), 1);
    let out = send_rewind(&mut app, &clock);
    assert_eq!(out[0]["args"], json!({"seq": 0, "summarise": false}));
}

/// Entering the second turn keeps the cursor on its row: the row's
/// identity is its session and start, not the session alone.
#[test]
fn entering_the_second_turn_keeps_the_cursor_on_its_row() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], segment_b());
    assert!(done.is_empty());
    // The default sits on the latest turn's row: the earlier turn shares
    // the session but not the start.
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 2);
    // Opening the second turn re-seats onto its row, not the earlier
    // turn's.
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    goto(&mut app, &clock, 2);
    app.on_key(crate::keys::Key::Enter, clock.now());
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 2);
}

/// A boundary click keeps that boundary selected while its send waits.
#[test]
fn clicking_a_boundary_keeps_its_row_selected() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], segment_b());
    assert!(done.is_empty());

    // Open the first turn, then click two of its visible boundaries as
    // a person can. The view should keep the clicked rows selected.
    goto(&mut app, &clock, 1);
    app.on_key(crate::keys::Key::Enter, clock.now());
    let at = 3;
    let out = sent(app.session_view_click(crate::swapped::Spot::Row(at)));
    // A click on a row does what Enter does on it (`docs/tui.md`, "Swapped views").
    assert_eq!(out.len(), 1, "a boundary click sends immediately");
    let frame = app.session_view_screen(80).expect("the send is pending");
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), at);
    assert_eq!(out[0]["command"], "rewind");
}

/// The retry choice survives the next page while the walk runs on: a
/// kept choice never falls back to the first row.
#[test]
fn the_retry_choice_survives_the_next_page() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    assert_eq!(out.len(), 1);
    refuse(&mut app, &out[0]["id"], "summary_failed");
    // The retry choice keeps the cursor while the held page folds.
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    goto(&mut app, &clock, 4);
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], segment_b());
    assert!(done.is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(frame.list.selected(), 5);
}

/// A boundary dropped by an older page resets the point to the
/// default: the stale anchor never lingers.
#[test]
fn a_dropped_boundary_resets_the_point_to_the_default() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held_s = vec![
        history_line(
            SESSION,
            "session_started",
            0,
            None,
            None,
            started(Some((OTHER, 10))),
        ),
        history_line(
            SESSION,
            "turn_started",
            8,
            Some("t_s"),
            None,
            message_input("s-second"),
        ),
        history_line(SESSION, "step_started", 9, Some("t_s"), None, json!({})),
        history_line(SESSION, "step_started", 11, Some("t_s"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            12,
            Some("t_s"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let next = accept(&mut app, &lines[0]["id"], held_s);
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert_eq!(asked["args"], json!({"session_id": OTHER, "to_seq": 10}),);
    let held_o_new = vec![
        history_line(
            OTHER,
            "turn_completed",
            7,
            Some("t_k"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            OTHER,
            "turn_started",
            8,
            Some("t_n"),
            None,
            message_input("t-new"),
        ),
        history_line(OTHER, "step_started", 9, Some("t_n"), None, json!({})),
        history_line(
            OTHER,
            "turn_completed",
            10,
            Some("t_n"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let next = accept(&mut app, &asked["id"], held_o_new);
    // The walk pages the older segment next.
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    let asked_o: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert_eq!(asked_o["args"], json!({"session_id": OTHER, "to_seq": 6}),);
    // Choose the newest turn before its boundary disappears from the
    // later page; the point must fall back to the surviving default.
    goto(&mut app, &clock, 0);
    app.on_key(crate::keys::Key::Enter, clock.now());
    goto(&mut app, &clock, 3);
    let held_o_old = vec![
        history_line(OTHER, "session_started", 0, None, None, started(None)),
        history_line(
            OTHER,
            "turn_started",
            1,
            Some("t_o"),
            None,
            message_input("o-old"),
        ),
        history_line(OTHER, "step_started", 2, Some("t_o"), None, json!({})),
        history_line(
            OTHER,
            "turn_completed",
            3,
            Some("t_o"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            OTHER,
            "turn_started",
            4,
            Some("t_k"),
            None,
            message_input("killer"),
        ),
        history_line(OTHER, "step_started", 5, Some("t_k"), None, json!({})),
        history_line(
            OTHER,
            "tool_call_started",
            6,
            Some("t_k"),
            Some("a_u"),
            json!({"effects": ["writes"], "paths": ["/w/old.rs"], "reversible": true}),
        ),
    ];
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], held_o_old);
    assert!(done.is_empty());
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.selected(), 3);
    let out = send_rewind(&mut app, &clock);
    assert_eq!(out[0]["args"], json!({"seq": 7, "summarise": false}));
}

/// A call completed after its boundary drops that boundary: only calls
/// answered at or below the point count.
#[test]
fn a_call_completed_after_its_boundary_drops_that_boundary() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("late"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_started",
            3,
            Some("t_1"),
            Some("a_1"),
            json!({"effects": ["writes"], "paths": ["/w/late.rs"], "reversible": true}),
        ),
        history_line(
            SESSION,
            "tool_call_started",
            4,
            Some("t_1"),
            Some("a_2"),
            json!({"effects": ["executes"], "reversible": false}),
        ),
        history_line(
            SESSION,
            "tool_call_completed",
            5,
            Some("t_1"),
            Some("a_2"),
            json!({"status": "completed", "content": []}),
        ),
        history_line(SESSION, "step_started", 6, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_completed",
            7,
            Some("t_1"),
            Some("a_1"),
            json!({"status": "completed", "content": []}),
        ),
        history_line(
            SESSION,
            "turn_completed",
            8,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    assert!(done.is_empty());
    // The first call answers only at seq 7, so the step boundary at
    // seq 5 is missing while the turn's end stands.
    // Step boundaries and the default point (`docs/tui.md`, "Rewind").
    assert_eq!(
        app.rewind.turn_bounds(0),
        vec![
            (SESSION.to_owned(), 0),
            (SESSION.to_owned(), 1),
            (SESSION.to_owned(), 8),
        ]
    );
}

/// The detail counts only calls after the chosen point: the first
/// turn's write stays out of the second turn's detail.
#[test]
fn the_detail_counts_only_calls_after_the_chosen_point() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let held = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("first"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_requested",
            3,
            Some("t_1"),
            Some("a_w"),
            json!({"name": "write", "arguments": {"path": "/w/a.rs"}}),
        ),
        history_line(
            SESSION,
            "tool_call_started",
            4,
            Some("t_1"),
            Some("a_w"),
            json!({"effects": ["writes"], "paths": ["/w/a.rs"], "reversible": true}),
        ),
        history_line(
            SESSION,
            "tool_call_completed",
            5,
            Some("t_1"),
            Some("a_w"),
            json!({"status": "completed", "content": []}),
        ),
        history_line(
            SESSION,
            "turn_completed",
            6,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            7,
            Some("t_2"),
            None,
            message_input("second"),
        ),
        history_line(SESSION, "step_started", 8, Some("t_2"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_requested",
            9,
            Some("t_2"),
            Some("a_s"),
            json!({"name": "shell", "arguments": {"command": "make"}}),
        ),
        history_line(
            SESSION,
            "tool_call_started",
            10,
            Some("t_2"),
            Some("a_s"),
            json!({"effects": ["executes"], "reversible": false}),
        ),
        history_line(
            SESSION,
            "tool_call_completed",
            11,
            Some("t_2"),
            Some("a_s"),
            json!({"status": "completed", "content": []}),
        ),
        history_line(
            SESSION,
            "turn_completed",
            12,
            Some("t_2"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let done = accept(&mut app, &lines[0]["id"], held);
    assert!(done.is_empty());
    // The default point is the second turn's start: only its shell
    // call lists, and nothing was written since.
    // The detail names files, calls, no-undo and stopping jobs (`docs/tui.md`, "Rewind").
    assert_eq!(
        below(&app),
        [
            "Files written since the point: none",
            "Calls that may have changed files: shell",
            "None of it is undone.",
            "Jobs that stop: none",
        ]
    );
}

/// The detail crosses from a selected ancestor point into the session
/// that forked from it, so it includes writes and calls after the seam.
#[test]
fn the_detail_includes_descendant_calls_after_an_ancestor_fork_point() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let child = vec![
        history_line(
            SESSION,
            "session_started",
            0,
            None,
            None,
            started(Some((OTHER, 3))),
        ),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_child"),
            None,
            message_input("child"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_child"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_requested",
            3,
            Some("t_child"),
            Some("a_w"),
            json!({"name": "write", "arguments": {"path": "/w/descendant.rs"}}),
        ),
        history_line(
            SESSION,
            "tool_call_started",
            4,
            Some("t_child"),
            Some("a_w"),
            json!({"effects": ["writes", "executes"], "paths": ["/w/descendant.rs"], "reversible": true}),
        ),
        history_line(
            SESSION,
            "tool_call_completed",
            5,
            Some("t_child"),
            Some("a_w"),
            json!({"status": "completed", "content": []}),
        ),
        history_line(
            SESSION,
            "turn_completed",
            6,
            Some("t_child"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    let next = accept(&mut app, &lines[0]["id"], child);
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let ancestor = vec![
        history_line(OTHER, "session_started", 0, None, None, started(None)),
        history_line(
            OTHER,
            "turn_started",
            1,
            Some("t_ancestor"),
            None,
            message_input("ancestor"),
        ),
        history_line(
            OTHER,
            "step_started",
            2,
            Some("t_ancestor"),
            None,
            json!({}),
        ),
        history_line(
            OTHER,
            "turn_completed",
            3,
            Some("t_ancestor"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    assert!(accept(&mut app, &asked["id"], ancestor).is_empty());

    let ancestor_row = rows(&app)
        .iter()
        .position(|row| row == "before: ancestor")
        .expect("the ancestor turn is listed");
    goto(&mut app, &clock, ancestor_row);
    app.on_key(crate::keys::Key::Enter, clock.now());
    // The final turn's end is not a step boundary when no turn or step
    // starts next, so choose the preceding after-input boundary instead.
    goto(&mut app, &clock, ancestor_row + 2);
    assert_eq!(rows(&app)[ancestor_row + 2], "  after input");
    assert_eq!(
        below(&app),
        [
            "Files written since the point: /w/descendant.rs",
            "Calls that may have changed files: write",
            "None of it is undone.",
            "Jobs that stop: none",
        ]
    );
}

/// Clicking the Rewind row sends from the chosen point.
#[test]
fn clicking_the_action_row_sends() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let ready = accept(&mut app, &asked["id"], segment_b());
    assert!(
        ready.is_empty(),
        "the history walk is complete before clicking"
    );
    let at = app.rewind.row_count() - 1;
    // The click lands on the Rewind row's own cell.
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    let out = sent(app.session_view_click(crate::swapped::Spot::Cell(at, 1)));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["command"], "rewind");
}

#[test]
fn clicking_the_action_row_runs_its_enter_action() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let ready = accept(&mut app, &asked["id"], segment_b());
    assert!(
        ready.is_empty(),
        "the history walk is complete before clicking"
    );
    let at = app.rewind.row_count() - 1;
    let before = shot(&app);
    let out = sent(app.session_view_click(crate::swapped::Spot::Row(at)));
    // A click on a row does what Enter does on it (`docs/tui.md`, "Swapped views").
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["command"], "rewind");
    assert_ne!(shot(&app), before);
}

/// Clicking the retry choice sends with the summary on.
#[test]
fn clicking_the_retry_choice_sends_with_summary() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    refuse(&mut app, &out[0]["id"], "summary_failed");
    let at = rows(&app).len() - 3;
    // The click lands on the retry row's own cell.
    // The detail names files, calls, no-undo and stopping jobs (`docs/tui.md`, "Rewind").
    let out = sent(app.session_view_click(crate::swapped::Spot::Cell(at, 2)));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["args"]["summarise"], json!(true));
}

/// Clicking the without-summary choice sends without the summary.
#[test]
fn clicking_without_summary_sends_without_it() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    refuse(&mut app, &out[0]["id"], "summary_failed");
    let at = rows(&app).len() - 2;
    // The click lands on the without-summary row's own cell.
    // The detail names files, calls, no-undo and stopping jobs (`docs/tui.md`, "Rewind").
    let out = sent(app.session_view_click(crate::swapped::Spot::Cell(at, 3)));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["args"]["summarise"], json!(false));
}

/// Clicking cancel clears the refusal with its choices.
#[test]
fn clicking_cancel_clears_the_refusal() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    refuse(&mut app, &out[0]["id"], "summary_failed");
    let at = rows(&app).len() - 1;
    // The click lands on the cancel row's own cell.
    // The detail names files, calls, no-undo and stopping jobs (`docs/tui.md`, "Rewind").
    app.session_view_click(crate::swapped::Spot::Cell(at, 4));
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(
        rows(&app),
        ["before: first", "before: second", CHECK, ACTION]
    );
}

/// Clicking turn and checkbox rows runs their Enter actions.
#[test]
fn clicking_turn_and_checkbox_rows_runs_enter() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let ready = accept(&mut app, &asked["id"], segment_b());
    assert!(
        ready.is_empty(),
        "the history walk is complete before clicking"
    );
    let before = shot(&app);
    app.session_view_click(crate::swapped::Spot::Row(0));
    assert!(rows(&app).iter().any(|row| row.contains("start of turn")));
    assert_ne!(shot(&app), before);
    // The checkbox is a row action as well as a direct cell control.
    let check = app.rewind.row_count() - 2;
    app.session_view_click(crate::swapped::Spot::Row(check));
    assert!(rows(&app).contains(&CHECKED.to_owned()));
}

/// Keying through the refusal's choices moves the cursor onto each.
#[test]
fn keying_through_the_refusal_choices_moves_the_cursor() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let out = send_rewind(&mut app, &clock);
    refuse(&mut app, &out[0]["id"], "summary_failed");
    // The choices draw under the Rewind row: retry, without summary,
    // then cancel.
    // The detail names files, calls, no-undo and stopping jobs (`docs/tui.md`, "Rewind").
    let base = rows(&app).len() - 3;
    for at in [base, base + 1, base + 2] {
        goto(&mut app, &clock, at);
        let frame = app.session_view_screen(80).expect("the view is open");
        // Step boundaries and the default point (`docs/tui.md`, "Rewind").
        assert_eq!(frame.list.selected(), at, "row {at}");
    }
}

/// A `session_started` payload forked from `parent` at `seq`, in `project`
/// when given: the cross-project pointer a move child records.
fn started_in(parent: Option<(&str, u64)>, project: Option<&str>) -> Value {
    match parent {
        Some((session, seq)) => {
            let mut forked = json!({"session_id": session, "seq": seq});
            if let Some(project) = project {
                forked["project"] = Value::String(project.to_owned());
            }
            json!({"forked_from": forked})
        }
        None => json!({}),
    }
}

/// A moved child's first page: the attached session's own turns, forked
/// from the old session's project.
fn segment_a_moved() -> Vec<Envelope> {
    let mut held = segment_a();
    held[0] = history_line(
        SESSION,
        "session_started",
        0,
        None,
        None,
        started_in(Some((OTHER, 3)), Some("-work-old")),
    );
    held
}

/// A cross-project parent still pages by session and point: the project
/// rides the pointer, never the request, so the serving child keeps the
/// walk's authority (`docs/tui.md`, "History and paging").
#[test]
fn a_cross_project_parent_still_pages_by_session_and_seq() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a_moved());
    assert_eq!(next.len(), 1);
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert_eq!(asked["command"], "history");
    assert_eq!(asked["args"], json!({"session_id": OTHER, "to_seq": 3}));
    // The ancestor's turns fold after the page lands, bounded at the
    // named point.
    let done = accept(&mut app, &asked["id"], segment_b());
    assert!(done.is_empty());
    assert_eq!(
        rows(&app),
        [
            "before: older",
            "before: first",
            "before: second",
            CHECK,
            ACTION
        ]
    );
}

/// A pointer whose project does not read, or that names no session,
/// ends the walk at the held segment: no parent page goes out.
#[test]
fn a_malformed_project_pointer_ends_the_chain() {
    for payload in [
        json!({"forked_from": {"session_id": OTHER, "seq": 3, "project": 5}}),
        json!({"forked_from": {"seq": 3, "project": "-work-old"}}),
    ] {
        let clock = fakes::clock::FakeClock::new();
        let mut app = attached();
        let lines = open(&mut app, &clock);
        let mut held = segment_a();
        held[0] = history_line(SESSION, "session_started", 0, None, None, payload.clone());
        // The chain stops at the held segment: no parent page goes out.
        // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
        let done = accept(&mut app, &lines[0]["id"], held);
        assert!(done.is_empty(), "{payload}");
        // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
        assert_eq!(
            rows(&app),
            ["before: first", "before: second", CHECK, ACTION],
            "{payload}"
        );
    }
}

/// The whole open view as text at 80x24.
fn shot(app: &crate::app::App) -> String {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    let frame = app.session_view_screen(80).expect("the view is open");
    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    crate::swapped::render(&frame, area, &mut buffer, &mut targets);
    (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A wheel report at (`col`, `row`): down steps toward the tail, up away
/// from it, over the conversation column the view takes.
fn wheel(col: u16, row: u16, down: bool) -> crate::keys::Mouse {
    crate::keys::Mouse {
        kind: if down {
            crate::keys::MouseKind::WheelDown
        } else {
            crate::keys::MouseKind::WheelUp
        },
        col,
        row,
    }
}

/// The wheel over the rewind view moves the rewind list, never the
/// conversation under it (`docs/tui.md`, "Swapped views"; see #3578).
#[test]
fn wheel_over_rewind_moves_the_list_not_the_conversation() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    app.set_size(80, 24);
    // Scroll first, while the wheel still reaches the conversation: the
    // view covers it once open.
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    let lines = open(&mut app, &clock);
    // A third turn past the fixture's two, so three steps down from the
    // resting row stay off the tail instead of clamping.
    let mut history = segment_a();
    history.extend([
        history_line(
            SESSION,
            "turn_started",
            7,
            Some("t_3"),
            None,
            message_input("third"),
        ),
        history_line(SESSION, "step_started", 8, Some("t_3"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            9,
            Some("t_3"),
            None,
            json!({"outcome": "completed"}),
        ),
    ]);
    // Past turns for a window with room: seventeen more turns keep rows
    // below the resting row, so three steps down stay off the tail.
    for (n, at) in (4..=20).zip((10..).step_by(3)) {
        history.extend([
            history_line(
                SESSION,
                "turn_started",
                at,
                Some(format!("t_{n}").as_str()),
                None,
                message_input(format!("turn {n}").as_str()),
            ),
            history_line(
                SESSION,
                "step_started",
                at + 1,
                Some(format!("t_{n}").as_str()),
                None,
                json!({}),
            ),
            history_line(
                SESSION,
                "turn_completed",
                at + 2,
                Some(format!("t_{n}").as_str()),
                None,
                json!({"outcome": "completed"}),
            ),
        ]);
    }
    accept(&mut app, &lines[0]["id"], history);
    let top = app.top();
    assert!(top.is_some(), "opening keeps the scrolled conversation");
    // Down to the tail, then five steps back up: the selection sits
    // mid-window with room above, so one wheel step up moves the full
    // three rows without clamping at the end the reseat starts near.
    app.on_key(crate::keys::Key::Down, clock.now());
    app.on_key(crate::keys::Key::Down, clock.now());
    app.on_key(crate::keys::Key::Up, clock.now());
    app.on_key(crate::keys::Key::Up, clock.now());
    app.on_key(crate::keys::Key::Up, clock.now());
    app.on_key(crate::keys::Key::Up, clock.now());
    app.on_key(crate::keys::Key::Up, clock.now());
    let frame = app.session_view_screen(80).expect("the view is open");
    let before = frame.list.selected();
    assert!(frame.rows.len() >= before + 4, "the list fits three steps");
    let shown_top = frame.list.top();
    app.on_wheel(&wheel(10, 5, false));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(
        frame.list.top(),
        shown_top - 3,
        "one wheel step shifts the visible rows three"
    );
    assert_eq!(
        frame.list.selected(),
        before,
        "a selection still on screen stays where it was"
    );
}

/// The wheel that carries focus offscreen moves the selection while the
/// chosen rewind point remains fixed (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_carrying_focus_offscreen_keeps_the_chosen_point() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    app.set_size(80, 24);
    app.on_wheel(&wheel(10, 5, false));
    assert!(app.top().is_some(), "setup scrolled the conversation up");
    let lines = open(&mut app, &clock);
    let mut history = segment_a();
    history.extend([
        history_line(
            SESSION,
            "turn_started",
            7,
            Some("t_3"),
            None,
            message_input("third"),
        ),
        history_line(SESSION, "step_started", 8, Some("t_3"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            9,
            Some("t_3"),
            None,
            json!({"outcome": "completed"}),
        ),
    ]);
    for (n, at) in (4..=20).zip((10..).step_by(3)) {
        history.extend([
            history_line(
                SESSION,
                "turn_started",
                at,
                Some(format!("t_{n}").as_str()),
                None,
                message_input(format!("turn {n}").as_str()),
            ),
            history_line(
                SESSION,
                "step_started",
                at + 1,
                Some(format!("t_{n}").as_str()),
                None,
                json!({}),
            ),
            history_line(
                SESSION,
                "turn_completed",
                at + 2,
                Some(format!("t_{n}").as_str()),
                None,
                json!({"outcome": "completed"}),
            ),
        ]);
    }
    accept(&mut app, &lines[0]["id"], history);
    let top = app.top();
    for _ in 0..40 {
        app.on_key(crate::keys::Key::PageUp, clock.now());
    }
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.selected(), 0, "page-ups reach the first row");
    assert_eq!(frame.list.top(), 0);
    app.on_key(crate::keys::Key::Enter, clock.now());
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.top(), 3, "one step down moves three rows");
    assert_eq!(
        frame.list.selected(),
        3,
        "the focus follows into the window"
    );
    let out = send_rewind(&mut app, &clock);
    assert_eq!(out[0]["args"], json!({"seq": 0, "summarise": false}));
}

/// A wheel-down that clamps focus into the window keeps the chosen
/// point's detail; the lines still describe that point rather than the
/// conversation (`docs/tui.md`, "Swapped views").
#[test]
fn wheel_down_clamping_into_the_window_keeps_the_detail_point() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    app.set_size(80, 24);
    let lines = open(&mut app, &clock);
    let mut history = calls_segment();
    for (n, at) in (2..=20).zip((12..).step_by(3)) {
        history.extend([
            history_line(
                SESSION,
                "turn_started",
                at,
                Some(format!("t_{n}").as_str()),
                None,
                message_input(format!("turn {n}").as_str()),
            ),
            history_line(
                SESSION,
                "step_started",
                at + 1,
                Some(format!("t_{n}").as_str()),
                None,
                json!({}),
            ),
            history_line(
                SESSION,
                "turn_completed",
                at + 2,
                Some(format!("t_{n}").as_str()),
                None,
                json!({"outcome": "completed"}),
            ),
        ]);
    }
    accept(&mut app, &lines[0]["id"], history);
    for _ in 0..40 {
        app.on_key(crate::keys::Key::PageUp, clock.now());
    }
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.selected(), 0, "page-ups reach the first row");
    app.on_key(crate::keys::Key::Enter, clock.now());
    // Choosing the first turn's start keeps the detail on its calls even
    // after the wheel moves focus to another turn.
    assert_eq!(
        below(&app),
        [
            "Files written since the point: /w/a.rs",
            "Calls that may have changed files: shell",
            "None of it is undone.",
            "Jobs that stop: none",
        ]
    );
    let top = app.top();
    app.on_wheel(&wheel(10, 5, true));
    assert_eq!(app.top(), top, "the wheel left the conversation");
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.top(), 3, "one step down moves three rows");
    assert_eq!(
        frame.list.selected(),
        3,
        "the clamped selection follows into the window"
    );
    // The chosen point still includes the first turn's calls after focus
    // clamps into a later row.
    assert_eq!(
        below(&app),
        [
            "Files written since the point: /w/a.rs",
            "Calls that may have changed files: shell",
            "None of it is undone.",
            "Jobs that stop: none",
        ]
    );
}

/// A hub refusal for a fork settles, while any other wait leaves the
/// send alone: flipping the two returns the wrong settlement.
#[test]
fn rewind_hub_refused_tells_fork_from_other_waits() {
    use crate::app::Waiting;
    let mut app = attached();
    assert!(app.rewind_hub_refused("c_fork", ErrorCode::Busy, "busy happened", &Waiting::Fork));
    assert!(!app.rewind_hub_refused(
        "c_other",
        ErrorCode::Busy,
        "busy happened",
        &Waiting::History
    ));
}

/// A long single-session history: `count` plain turns, so the rewind
/// list holds more rows than its first screenful and scrolling leaves
/// the top past the first row.
fn many_turns(count: usize) -> Vec<Envelope> {
    let mut lines = vec![history_line(
        SESSION,
        "session_started",
        0,
        None,
        None,
        started(None),
    )];
    let mut seq = 1;
    for n in 1..=count {
        let turn = format!("t_{n}");
        lines.push(history_line(
            SESSION,
            "turn_started",
            seq,
            Some(turn.as_str()),
            None,
            message_input(format!("turn {n}").as_str()),
        ));
        lines.push(history_line(
            SESSION,
            "step_started",
            seq + 1,
            Some(turn.as_str()),
            None,
            json!({}),
        ));
        lines.push(history_line(
            SESSION,
            "turn_completed",
            seq + 2,
            Some(turn.as_str()),
            None,
            json!({"outcome": "completed"}),
        ));
        seq += 3;
    }
    lines
}

/// Enter on a turn row past the first screenful opens the turn without
/// overflowing the selection: the rewind view reseats through the
/// unknown height after it scrolls.
#[test]
fn enter_on_a_scrolled_turn_opens_it_without_an_overflow() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let done = accept(&mut app, &lines[0]["id"], many_turns(25));
    // The chain pages as one history, one request on the wire (`docs/tui.md`, "History and paging").
    assert!(done.is_empty());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app).len(), 27);
    // Up from the latest turn past the first screenful, so the list has scrolled.
    goto(&mut app, &clock, 20);
    let frame = app.session_view_screen(80).expect("the view is open");
    assert!(frame.list.top() > 0, "setup scrolled the list");
    let (at, top) = (frame.list.selected(), frame.list.top());
    // Enter opens the selected turn: its step boundaries draw under it.
    app.on_key(crate::keys::Key::Enter, clock.now());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    let body = rows(&app);
    assert_eq!(body[at], "before: turn 21");
    assert_eq!(
        body[at + 1..at + 4],
        ["  start of turn", "  after input", "  end of turn"]
    );
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.list.selected(), at);
    assert_eq!(frame.list.top(), top);
}

/// An older page keeps a scrolled selection visible: paging in older
/// turns reseats the Rewind row through the real height so it stays on
/// screen.
#[test]
fn an_older_page_reseats_a_scrolled_selection_into_view() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let all = many_turns(25);
    // The newer slice holds turns 5..25 (seq 13..75) at a clean turn
    // boundary: no seq 0, so the chain is not done and exactly one
    // `history` request goes back on the wire (`docs/tui.md`,
    // "History and paging").
    let next = accept(&mut app, &lines[0]["id"], all[13..].to_vec());
    assert_eq!(next.len(), 1);
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app).len(), 23);
    // Down to the Rewind row, past the first screenful, so the list has scrolled.
    let last = rows(&app).len() - 1;
    goto(&mut app, &clock, last);
    let frame = app.session_view_screen(80).expect("the view is open");
    assert!(frame.list.top() > 0, "setup scrolled the list");
    // The older slice holds seq 0..12, contiguous with the newer slice
    // (12 + 1 == 13): it starts at seq 0 with no parent, so the chain
    // ends and nothing more goes out (`docs/tui.md`, "History and paging").
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    let done = accept(&mut app, &asked["id"], all[..13].to_vec());
    assert!(done.is_empty());
    // Each turn is one row, with its step boundaries (`docs/tui.md`, "Rewind").
    assert_eq!(rows(&app).len(), 27);
    let frame = app.session_view_screen(80).expect("the view is open");
    let (selected, top) = (frame.list.selected(), frame.list.top());
    assert_eq!(rows(&app)[selected], ACTION);
    assert!(
        selected - top < crate::swapped::rows_height(&frame, app.conversation_height()),
        "reseat kept the selection visible"
    );
}

/// A fork's accept attaches without a send match, while any other wait
/// falls through: flipping the two attaches the wrong command.
#[test]
fn rewind_send_accepted_tells_fork_from_other_waits() {
    use crate::app::Waiting;
    let mut app = attached();
    let accepted = contract::events::CommandAccepted {
        command_id: contract::CommandId("c_fork".to_owned()),
        result: Some(contract::events::CommandResult::Rewind {
            new_session_id: contract::SessionId(NEW.to_owned()),
        }),
    };
    assert!(
        app.rewind_send_accepted(&accepted, &Waiting::Fork)
            .is_some(),
        "a fork attaches without a send match"
    );
    assert!(
        app.rewind_send_accepted(&accepted, &Waiting::History)
            .is_none(),
        "any other wait falls through"
    );
}

#[test]
fn rewind_footer_ownership_and_body_targets_match_the_drawn_cells() {
    use crate::mouse::TargetId;
    use crate::swapped::{Spot, render};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    let next = accept(&mut app, &lines[0]["id"], segment_a());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert!(accept(&mut app, &asked["id"], segment_b()).is_empty());

    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(
        frame.footer,
        "↑↓/PgUp/PgDn move · Enter open/send · Space follows Enter · Esc close"
    );
    assert!(frame.footer_action, "the explicit footer owns Esc");

    let checkbox_row = frame
        .rows
        .iter()
        .position(|cells| cells.iter().any(|(text, _, _)| text == "[ ]"))
        .expect("summary checkbox row");
    let action_row = frame
        .rows
        .iter()
        .position(|cells| cells.iter().any(|(text, _, _)| text == "Rewind"))
        .expect("Rewind action row");
    let area = Rect::new(0, 0, 11, 24);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    render(&frame, area, &mut buffer, &mut targets);

    let target_rect = |id| {
        targets
            .iter()
            .find(|target| target.id == id)
            .map(|target| target.rect)
            .expect("body action target")
    };
    let checkbox = target_rect(TargetId::View(Spot::Cell(checkbox_row, 0)));
    assert_eq!(checkbox.x, 4);
    assert_eq!(checkbox.width, 3);

    let action = target_rect(TargetId::View(Spot::Cell(action_row, 1)));
    assert_eq!(action.x, 4);
    assert_eq!(action.width, 5);
    assert_eq!(
        (0..action.width)
            .map(|x| buffer[(action.x + x, action.y)].symbol())
            .collect::<String>(),
        "Rewin"
    );
}

/// Two clicks in one read are both matched against the frame drawn before
/// the first: opening a turn moves the Rewind row, and the click on the
/// button still rewinds, from the turn the person opened.
#[test]
fn a_click_on_rewind_drawn_before_a_turn_opened_still_rewinds() {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let lines = open(&mut app, &clock);
    accept(&mut app, &lines[0]["id"], segment_a());
    let frame = app.session_view_screen(80).expect("the view is open");
    let area = Rect::new(0, 0, 80, 24);
    let mut shown = Buffer::empty(area);
    let mut targets = Vec::new();
    crate::swapped::render(&frame, area, &mut shown, &mut targets);
    // The target under the first cell of the row holding `text`.
    let under = |text: &str| {
        let text_of = |y: u16| {
            (0..area.width)
                .map(|x| shown[(x, y)].symbol())
                .collect::<String>()
        };
        let y = (0..area.height)
            .find(|y| text_of(*y).trim().ends_with(text))
            .unwrap_or_else(|| panic!("no row ends with {text:?}"));
        crate::mouse::hit(&targets, 4, y).unwrap_or_else(|| panic!("no target on {text:?}"))
    };
    app.on_click(under("before: first"));
    assert!(rows(&app).iter().any(|row| row.contains("start of turn")));
    let out = sent(app.on_click(under(ACTION)));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["args"], json!({"seq": 0, "summarise": false}));
}

const QA_PARENT: &str = SESSION;
const QA_CHILD: &str = OTHER;
const QA_PERMISSION: &str = "r_permission_wait";
const QA_PARENT_KINDS: &str = "fiber_started extensions_loaded workspace_identified preamble_built opening_message turn_started step_started assistant_message_started reasoning_started reasoning_completed text_completed usage_recorded assistant_message_completed turn_completed turn_started step_started assistant_message_started reasoning_started reasoning_completed text_completed usage_recorded assistant_message_completed turn_completed";
const QA_CHILD_KINDS: &str = "fiber_started extensions_loaded preamble_built turn_started step_started assistant_message_started reasoning_started reasoning_completed tool_call_requested usage_recorded assistant_message_completed permission_requested fiber_exited fiber_started extensions_loaded preamble_built permission_requested permission_resolved tool_call_completed step_started assistant_message_started reasoning_started reasoning_completed text_completed usage_recorded assistant_message_completed turn_completed fiber_exited";

/// The sanitized parent segment through the fork point at sequence 23.
fn qa_parent_history() -> Vec<Envelope> {
    let mut lines = vec![history_line(
        QA_PARENT,
        "session_started",
        0,
        None,
        None,
        started(None),
    )];
    for (index, kind) in QA_PARENT_KINDS.split_whitespace().enumerate() {
        let seq = u64::try_from(index).expect("fixture index fits") + 1;
        let turn = match seq {
            6..=14 => Some("t_parent_1"),
            15..=23 => Some("t_parent_2"),
            _ => None,
        };
        let action = match seq {
            8..=13 => Some("a_parent_reply_1"),
            17..=22 => Some("a_parent_reply_2"),
            _ => None,
        };
        let payload = match kind {
            "fiber_started" => json!({"version": "test", "resumed": false}),
            "turn_started" if seq == 6 => message_input("parent first"),
            "turn_started" => message_input("parent continued"),
            "turn_completed" => json!({"outcome": "completed"}),
            _ => json!({}),
        };
        lines.push(history_line(QA_PARENT, kind, seq, turn, action, payload));
    }
    lines
}

/// The sanitized continued-child segment, optionally ending at turn completion.
fn qa_child_history(process_tail: bool) -> Vec<Envelope> {
    let mut lines = vec![
        history_line(
            QA_CHILD,
            "session_started",
            0,
            None,
            None,
            started(Some((QA_PARENT, 23))),
        ),
        history_line(QA_CHILD, "preamble_built", 1, None, None, json!({})),
    ];
    for (index, kind) in QA_CHILD_KINDS.split_whitespace().enumerate() {
        let seq = u64::try_from(index).expect("fixture index fits") + 2;
        let turn = matches!(seq, 5..=13 | 18..=28).then_some("t_child");
        let action = match seq {
            7..=9 | 12 => Some("a_model_1"),
            10 | 13 | 18..=20 => Some("a_permission_wait"),
            22..=25 | 27 => Some("a_model_2"),
            _ => None,
        };
        let payload = match kind {
            "fiber_started" => json!({"version": "test", "resumed": seq == 15}),
            "permission_requested" | "permission_resolved" => {
                json!({"request_id": QA_PERMISSION})
            }
            "fiber_exited" if seq == 14 => json!({"suspended_on": QA_PERMISSION}),
            "turn_started" => message_input("continued child"),
            "turn_completed" => json!({"outcome": "completed"}),
            "text_completed" => json!({"text": "continued after permission"}),
            _ => json!({}),
        };
        lines.push(history_line(QA_CHILD, kind, seq, turn, action, payload));
    }
    if !process_tail {
        lines.pop();
    }
    lines
}

/// Opens the mounted view on the continued child and folds its parent page.
fn qa_view(
    clock: &Arc<fakes::clock::FakeClock>,
    process_tail: bool,
) -> (crate::app::App, Vec<Envelope>) {
    let mut app = attached();
    app.attach(SessionId(QA_CHILD.to_owned()));
    let request = open(&mut app, clock);
    assert_eq!(request.len(), 1);
    assert_eq!(request[0]["session_id"], QA_CHILD);
    let child = qa_child_history(process_tail);
    let next = accept_in(&mut app, QA_CHILD, &request[0]["id"], child.clone());
    assert_eq!(next.len(), 1);
    let next: Value = serde_json::from_str(&next[0]).expect("the parent history request is JSON");
    assert_eq!(next["args"], json!({"session_id": QA_PARENT, "to_seq": 23}));
    assert!(accept_in(&mut app, QA_CHILD, &next["id"], qa_parent_history()).is_empty());
    (app, child)
}

/// Mounts a child history and its parent segment at the child's fork point.
fn qa_view_with_segments(
    clock: &Arc<fakes::clock::FakeClock>,
    child: Vec<Envelope>,
    parent: Vec<Envelope>,
    parent_to_seq: u64,
) -> crate::app::App {
    let mut app = attached();
    app.attach(SessionId(QA_CHILD.to_owned()));
    let request = open(&mut app, clock);
    assert_eq!(request.len(), 1);
    let next = accept_in(&mut app, QA_CHILD, &request[0]["id"], child);
    assert_eq!(next.len(), 1);
    let next: Value = serde_json::from_str(&next[0]).expect("the parent history request is JSON");
    assert_eq!(
        next["args"],
        json!({"session_id": QA_PARENT, "to_seq": parent_to_seq})
    );
    assert!(accept_in(&mut app, QA_CHILD, &next["id"], parent).is_empty());
    app
}

/// Opens the mounted view with a later turn beginning after a process-only gap.
fn qa_view_with_later_start(
    clock: &Arc<fakes::clock::FakeClock>,
) -> (crate::app::App, Vec<Envelope>) {
    let mut app = attached();
    app.attach(SessionId(QA_CHILD.to_owned()));
    let request = open(&mut app, clock);
    assert_eq!(request.len(), 1);
    assert_eq!(request[0]["session_id"], QA_CHILD);
    let mut child = qa_child_history(true);
    child.push(history_line(
        QA_CHILD,
        "fiber_started",
        30,
        None,
        None,
        json!({"version": "test", "resumed": true}),
    ));
    child.push(history_line(
        QA_CHILD,
        "turn_started",
        31,
        Some("t_child_later"),
        None,
        message_input("after process restart"),
    ));
    let next = accept_in(&mut app, QA_CHILD, &request[0]["id"], child.clone());
    assert_eq!(next.len(), 1);
    let next: Value = serde_json::from_str(&next[0]).expect("the parent history request is JSON");
    assert_eq!(next["args"], json!({"session_id": QA_PARENT, "to_seq": 23}));
    assert!(accept_in(&mut app, QA_CHILD, &next["id"], qa_parent_history()).is_empty());
    (app, child)
}

#[test]
fn mounted_rewind_keeps_later_turn_start_after_process_gap() {
    let clock = fakes::clock::FakeClock::new();
    let (mut app, child) = qa_view_with_later_start(&clock);
    let kinds: Vec<_> = child.iter().map(|line| line.kind.name()).collect();
    let gap = kinds
        .windows(4)
        .find(|window| {
            *window
                == [
                    "turn_completed",
                    "fiber_exited",
                    "fiber_started",
                    "turn_started",
                ]
        })
        .expect("the later turn follows the process-only gap");
    assert_eq!(gap[3], "turn_started");

    let earlier_turn = app.rewind.turn_bounds(2);
    assert_eq!(
        earlier_turn,
        vec![
            (QA_CHILD.to_owned(), 4),
            (QA_CHILD.to_owned(), 5),
            (QA_CHILD.to_owned(), 20),
        ],
        "the completed turn has no selectable End before process-only lines"
    );

    let later_turn = app.rewind.turn_bounds(3);
    assert_eq!(
        later_turn,
        vec![(QA_CHILD.to_owned(), 30), (QA_CHILD.to_owned(), 31)],
        "the new turn's selectable start is immediately before turn_started"
    );
    let later_row = rows(&app)
        .iter()
        .position(|row| row.contains("after process restart"))
        .expect("the later turn is mounted as a row");
    goto(&mut app, &clock, later_row);
    // Space on a turn explicitly chooses its first boundary. Later focus
    // movement leaves this rewind point fixed.
    app.on_key(crate::keys::Key::Char(' '), clock.now());
    assert_eq!(point(&app), Some((QA_CHILD.to_owned(), 30)));
    let sent = send_rewind(&mut app, &clock);
    assert_eq!(sent[0]["session_id"], QA_CHILD);
    assert_eq!(sent[0]["args"], json!({"seq": 30, "summarise": false}));
}

#[test]
fn attached_child_at_end_ignores_larger_parent_sequences() {
    let clock = fakes::clock::FakeClock::new();
    let child = vec![
        history_line(
            QA_CHILD,
            "session_started",
            0,
            None,
            None,
            started(Some((QA_PARENT, 23))),
        ),
        history_line(
            QA_CHILD,
            "fiber_started",
            1,
            None,
            None,
            json!({"version": "test", "resumed": false}),
        ),
        history_line(
            QA_CHILD,
            "turn_started",
            2,
            Some("t_child_compact"),
            None,
            message_input("compact child"),
        ),
        history_line(
            QA_CHILD,
            "step_started",
            3,
            Some("t_child_compact"),
            None,
            json!({}),
        ),
        history_line(
            QA_CHILD,
            "turn_completed",
            4,
            Some("t_child_compact"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    assert_eq!(
        child
            .iter()
            .map(|line| line.kind.name())
            .collect::<Vec<_>>(),
        [
            "session_started",
            "fiber_started",
            "turn_started",
            "step_started",
            "turn_completed",
        ]
    );
    let parent = qa_parent_history();
    assert!(
        parent.iter().any(|line| {
            line.kind == EventKind::TurnStarted && line.seq == Some(contract::Seq(6))
        })
    );
    assert_eq!(
        parent.last().map(|line| line.kind.name()),
        Some("turn_completed")
    );
    assert_eq!(
        parent.last().and_then(|line| line.seq),
        Some(contract::Seq(23))
    );
    let app = qa_view_with_segments(&clock, child, parent, 23);
    let child_turn = app
        .rewind
        .fold
        .turns()
        .iter()
        .find(|turn| turn.session.0 == QA_CHILD)
        .expect("the attached child turn is folded");
    let at_end = child_turn
        .bounds
        .last()
        .expect("the attached end-of-log point");
    assert_eq!(at_end.kind, super::fold::BoundKind::AtEnd);
    assert_eq!(at_end.seq, 4);
    assert_eq!(at_end.session.0, QA_CHILD);
}

#[test]
fn ancestor_process_tail_does_not_become_attached_at_end() {
    let clock = fakes::clock::FakeClock::new();
    let mut parent = qa_parent_history();
    parent.extend([
        history_line(
            QA_PARENT,
            "fiber_exited",
            24,
            None,
            None,
            json!({"exit_code": 0, "usage": {}}),
        ),
        history_line(
            QA_PARENT,
            "fiber_started",
            25,
            None,
            None,
            json!({"version": "test", "resumed": true}),
        ),
    ]);
    let tail = &parent[parent.len() - 3..];
    assert_eq!(
        tail.iter().map(|line| line.kind.name()).collect::<Vec<_>>(),
        ["turn_completed", "fiber_exited", "fiber_started"]
    );
    assert_eq!(
        tail.iter()
            .map(|line| line.seq.unwrap().0)
            .collect::<Vec<_>>(),
        [23, 24, 25]
    );
    let child = vec![
        history_line(
            QA_CHILD,
            "session_started",
            0,
            None,
            None,
            started(Some((QA_PARENT, 25))),
        ),
        history_line(
            QA_CHILD,
            "fiber_started",
            1,
            None,
            None,
            json!({"version": "test", "resumed": false}),
        ),
    ];
    assert_eq!(
        child
            .iter()
            .map(|line| line.kind.name())
            .collect::<Vec<_>>(),
        ["session_started", "fiber_started"]
    );
    let app = qa_view_with_segments(&clock, child, parent, 25);
    assert_eq!(
        app.rewind.turn_bounds(1),
        vec![(QA_PARENT.to_owned(), 14), (QA_PARENT.to_owned(), 15)]
    );
    assert!(app.rewind.fold.turns().iter().all(|turn| {
        turn.bounds
            .iter()
            .all(|bound| bound.kind != super::fold::BoundKind::AtEnd)
    }));
}

#[test]
fn continued_fork_child_offers_only_accepted_boundaries() {
    let clock = fakes::clock::FakeClock::new();
    let (mut app, child) = qa_view(&clock, true);

    let child_kinds: Vec<_> = child.iter().map(|line| line.kind.name()).collect();
    assert_eq!(
        child_kinds,
        std::iter::once("session_started")
            .chain(std::iter::once("preamble_built"))
            .chain(QA_CHILD_KINDS.split_whitespace())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        child
            .iter()
            .filter(|line| line.kind == EventKind::FiberExited)
            .count(),
        2
    );
    let exit = child
        .iter()
        .find(|line| line.seq == Some(contract::Seq(14)))
        .expect("the permission-wait process exit is in the child history");
    assert_eq!(exit.payload["suspended_on"], QA_PERMISSION);
    let resume = child
        .iter()
        .find(|line| line.seq == Some(contract::Seq(15)))
        .expect("the resumed process follows the exit");
    assert_eq!(resume.payload["resumed"], true);
    let requests: Vec<_> = child
        .iter()
        .filter(|line| line.kind == EventKind::PermissionRequested)
        .collect();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].payload["request_id"],
        requests[1].payload["request_id"]
    );
    let request = child
        .iter()
        .find(|line| line.kind == EventKind::ToolCallRequested)
        .expect("the permission wait follows a tool request");
    let completed = child
        .iter()
        .find(|line| line.kind == EventKind::ToolCallCompleted)
        .expect("the resumed permission wait has a result");
    assert_eq!(request.action_id, completed.action_id);

    let points: Vec<_> = (0..3).map(|at| app.rewind.turn_bounds(at)).collect();
    assert_eq!(
        points,
        vec![
            vec![
                (QA_PARENT.to_owned(), 5),
                (QA_PARENT.to_owned(), 6),
                (QA_PARENT.to_owned(), 14),
            ],
            vec![(QA_PARENT.to_owned(), 14), (QA_PARENT.to_owned(), 15)],
            vec![
                (QA_CHILD.to_owned(), 4),
                (QA_CHILD.to_owned(), 5),
                (QA_CHILD.to_owned(), 20),
                (QA_CHILD.to_owned(), 29),
            ],
        ],
        "each offered point must be a boundary the loop accepts or the attached session's EOF"
    );
    assert_eq!(point(&app), Some((QA_CHILD.to_owned(), 4)));
    let start = send_rewind(&mut app, &clock);
    assert_eq!(start[0]["session_id"], QA_CHILD);
    assert_eq!(start[0]["args"], json!({"seq": 4, "summarise": false}));

    for process_tail in [false, true] {
        let (mut app, _) = qa_view(&clock, process_tail);
        let child_row = rendered_row(&app, "continued child");
        goto(&mut app, &clock, child_row);
        app.on_key(crate::keys::Key::Char(' '), clock.now());

        let after_input = rendered_row(&app, "after input");
        goto(&mut app, &clock, after_input);
        assert_eq!(
            app.rewind
                .cursor
                .point()
                .map(|(session, seq)| (session.0, seq)),
            Some((QA_CHILD.to_owned(), 4)),
            "moving focus onto a boundary keeps the explicitly chosen turn start"
        );
        let point_before_click = app.rewind.cursor.point();
        let checkbox_row = rendered_row(&app, "Summarise the path after the point");
        assert_eq!(
            app.session_view_click(crate::swapped::Spot::Cell(checkbox_row, 0)),
            Effect::None
        );
        assert_eq!(app.rewind.cursor.point(), point_before_click);
        assert!(app.rewind.send.summarise());
        assert!(rows(&app).contains(&CHECKED.to_owned()));

        let end_row = rendered_row(&app, "end of log");
        goto(&mut app, &clock, end_row);
        let child_turn = app
            .rewind
            .fold
            .turns()
            .iter()
            .find(|turn| turn.session.0 == QA_CHILD)
            .expect("the attached child turn is folded");
        let at_end = child_turn
            .bounds
            .iter()
            .find(|bound| bound.kind == super::fold::BoundKind::AtEnd)
            .expect("the attached end-of-log boundary is folded");
        let at_end_seq = if process_tail { 29 } else { 28 };
        assert_eq!(at_end.seq, at_end_seq);
        // Choosing an end boundary sends immediately. Set the point through
        // the cursor seam so this mounted-view regression can inspect the
        // disabled checkbox before sending.
        app.rewind
            .cursor
            .choose_point(Some((SessionId(QA_CHILD.to_owned()), at_end_seq)));
        app.rewind.send.set_summarise(false);
        assert!(!app.rewind.send.summarise());
        assert!(rows(&app).contains(&CHECK.to_owned()));
        assert!(!rows(&app).contains(&CHECKED.to_owned()));
        assert_eq!(
            app.rewind
                .cursor
                .point()
                .map(|(session, seq)| (session.0, seq)),
            Some((QA_CHILD.to_owned(), at_end_seq))
        );
        let frame = app.session_view_screen(80).expect("the view is open");
        let checkbox = frame
            .rows
            .iter()
            .flatten()
            .find(|(text, _, _)| text == "[ ]")
            .expect("the summary checkbox is visible");
        assert_eq!(checkbox.1, None, "AtEnd has no clickable checkbox target");
        assert_eq!(checkbox.2, crate::swapped::Ink::Muted);

        let checkbox_row = rendered_row(&app, "Summarise the path after the point");
        goto(&mut app, &clock, checkbox_row);
        app.on_key(crate::keys::Key::Enter, clock.now());
        assert!(
            !app.rewind.send.summarise(),
            "Enter cannot enable it at AtEnd"
        );
        app.on_key(crate::keys::Key::Char(' '), clock.now());
        assert!(
            !app.rewind.send.summarise(),
            "Space cannot enable it at AtEnd"
        );
        assert_eq!(
            app.session_view_click(crate::swapped::Spot::Cell(checkbox_row, 0)),
            Effect::None
        );
        assert!(
            !app.rewind.send.summarise(),
            "click cannot enable it at AtEnd"
        );
        assert!(rows(&app).contains(&CHECK.to_owned()));
        assert!(!rows(&app).contains(&CHECKED.to_owned()));

        let after_input = rendered_row(&app, "after input");
        goto(&mut app, &clock, after_input);
        assert!(!app.rewind.send.summarise());
        assert!(rows(&app).contains(&CHECK.to_owned()));
        assert!(!rows(&app).contains(&CHECKED.to_owned()));

        let end_row = rendered_row(&app, "end of log");
        goto(&mut app, &clock, end_row);
        let end_send = send_rewind(&mut app, &clock);
        assert_eq!(end_send[0]["session_id"], QA_CHILD);
        assert_eq!(end_send[0]["args"], json!({"at_end": true}));
    }
}

fn assert_attached_eof_has_no_ending_point(history: Vec<Envelope>, kinds: &[&str]) {
    assert_eq!(
        history
            .iter()
            .map(|line| line.kind.name())
            .collect::<Vec<_>>()
            .as_slice(),
        kinds
    );

    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    let request = open(&mut app, &clock);
    assert_eq!(request.len(), 1);
    assert!(accept(&mut app, &request[0]["id"], history).is_empty());
    assert_eq!(
        app.rewind.turn_bounds(0),
        vec![(SESSION.to_owned(), 0), (SESSION.to_owned(), 1)]
    );
}

#[test]
fn an_attached_eof_with_a_running_turn_has_no_at_end() {
    assert_attached_eof_has_no_ending_point(
        vec![
            history_line(SESSION, "session_started", 0, None, None, started(None)),
            history_line(
                SESSION,
                "turn_started",
                1,
                Some("t_1"),
                None,
                message_input("unfinished"),
            ),
            history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        ],
        &["session_started", "turn_started", "step_started"],
    );
}

#[test]
fn an_attached_eof_with_an_unanswered_call_has_no_at_end() {
    let history = vec![
        history_line(SESSION, "session_started", 0, None, None, started(None)),
        history_line(
            SESSION,
            "turn_started",
            1,
            Some("t_1"),
            None,
            message_input("unfinished"),
        ),
        history_line(SESSION, "step_started", 2, Some("t_1"), None, json!({})),
        history_line(
            SESSION,
            "tool_call_requested",
            3,
            Some("t_1"),
            Some("a_unanswered"),
            json!({}),
        ),
        history_line(
            SESSION,
            "turn_completed",
            4,
            Some("t_1"),
            None,
            json!({"outcome": "completed"}),
        ),
    ];
    assert_eq!(
        history[3].action_id.as_ref().map(|id| id.0.as_str()),
        Some("a_unanswered")
    );
    assert_attached_eof_has_no_ending_point(
        history,
        &[
            "session_started",
            "turn_started",
            "step_started",
            "tool_call_requested",
            "turn_completed",
        ],
    );
}

/// Choosing a turn fixes the point while focus moves through later turns
/// and onto the summary and Rewind controls (`docs/tui.md`, "Rewind").
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn rewinding_from_turn_two_survives_moving_to_the_button() {
    let clock = fakes::clock::FakeClock::new();
    let mut app = attached();
    app.set_size(80, 24);

    let mut history = segment_a();
    history.extend([
        history_line(
            SESSION,
            "turn_started",
            7,
            Some("t_3"),
            None,
            message_input("third"),
        ),
        history_line(SESSION, "step_started", 8, Some("t_3"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            9,
            Some("t_3"),
            None,
            json!({"outcome": "completed"}),
        ),
        history_line(
            SESSION,
            "turn_started",
            10,
            Some("t_4"),
            None,
            message_input("fourth"),
        ),
        history_line(SESSION, "step_started", 11, Some("t_4"), None, json!({})),
        history_line(
            SESSION,
            "turn_completed",
            12,
            Some("t_4"),
            None,
            json!({"outcome": "completed"}),
        ),
    ]);

    let opened = open(&mut app, &clock);
    let next = accept(&mut app, &opened[0]["id"], history.clone());
    let asked: Value = serde_json::from_str(&next[0]).unwrap_or_default();
    assert_eq!(asked["command"], "history");
    assert!(accept(&mut app, &asked["id"], segment_b()).is_empty());

    let turn_two = rows(&app)
        .iter()
        .position(|row| row == "before: second")
        .expect("turn two is listed");
    goto(&mut app, &clock, turn_two);
    app.on_key(crate::keys::Key::Enter, clock.now());
    let checkbox = app.rewind.row_count() - 2;
    goto(&mut app, &clock, checkbox);
    assert_eq!(rows(&app)[checkbox], CHECK);
    app.on_key(crate::keys::Key::Char(' '), clock.now());
    assert_eq!(rows(&app)[checkbox], CHECKED);
    app.on_key(crate::keys::Key::Down, clock.now());
    let action = app.rewind.row_count() - 1;
    assert_eq!(
        app.session_view_screen(80)
            .expect("the view is open")
            .list
            .selected(),
        action
    );
    let rewind = sent(app.on_key(crate::keys::Key::Enter, clock.now()));
    assert_eq!(rewind.len(), 1);
    let point = rewind[0]["args"]["seq"]
        .as_u64()
        .expect("the rewind sends a point");

    app.on_line(crate::link::Line::Session(history_line(
        SESSION,
        "rewound",
        13,
        None,
        None,
        json!({"new_session_id": NEW, "seq": point,
            "from_session_id": null, "summary": null}),
    )));
    let accepted = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": rewind[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    let parent_history_len = usize::try_from(point)
        .expect("the fixture seq fits usize")
        .checked_add(1)
        .expect("the fixture includes the point");
    let child_started = finish_rewind_attach(
        &mut app,
        NEW,
        accepted,
        SESSION,
        point,
        vec![
            history.iter().take(parent_history_len).cloned().collect(),
            segment_b(),
        ],
    );

    let screen = rendered_screen(&app);
    let rendered_rows = screen.lines().collect::<Vec<_>>();
    let turn_one_row = rendered_rows
        .iter()
        .position(|row| row.contains("first"))
        .expect("turn one is rendered");
    let rewind_row = rendered_rows
        .iter()
        .position(|row| row.contains('⟲'))
        .expect("the rewind marker is rendered");
    assert!(
        turn_one_row < rewind_row,
        "turn one must render above the rewind marker: {rendered_rows:#?}"
    );
    let observed = json!({
        "command": rewind[0]["command"],
        "args": rewind[0]["args"],
        "forked_from_seq": child_started["forked_from"]["seq"],
        "turn_one_visible": screen.contains("first"),
        "rewind_markers": screen.matches('⟲').count(),
        "cut_turns_visible": [
            screen.contains("second"),
            screen.contains("third"),
            screen.contains("fourth"),
        ],
    });
    assert_eq!(
        observed,
        json!({
            "command": "rewind",
            "args": {"seq": 3, "summarise": true},
            "forked_from_seq": 3,
            "turn_one_visible": true,
            "rewind_markers": 1,
            "cut_turns_visible": [false, false, false],
        })
    );
}

#[test]
fn a_fork_draws_its_rewind_line_once() {
    // `docs/tui.md`, "Rewind": the cut conversation ends in one ⟲ line.
    let mut app = attached();
    app.set_size(80, 24);
    for line in segment_a() {
        app.on_line(crate::link::Line::Session(line));
    }
    assert_ne!(app.panel_state().turns(), 0);
    let request = sent(enter(&mut app, "/fork"));
    app.on_line(crate::link::Line::Session(history_line(
        SESSION,
        "rewound",
        7,
        None,
        None,
        json!({"new_session_id": NEW, "seq": 6,
            "from_session_id": null, "summary": null}),
    )));
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id": request[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    app.on_line(crate::link::Line::Session(history_line(
        NEW,
        "session_started",
        0,
        None,
        None,
        rewound_started(SESSION, 6),
    )));

    let screen = rendered_screen(&app);
    assert_eq!(screen.matches('⟲').count(), 1, "one marker:\n{screen}");
    assert!(screen.contains("first"), "{screen}");
    // The fork has started no turn; the source's are not its own
    // (`docs/tui.md`, "The panel").
    assert_eq!(app.panel_state().turns(), 0);
    app.on_line(crate::link::Line::Session(history_line(
        NEW,
        "turn_started",
        1,
        Some("t_new"),
        None,
        message_input("next"),
    )));
    assert_eq!(app.panel_state().turns(), 1);
}
