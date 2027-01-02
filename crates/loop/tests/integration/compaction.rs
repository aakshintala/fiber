//! Compaction (`docs/compaction.md`): the automatic trigger, the nudge, the note
//! request and how a compaction is recorded, failed and cancelled. The trigger is
//! 1,000 tokens here, so a scripted reply puts the context exactly at,
//! below or above it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code, helpers included"
)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use contract::ThinkingLevel;
use contract::emit::Emit;
use contract::events::{
    CacheLifetime, CallStatus, Control, EventKind, TextCompleted, ToolCallCompleted,
    ToolCallRequested, TurnOutcome,
};
use contract::inbox::{Ack, Answer, Delivery, Rejection};
use contract::provider::{Finish, HostedCall, Input, Provider, ReplyAction};
use contract::shapes::Failure;
use contract::tool::{Bound, Cancel, Effects, EffectsError, Output, Tool};
use contract::{Envelope, ErrorCode, Seq};
use fakes::Deadline;
use fakes::{Scripted, ScriptedProvider};
use r#loop::{CompactionSettings, Hosted, Prepare, Prepared, Retry, Switchable};
use serde_json::json;

use support::{
    DEADLINE, ENDED, MODEL, OPENING, REPLY, STEP, Session, StartHooks, TestTool,
    assert_no_stored_attempt, attempt_numbers, calls_reply, compaction, delivery, ignore, kinds,
    model, of_kind, reasoning_reply, start_added, start_empty, start_failed, start_noticed,
    tool_call_reply, with_tokens,
};

fn hook(hooks: Arc<StartHooks>, session: &mut Session) {
    session.looped = session
        .looped
        .take()
        .map(|looped| looped.hooks(hooks as Arc<dyn contract::hook::Hooks>));
}

/// A compaction that completed on a one-part note, then the hook's context.
const HANDED_CTX: &[&str] = &[
    "compaction_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "compaction_completed",
    "opening_message",
    "context_added",
];
/// A compaction whose note is ready but whose hook failed: no opening.
const FAILED_CTX: &[&str] = &[
    "compaction_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "compaction_completed",
];

/// The trigger in these tests.
const TRIGGER: u64 = 1_000;

fn settings() -> CompactionSettings {
    CompactionSettings {
        tokens: TRIGGER,
        nudge: false,
        ..CompactionSettings::default()
    }
}

fn nudging() -> CompactionSettings {
    CompactionSettings {
        nudge: true,
        ..settings()
    }
}

fn weather() -> Arc<TestTool> {
    // Its result is four bytes: one token.
    Arc::new(TestTool::reads("get_weather", "abcd"))
}

fn compact_note_tool() -> Arc<TestTool> {
    let mut tool = TestTool::reads("compact", "unused result");
    tool.schema = Some(json!({
        "type": "object",
        "properties": {"note": {"type": "string"}},
        "required": ["note"],
        "additionalProperties": false
    }));
    Arc::new(tool)
}

fn compact_note(note: &str) -> Scripted {
    compact_note_with(json!({"note": note}))
}

fn compact_note_with(arguments: serde_json::Value) -> Scripted {
    calls_reply("", &[("compact", arguments)])
}

fn assert_note_call_events(lines: &[Envelope], note: &str) -> String {
    let call = of_kind(lines, "tool_call_requested")
        .into_iter()
        .find(|line| line.payload["arguments"]["note"] == note)
        .expect("the note call is recorded");
    let action = call.action_id.as_ref().unwrap().0.clone();
    let completed = of_kind(lines, "tool_call_completed")
        .into_iter()
        .find(|line| line.action_id.as_ref().is_some_and(|id| id.0 == action))
        .expect("the note call is completed");
    assert_eq!(completed.payload["status"], "completed");
    assert_eq!(completed.payload["content"], json!([]));
    assert_eq!(completed.payload["control"]["compact"], note);
    assert!(
        !of_kind(lines, "tool_call_started")
            .iter()
            .any(|line| line.action_id.as_ref().is_some_and(|id| id.0 == action)),
        "the note call never starts"
    );
    let call_events: Vec<EventKind> = lines
        .iter()
        .filter(|line| {
            line.action_id.as_ref().is_some_and(|id| id.0 == action)
                && matches!(
                    line.kind(),
                    EventKind::ToolCallRequested | EventKind::ToolCallCompleted
                )
        })
        .map(|line| line.kind())
        .collect();
    fakes::event_kinds::assert_order(
        &call_events,
        ("tool_call_requested", "tool_call_completed"),
        fakes::event_kinds::Relation::After,
        "`tool_call_requested` is followed by `tool_call_completed` with `status: completed`, empty `content` and `control.compact`. (`docs/events.md`, \"Compaction\")",
    );
    action
}

fn assert_note_is_live_and_rebuilt(session: &mut Session, note: &str) {
    let requests = session.requests();
    assert!(
        requests
            .last()
            .unwrap()
            .conversation
            .iter()
            .any(|input| matches!(input, Input::User { text, .. } if text == note))
    );
    let rebuilt = session.rebuilt();
    assert!(
        rebuilt
            .iter()
            .any(|input| matches!(input, Input::User { text, .. } if text == note))
    );
}

struct NoCompactionNote(Arc<TestTool>);

impl Tool for NoCompactionNote {
    fn definition(&self) -> contract::provider::ToolDefinition {
        self.0.definition()
    }

    fn effects(
        &self,
        arguments: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Effects, EffectsError> {
        self.0.effects(arguments)
    }

    fn run(
        &self,
        arguments: &serde_json::Map<String, serde_json::Value>,
        cancel: &dyn Cancel,
        emit: &dyn Emit,
    ) -> Output {
        self.0.run(arguments, cancel, emit)
    }

    fn bound(&self) -> Bound {
        self.0.bound()
    }
}

/// A reply calling the weather tool, with `tokens` in its prompt. With the
/// call's one-token result, the context is `tokens + 1` at the next check.
fn called(tokens: u64) -> Scripted {
    with_tokens(tool_call_reply("", &["get_weather"]), tokens, 0)
}

/// A reply of `text`, with `tokens` in its prompt.
fn said(text: &str, tokens: u64) -> Scripted {
    with_tokens(Scripted::text(text), tokens, 0)
}

fn session(script: Vec<Scripted>, settings: CompactionSettings) -> Session {
    Session::with_tools(script, None, vec![weather()])
        .compaction(settings)
        .retry(no_wait())
}

/// A retryable failure retries at once and never parks, one retry.
fn no_wait() -> Retry {
    Retry {
        attempts: 1,
        initial: Duration::ZERO,
        max: Duration::ZERO,
    }
}

fn failed(code: ErrorCode) -> Scripted {
    Scripted::failed(Failure {
        code,
        message: "The call failed.".into(),
        retry_after_ms: None,
        provider: None,
    })
}

fn run(session: &mut Session, prompt: &str) -> (Option<TurnOutcome>, Vec<Envelope>) {
    session.inbox.send(delivery(prompt)).unwrap();
    let outcome = session.turn();
    (outcome, session.lines())
}

/// A reply that calls the weather tool, with its streamed fragments, and
/// the call's run.
const CALL_BODY: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "tool_call_arguments_delta",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
];
/// A compaction that completed on a one-part note, to the new opening message.
const COMPACTED: &[&str] = &[
    "compaction_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "compaction_completed",
    "opening_message",
];
/// A compaction whose one-text-part note reply did not make a note.
const FAILED_AFTER_TEXT: &[&str] = &[
    "compaction_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "compaction_completed",
];

/// The synthetic completion of one foreground compact-note call.
const NOTE_CALL_REPLY: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "tool_call_arguments_delta",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_completed",
];

/// The synthetic completion of one background compact-note call; its usage
/// was already recorded before the compaction opened.
const BACKGROUND_NOTE_CALL_REPLY: &[&str] = &[
    "assistant_message_started",
    "tool_call_requested",
    "assistant_message_completed",
    "tool_call_completed",
];

fn failed_note_call_kinds(calls: usize) -> Vec<&'static str> {
    let mut kinds = vec![
        "compaction_started",
        "assistant_message_started",
        "assistant_message_delta",
    ];
    kinds.extend(std::iter::repeat_n("tool_call_arguments_delta", calls));
    kinds.extend(std::iter::repeat_n("tool_call_requested", calls));
    kinds.push("usage_recorded");
    kinds.push("assistant_message_completed");
    kinds.extend(std::iter::repeat_n("tool_call_completed", calls));
    kinds.push("compaction_completed");
    kinds
}

fn user(text: &str) -> Input {
    Input::User {
        text: text.into(),
        images: Vec::new(),
    }
}

fn text_of(input: &Input) -> &str {
    match input {
        Input::User { text, .. } | Input::Assistant { text, .. } => text,
        other @ (Input::Reasoning { .. }
        | Input::ToolCall { .. }
        | Input::ToolResult { .. }
        | Input::ToolSearchResult { .. }) => {
            panic!("not a message: {other:?}")
        }
    }
}

fn is_opening(input: &Input) -> bool {
    matches!(input, Input::User { text , ..} if text.starts_with("This message is from Fiber"))
}

#[test]
fn a_context_below_the_trigger_does_not_compact() {
    let mut session = session(vec![called(100), said("Done.", 100)], settings());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert!(of_kind(&lines, "compaction_started").is_empty());
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn a_note_reply_with_one_compact_call_keeps_the_call_note_live_and_after_resume() {
    let note = "Continue with the checked change and its tests.";
    let mut session = Session::with_tools(
        vec![
            called(TRIGGER - 1),
            compact_note(note),
            said("Done.", 50),
            said("Again.", 50),
        ],
        None,
        vec![weather(), compact_note_tool()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &["compaction_started"],
            NOTE_CALL_REPLY,
            &["compaction_completed", "opening_message"],
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let completed = of_kind(&lines, "compaction_completed");
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].payload["outcome"], "completed");
    assert_eq!(
        completed[0].payload["note"],
        json!([assert_note_call_events(&lines, note)])
    );
    assert_note_is_live_and_rebuilt(&mut session, note);
}

#[test]
fn a_background_note_reply_with_one_compact_call_keeps_the_call_note() {
    let note = "Keep the background note from the compact call.";
    let mut session = Session::with_tools(
        vec![
            called(799),
            compact_note(note),
            called(TRIGGER),
            said("Done.", 50),
            said("Again.", 50),
        ],
        None,
        vec![weather(), compact_note_tool()],
    )
    .compaction(settings())
    .retry(no_wait());
    let (started_tx, started_rx) = mpsc::channel();
    session.provider.on_before_call_at(2, move |_| {
        started_tx.send(()).unwrap();
    });

    let (outcome, lines) = run(&mut session, "hi");
    Deadline::after(DEADLINE)
        .recv(&started_rx)
        .expect("the provider signaled the background note request");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            CALL_BODY,
            STEP,
            &["usage_recorded", "compaction_started"],
            BACKGROUND_NOTE_CALL_REPLY,
            &["compaction_completed", "opening_message"],
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(session.requests().len(), 4);
    let completed = of_kind(&lines, "compaction_completed");
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].payload["outcome"], "completed");
    assert_eq!(
        completed[0].payload["note"],
        json!([assert_note_call_events(&lines, note)])
    );
    assert_note_is_live_and_rebuilt(&mut session, note);
}

#[test]
fn a_manual_compaction_uses_a_compact_call_note_live_and_after_resume() {
    let note = "Carry this manual compaction note.";
    let mut session = Session::with_tools_injecting(
        vec![
            called(100),
            compact_note(note),
            said("Done.", 50),
            said("Again.", 50),
        ],
        vec![compaction("c_manual", None)],
        vec![weather(), compact_note_tool()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &["compaction_started"],
            NOTE_CALL_REPLY,
            &["compaction_completed", "opening_message"],
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["outcome"],
        "completed"
    );
    assert_eq!(
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "person"
    );
    let action = assert_note_call_events(&lines, note);
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["note"],
        json!([action])
    );
    assert_note_is_live_and_rebuilt(&mut session, note);
}

#[test]
fn an_overflow_compaction_uses_a_compact_call_note_live_and_after_resume() {
    let note = "Carry this overflow compaction note.";
    let mut session = Session::with_tools(
        vec![
            called_both(100),
            overflowing(),
            compact_note(note),
            said("Done.", 50),
            said("Again.", 50),
        ],
        None,
        vec![weather(), long(), compact_note_tool()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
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
                "tool_call_completed",
                "tool_call_completed",
            ],
            STEP,
            &[
                "assistant_message_started",
                "usage_recorded",
                "assistant_message_completed",
            ],
            &["compaction_started"],
            NOTE_CALL_REPLY,
            &["compaction_completed", "opening_message"],
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["outcome"],
        "completed"
    );
    assert_eq!(
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "overflow"
    );
    let action = assert_note_call_events(&lines, note);
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["note"],
        json!([action])
    );
    assert_note_is_live_and_rebuilt(&mut session, note);
}

