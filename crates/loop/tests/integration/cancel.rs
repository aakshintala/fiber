//! Cancelling a running turn (`docs/architecture.md`, "Cancellation"): the
//! signal ends the turn `interrupted`, and queued steering starts the next
//! turn at once.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code, helpers included"
)]

use crate::support;

use std::sync::Arc;

use contract::ErrorCode;
use contract::commands::{Reply, ReplyAnswer};
use contract::events::{Decision, EventKind, TurnOutcome};

use fakes::Deadline;
use support::{
    DEADLINE, Gate, Script, Session, Tap, TestTool, completed, delivery, kinds, paris, shell,
    steer, text_all, tool_call_reply,
};

#[test]
fn cancel_mid_stream_writes_no_completion_and_ends_interrupted() {
    let (mut session, blocking) = Session::blocking(vec![steer("next")]);
    session.inbox.send(delivery("hi")).unwrap();
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| session.turn());
        blocking.wait_started(fakes::Deadline::after(DEADLINE));
        assert!(cancel.cancel());
        assert_eq!(turn.join().unwrap(), Some(TurnOutcome::Interrupted));
    });
    let lines = session.lines();
    // No `assistant_message_completed`, and nothing after the turn but its
    // interrupted end: the steer is still waiting in the inbox.
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &([
            "session_started",
            "preamble_built",
            "opening_message",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "usage_recorded",
            "turn_completed",
        ]
        .map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &(kinds(&lines)),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
    // The steer queued before the cancel starts the next turn at once, as
    // its `turn_started` input.
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let next = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&next)),
        &([
            "turn_started",
            "step_started",
            "assistant_message_started",
            "text_completed",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ]
        .map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let started = next
        .iter()
        .find(|l| l.kind() == EventKind::TurnStarted)
        .unwrap();
    let input: Vec<&str> = started.payload["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["content"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(input, ["next"]);
}

#[test]
fn a_cancel_landing_between_steps_sends_no_request() {
    let gate = Arc::new(Gate::default());
    let mut tool = TestTool::reads("get_weather", "Sunny.");
    tool.script = vec![Script::Wait(Arc::clone(&gate))];
    let tool = Arc::new(tool);
    let mut session = Session::with_tools(
        vec![
            tool_call_reply("", &["get_weather"]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![tool],
    );
    session.inbox.send(delivery("hi")).unwrap();
    let tap = Tap::new(&session.log);
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| session.turn());
        // The tool started its call, so the turn is armed: the cancel
        // lands while the step runs, before the next step's request.
        tap.wait_for("tool_call_started");
        assert!(cancel.cancel());
        gate.open();
        assert_eq!(turn.join().unwrap(), Some(TurnOutcome::Interrupted));
    });
    gate.check("tool");
    // The cancelled turn never sent its second request.
    assert_eq!(session.requests().len(), 1);
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_started",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.kind() == EventKind::AssistantMessageStarted)
            .count(),
        1
    );
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

use contract::events::{Event, Progress};
use contract::inbox::{Ack, Delivery};
use contract::rules::{Rule, RuleDecision, StandingRules};
use contract::shapes::Failure;

fn standing(tool: &str, decision: RuleDecision, prefix: &str) -> StandingRules {
    StandingRules {
        global: vec![Rule {
            decision,
            tool: tool.into(),
            prefix: prefix.into(),
            added: None,
            session_id: None,
        }],
        project: Vec::new(),
    }
}

