//! Tests for projected session-view slot inputs (`docs/tui.md`, "The slots").

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

use super::super::{App, SessionView};
use crate::ext::tests::{SlotRenderer, SlotScript, raw};
use crate::ext::{
    Decision, Failure, FailureKind, Input, RawSpan, Renderer, SessionCtx, ValueInput,
};
use crate::keys::Key;
use crate::link::Line;
use crate::swapped::Frame;
use contract::{SessionId, TurnId, events::EventKind};

const SESSION: &str = crate::app::testkit::SESSION;
const DOCS: &str = include_str!("../../../../docs/tui.md");
const TURN: &str = "t_slot";
const ACTION: &str = "a_slot";

fn attached() -> App {
    let mut app = crate::app::testkit::attached(80, 24);
    app.on_line(crate::app::testkit::status(SESSION));
    app
}

fn call_app() -> (App, usize) {
    let mut app = attached();
    app.on_line(event(
        "turn_started",
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "go"}]}]}),
        None,
    ));
    app.on_line(event(
        "tool_call_requested",
        json!({"name": "shell", "arguments": {"command": "echo foo foo"}}),
        Some(ACTION),
    ));
    app.on_line(event(
        "tool_call_completed",
        json!({"status": "completed", "content": [{"type": "text", "text": "foo\nfoo"}],
            "details": {"command": "echo foo foo", "exit_code": 0}}),
        Some(ACTION),
    ));
    let id = crate::turn::target_id(ACTION);
    (app, id)
}

fn event(kind: &str, payload: Value, action: Option<&str>) -> Line {
    event_at(SESSION, kind, payload, action, 10)
}

fn event_at(session: &str, kind: &str, payload: Value, action: Option<&str>, ts: u64) -> Line {
    Line::Session(contract::Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId(session.to_owned()),
        ts,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: Some(TurnId(TURN.to_owned())),
        action_id: action.map(|id| contract::ActionId(id.to_owned())),
        seq: None,
        payload: payload.as_object().cloned().unwrap_or_default(),
    })
}

fn open(view: SessionView) -> App {
    let mut app = attached();
    let _ = app.open_session_view(view);
    app
}

fn projected(app: &App) -> (String, ValueInput, Frame) {
    let frame = app.session_view_screen(80).expect("session view is open");
    let bound = crate::view::notice_rows::frame_bound(app);
    let (slot, input) = super::input(app, bound.flat).expect("view has a slot");
    (slot.to_owned(), input, frame)
}

fn assert_keys(input: &ValueInput, expected: &[&str]) {
    let got = input
        .value
        .as_object()
        .expect("input is an object")
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let expected = expected.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(got, expected);
    assert!(!input.flat);
    assert_eq!(input.value["flat"], false);
    for terminal_field in [
        "width",
        "height",
        "scroll",
        "search",
        "query",
        "clock",
        "now",
        "selected",
        "selection",
    ] {
        assert!(
            !got.contains(terminal_field),
            "terminal-owned field {terminal_field:?} leaked into {:?}",
            input.value
        );
    }
}

fn assert_documented_fields(slot: &str, fields: &[&str]) {
    let marker = format!("**`{slot}`**");
    let mut lines = DOCS.lines();
    let Some(heading) = lines.position(|line| line.starts_with(&marker)) else {
        panic!("docs/tui.md has no table for {slot}");
    };
    let table = DOCS
        .lines()
        .skip(heading + 1)
        .take_while(|line| !line.starts_with("**"));
    let documented = table
        .filter_map(|line| line.strip_prefix("| "))
        .filter_map(|line| line.split('|').next())
        .flat_map(|cell| cell.split('`').skip(1).step_by(2))
        .collect::<BTreeSet<_>>();
    for field in fields.iter().copied().filter(|field| *field != "flat") {
        assert!(
            documented.contains(field),
            "docs/tui.md omits {field:?} from {slot}'s table"
        );
    }
}

fn assert_slot_input(view: SessionView, slot_expected: &str, fields: &[&str]) -> ValueInput {
    let app = open(view);
    let (slot, input, _) = projected(&app);
    assert_eq!(slot, slot_expected);
    assert_keys(&input, fields);
    assert_documented_fields(slot_expected, fields);
    input
}

fn start_job(app: &mut App, job: &str, description: &str, ts: u64) {
    app.on_line(event_at(
        SESSION,
        "job_started",
        json!({"job_id": job, "description": description, "output_path": "/tmp/out"}),
        Some(ACTION),
        ts,
    ));
}