#[test]
fn a_compact_call_with_a_blank_note_still_fails_without_running() {
    let tool = compact_note_tool();
    let mut session = Session::with_tools(
        vec![
            called(TRIGGER - 1),
            compact_note(" \n\t "),
            said("Done.", 50),
        ],
        None,
        vec![weather() as Arc<dyn Tool>, tool.clone()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (_, lines) = run(&mut session, "hi");
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "unreadable_reply");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            failed_note_call_kinds(1).as_slice(),
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let call = of_kind(&lines, "tool_call_requested")
        .into_iter()
        .find(|line| line.payload["name"] == "compact")
        .unwrap();
    let action = call.action_id.as_ref().unwrap();
    let completed = of_kind(&lines, "tool_call_completed")
        .into_iter()
        .find(|line| line.action_id.as_ref() == Some(action))
        .unwrap();
    assert_eq!(completed.payload["status"], "cancelled");
    assert!(
        of_kind(&lines, "tool_call_started")
            .iter()
            .all(|line| line.action_id.as_ref() != Some(action))
    );
    assert!(tool.ran().is_empty());
}

type NoteCallCase = (Scripted, Vec<Arc<dyn Tool>>, usize);

#[test]
fn other_multiple_malformed_and_replaced_note_calls_still_fail_without_running() {
    let mut replacement = TestTool::reads("compact", "unused result");
    replacement.schema = Some(json!({
        "type": "object",
        "properties": {"note": {"type": "string"}},
        "required": ["note"],
        "additionalProperties": false
    }));
    let replacement = Arc::new(replacement);
    let cases: Vec<NoteCallCase> = vec![
        (
            calls_reply("", &[("other", json!({"city": "Rome"}))]),
            vec![Arc::new(TestTool::reads("other", "unused")) as Arc<dyn Tool>],
            1,
        ),
        (
            calls_reply(
                "",
                &[
                    ("compact", json!({"note": "first"})),
                    ("compact", json!({"note": "second"})),
                ],
            ),
            vec![compact_note_tool() as Arc<dyn Tool>],
            2,
        ),
        (
            compact_note_with(json!({"note": 42})),
            vec![compact_note_tool() as Arc<dyn Tool>],
            1,
        ),
        (
            compact_note("replacement note"),
            vec![Arc::new(NoCompactionNote(replacement)) as Arc<dyn Tool>],
            1,
        ),
    ];
    for (note_reply, note_tools, expected_calls) in cases {
        let mut tools: Vec<Arc<dyn Tool>> = vec![weather() as Arc<dyn Tool>];
        tools.extend(note_tools);
        let mut session = Session::with_tools(
            vec![called(TRIGGER - 1), note_reply, said("Done.", 50)],
            None,
            tools,
        )
        .compaction(settings())
        .retry(no_wait());
        let (_, lines) = run(&mut session, "hi");
        let done = of_kind(&lines, "compaction_completed");
        assert_eq!(done[0].payload["outcome"], "failed");
        assert_eq!(done[0].payload["error"]["code"], "unreadable_reply");
        let note_calls: Vec<_> = of_kind(&lines, "tool_call_requested")
            .into_iter()
            .filter(|line| line.payload["name"] != "get_weather")
            .collect();
        assert_eq!(note_calls.len(), expected_calls);
        fakes::event_kinds::assert_kinds_multiset(
            &support::kinds(&lines),
            &[
                OPENING,
                STEP,
                CALL_BODY,
                STEP,
                failed_note_call_kinds(expected_calls).as_slice(),
                REPLY,
                ENDED,
            ]
            .concat(),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
        for call in note_calls {
            let action = call.action_id.as_ref().unwrap();
            assert_eq!(
                of_kind(&lines, "tool_call_completed")
                    .into_iter()
                    .find(
                        |line| line.kind() == EventKind::from_name("tool_call_completed")
                            && line.action_id.as_ref() == Some(action)
                    )
                    .unwrap()
                    .payload["status"],
                "cancelled"
            );
            assert!(
                of_kind(&lines, "tool_call_started")
                    .iter()
                    .all(|line| line.action_id.as_ref() != Some(action))
            );
        }
    }
}

#[test]
fn a_compact_call_with_text_keeps_the_text_and_cancels_the_call() {
    let note = "The text is the note.";
    let tool = compact_note_tool();
    let mut session = Session::with_tools(
        vec![
            called(TRIGGER - 1),
            calls_reply(note, &[("compact", json!({"note": "not the note"}))]),
            said("Done.", 50),
        ],
        None,
        vec![weather() as Arc<dyn Tool>, tool.clone()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (_, lines) = run(&mut session, "hi");
    let done = of_kind(&lines, "compaction_completed");
    let message = of_kind(&lines, "assistant_message_started")[1];
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_completed",
                "compaction_completed",
                "opening_message",
            ],
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(done[0].payload["outcome"], "completed");
    assert_eq!(
        done[0].payload["note"],
        json!([message.action_id.as_ref().unwrap().0])
    );
    assert_eq!(session.requests()[2].conversation[2], user(note));
    let call = of_kind(&lines, "tool_call_requested")
        .into_iter()
        .find(|line| line.payload["name"] == "compact")
        .unwrap();
    let action = call.action_id.as_ref().unwrap();
    assert_eq!(
        of_kind(&lines, "tool_call_completed")
            .into_iter()
            .find(|line| line.action_id.as_ref() == Some(action))
            .unwrap()
            .payload["status"],
        "cancelled"
    );
    assert!(tool.ran().is_empty());
}

#[test]
fn a_hosted_companion_makes_a_compact_note_call_ineligible() {
    let mut call_reply = compact_note("hosted companion");
    let end = call_reply.end.as_mut().unwrap();
    end.actions.push(ReplyAction::Hosted(HostedCall {
        call: ToolCallRequested {
            name: "web_search".into(),
            arguments: json!({"query": "rust"}),
            provider_id: Some(contract::ProviderCallId("hosted-1".into())),
            repair: None,
            ran_by: None,
            provider_item: Some(json!({"type": "server_tool_use", "id": "hosted-1", "name": "web_search", "input": {"query": "rust"}})),
        },
        completed: ToolCallCompleted {
            status: CallStatus::Completed,
            reason: None,
            error: None,
            process: None,
            content: Vec::new(),
            details: None,
            artifact: None,
            kept: None,
            changes: None,
            control: None,
            changed_by: None,
            provider_item: Some(json!({"type": "web_search_tool_result", "tool_use_id": "hosted-1", "content": []})),
            hosts_surfaced: Vec::new(),
            loaded: None,
            protected_paths: None,
        },
    }));
    let tool = compact_note_tool();
    let mut session = Session::with_tools(
        vec![called(TRIGGER - 1), call_reply, said("Done.", 50)],
        None,
        vec![weather() as Arc<dyn Tool>, tool.clone()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (_, lines) = run(&mut session, "hi");
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "unreadable_reply");
    assert_eq!(
        of_kind(&lines, "tool_call_requested")
            .iter()
            .filter(|line| line.payload["name"] == "web_search")
            .count(),
        1
    );
    let compact = of_kind(&lines, "tool_call_requested")
        .into_iter()
        .find(|line| line.payload["name"] == "compact")
        .unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "tool_call_requested",
                "tool_call_requested",
                "tool_call_started",
                "tool_call_completed",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_completed",
                "compaction_completed",
            ],
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let action = compact.action_id.as_ref().unwrap();
    assert_eq!(
        of_kind(&lines, "tool_call_completed")
            .into_iter()
            .find(|line| line.action_id.as_ref() == Some(action))
            .unwrap()
            .payload["status"],
        "cancelled"
    );
    assert!(
        of_kind(&lines, "tool_call_started")
            .iter()
            .all(|line| line.action_id.as_ref() != Some(action))
    );
    assert!(tool.ran().is_empty());
}

#[test]
fn a_context_one_token_short_of_the_trigger_does_not_compact() {
    // 998 prompt tokens and a one-token result: 999.
    let mut session = session(
        vec![
            called(TRIGGER - 2),
            Scripted::text("Background note."),
            said("Done.", 100),
        ],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert!(of_kind(&lines, "compaction_started").is_empty());
    assert_eq!(session.requests().len(), 3);
}

#[test]
fn a_context_exactly_at_the_trigger_compacts() {
    let forgot = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&forgot);
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        settings(),
    )
    .on_compaction(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let started = of_kind(&lines, "compaction_started");
    assert_eq!(started[0].payload["trigger"], "auto");
    let note_message = of_kind(&lines, "assistant_message_started")[1];
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(
        serde_json::Value::Object(done[0].payload.clone()),
        json!({
            "outcome": "completed",
            "note": [note_message.action_id.as_ref().unwrap().0],
            "tokens_before": TRIGGER,
        })
    );
    // The note request is a reply like any: its usage is logged.
    assert_eq!(of_kind(&lines, "usage_recorded").len(), 3);
    assert_eq!(forgot.load(Ordering::SeqCst), 1);

    let requests = session.requests();
    assert_eq!(requests.len(), 3);
    // The note request: the conversation so far, then the instruction.
    let asked = &requests[1].conversation;
    assert_eq!(asked.len(), requests[0].conversation.len() + 3);
    assert_eq!(asked[..2], requests[0].conversation[..]);
    assert!(matches!(asked[2], Input::ToolCall { .. }));
    assert!(matches!(asked[3], Input::ToolResult { .. }));
    let instruction = text_of(asked.last().unwrap());
    assert!(instruction.starts_with("Fiber is about to restart your context."));
    assert!(instruction.ends_with("Reply with the note only, and make no tool calls."));
    let opening = of_kind(&lines, "opening_message")[0];
    let log = opening.payload["environment"]["session_log"]
        .as_str()
        .unwrap();
    assert!(instruction.contains(&format!("The session log is at {log}.")));
    assert!(!instruction.contains("focus on"));
    // It reuses the previous request's end, and is never logged.
    assert_eq!(
        requests[1].previous_end,
        Some(requests[0].conversation.len())
    );
    assert!(!lines.iter().any(|line| {
        serde_json::to_string(&line.payload)
            .unwrap()
            .contains("Fiber is about to restart")
    }));
    // The next request starts from the note, and carries no cache marker.
    let next = &requests[2].conversation;
    assert_eq!(next.len(), 3);
    assert!(is_opening(&next[0]));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(next[1], user("The person's new message:\nhi"));
    assert_eq!(next[2], user("The note."));
    assert_eq!(requests[2].previous_end, None);
    // The note request has the same preamble, key and tools.
    assert_eq!(requests[1].system_prompt, requests[0].system_prompt);
    assert_eq!(requests[1].tools, requests[0].tools);
    assert_eq!(requests[1].cache_key, requests[0].cache_key);
}

#[test]
fn the_live_conversation_after_a_compaction_is_what_a_rebuild_renders() {
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            Scripted::text("The note."),
            said("Done.", 50),
            Scripted::text("Again."),
        ],
        settings(),
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    let requests = session.requests();
    let rebuilt = session.rebuilt();
    // The request after the compaction, then the reply it got.
    assert_eq!(rebuilt.len(), 4);
    assert_eq!(rebuilt[..3], requests[2].conversation[..]);
    assert_eq!(text_of(&rebuilt[3]), "Done.");
}

#[test]
fn background_compaction_keeps_the_steps_after_coverage_in_live_and_rebuilt_context() {
    let mut session = session(
        vec![
            called(799),
            Scripted::text("Background note."),
            called(TRIGGER),
            said("Done.", 50),
            said("Again.", 50),
            said("Rebuilt.", 50),
        ],
        settings(),
    );

    let (coverage_sent, coverage_received) = mpsc::channel();
    let log = Arc::clone(&session.log);
    session.provider.on_before_call_at(2, move |_| {
        let last_durable = Seq(log.count().saturating_sub(1));
        coverage_sent.send(last_durable).unwrap();
    });

    let (outcome, lines) = run(&mut session, "hi");
    let covered_through = Deadline::after(DEADLINE)
        .recv(&coverage_received)
        .expect("the provider signaled the background request");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let requests = session.requests();
    let completed = of_kind(&lines, "compaction_completed");
    assert_eq!(completed.len(), 1);
    let request_count = requests.len();
    let restarted = match request_count {
        4 => {
            assert_eq!(requests.len(), 4);
            let covered = &completed[0].payload["tail"]["covered_through"];
            assert_eq!(covered.as_u64(), Some(covered_through.0));
            assert_eq!(completed[0].payload["tail"]["starts_at"], json!(4));
            assert_eq!(completed[0].payload["tail"]["carried_inputs"], json!([]));
            assert_eq!(completed[0].payload["note"].as_array().unwrap().len(), 1);
            assert_eq!(of_kind(&lines, "usage_recorded").len(), 4);
            &requests[3].conversation
        }
        5 => {
            assert_eq!(requests.len(), 5);
            let note_requests: Vec<_> = requests
                .iter()
                .filter(|request| {
                    request.conversation.last().is_some_and(|input| {
                        text_of(input).starts_with("Fiber is about to restart")
                    })
                })
                .collect();
            assert_eq!(note_requests.len(), 2);
            let [background_note, synchronous_note] = note_requests.as_slice() else {
                panic!("expected background and synchronous note requests");
            };
            let background_end = background_note
                .previous_end
                .expect("the background note follows a turn request");
            let synchronous_end = synchronous_note
                .previous_end
                .expect("the synchronous note follows a later turn request");
            assert!(background_end < synchronous_end);
            let background_context =
                &background_note.conversation[..background_note.conversation.len() - 1];
            let synchronous_context =
                &synchronous_note.conversation[..synchronous_note.conversation.len() - 1];
            assert!(synchronous_context.len() > background_context.len());
            assert_eq!(
                &synchronous_context[..background_context.len()],
                background_context
            );
            assert_eq!(of_kind(&lines, "usage_recorded").len(), 5);
            &requests[4].conversation
        }
        count => panic!("expected four or five provider requests, got {count}"),
    };
    assert_eq!(restarted.len(), 5);
    match request_count {
        4 => assert_eq!(text_of(&restarted[2]), "Background note."),
        5 => assert_eq!(text_of(&restarted[2]), "Done."),
        _ => unreachable!("the request count was checked above"),
    }
    assert!(matches!(
        &restarted[3],
        Input::ToolCall { call, .. } if call.name == "get_weather"
    ));
    assert!(matches!(
        &restarted[4],
        Input::ToolResult { text, .. } if text == "abcd"
    ));
    let tail_lines: Vec<_> = lines
        .iter()
        .filter(|line| {
            line.seq.is_some_and(|seq| seq > covered_through)
                && matches!(
                    line.kind(),
                    EventKind::ToolCallRequested | EventKind::ToolCallCompleted
                )
        })
        .collect();
    assert_eq!(
        tail_lines
            .iter()
            .map(|line| line.kind())
            .collect::<Vec<_>>(),
        vec![EventKind::ToolCallRequested, EventKind::ToolCallCompleted]
    );
    let Input::ToolCall { action_id, .. } = &restarted[3] else {
        panic!("expected the first post-coverage input to be a call");
    };
    let tail_call_id = action_id;
    let Input::ToolResult { action_id, .. } = &restarted[4] else {
        panic!("expected the second post-coverage input to be a result");
    };
    let tail_result_id = action_id;
    assert_eq!(tail_call_id, tail_lines[0].action_id.as_ref().unwrap());
    assert_eq!(tail_result_id, tail_lines[1].action_id.as_ref().unwrap());
    let rebuilt = session.rebuilt();
    assert_eq!(rebuilt[..restarted.len()], restarted[..]);
    assert_eq!(rebuilt.len(), restarted.len() + 1);
    match request_count {
        4 => assert_eq!(text_of(&rebuilt[restarted.len()]), "Done."),
        5 => assert_eq!(text_of(&rebuilt[restarted.len()]), "Again."),
        _ => unreachable!("the request count was checked above"),
    }
}

#[test]
fn a_resumed_estimate_waits_for_a_reply_before_starting_a_background_note() {
    // With the canonical 18-byte ID, non-reply input is 100 tokens under /tmp
    // and 125 at a 55-byte TMPDIR. This 800-token reply keeps the estimate at 900–925.
    let long_reply = "x".repeat(3_200);
    let mut session = session(
        vec![
            said(&long_reply, 10),
            called(799),
            Scripted::text("Background note."),
            said("Done.", 50),
        ],
        settings(),
    );

    let (outcome, _) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let previous_requests = session.request_mark();
    assert_eq!(session.requests().len(), 1);

    session.resume(Vec::new());
    let looped = session.looped.take().unwrap();
    session.looped = Some(looped.compaction(settings()));
    session.inbox.send(delivery("again")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));

    let requests = session.requests_since(previous_requests);
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].conversation.last(), Some(&user("again")));
    assert!(
        text_of(
            requests[1]
                .conversation
                .last()
                .expect("the measured context starts a background-note request")
        )
        .starts_with("Fiber is about to restart your context.")
    );
}

#[test]
fn a_note_of_several_text_parts_joins_them_with_a_newline() {
    let mut parts = Scripted::text("");
    let reply = parts.end.as_mut().unwrap();
    for text in ["First.", "Second."] {
        reply.actions.push(ReplyAction::Text(TextCompleted {
            text: text.into(),
            provider_item: None,
        }));
    }
    let mut session = session(
        vec![called(TRIGGER - 1), parts, said("Done.", 50)],
        settings(),
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "text_completed",
                "text_completed",
                "usage_recorded",
                "assistant_message_completed",
                "compaction_completed",
                "opening_message",
            ],
            REPLY,
            ENDED,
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
        session.requests()[2].conversation[2],
        user("First.\nSecond.")
    );
}

