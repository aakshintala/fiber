//! Step 7 through the loop's public API (`docs/permissions.md`, "The
//! reviewer"): the two stages, failures, counting and escalation, with a
//! scripted reviewer on the provider seam.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use crate::support;

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use contract::commands::{Remember, RememberScope, Reply, ReplyAnswer};
use contract::events::{CacheLifetime, Decision, EventKind, TurnOutcome};
use contract::inbox::Delivery;
use contract::provider::{CallError, Input, ModelRequest, ToolChoiceSupport};
use contract::rules::{Rule, RuleDecision, StandingRules};
use contract::shapes::{Effect, Failure};
use contract::tool::Tool;
use contract::{Envelope, ErrorCode, ThinkingLevel};
use fakes::Deadline;
use fakes::{Scripted, ScriptedProvider};
use serde_json::{Value, json};

use support::{
    CountingHooks, REVIEWER_MODEL, Session, TestTool, allow, calls_reply, completed, delivery,
    deny, ignore, kinds, on_request, paris, reply_delivery, shell, spawn_run, text_first,
};

/// Sends "go", runs one turn, and returns its lines.
fn go(session: &mut Session) -> Vec<Envelope> {
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    session.lines()
}

#[test]
fn second_stage_keeps_later_calls_complete_after_a_reask() {
    let tool = shell(Some("later-effects-marker"), None);
    let marker = "middle-arguments-marker";
    let arguments = json!({"city": format!("{}{}{}", "x".repeat(4000), marker, "y".repeat(4000))});
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", arguments)]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![
        Scripted::text("unreadable"),
        Scripted::text("check"),
        Scripted::text("check"),
        Scripted::text("first reason\nallow"),
        Scripted::text("second reason\nallow"),
    ]);
    let _lines = go(&mut session);
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 5);
    assert!(
        requests[1]
            .conversation
            .iter()
            .any(|input| format!("{input:?}").contains(marker)),
        "the later first-stage request contains its complete arguments"
    );
    assert_eq!(requests[1].conversation.len(), 7);
    assert_eq!(requests[2].conversation.len(), 7);
    assert_eq!(requests[3].conversation.len(), 9);
    assert_eq!(requests[4].conversation.len(), 14);
    let later = &requests[requests.len() - 1].conversation;
    let text = later
        .iter()
        .map(|input| format!("{input:?}"))
        .collect::<String>();
    assert!(
        text.contains(marker),
        "later second-stage request is missing the middle of its arguments"
    );
    let call_at = later
        .iter()
        .position(|input| format!("{input:?}").contains(marker))
        .unwrap();
    assert!(
        user_text(&later[call_at + 1]).contains("Declared effects: {\"effects\":[\"executes\"]"),
        "later second-stage request is missing its declared effects"
    );
    assert_eq!(tool.ran().len(), 2);
}

fn line<'a>(lines: &'a [Envelope], kind: &str) -> &'a Envelope {
    lines
        .iter()
        .find(|l| l.kind() == EventKind::from_name(kind))
        .unwrap()
}

fn usages(lines: &[Envelope]) -> Vec<&Envelope> {
    lines
        .iter()
        .filter(|l| l.kind() == EventKind::UsageRecorded)
        .collect()
}

/// The full event-kind multiset of a first turn whose first reply calls once
/// with no text and whose second says "Done.", with `middle` in place of
/// the decision lines and `reviews` reviewer `usage_recorded` lines after
/// the reply's own.
fn kinds_with(middle: &[&str], reviews: usize) -> Vec<EventKind> {
    let mut kinds = vec![
        EventKind::from_name("session_started"),
        EventKind::from_name("preamble_built"),
        EventKind::from_name("opening_message"),
    ];
    kinds.extend(kinds_next(middle, reviews));
    kinds
}

/// As [`kinds_with`], for a turn after the first: no `session_started`.
fn kinds_next(middle: &[&str], reviews: usize) -> Vec<EventKind> {
    let mut kinds = vec![
        "turn_started",
        "step_started",
        "assistant_message_started",
        "assistant_message_delta",
        "tool_call_arguments_delta",
        "tool_call_requested",
        "usage_recorded",
        "assistant_message_completed",
    ];
    kinds.extend(vec!["usage_recorded"; reviews]);
    kinds.extend(middle.iter().copied());
    kinds.extend(
        [
            "step_started",
            "assistant_message_started",
            "assistant_message_delta",
            "assistant_message_delta",
            "text_completed",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ]
        .iter()
        .copied(),
    );
    kinds.into_iter().map(EventKind::from_name).collect()
}

/// One turn whose reply calls `shell` once, reviewed with `review`: the
/// session, the tool, the reviewer and the turn's lines.
fn reviewed_turn(
    review: Vec<Scripted>,
) -> (Session, Arc<TestTool>, Arc<ScriptedProvider>, Vec<Envelope>) {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(review);
    let lines = go(&mut session);
    (session, tool, reviewer, lines)
}

/// The line that states `session`'s own artifact folder to the reviewer.
fn own_artifacts(session: &Session) -> String {
    format!(
        "This session's own artifact folder, stated by Fiber: {}. Reading or searching inside it reads the agent's own earlier output, not another session's data. That covers the artifacts folder only. Block reading or searching this session's events.jsonl, or anything of a session with another id, unless the task plainly needs it: that is session data.",
        session.dir.join("artifacts").display()
    )
}

#[test]
fn a_resumed_session_states_its_own_artifact_folder_to_the_reviewer() {
    let tool = shell(None, None);
    let mut session =
        Session::with_tools(paired_turns(2), None, vec![tool.clone() as Arc<dyn Tool>]);
    let before = session.reviewer(vec![Scripted::text("allow")]);
    go(&mut session);
    session.resume(vec![tool]);
    let after = session.reviewer(vec![Scripted::text("allow")]);
    go(&mut session);

    for reviewer in [before, after] {
        let request = reviewer.requests().pop().unwrap();
        assert!(
            request.conversation.iter().any(|input| matches!(
                input,
                Input::User { text, .. }
                    if text.lines().any(|line| line == own_artifacts(&session))
            )),
            "{:?}",
            request.conversation
        );
    }
}

/// Turns of one reviewed `shell` call each, answered with "Done.".
fn paired_turns(turns: usize) -> Vec<Scripted> {
    let mut script = Vec::new();
    for _ in 0..turns {
        script.push(calls_reply("", &[("shell", paris())]));
        script.push(Scripted::text("Done."));
    }
    script
}

fn user_text(input: &Input) -> &str {
    match input {
        Input::User { text, .. } => text,
        Input::Assistant { .. }
        | Input::Reasoning { .. }
        | Input::ToolCall { .. }
        | Input::ToolResult { .. }
        | Input::ToolSearchResult { .. } => {
            panic!("not a user item: {input:?}")
        }
    }
}

#[test]
fn a_stage_1_allow_runs_the_call_with_one_token() {
    let (session, tool, reviewer, lines) = reviewed_turn(vec![Scripted::text("allow")]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 1})
    );
    assert_eq!(resolved.payload.get("reason"), None);
    assert!(!kinds(&lines).contains(&EventKind::PermissionRequested));
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "completed");
    assert_eq!(tool.ran().len(), 1);

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.thinking, None);
    assert_eq!(request.max_output_tokens, Some(4096));
    assert_eq!(request.previous_end, None);
    // The session's own provider never receives a reviewer request.
    assert_eq!(session.requests().len(), 2);

    let recorded = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect::<Vec<_>>();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].action_id, None);
    assert_eq!(recorded[0].payload["input_bytes"], 1000);
    assert!(recorded[0].payload.get("input_media").is_none());
    assert_eq!(usages(&lines).len(), 3);
}

/// A reviewer request asks for the reviewer's cache lifetime, the one
/// `cache.lifetime` resolves to for its model (`docs/prompt-cache.md`,
/// "Cache lifetime"), whatever the session's is.
#[test]
fn a_reviewer_request_carries_the_reviewers_cache_lifetime() {
    for lifetime in [CacheLifetime::FiveMinutes, CacheLifetime::OneHour] {
        let tool = shell(None, None);
        let mut session = Session::with_tools(
            vec![
                calls_reply("", &[("shell", paris())]),
                Scripted::text("Done."),
            ],
            None,
            vec![tool.clone() as Arc<dyn Tool>],
        );
        let reviewer = session.reviewer_cached(vec![Scripted::text("allow")], lifetime);
        session.inbox.send(delivery("run the tests")).unwrap();
        assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        let requests: Vec<ModelRequest> = reviewer.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].cache_lifetime, lifetime, "{lifetime:?}");
    }
}

#[test]
fn the_request_body_holds_only_what_the_reviewer_is_shown() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![Scripted::text("allow")]);
    session.inbox.send(delivery("run the tests")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let requests: Vec<ModelRequest> = reviewer.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert!(request.system_prompt.starts_with("## shared\n"));
    assert!(request.tools.is_empty());
    assert_eq!(request.tool_choice, "auto");
    assert_eq!(request.thinking, None);
    assert_eq!(request.cache_lifetime, CacheLifetime::OneHour);
    assert_eq!(request.cache_key, "s_05c85dd431fb8428:reviewer");
    assert_eq!(request.conversation.len(), 4);
    assert_eq!(
        user_text(&request.conversation[0]),
        "The person: run the tests"
    );
    assert_eq!(
        user_text(&request.conversation[1]),
        r#"Tool call: {"tool":"shell","arguments":{"city":"Paris"}}"#
    );
    assert_eq!(
        user_text(&request.conversation[2]),
        format!(
            "Call under review: the last tool call above, shell.\nDeclared effects: {{\"effects\":[\"executes\"],\"reversible\":true}}\nWorkspace root: {}\n{}",
            session.workspace.display(),
            own_artifacts(&session)
        )
    );
    assert!(user_text(&request.conversation[3]).starts_with("## first-pass\n"));
}

#[test]
fn a_check_then_an_allow_sends_two_requests_identical_up_to_the_stage() {
    let (session, tool, reviewer, lines) = reviewed_turn(vec![
        Scripted::text("check"),
        Scripted::text("looks fine\nallow"),
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    assert_eq!(resolved.payload["reason"], "looks fine");
    assert_eq!(tool.ran().len(), 1);

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].max_output_tokens, Some(4096));
    assert_eq!(requests[1].max_output_tokens, Some(32_768));
    for request in &requests {
        assert_eq!(request.thinking, None);
    }
    assert_eq!(requests[0].previous_end, None);
    // Item order and count: `docs/permissions.md`, "What it is shown", and
    // `docs/prompt-cache.md`, "Rules for other areas".
    assert_eq!(requests[0].conversation.len(), 4);
    assert_eq!(
        requests[1].previous_end,
        Some(requests[0].conversation.len())
    );
    assert_eq!(requests[1].conversation.len(), 6);
    assert_eq!(
        &requests[1].conversation[..requests[0].conversation.len()],
        &requests[0].conversation[..]
    );
    assert!(user_text(&requests[0].conversation[3]).starts_with("## first-pass\n"));
    assert!(user_text(&requests[1].conversation[4]).starts_with("## second-pass\n"));
    assert!(
        user_text(requests[1].conversation.last().unwrap())
            .starts_with("The reviewer must judge this")
    );
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn a_reason_first_second_stage_allows_at_the_loop_boundary() {
    let (_, tool, reviewer, lines) = reviewed_turn(vec![
        Scripted::text("check"),
        Scripted::text("— reason\nallow"),
    ]);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["reason"], "reason");
    assert_eq!(resolved.payload["reviewer"]["stage"], 2);
    assert_eq!(tool.ran().len(), 1);
    assert_eq!(reviewer.requests().len(), 2);
}

#[test]
fn an_old_verdict_first_second_stage_fails_closed_at_the_loop_boundary() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("block\n— reason"),
        Scripted::text("still unreadable"),
    ]);
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, deny(None))).unwrap()
    });
    let lines = go(&mut session);
    answered.join().unwrap();

    let requested = line(&lines, "permission_requested");
    assert_eq!(requested.payload["escalation"]["cause"], "reviewer_failed");
    assert_eq!(
        requested.payload["escalation"]["error"]["code"],
        "unreadable_reply"
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "person");
    assert_eq!(tool.ran().len(), 0);
    assert_eq!(reviewer.requests().len(), 3);
}

#[test]
fn every_reviewer_stage_asks_for_the_lowest_declared_thinking_level() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer_thinking(
        vec![
            Scripted::text("maybe"),
            Scripted::text("check"),
            Scripted::text("fine\nallow"),
        ],
        vec![
            ThinkingLevel::High,
            ThinkingLevel::Minimal,
            ThinkingLevel::Medium,
        ],
    );
    let lines = go(&mut session);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            3,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    assert_eq!(resolved.payload["reason"], "fine");
    assert_eq!(tool.ran().len(), 1);

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].thinking, Some(ThinkingLevel::Minimal));
    assert_eq!(requests[1].thinking, Some(ThinkingLevel::Minimal));
    assert_eq!(requests[2].thinking, Some(ThinkingLevel::Medium));
    assert_eq!(requests[0].max_output_tokens, Some(4096));
    assert_eq!(requests[1].max_output_tokens, Some(4096));
    assert_eq!(requests[2].max_output_tokens, Some(32_768));
}

#[test]
fn a_block_returns_the_reason_and_the_turn_continues() {
    let (session, tool, reviewer, lines) = reviewed_turn(vec![
        Scripted::text("check"),
        Scripted::text("force-pushes to main\nblock"),
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(!kinds(&lines).contains(&EventKind::PermissionRequested));
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(resolved.payload["reason"], "force-pushes to main");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert_eq!(done.payload["reason"], "reviewer");
    assert_eq!(
        text_first(done),
        "The reviewer blocked this call: force-pushes to main Respect this boundary and \
         find another way to do the task. It did not run."
    );
    assert!(tool.ran().is_empty());
    assert_eq!(reviewer.requests().len(), 2);
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn a_second_call_is_reviewed_with_the_first_as_history() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![Scripted::text("allow"), Scripted::text("allow")]);
    let lines = go(&mut session);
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
                "usage_recorded",
                "permission_resolved",
            ][..],
            &[
                "usage_recorded",
                "permission_resolved",
                "tool_call_started",
                "tool_call_started",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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
    assert_eq!(tool.ran().len(), 2);
    assert_eq!(completed(&lines).len(), 2);

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    // The two first stages fan out, so their arrival order varies: the
    // shorter conversation is the first call's, cut before the second
    // call's item.
    let mut requests = requests;
    requests.sort_by_key(|request| request.conversation.len());
    assert_eq!(requests[0].conversation.len(), 4);
    assert_eq!(requests[1].conversation.len(), 7);
    // Four inputs from the prior request, then one newly kept history item,
    // this call's effects item, and its first-pass instruction.
    assert_eq!(
        &requests[1].conversation[..requests[0].conversation.len()],
        &requests[0].conversation[..]
    );
    assert_eq!(
        requests[1].previous_end,
        Some(requests[0].conversation.len())
    );
    let appended = &requests[1].conversation[requests[0].conversation.len()..];
    assert_eq!(appended.len(), 3);
    assert!(user_text(&appended[1]).starts_with("Call under review:"));
    assert!(user_text(&appended[2]).starts_with("## first-pass\n"));
}

#[test]
fn an_unreadable_verdict_is_asked_for_once_more() {
    let (session, tool, reviewer, lines) = reviewed_turn(vec![
        Scripted::text("maybe ZQX-UNREAD"),
        Scripted::text("allow"),
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(tool.ran().len(), 1);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 1})
    );

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].conversation.len(), 4);
    assert_eq!(requests[1].conversation.len(), 7);
    // The re-ask extends the complete prior stage-one request with the call's
    // effects item, the stage instruction, and the re-ask instruction.
    assert_eq!(
        &requests[1].conversation[..requests[0].conversation.len()],
        &requests[0].conversation[..]
    );
    assert_eq!(
        requests[1].previous_end,
        Some(requests[0].conversation.len())
    );
    let appended = &requests[1].conversation[requests[0].conversation.len()..];
    assert_eq!(appended.len(), 3);
    assert!(user_text(&appended[0]).starts_with("Call under review:"));
    assert!(user_text(&appended[1]).starts_with("## first-pass\n"));
    assert!(user_text(appended.last().unwrap()).starts_with("Your reply could not be read: "));
    // The re-ask never quotes the reply: no text of the first reply
    // reaches the second request's system prompt or any of its items.
    assert!(!requests[1].system_prompt.contains("ZQX-UNREAD"));
    for input in requests[1].conversation.iter() {
        assert!(!format!("{input:?}").contains("ZQX-UNREAD"));
    }
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn a_verdict_still_unreadable_escalates() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("maybe ZQX-FIRST"),
        Scripted::text("perhaps ZQX-LAST"),
    ]);
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, allow())).unwrap()
    });
    let lines = go(&mut session);
    answered.join().unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_requested",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            3,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(tool.ran().len(), 1);

    let requested = line(&lines, "permission_requested");
    assert_eq!(requested.payload["step"], "review");
    assert_eq!(requested.payload["escalation"]["cause"], "reviewer_failed");
    assert_eq!(
        requested.payload["escalation"]["error"]["code"],
        "unreadable_reply"
    );
    // The escalation still shows the last reply, quoted: only a person's
    // escalation carries reviewer text, never a later reviewer request.
    let message = requested.payload["escalation"]["error"]["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("\"perhaps ZQX-LAST\""), "{message}");
    assert!(!message.contains("ZQX-FIRST"), "{message}");
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "person");
    assert_eq!(reviewer.requests().len(), 3);
    assert!(kinds(&lines).contains(&EventKind::ToolCallStarted));
}