fn start_delegate(app: &mut App, job: &str, delegate: &str, model: &str) {
    app.on_line(event(
        "delegate_started",
        json!({
            "job_id": job, "delegate_session_id": delegate,
            "harness": "fiber", "model": model, "workspace": "/w",
        }),
        Some(ACTION),
    ));
}

fn delegate_status(app: &mut App, delegate: &str, calls: u64, started: u64) {
    app.on_line(event_at(
        delegate,
        "session_status",
        json!({
            "name": "delegate", "workspace": "/w", "project": "-w",
            "parent": SESSION, "state": "streaming", "started": started,
            "calls": calls, "since": 0, "model": "model/d", "thinking": "medium",
            "context": {"tokens": 80, "window": 100},
            "spend": {"tokens": {"input": 8, "cache_read": 2,
                "cache_write": {}, "output": 4}, "cost": 0.42, "subscription_cost": 0.75},
            "delegates": 0, "jobs": 0, "clients": 1,
        }),
        None,
        started + 1,
    ));
}

#[test]
fn input_usage_has_spend_and_folded_totals() {
    let input = assert_slot_input(
        SessionView::Usage,
        "view:usage",
        &["spend", "turns", "delegates", "jobs", "flat"],
    );
    assert!(input.value.get("budget").is_none());
}

#[test]
fn input_quota_has_source_rows_and_threshold() {
    assert_slot_input(
        SessionView::Quota,
        "view:quota",
        &["rows", "notice_at", "fetching", "flat"],
    );
}

#[test]
fn input_context_has_folded_values_and_rate() {
    let input = assert_slot_input(
        SessionView::Context,
        "view:context",
        &[
            "preamble",
            "system",
            "tools",
            "results",
            "largest",
            "names",
            "summaries",
            "system_prompt",
            "tool_definitions",
            "results_history",
            "forked",
            "rate",
            "flat",
        ],
    );
    assert!(input.value.get("sized").is_none());
}

#[test]
fn context_input_projects_rate_and_sized_source_values() {
    let mut app = attached();
    app.on_line(event(
        "session_status",
        json!({
            "name": "context source", "workspace": "/w", "project": "-w",
            "state": "idle", "started": 0, "calls": 0, "since": 0,
            "spend": {"tokens": {"input": 0, "cache_read": 0,
                "cache_write": {}, "output": 0}, "cost": 0.0, "subscription_cost": 0.0},
            "model": "model/m", "thinking": "high",
            "context": {"tokens": 125, "window": 768},
            "delegates": 0, "jobs": 0, "clients": 0, "turns": 3,
        }),
        None,
    ));
    app.on_line(event(
        "preamble_built",
        json!({
            "reason": "start", "model": "model/m", "context_window": 512,
            "trigger_at": 400, "thinking": "high", "tool_choice": "auto",
            "cache_lifetime": "5m", "system_prompt": "exact system prompt", "tools": [
                {"name": "read", "registered_by": "builtin", "deferred": false,
                    "definition": {"type": "object", "properties": {"path": {"type": "string"}}}}
            ],
        }),
        None,
    ));
    app.on_line(event("assistant_message_started", json!({}), Some(ACTION)));
    app.on_line(event(
        "usage_recorded",
        json!({
            "generation_id": "g_context_slot", "model": "model/m",
            "tokens": {"input": 7, "cache_read": 3,
                "cache_write": {"5m": 7}, "output": 1},
            "input_bytes": 103, "cost": null,
        }),
        Some(ACTION),
    ));
    app.on_line(event(
        "tool_call_requested",
        json!({"name": "read", "arguments": {"path": "notes.md"}}),
        Some("a_result"),
    ));
    app.on_line(event(
        "tool_call_completed",
        json!({"status": "completed", "content": [{"type": "text", "text": "done"}]}),
        Some("a_result"),
    ));
    app.on_line(event(
        "tool_call_requested",
        json!({"name": "shell", "arguments": {"command": "printf pending"}}),
        Some("a_pending"),
    ));
    let _ = app.open_session_view(SessionView::Context);

    let (slot, input, _) = projected(&app);
    assert_eq!(slot, "view:context");
    assert_eq!(
        input.value["rate"],
        json!({"input_tokens": 17, "input_bytes": 103})
    );
    assert_eq!(
        input.value["sized"],
        json!({"total": 125, "window": 512, "trigger": {"kind": "at", "tokens": 400}})
    );
    assert_eq!(input.value["system_prompt"], "exact system prompt");
    assert_eq!(
        input.value["tool_definitions"],
        json!([{"name": "read", "registered_by": "builtin", "deferred": false,
            "definition": {"type": "object", "properties": {"path": {"type": "string"}}}}])
    );
    assert_eq!(
        input.value["largest"],
        json!([{"tool": "read", "summary": "notes.md", "action": "a_result", "bytes": 4}])
    );
    assert_eq!(
        input.value["results_history"],
        json!([{"tool": "read", "summary": "notes.md", "action": "a_result",
            "content": [{"type": "text", "text": "done"}], "bytes": 4}])
    );
    assert_eq!(input.value["names"], json!({"a_pending": "shell"}));
    assert_eq!(
        input.value["summaries"],
        json!({"a_pending": "printf pending"})
    );
}