#[test]
fn a_failed_note_request_leaves_the_context_and_blocks_the_rest_of_the_turn() {
    let forgot = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&forgot);
    // Two attempts fail: the retry the policy allows, then the failure.
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            failed(ErrorCode::ProviderUnavailable),
            failed(ErrorCode::ProviderUnavailable),
            called(TRIGGER + 500),
            said("Done.", TRIGGER + 600),
        ],
        settings(),
    )
    .on_compaction(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "usage_recorded",
                "assistant_message_completed",
                "retry_scheduled",
                "assistant_message_started",
                "usage_recorded",
                "assistant_message_completed",
                "compaction_completed",
            ],
            CALL_BODY,
            STEP,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(of_kind(&lines, "compaction_started").len(), 1);
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "provider_unavailable");
    assert_eq!(done[0].payload["tokens_before"], TRIGGER);
    assert!(done[0].payload.get("note").is_none());
    // The retry went through the normal rules.
    assert_eq!(of_kind(&lines, "retry_scheduled").len(), 1);
    assert_eq!(forgot.load(Ordering::SeqCst), 0);
    let requests = session.requests();
    // call, note, note retry, then the step's own request and the next: the
    // later step is over the trigger and does not compact.
    assert_eq!(requests.len(), 5);
    let asked = &requests[1].conversation;
    assert_eq!(requests[3].conversation[..], asked[..asked.len() - 1]);
    assert_eq!(requests[3].previous_end, Some(asked.len() - 1));
}

#[test]
fn a_new_turn_may_compact_after_a_failed_one() {
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            failed(ErrorCode::InvalidRequest),
            said("Done.", TRIGGER + 200),
            Scripted::text("Second note."),
            said("Again.", 40),
        ],
        settings(),
    );
    let (_, first) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&first),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "usage_recorded",
                "assistant_message_completed",
                "compaction_completed",
            ],
            REPLY,
            ENDED,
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
    assert_eq!(
        of_kind(&first, "compaction_completed")[0].payload["outcome"],
        "failed"
    );

    let (outcome, second) = run(&mut session, "again");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&second),
        &[&["turn_started"], STEP, COMPACTED, REPLY, ENDED].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let done = of_kind(&second, "compaction_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["outcome"], "completed");
    // 1,200 from the reply, and the new prompt: five bytes, two tokens.
    assert_eq!(done[0].payload["tokens_before"], TRIGGER + 202);
    let requests = session.requests();
    let carried = &requests.last().unwrap().conversation;
    assert!(is_opening(&carried[0]));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(carried[1], user("The person's new message:\nagain"));
    assert_eq!(carried[2], user("Second note."));
}

#[test]
fn a_cancel_during_the_note_request_ends_the_turn_interrupted() {
    let forgot = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&forgot);
    // The second call, the note request, is cancelled as it is made.
    let mut session = Session::cancelling_at_call(
        vec![called(TRIGGER - 1), Scripted::text("never read")],
        2,
        vec![weather()],
    )
    .compaction(settings())
    .on_compaction(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "usage_recorded",
                "compaction_completed",
            ],
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Interrupted));
    let tail = kinds(&lines);
    assert_eq!(
        tail[tail.len() - 5..],
        [
            "compaction_started",
            "assistant_message_started",
            "usage_recorded",
            "compaction_completed",
            "turn_completed"
        ]
        .map(EventKind::from_name)
    );
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(
        serde_json::Value::Object(done[0].payload.clone()),
        json!({"outcome": "cancelled", "tokens_before": TRIGGER})
    );
    assert_eq!(lines.last().unwrap().payload["outcome"], "interrupted");
    // Nothing was sent after the note request, and nothing was forgotten.
    assert_eq!(session.requests().len(), 2);
    assert_eq!(forgot.load(Ordering::SeqCst), 0);
}

#[test]
fn a_note_with_no_text_fails_unreadable_reply() {
    let mut session = session(
        vec![called(TRIGGER - 1), Scripted::text(""), said("Done.", 50)],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "usage_recorded",
                "assistant_message_completed",
                "compaction_completed",
            ],
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "unreadable_reply");
    // The context stays as it was.
    let requests = session.requests();
    let asked = &requests[1].conversation;
    assert_eq!(requests[2].conversation[..], asked[..asked.len() - 1]);
}

#[test]
fn a_whitespace_note_fails_unreadable_reply() {
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            Scripted::text(" \n "),
            said("Done.", 50),
        ],
        settings(),
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            FAILED_AFTER_TEXT,
            REPLY,
            ENDED,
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

    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["error"]["code"], "unreadable_reply");
}

#[test]
fn a_note_cut_off_by_the_output_limit_fails_output_truncated() {
    let mut cut = Scripted::text("Half a note");
    cut.end.as_mut().unwrap().finish = Finish::OutputLimit;
    let mut session = session(
        vec![called(TRIGGER - 1), cut, said("Done.", 50)],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            FAILED_AFTER_TEXT,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "output_truncated");
    let requests = session.requests();
    let asked = &requests[1].conversation;
    assert_eq!(requests[2].conversation[..], asked[..asked.len() - 1]);
}

#[test]
fn a_background_reply_with_two_compact_calls_uses_the_synchronous_fallback() {
    let note = "Keep the synchronous fallback note.";
    let mut session = Session::with_tools(
        vec![
            called(799),
            calls_reply(
                "",
                &[
                    ("compact", json!({"note": "first background note"})),
                    ("compact", json!({"note": "second background note"})),
                ],
            ),
            called(TRIGGER),
            said(note, 50),
            said("Done.", 50),
            said("Again.", 50),
        ],
        None,
        vec![weather(), compact_note_tool()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &["usage_recorded"],
            CALL_BODY,
            STEP,
            COMPACTED,
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requests = session.requests();
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(requests.len(), 5);
    assert!(note_request(&requests[1]).ends_with(NOTE_REQUEST_END));
    assert!(note_request(&requests[3]).ends_with(NOTE_REQUEST_END));
    let completed = of_kind(&lines, "compaction_completed");
    assert_eq!(completed[0].payload["outcome"], "completed");
    assert!(
        of_kind(&lines, "text_completed")
            .iter()
            .any(|line| line.payload["text"] == note),
        "the synchronous fallback returned the ordinary text note"
    );
    assert_note_is_live_and_rebuilt(&mut session, note);
    assert!(
        of_kind(&lines, "tool_call_requested")
            .iter()
            .all(|line| line.payload["name"] != "compact"),
        "the rejected background calls were not recorded"
    );
}

#[test]
fn a_compact_call_cut_off_by_the_output_limit_fails_output_truncated() {
    let mut cut = compact_note("Half a compact note");
    cut.end.as_mut().unwrap().finish = Finish::OutputLimit;
    let mut session = Session::with_tools(
        vec![called(TRIGGER - 1), cut, said("Done.", 50)],
        None,
        vec![weather(), compact_note_tool()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            failed_note_call_kinds(1).as_slice(),
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "output_truncated");
    let call = of_kind(&lines, "tool_call_requested")
        .into_iter()
        .find(|line| line.payload["name"] == "compact")
        .unwrap();
    let action = call.action_id.as_ref().unwrap();
    let completed = of_kind(&lines, "tool_call_completed")
        .into_iter()
        .find(|line| line.action_id.as_ref() == Some(action))
        .unwrap();
    assert_eq!(completed.payload["status"], "cancelled");
    assert!(
        of_kind(&lines, "tool_call_started")
            .iter()
            .all(|line| line.action_id.as_ref() != Some(action))
    );
}

#[test]
fn a_background_compact_call_cut_off_at_the_output_limit_falls_back_and_fails_output_truncated() {
    let mut background_cut = compact_note("Incomplete background compact note");
    background_cut.end.as_mut().unwrap().finish = Finish::OutputLimit;
    let mut fallback_cut = compact_note("Incomplete fallback compact note");
    fallback_cut.end.as_mut().unwrap().finish = Finish::OutputLimit;
    let mut session = Session::with_tools(
        vec![
            called(799),
            background_cut,
            called(TRIGGER),
            fallback_cut,
            said("Done.", 50),
        ],
        None,
        vec![weather(), compact_note_tool()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &["usage_recorded"],
            CALL_BODY,
            STEP,
            failed_note_call_kinds(1).as_slice(),
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(session.requests().len(), 5);
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "output_truncated");
    let calls: Vec<_> = of_kind(&lines, "tool_call_requested")
        .into_iter()
        .filter(|line| line.payload["name"] == "compact")
        .collect();
    assert_eq!(calls.len(), 1, "the background reply was not recorded");
    let action = calls[0].action_id.as_ref().unwrap();
    let completed = of_kind(&lines, "tool_call_completed")
        .into_iter()
        .find(|line| line.action_id.as_ref() == Some(action))
        .unwrap();
    assert_eq!(completed.payload["status"], "cancelled");
    assert!(
        of_kind(&lines, "tool_call_started")
            .iter()
            .all(|line| line.action_id.as_ref() != Some(action))
    );
}

#[test]
fn a_tool_call_in_the_note_reply_never_runs_and_does_not_stop_the_note() {
    let tool = weather();
    let mut session = Session::with_tools(
        vec![
            called(TRIGGER - 1),
            calls_reply("The note.", &[("get_weather", json!({"city": "Rome"}))]),
            said("Done.", 50),
        ],
        None,
        vec![tool.clone()],
    )
    .compaction(settings());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_completed",
                "compaction_completed",
            ],
            &["opening_message"],
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    // Only the first step's call ran.
    assert_eq!(tool.ran().len(), 1);
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "completed");
    let completions = of_kind(&lines, "tool_call_completed");
    assert_eq!(completions.len(), 2);
    assert_eq!(completions[1].payload["status"], "cancelled");
    // The call and its result are gone with the rest of the window.
    let next = &session.requests()[2].conversation;
    assert_eq!(next.len(), 3);
    assert_eq!(next[2], user("The note."));
}

#[test]
fn an_exhausted_budget_fails_the_compaction_and_then_the_turn() {
    let model = r#loop::Model {
        reference: MODEL.into(),
        cost: Some(contract::provider::Cost {
            input: 1.0,
            output: 0.0,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new(),
        }),
        subscription: false,
    };
    // 999 tokens at one dollar per million is under a cent; the budget is
    // smaller still.
    let mut session = Session::open(
        vec![called(TRIGGER - 1), Scripted::text("never sent")],
        Vec::new(),
        vec![weather()],
        model,
    )
    .compaction(settings())
    .budget(Some(0.0005));

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &["compaction_started", "compaction_completed"],
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Failed));
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "budget_exceeded");
    let ended = of_kind(&lines, "turn_completed");
    assert_eq!(ended[0].payload["error"]["code"], "budget_exceeded");
    // No note request was sent.
    assert_eq!(session.requests().len(), 1);
}

#[test]
fn a_budget_refused_note_stops_nothing_and_the_turn_end_stops_once() {
    // As `an_exhausted_budget_fails_the_compaction_and_then_the_turn`, with
    // the session's jobs attached: the refused note must not stop
    // anything, and the turn's next `send` stops the delegates exactly
    // once through the one budget-end function.
    let model = r#loop::Model {
        reference: MODEL.into(),
        cost: Some(contract::provider::Cost {
            input: 1.0,
            output: 0.0,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new(),
        }),
        subscription: false,
    };
    let mut session = Session::open(
        vec![called(TRIGGER - 1), Scripted::text("never sent")],
        Vec::new(),
        vec![weather()],
        model,
    )
    .compaction(settings())
    .budget(Some(0.0005));
    let jobs = fakes::jobs::FakeJobs::new(&session.workspace);
    let looped = session.looped.take().unwrap();
    session.looped = Some(looped.jobs(Arc::clone(&jobs) as Arc<dyn contract::jobs::Jobs>));
    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Failed));
    let ended = of_kind(&lines, "turn_completed");
    assert_eq!(ended[0].payload["error"]["code"], "budget_exceeded");
    assert_eq!(jobs.stop_delegates_calls(), 1);
}

#[test]
fn automatic_compaction_off_never_compacts() {
    let mut session = session(
        vec![called(TRIGGER * 5), said("Done.", TRIGGER * 5)],
        CompactionSettings {
            enabled: false,
            nudge: true,
            ..settings()
        },
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert!(of_kind(&lines, "compaction_started").is_empty());
    assert!(of_kind(&lines, "context_nudged").is_empty());
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn a_fresh_context_is_estimated_until_a_reply_measures_it() {
    // `docs/compaction.md`, "Automatic": before each request Fiber checks
    // how full the context is, and compacts when it reaches the trigger. A
    // trigger of one token is passed by the fresh conversation estimate, so
    // the step's first request is the note request. The following request
    // gets the next scripted reply; this step runs one compaction, then one
    // request from the new context.
    let mut session = session(
        vec![called(5), Scripted::text("The note."), said("Done.", 5)],
        CompactionSettings {
            tokens: 1,
            ..settings()
        },
    );

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(of_kind(&lines, "compaction_started").len(), 1);
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn a_resumed_session_above_the_trigger_compacts_before_its_first_request() {
    let long_reply = "x".repeat(5_000);
    let mut session = session(
        vec![
            said(&long_reply, TRIGGER),
            Scripted::text("The note."),
            Scripted::text("Done."),
        ],
        settings(),
    );
    let (outcome, _) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let previous_requests = session.request_mark();

    session.resume(Vec::new());
    let looped = session.looped.take().unwrap();
    session.looped = Some(looped.compaction(settings()));
    session.inbox.send(delivery("again")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));

    let lines = session.lines();
    // `docs/compaction.md`, "Automatic": the resumed context, measured by the
    // inherited reply, is at the trigger, so the step compacts before its
    // first request: the note request, then the step's request from the new context.
    lines
        .iter()
        .rposition(|line| line.kind() == EventKind::CompactionStarted)
        .expect("the resumed turn compacts before its first request");
    assert_eq!(session.requests_since(previous_requests).len(), 2);
}

#[test]
fn a_resume_after_a_compaction_does_not_take_the_size_from_before_it() {
    let mut session = session(
        vec![
            said("Done.", 4_700),
            said("The note.", 4_800),
            Scripted::text("The second note."),
        ],
        CompactionSettings {
            enabled: false,
            ..settings()
        },
    );
    let (outcome, _) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    session
        .inbox
        .send(support::compaction("c_first", None))
        .unwrap();
    session.turn();

    session.resume(Vec::new());
    session
        .inbox
        .send(support::compaction("c_second", None))
        .unwrap();
    session.turn();

    let lines = log::read(&session.dir).unwrap();
    let sizes: Vec<u64> = of_kind(&lines, "compaction_completed")
        .iter()
        .map(|line| line.payload["tokens_before"].as_u64().unwrap())
        .collect();
    // No reply has measured the context the first compaction started, so the
    // second size is the estimate of the conversation alone.
    assert_eq!(sizes.len(), 2, "{sizes:?}");
    assert!(sizes[1] < 4_700, "{sizes:?}");
}

/// A reply with reasoning, measured 100 tokens short of the trigger.
fn reasoned_below_the_trigger() -> Scripted {
    with_tokens(reasoning_reply("Think.", "Done."), TRIGGER - 100, 0)
}

#[test]
fn a_message_after_reasoning_is_pruned_still_counts_toward_the_trigger() {
    let mut session = session(
        vec![
            reasoned_below_the_trigger(),
            Scripted::text("The note."),
            Scripted::text("Done."),
        ],
        settings(),
    );
    let (outcome, _) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));

    // Resuming with one more tool changes the preamble, which drops
    // the reasoning. The 500-token message takes the context over.
    session.resume(vec![
        weather(),
        Arc::new(TestTool::reads("get_time", "noon")),
    ]);
    let looped = session.looped.take().unwrap();
    session.looped = Some(looped.compaction(settings()));
    let (outcome, lines) = run(&mut session, &"x".repeat(2_000));
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(of_kind(&lines, "compaction_completed").len(), 1);
}