/// A reviewer request that fails with a transport timeout, which Fiber
/// retries once.
///
/// Retention criterion: the eleven fixtures that use this are kept as
/// transport timeouts because none of them scripts the callback-deadline
/// sentence "host.model: the callback's deadline passed". Only the dedicated
/// deadline test scripts that sentence, with `should_retry` `Some(false)`.
fn timed_out() -> Scripted {
    Scripted::failed(Failure {
        code: ErrorCode::Timeout,
        message: "the reviewer timed out".into(),
        retry_after_ms: None,
        provider: None,
    })
}

/// One retry with no wait, so a retried send needs no clock move.
fn instant_retry() -> r#loop::Retry {
    r#loop::Retry {
        attempts: 1,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    }
}

#[test]
fn a_failed_reviewer_call_escalates_with_its_failure() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(instant_retry());
    let reviewer = session.reviewer(vec![timed_out(), timed_out()]);
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, allow())).unwrap()
    });
    let lines = go(&mut session);
    answered.join().unwrap();
    // Each failed send writes its usage line under a minted id.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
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
                "usage_recorded",
                "permission_requested",
                "permission_resolved",
                "tool_call_started",
            ][..],
            &["tool_call_completed"][..],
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
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );

    let requested = line(&lines, "permission_requested");
    assert_eq!(requested.payload["step"], "review");
    assert_eq!(
        requested.payload["escalation"],
        json!({
            "cause": "reviewer_failed",
            "error": {"code": "timeout", "message": "the reviewer timed out"},
        })
    );
    // The escalation offers the rule an allow can remember.
    assert_eq!(requested.payload.get("rule"), None);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "person");
    assert_eq!(tool.ran().len(), 1);
    assert_eq!(reviewer.requests().len(), 2);
    // The failed review writes its record under an id Fiber minted, in no
    // action, at the reviewer's model.
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 2);
    for record in &review {
        assert!(record.action_id.is_none());
        assert!(
            record.payload["generation_id"]
                .as_str()
                .unwrap()
                .starts_with("fiber-")
        );
        assert!(record.payload["cost"].is_null());
    }
}

#[test]
fn with_no_reviewer_every_reviewed_call_goes_to_a_person_with_one_notice() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    let lines = go(&mut session);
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
                "notice",
                "permission_resolved",
            ][..],
            &[
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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

    let notices: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::Notice)
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].payload["code"], "no_model");
    assert_eq!(notices[0].payload["message"], HEADLESS_NO_MODEL_NOTICE);
    assert!(!kinds(&lines).contains(&EventKind::PermissionRequested));
    let resolved: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    for line in &resolved {
        assert_eq!(line.payload["decision"], "deny");
        assert_eq!(line.payload["decided_by"], "no_reviewer");
        assert_eq!(line.payload.get("reviewer"), None);
        assert_eq!(line.payload["reason"], HEADLESS_NO_MODEL_NOTICE);
    }
    for done in completed(&lines) {
        assert_eq!(done.payload["status"], "denied");
        assert_eq!(done.payload["reason"], "reviewer");
    }
    assert!(!kinds(&lines).contains(&EventKind::ToolCallStarted));
    assert!(tool.ran().is_empty());
}

const HEADLESS_NO_MODEL_NOTICE: &str =
    "No reviewer model is set and no person can answer. Set reviewer.model or a standing rule.";

fn assert_headless_no_reviewer_blocked(lines: &[Envelope]) {
    let end = line(lines, "turn_completed");
    assert_eq!(end.payload["outcome"], "failed");
    assert_eq!(end.payload["error"]["code"], "blocked");
    assert_eq!(
        end.payload["error"]["message"],
        "3 calls were blocked and no person can answer."
    );

    let notices: Vec<&Envelope> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].payload["code"], "no_model");
    assert_eq!(notices[0].payload["message"], HEADLESS_NO_MODEL_NOTICE);

    let resolved: Vec<&Envelope> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 3);
    for line in resolved {
        assert_eq!(line.payload["decision"], "deny");
        assert_eq!(line.payload["decided_by"], "no_reviewer");
        assert_eq!(line.payload["reason"], HEADLESS_NO_MODEL_NOTICE);
    }
    let denied = completed(lines);
    assert_eq!(denied.len(), 3);
    for line in denied {
        assert_eq!(line.payload["status"], "denied");
        assert_eq!(line.payload["reason"], "reviewer");
    }
}

#[test]
fn headless_no_reviewer_one_block_is_singular() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![calls_reply("", &[("shell", paris())])],
        None,
        vec![tool as Arc<dyn Tool>],
    )
    .answerable(false);
    session.looped = session.looped.take().map(|looped| {
        looped.reviewer(
            Err(Failure {
                code: ErrorCode::NoModel,
                message: r#loop::NO_MODEL_MESSAGE.to_owned(),
                retry_after_ms: None,
                provider: None,
            }),
            r#loop::BlockLimits {
                consecutive: 1,
                session: 1,
            },
        )
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    assert_eq!(
        line(&session.lines(), "turn_completed").payload["error"]["message"],
        "1 call was blocked and no person can answer."
    );
}

#[test]
fn headless_no_reviewer_seq_denials_fail_blocked() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            calls_reply("", &[("shell", paris())]),
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let lines = session.lines();

    let expected = [
        support::OPENING,
        support::STEP,
        &[
            "assistant_message_started",
            "assistant_message_delta",
            "tool_call_arguments_delta",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "notice",
            "permission_resolved",
            "tool_call_completed",
        ][..],
        support::STEP,
        &[
            "assistant_message_started",
            "assistant_message_delta",
            "tool_call_arguments_delta",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "permission_resolved",
            "tool_call_completed",
        ][..],
        support::STEP,
        &[
            "assistant_message_started",
            "assistant_message_delta",
            "tool_call_arguments_delta",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "permission_resolved",
            "tool_call_completed",
        ][..],
        support::ENDED,
    ]
    .concat();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &expected,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_headless_no_reviewer_blocked(&lines);
    assert_eq!(session.requests().len(), 3);
    assert!(tool.ran().is_empty());
}

#[test]
fn headless_no_reviewer_parallel_denials_fail_blocked() {
    let calls = [("shell", paris()), ("shell", paris()), ("shell", paris())];
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![calls_reply("", &calls), Scripted::text("Done.")],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let lines = session.lines();

    let expected = [
        support::OPENING,
        support::STEP,
        &[
            "assistant_message_started",
            "assistant_message_delta",
            "tool_call_arguments_delta",
            "tool_call_arguments_delta",
            "tool_call_arguments_delta",
            "tool_call_requested",
            "tool_call_requested",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "notice",
            "permission_resolved",
            "permission_resolved",
            "permission_resolved",
            "tool_call_completed",
            "tool_call_completed",
            "tool_call_completed",
        ][..],
        support::ENDED,
    ]
    .concat();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &expected,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_headless_no_reviewer_blocked(&lines);
    assert_eq!(session.requests().len(), 1);
    assert!(tool.ran().is_empty());
}

#[test]
fn headless_no_reviewer_denial_above_consecutive_limit_fails_blocked() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            calls_reply("", &[("shell", paris())]),
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Below the limit."),
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Above the limit."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    let no_reviewer = || -> Result<r#loop::Reviewer, Failure> {
        Err(Failure {
            code: ErrorCode::NoModel,
            message: r#loop::NO_MODEL_MESSAGE.to_owned(),
            retry_after_ms: None,
            provider: None,
        })
    };
    session.looped = session.looped.take().map(|looped| {
        looped.reviewer(
            no_reviewer(),
            r#loop::BlockLimits {
                consecutive: 4,
                session: 20,
            },
        )
    });

    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let below = session.lines();
    let below_resolved: Vec<&Envelope> = below
        .iter()
        .filter(|line| line.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(below_resolved.len(), 3);
    assert_eq!(
        line(&below, "turn_completed").payload["outcome"],
        "completed"
    );

    session.looped = session.looped.take().map(|looped| {
        looped.reviewer(
            no_reviewer(),
            r#loop::BlockLimits {
                consecutive: 3,
                session: 20,
            },
        )
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let above = session.lines();
    assert_eq!(line(&above, "turn_completed").payload["outcome"], "failed");
    assert_eq!(
        line(&above, "turn_completed").payload["error"]["code"],
        "blocked"
    );
    let above_resolved: Vec<&Envelope> = above
        .iter()
        .filter(|line| line.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(above_resolved.len(), 1);
    assert_eq!(above_resolved[0].payload["decision"], "deny");
    assert_eq!(above_resolved[0].payload["decided_by"], "no_reviewer");
    assert!(tool.ran().is_empty());
}

/// An attended `no_model` escalation answered by a person does not count as
/// a reviewer block, either live or after the session resumes.
#[test]
fn attended_no_model_escalation_does_not_count_against_block_budget() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
            calls_reply("", &[("shell", paris())]),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let no_reviewer = || -> Result<r#loop::Reviewer, Failure> {
        Err(Failure {
            code: ErrorCode::NoModel,
            message: r#loop::NO_MODEL_MESSAGE.to_owned(),
            retry_after_ms: None,
            provider: None,
        })
    };
    let limits = || r#loop::BlockLimits {
        consecutive: 100,
        session: 2,
    };
    session.looped = session
        .looped
        .take()
        .map(|looped| looped.reviewer(no_reviewer(), limits()));

    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, allow())).unwrap()
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    answered.join().unwrap();
    let attended = session.lines();
    let escalation = line(&attended, "permission_requested");
    assert_eq!(
        escalation.payload["escalation"],
        json!({
            "cause": "reviewer_failed",
            "error": {"code": "no_model", "message": r#loop::NO_MODEL_MESSAGE},
        })
    );
    assert_eq!(
        line(&attended, "permission_resolved").payload["decided_by"],
        "person"
    );
    assert_eq!(
        line(&attended, "permission_resolved").payload["decision"],
        "allow"
    );

    // A headless denial after the attended allow must be the first session
    // block. This checks the live counter, which the allow already resets for
    // consecutive blocks.
    session.looped = session
        .looped
        .take()
        .map(|looped| looped.answerable(false).reviewer(no_reviewer(), limits()));
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let first_headless = session.lines();
    assert_eq!(
        line(&first_headless, "turn_completed").payload["outcome"],
        "completed"
    );

    // Resume folds the attended escalation again. A second headless denial
    // reaches the limit only if that answered no_model escalation was not
    // restored as a block.
    session.resume(vec![tool.clone()]);
    session.looped = session
        .looped
        .take()
        .map(|looped| looped.answerable(false).reviewer(no_reviewer(), limits()));
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let resumed = session.lines();
    let end = resumed
        .iter()
        .rev()
        .find(|line| line.kind() == EventKind::TurnCompleted)
        .unwrap();
    assert_eq!(end.payload["outcome"], "failed");
    assert_eq!(end.payload["error"]["code"], "blocked");
    assert_eq!(
        end.payload["error"]["message"],
        "2 calls were blocked and no person can answer."
    );
}

/// A reviewer that could not be set up denies with no `reviewer` object:
/// no reviewer request was sent, so no model reference or stage exists to
/// write, whatever the failure's code.
#[test]
fn a_reviewer_that_could_not_be_set_up_denies_as_no_reviewer() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    session.looped = session.looped.take().map(|l| {
        l.reviewer(
            Err(Failure {
                code: ErrorCode::CredentialMissing,
                message: "No key for the reviewer's provider.".into(),
                retry_after_ms: None,
                provider: None,
            }),
            r#loop::BlockLimits::default(),
        )
    });
    let lines = go(&mut session);
    // No `notice`: the notice is for `no_model` only.
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 0)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "no_reviewer");
    assert_eq!(
        resolved.payload["reason"],
        "No key for the reviewer's provider."
    );
    assert_eq!(resolved.payload.get("reviewer"), None);
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert!(tool.ran().is_empty());
}