#[test]
fn status_input_projects_each_documented_source_field() {
    let mut app = attached();
    app.on_line(event(
        "session_status",
        json!({
            "name": "status source", "workspace": "/w/status", "project": "-w",
            "state": "idle", "started": 1, "calls": 3, "since": 2,
            "spend": {"tokens": {"input": 5, "cache_read": 1,
                "cache_write": {}, "output": 2}, "cost": 1.25, "subscription_cost": 0.75},
            "model": "provider/model", "thinking": "high",
            "git": {"branch": "feat/slots"},
            "context": {"tokens": 125, "window": 512},
            "turns": 7, "delegates": 0, "jobs": 0, "clients": 2,
        }),
        None,
    ));
    let _ = app.open_session_view(SessionView::Status);

    let (slot, input, _) = projected(&app);
    assert_eq!(slot, "view:status");
    assert_eq!(input.value["session"], SESSION);
    assert_eq!(
        input.value["status"],
        json!({
            "name": "status source", "workspace": "/w/status", "model": "provider/model",
            "thinking": "high", "git": {"branch": "feat/slots"},
            "context": {"tokens": 125, "window": 512},
            "calls": 3, "clients": 2, "turns": 7,
            "spend": {"cost": 1.25, "subscription_cost": 0.75},
        })
    );
}

#[test]
fn input_status_omits_unknown_optional_values() {
    let input = assert_slot_input(
        SessionView::Status,
        "view:status",
        &["session", "status", "version", "flat"],
    );
    for optional in ["credential", "hub"] {
        assert!(input.value.get(optional).is_none());
    }
    for optional in ["thinking", "git", "context", "turns"] {
        assert!(input.value["status"].get(optional).is_none());
    }
    assert_eq!(input.value["version"], "");
}

#[test]
fn input_diff_has_changed_files_without_terminal_selection() {
    let input = assert_slot_input(
        SessionView::ChangedFiles,
        "view:diff",
        &["changes", "no_diff", "root", "viewed", "flat"],
    );
    assert!(input.value.get("figures").is_none());
    assert!(input.value.get("chosen").is_none());
}

#[test]
fn input_release_notes_has_changelog_and_version() {
    assert_slot_input(
        SessionView::ReleaseNotes,
        "view:release_notes",
        &["changelog", "version", "flat"],
    );
}

#[test]
fn input_running_delegates_has_rows_without_terminal_selection() {
    assert_slot_input(
        SessionView::Delegates,
        "view:running_delegates",
        &["rows", "flat"],
    );
}

#[test]
fn running_delegate_and_job_slots_project_their_source_rows() {
    let mut app = attached();
    start_job(&mut app, "j_delegate", "review the patch", 101);
    start_delegate(&mut app, "j_delegate", "s_delegate", "model/d");
    delegate_status(&mut app, "s_delegate", 4, 120);
    start_job(&mut app, "j_waiting", "await delegate status", 151);
    start_delegate(&mut app, "j_waiting", "s_waiting", "model/d");
    start_job(&mut app, "j_job", "run the checks", 202);

    let _ = app.open_session_view(SessionView::Delegates);
    let (slot, input, _) = projected(&app);
    assert_eq!(slot, "view:running_delegates");
    // Running-delegate rows follow start order (`docs/tui.md`, "The slots").
    assert_eq!(
        input.value["rows"],
        json!([
            {
                "started": {
                    "job_id": "j_delegate", "delegate_session_id": "s_delegate",
                    "model": "model/d"
                },
                "description": "review the patch",
                "started_at": 101,
                "status": {
                    "model": "model/d", "thinking": "medium", "calls": 4,
                    "context": {"tokens": 80, "window": 100},
                    "spend": {"cost": 0.42, "subscription_cost": 0.75}
                }
            },
            {
                "started": {
                    "job_id": "j_waiting", "delegate_session_id": "s_waiting",
                    "model": "model/d"
                },
                "description": "await delegate status",
                "started_at": 151
            }
        ])
    );

    let _ = app.open_session_view(SessionView::Jobs);
    let (slot, input, _) = projected(&app);
    assert_eq!(slot, "view:jobs");
    // Jobs exclude delegates and follow start order
    // (`docs/tui.md`, "The slots").
    assert_eq!(
        input.value["rows"],
        json!([{"id": "j_job", "description": "run the checks", "started_at": 202}])
    );
}