#[test]
fn a_resume_after_reasoning_is_pruned_counts_the_messages_since_the_reply() {
    let off = CompactionSettings {
        enabled: false,
        ..settings()
    };
    let mut session = session(
        vec![
            reasoned_below_the_trigger(),
            failed(ErrorCode::AuthenticationFailed),
            Scripted::text("The note."),
        ],
        off,
    );
    let (outcome, _) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    session.resume(Vec::new());
    let (outcome, _) = run(&mut session, &"x".repeat(2_000));
    assert_eq!(outcome, Some(TurnOutcome::Failed));

    session.resume(Vec::new());
    session
        .inbox
        .send(support::compaction("c_now", None))
        .unwrap();
    session.turn();

    let lines = log::read(&session.dir).unwrap();
    let size = of_kind(&lines, "compaction_completed")[0].payload["tokens_before"]
        .as_u64()
        .unwrap();
    // The reply's 900 and the message's 500.
    assert!(size >= 1_400, "{size}");
}

#[test]
fn a_resume_takes_the_latest_reply_that_reported_no_input() {
    let mut session = session(
        vec![
            said("Done.", 4_700),
            said("Again.", 0),
            Scripted::text("The note."),
        ],
        CompactionSettings {
            enabled: false,
            ..settings()
        },
    );
    for prompt in ["one", "two"] {
        let (outcome, _) = run(&mut session, prompt);
        assert_eq!(outcome, Some(TurnOutcome::Completed));
    }
    session.resume(Vec::new());
    session
        .inbox
        .send(support::compaction("c_now", None))
        .unwrap();
    session.turn();

    let lines = log::read(&session.dir).unwrap();
    let size = of_kind(&lines, "compaction_completed")[0].payload["tokens_before"]
        .as_u64()
        .unwrap();
    // As in the live loop, the second reply measured the context.
    assert!(size < 4_700, "{size}");
}

#[test]
fn the_nudge_is_given_at_two_thirds_of_the_trigger() {
    // 999 prompt tokens and a one-token result: 1,000, exactly two thirds
    // of this test's 1,500-token trigger and below the background-note threshold.
    let mut settings = nudging();
    settings.tokens = 1_500;
    let mut session = session(
        vec![called(999), called(1_100), said("Done.", 1_100)],
        settings,
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &["context_nudged"],
            CALL_BODY,
            STEP,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let nudged = of_kind(&lines, "context_nudged");
    // Once per context: the second step is over it too.
    assert_eq!(nudged.len(), 1);
    assert_eq!(
        serde_json::Value::Object(nudged[0].payload.clone()),
        json!({"tokens": 1_000, "trigger_at": 1_500})
    );
    let requests = session.requests();
    let last = requests[1].conversation.last().unwrap();
    assert!(
        text_of(last).starts_with("Fiber: your context holds 1000 tokens. At 1500 tokens"),
        "{last:?}"
    );
    // The nudge stays in the conversation the next request sends.
    assert_eq!(requests[2].conversation[..5], requests[1].conversation[..]);
}

#[test]
fn a_context_a_token_below_two_thirds_is_not_nudged() {
    // 665 and a one-token result: 666, and 666 x 3 is short of 2,000.
    let mut session = session(vec![called(665), said("Done.", 100)], nudging());

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED].concat(),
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

    assert!(of_kind(&lines, "context_nudged").is_empty());
}

#[test]
fn the_nudge_can_be_turned_off() {
    let mut session = session(
        vec![
            called(900),
            Scripted::text("Background note."),
            said("Done.", 100),
        ],
        settings(),
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED].concat(),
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

    assert!(of_kind(&lines, "context_nudged").is_empty());
}

#[test]
fn each_compaction_starts_a_context_that_can_be_nudged_again() {
    let mut session = session(
        vec![
            called(700),
            called(TRIGGER - 1),
            Scripted::text("The note."),
            called(700),
            said("Done.", 100),
        ],
        nudging(),
    );

    let (outcome, lines) = run(&mut session, "hi");

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    // One nudge before the compaction, and none at it: the compaction took its
    // place. One in the new context.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &["context_nudged"],
            CALL_BODY,
            STEP,
            COMPACTED,
            CALL_BODY,
            STEP,
            &["context_nudged"],
            REPLY,
            ENDED,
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
}

#[test]
fn the_nudge_fires_when_three_times_the_size_equals_twice_the_trigger() {
    // 665 prompt tokens and a one-token result: 666, and 666 x 3 is 1,998,
    // exactly 999 x 2. One token less is 665 x 3 = 1,995: short.
    let at = |prompt: u64, expected: &[&[&str]]| {
        let mut session = session(
            vec![called(prompt), said("Done.", 100)],
            CompactionSettings {
                tokens: 999,
                ..nudging()
            },
        );
        let (_, lines) = run(&mut session, "hi");
        fakes::event_kinds::assert_kinds_multiset(
            &support::kinds(&lines),
            &(expected).concat(),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
        of_kind(&lines, "context_nudged").len()
    };
    let nudged: &[&[&str]] = &[
        OPENING,
        STEP,
        CALL_BODY,
        STEP,
        &["context_nudged"],
        REPLY,
        ENDED,
    ];
    let quiet: &[&[&str]] = &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED];
    assert_eq!(at(665, nudged), 1);
    assert_eq!(at(664, quiet), 0);
}

#[test]
fn a_new_context_is_unmeasured_in_the_next_turn_too() {
    // The request after the compaction fails, so no reply measures the new
    // context. The next turn must not read the old context's size.
    let mut session = session(
        vec![
            called(TRIGGER + 400),
            Scripted::text("The note."),
            failed(ErrorCode::InvalidRequest),
            said("Fine.", 20),
        ],
        settings(),
    );
    let (first, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REJECTED, ENDED].concat(),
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
    assert_eq!(first, Some(TurnOutcome::Failed));
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["outcome"],
        "completed"
    );

    let (second, lines) = run(&mut session, "again");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[&["turn_started"], STEP, REPLY, ENDED].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    assert_eq!(second, Some(TurnOutcome::Completed));
    assert!(of_kind(&lines, "compaction_started").is_empty());
}

#[test]
fn a_notes_reasoning_is_not_part_of_the_note() {
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            reasoning_reply("Thinking it over.", "The note."),
            said("Done.", 50),
        ],
        settings(),
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "reasoning_started",
                "reasoning_delta",
                "assistant_message_delta",
                "reasoning_completed",
                "text_completed",
                "usage_recorded",
                "assistant_message_completed",
                "compaction_completed",
            ],
            &["opening_message"],
            REPLY,
            ENDED,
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

    assert_eq!(session.requests()[2].conversation[2], user("The note."));
}

// A person's compaction (`docs/compaction.md`, "A person").

/// The `compaction-note` text, to its last line.
const NOTE_REQUEST_END: &str = "Reply with the note only, and make no tool calls.";

/// The text of the note request, the last input of `request`.
fn note_request(request: &contract::provider::ModelRequest) -> &str {
    text_of(request.conversation.last().unwrap())
}

/// An acknowledgement that sends its answer on a channel.
fn answered() -> (Ack, mpsc::Receiver<Answer>) {
    let (tx, rx) = mpsc::channel();
    (Ack(Box::new(move |answer| tx.send(answer).unwrap())), rx)
}

/// A session whose first model call sends `during`, with the weather tool.
fn injected(script: Vec<Scripted>, during: Vec<Delivery>, settings: CompactionSettings) -> Session {
    Session::with_tools_injecting(script, during, vec![weather()])
        .compaction(settings)
        .retry(no_wait())
}

/// The script of one compaction after a tool step: the call, the note, the
/// answer.
fn handed_after_a_call() -> Vec<Scripted> {
    vec![called(100), Scripted::text("The note."), said("Done.", 50)]
}