/// With nobody to answer and no reviewer configured, the model-facing
/// refusal must not promise escalation to a person.
#[test]
fn a_headless_missing_reviewer_refusal_says_no_person_can_answer() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    session.looped = session.looped.take().map(|looped| {
        looped.reviewer(
            Err(no_model_failure(r#loop::NO_MODEL_MESSAGE)),
            r#loop::BlockLimits::default(),
        )
    });
    let lines = go(&mut session);
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert!(tool.ran().is_empty());
    let text = text_first(done);
    assert!(
        text.contains(HEADLESS_NO_MODEL_NOTICE),
        "headless tool refusal must explain nobody can answer: {text}"
    );
    assert!(!text.contains("goes to a person"), "{text}");
}

#[test]
fn the_third_consecutive_block_asks_a_person() {
    let tool = shell(None, None);
    let mut session =
        Session::with_tools(paired_turns(4), None, vec![tool.clone() as Arc<dyn Tool>]);
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("first reason\nblock"),
        Scripted::text("check"),
        Scripted::text("second reason\nblock"),
        Scripted::text("check"),
        Scripted::text("third reason\nblock"),
        Scripted::text("check"),
        Scripted::text("fourth reason\nblock"),
    ]);
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(kinds_next(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| {
            inbox
                .send(reply_delivery(id, deny(Some("not on main"))))
                .unwrap()
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    answered.join().unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_next(
            &[
                "permission_requested",
                "permission_resolved",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    // The block that reaches the count is not returned to the model.
    let requested = line(&lines, "permission_requested");
    assert_eq!(requested.payload["step"], "review");
    assert_eq!(
        requested.payload["escalation"],
        json!({"cause": "consecutive_blocks", "reason": "third reason"})
    );
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert_eq!(done.payload["reason"], "person");

    // The person's answer ends the run of consecutive blocks.
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_next(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(reviewer.requests().len(), 8);
    assert!(tool.ran().is_empty());
}

#[test]
fn an_allow_between_blocks_resets_the_consecutive_count() {
    let tool = shell(None, None);
    let mut session =
        Session::with_tools(paired_turns(5), None, vec![tool.clone() as Arc<dyn Tool>]);
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("one\nblock"),
        Scripted::text("allow"),
        Scripted::text("check"),
        Scripted::text("two\nblock"),
        Scripted::text("check"),
        Scripted::text("three\nblock"),
        Scripted::text("check"),
        Scripted::text("four\nblock"),
    ]);
    // T2's allow runs the call; every other turn denies without asking. The
    // flag tells whether the turn opens the session.
    let turns = [
        (vec!["permission_resolved", "tool_call_completed"], 2, true),
        (
            vec![
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
            false,
        ),
        (vec!["permission_resolved", "tool_call_completed"], 2, false),
        (vec!["permission_resolved", "tool_call_completed"], 2, false),
    ];
    for (middle, reviews, first) in turns {
        session.inbox.send(delivery("go")).unwrap();
        assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        let lines = session.lines();
        let expected = if first {
            kinds_with(&middle, reviews)
        } else {
            kinds_next(&middle, reviews)
        };
        fakes::event_kinds::assert_kinds_multiset(
            &(kinds(&lines)),
            &(expected),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
    }
    assert_eq!(tool.ran().len(), 1);
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, deny(None))).unwrap()
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    answered.join().unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_next(
            &[
                "permission_requested",
                "permission_resolved",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requested = line(&lines, "permission_requested");
    assert_eq!(
        requested.payload["escalation"],
        json!({"cause": "consecutive_blocks", "reason": "four"})
    );
    assert_eq!(reviewer.requests().len(), 9);
}

#[test]
fn the_session_limit_escalates_with_a_raised_consecutive_limit() {
    let tool = shell(None, None);
    let calls: Vec<(&str, Value)> =
        vec![("shell", paris()), ("shell", paris()), ("shell", paris())];
    let mut session = Session::with_tools(
        vec![calls_reply("", &calls), Scripted::text("Done.")],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer_limits(
        vec![
            Scripted::text("check"),
            Scripted::text("check"),
            Scripted::text("check"),
            Scripted::text("one\nblock"),
            Scripted::text("two\nblock"),
            Scripted::text("three\nblock"),
        ],
        r#loop::BlockLimits {
            consecutive: 1000,
            session: 3,
        },
    );
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, allow())).unwrap()
    });
    let lines = go(&mut session);
    answered.join().unwrap();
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
                "tool_call_arguments_delta",
                "tool_call_requested",
                "tool_call_requested",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
            ][..],
            &[
                "usage_recorded",
                "usage_recorded",
                "permission_resolved",
                "usage_recorded",
                "usage_recorded",
                "permission_resolved",
                "usage_recorded",
                "usage_recorded",
                "permission_requested",
                "permission_resolved",
            ][..],
            &[
                "tool_call_started",
                "tool_call_completed",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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

    let done = completed(&lines);
    assert_eq!(done.len(), 3);
    assert_eq!(done[0].payload["status"], "denied");
    assert_eq!(done[1].payload["status"], "denied");
    assert_eq!(done[2].payload["status"], "completed");
    let requested = line(&lines, "permission_requested");
    assert_eq!(
        requested.payload["escalation"],
        json!({"cause": "session_blocks", "reason": "three"})
    );
    assert_eq!(reviewer.requests().len(), 6);
}

/// Who is there when [`twenty_one_separated_blocks`] reaches a person.
#[derive(Clone, Copy)]
enum Person {
    /// Allows the one call that is escalated, which must happen.
    Allows,
    /// Can answer but is never asked: an ask would stall the turn.
    NeverAsked,
    /// Nobody can answer.
    Headless,
}

/// What [`twenty_one_separated_blocks`] left behind.
struct Blocks {
    lines: Vec<Envelope>,
    tool: Arc<TestTool>,
    reviewer: Arc<ScriptedProvider>,
    /// How the last turn ended.
    last: Option<TurnOutcome>,
}

/// 31 turns of one call each: 21 reviewer blocks, with a reviewer allow after
/// every second block so the consecutive count never passes 2. The loop runs
/// with `session_limit` as its session limit and 3 as its consecutive limit.
fn twenty_one_separated_blocks(session_limit: u64, person: Person) -> Blocks {
    let tool = shell(None, None);
    let mut script = Vec::new();
    for block in 1..=21 {
        script.push(Scripted::text("check"));
        script.push(Scripted::text("reason\nblock"));
        if block % 2 == 0 && block < 21 {
            script.push(Scripted::text("allow"));
        }
    }
    let mut session =
        Session::with_tools(paired_turns(31), None, vec![tool.clone() as Arc<dyn Tool>])
            .answerable(!matches!(person, Person::Headless));
    let reviewer = session.reviewer_limits(
        script,
        r#loop::BlockLimits {
            consecutive: 3,
            session: session_limit,
        },
    );
    let answered = matches!(person, Person::Allows).then(|| {
        on_request(&session, {
            let inbox = session.inbox.clone();
            move |id| inbox.send(reply_delivery(id, allow())).unwrap()
        })
    });
    let mut last = None;
    for _ in 0..31 {
        session.inbox.send(delivery("go")).unwrap();
        last = session.turn();
    }
    if let Some(answered) = answered {
        answered.join().unwrap();
    }
    Blocks {
        lines: log::read(&session.dir).unwrap(),
        tool,
        reviewer,
        last,
    }
}

/// How many of the calls in `lines` ended `denied`.
fn denied(lines: &[Envelope]) -> usize {
    completed(lines)
        .iter()
        .filter(|line| line.payload["status"] == "denied")
        .count()
}

#[test]
fn no_session_limit_returns_the_twenty_first_separated_block_to_the_model() {
    let run = twenty_one_separated_blocks(0, Person::NeverAsked);
    assert!(
        run.lines
            .iter()
            .all(|line| line.kind() != EventKind::PermissionRequested),
        "no block went to a person"
    );
    assert_eq!(run.last, Some(TurnOutcome::Completed));
    assert_eq!(denied(&run.lines), 21);
    assert_eq!(run.tool.ran().len(), 10);
    // Two stages for each of 21 blocks, one for each of 10 allows.
    assert_eq!(run.reviewer.requests().len(), 52);
}

#[test]
fn a_session_limit_of_twenty_one_asks_a_person_at_the_twenty_first_separated_block() {
    let run = twenty_one_separated_blocks(21, Person::Allows);
    let requested = line(&run.lines, "permission_requested");
    assert_eq!(
        requested.payload["escalation"],
        json!({"cause": "session_blocks", "reason": "reason"})
    );
    assert_eq!(denied(&run.lines), 20);
    assert_eq!(run.tool.ran().len(), 11);
}

#[test]
fn no_session_limit_does_not_end_an_unattended_turn_at_the_twenty_first_block() {
    let run = twenty_one_separated_blocks(0, Person::Headless);
    assert_eq!(run.last, Some(TurnOutcome::Completed));
}

#[test]
fn a_persons_allow_with_remember_adds_a_grant_later_calls_match() {
    let tool = shell(Some("npm test"), Some("npm"));
    let mut session =
        Session::with_tools(paired_turns(4), None, vec![tool.clone() as Arc<dyn Tool>]);
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("one\nblock"),
        Scripted::text("check"),
        Scripted::text("two\nblock"),
        Scripted::text("check"),
        Scripted::text("three\nblock"),
    ]);
    for turn in 0..2 {
        session.inbox.send(delivery("go")).unwrap();
        assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        let lines = session.lines();
        let expected = if turn == 0 {
            kinds_with(&["permission_resolved", "tool_call_completed"], 2)
        } else {
            kinds_next(&["permission_resolved", "tool_call_completed"], 2)
        };
        fakes::event_kinds::assert_kinds_multiset(
            &(kinds(&lines)),
            &(expected),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
    }
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| {
            inbox
                .send(reply_delivery(
                    id,
                    ReplyAnswer::Approval {
                        decision: Decision::Allow,
                        feedback: None,
                        remember: Some(Remember {
                            scope: RememberScope::Session,
                            prefix: "npm test".into(),
                        }),
                    },
                ))
                .unwrap();
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    answered.join().unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_next(
            &[
                "permission_requested",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requested = line(&lines, "permission_requested");
    assert_eq!(
        requested.payload["rule"],
        json!({"subject": "npm test", "prefix": "npm"})
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(
        resolved.payload["grant"],
        json!({"tool": "shell", "prefix": "npm test"})
    );
    assert_eq!(reviewer.requests().len(), 6);

    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    // The grant answers the call with no reviewer request and no usage.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            &["turn_started"][..],
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "session_grant");
    // The grant answers the call: no new reviewer request.
    assert_eq!(reviewer.requests().len(), 6);
    assert_eq!(tool.ran().len(), 2);
}

#[test]
fn a_headless_session_ends_the_turn_once_the_block_budget_runs_out() {
    let tool = shell(None, None);
    let calls: Vec<(&str, Value)> = vec![("shell", paris()), ("shell", paris())];
    let mut session = Session::with_tools(
        vec![calls_reply("", &calls)],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    let reviewer = session.reviewer_limits(
        vec![
            Scripted::text("check"),
            Scripted::text("check"),
            Scripted::text("one\nblock"),
            Scripted::text("two\nblock"),
        ],
        r#loop::BlockLimits {
            consecutive: 1000,
            session: 2,
        },
    );
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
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
                "usage_recorded",
                "usage_recorded",
            ][..],
            &[
                "permission_resolved",
                "usage_recorded",
                "usage_recorded",
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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

    assert!(!kinds(&lines).contains(&EventKind::PermissionRequested));
    for done in completed(&lines) {
        assert_eq!(done.payload["status"], "denied");
        assert_eq!(done.payload["reason"], "reviewer");
    }
    let end = line(&lines, "turn_completed");
    assert_eq!(end.payload["outcome"], "failed");
    assert_eq!(end.payload["error"]["code"], "blocked");
    assert_eq!(
        end.payload["error"]["message"],
        "The reviewer blocked 2 calls and no person can answer."
    );
    assert_eq!(reviewer.requests().len(), 4);
    assert!(tool.ran().is_empty());
}

#[test]
fn a_colon_block_is_handled_as_a_block() {
    let (session, tool, reviewer, lines) = reviewed_turn(vec![
        Scripted::text("check"),
        Scripted::text("force-pushes to main\nblock"),
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(!kinds(&lines).contains(&EventKind::PermissionRequested));
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(resolved.payload["reason"], "force-pushes to main");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert_eq!(done.payload["reason"], "reviewer");
    assert!(tool.ran().is_empty());
    assert_eq!(reviewer.requests().len(), 2);
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn a_colon_allow_carries_its_reason() {
    let (session, tool, reviewer, lines) = reviewed_turn(vec![
        Scripted::text("check"),
        Scripted::text("looks fine\nallow"),
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    assert_eq!(resolved.payload["reason"], "looks fine");
    assert_eq!(tool.ran().len(), 1);
    assert_eq!(reviewer.requests().len(), 2);
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn headless_failures_count_toward_the_block_budget() {
    let tool = shell(None, None);
    let calls: Vec<(&str, Value)> = vec![("shell", paris()), ("shell", paris())];
    let mut session = Session::with_tools(
        vec![calls_reply("", &calls)],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(instant_retry())
    .answerable(false);
    // Each of the two calls fails its send and its one retry.
    let reviewer = session.reviewer_limits(
        vec![timed_out(), timed_out(), timed_out(), timed_out()],
        r#loop::BlockLimits {
            consecutive: 1000,
            session: 2,
        },
    );
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let lines = session.lines();
    // Failed reviewer calls write no usage and raise no request.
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
                "usage_recorded",
                "permission_resolved",
            ][..],
            &[
                "usage_recorded",
                "usage_recorded",
                "usage_recorded",
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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
    for line in lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
    {
        assert_eq!(line.payload["decision"], "deny");
        assert_eq!(line.payload["decided_by"], "reviewer");
        assert_eq!(line.payload["reason"], "the reviewer timed out");
        assert_eq!(
            line.payload["reviewer"],
            json!({"model": REVIEWER_MODEL, "stage": 1})
        );
        assert_eq!(line.payload.get("request_id"), None);
    }
    let end = line(&lines, "turn_completed");
    assert_eq!(end.payload["outcome"], "failed");
    assert_eq!(end.payload["error"]["code"], "blocked");
    assert_eq!(
        end.payload["error"]["message"],
        "The reviewer blocked 2 calls and no person can answer."
    );
    assert_eq!(reviewer.requests().len(), 4);
    assert!(tool.ran().is_empty());
}

/// A headless stage-2 failure denies naming the reviewer at stage 2: the
/// `check` reply sent one reviewer request, and the failed reasoning
/// request decided nothing, so the denial carries the failed stage.
#[test]
fn a_headless_stage_2_failure_denies_naming_the_reviewer_at_stage_2() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(instant_retry())
    .answerable(false);
    let reviewer = session.reviewer(vec![Scripted::text("check"), timed_out(), timed_out()]);
    let lines = go(&mut session);
    // Three usage lines: the `check` reply's, and the failed send's and its
    // retry's, each under an id Fiber minted.
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 3)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(resolved.payload["reason"], "the reviewer timed out");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    assert_eq!(resolved.payload.get("request_id"), None);
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert_eq!(done.payload["reason"], "reviewer");
    assert_eq!(reviewer.requests().len(), 3);
    assert!(tool.ran().is_empty());
}

/// With no answer possible, a failed review tells the agent that nobody
/// judged the call, not that the reviewer blocked it: after an unreadable
/// second verdict and after a provider failure.
#[test]
fn a_headless_failed_review_tells_the_agent_nobody_judged_the_call() {
    for (replies, code) in [
        (
            vec![Scripted::text("maybe"), Scripted::text("perhaps")],
            "script_exhausted",
        ),
        (vec![timed_out(), timed_out()], "timeout"),
    ] {
        let mut session = Session::with_tools(
            vec![
                calls_reply("", &[("shell", paris())]),
                Scripted::text("Done."),
            ],
            None,
            vec![shell(None, None) as Arc<dyn Tool>],
        )
        .retry(instant_retry())
        .answerable(false);
        session.reviewer(replies);
        let lines = go(&mut session);
        let reason = line(&lines, "permission_resolved").payload["reason"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            text_first(completed(&lines)[0]),
            format!(
                "The review of this call failed: {reason} (code: {code}) Nobody judged the call, and it did \
                 not run. Do not work around it. Report the failure if the task needs this call."
            )
        );
    }
}

#[test]
fn an_unanswerable_escalation_denies_and_the_turn_carries_on() {
    // A delegate's escalation is a block, as for any unattended run: with
    // nobody to answer, the unreadable verdicts deny the call under the
    // reviewer, and the turn carries on with no approval addressed to
    // anyone (`docs/delegates.md`, "Permissions").
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![shell(None, None) as Arc<dyn Tool>],
    )
    .answerable(false);
    session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("maybe ZQX-FIRST"),
        Scripted::text("perhaps ZQX-LAST"),
    ]);
    let lines = go(&mut session);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 3)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    // No escalation line: nobody was asked, so no person or model is
    // named as an approver anywhere in the log.
    assert!(!kinds(&lines).contains(&EventKind::PermissionRequested));
    assert!(!kinds(&lines).contains(&EventKind::Notice));
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert_eq!(done.payload["reason"], "reviewer");
}

#[test]
fn a_review_at_the_spending_budget_denies_without_sending() {
    let tool = shell(None, None);
    let calls: Vec<(&str, Value)> = vec![("shell", paris()), ("shell", paris())];
    let mut session = Session::with_tools(
        vec![calls_reply("", &calls)],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false)
    .budget(Some(0.00001));
    // One priced reviewer call costs (10 + 3) / 1e6: the first sends, the
    // second is denied at the budget.
    let reviewer = session.reviewer_priced(
        vec![Scripted::text("allow")],
        r#loop::BlockLimits::default(),
        Some(contract::provider::Cost {
            input: 1.0,
            output: 1.0,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new(),
        }),
    );
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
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
                "usage_recorded",
                "permission_resolved",
            ][..],
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
            support::STEP,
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
    assert_eq!(reviewer.requests().len(), 1);
    let resolved: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved[0].payload["decision"], "allow");
    assert_eq!(resolved[1].payload["decision"], "deny");
    assert_eq!(resolved[1].payload["decided_by"], "budget");
    assert_eq!(resolved[1].payload.get("reviewer"), None);
    assert_eq!(
        resolved[1].payload["reason"],
        "The session reached its spending budget."
    );
    let done = completed(&lines);
    assert_eq!(done[0].payload["status"], "completed");
    assert_eq!(done[1].payload["status"], "denied");
    assert_eq!(done[1].payload["reason"], "budget_exceeded");
    // The next step's own budget check fails the turn.
    let end = line(&lines, "turn_completed");
    assert_eq!(end.payload["outcome"], "failed");
    assert_eq!(end.payload["error"]["code"], "budget_exceeded");
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn failures_without_an_answer_count_toward_the_consecutive_limit() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply(
                "",
                &[("shell", paris()), ("shell", paris()), ("shell", paris())],
            ),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(instant_retry());
    // Stage 1 fans out, so its replies must be interchangeable: all three
    // checks pair with any call, and the failures (each a send and its one
    // retry) land serially at stage 2 in request order.
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("check"),
        Scripted::text("check"),
        timed_out(),
        timed_out(),
        timed_out(),
        timed_out(),
        Scripted::text("third reason\nblock"),
    ]);
    // Swapping in an unrelated sender drops the session's only one: every
    // escalation raises its request and ends with no answer, so nothing
    // resets the consecutive count.
    let inbox = std::mem::replace(&mut session.inbox, mpsc::channel().0);
    inbox.send(delivery("go")).unwrap();
    drop(inbox);
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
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
                "tool_call_arguments_delta",
                "tool_call_requested",
                "tool_call_requested",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
            ][..],
            &[
                "usage_recorded",
                "usage_recorded",
                "permission_requested",
                "permission_resolved",
                "usage_recorded",
                "usage_recorded",
                "permission_requested",
                "permission_resolved",
                "usage_recorded",
                "usage_recorded",
            ][..],
            &[
                "usage_recorded",
                "usage_recorded",
                "permission_requested",
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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
    let requested: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionRequested)
        .collect();
    assert_eq!(requested.len(), 3);
    assert_eq!(
        requested[0].payload["escalation"],
        json!({
            "cause": "reviewer_failed",
            "error": {"code": "timeout", "message": "the reviewer timed out"},
        })
    );
    // The third call's block reaches the consecutive limit because the two
    // failures counted and no answer reset them.
    assert_eq!(
        requested[2].payload["escalation"],
        json!({"cause": "consecutive_blocks", "reason": "third reason"})
    );
    let resolved: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 3);
    // With no sender left nobody can answer: every denial is the close's,
    // not a reviewer's verdict (`docs/events.md`, `permission_resolved`).
    for line in &resolved {
        assert_eq!(line.payload["decision"], "deny");
        assert_eq!(line.payload["decided_by"], "cancel");
        assert_eq!(line.payload.get("reviewer"), None);
        assert_eq!(
            line.payload["reason"],
            "The session closed while waiting for an answer."
        );
    }
    for done in completed(&lines) {
        assert_eq!(done.payload["status"], "denied");
        assert_eq!(done.payload["reason"], "no_person");
    }
    assert_eq!(reviewer.requests().len(), 8);
    assert!(tool.ran().is_empty());
}