#[test]
fn all_delegates_slot_projects_running_before_finished_rows() {
    let mut app = attached();
    start_job(&mut app, "j_done", "finished review", 100);
    start_delegate(&mut app, "j_done", "s_done", "model/d");
    delegate_status(&mut app, "s_done", 5, 120);
    app.on_line(event_at(
        SESSION,
        "job_completed",
        json!({"job_id": "j_done", "status": "completed"}),
        Some(ACTION),
        200,
    ));
    start_job(&mut app, "j_running", "active review", 300);
    start_delegate(&mut app, "j_running", "s_running", "model/d");
    delegate_status(&mut app, "s_running", 2, 320);

    let _ = app.open_session_view(SessionView::AllDelegates);
    let (slot, input, _) = projected(&app);
    assert_eq!(slot, "view:delegates");
    // Running rows precede finished ones (`docs/tui.md`, "The slots").
    assert_eq!(
        input.value["rows"],
        json!([
            {
                "state": "running",
                "started": {
                    "job_id": "j_running", "delegate_session_id": "s_running", "model": "model/d"
                },
                "description": "active review",
                "started_at": 300,
                "status": {
                    "model": "model/d", "thinking": "medium", "calls": 2,
                    "context": {"tokens": 80, "window": 100},
                    "spend": {"cost": 0.42, "subscription_cost": 0.75}
                }
            },
            {
                "state": "finished",
                "started": {"job_id": "j_done"},
                "description": "finished review",
                "outcome": "completed",
                "figures": {"calls": 5, "started_at": 120, "ended_at": 200},
                "cost": {"billed": 0.42, "subscription": 0.75}
            }
        ])
    );
}

#[test]
fn input_jobs_has_rows_without_terminal_selection() {
    assert_slot_input(SessionView::Jobs, "view:jobs", &["rows", "flat"]);
}

#[test]
fn input_delegates_has_rows_without_terminal_selection() {
    assert_slot_input(
        SessionView::AllDelegates,
        "view:delegates",
        &["rows", "flat"],
    );
}

#[test]
fn call_input_distinguishes_pending_and_started_calls() {
    for (started, expected) in [(false, "pending"), (true, "running")] {
        let mut app = attached();
        app.on_line(event(
            "turn_started",
            json!({"input": [{"type": "message", "source": "driver",
                "content": [{"type": "text", "text": "go"}]}]}),
            None,
        ));
        app.on_line(event(
            "tool_call_requested",
            json!({"name": "shell", "arguments": {"command": "echo hi"}}),
            Some(ACTION),
        ));
        if started {
            app.on_line(event(
                "tool_call_started",
                json!({"effects": [], "reversible": true}),
                Some(ACTION),
            ));
        }
        let _ = app.open_session_view(SessionView::Call(crate::turn::target_id(ACTION)));
        let (slot, input, _) = projected(&app);
        assert_eq!(slot, "view:call");
        assert_eq!(input.value["status"], expected);
    }
}

#[test]
fn input_call_has_ledger_source_fields_without_search_state() {
    let (mut app, id) = call_app();
    let _ = app.open_session_view(SessionView::Call(id));
    let (slot, input, _) = projected(&app);
    assert_eq!(slot, "view:call");
    let fields = [
        "name",
        "arguments",
        "status",
        "lines",
        "changes",
        "output",
        "flat",
    ];
    assert_keys(&input, &fields);
    assert_documented_fields(&slot, &fields);
}

#[test]
fn input_rewind_has_folded_turns_jobs_and_action() {
    assert_slot_input(
        SessionView::Rewind,
        "view:rewind",
        &["turns", "jobs", "send", "flat"],
    );
}