#[test]
fn a_person_compaction_during_a_turn_runs_at_the_next_step_boundary() {
    let (ack, answer) = answered();
    let mut session = injected(
        handed_after_a_call(),
        vec![Delivery::Compaction(
            contract::CommandId("c_h".into()),
            contract::commands::Compact {
                instructions: Some("focus on tests".into()),
            },
            ack,
        )],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    // Accepted when taken.
    assert!(
        Deadline::after(DEADLINE)
            .recv(&answer)
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "person"
    );
    let note_message = of_kind(&lines, "assistant_message_started")[1];
    assert_eq!(
        serde_json::Value::Object(of_kind(&lines, "compaction_completed")[0].payload.clone()),
        json!({
            "outcome": "completed",
            "note": [note_message.action_id.as_ref().unwrap().0],
            "tokens_before": 101,
            "instructions": "focus on tests",
        })
    );
    let requests = session.requests();
    assert_eq!(requests.len(), 3);
    let asked = note_request(&requests[1]);
    assert!(asked.starts_with("Fiber is about to restart your context."));
    // `docs/compaction.md`, "The compaction note": the person's facts are kept.
    assert!(
        asked.contains(
            "\n- Keep every fact the person gave that may still be asked for, such as a name or a \
             number, word for word, even when it has nothing to do with the current work. Keep \
             those an earlier compaction note carried too.\n"
        ),
        "{asked}"
    );
    assert!(
        asked.ends_with(&format!(
            "{NOTE_REQUEST_END}\n\nThe person asked that the next stretch of work focus on:\n\nfocus on tests"
        )),
        "{asked}"
    );
    // The request after the compaction starts from the note.
    let next = &requests[2].conversation;
    assert_eq!(next.len(), 3);
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(next[1], user("The person's new message:\nhi"));
    assert_eq!(next[2], user("The note."));
    assert_eq!(requests[2].previous_end, None);
    // No line is written for the instruction, or for the command.
    assert!(of_kind(&lines, "steering_queue").is_empty());
}

#[test]
fn a_person_compaction_runs_with_automatic_compaction_off() {
    let mut session = injected(
        handed_after_a_call(),
        vec![compaction("c_h", None)],
        CompactionSettings {
            enabled: false,
            ..settings()
        },
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "person"
    );
}

#[test]
fn commands_before_one_boundary_make_one_compaction_with_their_instructions_joined() {
    let mut session = injected(
        handed_after_a_call(),
        vec![
            compaction("c_1", Some("first")),
            compaction("c_2", None),
            compaction("c_3", Some("")),
            compaction("c_4", Some("second")),
        ],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(of_kind(&lines, "compaction_started").len(), 1);
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["instructions"],
        "first\n\nsecond"
    );
    let requests = session.requests();
    assert!(
        note_request(&requests[1]).ends_with("focus on:\n\nfirst\n\nsecond"),
        "{}",
        note_request(&requests[1])
    );
}

#[test]
fn a_compaction_with_no_instructions_asks_for_the_note_only() {
    let mut session = injected(
        handed_after_a_call(),
        vec![compaction("c_1", None), compaction("c_2", Some(""))],
        settings(),
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert!(
        !of_kind(&lines, "compaction_completed")[0]
            .payload
            .contains_key("instructions")
    );
    let requests = session.requests();
    let asked = note_request(&requests[1]);
    assert!(asked.starts_with("Fiber is about to restart your context."));
    assert!(asked.ends_with(NOTE_REQUEST_END), "{asked}");
    assert!(!asked.contains("The person asked"));
}

#[test]
fn a_compaction_held_at_the_end_of_the_turn_continues_the_turn() {
    // The first reply calls no tool, and the command arrived while it was
    // being written: the end-of-turn check finds it.
    let mut session = injected(
        vec![
            said("Hello.", 100),
            Scripted::text("The note."),
            said("More.", 50),
        ],
        vec![compaction("c_h", Some("go on"))],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, REPLY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let requests = session.requests();
    assert_eq!(requests.len(), 3);
    // The note request holds the reply the turn had just ended on.
    assert_eq!(text_of(&requests[1].conversation[2]), "Hello.");
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(
        requests[2].conversation[1],
        user("The person's new message:\nhi")
    );
    assert_eq!(requests[2].conversation[2], user("The note."));
}

#[test]
fn a_person_compaction_on_the_automatic_boundary_runs_once_as_the_persons() {
    let mut session = injected(
        vec![
            called(TRIGGER),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        vec![compaction("c_h", None)],
        settings(),
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "person"
    );
}

#[test]
fn a_steer_drop_cannot_drop_a_compaction() {
    let (ack, answer) = answered();
    let mut session = injected(
        handed_after_a_call(),
        vec![
            compaction("c_h", None),
            Delivery::SteerDrop(contract::CommandId("c_h".into()), ack),
        ],
        settings(),
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    let rejected = Deadline::after(DEADLINE)
        .recv(&answer)
        .unwrap()
        .unwrap_err();
    assert_eq!(rejected.code, ErrorCode::StaleRequest);
}

#[test]
fn a_steer_drop_between_turns_cannot_drop_a_compaction_either() {
    let (ack, answer) = answered();
    let mut session = session(vec![Scripted::text("The note.")], settings());
    session.inbox.send(compaction("c_h", None)).unwrap();
    session
        .inbox
        .send(Delivery::SteerDrop(contract::CommandId("c_h".into()), ack))
        .unwrap();

    let outcome = session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, COMPACTED, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let rejected = Deadline::after(DEADLINE)
        .recv(&answer)
        .unwrap()
        .unwrap_err();
    assert_eq!(rejected.code, ErrorCode::StaleRequest);
}

#[test]
fn a_person_compaction_between_turns_is_a_turn_of_its_own() {
    let (ack, answer) = answered();
    let mut session = session(
        vec![
            Scripted::text("The note."),
            said("Next.", 50),
            Scripted::text("Again."),
        ],
        settings(),
    );
    session
        .inbox
        .send(Delivery::Compaction(
            contract::CommandId("c_h".into()),
            contract::commands::Compact {
                instructions: Some("focus".into()),
            },
            ack,
        ))
        .unwrap();

    let outcome = session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, COMPACTED, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert!(
        Deadline::after(DEADLINE)
            .recv(&answer)
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(
        serde_json::Value::Object(of_kind(&lines, "turn_started")[0].payload.clone()),
        json!({"input": [{"type": "compaction", "command_id": "c_h"}]})
    );
    assert_eq!(
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "person"
    );
    // No request after the note.
    let requests = session.requests();
    assert_eq!(requests.len(), 1);
    // The opening message was all there was to compact, and no reply
    // measured it: its size is estimated at a token to four bytes.
    let opening = text_of(&requests[0].conversation[0]);
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["tokens_before"],
        opening.len().div_ceil(4)
    );
    assert_eq!(requests[0].conversation.len(), 2);
    assert!(is_opening(&requests[0].conversation[0]));
    assert!(note_request(&requests[0]).ends_with("focus on:\n\nfocus"));

    // The next turn starts from the note.
    let (outcome, second) = run(&mut session, "next");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&second),
        &[&["turn_started"], STEP, REPLY, ENDED].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let requests = session.requests();
    let next = &requests[1].conversation;
    assert_eq!(next.len(), 3);
    assert!(is_opening(&next[0]));
    assert_eq!(next[1], user("The note."));
    assert_eq!(next[2], user("next"));
    // The live conversation is what a rebuild renders.
    let rebuilt = session.rebuilt();
    assert_eq!(rebuilt[..3], next[..]);
}

#[test]
fn a_prompt_in_the_drain_of_a_compaction_is_carried_and_answered_after_it() {
    for prompt_first in [false, true] {
        let (prompt_ack, prompt_answer) = answered();
        let mut session = session(
            vec![Scripted::text("The note."), said("Answer.", 50)],
            settings(),
        );
        let prompt = Delivery::Prompt(support::message("hi"), prompt_ack);
        let command = compaction("c_h", None);
        for delivery in if prompt_first {
            [prompt, command]
        } else {
            [command, prompt]
        } {
            session.inbox.send(delivery).unwrap();
        }

        let outcome = session.turn();
        let lines = session.lines();
        fakes::event_kinds::assert_kinds_multiset(
            &support::kinds(&lines),
            &[OPENING, STEP, COMPACTED, REPLY, ENDED].concat(),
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

        assert_eq!(outcome, Some(TurnOutcome::Completed));
        assert!(
            Deadline::after(DEADLINE)
                .recv(&prompt_answer)
                .unwrap()
                .is_ok()
        );
        let input = &of_kind(&lines, "turn_started")[0].payload["input"];
        let types: Vec<&str> = input
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            types,
            if prompt_first {
                ["message", "compaction"]
            } else {
                ["compaction", "message"]
            }
        );
        let requests = session.requests();
        assert_eq!(requests.len(), 2);
        // The note request holds the prompt, and the answer is asked from
        // the note after it.
        assert_eq!(requests[0].conversation[1], user("hi"));
        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
        assert_eq!(
            requests[1].conversation[1],
            user("The person's new message:\nhi")
        );
        assert_eq!(requests[1].conversation[2], user("The note."));
    }
}

#[test]
fn a_failed_compaction_between_turns_still_ends_the_turn_without_a_request() {
    let mut session = session(
        vec![failed(ErrorCode::InvalidRequest), said("Never.", 1)],
        settings(),
    );
    session.inbox.send(compaction("c_h", None)).unwrap();

    let outcome = session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "usage_recorded",
                "assistant_message_completed",
                "compaction_completed",
            ],
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["outcome"],
        "failed"
    );
    assert_eq!(session.requests().len(), 1);
}

#[test]
fn a_turn_a_job_started_goes_on_after_a_compaction() {
    // The turn's input holds no message, but it did not begin as a compaction.
    let notice = Delivery::Job(contract::inbox::JobNotice {
        completed: contract::events::JobCompleted {
            job_id: contract::JobId("j_1".into()),
            status: contract::events::Outcome::Completed,
            error: None,
            process: None,
            output_tail: None,

            notice: None,
            changed_by: None,
            protected_paths: None,
        },
        claim: contract::inbox::Claim(Box::new(|| Some(Vec::new()))),
        delegate: None,
    });
    let mut session = injected(
        handed_after_a_call(),
        vec![compaction("c_h", None)],
        settings(),
    );
    session.inbox.send(notice).unwrap();

    let outcome = session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            &[
                "session_started",
                "preamble_built",
                "opening_message",
                "turn_started",
            ],
            STEP,
            &["job_completed"],
            CALL_BODY,
            STEP,
            COMPACTED,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(session.requests().len(), 3);
}

#[test]
fn a_compaction_is_refused_closing_once_close_was_taken_with_nothing_to_start() {
    let (ack, answer) = answered();
    let mut session = session(vec![said("Never.", 1)], settings());
    session.inbox.send(Delivery::Close(ignore())).unwrap();
    session
        .inbox
        .send(Delivery::Compaction(
            contract::CommandId("c_h".into()),
            contract::commands::Compact { instructions: None },
            ack,
        ))
        .unwrap();

    assert_eq!(session.turn(), None);

    let rejected = Deadline::after(DEADLINE)
        .recv(&answer)
        .unwrap()
        .unwrap_err();
    assert_eq!(rejected.code, ErrorCode::Closing);
    assert!(session.requests().is_empty());
}

#[test]
fn a_compaction_after_close_joins_a_turn_that_already_has_input() {
    let (ack, answer) = answered();
    let mut session = session(
        vec![Scripted::text("The note."), said("Done.", 50)],
        settings(),
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.inbox.send(Delivery::Close(ignore())).unwrap();
    session
        .inbox
        .send(Delivery::Compaction(
            contract::CommandId("c_h".into()),
            contract::commands::Compact { instructions: None },
            ack,
        ))
        .unwrap();

    let outcome = session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert!(Deadline::after(DEADLINE).recv(&answer).unwrap().is_ok());
}

// A tool's compaction (`docs/compaction.md`, "A tool").

/// A tool that returns no content and `control.compact` of `note`.
fn wrapping(name: &'static str, note: &str) -> Arc<TestTool> {
    let mut tool = TestTool::reads(name, "");
    tool.output.content = Vec::new();
    tool.output.control = Some(Control {
        compact: Some(note.into()),
        ..Default::default()
    });
    Arc::new(tool)
}

/// A reply of `names` called, each with its own arguments, with `tokens` in
/// its prompt.
fn calling(names: &[&str], tokens: u64) -> Scripted {
    let calls: Vec<(&str, serde_json::Value)> = names
        .iter()
        .enumerate()
        .map(|(index, name)| (*name, json!({"city": format!("city {index}")})))
        .collect();
    with_tokens(calls_reply("", &calls), tokens, 0)
}

fn tool_session(script: Vec<Scripted>, tools: Vec<Arc<TestTool>>) -> Session {
    Session::with_tools(
        script,
        None,
        tools
            .into_iter()
            .map(|tool| tool as Arc<dyn contract::tool::Tool>)
            .collect(),
    )
    .compaction(settings())
    .retry(no_wait())
}

/// A reply of calls with no sibling: the calls' lines, their starts and
/// completions.
fn call_lines(count: usize) -> Vec<&'static str> {
    let mut kinds = vec!["assistant_message_started", "assistant_message_delta"];
    kinds.extend(std::iter::repeat_n("tool_call_arguments_delta", count));
    kinds.extend(std::iter::repeat_n("tool_call_requested", count));
    kinds.extend(["usage_recorded", "assistant_message_completed"]);
    kinds.extend(std::iter::repeat_n("tool_call_started", count));
    kinds.extend(std::iter::repeat_n("tool_call_completed", count));
    kinds
}

#[test]
fn a_call_that_sets_control_compact_restarts_the_context_from_its_note() {
    let mut session = tool_session(
        vec![calling(&["wrapup"], 500), said("Done.", 50)],
        vec![wrapping("wrapup", "Tool note.")],
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            &call_lines(1),
            &["compaction_completed", "opening_message"],
            STEP,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let call = of_kind(&lines, "tool_call_requested")[0];
    assert_eq!(
        serde_json::Value::Object(of_kind(&lines, "compaction_completed")[0].payload.clone()),
        json!({
            "outcome": "completed",
            "note": [call.action_id.as_ref().unwrap().0],
            "tokens_before": 500,
        })
    );
    // No note request: the tool's argument was the note.
    assert!(of_kind(&lines, "compaction_started").is_empty());
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    let next = &requests[1].conversation;
    assert_eq!(next.len(), 3);
    assert!(is_opening(&next[0]));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(next[1], user("The person's new message:\nhi"));
    assert_eq!(next[2], user("Tool note."));
    assert_eq!(requests[1].previous_end, None);
}

#[test]
fn the_other_calls_of_the_step_follow_the_note_in_call_order() {
    let mut session = tool_session(
        vec![
            calling(&["get_weather", "wrapup", "get_weather"], 500),
            said("Done.", 50),
            Scripted::text("Again."),
        ],
        vec![weather(), wrapping("wrapup", "Tool note.")],
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            &call_lines(3),
            &["compaction_completed", "opening_message"],
            STEP,
            REPLY,
            ENDED,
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

    let ids: Vec<&str> = of_kind(&lines, "tool_call_requested")
        .iter()
        .map(|line| line.action_id.as_ref().unwrap().0.as_str())
        .collect();
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["note"],
        json!([ids[1]])
    );
    // The prompt tokens, and the two one-token results written after the
    // reply that measured them.
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["tokens_before"],
        502
    );
    let requests = session.requests();
    let next = &requests[1].conversation;
    assert_eq!(next.len(), 7);
    assert_eq!(next[2], user("Tool note."));
    // The calls in call order, then their results in the same order.
    let called: Vec<&str> = next[3..5]
        .iter()
        .map(|input| {
            let Input::ToolCall { action_id, .. } = input else {
                panic!("a call: {input:?}");
            };
            action_id.0.as_str()
        })
        .collect();
    assert_eq!(called, [ids[0], ids[2]]);
    let results: Vec<(&str, &str)> = next[5..]
        .iter()
        .map(|input| {
            let Input::ToolResult {
                action_id, text, ..
            } = input
            else {
                panic!("a result: {input:?}");
            };
            (action_id.0.as_str(), text.as_str())
        })
        .collect();
    assert_eq!(results, [(ids[0], "abcd"), (ids[2], "abcd")]);
    // The live conversation is what a rebuild renders.
    let rebuilt = session.rebuilt();
    assert_eq!(rebuilt[..7], next[..]);
}

#[test]
fn two_calls_that_set_control_compaction_join_their_notes_in_call_order() {
    // Call order, not name order.
    let mut session = tool_session(
        vec![
            calling(&["wrap_b", "get_weather", "wrap_a"], 500),
            said("Done.", 50),
            Scripted::text("Again."),
        ],
        vec![
            wrapping("wrap_a", "A note."),
            wrapping("wrap_b", "B note."),
            weather(),
        ],
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            &call_lines(3),
            &["compaction_completed", "opening_message"],
            STEP,
            REPLY,
            ENDED,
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

    let ids: Vec<&str> = of_kind(&lines, "tool_call_requested")
        .iter()
        .map(|line| line.action_id.as_ref().unwrap().0.as_str())
        .collect();
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["note"],
        json!([ids[0], ids[2]])
    );
    let next = &session.requests()[1].conversation;
    assert_eq!(next[2], user("B note.\n\nA note."));
    // Only the weather call is left to follow the note.
    assert_eq!(next.len(), 5);
    assert!(matches!(&next[3], Input::ToolCall { action_id, .. } if action_id.0 == ids[1]));
    assert!(matches!(&next[4], Input::ToolResult { action_id, .. } if action_id.0 == ids[1]));
    assert_eq!(session.rebuilt()[..5], next[..]);
}

#[test]
fn the_loop_acts_on_the_field_and_never_on_the_tool_name() {
    // A tool named `compact` that sets nothing does not compact.
    let mut session = tool_session(
        vec![calling(&["compact"], 500), said("Done.", 50)],
        vec![Arc::new(TestTool::reads("compact", "Not a note."))],
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, &call_lines(1), STEP, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert!(of_kind(&lines, "compaction_completed").is_empty());
}

#[test]
fn a_call_that_failed_does_not_compact_whatever_it_set() {
    let mut tool = TestTool::failing("wrapup", ErrorCode::ToolError);
    tool.output.control = Some(Control {
        compact: Some("Never.".into()),
        ..Default::default()
    });
    let mut session = tool_session(
        vec![calling(&["wrapup"], 500), said("Done.", 50)],
        vec![Arc::new(tool)],
    );

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, &call_lines(1), STEP, REPLY, ENDED].concat(),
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

    assert!(of_kind(&lines, "compaction_completed").is_empty());
}

#[test]
fn a_held_person_compaction_still_runs_at_the_boundary_after_a_tool_compaction() {
    let mut session = Session::with_tools_injecting(
        vec![
            calling(&["wrapup"], 500),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        vec![compaction("c_h", Some("focus"))],
        vec![wrapping("wrapup", "Tool note.")],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            &call_lines(1),
            &["compaction_completed", "opening_message"],
            STEP,
            COMPACTED,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    // The person's compaction asked for its note from the context the tool's
    // compaction made.
    let requests = session.requests();
    assert_eq!(requests[1].conversation[2], user("Tool note."));
    assert_eq!(requests[2].conversation[2], user("The note."));
}

// Overflow (`docs/compaction.md`, "Overflow").

/// A request the provider rejected for size: one assistant message, failed.
const REJECTED: &[&str] = &[
    "assistant_message_started",
    "usage_recorded",
    "assistant_message_completed",
];
/// A compaction whose note request failed.
const FAILED_NOTE: &[&str] = &[
    "compaction_started",
    "assistant_message_started",
    "usage_recorded",
    "assistant_message_completed",
    "compaction_completed",
];
const MOVED: &str = "Fiber: this result was moved out of your context. Its full text is at ";
/// What the `long` tool returns, and the first four bytes of it its bound
/// keeps.
const LONG: &str = "0123456789";

/// A tool whose result is cut to four bytes, so it has an artifact.
fn long() -> Arc<TestTool> {
    let mut tool = TestTool::reads("long", LONG);
    tool.bound = contract::tool::Bound { start: 4, end: 0 };
    Arc::new(tool)
}

fn overflowing() -> Scripted {
    failed(ErrorCode::ContextOverflow)
}

/// A reply calling the weather tool and the long tool, with `tokens` in its
/// prompt.
fn called_both(tokens: u64) -> Scripted {
    with_tokens(tool_call_reply("", &["get_weather", "long"]), tokens, 0)
}

fn both_tools() -> Vec<Arc<dyn contract::tool::Tool>> {
    vec![weather(), long()]
}

fn error_of(line: &Envelope) -> &str {
    line.payload["error"]["code"].as_str().unwrap()
}

#[test]
fn a_provider_overflow_moves_the_last_steps_results_and_compacts() {
    let mut session = Session::with_tools(
        vec![
            called_both(100),
            overflowing(),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        None,
        both_tools(),
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            support::TWO_CALLS_REPLY,
            support::TWO_CALLS_RUNS,
            STEP,
            REJECTED,
            COMPACTED,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "overflow"
    );
    let completions = of_kind(&lines, "tool_call_completed");
    let weather_id = completions[0].action_id.as_ref().unwrap().0.clone();
    let long_id = completions[1].action_id.as_ref().unwrap().0.clone();
    let cut = completions[1].payload["artifact"].as_str().unwrap();
    assert!(completions[0].payload.get("artifact").is_none());

    let session_dir = std::fs::canonicalize(&session.dir).unwrap();
    let requests = session.requests();
    assert_eq!(requests.len(), 4);
    // The note request: the unchanged conversation, with each result moved.
    let asked = &requests[2].conversation;
    assert_eq!(asked.len(), requests[1].conversation.len() + 1);
    let results: Vec<&str> = asked
        .iter()
        .filter_map(|input| match input {
            Input::ToolResult { text, .. } => Some(text.as_str()),
            Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .collect();
    assert_eq!(results.len(), 2);
    let written = format!("artifacts/{weather_id}.txt");
    assert_eq!(
        results[0],
        format!("{MOVED}{}.", session_dir.join(&written).display())
    );
    assert_eq!(
        results[1],
        format!("{MOVED}{}.", session_dir.join(cut).display())
    );
    assert_eq!(cut, format!("artifacts/{long_id}.txt"));
    // A result without an artifact now has one holding its text; one with an
    // artifact is not rewritten.
    assert_eq!(
        std::fs::read_to_string(session_dir.join(&written)).unwrap(),
        "abcd"
    );
    assert_eq!(
        std::fs::read_to_string(session_dir.join(cut)).unwrap(),
        LONG
    );
    // The replacement is only in the note request: the log keeps the result.
    assert!(!lines.iter().any(|line| {
        serde_json::to_string(&line.payload)
            .unwrap()
            .contains("moved out of your context")
    }));
    // The step's request is sent again from the new context.
    let next = &requests[3].conversation;
    assert_eq!(next.len(), 3);
    assert!(is_opening(&next[0]));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(next[1], user("The person's new message:\nhi"));
    assert_eq!(next[2], user("The note."));
    assert_eq!(requests[3].previous_end, None);
    assert_eq!(attempt_numbers(&lines), [1, 1, 1, 1]);
    assert_no_stored_attempt(&lines);
}

#[test]
fn a_retried_note_request_counts_its_own_attempts() {
    let mut session = Session::with_tools(
        vec![
            called_both(100),
            overflowing(),
            failed(ErrorCode::RateLimited),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        None,
        both_tools(),
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            support::TWO_CALLS_REPLY,
            support::TWO_CALLS_RUNS,
            STEP,
            REJECTED,
            &[
                "compaction_started",
                "assistant_message_started",
                "usage_recorded",
                "assistant_message_completed",
                "retry_scheduled",
            ],
            support::REPLY,
            &["compaction_completed", "opening_message"],
            REPLY,
            ENDED,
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
    assert_eq!(attempt_numbers(&lines), [1, 1, 1, 2, 1]);
    assert_no_stored_attempt(&lines);
    let waits: Vec<&Envelope> = of_kind(&lines, "retry_scheduled");
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].payload["attempt"], 2);
}

#[test]
fn a_note_request_rejected_for_size_fails_the_turn_context_overflow() {
    let mut session = Session::with_tools(
        vec![called_both(100), overflowing(), overflowing()],
        None,
        both_tools(),
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            support::TWO_CALLS_REPLY,
            support::TWO_CALLS_RUNS,
            STEP,
            REJECTED,
            FAILED_NOTE,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Failed));
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(error_of(done[0]), "context_overflow");
    assert_eq!(error_of(lines.last().unwrap()), "context_overflow");
    assert_eq!(session.requests().len(), 3);
}

#[test]
fn a_provider_overflow_with_automatic_compaction_off_fails_the_turn() {
    let mut session =
        Session::with_tools(vec![called_both(100), overflowing()], None, both_tools())
            .compaction(CompactionSettings {
                enabled: false,
                ..settings()
            })
            .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            support::TWO_CALLS_REPLY,
            support::TWO_CALLS_RUNS,
            STEP,
            REJECTED,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Failed));
    assert_eq!(error_of(lines.last().unwrap()), "context_overflow");
    assert_eq!(session.requests().len(), 2);
}

fn first_request_estimate(prompt: &str) -> u64 {
    let mut session = Session::windowed(
        vec![Scripted::text("Done.")],
        Vec::new(),
        fakes::CONTEXT_WINDOW,
    )
    .compaction(CompactionSettings {
        enabled: false,
        ..settings()
    })
    .retry(no_wait());
    let (outcome, _) = run(&mut session, prompt);
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let request = session.requests().pop().unwrap();
    request
        .conversation
        .iter()
        .map(|input| match input {
            Input::User { text, .. } => u64::try_from(text.len()).unwrap().div_ceil(4),
            other @ (Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. }) => {
                panic!("unexpected input in the first request: {other:?}")
            }
        })
        .sum()
}

#[test]
fn a_context_at_window_minus_one_sends_with_automatic_compaction_off() {
    let prompt = "x";
    let window = first_request_estimate(prompt) + 1;
    let mut session = Session::windowed(vec![Scripted::text("Done.")], Vec::new(), window)
        .compaction(CompactionSettings {
            enabled: false,
            ..settings()
        })
        .retry(no_wait());

    let (outcome, _) = run(&mut session, prompt);
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(session.requests().len(), 1);
}

#[test]
fn a_dense_base64_request_over_window_fails_before_a_model_call_with_automatic_compaction_off() {
    const WINDOW: u64 = 128_000;
    let payload = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".repeat(2_048);
    assert!((payload.len().div_ceil(4) as u64) < WINDOW);
    assert!((payload.len() as u64) > WINDOW);

    let disabled = CompactionSettings {
        enabled: false,
        ..settings()
    };
    let provider = Arc::new(ScriptedProvider::new(vec![Scripted::text("Done.")]));
    let mut session = Session::windowed(Vec::new(), Vec::new(), WINDOW)
        .compaction(disabled.clone())
        .retry(no_wait());
    let looped = session
        .looped
        .take()
        .unwrap()
        .switcher(
            prepare_with_window(
                Arc::clone(&provider),
                "openai/chat-latest",
                WINDOW,
                disabled.clone(),
            ),
            Switchable { chosen: None },
        )
        .compaction(disabled);
    session.looped = Some(looped);
    session
        .inbox
        .send(model("openai/chat-latest", None))
        .unwrap();

    let (outcome, lines) = run(&mut session, &payload);
    assert_eq!(outcome, Some(TurnOutcome::Failed));
    let completed = of_kind(&lines, "turn_completed");
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].payload["error"]["code"], "context_overflow");
    assert_eq!(provider.requests().len(), 0, "the provider was called");
    assert!(of_kind(&lines, "retry_scheduled").is_empty());
}

#[test]
fn a_context_at_the_window_sends_with_automatic_compaction_off() {
    let prompt = "x";
    let window = first_request_estimate(prompt);
    let mut session = Session::windowed(vec![Scripted::text("Done.")], Vec::new(), window)
        .compaction(CompactionSettings {
            enabled: false,
            ..settings()
        })
        .retry(no_wait());

    let (outcome, _) = run(&mut session, prompt);
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(session.requests().len(), 1);
}

#[test]
fn a_context_at_window_plus_one_fails_before_a_model_call_with_automatic_compaction_off() {
    let prompt = "x";
    let window = first_request_estimate(prompt) - 1;
    let mut session = Session::windowed(vec![Scripted::text("Done.")], Vec::new(), window)
        .compaction(CompactionSettings {
            enabled: false,
            ..settings()
        })
        .retry(no_wait());

    let (outcome, lines) = run(&mut session, prompt);
    assert_eq!(outcome, Some(TurnOutcome::Failed));
    assert_eq!(error_of(lines.last().unwrap()), "context_overflow");
    assert!(
        session.requests().is_empty(),
        "an oversized request was sent"
    );
}

#[test]
fn an_overflow_in_the_step_of_a_failed_automatic_compaction_fails_the_turn() {
    // The automatic compaction at the step's start fails, then the step's
    // request overflows: one compaction per step.
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            failed(ErrorCode::QuotaExceeded),
            overflowing(),
        ],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, FAILED_NOTE, REJECTED, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Failed));
    assert_eq!(of_kind(&lines, "compaction_started").len(), 1);
    assert_eq!(error_of(lines.last().unwrap()), "context_overflow");
}