/// `close` taken while an escalation waits denies the pending request by
/// `cancel`, and every later escalation in the turn denies without raising
/// a request: `close` needs no `answerable` check of its own, because
/// taking it already denies every later approval.
#[test]
fn close_taken_during_an_escalation_leaves_later_calls_unanswerable() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer_limits(
        vec![
            Scripted::text("check"),
            Scripted::text("check"),
            Scripted::text("first reason\nblock"),
            Scripted::text("second reason\nblock"),
        ],
        r#loop::BlockLimits {
            consecutive: 1,
            session: 1000,
        },
    );
    let closer = on_request(&session, {
        let inbox = session.inbox.clone();
        move |_| {
            inbox.send(Delivery::Close(ignore())).unwrap();
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let lines = session.lines();
    assert_eq!(
        line(&lines, "turn_completed").payload["error"]["code"],
        "blocked"
    );
    closer.join().unwrap();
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
                "usage_recorded",
                "usage_recorded",
            ][..],
            &[
                "permission_requested",
                "permission_resolved",
                "usage_recorded",
                "usage_recorded",
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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
    // One request, for the first call: the second escalation denies without
    // raising one.
    let requested: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionRequested)
        .collect();
    assert_eq!(requested.len(), 1);
    assert_eq!(
        requested[0].payload["escalation"],
        json!({"cause": "consecutive_blocks", "reason": "first reason"})
    );
    let resolved: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    // The close denies the pending request itself: `cancel`, naming the
    // close, with no reviewer verdict (`docs/events.md`,
    // `permission_resolved`).
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert_eq!(resolved[0].payload.get("reviewer"), None);
    assert_eq!(
        resolved[0].payload["reason"],
        "The session closed while waiting for an answer."
    );
    assert_eq!(
        resolved[0].payload["request_id"],
        requested[0].payload["request_id"]
    );
    assert_eq!(resolved[1].payload["reason"], "second reason");
    assert_eq!(resolved[1].payload.get("request_id"), None);
    for (done, reason) in completed(&lines)
        .into_iter()
        .zip(["first reason", "second reason"])
    {
        assert_eq!(done.payload["status"], "denied");
        assert_eq!(done.payload["reason"], "reviewer");
        assert_eq!(
            text_first(done),
            format!(
                "The reviewer blocked this call: {reason} Respect this boundary and find \
                 another way to do the task. It did not run."
            )
        );
    }
    assert_eq!(reviewer.requests().len(), 4);
    assert!(tool.ran().is_empty());
}

/// `close` taken while a failed review's escalation waits denies the closed
/// request by `cancel`, with no stage recorded: only a later call, denied
/// with no request raised, names the failed stage.
#[test]
fn close_taken_during_a_failed_review_names_the_failed_stage_on_later_calls() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(instant_retry());
    // Each of the two calls fails its send and its one retry.
    let reviewer = session.reviewer(vec![timed_out(), timed_out(), timed_out(), timed_out()]);
    let closer = on_request(&session, {
        let inbox = session.inbox.clone();
        move |_| {
            inbox.send(Delivery::Close(ignore())).unwrap();
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    closer.join().unwrap();
    // One `permission_requested`, then two `permission_resolved`, with one
    // `usage_recorded` per failed send: each call's send and its retry.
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
                "usage_recorded",
                "permission_requested",
            ][..],
            &[
                "permission_resolved",
                "usage_recorded",
                "usage_recorded",
                "usage_recorded",
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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
    let requested: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionRequested)
        .collect();
    assert_eq!(requested.len(), 1);
    assert_eq!(
        requested[0].payload["escalation"],
        json!({
            "cause": "reviewer_failed",
            "error": {"code": "timeout", "message": "the reviewer timed out"},
        })
    );
    let resolved: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    assert_eq!(
        resolved[0].payload["request_id"],
        requested[0].payload["request_id"]
    );
    // The closed request is denied by the close, so it carries no stage
    // (`docs/events.md`, `permission_resolved`).
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert_eq!(resolved[0].payload.get("reviewer"), None);
    assert_eq!(
        resolved[0].payload["reason"],
        "The session closed while waiting for an answer."
    );
    assert_eq!(resolved[1].payload.get("request_id"), None);
    assert_eq!(
        resolved[1].payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 1})
    );
    // The closed call and the later one both say the review failed.
    for done in completed(&lines) {
        assert_eq!(done.payload["status"], "denied");
        assert_eq!(done.payload["reason"], "reviewer");
        assert_eq!(
            text_first(done),
            "The review of this call failed: the reviewer timed out (code: timeout) Nobody judged the call, \
             and it did not run. Do not work around it. Report the failure if the task needs \
             this call."
        );
    }
    assert_eq!(reviewer.requests().len(), 4);
    assert!(tool.ran().is_empty());
}

/// `close` taken while a `no_model` escalation waits denies the closed
/// request by `cancel`: only the later call, denied with no request raised,
/// denies as `no_reviewer`. No reviewer request is ever sent.
#[test]
fn close_taken_during_a_no_model_escalation_denies_later_calls_as_no_reviewer() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let closer = on_request(&session, {
        let inbox = session.inbox.clone();
        move |_| {
            inbox.send(Delivery::Close(ignore())).unwrap();
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    closer.join().unwrap();
    // The stream has one notice, one permission request, two resolutions,
    // and no reviewer `usage_recorded`: no reviewer request is ever sent.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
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
                "notice",
                "permission_requested",
            ][..],
            &[
                "permission_resolved",
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let requested: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionRequested)
        .collect();
    assert_eq!(requested.len(), 1);
    let notice = line(&lines, "notice");
    assert_eq!(notice.payload["code"], "no_model");
    assert_eq!(notice.payload["message"], r#loop::NO_MODEL_MESSAGE);
    assert_eq!(
        requested[0].payload["escalation"],
        json!({
            "cause": "reviewer_failed",
            "error": {
                "code": "no_model",
                "message": "No reviewer model is set, so every reviewed call goes to a person. Set reviewer.model."
            },
        })
    );
    let resolved: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    assert_eq!(
        resolved[0].payload["request_id"],
        requested[0].payload["request_id"]
    );
    // The closed request is denied by the close, not for want of a reviewer
    // (`docs/events.md`, `permission_resolved`).
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert_eq!(resolved[0].payload.get("reviewer"), None);
    assert_eq!(
        resolved[0].payload["reason"],
        "The session closed while waiting for an answer."
    );
    assert_eq!(resolved[1].payload.get("request_id"), None);
    assert_eq!(resolved[1].payload["decided_by"], "no_reviewer");
    assert_eq!(resolved[1].payload.get("reviewer"), None);
    assert!(tool.ran().is_empty());
}

/// `close` taken while a review escalation waits leaves a later standing
/// ask in the same reply unanswerable: it denies as the standing rule, with
/// no request raised.
#[test]
fn close_taken_during_an_escalation_leaves_a_later_standing_ask_unanswerable() {
    let reviewed = shell(None, None);
    let mut asked = TestTool::declaring("publish", "Ran it.", vec![Effect::Executes], None);
    asked.subject = Some("npm publish".to_owned());
    let asked = Arc::new(asked);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("publish", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![
            reviewed.clone() as Arc<dyn Tool>,
            asked.clone() as Arc<dyn Tool>,
        ],
    );
    session.rules.set(StandingRules {
        global: vec![Rule {
            decision: RuleDecision::Ask,
            tool: "publish".into(),
            prefix: "npm publish".into(),
            added: None,
            session_id: None,
        }],
        project: Vec::new(),
    });
    let reviewer = session.reviewer_limits(
        vec![
            Scripted::text("check"),
            Scripted::text("first reason\nblock"),
        ],
        r#loop::BlockLimits {
            consecutive: 1,
            session: 1000,
        },
    );
    let closer = on_request(&session, {
        let inbox = session.inbox.clone();
        move |_| {
            inbox.send(Delivery::Close(ignore())).unwrap();
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let lines = session.lines();
    assert_eq!(
        line(&lines, "turn_completed").payload["error"]["code"],
        "blocked"
    );
    closer.join().unwrap();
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
                "usage_recorded",
            ][..],
            &[
                "usage_recorded",
                "permission_resolved",
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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
    let requested: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionRequested)
        .collect();
    assert_eq!(requested.len(), 1);
    assert_eq!(requested[0].payload["step"], "standing_ask");
    let resolved: Vec<&Envelope> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    // The batch asks the standing ask inline, so the close lands there;
    // the review-bound call's escalation then finds no one to answer and
    // the reviewer denies it (`docs/events.md`, `permission_resolved`).
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "reviewer");
    assert_eq!(resolved[0].payload["reason"], "first reason");
    assert_eq!(resolved[0].payload.get("request_id"), None);
    assert_eq!(resolved[1].payload["decision"], "deny");
    assert_eq!(resolved[1].payload["decided_by"], "cancel");
    assert_eq!(resolved[1].payload.get("reviewer"), None);
    assert_eq!(
        resolved[1].payload["reason"],
        "The session closed while waiting for an answer."
    );
    assert_eq!(
        resolved[1].payload["request_id"],
        requested[0].payload["request_id"]
    );
    let done = completed(&lines);
    assert_eq!(done[0].payload["reason"], "reviewer");
    assert_eq!(done[1].payload["status"], "denied");
    assert_eq!(done[1].payload["reason"], "no_person");
    assert_eq!(reviewer.requests().len(), 2);
    assert!(reviewed.ran().is_empty());
    assert!(asked.ran().is_empty());
}

#[test]
fn an_unanswered_escalation_past_the_session_limit_ends_the_turn_blocked() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![calls_reply("", &[("shell", paris())])],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer_limits(
        vec![
            Scripted::text("check"),
            Scripted::text("only reason\nblock"),
        ],
        r#loop::BlockLimits {
            consecutive: 1000,
            session: 1,
        },
    );
    // Swapping in an unrelated sender drops the session's only one: the
    // session-limit escalation ends with no answer, and the exhausted budget
    // still ends the turn.
    let inbox = std::mem::replace(&mut session.inbox, mpsc::channel().0);
    inbox.send(delivery("go")).unwrap();
    drop(inbox);
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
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
                "usage_recorded",
                "permission_requested",
                "permission_resolved",
            ][..],
            &["tool_call_completed"][..],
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
    let requested = line(&lines, "permission_requested");
    assert_eq!(requested.payload["step"], "review");
    assert_eq!(
        requested.payload["escalation"],
        json!({"cause": "session_blocks", "reason": "only reason"})
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    // With no sender left nobody can answer: the denial is the close's, not
    // a reviewer's verdict (`docs/events.md`, `permission_resolved`).
    assert_eq!(resolved.payload["decided_by"], "cancel");
    assert_eq!(resolved.payload.get("reviewer"), None);
    assert_eq!(
        resolved.payload["reason"],
        "The session closed while waiting for an answer."
    );
    assert_eq!(
        resolved.payload["request_id"],
        requested.payload["request_id"]
    );
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert_eq!(done.payload["reason"], "no_person");
    let end = line(&lines, "turn_completed");
    assert_eq!(end.payload["outcome"], "failed");
    assert_eq!(end.payload["error"]["code"], "blocked");
    assert_eq!(
        end.payload["error"]["message"],
        "The reviewer blocked 1 call and no person can answer."
    );
    assert_eq!(reviewer.requests().len(), 2);
    assert!(tool.ran().is_empty());
}

#[test]
fn a_reviewer_reply_reporting_searches_records_their_count() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let mut end = fakes::reply("allow");
    end.web_searches = Some(3);
    let mut scripted = Scripted::text("allow");
    scripted.end = Ok(end);
    session.reviewer(vec![scripted]);
    let lines = go(&mut session);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let recorded: Vec<&Envelope> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].payload["web_searches"], 3);

    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    session.reviewer(vec![Scripted::text("allow")]);
    let lines = go(&mut session);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let recorded: Vec<&Envelope> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].payload.get("web_searches").is_none());
}

#[test]
fn a_remembered_allow_taken_before_the_shutdown_stands_and_the_call_never_runs() {
    let tool = shell(Some("npm test"), Some("npm"));
    let mut session =
        Session::with_tools(paired_turns(3), None, vec![tool.clone() as Arc<dyn Tool>]);
    let _reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("one\nblock"),
        Scripted::text("check"),
        Scripted::text("two\nblock"),
        Scripted::text("check"),
        Scripted::text("three\nblock"),
    ]);
    go(&mut session);
    go(&mut session);
    let (answers, answer) = mpsc::channel();
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        let cancel = Arc::clone(&session.cancel);
        move |id| {
            let remember = ReplyAnswer::Approval {
                decision: Decision::Allow,
                feedback: None,
                remember: Some(Remember {
                    scope: RememberScope::Session,
                    prefix: "npm test".into(),
                }),
            };
            // The shutdown lands as the reply is applied: after the wait's
            // one read of the signal found it live.
            let ack = contract::inbox::Ack(Box::new(move |result| {
                answers.send(result.is_ok()).unwrap();
                cancel.shutdown(143);
            }));
            inbox
                .send(Delivery::Reply(
                    Reply {
                        request_id: id,
                        answer: remember,
                    },
                    ack,
                ))
                .unwrap();
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    answered.join().unwrap();
    assert!(
        Deadline::after(support::DEADLINE)
            .recv(&answer)
            .expect("the reply's answer"),
        "the reply was accepted"
    );
    let lines = session.lines();
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "person");
    assert_eq!(
        resolved.payload["grant"],
        json!({"tool": "shell", "prefix": "npm test"})
    );
    let done = completed(&lines);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "cancelled");
    assert!(lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted));
    assert_eq!(lines.last().unwrap().kind(), EventKind::TurnCompleted);
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