#[test]
fn rewind_slot_contains_only_jobs_that_will_stop() {
    let mut app = attached();
    app.on_line(event(
        "job_started",
        json!({"job_id": "j_job", "description": "build docs", "output_path": "/tmp/out",
            "kind": "job"}),
        Some(ACTION),
    ));
    start_job(&mut app, "j_legacy", "inspect tests", 11);
    app.on_line(event(
        "job_started",
        json!({"job_id": "j_detached", "description": "sleep 300", "output_path": "/tmp/out",
            "kind": "detached"}),
        Some(ACTION),
    ));
    let _ = app.open_session_view(SessionView::Rewind);

    let (slot, input, _) = projected(&app);
    assert_eq!(slot, "view:rewind");
    assert_keys(&input, &["turns", "jobs", "send", "flat"]);
    assert_eq!(input.value["jobs"], json!(["build docs", "inspect tests"]));
}

#[test]
fn rewind_input_projects_action_availability_and_expansion() {
    let mut app = attached();
    let _ = app.open_session_view(SessionView::Rewind);
    let (slot, empty, _) = projected(&app);
    assert_eq!(slot, "view:rewind");
    assert_eq!(empty.value["send"]["action"]["kind"], "disabled");

    let mut session_started = crate::app::testkit::envelope(
        SESSION,
        "session_started",
        json!({"workspace": "/w", "variables": {"path": "", "names": [], "source": "inherited"}}),
    );
    session_started.seq = Some(contract::Seq(0));
    let mut turn_started = crate::app::testkit::envelope(
        SESSION,
        "turn_started",
        json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "go"}]}]}),
    );
    turn_started.turn_id = Some(TurnId(TURN.to_owned()));
    turn_started.seq = Some(contract::Seq(1));
    let mut turn_completed =
        crate::app::testkit::envelope(SESSION, "turn_completed", json!({"outcome": "completed"}));
    turn_completed.turn_id = Some(TurnId(TURN.to_owned()));
    turn_completed.seq = Some(contract::Seq(2));
    app.rewind
        .append_page(vec![session_started, turn_started, turn_completed])
        .expect("the history segment folds");

    let (slot, ready, _) = projected(&app);
    assert_eq!(slot, "view:rewind");
    assert_eq!(ready.value["send"]["action"]["kind"], "ready");
    assert!(ready.value.get("expanded").is_none());

    // The selected turn expands into its boundaries (`docs/tui.md`, "Rewind").
    app.rewind.select_at(0);
    let _ = app.rewind.enter(0);
    let (_, expanded, _) = projected(&app);
    assert_eq!(
        expanded.value["expanded"],
        json!({"session": SESSION, "start": 0})
    );
    let _ = app.rewind.enter(0);
    let (_, collapsed, _) = projected(&app);
    assert!(collapsed.value.get("expanded").is_none());
}

#[test]
fn input_hooks_has_rows_without_terminal_selection() {
    assert_slot_input(SessionView::Hooks, "view:hooks", &["rows", "flat"]);
}

#[test]
fn source_values_omit_inapplicable_keys_and_local_hub() {
    let app = open(SessionView::Status);
    let (_, status, _) = projected(&app);
    assert!(status.value.get("hub").is_none());
    assert!(status.value.get("credential").is_none());
    assert!(status.value["status"].get("project").is_none());
    assert!(status.value["status"].get("parent").is_none());
    assert!(status.value["status"].get("git").is_none());

    let mut app = open(SessionView::Usage);
    let record = serde_json::from_value(json!({
        "generation_id": "g_slot",
        "model": "test/model",
        "tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 2},
        "input_bytes": 3,
        "cost": null,
    }))
    .expect("usage source record");
    app.session_views.usage.recorded(None, record);
    let (_, usage, _) = projected(&app);
    assert!(usage.value["spend"][0]["line"].get("cost").is_none());

    let app = open(SessionView::Usage);
    let (_, usage, _) = projected(&app);
    assert!(usage.value.get("budget").is_none());

    let app = open(SessionView::Context);
    let (_, context, _) = projected(&app);
    assert!(context.value.get("sized").is_none());
}