#[test]
fn an_overflow_in_a_later_step_than_a_failed_automatic_compaction_compacts() {
    // Step 2: the automatic compaction fails, and the request goes on. Step 3:
    // the automatic trigger stays blocked, but the overflow rule runs.
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            failed(ErrorCode::QuotaExceeded),
            called(100),
            overflowing(),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            FAILED_NOTE,
            CALL_BODY,
            STEP,
            REJECTED,
            COMPACTED,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let started = of_kind(&lines, "compaction_started");
    assert_eq!(started[0].payload["trigger"], "auto");
    assert_eq!(started[1].payload["trigger"], "overflow");
}

#[test]
fn a_second_overflow_in_one_step_fails_the_turn() {
    let mut session = session(
        vec![
            called(100),
            overflowing(),
            Scripted::text("The note."),
            overflowing(),
        ],
        settings(),
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING, STEP, CALL_BODY, STEP, REJECTED, COMPACTED, REJECTED, ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Failed));
    assert_eq!(error_of(lines.last().unwrap()), "context_overflow");
    assert_eq!(of_kind(&lines, "compaction_started").len(), 1);
}

#[test]
fn a_last_step_with_no_tool_call_asks_for_the_note_on_the_unchanged_conversation() {
    // A text reply, then a steer that arrived during it: the next step's
    // request overflows with no tool result in the last step.
    let mut session = Session::with_tools_injecting(
        vec![
            said("Hello.", 100),
            overflowing(),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        vec![support::steer("and more")],
        vec![weather()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");

    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            REPLY,
            &["steering_queue"],
            STEP,
            &["steering_queue", "steering_applied"],
            REJECTED,
            COMPACTED,
            REPLY,
            ENDED,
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
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "overflow"
    );
    let requests = session.requests();
    assert_eq!(requests.len(), 4);
    let asked = &requests[2].conversation;
    assert_eq!(asked[..asked.len() - 1], requests[1].conversation[..]);
    assert!(text_of(asked.last().unwrap()).starts_with("Fiber is about to restart"));
    // The carried input and steer are labelled as the person's new message.
    let next = &requests[3].conversation;
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(next[1], user("The person's new message:\nhi"));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(next[2], user("The person's new message:\nand more"));
    assert_eq!(next[3], user("The note."));
}

#[test]
fn a_result_before_the_last_reply_stays_in_the_note_request() {
    // The first turn's call and its text reply, then a second turn whose
    // first request overflows: its last step called no tool, and the
    // first turn's result is not the last step's.
    let mut session = session(
        vec![
            called(100),
            said("Hello.", 100),
            overflowing(),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        settings(),
    );
    let (_, first) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&first),
        &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED].concat(),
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
    let (outcome, lines) = run(&mut session, "more");

    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[&["turn_started"], STEP, REJECTED, COMPACTED, REPLY, ENDED].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let requests = session.requests();
    let asked = &requests[3].conversation;
    assert_eq!(asked[..asked.len() - 1], requests[2].conversation[..]);
}

#[test]
fn a_result_whose_artifact_cannot_be_written_stays_in_the_note_request() {
    let mut session = session(
        vec![
            called(100),
            overflowing(),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        settings(),
    );
    // No file can be written under `artifacts/`.
    let artifacts = session.dir.join("artifacts");
    std::fs::remove_dir_all(&artifacts).unwrap();
    std::fs::write(&artifacts, "not a directory").unwrap();

    let (outcome, lines) = run(&mut session, "hi");

    // `docs/compaction.md`, "Overflow" steps 1-2: the overflow arm moves
    // the last step's results aside and asks for the note on the smaller
    // request, so the ordered kinds below hold with the notice set aside.
    // The failed write stays inline with a watcher-only `notice`
    // (`docs/events.md`, "Durable and ephemeral"); a notice names no position, so it is
    // asserted as a count, not in order.
    let without_notice: Vec<Envelope> = lines
        .iter()
        .filter(|line| line.kind() != EventKind::Notice)
        .cloned()
        .collect();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&without_notice),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            REJECTED,
            &[
                "compaction_started",
                "assistant_message_started",
                "assistant_message_delta",
                "assistant_message_delta",
                "text_completed",
                "usage_recorded",
                "assistant_message_completed",
                "compaction_completed",
                "opening_message",
            ],
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&without_notice),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );

    assert_eq!(of_kind(&lines, "notice").len(), 1);

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["outcome"],
        "completed"
    );
    let notice = &of_kind(&lines, "notice")[0].payload;
    // `docs/events.md`, "Durable and ephemeral": the failed write is a failure outside
    // any action, carried as an ephemeral notice; `docs/errors.md`,
    // "Registry": `io_failed` names the path that refused the write.
    assert_eq!(notice["code"], "io_failed");
    assert!(
        notice["message"]
            .as_str()
            .unwrap()
            .starts_with("Could not write artifact artifacts/")
    );
    assert!(
        notice["message"]
            .as_str()
            .unwrap()
            .ends_with(". The result stays in the note request.")
    );
    let requests = session.requests();
    let asked = &requests[2].conversation;
    // The result is as it was: `abcd`.
    assert_eq!(asked[3], requests[1].conversation[3]);
    assert!(matches!(&asked[3], Input::ToolResult { text, .. } if text == "abcd"));
}

#[test]
fn a_cancel_during_the_overflow_note_request_ends_the_turn_interrupted() {
    let mut session = Session::cancelling_at_call(
        vec![called(100), overflowing(), Scripted::text("never read")],
        3,
        vec![weather()],
    )
    .compaction(settings())
    .retry(no_wait());

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            REJECTED,
            &[
                "compaction_started",
                "assistant_message_started",
                "usage_recorded",
                "compaction_completed",
            ],
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Interrupted));
    assert_eq!(
        of_kind(&lines, "compaction_completed")[0].payload["outcome"],
        "cancelled"
    );
    assert_eq!(session.requests().len(), 3);
}

/// A settings whose automatic trigger is twice the window, so an estimate
/// over the window is not compacted at the step's start.
fn beyond_the_window() -> CompactionSettings {
    CompactionSettings {
        tokens: 1_000_000,
        window_fraction: 2.0,
        ..settings()
    }
}

const WINDOW: u64 = 1_000;

fn windowed(script: Vec<Scripted>, settings: CompactionSettings, window: u64) -> Session {
    Session::windowed(script, vec![weather()], window)
        .compaction(settings)
        .retry(no_wait())
}