/// A shutdown that closes the inbox while an escalation waits leaves the
/// request pending: no denial is written, so resuming raises it again
/// (`docs/invocation.md`, "Shutdown").
#[test]
fn a_shutdown_that_closes_the_inbox_during_an_escalation_leaves_the_request_pending() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![calls_reply("", &[("shell", paris())])],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(instant_retry());
    let reviewer = session.reviewer(vec![timed_out(), timed_out()]);
    // Swapping in an unrelated sender drops the session's only one once the
    // thread below drops it: the disconnect is the path taken, because the
    // loop is parked in `recv` when it lands.
    let inbox = std::mem::replace(&mut session.inbox, mpsc::channel().0);
    inbox.send(delivery("go")).unwrap();
    let watcher = session.log.watch();
    let clock = Arc::clone(&session.clock);
    let cancel = Arc::clone(&session.cancel);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            support::read_until(watcher, "a permission_requested line", |line| {
                line.kind() == EventKind::PermissionRequested
            });
            // The wait parks in `recv` with no deadline, so the drop below
            // disconnects it: the shutdown's wake would end the wait
            // without a disconnect instead. The park wait takes
            // [`support::DEADLINE`].
            assert!(
                clock.await_parked_unbounded(fakes::Deadline::after(support::DEADLINE)),
                "the escalation's wait parked in recv"
            );
            cancel.shutdown(143);
            drop(inbox);
        });
        // The wait ends as the idle delay ends it: no turn outcome.
        assert_eq!(session.turn(), None);
    });
    // `Session::lines` waits for a `turn_completed` the shutdown never
    // writes, so the log is read directly (`docs/testing.md`, "Waits and
    // timeouts").
    let lines: Vec<contract::Envelope> = log::read(&session.dir).unwrap();
    let kinds = kinds(&lines);
    assert_eq!(kinds.last(), Some(&EventKind::PermissionRequested));
    assert!(!kinds.contains(&EventKind::PermissionResolved));
    assert!(!kinds.contains(&EventKind::ToolCallCompleted));
    assert!(!kinds.contains(&EventKind::TurnCompleted));
    assert!(tool.ran().is_empty());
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
    assert_eq!(reviewer.requests().len(), 2);
}

#[test]
fn the_notes_prefix_every_reviewer_request_and_survive_a_second_call() {
    let notes = "## Notes that hold everywhere\n\nOur org is acme.\n\n## Notes for this project\n\nNever touch infra/prod.";
    let tool = shell(None, None);
    let mut session =
        Session::with_tools(paired_turns(2), None, vec![tool.clone() as Arc<dyn Tool>])
            .reviewer_notes(notes);
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("looks fine\nallow"),
        Scripted::text("check"),
        Scripted::text("looks fine\nallow"),
    ]);
    let _first = go(&mut session);
    let _second = go(&mut session);
    assert_eq!(tool.ran().len(), 2);

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert!(
            request.system_prompt.starts_with("## shared\n"),
            "{:?}",
            request.system_prompt
        );
        assert!(
            request.system_prompt.ends_with(&format!("\n\n{notes}")),
            "{:?}",
            request.system_prompt
        );
    }
    // Both stages and both calls carry byte-identical prefixes: the notes
    // sit ahead of every reviewer pass, so every pass extends one cache
    // chain (`docs/prompt-cache.md`, "Rules for other areas").
    assert!(
        requests
            .iter()
            .all(|r| r.system_prompt == requests[0].system_prompt),
        "{requests:?}"
    );
}

/// A stage-1 allow's usage names the call it reviewed: the payload's
/// `reviewer.action_id` is the call's own id, while the envelope's action
/// stays absent so the call's fold doesn't count the review as its spend.
#[test]
fn a_stage_1_allow_marks_its_usage_with_the_call() {
    let (_, _, _, lines) = reviewed_turn(vec![Scripted::text("allow")]);
    // The full turn has the expected event kinds and counts.
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requested = line(&lines, "tool_call_requested");
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.action_id, requested.action_id);
    let id = resolved.action_id.as_ref().unwrap().0.clone();
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].action_id, None);
    assert_eq!(
        review[0].payload["reviewer"],
        json!({"purpose": "stage_1", "action_id": id})
    );
}

/// A check then an allow marks both usages with the call, each under its
/// own stage.
#[test]
fn a_check_then_an_allow_marks_both_usages_with_the_call() {
    let (_, _, _, lines) = reviewed_turn(vec![
        Scripted::text("check"),
        Scripted::text("looks fine\nallow"),
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            2,
        ),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    let id = resolved.action_id.as_ref().unwrap().0.clone();
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 2);
    let mut stages: Vec<_> = review
        .iter()
        .map(|line| line.payload["reviewer"]["purpose"].as_str().unwrap())
        .collect();
    stages.sort_unstable();
    assert_eq!(stages, ["stage_1", "stage_2"]);
    for line in review {
        assert_eq!(line.action_id, None);
        assert_eq!(line.payload["reviewer"]["action_id"], id);
    }
}

/// A re-ask carries its stage's purpose: both requests of a first stage
/// read as `stage_1`.
#[test]
fn a_re_ask_keeps_its_stage() {
    let (_, _, _, lines) = reviewed_turn(vec![
        Scripted::text("maybe ZQX-UNREAD"),
        Scripted::text("allow"),
    ]);
    // The full turn has the expected event kinds and counts.
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 1})
    );
    let id = resolved.action_id.as_ref().unwrap().0.clone();
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 2);
    for (n, usage) in review.iter().enumerate() {
        assert_eq!(usage.action_id, None, "review {n}");
        assert_eq!(
            usage.payload["reviewer"],
            json!({"purpose": "stage_1", "action_id": id}),
            "review {n}"
        );
    }
}

#[test]
fn a_reviewed_call_counts_only_the_session_model_requests() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool as Arc<dyn Tool>],
    );
    let counting = CountingHooks::new();
    session.looped = session
        .looped
        .take()
        .map(|looped| looped.hooks(Arc::clone(&counting) as Arc<dyn contract::hook::Hooks>));
    let reviewer = session.reviewer(vec![Scripted::text("allow")]);
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    // The step's request and the reply's: the reviewer's own request never
    // reached the hook.
    assert_eq!(counting.calls(), 2);
    assert_eq!(session.requests().len(), 2);
    assert_eq!(reviewer.requests().len(), 1);
}

/// A reviewer block below the escalation limits leaves the call's declared
/// effects on its decision, which raised no request and started nothing.
#[test]
fn a_block_below_the_limits_logs_the_calls_declared_effects() {
    let (session, tool, reviewer, lines) = reviewed_turn(vec![
        Scripted::text("check"),
        Scripted::text("force-pushes to main\nblock"),
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(resolved.payload.get("request_id"), None);
    assert_eq!(resolved.payload["effects"], json!(["executes"]));
    assert_eq!(resolved.payload["reversible"], true);
    assert_eq!(resolved.payload.get("paths"), None);
    assert_eq!(resolved.payload.get("always_reviewed"), None);
    assert_eq!(resolved.payload.get("arguments"), None);
    assert_eq!(resolved.payload.get("changed_by"), None);
    assert!(tool.ran().is_empty());
    assert_eq!(reviewer.requests().len(), 2);
    assert_eq!(session.requests().len(), 2);
}

/// A headless block at the limit is denied with no request, and its
/// decision carries the call's declared effects.
#[test]
fn a_headless_block_at_the_limit_logs_the_calls_declared_effects() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    session.reviewer_limits(
        vec![
            Scripted::text("check"),
            Scripted::text("force-pushes to main\nblock"),
        ],
        r#loop::BlockLimits {
            consecutive: 1,
            session: 20,
        },
    );
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Failed));
    let lines = session.lines();
    assert_eq!(
        line(&lines, "turn_completed").payload["error"]["code"],
        "blocked"
    );
    let expected = [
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
            "usage_recorded",
            "permission_resolved",
            "tool_call_completed",
        ][..],
        support::ENDED,
    ]
    .concat();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &expected,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    assert_eq!(resolved.payload.get("request_id"), None);
    assert_eq!(resolved.payload["effects"], json!(["executes"]));
    assert_eq!(resolved.payload["reversible"], true);
    assert!(tool.ran().is_empty());
}

/// A headless reviewer failure denies with no request, and its decision
/// carries the call's declared effects.
#[test]
fn a_headless_reviewer_failure_logs_the_calls_declared_effects() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(instant_retry())
    .answerable(false);
    session.reviewer(vec![timed_out(), timed_out()]);
    let lines = go(&mut session);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 1})
    );
    assert_eq!(resolved.payload["effects"], json!(["executes"]));
    assert_eq!(resolved.payload["reversible"], true);
    assert!(tool.ran().is_empty());
}

/// A denial with no reviewer set up carries the call's declared effects.
#[test]
fn a_denial_with_no_reviewer_logs_the_calls_declared_effects() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    session.looped = session.looped.take().map(|l| {
        l.reviewer(
            Err(Failure {
                code: ErrorCode::CredentialMissing,
                message: "No key for the reviewer's provider.".into(),
                retry_after_ms: None,
                provider: None,
            }),
            r#loop::BlockLimits::default(),
        )
    });
    let lines = go(&mut session);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 0)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "no_reviewer");
    assert_eq!(resolved.payload.get("reviewer"), None);
    assert_eq!(resolved.payload.get("request_id"), None);
    assert_eq!(resolved.payload["effects"], json!(["executes"]));
    assert_eq!(resolved.payload["reversible"], true);
    assert!(tool.ran().is_empty());
}

/// An always-reviewed call's denial carries `always_reviewed` with its
/// declared paths.
#[test]
fn an_always_reviewed_call_logs_always_reviewed_on_its_denial() {
    let mut declaring = TestTool::declaring(
        "shell",
        "Ran it.",
        vec![Effect::Executes],
        Some(vec!["/w/a.txt".into()]),
    );
    declaring.always_reviewed = true;
    let tool = Arc::new(declaring);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    session.reviewer(vec![Scripted::text("check"), Scripted::text("no\nblock")]);
    let lines = go(&mut session);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["effects"], json!(["executes"]));
    assert_eq!(resolved.payload["reversible"], true);
    assert_eq!(resolved.payload["paths"], json!(["/w/a.txt"]));
    assert_eq!(resolved.payload["always_reviewed"], true);
    assert_eq!(resolved.payload.get("arguments"), None);
    assert_eq!(resolved.payload.get("changed_by"), None);
    assert!(tool.ran().is_empty());
}

/// At the consecutive limit the block escalates: the first denial has the
/// effects with no request, while the person's denial answers a request
/// that has them and carries none itself.
#[test]
fn a_block_a_person_answers_leaves_the_effects_on_the_request_alone() {
    let tool = shell(None, None);
    let mut session =
        Session::with_tools(paired_turns(2), None, vec![tool.clone() as Arc<dyn Tool>]);
    session.reviewer_limits(
        vec![
            Scripted::text("check"),
            Scripted::text("first reason\nblock"),
            Scripted::text("check"),
            Scripted::text("second reason\nblock"),
        ],
        r#loop::BlockLimits {
            consecutive: 2,
            session: 20,
        },
    );
    // The first block is below the limit: denied with no request.
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let first = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&first)),
        &(kinds_with(&["permission_resolved", "tool_call_completed"], 2)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let denied = line(&first, "permission_resolved");
    assert_eq!(denied.payload.get("request_id"), None);
    assert_eq!(denied.payload["effects"], json!(["executes"]));
    assert_eq!(denied.payload["reversible"], true);
    // The second block is at the limit: escalated, and the person denies.
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| {
            inbox
                .send(reply_delivery(id, deny(Some("not this"))))
                .unwrap()
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    answered.join().unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_next(
            &[
                "permission_requested",
                "permission_resolved",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requested = line(&lines, "permission_requested");
    assert_eq!(requested.payload["effects"], json!(["executes"]));
    assert_eq!(requested.payload["reversible"], true);
    let persons = line(&lines, "permission_resolved");
    assert_eq!(persons.payload["decision"], "deny");
    assert_eq!(persons.payload["decided_by"], "person");
    assert_eq!(
        persons.payload["request_id"],
        requested.payload["request_id"]
    );
    assert_eq!(persons.payload.get("effects"), None);
    assert_eq!(persons.payload.get("reversible"), None);
    assert_eq!(persons.payload.get("paths"), None);
    assert_eq!(persons.payload.get("always_reviewed"), None);
    assert_eq!(persons.payload.get("arguments"), None);
    assert_eq!(persons.payload.get("changed_by"), None);
    assert!(tool.ran().is_empty());
}

fn always_reviewed_tool() -> Arc<TestTool> {
    let mut declaring = TestTool::declaring("shell", "Ran it.", vec![Effect::Executes], None);
    declaring.always_reviewed = true;
    Arc::new(declaring)
}

/// An always-reviewed call writes `always_reviewed` on its start, its
/// allow and its request; an ordinary call writes the key nowhere.
#[test]
fn an_always_reviewed_call_starts_and_asks_with_always_reviewed() {
    // Allowed by the reviewer: the allow and the start carry the key.
    let tool = always_reviewed_tool();
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    session.reviewer(vec![Scripted::text("allow")]);
    let lines = go(&mut session);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["always_reviewed"], true);
    let started = line(&lines, "tool_call_started");
    assert_eq!(started.payload["always_reviewed"], true);
    assert_eq!(tool.ran().len(), 1);
    // Escalated to a person: the request carries the key, the denial does not.
    let tool = always_reviewed_tool();
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    session.reviewer_limits(
        vec![Scripted::text("check"), Scripted::text("no\nblock")],
        r#loop::BlockLimits {
            consecutive: 1,
            session: 20,
        },
    );
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, deny(None))).unwrap()
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    answered.join().unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_requested",
                "permission_resolved",
                "tool_call_completed",
            ],
            2,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requested = line(&lines, "permission_requested");
    assert_eq!(requested.payload["always_reviewed"], true);
    let persons = line(&lines, "permission_resolved");
    assert_eq!(persons.payload.get("always_reviewed"), None);
    assert!(tool.ran().is_empty());
    // An ordinary tool writes the key nowhere.
    let (session, tool, _, lines) = reviewed_turn(vec![Scripted::text("allow")]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(session.requests().len(), 2);
    assert_eq!(tool.ran().len(), 1);
    assert_eq!(
        line(&lines, "tool_call_started")
            .payload
            .get("always_reviewed"),
        None
    );
    assert_eq!(
        line(&lines, "permission_resolved")
            .payload
            .get("always_reviewed"),
        None
    );
}

/// A reviewer allow carries the call's effects on its decision, matching
/// the start that follows it.
#[test]
fn a_reviewer_allow_logs_the_calls_effects_on_its_resolution() {
    let (session, tool, reviewer, lines) = reviewed_turn(vec![Scripted::text("allow")]);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(kinds_with(
            &[
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            1,
        )),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload.get("request_id"), None);
    assert_eq!(resolved.payload["effects"], json!(["executes"]));
    assert_eq!(resolved.payload["reversible"], true);
    assert_eq!(resolved.payload.get("paths"), None);
    assert_eq!(resolved.payload.get("always_reviewed"), None);
    assert_eq!(resolved.payload.get("arguments"), None);
    assert_eq!(resolved.payload.get("changed_by"), None);
    let started = line(&lines, "tool_call_started");
    assert_eq!(started.payload["effects"], json!(["executes"]));
    assert_eq!(started.payload["reversible"], true);
    assert_eq!(tool.ran().len(), 1);
    assert_eq!(reviewer.requests().len(), 1);
    assert_eq!(session.requests().len(), 2);
}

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