#[test]
fn unchanged_usage_redraws_make_no_repeated_renderer_calls() {
    let mut app = open(SessionView::Usage);
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:usage"],
        SlotScript::AppendFirst(" badge".to_owned()),
    ));
    app.install_renderer(renderer.clone());
    let bound = crate::view::notice_rows::frame_bound(&app);
    let (slot, input, frame) = projected(&app);
    assert_eq!(slot, "view:usage");

    assert!(crate::view::view_slot::lines(&bound, &frame, &slot, &input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert!(crate::view::view_slot::lines(&bound, &frame, &slot, &input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);
}

#[test]
fn quota_decorations_rerun_only_when_builtin_countdown_text_changes() {
    let mut app = open(SessionView::Quota);
    app.panel_state.quota.rows = vec![contract::events::QuotaInfo {
        provider: "example".to_owned(),
        credential: "work".to_owned(),
        windows: Some(vec![contract::events::QuotaWindow {
            name: "weekly".to_owned(),
            percent_used: Some(35.0),
            reset: None,
            resets_at: Some(600_000),
            window_ms: None,
        }]),
        credit: None,
        unreachable: None,
        reason: None,
    }];
    app.panel_state.quota.notice_at = 80.0;
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:quota"],
        SlotScript::AppendFirst(" badge".to_owned()),
    ));
    app.install_renderer(renderer.clone());
    let base = app.session_view_screen(80).expect("quota view is open");
    let bound = crate::view::notice_rows::frame_bound(&app);
    let (slot, input) = super::input(&app, bound.flat).expect("quota input");
    assert_eq!(slot, "view:quota");
    let first = crate::quota_view::frame(
        &app.panel_state.quota.rows,
        app.panel_state.quota.notice_at,
        app.panel_state.quota.fetching(),
        base.list,
        80,
        0,
    );
    let same = crate::quota_view::frame(
        &app.panel_state.quota.rows,
        app.panel_state.quota.notice_at,
        app.panel_state.quota.fetching(),
        base.list,
        80,
        0,
    );
    let countdown_changed = crate::quota_view::frame(
        &app.panel_state.quota.rows,
        app.panel_state.quota.notice_at,
        app.panel_state.quota.fetching(),
        base.list,
        80,
        60_000,
    );
    assert_eq!(input.value, super::input(&app, bound.flat).unwrap().1.value);
    assert_eq!(
        crate::view::view_slot::frame_rows(&first),
        crate::view::view_slot::frame_rows(&same)
    );
    assert_ne!(
        crate::view::view_slot::frame_rows(&first),
        crate::view::view_slot::frame_rows(&countdown_changed)
    );

    assert!(crate::view::view_slot::lines(&bound, &first, slot, &input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert!(crate::view::view_slot::lines(&bound, &same, slot, &input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert!(crate::view::view_slot::lines(&bound, &countdown_changed, slot, &input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 2);
    assert!(crate::view::view_slot::lines(&bound, &countdown_changed, slot, &input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 2);
}

#[test]
fn diff_answer_changes_input_and_reinvokes_renderer() {
    let mut app = open(SessionView::ChangedFiles);
    app.session_views.figures_request = Some("figures_slot".to_owned());
    let initial = app.session_view_screen(80).expect("diff view is open");
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:diff"],
        SlotScript::Replace(vec![vec![raw("custom")]; initial.rows.len()]),
    ));
    app.install_renderer(renderer.clone());
    let bound = crate::view::notice_rows::frame_bound(&app);
    let (slot, before, before_frame) = projected(&app);
    assert_eq!(slot, "view:diff");
    assert!(crate::view::view_slot::lines(&bound, &before_frame, &slot, &before, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);

    app.on_line(event(
        "command_accepted",
        json!({
            "command_id": "figures_slot",
            "result": {
                "output": "1\t2\tsrc/main.rs\n",
                "process": {"exit_code": 0, "timed_out": false}
            }
        }),
        Some(ACTION),
    ));
    let (answered_slot, after, after_frame) = projected(&app);
    assert_eq!(answered_slot, slot);
    assert_ne!(
        before.value, after.value,
        "the figures answer is an input value"
    );
    assert_eq!(before_frame.rows.len(), after_frame.rows.len());
    assert!(crate::view::view_slot::lines(&bound, &after_frame, &slot, &after, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 2);
    assert!(crate::view::view_slot::lines(&bound, &after_frame, &slot, &after, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 2);
}

#[test]
fn call_search_and_match_movement_do_not_change_the_slot_input_or_call_lua() {
    let (mut app, id) = call_app();
    let _ = app.open_session_view(SessionView::Call(id));
    let initial = app.session_view_screen(80).expect("call view is open");
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:call"],
        SlotScript::Replace(vec![vec![raw("custom")]; initial.rows.len()]),
    ));
    app.install_renderer(renderer.clone());
    let bound = crate::view::notice_rows::frame_bound(&app);
    let (slot, input, initial) = projected(&app);
    assert_eq!(slot, "view:call");
    assert!(crate::view::view_slot::lines(&bound, &initial, &slot, &input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);

    let now = crate::app::testkit::now();
    assert_eq!(app.on_key(Key::CtrlF, now), crate::app::Effect::None);
    let crate::app::Effect::FindPause { generation, .. } = app.on_key(Key::Char('f'), now) else {
        panic!("typing a search query pauses");
    };
    assert!(app.find_due(generation).is_empty());
    let searched = app.session_view_screen(80).expect("call view stays open");
    let (_, searched_input, _) = projected(&app);
    assert_eq!(searched_input.value, input.value);
    assert!(crate::view::view_slot::lines(&bound, &searched, &slot, &searched_input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);

    let before_count = app.find_bar().expect("find bar stays open").count;
    assert!(!before_count.contains("no matches"));
    let _ = app.on_key(Key::Enter, now);
    let moved = app.session_view_screen(80).expect("call view stays open");
    let after_count = app.find_bar().expect("find bar stays open").count;
    assert_ne!(before_count, after_count, "Enter moves between matches");
    let (_, moved_input, _) = projected(&app);
    assert_eq!(moved_input.value, input.value);
    assert!(crate::view::view_slot::lines(&bound, &moved, &slot, &moved_input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);
}

#[test]
fn rewind_selection_stays_terminal_owned_and_does_not_call_lua() {
    let mut app = open(SessionView::Rewind);
    let initial = app.session_view_screen(80).expect("rewind view is open");
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:rewind"],
        SlotScript::Replace(vec![vec![raw("custom")]; initial.rows.len()]),
    ));
    app.install_renderer(renderer.clone());
    let bound = crate::view::notice_rows::frame_bound(&app);
    let (slot, input, initial) = projected(&app);
    assert_eq!(slot, "view:rewind");
    assert!(crate::view::view_slot::lines(&bound, &initial, &slot, &input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);

    assert_eq!(
        app.on_key(Key::Down, crate::app::testkit::now()),
        crate::app::Effect::None
    );
    let moved = app.session_view_screen(80).expect("rewind view stays open");
    assert_ne!(moved.list.selected(), initial.list.selected());
    let (_, moved_input, _) = projected(&app);
    assert_eq!(moved_input.value, input.value);
    assert!(crate::view::view_slot::lines(&bound, &moved, &slot, &moved_input, 80).is_some());
    assert_eq!(renderer.calls.borrow().len(), 1);
}

#[test]
fn view_replacements_keep_the_builtin_row_count() {
    let mut app = open(SessionView::Usage);
    let frame = app.session_view_screen(80).expect("usage view is open");
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:usage"],
        SlotScript::Replace(vec![vec![raw("too many")]; frame.rows.len() + 1]),
    ));
    app.install_renderer(renderer.clone());
    let bound = crate::view::notice_rows::frame_bound(&app);
    let (slot, input, frame) = projected(&app);
    assert!(crate::view::view_slot::lines(&bound, &frame, &slot, &input, 80).is_none());
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert_eq!(bound.cache.take_failures().len(), 1);
    assert!(crate::view::view_slot::lines(&bound, &frame, &slot, &input, 80).is_none());
    assert_eq!(renderer.calls.borrow().len(), 1);
    assert!(bound.cache.take_failures().is_empty());
}

/// An app on the Tool results page holding `count` compressed results.
fn tool_results_app(count: usize) -> App {
    let mut app = attached();
    for at in 0..count {
        let action = format!("a{at}");
        app.on_line(event(
            "tool_call_requested",
            json!({"name": "read", "arguments": {"path": format!("file{at}")}}),
            Some(&action),
        ));
        let text = format!("result {at}\n{}", "x".repeat(1_400));
        app.on_line(event(
            "tool_call_completed",
            json!({"status": "completed", "content": [{"type": "text", "text": text}]}),
            Some(&action),
        ));
    }
    let _ = app.open_session_view(SessionView::Context);
    app.session_views.context.page = crate::context_view::Page::ToolResults;
    app
}

fn drawn(app: &App) -> Buffer {
    let area = Rect::new(0, 0, 80, 24);
    let mut buffer = Buffer::empty(area);
    let mut targets = Vec::new();
    crate::swapped::draw(app, area, &mut buffer, &mut targets);
    buffer
}

fn drawn_text(app: &App) -> String {
    drawn(app)
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn a_usage_renderer_draws_through_the_session_view_path() {
    let mut app = attached();
    let _ = app.open_session_view(SessionView::Usage);
    assert!(!drawn_text(&app).contains("badge"));
    let renderer = Rc::new(SlotRenderer::filling(
        &["view:usage"],
        SlotScript::AppendFirst(" badge".to_owned()),
    ));
    app.install_renderer(renderer);
    assert!(drawn_text(&app).contains("badge"));
}

/// What a `view:context` renderer was given: each input, and each set of
/// built-in rows as text.
#[derive(Debug, Default)]
struct ContextRenderer {
    fail: bool,
    inputs: RefCell<Vec<Value>>,
    builtins: RefCell<Vec<Vec<String>>>,
}

impl Renderer for ContextRenderer {
    fn name(&self) -> &str {
        "context-test"
    }

    fn fills(&self, slot: &str) -> bool {
        slot == "view:context"
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        input: &Input<'_>,
        width: u16,
        builtin: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        if let Input::View(view) = input {
            self.inputs.borrow_mut().push(view.value.clone());
        }
        let rows = builtin(input, width);
        self.builtins.borrow_mut().push(
            rows.iter()
                .map(|row| row.iter().map(|span| span.text.as_str()).collect())
                .collect(),
        );
        if self.fail {
            Decision::Fail(Failure {
                kind: FailureKind::HookFailed,
                extension: self.name().to_owned(),
                message: "no".to_owned(),
            })
        } else {
            Decision::Draw {
                extension: self.name().to_owned(),
                lines: rows,
            }
        }
    }
}

#[test]
fn a_redraw_of_tool_results_decodes_only_the_results_on_screen() {
    let app = tool_results_app(40);
    // The first draw at a width counts every result's rows.
    crate::context_view::reset_stored_content_decodes();
    let first = drawn(&app);
    let counted = crate::context_view::stored_content_decodes();
    assert!(counted > 40, "{counted}");

    crate::context_view::reset_stored_content_decodes();
    let second = drawn(&app);
    let shown = crate::context_view::stored_content_decodes();
    assert_eq!(first, second);
    // Each result's body is taller than the 24-row screen leaves after
    // the first, so two results reach the window at most.
    assert!((1..=2).contains(&shown), "{shown}");
    // "result 10" is a byte longer than "result 9", so it is largest first.
    assert!(drawn_text(&app).contains("result 10"));
}

#[test]
fn a_view_context_renderer_gets_every_result_and_every_builtin_row() {
    let mut app = tool_results_app(5);
    let renderer = Rc::new(ContextRenderer::default());
    app.install_renderer(renderer.clone());
    drawn(&app);

    let inputs = renderer.inputs.borrow();
    let history = inputs[0]["results_history"].as_array().unwrap();
    assert_eq!(history.len(), 5);
    for (at, result) in history.iter().enumerate() {
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with(&format!("result {at}\n")), "{text}");
    }
    let builtins = renderer.builtins.borrow();
    assert!(builtins[0].iter().all(|row| !row.is_empty()));
    for at in 0..5 {
        let body = format!("result {at}");
        assert!(builtins[0].iter().any(|row| row.trim() == body), "{at}");
    }
}

#[test]
fn a_scrolled_view_context_renderer_gets_every_builtin_row() {
    let mut app = tool_results_app(5);
    let rows = app.session_view_screen(80).unwrap().rows.len();
    let Some(super::super::session_views::Open::Context(list)) = app.session_views.open.as_mut()
    else {
        panic!("context view is open");
    };
    list.wheel(false, rows, 24, 30);
    assert!(list.top() > 0);

    let renderer = Rc::new(ContextRenderer::default());
    app.install_renderer(renderer.clone());
    drawn(&app);

    let builtins = renderer.builtins.borrow();
    assert_eq!(builtins.len(), 1);
    assert!(builtins[0].iter().all(|row| !row.is_empty()));
    for at in 0..5 {
        let body = format!("result {at}");
        assert!(builtins[0].iter().any(|row| row.trim() == body), "{at}");
    }
}

#[test]
fn a_failing_view_context_renderer_leaves_the_builtin_page() {
    let mut app = tool_results_app(5);
    let built = drawn(&app);
    let renderer = Rc::new(ContextRenderer {
        fail: true,
        ..ContextRenderer::default()
    });
    app.install_renderer(renderer.clone());
    assert_eq!(drawn(&app), built);
    assert_eq!(renderer.inputs.borrow().len(), 1);
    assert_eq!(drawn(&app), built);
}