#[test]
fn an_estimate_over_a_known_window_compacts_before_sending() {
    // 1,000 prompt tokens and a one-token result: 1,001 over the window.
    let mut session = windowed(
        vec![
            called(WINDOW),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        beyond_the_window(),
        WINDOW,
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let started = of_kind(&lines, "compaction_started");
    assert_eq!(started[0].payload["trigger"], "overflow");
    // No request that would not fit was made: the note request, then the
    // step's request from the new context.
    let requests = session.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        matches!(&requests[1].conversation[3], Input::ToolResult { text, .. }
        if text.starts_with(MOVED))
    );
    assert_eq!(requests[2].conversation.len(), 3);
}

#[test]
fn an_estimate_exactly_at_the_window_is_sent() {
    let mut session = windowed(
        vec![called(WINDOW - 1), said("Done.", 50)],
        beyond_the_window(),
        WINDOW,
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn an_estimate_exactly_at_the_window_compacts_automatically() {
    // 999 prompt tokens and a one-token result: 1,000, exactly the window.
    // The overflow arm takes only a strictly larger estimate
    // (`docs/compaction.md`, "Overflow"), so the automatic trigger fires
    // (`docs/compaction.md`, "Automatic") on the same kinds as an
    // estimate just below the trigger's window would.
    let mut session = windowed(
        vec![
            called(WINDOW - 1),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        settings(),
        WINDOW,
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, REPLY, ENDED].concat(),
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "auto"
    );
}

#[test]
fn automatic_compaction_off_refuses_an_over_window_request_before_a_model_call() {
    let prompt = "x";
    let window = first_request_estimate(prompt).saturating_sub(1);
    let mut session = Session::windowed(vec![said("Done.", 50)], Vec::new(), window)
        .compaction(CompactionSettings {
            enabled: false,
            ..settings()
        })
        .retry(no_wait());

    let (outcome, lines) = run(&mut session, prompt);
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, ENDED].concat(),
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
    assert_eq!(outcome, Some(TurnOutcome::Failed));
    assert_eq!(error_of(lines.last().unwrap()), "context_overflow");
    assert!(
        session.requests().is_empty(),
        "an oversized request was sent"
    );
}

#[test]
fn an_estimate_over_the_window_after_a_compaction_in_the_step_fails_the_turn() {
    // The estimate is over the 1,000-token window, so the automatic check
    // routes the step through overflow compaction before the request.
    let mut session = windowed(
        vec![called(WINDOW), Scripted::text(&"x".repeat(8_000))],
        CompactionSettings {
            window_fraction: 0.7,
            ..beyond_the_window()
        },
        WINDOW,
    );

    let (outcome, lines) = run(&mut session, "hi");

    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, COMPACTED, ENDED].concat(),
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
    assert_eq!(outcome, Some(TurnOutcome::Failed));
    assert_eq!(of_kind(&lines, "compaction_started").len(), 1);
    assert_eq!(error_of(lines.last().unwrap()), "context_overflow");
    assert_eq!(session.requests().len(), 2);
}

#[test]
fn the_live_conversation_after_an_overflow_compaction_is_what_a_rebuild_renders() {
    let mut session = Session::with_tools(
        vec![
            called_both(100),
            overflowing(),
            Scripted::text("The note."),
            said("Done.", 50),
            Scripted::text("Again."),
        ],
        None,
        both_tools(),
    )
    .compaction(settings())
    .retry(no_wait());

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            support::TWO_CALLS_REPLY,
            support::TWO_CALLS_RUNS,
            STEP,
            REJECTED,
            COMPACTED,
            REPLY,
            ENDED,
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

    let requests = session.requests();
    let rebuilt = session.rebuilt();
    // The request after the compaction, then the reply it got.
    assert_eq!(rebuilt.len(), 4);
    assert_eq!(rebuilt[..3], requests[3].conversation[..]);
    assert_eq!(text_of(&rebuilt[3]), "Done.");
}

#[test]
fn a_failed_overflow_compaction_leaves_what_a_rebuild_renders_as_before() {
    let mut session = Session::with_tools(
        vec![
            called_both(100),
            overflowing(),
            overflowing(),
            Scripted::text("Again."),
        ],
        None,
        both_tools(),
    )
    .compaction(settings())
    .retry(no_wait());

    let (_, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            support::TWO_CALLS_REPLY,
            support::TWO_CALLS_RUNS,
            STEP,
            REJECTED,
            FAILED_NOTE,
            ENDED,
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

    // The conversation the overflowing request held, the results unmoved.
    let requests = session.requests();
    assert_eq!(session.rebuilt(), &requests[1].conversation[..]);
}

#[test]
fn a_result_carried_past_a_tool_compaction_keeps_its_artifact_for_an_overflow() {
    let mut session = tool_session(
        vec![
            calling(&["wrapup", "long"], 500),
            overflowing(),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        vec![wrapping("wrapup", "Tool note."), long()],
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            support::TWO_CALLS_REPLY,
            support::TWO_CALLS_RUNS,
            &["compaction_completed", "opening_message"],
            STEP,
            REJECTED,
            COMPACTED,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let cut = of_kind(&lines, "tool_call_completed")[1].payload["artifact"]
        .as_str()
        .unwrap();
    let session_dir = std::fs::canonicalize(&session.dir).unwrap();
    let asked = &session.requests()[2].conversation;
    // The sibling call and its result follow the note; the result is moved
    // to the artifact the tool wrote, which is not rewritten.
    assert!(matches!(&asked[asked.len() - 3], Input::ToolCall { .. }));
    let Input::ToolResult { text, .. } = &asked[asked.len() - 2] else {
        panic!("not a result");
    };
    assert_eq!(
        *text,
        format!("{MOVED}{}.", session_dir.join(cut).display())
    );
    assert_eq!(
        std::fs::read_to_string(session_dir.join(cut)).unwrap(),
        LONG
    );
}

#[test]
fn a_compaction_rebuilds_the_section_from_its_current_files() {
    let held = fakes::TempDir::new("fiber-compaction-sections");
    let file = held.path().join("index.md");
    std::fs::write(&file, "Section v1.\n").unwrap();
    let mut session = Session::open_sectioned(
        vec![
            called(100),
            said("Done.", 100),
            called(TRIGGER - 1),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        Vec::new(),
        vec![weather()],
        r#loop::Model {
            reference: MODEL.into(),
            cost: None,
            subscription: false,
        },
        vec![("fiber.test/notes".into(), vec![file.clone()], None)],
    )
    .compaction(settings())
    .retry(no_wait());

    // The first turn stays below the trigger: its opening carries v1.
    let (outcome, first) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&first),
        &[OPENING, STEP, CALL_BODY, STEP, REPLY, ENDED].concat(),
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
    let first_openings = of_kind(&first, "opening_message");
    assert_eq!(first_openings.len(), 1);
    assert_eq!(
        first_openings[0].payload["extension_sections"],
        json!([{
            "extension": "fiber.test/notes",
            "files": [{"path": file.display().to_string(), "content": "Section v1.\n"}],
        }])
    );

    // The file changes before the compaction.
    std::fs::write(&file, "Section v2.\n").unwrap();

    let (outcome, second) = run(&mut session, "again");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&second),
        &[
            &["instruction_file"],
            &["turn_started"],
            STEP,
            CALL_BODY,
            STEP,
            COMPACTED,
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    // The turn-start check reports the outside edit as a diff naming the
    // section, before the compaction rebuilds from the current files.
    let changed = of_kind(&second, "instruction_file");
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].payload["reason"], "changed");
    assert_eq!(changed[0].payload["extension"], "fiber.test/notes");
    // A one-line file: the diff headers outweigh it, so the full text.
    assert_eq!(changed[0].payload["sent"], "full");
    // The compaction's rebuild carries the current content, v2.
    let rebuilt = of_kind(&second, "opening_message");
    assert_eq!(rebuilt.len(), 1);
    assert_eq!(
        rebuilt[0].payload["extension_sections"],
        json!([{
            "extension": "fiber.test/notes",
            "files": [{"path": file.display().to_string(), "content": "Section v2.\n"}],
        }])
    );
    // The request after the compaction sends the rebuilt section.
    let requests = session.requests();
    let next = &requests.last().unwrap().conversation;
    assert!(is_opening(&next[0]));
    let text = text_of(&next[0]);
    assert!(
        text.contains("# From the fiber.test/notes extension"),
        "{text}"
    );
    assert!(text.contains("Section v2."), "{text}");
    assert!(!text.contains("Section v1."), "{text}");
}

#[test]
fn a_tool_compaction_in_a_step_that_already_compacted_is_an_ordinary_result() {
    // The check compacts automatically, then the first reply in the new
    // context calls a tool that sets `control.compact`: at most one compaction
    // runs per step, so the call's result stays as any result does.
    let mut session = tool_session(
        vec![
            called(TRIGGER - 1),
            Scripted::text("The note."),
            calling(&["wrapup"], 50),
            said("Done.", 50),
            Scripted::text("Again."),
        ],
        vec![weather(), wrapping("wrapup", "Tool note.")],
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            COMPACTED,
            &call_lines(1),
            STEP,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(of_kind(&lines, "compaction_completed").len(), 1);
    let wrapup = of_kind(&lines, "tool_call_requested")[1]
        .action_id
        .as_ref()
        .unwrap()
        .0
        .clone();
    let requests = session.requests();
    assert_eq!(requests.len(), 4);
    // The context did not restart from the tool's note: the call and its
    // empty result follow the automatic compaction's note.
    let next = &requests[3].conversation;
    assert_eq!(next.len(), 5);
    assert!(is_opening(&next[0]));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(next[1], user("The person's new message:\nhi"));
    assert_eq!(next[2], user("The note."));
    assert!(matches!(&next[3], Input::ToolCall { action_id, .. } if action_id.0 == wrapup));
    assert!(matches!(
        &next[4],
        Input::ToolResult { action_id, text, .. } if action_id.0 == wrapup && text.is_empty()
    ));
    assert_eq!(session.rebuilt()[..5], next[..]);
}

#[test]
fn a_tool_may_compact_in_the_step_after_an_automatic_compaction() {
    let mut session = tool_session(
        vec![
            called(TRIGGER - 1),
            Scripted::text("The note."),
            calling(&["get_weather"], 50),
            calling(&["wrapup"], 60),
            said("Done.", 50),
        ],
        vec![weather(), wrapping("wrapup", "Tool note.")],
    );

    let (outcome, lines) = run(&mut session, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            COMPACTED,
            &call_lines(1),
            STEP,
            &call_lines(1),
            &["compaction_completed", "opening_message"],
            STEP,
            REPLY,
            ENDED,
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

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    let next = &session.requests()[4].conversation;
    assert_eq!(next.len(), 3);
    assert_eq!(next[2], user("Tool note."));
}

#[test]
fn a_skill_written_before_a_compaction_expands_after_it() {
    let mut session = session(
        vec![
            said("Hi.", 100),
            said("Still here.", 100),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        settings(),
    );
    // Turn 1 writes the opening message.
    let (outcome, first) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&first),
        &[OPENING, STEP, REPLY, ENDED].concat(),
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

    // Written after the opening, the skill is unknown to the maintained
    // set when it is admitted: the prompt is sent as written, and the
    // turn-start check appends its added line.
    let dir = session.workspace.join(".agents/skills/late");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: late\ndescription: Runs late.\n---\nRuns late.\n",
    )
    .unwrap();
    let (outcome, second) = run(&mut session, "/late 1");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&second),
        &[&["skills_changed", "turn_started"], STEP, REPLY, ENDED].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&second, "turn_started")[0].payload["input"][0]["content"][0]["text"],
        "/late 1"
    );

    // A person's compaction rewrites the opening message, which refreshes
    // the set: only that refresh tells the two turns apart.
    session.inbox.send(compaction("c_h", None)).unwrap();
    let outcome = session.turn();
    let handed = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&handed),
        &[&["turn_started"], STEP, COMPACTED, ENDED].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(outcome, Some(TurnOutcome::Completed));

    // Now the same prompt expands.
    let (outcome, third) = run(&mut session, "/late 1");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&third),
        &[&["turn_started"], STEP, REPLY, ENDED].concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        of_kind(&third, "turn_started")[0].payload["input"][0]["content"][0]["text"],
        "Runs late.\n\n1"
    );
}

/// The model a switch moves to, and the window it declares: small enough
/// that one skill's listing line passes 10% of it.
const SWITCHED_MODEL: &str = "fake/model-2";
const SWITCHED_WINDOW: u64 = 100;

/// A `Prepare` switching to `reference` with `window` as its context
/// window, keeping the session's other choices.
fn prepare_with_window(
    provider: Arc<ScriptedProvider>,
    reference: &str,
    window: u64,
    compaction: CompactionSettings,
) -> Prepare {
    let reference = reference.to_owned();
    Arc::new(
        move |args: &contract::commands::ModelArgs,
              _label: Option<&str>,
              chosen: Option<ThinkingLevel>| {
            let thinking = match &args.thinking {
                Some(level) => Some(level.parse::<ThinkingLevel>().map_err(|_| Rejection {
                    code: ErrorCode::InvalidArguments,
                    message: format!("unknown thinking level `{level}`"),
                })?),
                None => chosen,
            };
            let kept = thinking.or(chosen);
            Ok(Prepared {
                provider: Arc::clone(&provider) as Arc<dyn Provider>,
                model: r#loop::Model {
                    reference: reference.clone(),
                    cost: None,
                    subscription: false,
                },
                thinking: kept,
                chosen: kept,
                credential: Some("work".into()),
                cache_lifetime: CacheLifetime::OneHour,
                context_window: window,
                addendum: None,
                compaction: compaction.clone(),
                reviewer: Err(contract::shapes::Failure {
                    code: ErrorCode::NoModel,
                    message: r#loop::NO_MODEL_MESSAGE.into(),
                    retry_after_ms: None,
                    provider: None,
                }),
                web_search: Hosted::Keep,
                notices: Vec::new(),
                applied: None,
                credential_files: Vec::new(),
                observe: None,
                reviewer_observe: None,
            })
        },
    )
}

#[test]
fn a_compaction_after_a_model_switch_sizes_notices_by_the_new_window() {
    // One skill with a long description: its listing line passes 10% of
    // the switched window, but not of the session's wide start window.
    let mut session = Session::windowed(
        vec![Scripted::text("Hi.")],
        Vec::new(),
        fakes::CONTEXT_WINDOW,
    )
    .compaction(settings());
    let dir = session.workspace.join(".agents/skills/big");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: big\ndescription: {}\n---\nBody.\n",
            "x".repeat(200)
        ),
    )
    .unwrap();

    let (outcome, first) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&first),
        &[OPENING, STEP, REPLY, ENDED].concat(),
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
    assert!(
        of_kind(&first, "notice").is_empty(),
        "the wide window fits the listing"
    );

    // A model switch before the compaction moves the window the size
    // notices use: the compaction's fresh opening message is sized by the
    // new window, not the set's startup snapshot.
    let next = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("Again."),
        Scripted::text("The note."),
    ]));
    let looped = session.looped.take().unwrap().switcher(
        prepare_with_window(
            Arc::clone(&next),
            SWITCHED_MODEL,
            SWITCHED_WINDOW,
            CompactionSettings::default(),
        ),
        Switchable { chosen: None },
    );
    session.looped = Some(looped);
    session.inbox.send(model(SWITCHED_MODEL, None)).unwrap();
    let (outcome, switched) = run(&mut session, "again");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&switched),
        &[
            &["model_changed", "preamble_built", "turn_started"],
            STEP,
            REPLY,
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&switched),
        ("model_changed", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );

    session.inbox.send(compaction("c_h", None)).unwrap();
    let outcome = session.turn();
    let handed = session.lines();
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&handed),
        &[
            &["turn_started"],
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "assistant_message_delta",
                "assistant_message_delta",
                "text_completed",
                "usage_recorded",
                "assistant_message_completed",
                "compaction_completed",
                "opening_message",
                "notice",
            ],
            ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let notices = of_kind(&handed, "notice");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].payload["code"], "skills_large");
}