/// A cancel that lands after a reviewer allow and before the start leaves
/// the allow's effects in the log with no start.
#[test]
fn a_reviewer_allow_cancelled_before_its_start_keeps_the_effects() {
    let reviewed = TestTool::declaring("reviewed", "Reviewed done.", vec![Effect::Executes], None);
    let ask = shell(Some("npm publish"), None);
    let mut session = Session::with_tools(
        vec![calls_reply(
            "",
            &[("reviewed", paris()), ("shell", paris())],
        )],
        None,
        vec![
            Arc::new(reviewed) as Arc<dyn Tool>,
            ask.clone() as Arc<dyn Tool>,
        ],
    );
    session
        .rules
        .set(standing("shell", RuleDecision::Ask, "npm publish"));
    session.reviewer(vec![Scripted::text("allow")]);
    session.inbox.send(delivery("go")).unwrap();
    let inbox = session.inbox.clone();
    let cancel = Arc::clone(&session.cancel);
    let answered = on_request(&session, move |_| {
        // The first call is already allowed; the cancel lands while the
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
                "usage_recorded",
            ][..],
            &[
                "permission_resolved",
                "tool_call_completed",
                "tool_call_completed",
            ][..],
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
    // The cancel landed before write-back, so the fanned-out allow is
    // discarded: no resolution for the approved call. Its cancelled send
    // still records its `stage_1` usage, as every reviewer request does
    // however it ended. The standing ask's round-trip ran inline, so its
    // deny-by-cancel stays. The approved call never started.
    // The fanned-out request went out before the cancel landed, so its
    // cancelled send records exactly one `stage_1` usage.
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].payload["reviewer"]["purpose"], json!("stage_1"));
    let resolved: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert!(lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted));
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

/// A transient stage-1 failure is sent once more, and the retry's verdict
/// runs the call: two reviewer requests, one per send, each with its own
/// `stage_1` usage line.
#[test]
fn a_transient_stage_1_failure_retries_then_allows() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was unavailable".into(),
            retry_after_ms: None,
            provider: None,
        }),
        Scripted::text("allow"),
    ]);
    let lines = go(&mut session);
    assert_eq!(tool.ran().len(), 1);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].conversation.len(), 4);
    assert_eq!(requests[0].previous_end, None);
    // The retry extends the complete first-stage request with this call's
    // effects item and the first-pass instruction; the failed response is
    // not part of the cache chain.
    assert_eq!(requests[1].conversation.len(), 6);
    assert_eq!(
        &requests[1].conversation[..requests[0].conversation.len()],
        &requests[0].conversation[..]
    );
    assert_eq!(
        requests[1].previous_end,
        Some(requests[0].conversation.len())
    );
    let appended = &requests[1].conversation[requests[0].conversation.len()..];
    assert_eq!(appended.len(), 2);
    assert!(user_text(&appended[0]).starts_with("Call under review:"));
    assert!(user_text(&appended[1]).starts_with("## first-pass\n"));
    assert!(
        !requests[1]
            .system_prompt
            .contains("the reviewer was unavailable")
    );
    for input in requests[1].conversation.iter() {
        assert!(!format!("{input:?}").contains("the reviewer was unavailable"));
    }
    let id = resolved.action_id.as_ref().unwrap().0.clone();
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 2);
    for (n, usage) in review.iter().enumerate() {
        assert_eq!(usage.action_id, None, "review {n}");
        assert_eq!(
            usage.payload["reviewer"],
            json!({"purpose": "stage_1", "action_id": id}),
            "review {n}"
        );
    }
}

/// A transient stage-2 failure is sent once more: three requests, and the
/// retry's verdict allows at stage 2.
#[test]
fn a_transient_stage_2_failure_retries_then_allows() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::failed(Failure {
            code: ErrorCode::ConnectionFailed,
            message: "the connection dropped".into(),
            retry_after_ms: None,
            provider: None,
        }),
        Scripted::text("looks fine\nallow"),
    ]);
    let lines = go(&mut session);
    assert_eq!(tool.ran().len(), 1);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 3);
    // Item order and count: `docs/permissions.md`, "What it is shown", and
    // `docs/prompt-cache.md`, "Rules for other areas".
    assert_eq!(requests[0].conversation.len(), 4);
    assert_eq!(requests[1].conversation.len(), 6);
    assert_eq!(requests[2].conversation.len(), 8);
    assert_eq!(
        requests[1].previous_end,
        Some(requests[0].conversation.len())
    );
    assert_eq!(
        requests[2].previous_end,
        Some(requests[1].conversation.len())
    );
    assert_eq!(
        &requests[2].conversation[..requests[1].conversation.len()],
        &requests[1].conversation[..]
    );
    let id = resolved.action_id.as_ref().unwrap().0.clone();
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 3);
    for (n, purpose) in ["stage_1", "stage_2", "stage_2"].iter().enumerate() {
        assert_eq!(
            review[n].payload["reviewer"],
            json!({"purpose": purpose, "action_id": id}),
            "review {n}"
        );
    }
}

/// Ticket t-2216: the configured retry budget also applies to review requests.
#[test]
fn two_transient_reviewer_failures_then_allow_use_the_configured_retry_budget() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    })
    .answerable(false);
    let transient = || {
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was unavailable".into(),
            retry_after_ms: None,
            provider: None,
        })
    };
    let reviewer = session.reviewer(vec![transient(), transient(), Scripted::text("allow")]);
    let lines = go(&mut session);
    assert_eq!(
        reviewer.requests().len(),
        3,
        "two retryable failures must reach the third scripted allow with attempts=3; permission result: {:?}",
        line(&lines, "permission_resolved").payload
    );
    assert_eq!(
        line(&lines, "permission_resolved").payload["decision"],
        "allow"
    );
    assert_eq!(tool.ran().len(), 1);
}

/// Exhausting the configured retry budget denies the unjudged call.
#[test]
fn transient_failures_exhaust_the_configured_retry_budget() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 1,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    })
    .answerable(false);
    let reviewer = session.reviewer(vec![
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was unavailable".into(),
            retry_after_ms: None,
            provider: None,
        }),
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was still unavailable".into(),
            retry_after_ms: None,
            provider: None,
        }),
    ]);
    let lines = go(&mut session);
    assert_eq!(reviewer.requests().len(), 2);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(
        resolved.payload["reason"],
        "the reviewer was still unavailable"
    );
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 1})
    );
    assert_eq!(resolved.payload.get("request_id"), None);
    assert!(tool.ran().is_empty());
}

/// An unreadable verdict, then a transient failure, then a readable
/// verdict: three requests, one retry and one re-ask.
#[test]
fn an_unreadable_verdict_then_a_transient_failure_retries_then_reads() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![
        Scripted::text("maybe ZQX-RETRY-UNREAD"),
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was unavailable".into(),
            retry_after_ms: None,
            provider: None,
        }),
        Scripted::text("allow"),
    ]);
    let lines = go(&mut session);
    assert_eq!(tool.ran().len(), 1);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 3);
    for (n, request) in requests.iter().enumerate().skip(1) {
        assert!(
            user_text(request.conversation.last().unwrap())
                .starts_with("Your reply could not be read: "),
            "request {n} re-sends the stage with the note"
        );
    }
    let id = resolved.action_id.as_ref().unwrap().0.clone();
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 3);
    for (n, usage) in review.iter().enumerate() {
        assert_eq!(
            usage.payload["reviewer"],
            json!({"purpose": "stage_1", "action_id": id}),
            "review {n}"
        );
    }
}

/// A transport timeout retries once, then escalates with the final failure.
#[test]
fn a_transport_timeout_retries_once_then_escalates() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 1,
        initial: Duration::from_millis(2_000),
        max: Duration::from_millis(60_000),
    });
    let timeout = || {
        Scripted::failed(Failure {
            code: ErrorCode::Timeout,
            message: "the reviewer timed out".into(),
            retry_after_ms: None,
            provider: None,
        })
    };
    let reviewer = session.reviewer(vec![timeout(), timeout()]);
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, allow())).unwrap()
    });
    session.inbox.send(delivery("go")).unwrap();
    let clock = Arc::clone(&session.clock);
    let until = clock.origin() + Duration::from_millis(2_000);
    let finished = spawn_run(&mut session);
    assert!(
        clock.await_parked(until, Deadline::after(support::DEADLINE)),
        "the timeout retry parks for the first backoff"
    );
    clock.advance_when_parked(
        Some(until),
        None,
        Duration::from_millis(2_000),
        &Deadline::after(support::DEADLINE),
    );
    let lines = session.lines();
    answered.join().unwrap();
    session.inbox.send(Delivery::Close(ignore())).unwrap();
    let ran = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("run ended in time");
    assert!(ran.is_ok(), "{ran:?}");

    assert_eq!(reviewer.requests().len(), 2);
    assert_eq!(
        line(&lines, "permission_requested").payload["escalation"],
        json!({
            "cause": "reviewer_failed",
            "error": {"code": "timeout", "message": "the reviewer timed out"},
        })
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "person");
    assert_eq!(tool.ran().len(), 1);
}

/// The callback's own deadline escalates immediately, without a reviewer retry.
#[test]
fn a_callback_deadline_timeout_escalates_without_retry() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    });
    // The deadline's public code is `timeout`, as a transport timeout's is;
    // the failure's `should_retry: Some(false)` alone keeps it from retrying.
    let reviewer = session.reviewer(vec![Scripted {
        end: Err(CallError::Failed {
            failure: Failure {
                code: ErrorCode::Timeout,
                message: "host.model: the callback's deadline passed".into(),
                retry_after_ms: None,
                provider: None,
            },
            should_retry: Some(false),
            usage: Box::new(fakes::unnamed_usage()),
        }),
        ..Scripted::text("")
    }]);
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, allow())).unwrap()
    });
    let lines = go(&mut session);
    answered.join().unwrap();

    assert_eq!(reviewer.requests().len(), 1);
    assert_eq!(
        line(&lines, "permission_requested").payload["escalation"],
        json!({
            "cause": "reviewer_failed",
            "error": {
                "code": "timeout",
                "message": "host.model: the callback's deadline passed",
            },
        })
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "person");
    assert_eq!(tool.ran().len(), 1);
}

/// With no attempts configured, a transient failure is never retried.
#[test]
fn a_reviewer_with_no_retry_attempts_sends_once() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 0,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    })
    .answerable(false);
    let reviewer = session.reviewer(vec![Scripted::failed(Failure {
        code: ErrorCode::ProviderUnavailable,
        message: "the reviewer was unavailable".into(),
        retry_after_ms: None,
        provider: None,
    })]);
    let lines = go(&mut session);
    assert_eq!(reviewer.requests().len(), 1);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert!(tool.ran().is_empty());
}

/// A batch whose fanned-out stage-1 sends fail transiently retries each
/// call serially: four requests, and each call's two `stage_1` usage lines
/// come before its `permission_resolved`, in request order.
#[test]
fn a_transient_batch_stage_1_failure_retries_serially() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    });
    let failed = || {
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was unavailable".into(),
            retry_after_ms: None,
            provider: None,
        })
    };
    let reviewer = session.reviewer(vec![
        failed(),
        failed(),
        Scripted::text("allow"),
        Scripted::text("allow"),
    ]);
    let lines = go(&mut session);
    let mut requests = reviewer.requests();
    requests.sort_by_key(|request| request.conversation.len());
    assert_eq!(requests.len(), 4);
    // The two-call batch pre-sends call one (4 inputs), then extends that
    // whole request with call two's history, effects item and instruction
    // (7 inputs). Each transient retry extends its own whole stage-one
    // request with a fresh effects item and instruction.
    assert_eq!(requests[0].conversation.len(), 4);
    assert_eq!(requests[0].previous_end, None);
    assert_eq!(requests[1].conversation.len(), 6);
    assert_eq!(
        &requests[1].conversation[..requests[0].conversation.len()],
        &requests[0].conversation[..]
    );
    assert_eq!(
        requests[1].previous_end,
        Some(requests[0].conversation.len())
    );
    assert_eq!(requests[2].conversation.len(), 7);
    assert_eq!(
        &requests[2].conversation[..requests[0].conversation.len()],
        &requests[0].conversation[..]
    );
    assert_eq!(
        requests[2].previous_end,
        Some(requests[0].conversation.len())
    );
    assert_eq!(requests[3].conversation.len(), 9);
    assert_eq!(
        &requests[3].conversation[..requests[2].conversation.len()],
        &requests[2].conversation[..]
    );
    assert_eq!(
        requests[3].previous_end,
        Some(requests[2].conversation.len())
    );
    for (n, request) in requests.iter().enumerate().skip(1) {
        assert!(
            request
                .conversation
                .iter()
                .all(|input| !format!("{input:?}").contains("the reviewer was unavailable")),
            "retry {n} does not include the failed response"
        );
    }
    assert_eq!(tool.ran().len(), 2);
    let requested: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallRequested)
        .collect();
    let resolved: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    for (n, (requested, resolved)) in requested.iter().zip(resolved.iter()).enumerate() {
        assert_eq!(resolved.action_id, requested.action_id, "call {n}");
        assert_eq!(resolved.payload["decision"], "allow", "call {n}");
    }
    for (n, resolved) in resolved.iter().enumerate() {
        let id = resolved.action_id.as_ref().unwrap().0.clone();
        let at = lines.iter().position(|l| l == *resolved).unwrap();
        let before: Vec<_> = lines[..at]
            .iter()
            .filter(|l| {
                l.kind() == EventKind::UsageRecorded
                    && l.payload["model"] == REVIEWER_MODEL
                    && l.payload["reviewer"] == json!({"purpose": "stage_1", "action_id": id})
            })
            .collect();
        assert_eq!(before.len(), 2, "call {n}");
    }
}

/// A batch whose pre-sent stage-2 send fails transiently retries it before
/// write-back: five requests, and each call's usages precede its decision.
#[test]
fn a_transient_batch_stage_2_failure_retries_before_write_back() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("check"),
        Scripted::failed(Failure {
            code: ErrorCode::StreamIncomplete,
            message: "the stream ended early".into(),
            retry_after_ms: None,
            provider: None,
        }),
        Scripted::text("first reason\nallow"),
        Scripted::text("second reason\nallow"),
    ]);
    let lines = go(&mut session);
    assert_eq!(reviewer.requests().len(), 5);
    assert_eq!(tool.ran().len(), 2);
    let resolved: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].payload["decision"], "allow");
    assert_eq!(resolved[0].payload["reason"], "first reason");
    assert_eq!(resolved[1].payload["decision"], "allow");
    assert_eq!(resolved[1].payload["reason"], "second reason");
    let expected = [
        vec!["stage_1", "stage_2", "stage_2"],
        vec!["stage_1", "stage_2"],
    ];
    for (n, resolved) in resolved.iter().enumerate() {
        let id = resolved.action_id.as_ref().unwrap().0.clone();
        let at = lines.iter().position(|l| l == *resolved).unwrap();
        let purposes: Vec<_> = lines[..at]
            .iter()
            .filter(|l| {
                l.kind() == EventKind::UsageRecorded
                    && l.payload["model"] == REVIEWER_MODEL
                    && l.payload["reviewer"]["action_id"] == json!(id)
            })
            .map(|l| {
                l.payload["reviewer"]["purpose"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(purposes, expected[n], "call {n}");
    }
}

/// A batch stage-1 re-ask followed by a transient failure retries with the
/// re-ask note, as the serial path does: both sends after the fan-out
/// carry the "could not be read" note.
#[test]
fn an_unreadable_batch_stage_1_then_a_transient_failure_retries_with_the_note() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![
        Scripted::text("maybe ZQX-BATCH-S1-RETRY-UNREAD"),
        Scripted::text("allow"),
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was unavailable".into(),
            retry_after_ms: None,
            provider: None,
        }),
        Scripted::text("allow"),
    ]);
    let lines = go(&mut session);
    assert_eq!(reviewer.requests().len(), 4);
    assert_eq!(tool.ran().len(), 2);
    let requests = reviewer.requests();
    for (n, request) in requests.iter().enumerate().skip(2) {
        assert!(
            user_text(request.conversation.last().unwrap())
                .starts_with("Your reply could not be read: "),
            "request {n} re-sends the stage with the note"
        );
    }
    let resolved: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    for resolved in &resolved {
        assert_eq!(resolved.payload["decision"], "allow");
    }
    let expected = [3, 1];
    for (n, resolved) in resolved.iter().enumerate() {
        let id = resolved.action_id.as_ref().unwrap().0.clone();
        let at = lines.iter().position(|l| l == *resolved).unwrap();
        let before: Vec<_> = lines[..at]
            .iter()
            .filter(|l| {
                l.kind() == EventKind::UsageRecorded
                    && l.payload["model"] == REVIEWER_MODEL
                    && l.payload["reviewer"] == json!({"purpose": "stage_1", "action_id": id})
            })
            .collect();
        assert_eq!(before.len(), expected[n], "call {n}");
    }
}