#[test]
fn a_running_call_completes_cancelled_and_a_denied_call_behind_it_does_too() {
    let mut slow = TestTool::reads("slow", "Slow done.");
    slow.script = vec![
        Script::Emit(Box::new(Event::ToolCallDelta(Progress {
            text: Some("working".into()),
            details: None,
        }))),
        Script::WaitCancel,
    ];
    let slow = Arc::new(slow);
    let blocked = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("slow", paris()), ("shell", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![
            slow.clone() as Arc<dyn contract::tool::Tool>,
            blocked.clone() as _,
        ],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Deny, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let tap = Tap::new(&session.log);
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| session.turn());
        tap.wait_for("tool_call_started");
        assert!(cancel.cancel());
        assert_eq!(turn.join().unwrap(), Some(TurnOutcome::Interrupted));
    });
    // The tool saw the cancel: it waited on the signal itself.
    assert!(slow.cancelled.lock().unwrap().contains(&true));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
            ],
            &[
                "tool_call_delta",
                "tool_call_completed",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let done = completed(&lines);
    assert_eq!(done.len(), 2);
    // The running call carries its tool's own content, with no error.
    assert_eq!(done[0].payload["status"], "cancelled");
    assert_eq!(text_all(done[0]), "Slow done.");
    assert!(
        done[0]
            .payload
            .get("error")
            .is_none_or(serde_json::Value::is_null)
    );
    // No delta follows its completion: the flush went out before it.
    let slow_id = done[0].action_id.clone().unwrap();
    let at = lines.iter().position(|l| l == done[0]).unwrap();
    assert!(
        lines[at..]
            .iter()
            .filter(|l| l.kind() == EventKind::ToolCallDelta)
            .all(|l| l.action_id.as_ref() != Some(&slow_id))
    );
    // The denied call behind it completes cancelled, and its deny line stays.
    assert_eq!(done[1].payload["status"], "cancelled");
    let resolved: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "standing_rule");
    assert_eq!(resolved[0].action_id, done[1].action_id);
    // Neither denied call started, and the turn ends interrupted.
    assert!(blocked.ran.lock().unwrap().is_empty());
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_call_returning_an_error_after_cancel_keeps_failed() {
    let gate = Arc::new(Gate::default());
    let mut tool = TestTool::failing("brittle", ErrorCode::ToolError);
    tool.script = vec![Script::Wait(Arc::clone(&gate))];
    let tool = Arc::new(tool);
    let mut session = Session::with_tools(
        vec![support::calls_reply("", &[("brittle", paris())])],
        None,
        vec![tool as Arc<dyn contract::tool::Tool>],
    );
    session.inbox.send(delivery("hi")).unwrap();
    let tap = Tap::new(&session.log);
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| session.turn());
        tap.wait_for("tool_call_started");
        assert!(cancel.cancel());
        gate.open();
        assert_eq!(turn.join().unwrap(), Some(TurnOutcome::Interrupted));
    });
    gate.check("brittle");
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_started",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let done = completed(&lines);
    assert_eq!(done.len(), 1);
    // An error is never cancelled: the failure and its code stay.
    assert_eq!(done[0].payload["status"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "tool_error");
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_pending_approval_is_denied_by_cancel_and_later_calls_never_start() {
    let ask = shell(Some("npm publish"), None);
    let later = Arc::new(TestTool::reads("later", "Later."));
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("shell", paris()), ("later", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![
            ask.clone() as Arc<dyn contract::tool::Tool>,
            later.clone() as _,
        ],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let answered = support::on_request(&session, move |_| {
        // As the door does: the cancel first, then the wake.
        assert!(cancel.cancel());
        inbox.send(Delivery::Cancelled).unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    answered.join().unwrap();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_requested",
                "permission_resolved",
            ],
            &["tool_call_completed", "tool_call_completed"],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let requested: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionRequested)
        .collect();
    assert_eq!(requested.len(), 1);
    let request_id = requested[0].payload["request_id"].clone();
    let resolved: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    // A turn cancel names itself in the denial's reason, as a close does
    // (`docs/events.md`, `permission_resolved`).
    assert_eq!(
        resolved[0].payload["reason"],
        "The turn was cancelled while waiting for an answer."
    );
    assert_eq!(resolved[0].payload["request_id"], request_id);
    let done = completed(&lines);
    assert_eq!(done.len(), 2);
    assert_eq!(done[0].payload["status"], "cancelled");
    // The call after it never started: cancelled, with no permission lines.
    assert_eq!(done[1].payload["status"], "cancelled");
    assert_eq!(text_all(done[1]), "Cancelled before it ran.");
    assert!(
        lines
            .iter()
            .filter(|l| l.kind() == EventKind::ToolCallStarted)
            .count()
            == 0
    );
    assert!(ask.ran.lock().unwrap().is_empty());
    assert!(later.ran.lock().unwrap().is_empty());
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_cancelled_review_completes_cancelled() {
    let tool = shell(Some("rm -rf /tmp/vital"), None);
    let mut session = Session::with_tools(
        vec![support::calls_reply("", &[("shell", paris())])],
        None,
        vec![tool as Arc<dyn contract::tool::Tool>],
    );
    let review_blocking = Arc::new(fakes::BlockingProvider::default());
    let looped = session.looped.take().unwrap().reviewer(
        Ok(r#loop::Reviewer {
            provider: review_blocking.clone() as Arc<dyn contract::provider::Provider>,
            model: r#loop::Model {
                reference: support::REVIEWER_MODEL.into(),
                cost: None,
                subscription: false,
            },
            cache_lifetime: contract::events::CacheLifetime::OneHour,
            reviewer_history_cutting: true,
            context_window: fakes::CONTEXT_WINDOW,
            thinking_levels: Vec::new(),
        }),
        r#loop::BlockLimits::default(),
    );
    session.looped = Some(looped);
    session.inbox.send(delivery("hi")).unwrap();
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| session.turn());
        review_blocking.wait_started(fakes::Deadline::after(DEADLINE));
        assert!(cancel.cancel());
        assert_eq!(turn.join().unwrap(), Some(TurnOutcome::Interrupted));
    });
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "usage_recorded",
                "permission_resolved",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The review keeps its resolved line, decided by the cancel.
    let resolved: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert_eq!(resolved[0].payload.get("effects"), None);
    // Its completion is cancelled, not denied, and nothing ran.
    let done = completed(&lines);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "cancelled");
    assert!(lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted));
    assert_eq!(session.requests().len(), 1);
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn an_approved_call_cancelled_while_a_later_call_waits_never_starts() {
    let fast = Arc::new(TestTool::reads("fast", "Fast done."));
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![support::calls_reply(
            "",
            &[("fast", paris()), ("shell", paris())],
        )],
        None,
        vec![
            fast.clone() as Arc<dyn contract::tool::Tool>,
            ask.clone() as _,
        ],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let answered = support::on_request(&session, move |_| {
        // The first call is already approved; the cancel lands while the
        // second waits for its answer.
        assert!(cancel.cancel());
        inbox.send(Delivery::Cancelled).unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    answered.join().unwrap();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_requested",
                "permission_resolved",
            ],
            &["tool_call_completed", "tool_call_completed"],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The approved call never started: no `tool_call_started`, and neither
    // tool ran.
    assert!(lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted));
    assert!(fast.ran.lock().unwrap().is_empty());
    assert!(ask.ran.lock().unwrap().is_empty());
    let done = completed(&lines);
    assert_eq!(done.len(), 2);
    assert!(done.iter().all(|l| l.payload["status"] == "cancelled"));
    assert_eq!(text_all(done[0]), "Cancelled before it ran.");
    // The waiting call keeps its deny-by-cancel line.
    let resolved: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_reply_queued_ahead_of_the_cancel_wake_is_rejected() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![support::calls_reply("", &[("shell", paris())])],
        None,
        vec![ask.clone() as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let (rejected, waiting) = std::sync::mpsc::channel();
    let answered = support::on_request(&session, move |request_id| {
        // The cancel has already landed when the person's reply arrives
        // ahead of the wake, so the reply answers nothing.
        assert!(cancel.cancel());
        inbox
            .send(Delivery::Reply(
                Reply {
                    request_id,
                    answer: ReplyAnswer::Approval {
                        decision: Decision::Allow,
                        feedback: None,
                        remember: None,
                    },
                },
                Ack(Box::new(move |answer| {
                    rejected
                        .send(
                            answer
                                .err()
                                .map(|rejection| (rejection.code, rejection.message)),
                        )
                        .unwrap();
                })),
            ))
            .unwrap();
        inbox.send(Delivery::Cancelled).unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    answered.join().unwrap();
    // Even the allow was rejected stale: the request was already over.
    let (code, message) = Deadline::after(DEADLINE)
        .recv(&waiting)
        .expect("the reply's answer")
        .expect("the reply was rejected");
    assert_eq!(code, ErrorCode::StaleRequest);
    assert_eq!(message, "That request is no longer pending.");
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_requested",
                "permission_resolved",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The approval resolved deny by cancel, the call never ran, and the
    // turn ends interrupted.
    let resolved: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    let done = completed(&lines);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "cancelled");
    assert!(ask.ran.lock().unwrap().is_empty());
    assert!(lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted));
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_cancel_after_the_last_reply_interrupts_the_turn() {
    let mut session = Session::cancelling_after_reply(vec![fakes::Scripted::text("Done.")], 1);
    session.inbox.send(delivery("hi")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    assert_eq!(session.requests().len(), 1);
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_cancel_after_a_failed_reply_leaves_the_turn_failed() {
    let mut session = Session::cancelling_after_reply(
        vec![fakes::Scripted::failed(Failure {
            code: ErrorCode::ToolError,
            message: "It broke.".into(),
            retry_after_ms: None,
            provider: None,
        })],
        1,
    );
    session.inbox.send(delivery("hi")).unwrap();
    // A failed turn stays failed: the cancel never turns it interrupted.
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &([
            "session_started",
            "preamble_built",
            "opening_message",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ]
        .map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &(kinds(&lines)),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let last = lines.last().unwrap();
    assert_eq!(last.payload["outcome"], "failed");
    assert_eq!(last.payload["error"]["code"], "tool_error");
}

#[test]
fn a_stale_cancel_wake_does_not_end_a_later_approval() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("shell", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![ask.clone() as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let answered = support::on_request(&session, move |request_id| {
        // A wake from an earlier turn's cancel, queued ahead of the reply
        // with no cancel behind it: the wait goes on.
        inbox.send(Delivery::Cancelled).unwrap();
        inbox
            .send(Delivery::Reply(
                Reply {
                    request_id,
                    answer: ReplyAnswer::Approval {
                        decision: Decision::Allow,
                        feedback: None,
                        remember: None,
                    },
                },
                support::ignore(),
            ))
            .unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    answered.join().unwrap();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_requested",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The person's reply still decided: allowed by the person, and the
    // call ran.
    let resolved: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decision"], "allow");
    assert_eq!(resolved[0].payload["decided_by"], "person");
    let done = completed(&lines);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "completed");
    assert_eq!(ask.ran.lock().unwrap().len(), 1);
    assert_eq!(lines.last().unwrap().payload["outcome"], "completed");
}

#[test]
fn kept_steering_starts_the_next_turn_without_waiting() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("shell", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![ask.clone() as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let answered = support::on_request(&session, move |_| {
        // Held during the approval wait, then the cancel ends the turn
        // with the steer still queued.
        inbox.send(steer("next")).unwrap();
        assert!(cancel.cancel());
        inbox.send(Delivery::Cancelled).unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    answered.join().unwrap();
    let first = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&first),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_requested",
                "steering_queue",
                "permission_resolved",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&first),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The kept steer starts the next turn at once, with nothing new sent:
    // the inbox is empty, so waiting on it would hang the turn instead.
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &([
            "steering_queue",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "assistant_message_delta",
            "assistant_message_delta",
            "text_completed",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ]
        .map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let started = lines
        .iter()
        .find(|l| l.kind() == EventKind::TurnStarted)
        .unwrap();
    let input: Vec<&str> = started.payload["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["content"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(input, ["next"]);
    // The queue drained into the turn: the last queue line is empty.
    let queues: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::SteeringQueue)
        .collect();
    assert!(!queues.is_empty());
    assert_eq!(
        queues.last().unwrap().payload["messages"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn a_reply_after_turn_completed_is_stale_and_logs_nothing() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![support::calls_reply("", &[("shell", paris())])],
        None,
        vec![ask as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let (request, request_rx) = std::sync::mpsc::channel();
    let answered = support::on_request(&session, move |request_id| {
        request.send(request_id).unwrap();
        assert!(cancel.cancel());
        inbox.send(Delivery::Cancelled).unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    answered.join().unwrap();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_requested",
                "permission_resolved",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let request_id = Deadline::after(DEADLINE)
        .recv(&request_rx)
        .expect("the request id");
    let before = log::read(&session.dir).unwrap().len();
    let (rejected, waiting) = std::sync::mpsc::channel();
    session
        .inbox
        .send(Delivery::Reply(
            Reply {
                request_id,
                answer: ReplyAnswer::Approval {
                    decision: Decision::Allow,
                    feedback: None,
                    remember: None,
                },
            },
            Ack(Box::new(move |answer| {
                rejected
                    .send(answer.err().map(|rejection| rejection.code))
                    .unwrap();
            })),
        ))
        .unwrap();
    session
        .inbox
        .send(Delivery::Close(support::ignore()))
        .unwrap();
    assert_eq!(session.turn(), None);
    assert_eq!(
        Deadline::after(DEADLINE)
            .recv(&waiting)
            .expect("the reply was answered"),
        Some(ErrorCode::StaleRequest)
    );
    let after = log::read(&session.dir).unwrap();
    assert_eq!(after.len(), before, "a stale reply logs nothing");
    assert_eq!(after.last().unwrap().kind(), EventKind::TurnCompleted);
}

#[test]
fn a_kept_steer_with_a_clean_inbox_starts_the_next_turn_without_blocking() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("shell", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![ask.clone() as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let answered = support::on_request(&session, move |_| {
        // The cancel first, then the steer: the wait wakes on the steer
        // with the signal already set, so it is kept and no wake (and no
        // stale delivery) remains in the inbox.
        assert!(cancel.cancel());
        inbox.send(steer("next")).unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    answered.join().unwrap();
    let first = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&first),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_requested",
                "steering_queue",
                "permission_resolved",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&first),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The inbox is empty with its sender alive, so a `wait_for_turn` that
    // blocked would hang: `Session::turn` fails at `DEADLINE` instead.
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &([
            "steering_queue",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "assistant_message_delta",
            "assistant_message_delta",
            "text_completed",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ]
        .map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let started = lines
        .iter()
        .find(|l| l.kind() == EventKind::TurnStarted)
        .unwrap();
    let input: Vec<&str> = started.payload["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["content"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(input, ["next"]);
}

#[test]
fn a_shutdown_mid_stream_ends_the_turn_interrupted_and_starts_no_other() {
    let (mut session, blocking) = Session::blocking(vec![steer("next")]);
    session.inbox.send(delivery("hi")).unwrap();
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| session.turn());
        blocking.wait_started(fakes::Deadline::after(DEADLINE));
        cancel.shutdown(143);
        assert_eq!(turn.join().unwrap(), Some(TurnOutcome::Interrupted));
    });
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &([
            "session_started",
            "preamble_built",
            "opening_message",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "usage_recorded",
            "turn_completed",
        ]
        .map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &(kinds(&lines)),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
    // The steer that arrived during the call starts no turn.
    assert_eq!(session.turn(), None);
    let written = log::read(&session.dir).unwrap();
    assert_eq!(written.last().unwrap().kind(), EventKind::TurnCompleted);
}

#[test]
fn a_shutdown_during_an_approval_wait_leaves_the_request_pending() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("shell", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![ask.clone() as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let asked = support::on_request(&session, move |_| {
        // As the door's stopper does: the shutdown, then the wake.
        cancel.shutdown(143);
        inbox.send(Delivery::Cancelled).unwrap();
    });
    // The wait ends as the idle delay ends it: no turn outcome.
    assert_eq!(session.turn(), None);
    asked.join().unwrap();
    let lines: Vec<contract::Envelope> = log::read(&session.dir)
        .unwrap()
        .into_iter()
        .filter(contract::Envelope::is_durable)
        .collect();
    let kinds = kinds(&lines);
    assert_eq!(kinds.last(), Some(&EventKind::PermissionRequested));
    assert!(!kinds.contains(&EventKind::PermissionResolved));
    assert!(!kinds.contains(&EventKind::ToolCallCompleted));
    assert!(!kinds.contains(&EventKind::TurnCompleted));
    assert!(ask.ran.lock().unwrap().is_empty());
    let request_id = lines.last().unwrap().payload["request_id"].clone();

    let written = r#loop::fiber_exited(
        &session.log,
        session.looped.as_ref().unwrap().summary(),
        Ok(()),
        true,
        Some(143),
    )
    .unwrap();
    assert_eq!(written.code, 143);
    let exited = log::read(&session.dir).unwrap().pop().unwrap();
    assert_eq!(exited.payload["suspended_on"], request_id);
    assert_eq!(exited.payload["exit_code"], 143);
}

/// An allow of `request_id` whose ack reports on `answers` whether it was
/// accepted, then runs `then`.
fn allow_then(
    request_id: contract::RequestId,
    answers: std::sync::mpsc::Sender<bool>,
    then: impl FnOnce() + Send + 'static,
) -> Delivery {
    Delivery::Reply(
        Reply {
            request_id,
            answer: ReplyAnswer::Approval {
                decision: Decision::Allow,
                feedback: None,
                remember: None,
            },
        },
        Ack(Box::new(move |answer| {
            answers.send(answer.is_ok()).unwrap();
            then();
        })),
    )
}

#[test]
fn a_reply_taken_before_the_shutdown_stands_and_the_call_never_runs() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("shell", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![ask.clone() as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let (answers, answered) = std::sync::mpsc::channel();
    let asked = support::on_request(&session, move |request_id| {
        // The shutdown lands as the reply is applied: after the wait's one
        // read of the signal found it live.
        inbox
            .send(allow_then(request_id, answers, move || {
                cancel.shutdown(143);
            }))
            .unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    asked.join().unwrap();
    assert!(
        Deadline::after(DEADLINE)
            .recv(&answered)
            .expect("the reply's answer"),
        "the reply was accepted"
    );
    let lines = session.lines();
    let resolved: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decision"], "allow");
    assert_eq!(resolved[0].payload["decided_by"], "person");
    let done = completed(&lines);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "cancelled");
    assert_eq!(text_all(done[0]), "");
    assert_eq!(done[0].payload.get("artifact"), None);
    assert!(lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted));
    assert!(ask.ran.lock().unwrap().is_empty());
    assert_eq!(lines.last().unwrap().kind(), EventKind::TurnCompleted);
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");

    let written = r#loop::fiber_exited(
        &session.log,
        session.looped.as_ref().unwrap().summary(),
        Ok(()),
        true,
        Some(143),
    )
    .unwrap();
    assert_eq!(written.code, 143);
    let exited = log::read(&session.dir).unwrap().pop().unwrap();
    assert_eq!(exited.kind(), EventKind::FiberExited);
    assert!(exited.payload.get("suspended_on").is_none());
}

#[test]
fn a_reply_taken_before_a_cancel_keeps_its_text() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("shell", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![ask.clone() as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let (answers, answered) = std::sync::mpsc::channel();
    let asked = support::on_request(&session, move |request_id| {
        // An ordinary cancel lands as the reply is applied: after the
        // wait's one read of the signal found it live.
        inbox
            .send(allow_then(request_id, answers, move || {
                assert!(cancel.cancel());
            }))
            .unwrap();
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    asked.join().unwrap();
    assert!(
        Deadline::after(DEADLINE)
            .recv(&answered)
            .expect("the reply's answer"),
        "the reply was accepted"
    );
    let lines = session.lines();
    let done = completed(&lines);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "cancelled");
    assert_eq!(text_all(done[0]), "Cancelled before it ran.");
    assert!(lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted));
    assert!(ask.ran.lock().unwrap().is_empty());
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_reply_sent_after_the_shutdown_is_never_applied() {
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("shell", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![ask.clone() as Arc<dyn contract::tool::Tool>],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.inbox.send(delivery("hi")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let (answers, answered) = std::sync::mpsc::channel();
    let asked = support::on_request(&session, move |request_id| {
        // As the door's stopper does, then the person's reply, last.
        cancel.shutdown(143);
        inbox.send(Delivery::Cancelled).unwrap();
        inbox.send(allow_then(request_id, answers, || {})).unwrap();
    });
    assert_eq!(session.turn(), None);
    asked.join().unwrap();
    // The settle may reject the reply `stale_request`; nothing accepts it.
    assert_ne!(answered.try_recv(), Ok(true), "the reply was not accepted");
    let lines: Vec<contract::Envelope> = log::read(&session.dir)
        .unwrap()
        .into_iter()
        .filter(contract::Envelope::is_durable)
        .collect();
    let kinds = kinds(&lines);
    assert_eq!(kinds.last(), Some(&EventKind::PermissionRequested));
    assert!(!kinds.contains(&EventKind::PermissionResolved));
    assert!(!kinds.contains(&EventKind::TurnCompleted));
    assert!(ask.ran.lock().unwrap().is_empty());
    let request_id = lines.last().unwrap().payload["request_id"].clone();

    let written = r#loop::fiber_exited(
        &session.log,
        session.looped.as_ref().unwrap().summary(),
        Ok(()),
        true,
        Some(143),
    )
    .unwrap();
    assert_eq!(written.code, 143);
    let exited = log::read(&session.dir).unwrap().pop().unwrap();
    assert_eq!(exited.payload["suspended_on"], request_id);
}

#[test]
fn a_cancel_after_one_result_is_written_keeps_it_and_cancels_the_running_call() {
    let gate = Arc::new(Gate::default());
    let fast = Arc::new(TestTool::reads("fast", "Fast done."));
    let mut held = TestTool::reads("held", "Held done.");
    held.script = vec![Script::Wait(Arc::clone(&gate))];
    let held = Arc::new(held);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("fast", paris()), ("held", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![
            fast.clone() as Arc<dyn contract::tool::Tool>,
            held.clone() as _,
        ],
    );
    session.inbox.send(delivery("hi")).unwrap();
    let tap = Tap::new(&session.log);
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| session.turn());
        // Fast runs straight through, so the first completion can only
        // be its own: the written result the cancel must keep.
        tap.wait_for("tool_call_completed");
        assert!(cancel.cancel());
        gate.open();
        assert_eq!(turn.join().unwrap(), Some(TurnOutcome::Interrupted));
    });
    gate.check("held");
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_started",
                "tool_call_started",
            ],
            &["tool_call_completed", "tool_call_completed"],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The written result stays completed with its own text; the running
    // call ends cancelled, carrying its tool's content too.
    let done = completed(&lines);
    assert_eq!(done.len(), 2);
    assert_eq!(done[0].payload["status"], "completed");
    assert_eq!(text_all(done[0]), "Fast done.");
    assert_eq!(done[1].payload["status"], "cancelled");
    assert_eq!(text_all(done[1]), "Held done.");
    for line in &done {
        assert!(
            line.payload
                .get("error")
                .is_none_or(serde_json::Value::is_null)
        );
    }
    assert_eq!(session.requests().len(), 1);
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_result_held_behind_a_running_call_completes_cancelled_with_its_content() {
    let gate = Arc::new(Gate::default());
    let quick_gate = Arc::new(Gate::default());
    let mut held = TestTool::reads("held", "Held done.");
    held.script = vec![Script::Wait(Arc::clone(&gate))];
    let held = Arc::new(held);
    let mut quick = TestTool::reads("quick", "Quick done.");
    quick.script = vec![
        Script::Emit(Box::new(Event::ToolCallDelta(Progress {
            text: Some("quick started".into()),
            details: None,
        }))),
        Script::Wait(Arc::clone(&quick_gate)),
        Script::Emit(Box::new(Event::ToolCallDelta(Progress {
            text: Some("quick finished".into()),
            details: None,
        }))),
    ];
    let quick = Arc::new(quick);
    let mut session = Session::with_tools(
        vec![
            support::calls_reply("", &[("held", paris()), ("quick", paris())]),
            fakes::Scripted::text("Done."),
        ],
        None,
        vec![
            held.clone() as Arc<dyn contract::tool::Tool>,
            quick.clone() as _,
        ],
    );
    session.inbox.send(delivery("hi")).unwrap();
    let tap = Tap::new(&session.log);
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| session.turn());
        tap.wait_for_delta("quick started");
        quick_gate.open();
        // The paced second delta is flushed only once its tool has
        // returned, so this line proves quick returned while held back.
        tap.wait_for_delta("quick finished");
        assert!(cancel.cancel());
        gate.open();
        assert_eq!(turn.join().unwrap(), Some(TurnOutcome::Interrupted));
    });
    gate.check("held");
    quick_gate.check("quick");
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_started",
                "tool_call_started",
            ],
            &[
                "tool_call_delta",
                "tool_call_delta",
                "tool_call_completed",
                "tool_call_completed",
            ],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // Both calls ran, both were cancelled, and each keeps its tool's
    // own content: even the call that had already returned.
    let done = completed(&lines);
    assert_eq!(done.len(), 2);
    assert_eq!(done[0].payload["status"], "cancelled");
    assert_eq!(text_all(done[0]), "Held done.");
    assert_eq!(done[1].payload["status"], "cancelled");
    assert_eq!(text_all(done[1]), "Quick done.");
    // Both deltas are quick's, in emit order, and both precede its
    // completion: nothing from it follows.
    let requested: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallRequested)
        .collect();
    let quick_id = requested[1].action_id.clone();
    let deltas: Vec<&contract::Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallDelta)
        .collect();
    assert_eq!(deltas.len(), 2);
    assert!(deltas.iter().all(|l| l.action_id == quick_id));
    assert_eq!(deltas[0].payload["text"], "quick started");
    assert_eq!(deltas[1].payload["text"], "quick finished");
    let at = lines.iter().position(|l| l == done[1]).unwrap();
    let first = lines.iter().position(|l| l == deltas[0]).unwrap();
    let second = lines.iter().position(|l| l == deltas[1]).unwrap();
    assert!(first < second && second < at);
    assert!(
        lines[at..]
            .iter()
            .filter(|l| l.kind() == EventKind::ToolCallDelta)
            .all(|l| l.action_id.as_ref() != quick_id.as_ref())
    );
    assert_eq!(session.requests().len(), 1);
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

#[test]
fn a_cancel_as_the_next_request_is_made_keeps_the_written_result() {
    let fast = Arc::new(TestTool::reads("fast", "Fast done."));
    let mut session = Session::cancelling_at_call(
        vec![
            support::calls_reply("", &[("fast", paris())]),
            fakes::Scripted::text("Never sent."),
        ],
        2,
        vec![fast as Arc<dyn contract::tool::Tool>],
    );
    session.inbox.send(delivery("hi")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_started",
                "tool_call_completed",
            ],
            support::STEP,
            &["assistant_message_started", "usage_recorded"],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The step's only result was written before the cancel, so it stays
    // completed with its own text: one completion, nothing cancelled.
    let done = completed(&lines);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "completed");
    assert_eq!(text_all(done[0]), "Fast done.");
    // The next step's request was made, then cancelled: two requests,
    // and the turn ends interrupted.
    assert_eq!(session.requests().len(), 2);
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}