#[test]
fn a_person_compaction_runs_session_start_with_reason_compaction() {
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_added("fiber.test/inbox", "at compaction"));
    let mut session = injected(
        handed_after_a_call(),
        vec![compaction("c_h", None)],
        settings(),
    );
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, HANDED_CTX, REPLY, ENDED].concat(),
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
    // The hook sees the reason, as at every other start, and not the
    // compaction note.
    let workspace = session.workspace.display().to_string();
    assert_eq!(
        hooks.seen(),
        vec![
            (
                "Start".to_owned(),
                "s_05c85dd431fb8428".to_owned(),
                workspace.clone(),
            ),
            (
                "Compaction".to_owned(),
                "s_05c85dd431fb8428".to_owned(),
                workspace
            ),
        ]
    );
    let added = of_kind(&lines, "context_added");
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].payload["hook"], "session_start");
    assert_eq!(added[0].payload["extension"], "fiber.test/inbox");
    assert_eq!(added[0].payload["text"], "at compaction");
    // The next request is the new opening message, the context, the
    // turn's input, the note.
    let requests = session.requests();
    assert_eq!(requests.len(), 3);
    let next = &requests[2].conversation;
    assert_eq!(next.len(), 4);
    assert!(is_opening(&next[0]));
    assert_eq!(next[1], user("at compaction"));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — session_start context (item 3), then carried input in a new-message block (item 5).
    assert_eq!(next[2], user("The person's new message:\nhi"));
    assert_eq!(next[3], user("The note."));
}

#[test]
fn an_automatic_compaction_runs_session_start_with_reason_compaction() {
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_added("fiber.test/inbox", "at compaction"));
    let mut session = session(
        vec![
            called(TRIGGER - 1),
            Scripted::text("The note."),
            said("Done.", 50),
        ],
        settings(),
    );
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[OPENING, STEP, CALL_BODY, STEP, HANDED_CTX, REPLY, ENDED].concat(),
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
        of_kind(&lines, "compaction_started")[0].payload["trigger"],
        "auto"
    );
    assert_eq!(hooks.seen().len(), 2);
    assert_eq!(hooks.seen()[1].0, "Compaction");
    let requests = session.requests();
    assert_eq!(requests.len(), 3);
    let next = &requests[2].conversation;
    assert_eq!(next.len(), 4);
    assert!(is_opening(&next[0]));
    assert_eq!(next[1], user("at compaction"));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — session_start context (item 3), then carried input in a new-message block (item 5).
    assert_eq!(next[2], user("The person's new message:\nhi"));
    assert_eq!(next[3], user("The note."));
}

#[test]
fn a_tool_compaction_runs_session_start_with_reason_compaction() {
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_added("fiber.test/inbox", "at compaction"));
    let mut session = tool_session(
        vec![calling(&["wrapup"], 500), said("Done.", 50)],
        vec![wrapping("wrapup", "Tool note.")],
    );
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            &call_lines(1),
            &["compaction_completed", "opening_message", "context_added"],
            STEP,
            REPLY,
            ENDED,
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
    assert_eq!(hooks.seen().len(), 2);
    assert_eq!(hooks.seen()[1].0, "Compaction");
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    let next = &requests[1].conversation;
    assert_eq!(next.len(), 4);
    assert!(is_opening(&next[0]));
    assert_eq!(next[1], user("at compaction"));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — session_start context (item 3), then carried input in a new-message block (item 5).
    assert_eq!(next[2], user("The person's new message:\nhi"));
    assert_eq!(next[3], user("Tool note."));
}

#[test]
fn a_blocking_session_start_failure_at_a_person_compaction_fails_the_compaction_and_blocks() {
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_failed("fiber.test/guard", "boom"));
    // The context stays at the trigger past the failed compaction, so an
    // unblocked turn would compact again: one compaction names the block.
    let mut session = injected(
        vec![
            called(TRIGGER - 1),
            Scripted::text("The note."),
            called(TRIGGER - 1),
            said("Done.", 50),
        ],
        vec![compaction("c_h", None)],
        settings(),
    );
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    // The failed compaction sends from the same step; the blocked check at
    // the next step starts no second compaction.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING, STEP, CALL_BODY, STEP, FAILED_CTX, CALL_BODY, STEP, REPLY, ENDED,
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
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(
        serde_json::Value::Object(done[0].payload.clone()),
        json!({
            "outcome": "failed",
            "error": {
                "code": "hook_failed",
                "message": "The `session_start` hook of extension fiber.test/guard failed, so the compaction did not complete: boom",
            },
            "tokens_before": TRIGGER,
        })
    );
    // No opening message, no note, no second compaction: the session goes on
    // with the old conversation.
    assert_eq!(of_kind(&lines, "opening_message").len(), 1);
    assert_eq!(of_kind(&lines, "compaction_started").len(), 1);
    let requests = session.requests();
    assert_eq!(requests.len(), 4);
    let next = &requests[2].conversation;
    assert_eq!(next.len(), 4);
    assert!(is_opening(&next[0]));
    assert_eq!(next[1], user("hi"));
    assert!(matches!(next[2], Input::ToolCall { .. }));
    assert!(matches!(next[3], Input::ToolResult { .. }));
}

#[test]
fn a_blocking_session_start_failure_at_a_tool_compaction_keeps_the_results() {
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_failed("fiber.test/guard", "boom"));
    let mut session = tool_session(
        vec![calling(&["wrapup"], 500), said("Done.", 50)],
        vec![wrapping("wrapup", "Tool note.")],
    );
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            &call_lines(1),
            &["compaction_completed"],
            STEP,
            REPLY,
            ENDED,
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
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "hook_failed");
    assert_eq!(
        done[0].payload["error"]["message"],
        "The `session_start` hook of extension fiber.test/guard failed, \
         so the compaction did not complete: boom"
    );
    assert!(
        done[0].payload.get("note").is_none(),
        "no note: {:?}",
        done[0].payload
    );
    assert_eq!(of_kind(&lines, "opening_message").len(), 1);
    // The call results stay ordinary results in the old conversation.
    assert_eq!(of_kind(&lines, "tool_call_completed").len(), 1);
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    let next = &requests[1].conversation;
    assert_eq!(next.len(), 4);
    assert!(is_opening(&next[0]));
    assert_eq!(next[1], user("hi"));
    assert!(matches!(next[2], Input::ToolCall { .. }));
    assert!(matches!(next[3], Input::ToolResult { .. }));
}

#[test]
fn a_blocking_session_start_failure_at_an_overflow_compaction_fails_context_overflow() {
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_failed("fiber.test/guard", "boom"));
    let mut session = Session::with_tools(
        vec![called_both(100), overflowing(), Scripted::text("The note.")],
        None,
        both_tools(),
    )
    .compaction(settings())
    .retry(no_wait());
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Failed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            support::TWO_CALLS_REPLY,
            support::TWO_CALLS_RUNS,
            STEP,
            REJECTED,
            FAILED_CTX,
            ENDED,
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
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["outcome"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "hook_failed");
    let last = lines.last().unwrap();
    assert_eq!(last.kind(), EventKind::TurnCompleted);
    assert_eq!(last.payload["outcome"], "failed");
    assert_eq!(last.payload["error"]["code"], "context_overflow");
}

#[test]
fn a_non_blocking_session_start_failure_drops_its_context_with_a_notice() {
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_noticed("fiber.test/soft"));
    let mut session = injected(
        handed_after_a_call(),
        vec![compaction("c_h", None)],
        settings(),
    );
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    // The soft failure writes a notice, completes the compaction, and adds no hook context.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            OPENING,
            STEP,
            CALL_BODY,
            STEP,
            &[
                "compaction_started",
                "assistant_message_started",
                "assistant_message_delta",
                "assistant_message_delta",
                "text_completed",
                "usage_recorded",
                "assistant_message_completed",
                "notice",
                "compaction_completed",
                "opening_message",
            ],
            REPLY,
            ENDED,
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
    let done = of_kind(&lines, "compaction_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["outcome"], "completed");
    let notice = of_kind(&lines, "notice");
    assert_eq!(notice.len(), 1);
    assert_eq!(notice[0].payload["code"], "hook_failed");
    assert_eq!(notice[0].payload["extension"], "fiber.test/soft");
    // The compaction completes with no context from the hook.
    assert!(of_kind(&lines, "context_added").is_empty());
    let requests = session.requests();
    assert_eq!(requests.len(), 3);
    let next = &requests[2].conversation;
    assert_eq!(next.len(), 3);
    assert!(is_opening(&next[0]));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(next[1], user("The person's new message:\nhi"));
    assert_eq!(next[2], user("The note."));
}

#[test]
fn a_cancel_or_shutdown_inside_the_compaction_hook_cancels_the_compaction() {
    for shutdown in [false, true] {
        let hooks = StartHooks::new();
        hooks.answer(start_empty());
        hooks.answer(start_added("fiber.test/inbox", "late"));
        hooks.fire_inside_at(2);
        let mut session = injected(
            handed_after_a_call(),
            vec![compaction("c_h", None)],
            settings(),
        );
        hook(Arc::clone(&hooks), &mut session);
        if shutdown {
            hooks.shutdown_inside(Arc::clone(&session.cancel));
        } else {
            hooks.cancel_inside(Arc::clone(&session.cancel));
        }
        let (outcome, lines) = run(&mut session, "hi");
        assert_eq!(
            outcome,
            Some(TurnOutcome::Interrupted),
            "shutdown: {shutdown}"
        );
        let done = of_kind(&lines, "compaction_completed");
        assert_eq!(done.len(), 1, "shutdown: {shutdown}");
        assert_eq!(
            done[0].payload["outcome"], "cancelled",
            "shutdown: {shutdown}"
        );
        assert!(
            done[0].payload.get("note").is_none(),
            "shutdown: {shutdown}"
        );
        assert!(
            done[0].payload.get("error").is_none(),
            "shutdown: {shutdown}"
        );
        assert_eq!(
            of_kind(&lines, "opening_message").len(),
            1,
            "no compaction opening: {shutdown}"
        );
        assert!(
            of_kind(&lines, "context_added").is_empty(),
            "no context: {shutdown}"
        );
        drop(session.looped.take());
    }
}

#[test]
fn turn_start_does_not_run_at_a_compaction() {
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_added("fiber.test/inbox", "at compaction"));
    let mut session = injected(
        handed_after_a_call(),
        vec![compaction("c_h", None)],
        settings(),
    );
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, _) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(hooks.calls(), 2);
    assert_eq!(
        hooks.turn_calls(),
        1,
        "the turn's hook runs once; the compaction runs none"
    );
}

#[test]
fn a_failed_tool_compaction_with_questions_writes_the_taken_lines() {
    use contract::shapes::{Effect, Question};

    // A tool compaction whose call also asks: `after_calls` writes what the
    // step took once the compaction fails, and the turn ends on the
    // questions.
    let mut tool = TestTool::declaring(
        "wrapup",
        "",
        vec![Effect::Reads],
        Some(vec!["sub/notes.txt".into()]),
    );
    tool.output.content = Vec::new();
    tool.output.control = Some(Control {
        compact: Some("Tool note.".into()),
        questions: Some(vec![Question {
            header: "h".into(),
            question: "Go on?".into(),
            options: Vec::new(),
            multi_select: None,
        }]),
        skill: None,
        name: None,
    });
    let tool = Arc::new(tool);
    let mut session = tool_session(vec![calling(&["wrapup"], 500)], vec![tool.clone()]);
    // Below the workspace: the opening message never reads it, so the
    // call queues it for the step's end.
    std::fs::create_dir_all(session.workspace.join("sub")).unwrap();
    std::fs::write(session.workspace.join("sub/AGENTS.md"), "Sub rules.\n").unwrap();
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_failed("fiber.test/guard", "boom"));
    hook(Arc::clone(&hooks), &mut session);

    let (outcome, lines) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Completed));
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            OPENING,
            STEP,
            &call_lines(1),
            &["compaction_completed", "instruction_file"],
            ENDED,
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
    // The compaction failed, so the taken subdirectory line is written: a
    // compaction that ran would have dropped it with the old context.
    let taken = of_kind(&lines, "instruction_file");
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].payload["reason"], "subdirectory");
    let last = lines.last().unwrap();
    assert_eq!(last.payload["outcome"], "completed");
    assert_eq!(
        last.payload["questions"][0]["question"], "Go on?",
        "the turn ends on the questions: {:?}",
        last.payload
    );
    drop(tool);
}

#[test]
fn a_sixth_tool_compaction_in_a_row_fails_the_turn() {
    let mut script: Vec<Scripted> = (0..7).map(|_| calling(&["wrapup"], 500)).collect();
    script.push(said("Done.", 50));
    let mut session = tool_session(script, vec![wrapping("wrapup", "Tool note.")]);

    let (_, lines) = run(&mut session, "hi");

    assert_eq!(of_kind(&lines, "compaction_completed").len(), 5);
    let last = lines.last().unwrap();
    assert_eq!(last.payload["outcome"], "failed", "{:?}", last.payload);
    assert_eq!(last.payload["error"]["code"], "compacted_too_often");
    assert_eq!(session.requests().len(), 6);

    // The next turn counts from none and does not run the refused one.
    let (outcome, lines) = run(&mut session, "again");

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(of_kind(&lines, "compaction_completed").len(), 1);
}

#[test]
fn a_step_without_a_tool_compaction_resets_the_count() {
    let mut script: Vec<Scripted> = (0..5).map(|_| calling(&["wrapup"], 500)).collect();
    script.push(calling(&["look"], 500));
    script.extend((0..5).map(|_| calling(&["wrapup"], 500)));
    script.push(said("Done.", 50));
    let tools = vec![
        wrapping("wrapup", "Tool note."),
        Arc::new(TestTool::reads("look", "Seen.")),
    ];
    let mut session = tool_session(script, tools);

    let (outcome, lines) = run(&mut session, "hi");

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert_eq!(of_kind(&lines, "compaction_completed").len(), 10);
}

#[test]
fn a_resume_after_the_refusal_does_not_run_the_refused_compaction() {
    let mut script: Vec<Scripted> = (0..6).map(|_| calling(&["wrapup"], 500)).collect();
    script.push(said("Done.", 50));
    let mut session = tool_session(script, vec![wrapping("wrapup", "Tool note.")]);
    let (outcome, _) = run(&mut session, "hi");
    assert_eq!(outcome, Some(TurnOutcome::Failed));

    session.resume(vec![wrapping("wrapup", "Tool note.")]);
    let (outcome, lines) = run(&mut session, "again");

    assert_eq!(outcome, Some(TurnOutcome::Completed));
    assert!(of_kind(&lines, "compaction_completed").is_empty());
}