/// A batch stage-2 re-ask followed by a transient failure retries with the
/// re-ask note, as the first stage does.
#[test]
fn an_unreadable_batch_stage_2_then_a_transient_failure_retries_with_the_note() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    })
    .answerable(false);
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("check"),
        Scripted::text("maybe ZQX-BATCH-S2-RETRY-UNREAD"),
        Scripted::failed(Failure {
            code: ErrorCode::StreamIncomplete,
            message: "the stream ended early".into(),
            retry_after_ms: None,
            provider: None,
        }),
        Scripted::text("first reason\nallow"),
        Scripted::text("second reason\nallow"),
    ]);
    let lines = go(&mut session);
    assert_eq!(reviewer.requests().len(), 6);
    assert_eq!(tool.ran().len(), 2);
    let requests = reviewer.requests();
    for (n, request) in requests.iter().enumerate().skip(3).take(2) {
        assert!(
            user_text(request.conversation.last().unwrap())
                .starts_with("Your reply could not be read: "),
            "request {n} re-sends the stage with the note"
        );
    }
    let resolved: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    let expected = [
        vec!["stage_1", "stage_2", "stage_2", "stage_2"],
        vec!["stage_1", "stage_2"],
    ];
    for (n, resolved) in resolved.iter().enumerate() {
        let id = resolved.action_id.as_ref().unwrap().0.clone();
        let at = lines.iter().position(|l| l == *resolved).unwrap();
        let purposes: Vec<_> = lines[..at]
            .iter()
            .filter(|l| {
                l.kind() == EventKind::UsageRecorded
                    && l.payload["model"] == REVIEWER_MODEL
                    && l.payload["reviewer"]["action_id"] == json!(id)
            })
            .map(|l| {
                l.payload["reviewer"]["purpose"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(purposes, expected[n], "call {n}");
    }
}

/// A transient stage-1 failure parks the retry on the log's clock: still
/// parked 1 ms before the first backoff ends, with one request sent.
#[test]
fn a_transient_retry_waits_the_first_backoff() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::from_millis(2_000),
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![
        Scripted::failed(Failure {
            code: ErrorCode::RateLimited,
            message: "the reviewer was rate limited".into(),
            retry_after_ms: None,
            provider: None,
        }),
        Scripted::text("allow"),
    ]);
    session.inbox.send(delivery("go")).unwrap();
    let clock = Arc::clone(&session.clock);
    let until = clock.origin() + Duration::from_millis(2_000);
    let finished = spawn_run(&mut session);
    clock.advance_when_parked(
        Some(until),
        None,
        Duration::from_millis(1_999),
        &Deadline::after(support::DEADLINE),
    );
    assert!(
        clock.await_parked(until, Deadline::after(support::DEADLINE)),
        "the retry parks 2s out"
    );
    assert_eq!(
        reviewer.requests().len(),
        1,
        "no retry before the wait ends"
    );
    clock.advance_when_parked(
        Some(until),
        None,
        Duration::from_millis(1),
        &Deadline::after(support::DEADLINE),
    );
    let lines = session.lines();
    session.inbox.send(Delivery::Close(ignore())).unwrap();
    let ran = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("run ended in time");
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(reviewer.requests().len(), 2);
    assert_eq!(tool.ran().len(), 1);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
}

/// A transient failure carrying a longer `Retry-After` parks until the
/// provider's wait ends.
#[test]
fn a_transient_retry_waits_the_providers_retry_after() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::from_millis(2_000),
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![
        Scripted::failed(Failure {
            code: ErrorCode::RateLimited,
            message: "the reviewer was rate limited".into(),
            retry_after_ms: Some(3_000),
            provider: None,
        }),
        Scripted::text("allow"),
    ]);
    session.inbox.send(delivery("go")).unwrap();
    let clock = Arc::clone(&session.clock);
    let until = clock.origin() + Duration::from_millis(3_000);
    let finished = spawn_run(&mut session);
    clock.advance_when_parked(
        Some(until),
        None,
        Duration::from_millis(3_000),
        &Deadline::after(support::DEADLINE),
    );
    let lines = session.lines();
    session.inbox.send(Delivery::Close(ignore())).unwrap();
    let ran = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("run ended in time");
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(reviewer.requests().len(), 2);
    assert_eq!(tool.ran().len(), 1);
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
}

/// A cancel during a stage-1 retry wait decides the call cancelled: one
/// reviewer request, and the tool never runs.
#[test]
fn a_cancel_during_a_retry_wait_decides_cancel() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::from_millis(2_000),
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![Scripted::failed(Failure {
        code: ErrorCode::RateLimited,
        message: "the reviewer was rate limited".into(),
        retry_after_ms: None,
        provider: None,
    })]);
    session.inbox.send(delivery("go")).unwrap();
    let clock = Arc::clone(&session.clock);
    let cancel = Arc::clone(&session.cancel);
    let until = clock.origin() + Duration::from_millis(2_000);
    let finished = spawn_run(&mut session);
    assert!(
        clock.await_parked(until, Deadline::after(support::DEADLINE)),
        "the retry parks 2s out"
    );
    assert!(cancel.cancel());
    let lines = session.lines();
    session.inbox.send(Delivery::Close(ignore())).unwrap();
    let ran = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("run ended in time");
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(reviewer.requests().len(), 1);
    assert!(tool.ran().is_empty());
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "cancel");
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 1);
}

/// A cancel during a batch stage-1 retry wait sends no stage 2, and every
/// remaining call is decided cancelled: each fanned-out failure still
/// records its `stage_1` usage, in request order.
#[test]
fn a_cancel_during_a_batch_retry_wait_sends_no_stage_2() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::from_millis(2_000),
        max: Duration::from_millis(60_000),
    });
    let failed = || {
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was unavailable".into(),
            retry_after_ms: None,
            provider: None,
        })
    };
    let reviewer = session.reviewer(vec![failed(), failed()]);
    session.inbox.send(delivery("go")).unwrap();
    let clock = Arc::clone(&session.clock);
    let cancel = Arc::clone(&session.cancel);
    let until = clock.origin() + Duration::from_millis(2_000);
    let finished = spawn_run(&mut session);
    assert!(
        clock.await_parked(until, Deadline::after(support::DEADLINE)),
        "the retry parks 2s out"
    );
    assert!(cancel.cancel());
    let lines = session.lines();
    session.inbox.send(Delivery::Close(ignore())).unwrap();
    let ran = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("run ended in time");
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(reviewer.requests().len(), 2);
    assert!(tool.ran().is_empty());
    // Write-back decides every remaining call cancelled through its
    // existing cancel handling, which writes no decision line and sends
    // no stage 2. The pre-send records each fanned-out failure's usage
    // in request order before write-back runs.
    assert!(
        lines
            .iter()
            .all(|l| l.kind() != EventKind::PermissionResolved),
        "a cancelled batch resolves nothing"
    );
    assert!(
        lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted),
        "a cancelled batch starts nothing"
    );
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    let requested: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallRequested)
        .collect();
    assert_eq!(requested.len(), 2);
    assert_eq!(review.len(), 2, "one stage_1 line per failed send");
    for (n, (usage, requested)) in review.iter().zip(requested.iter()).enumerate() {
        let id = requested.action_id.as_ref().unwrap().0.clone();
        assert_eq!(
            usage.payload["reviewer"],
            json!({"purpose": "stage_1", "action_id": id}),
            "send {n}"
        );
    }
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

/// A cancel that lands while a fanned-out stage-1 request is in flight
/// records every send's usage with no retry wait: each in-flight send
/// returns `CallError::Cancelled`, so the retry-wait flag never sets, and
/// write-back decides every call cancelled without applying.
#[test]
fn a_cancel_during_a_batch_stage_1_request_records_every_send() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![Scripted::text("allow"), Scripted::text("allow")]);
    // Cancel as the first reviewer request is made: both fanned-out runs
    // then see the cancel and return `Cancelled` with no retry wait.
    let cancel = Arc::clone(&session.cancel);
    reviewer.on_before_call_at(1, move |_| {
        cancel.cancel();
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    let lines = session.lines();
    assert_eq!(reviewer.requests().len(), 2);
    assert!(tool.ran().is_empty());
    assert!(
        lines
            .iter()
            .all(|l| l.kind() != EventKind::PermissionResolved),
        "a cancelled batch resolves nothing"
    );
    assert!(
        lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted),
        "a cancelled batch starts nothing"
    );
    let requested: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallRequested)
        .collect();
    assert_eq!(requested.len(), 2);
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 2, "one stage_1 line per cancelled send");
    for (n, (usage, requested)) in review.iter().zip(requested.iter()).enumerate() {
        let id = requested.action_id.as_ref().unwrap().0.clone();
        assert_eq!(
            usage.payload["reviewer"],
            json!({"purpose": "stage_1", "action_id": id}),
            "send {n}"
        );
    }
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

/// A cancel during a batch stage-2 retry wait records every send's usage —
/// each call's fanned-out stage 1 and the failed stage-2 send — and every
/// call is decided cancelled with no decision line.
#[test]
fn a_cancel_during_a_batch_stage_2_retry_wait_records_every_send() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::from_millis(2_000),
        max: Duration::from_millis(60_000),
    });
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("check"),
        Scripted::failed(Failure {
            code: ErrorCode::ProviderUnavailable,
            message: "the reviewer was unavailable".into(),
            retry_after_ms: None,
            provider: None,
        }),
    ]);
    session.inbox.send(delivery("go")).unwrap();
    let clock = Arc::clone(&session.clock);
    let cancel = Arc::clone(&session.cancel);
    let until = clock.origin() + Duration::from_millis(2_000);
    let finished = spawn_run(&mut session);
    assert!(
        clock.await_parked(until, Deadline::after(support::DEADLINE)),
        "the retry parks 2s out"
    );
    assert!(cancel.cancel());
    let lines = session.lines();
    session.inbox.send(Delivery::Close(ignore())).unwrap();
    let ran = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("run ended in time");
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(reviewer.requests().len(), 3);
    assert!(tool.ran().is_empty());
    assert!(
        lines
            .iter()
            .all(|l| l.kind() != EventKind::PermissionResolved),
        "a cancelled batch resolves nothing"
    );
    assert!(
        lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted),
        "a cancelled batch starts nothing"
    );
    let requested: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallRequested)
        .collect();
    assert_eq!(requested.len(), 2);
    let expected = [vec!["stage_1", "stage_2"], vec!["stage_1"]];
    for (n, requested) in requested.iter().enumerate() {
        let id = requested.action_id.as_ref().unwrap().0.clone();
        let purposes: Vec<_> = usages(&lines)
            .into_iter()
            .filter(|l| {
                l.payload["model"] == REVIEWER_MODEL
                    && l.payload["reviewer"]["action_id"] == json!(id)
            })
            .map(|l| {
                l.payload["reviewer"]["purpose"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(purposes, expected[n], "call {n}");
    }
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

/// A cancel that lands after prefetch checked the turn but before
/// write-back applies the later calls still records every pre-sent send:
/// the first call's failure escalates at write-back, the cancel lands
/// while it waits for a person, and the second call's fanned-out send
/// records its `stage_1` usage even though write-back decides it
/// cancelled without applying.
#[test]
fn a_cancel_after_prefetch_records_every_send() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(instant_retry());
    // The fanned-out sends take the first two replies; the first call's
    // retry, at write-back, takes the third.
    let reviewer = session.reviewer(vec![timed_out(), Scripted::text("allow"), timed_out()]);
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        let cancel = Arc::clone(&session.cancel);
        move |_| {
            // Prefetch already fanned out both stage-1 sends and saw no
            // cancel; the cancel lands while write-back waits on the
            // first call's escalation.
            assert!(cancel.cancel());
            inbox.send(Delivery::Cancelled).unwrap();
        }
    });
    session.inbox.send(delivery("go")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Interrupted));
    answered.join().unwrap();
    let lines = session.lines();
    assert_eq!(reviewer.requests().len(), 3);
    assert!(tool.ran().is_empty());
    // The escalation answers deny-by-cancel; the second call is decided
    // cancelled with no decision line and never starts.
    let resolved: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert!(
        lines.iter().all(|l| l.kind() != EventKind::ToolCallStarted),
        "a cancelled batch starts nothing"
    );
    // Both fanned-out sends record one `stage_1` usage each even though only
    // the first call applies, and the first call's retry records a third.
    let requested: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallRequested)
        .collect();
    assert_eq!(requested.len(), 2);
    let review: Vec<_> = usages(&lines)
        .into_iter()
        .filter(|l| l.payload["model"] == REVIEWER_MODEL)
        .collect();
    assert_eq!(review.len(), 3, "one stage_1 line per send");
    let ids: Vec<_> = requested
        .iter()
        .map(|r| r.action_id.as_ref().unwrap().0.clone())
        .collect();
    for (id, sends) in ids.iter().zip([2, 1]) {
        let recorded = review
            .iter()
            .filter(|usage| {
                usage.payload["reviewer"] == json!({"purpose": "stage_1", "action_id": id})
            })
            .count();
        assert_eq!(recorded, sends, "stage_1 lines for {id}");
    }
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
}

/// A batch whose pre-sent stage-2 reply does not read is asked for once
/// more before write-back: five requests, and both calls allow.
#[test]
fn an_unreadable_batch_stage_2_is_asked_for_once_more() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .retry(r#loop::Retry {
        attempts: 3,
        initial: Duration::ZERO,
        max: Duration::from_millis(60_000),
    })
    .answerable(false);
    let reviewer = session.reviewer(vec![
        Scripted::text("check"),
        Scripted::text("check"),
        Scripted::text("maybe ZQX-BATCH-S2"),
        Scripted::text("first reason\nallow"),
        Scripted::text("second reason\nallow"),
    ]);
    let lines = go(&mut session);
    assert_eq!(reviewer.requests().len(), 5);
    assert_eq!(tool.ran().len(), 2);
    let resolved: Vec<_> = lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].payload["decision"], "allow");
    assert_eq!(resolved[0].payload["reason"], "first reason");
    assert_eq!(resolved[1].payload["decision"], "allow");
    assert_eq!(resolved[1].payload["reason"], "second reason");
    let expected = [
        vec!["stage_1", "stage_2", "stage_2"],
        vec!["stage_1", "stage_2"],
    ];
    for (n, resolved) in resolved.iter().enumerate() {
        let id = resolved.action_id.as_ref().unwrap().0.clone();
        let at = lines.iter().position(|l| l == *resolved).unwrap();
        let purposes: Vec<_> = lines[..at]
            .iter()
            .filter(|l| {
                l.kind() == EventKind::UsageRecorded
                    && l.payload["model"] == REVIEWER_MODEL
                    && l.payload["reviewer"]["action_id"] == json!(id)
            })
            .map(|l| {
                l.payload["reviewer"]["purpose"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(purposes, expected[n], "call {n}");
    }
}

/// The `no_model` notice a session writes for one reviewed call when its
/// reviewer failed with `failure`. An attended session is closed once the
/// escalation waits, so it needs no answer.
fn notice_for_reviewer_failure(failure: Failure, attended: bool) -> Envelope {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(attended);
    session.looped = session.looped.take().map(|looped| {
        looped.reviewer(
            Err(failure),
            r#loop::BlockLimits {
                consecutive: 4,
                session: 20,
            },
        )
    });
    let closer = attended.then(|| {
        on_request(&session, {
            let inbox = session.inbox.clone();
            move |_| {
                inbox.send(Delivery::Close(ignore())).unwrap();
            }
        })
    });
    session.inbox.send(delivery("go")).unwrap();
    session.turn();
    let lines = session.lines();
    if let Some(closer) = closer {
        closer.join().unwrap();
    }
    // `docs/permissions.md`, "How it runs", promises a `no_model` notice, not
    // how many notices the session writes, so the test asks for that one.
    lines
        .iter()
        .find(|l| l.kind() == EventKind::Notice && l.payload["code"] == "no_model")
        .expect("a no_model notice")
        .clone()
}

fn no_model_failure(message: &str) -> Failure {
    Failure {
        code: ErrorCode::NoModel,
        message: message.to_owned(),
        retry_after_ms: None,
        provider: None,
    }
}

/// A reviewer that is named but does not resolve says which reference and
/// why; a reviewer nothing names keeps the two fixed texts, attended or
/// headless. The `no_model` code is the same for both, so the code alone
/// cannot tell them apart.
#[test]
fn named_reviewer_model_resolution_failure_notice() {
    let named = "The reviewer model codex/gpt-6-luna could not be used: The provider `codex` has no model `gpt-6-luna`. Run `fiber models` and name one it lists.";
    for attended in [true, false] {
        let notice = notice_for_reviewer_failure(no_model_failure(named), attended);
        assert_eq!(notice.payload["code"], "no_model");
        assert_eq!(notice.payload["message"], named);

        let unnamed =
            notice_for_reviewer_failure(no_model_failure(r#loop::NO_MODEL_MESSAGE), attended);
        assert_eq!(unnamed.payload["code"], "no_model");
        assert_eq!(
            unnamed.payload["message"],
            if attended {
                r#loop::NO_MODEL_MESSAGE
            } else {
                HEADLESS_NO_MODEL_NOTICE
            }
        );
    }
}

#[test]
fn skipped_default_notice_explains_it_in_attended_and_headless_sessions() {
    for attended in [true, false] {
        let notice =
            notice_for_reviewer_failure(no_model_failure(r#loop::SAME_MODEL_MESSAGE), attended);
        let message = notice.payload["message"].as_str().unwrap();
        assert!(!message.contains("No reviewer model is set"));
        assert!(message.contains("default"));
        assert!(message.contains("session"));
        assert!(message.contains("reviewer.model"));
    }
}

// The second stage's verdict by tool call (`docs/permissions.md`, "Its
// verdict"): routes that declare a tool use calls on both stages. `AutoOnly`
// and `Ignored` routes use prose and declare no tool.

fn forced(_: Option<ThinkingLevel>) -> ToolChoiceSupport {
    ToolChoiceSupport::Forced
}

fn offered(_: Option<ThinkingLevel>) -> ToolChoiceSupport {
    ToolChoiceSupport::AutoOnly
}

fn none_or_auto(_: Option<ThinkingLevel>) -> ToolChoiceSupport {
    ToolChoiceSupport::AutoOrNone
}

/// A reply that calls the `verdict` tool.
fn verdict_call(reason: &str, verdict: &str) -> Scripted {
    Scripted::tool_call("verdict", json!({"reason": reason, "verdict": verdict}))
}

/// As [`reviewed_turn`], on a route that reports `by`.
fn tool_turn(
    by: fn(Option<ThinkingLevel>) -> ToolChoiceSupport,
    review: Vec<Scripted>,
) -> (Session, Arc<TestTool>, Arc<ScriptedProvider>, Vec<Envelope>) {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer_tool_choice(review, by);
    let lines = go(&mut session);
    (session, tool, reviewer, lines)
}

/// The names of the tools a request declares.
fn tool_names(request: &ModelRequest) -> Vec<&str> {
    request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

#[test]
fn verdict_tool_on_a_forcing_route_forces_stage_two_and_reads_its_call() {
    let (session, tool, reviewer, lines) = tool_turn(
        forced,
        vec![
            Scripted::text("check"),
            verdict_call("git status only reads the repository.", "allow"),
        ],
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    assert_eq!(
        resolved.payload["reason"],
        "git status only reads the repository."
    );
    assert_eq!(tool.ran().len(), 1);

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(tool_names(&requests[0]), ["verdict"]);
    assert_eq!(requests[0].tool_choice, "none");
    // The tool prefix is the same in both chains, so it always hits.
    assert_eq!(requests[1].tools, requests[0].tools);
    assert_eq!(requests[1].tool_choice, "verdict");
    // The cache chain: stage two starts with the whole stage-one request.
    assert_eq!(
        &requests[1].conversation[..requests[0].conversation.len()],
        &requests[0].conversation[..]
    );
    assert_eq!(
        requests[1].previous_end,
        Some(requests[0].conversation.len())
    );
    // Item order and count: `docs/permissions.md`, "What it is shown", and
    // `docs/prompt-cache.md`, "Rules for other areas".
    let second_stage = &requests[1].conversation;
    assert!(user_text(&second_stage[second_stage.len() - 2]).starts_with("## second-pass\n"));
    assert!(user_text(second_stage.last().unwrap()).starts_with("The reviewer must judge this"));
    // The session's own requests never carry the reviewer's tool.
    for request in session.requests() {
        assert!(!tool_names(&request).contains(&"verdict"));
        assert_eq!(request.tool_choice, "auto");
    }
}

#[test]
fn verdict_tool_block_returns_the_reason_and_the_turn_continues() {
    let (_, tool, reviewer, lines) = tool_turn(
        forced,
        vec![
            Scripted::text("check"),
            verdict_call("force-pushes to main", "block"),
        ],
    );
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "deny");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(resolved.payload["reason"], "force-pushes to main");
    assert!(!kinds(&lines).contains(&EventKind::PermissionRequested));
    let done = completed(&lines)[0];
    assert_eq!(done.payload["status"], "denied");
    assert!(text_first(done).contains("force-pushes to main"));
    assert!(tool.ran().is_empty());
    assert_eq!(reviewer.requests().len(), 2);
}

#[test]
fn verdict_tool_stage_two_reply_with_no_call_is_asked_for_once_more() {
    let (_, tool, reviewer, lines) = tool_turn(
        forced,
        vec![
            Scripted::text("check"),
            Scripted::text("looks fine\nallow"),
            verdict_call("reads only", "allow"),
        ],
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 3);
    let second_stage = &requests[2].conversation;
    assert!(user_text(&second_stage[second_stage.len() - 3]).starts_with("## second-pass\n"));
    let call_item = user_text(&second_stage[second_stage.len() - 2]);
    assert!(call_item.starts_with("The reviewer must judge this shell call."));
    assert!(call_item.contains(r#"{"city":"Paris"}"#));
    let note = user_text(second_stage.last().unwrap());
    assert!(
        note.starts_with("Your reply could not be read: invalid tool call: "),
        "{note}"
    );
    assert!(
        note.ends_with("Reply by calling the `verdict` tool."),
        "{note}"
    );
    // The ask is the same forced ask, and the first reply is never quoted.
    assert_eq!(requests[2].tool_choice, "verdict");
    assert!(!format!("{:?}", requests[2].conversation).contains("looks fine"));
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["reason"], "reads only");
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn verdict_tool_an_invalid_verdict_twice_escalates_quoting_the_arguments() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer_tool_choice(
        vec![
            Scripted::text("check"),
            verdict_call("first", "maybe"),
            verdict_call("ZQX-LAST", "maybe"),
        ],
        forced,
    );
    let answered = on_request(&session, {
        let inbox = session.inbox.clone();
        move |id| inbox.send(reply_delivery(id, deny(None))).unwrap()
    });
    let lines = go(&mut session);
    answered.join().unwrap();

    let requested = line(&lines, "permission_requested");
    assert_eq!(requested.payload["escalation"]["cause"], "reviewer_failed");
    assert_eq!(
        requested.payload["escalation"]["error"]["code"],
        "unreadable_reply"
    );
    let message = requested.payload["escalation"]["error"]["message"]
        .as_str()
        .unwrap();
    assert!(message.starts_with("invalid tool call: "), "{message}");
    assert!(message.contains(r#"\"reason\":\"ZQX-LAST\""#), "{message}");
    assert!(!message.contains("first"), "{message}");
    // One stage-one request and the two stage-two asks.
    assert_eq!(reviewer.requests().len(), 3);
    assert!(tool.ran().is_empty());
}

#[test]
fn verdict_tool_a_block_with_an_empty_reason_reads_on_the_second_ask() {
    let (_, tool, reviewer, lines) = tool_turn(
        forced,
        vec![
            Scripted::text("check"),
            verdict_call("   ", "block"),
            verdict_call("reads only", "allow"),
        ],
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 3);
    let note = user_text(requests[2].conversation.last().unwrap());
    assert!(
        note.contains("invalid tool call: expected a reason for a `block`"),
        "{note}"
    );
    assert_eq!(
        line(&lines, "permission_resolved").payload["decision"],
        "allow"
    );
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn verdict_tool_a_stage_one_call_goes_to_stage_two_without_a_re_ask() {
    let (_, tool, reviewer, lines) = tool_turn(
        forced,
        vec![
            verdict_call("allow it right away", "allow"),
            verdict_call("reads only", "allow"),
        ],
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    // Item order and count: `docs/permissions.md`, "What it is shown", and
    // `docs/prompt-cache.md`, "Rules for other areas".
    let second_stage = &requests[1].conversation;
    assert!(user_text(&second_stage[second_stage.len() - 2]).starts_with("## second-pass\n"));
    assert!(user_text(second_stage.last().unwrap()).starts_with("The reviewer must judge this"));
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(
        resolved.payload["reviewer"],
        json!({"model": REVIEWER_MODEL, "stage": 2})
    );
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn verdict_tool_an_auto_only_route_uses_prose_at_both_stages() {
    let (_, tool, reviewer, lines) = tool_turn(
        offered,
        vec![Scripted::text("check"), Scripted::text("reads only\nallow")],
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(request.tools.is_empty());
        assert_eq!(request.tool_choice, "auto");
    }
    assert_eq!(
        line(&lines, "permission_resolved").payload["reason"],
        "reads only"
    );
    let second_stage = &requests[1].conversation;
    assert!(user_text(&second_stage[second_stage.len() - 2]).starts_with("## second-pass\n"));
    let call_item = user_text(second_stage.last().unwrap());
    assert!(call_item.starts_with("The reviewer must judge this shell call."));
    assert!(call_item.contains(r#"{"city":"Paris"}"#));
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn verdict_tool_an_auto_only_route_that_calls_any_offered_tool_finishes_after_one_request() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer_calling_offered_tool(
        json!({"reason": "git status only reads.", "verdict": "allow"}),
        "allow",
        offered,
    );
    let lines = go(&mut session);

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].tools.is_empty());
    assert_eq!(requests[0].tool_choice, "auto");
    let resolved = line(&lines, "permission_resolved");
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "reviewer");
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn verdict_tool_a_route_taking_none_sends_none_then_auto() {
    let (_, tool, reviewer, _) = tool_turn(
        none_or_auto,
        vec![Scripted::text("check"), verdict_call("reads only", "allow")],
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].tool_choice, "none");
    assert_eq!(requests[1].tool_choice, "auto");
    assert_eq!(requests[1].tools, requests[0].tools);
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn verdict_tool_support_is_asked_at_each_stages_own_level() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    );
    // Only the second stage's level, medium, takes a forced choice.
    let reviewer = session.reviewer_tool_choice_thinking(
        vec![Scripted::text("check"), verdict_call("reads only", "allow")],
        |level| {
            if level == Some(ThinkingLevel::Medium) {
                ToolChoiceSupport::Forced
            } else {
                ToolChoiceSupport::AutoOnly
            }
        },
        vec![ThinkingLevel::Minimal, ThinkingLevel::Medium],
    );
    go(&mut session);
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].thinking, Some(ThinkingLevel::Minimal));
    assert!(requests[0].tools.is_empty());
    assert_eq!(requests[0].tool_choice, "auto");
    assert_eq!(requests[1].thinking, Some(ThinkingLevel::Medium));
    assert_eq!(tool_names(&requests[1]), ["verdict"]);
    assert_eq!(requests[1].tool_choice, "verdict");
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn verdict_tool_an_ignoring_route_keeps_the_prose_requests_and_reader() {
    let (_, tool, reviewer, lines) = reviewed_turn(vec![
        Scripted::text("check"),
        Scripted::text("looks fine\nallow"),
    ]);
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(request.tools.is_empty());
        assert_eq!(request.tool_choice, "auto");
    }
    assert_eq!(
        line(&lines, "permission_resolved").payload["reason"],
        "looks fine"
    );
    assert_eq!(tool.ran().len(), 1);
}

/// Two reviewed calls in one reply on `by`'s route, with no person to ask.
fn tool_batch(
    by: fn(Option<ThinkingLevel>) -> ToolChoiceSupport,
    review: Vec<Scripted>,
) -> (Arc<TestTool>, Arc<ScriptedProvider>, Vec<Envelope>) {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris()), ("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool.clone() as Arc<dyn Tool>],
    )
    .answerable(false);
    let reviewer = session.reviewer_tool_choice(review, by);
    let lines = go(&mut session);
    (tool, reviewer, lines)
}

fn resolved_lines(lines: &[Envelope]) -> Vec<&Envelope> {
    lines
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect()
}

#[test]
fn verdict_tool_a_batch_forces_each_stage_two_pre_send_and_applies_in_order() {
    let (tool, reviewer, lines) = tool_batch(
        forced,
        vec![
            Scripted::text("check"),
            Scripted::text("check"),
            verdict_call("first reason", "allow"),
            verdict_call("second reason", "allow"),
        ],
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests[..2] {
        assert_eq!(request.tool_choice, "none");
    }
    for request in &requests[2..] {
        assert_eq!(request.tool_choice, "verdict");
        assert_eq!(tool_names(request), ["verdict"]);
    }
    let resolved = resolved_lines(&lines);
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].payload["reason"], "first reason");
    assert_eq!(resolved[1].payload["reason"], "second reason");
    assert_eq!(tool.ran().len(), 2);
}

#[test]
fn verdict_tool_a_batch_stage_two_with_no_call_is_asked_again_with_the_note() {
    let (tool, reviewer, lines) = tool_batch(
        forced,
        vec![
            Scripted::text("check"),
            Scripted::text("check"),
            Scripted::text("first reason\nallow"),
            verdict_call("first reason", "allow"),
            verdict_call("second reason", "allow"),
        ],
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 5);
    let note = user_text(requests[3].conversation.last().unwrap());
    assert!(
        note.starts_with("Your reply could not be read: invalid tool call: "),
        "{note}"
    );
    assert_eq!(requests[3].tool_choice, "verdict");
    let resolved = resolved_lines(&lines);
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].payload["decision"], "allow");
    assert_eq!(resolved[1].payload["decision"], "allow");
    assert_eq!(tool.ran().len(), 2);
}

#[test]
fn verdict_tool_a_batch_stage_two_invalid_twice_fails_at_write_back() {
    let (tool, reviewer, lines) = tool_batch(
        forced,
        vec![
            Scripted::text("check"),
            Scripted::text("check"),
            verdict_call("first", "maybe"),
            verdict_call("first", "perhaps"),
            verdict_call("second reason", "allow"),
        ],
    );
    assert_eq!(reviewer.requests().len(), 5);
    let resolved = resolved_lines(&lines);
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[1].payload["decision"], "allow");
    assert_eq!(resolved[1].payload["reason"], "second reason");
    assert_eq!(tool.ran().len(), 1);
}

#[test]
fn verdict_tool_the_compaction_selection_declares_the_tool_and_reads_a_call_as_unreadable() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
            Scripted::text("Hi there."),
            Scripted::text("The note."),
        ],
        None,
        vec![tool as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer_tool_choice(
        vec![
            Scripted::text("allow"),
            verdict_call("keep them all", "allow"),
            verdict_call("keep them all", "allow"),
        ],
        forced,
    );
    let mut lines = Vec::new();
    for turn in [
        delivery("never push to main"),
        delivery("say hi"),
        support::compaction("c_h", None),
    ] {
        session.inbox.send(turn).unwrap();
        assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        lines.extend(session.lines());
    }
    let requests = reviewer.requests();
    // The call's stage one, then the selection and its one re-ask.
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(tool_names(request), ["verdict"]);
        assert_eq!(request.tool_choice, "none");
    }
    let kept = lines
        .iter()
        .find(|l| l.kind() == EventKind::ReviewerKept)
        .unwrap();
    assert_eq!(kept.payload["failed"], true);
    assert!(
        lines
            .iter()
            .any(|l| l.kind() == EventKind::Notice
                && l.payload["code"] == "reviewer_selection_failed")
    );
}
