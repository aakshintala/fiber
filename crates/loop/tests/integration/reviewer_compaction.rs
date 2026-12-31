//! The compaction selection (`docs/permissions.md`, "At a compaction"): at each
//! completed compaction the reviewer is asked which of the person's messages
//! still bind, and its input restarts from those messages, word for word.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use crate::support;

use std::sync::{Arc, mpsc};
use std::thread;

use contract::events::{CacheLifetime, Control, EventKind, TurnOutcome};
use contract::provider::{Cost, Input, ModelRequest, Provider};
use contract::shapes::Failure;
use contract::tool::Tool;
use contract::{Envelope, ErrorCode, ThinkingLevel};
use fakes::Deadline;
use fakes::{Scripted, ScriptedProvider};
use r#loop::{BlockLimits, Loop, Model, Permissions, PromptInputs, Reviewer};
use serde_json::json;

use support::{
    DEADLINE, MODEL, REVIEWER_MODEL, Session, TestTool, calls_reply, compaction, delivery, of_kind,
    paris, shell,
};

/// The session script every selection flow shares: a reviewed call, a
/// said message, the compaction's note request, then a reviewed call.
fn script() -> Vec<Scripted> {
    vec![
        calls_reply("", &[("shell", paris())]),
        Scripted::text("Done."),
        Scripted::text("Hi there."),
        Scripted::text("The note."),
        calls_reply("", &[("shell", paris())]),
        Scripted::text("Done."),
    ]
}

/// One prompt turn, asserting it completes.
fn prompt_turn(session: &mut Session, text: &str) -> Vec<Envelope> {
    session.inbox.send(delivery(text)).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    session.lines()
}

/// One person compaction turn, asserting it completes.
fn compaction_turn(session: &mut Session, id: &str) -> Vec<Envelope> {
    session.inbox.send(compaction(id, None)).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    session.lines()
}

/// The shared flow: a reviewed call, "say hi", a person compaction, then a
/// reviewed call.
fn run_flow(session: &mut Session) -> Vec<Envelope> {
    let mut lines = Vec::new();
    lines.extend(prompt_turn(session, "never push to main"));
    lines.extend(prompt_turn(session, "say hi"));
    lines.extend(compaction_turn(session, "c_h"));
    lines.extend(prompt_turn(session, "now run it"));
    lines
}

/// The `seq` of the `turn_started` line holding the person's `text`.
fn turn_started_seq(lines: &[Envelope], text: &str) -> u64 {
    lines
        .iter()
        .find(|line| {
            line.kind() == EventKind::TurnStarted
                && line.payload["input"].as_array().is_some_and(|input| {
                    input.iter().any(|item| {
                        item["content"]
                            .as_array()
                            .is_some_and(|content| content.iter().any(|part| part["text"] == text))
                    })
                })
        })
        .unwrap()
        .seq
        .unwrap()
        .0
}

/// Every `reviewer_kept` line, in order.
fn kept_lines(lines: &[Envelope]) -> Vec<&Envelope> {
    lines
        .iter()
        .filter(|line| line.kind() == EventKind::ReviewerKept)
        .collect()
}

/// The notice with `code`, if any.
fn notice<'a>(lines: &'a [Envelope], code: &str) -> Option<&'a Envelope> {
    lines
        .iter()
        .find(|line| line.kind() == EventKind::Notice && line.payload["code"] == code)
}

/// A reviewer request's conversation texts. Every reviewer item is a user
/// item.
fn texts(request: &ModelRequest) -> Vec<&str> {
    request
        .conversation
        .iter()
        .map(|input| match input {
            Input::User { text, .. } => text.as_str(),
            Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. } => {
                panic!("not a user item: {input:?}")
            }
        })
        .collect()
}

/// The first agent request whose conversation holds the compaction's note
/// `note`: the first request after the compaction.
fn noted_request(session: &Session, note: &str) -> ModelRequest {
    session
        .requests()
        .into_iter()
        .find(|request| user_texts(request).contains(&note))
        .expect("a request after the compaction")
}

/// A request's user item texts, in order.
fn user_texts(request: &ModelRequest) -> Vec<&str> {
    request
        .conversation
        .iter()
        .filter_map(|input| match input {
            Input::User { text, .. } => Some(text.as_str()),
            Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .collect()
}

fn failed(message: &str) -> Scripted {
    Scripted::failed(Failure {
        code: ErrorCode::RateLimited,
        message: message.into(),
        retry_after_ms: None,
        provider: None,
    })
}

/// A normal reviewed tool, without the support fake's optional note carrier.
struct ReviewedCheck(Arc<TestTool>);

impl Tool for ReviewedCheck {
    fn definition(&self) -> contract::provider::ToolDefinition {
        self.0.definition()
    }
    fn effects(
        &self,
        arguments: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<contract::tool::Effects, contract::tool::EffectsError> {
        self.0.effects(arguments)
    }
    fn run(
        &self,
        arguments: &serde_json::Map<String, serde_json::Value>,
        cancel: &dyn contract::tool::Cancel,
        emit: &dyn contract::emit::Emit,
    ) -> contract::tool::Output {
        self.0.run(arguments, cancel, emit)
    }
}

#[test]
fn oversized_reviews_resume_safely_and_work_again_after_compaction() {
    // A large uncuttable call must not execute, even after a restart; a
    // compaction must let the job continue rather than leave it stuck.
    for cutting in [false, true] {
        for compact_available in [false, true] {
            let tool = shell(None, None);
            let mut tools = vec![Arc::new(ReviewedCheck(tool.clone())) as Arc<dyn Tool>];
            if compact_available {
                tools.push(Arc::new(TestTool::declaring(
                    "compact",
                    "not run",
                    Vec::new(),
                    None,
                )));
            }
            let mut session = Session::with_tools(
                vec![
                    calls_reply("", &[("shell", json!({"city":"source\n".repeat(30_000)}))]),
                    Scripted::text("Refused."),
                    calls_reply("", &[("shell", paris())]),
                    Scripted::text("Still refused."),
                    Scripted::text("The note."),
                    calls_reply("", &[("shell", paris())]),
                    Scripted::text("Done."),
                ],
                None,
                tools.clone(),
            );
            let reviewer = Arc::new(ScriptedProvider::new(vec![
                Scripted::text("1"),
                Scripted::text("check"),
                Scripted::text("safe\nallow"),
            ]));
            let attach = |session: &mut Session| {
                session.looped = Some(session.looped.take().unwrap().answerable(false).reviewer(
                    Ok(Reviewer {
                        provider: reviewer.clone(),
                        model: Model {
                            reference: REVIEWER_MODEL.into(),
                            cost: None,
                            subscription: false,
                        },
                        cache_lifetime: CacheLifetime::OneHour,
                        reviewer_history_cutting: cutting,
                        context_window: 32_768,
                        thinking_levels: Vec::new(),
                    }),
                    BlockLimits::default(),
                ));
            };
            attach(&mut session);
            let lines = prompt_turn(&mut session, "run the check");
            assert!(tool.ran().is_empty());
            assert!(reviewer.requests().is_empty());
            let failed = of_kind(&lines, "tool_call_completed")
                .into_iter()
                .map(|line| serde_json::to_string(&line.payload).unwrap())
                .find(|payload| payload.contains("context_overflow"))
                .unwrap();
            assert!(failed.contains("Nobody judged the call"));
            assert_eq!(failed.contains("Call compact, then try"), compact_available);
            session.resume(tools);
            attach(&mut session);
            prompt_turn(&mut session, "try again");
            assert!(tool.ran().is_empty());
            assert!(reviewer.requests().is_empty());
            compaction_turn(&mut session, "c_recover");
            prompt_turn(&mut session, "run after compaction");
            assert_eq!(tool.ran().len(), 1);
            let requests = reviewer.requests();
            assert_eq!(requests.len(), 3);
            assert!(requests[1..].iter().all(|request| {
                !request.conversation.iter().any(|input| {
                matches!(input, Input::User {text,..} if text.contains(&"source\n".repeat(30_000)))
            })
            }));
            assert_eq!(requests[2].max_output_tokens, Some(4_096));
        }
    }
}

#[test]
fn the_reviewer_keeps_the_selected_messages_then_what_follows() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(script(), None, vec![tool as Arc<dyn Tool>]);
    let reviewer = session.reviewer_thinking(
        vec![
            Scripted::text("allow"),
            Scripted::text("1"),
            Scripted::text("allow"),
        ],
        vec![ThinkingLevel::Minimal],
    );
    let lines = run_flow(&mut session);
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
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "reviewer_kept",
            ][..],
            support::ENDED,
            &["turn_started"][..],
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

    let seq = turn_started_seq(&lines, "never push to main");
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].payload["kept"], json!([{"seq": seq, "item": 0}]));
    assert!(kept[0].payload.get("failed").is_none());

    let requests = reviewer.requests();
    assert_eq!(requests.len(), 3);
    for (n, request) in requests.iter().enumerate() {
        assert_eq!(
            request.thinking,
            Some(ThinkingLevel::Minimal),
            "request {n}"
        );
    }
    let after = &requests[2];
    let after_texts = texts(after);
    assert_eq!(after_texts.len(), 5);
    assert_eq!(after_texts[0], "The person: never push to main");
    assert_eq!(after_texts[1], "The person: now run it");
    assert!(after_texts[2].starts_with("Tool call: "));
    assert!(after_texts[3].starts_with("Call under review: the last tool call above, shell."));
    assert!(after_texts[4].starts_with("## first-pass\n"));
    // The input's prefix changed, so the first review after the compaction
    // sends `previous_end: None`.
    assert_eq!(after.previous_end, None);
    // Neither the dropped message nor the dropped call is sent: the one
    // tool call is the one under review.
    assert!(!after_texts.iter().any(|text| text.contains("say hi")));
    assert_eq!(
        after_texts
            .iter()
            .filter(|text| text.starts_with("Tool call: "))
            .count(),
        1
    );

    // The agent's first request after the compaction holds the kept message
    // in its earlier-message block, between the opening and the note, and
    // not the dropped one.
    let first = noted_request(&session, "The note.");
    let agent = user_texts(&first);
    assert!(agent[0].starts_with("This message is from Fiber"));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — earlier blocks (item 4: "oldest first, each in its own labelled block"), the note (item 6: "The compaction note"); what follows is ordinary context ("Everything after that boundary in the log follows as usual.").
    assert_eq!(
        agent[1..],
        [
            "The person's earlier message:\nThe person: never push to main",
            "The note.",
            "now run it"
        ]
    );
}

#[test]
fn selection_prose_never_reaches_a_later_prompt() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(script(), None, vec![tool as Arc<dyn Tool>]);
    let reviewer = session.reviewer(vec![
        Scripted::text("allow"),
        Scripted::text("1\nThe person said ZQX-PROSE, which binds."),
        Scripted::text("allow"),
    ]);
    let lines = run_flow(&mut session);
    // The flow still records a selection despite the prose reply.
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
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "reviewer_kept",
            ][..],
            support::ENDED,
            &["turn_started"][..],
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
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    assert_eq!(kept_lines(&lines).len(), 1);
    for request in reviewer.requests() {
        assert!(!request.system_prompt.contains("ZQX-PROSE"));
        for input in request.conversation.iter() {
            assert!(!format!("{input:?}").contains("ZQX-PROSE"));
        }
    }
}

#[test]
fn a_resume_rebuilds_the_reviewers_input_from_the_selection() {
    // Run A goes straight through the shared flow.
    let tool = shell(None, None);
    let mut session_a = Session::with_tools(script(), None, vec![tool as Arc<dyn Tool>]);
    let reviewer_a = session_a.reviewer(vec![
        Scripted::text("allow"),
        Scripted::text("1"),
        Scripted::text("allow"),
    ]);
    run_flow(&mut session_a);

    // Run B stops after the compaction turn, drops the loop, resumes from the
    // log with a reviewer answering what is left, then runs the last turn.
    let tool = shell(None, None);
    let mut session_b = Session::with_tools(script(), None, vec![tool as Arc<dyn Tool>]);
    session_b.reviewer(vec![Scripted::text("allow"), Scripted::text("1")]);
    prompt_turn(&mut session_b, "never push to main");
    prompt_turn(&mut session_b, "say hi");
    compaction_turn(&mut session_b, "c_h");
    drop(session_b.looped.take());
    let resumed = r#loop::resumed(&session_b.dir).unwrap();
    let (tx, rx) = mpsc::channel();
    let home = session_b.dir.parent().unwrap().to_path_buf();
    let session_log = session_b.dir.join("events.jsonl").display().to_string();
    let uncoerced = Arc::clone(&session_b.clock);
    let clock: Arc<dyn contract::clock::Clock> = uncoerced;
    let mut prompt = PromptInputs::new(
        home,
        "/bin/sh".into(),
        session_log,
        clock,
        fakes::CONTEXT_WINDOW,
    );
    prompt.credential = Some("work".into());
    let rules: Arc<dyn contract::rules::Rules> = session_b.rules.clone();
    let tool = shell(None, None);
    let reviewer_b = Arc::new(ScriptedProvider::new(vec![Scripted::text("allow")]));
    let mut looped = Loop::resume(
        r#loop::Session {
            log: Arc::clone(&session_b.log),
            provider: Arc::clone(&session_b.provider) as Arc<dyn Provider>,
            model: Model {
                reference: MODEL.into(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: rx,
            tools: vec![("builtin".into(), tool as Arc<dyn Tool>)],
            permissions: Permissions {
                workspace: session_b.workspace.display().to_string(),
                credentials: session_b.credentials.clone(),
                credential_files: Vec::new(),
                rules,
            },
        },
        resumed,
    )
    .unwrap()
    .reviewer(
        Ok(Reviewer {
            provider: reviewer_b.clone(),
            model: Model {
                reference: REVIEWER_MODEL.into(),
                cost: None,
                subscription: false,
            },
            cache_lifetime: CacheLifetime::OneHour,
            reviewer_history_cutting: true,
            context_window: fakes::CONTEXT_WINDOW,
            thinking_levels: Vec::new(),
        }),
        BlockLimits::default(),
    );
    tx.send(delivery("now run it")).unwrap();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let outcome = looped.turn().unwrap();
        done.send(outcome).unwrap();
    });
    assert_eq!(
        Deadline::after(DEADLINE)
            .recv(&finished)
            .expect("the turn ended in time"),
        Some(TurnOutcome::Completed)
    );

    let request_a = &reviewer_a.requests()[2];
    let request_b = &reviewer_b.requests()[0];
    // The two sessions live in different temporary workspaces, so the
    // effects item's workspace root and session folder are normalized before
    // comparing.
    let normalized = |conversation: &[Input], workspace: &str, dir: &std::path::Path| {
        conversation
            .iter()
            .map(|input| match input {
                Input::User { text, .. } => text
                    .replace(workspace, "<workspace>")
                    .replace(&dir.display().to_string(), "<session>"),
                Input::Assistant { .. }
                | Input::Reasoning { .. }
                | Input::ToolCall { .. }
                | Input::ToolResult { .. }
                | Input::ToolSearchResult { .. } => {
                    panic!("not a user item: {input:?}")
                }
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        normalized(
            &request_a.conversation,
            &session_a.workspace.display().to_string(),
            &session_a.dir
        ),
        normalized(
            &request_b.conversation,
            &session_b.workspace.display().to_string(),
            &session_b.dir
        )
    );
    assert_eq!(request_a.system_prompt, request_b.system_prompt);
    assert_eq!(request_a.previous_end, request_b.previous_end);
}

#[test]
fn a_failed_selection_keeps_every_earlier_person_message() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(script(), None, vec![tool as Arc<dyn Tool>]);
    let reviewer = session.reviewer(vec![
        Scripted::text("allow"),
        failed("rate limited"),
        Scripted::text("allow"),
    ]);
    let lines = run_flow(&mut session);
    // The failed selection writes usage, a fallback line and a notice.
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
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "reviewer_kept",
                "notice",
            ][..],
            support::ENDED,
            &["turn_started"][..],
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
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );

    let first = turn_started_seq(&lines, "never push to main");
    let second = turn_started_seq(&lines, "say hi");
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(
        kept[0].payload["kept"],
        json!([{"seq": first, "item": 0}, {"seq": second, "item": 0}])
    );
    assert_eq!(kept[0].payload["failed"], true);
    let notice = notice(&lines, "reviewer_selection_failed").unwrap();
    assert!(
        notice.payload["message"]
            .as_str()
            .unwrap()
            .contains("rate limited")
    );

    // The failed selection sends no re-ask: one review, one selection,
    // then the next turn's review.
    assert_eq!(reviewer.requests().len(), 3);
    let requests = reviewer.requests();
    let after_texts = texts(&requests[2]);
    assert_eq!(after_texts.len(), 7);
    assert_eq!(after_texts[0], "The person: never push to main");
    assert_eq!(after_texts[1], "The agent: Done.");
    assert_eq!(after_texts[2], "The person: say hi");
    assert_eq!(after_texts[3], "The person: now run it");
    assert!(after_texts[4].starts_with("Tool call: "));
    assert_eq!(
        after_texts
            .iter()
            .filter(|text| text.starts_with("Tool call: "))
            .count(),
        1
    );
}

#[test]
fn an_unreadable_selection_is_asked_once_more() {
    // "keep all" then "1": two selection requests, and the line keeps
    // message 1.
    let tool = shell(None, None);
    let mut session = Session::with_tools(script(), None, vec![tool as Arc<dyn Tool>]);
    let reviewer = session.reviewer(vec![
        Scripted::text("allow"),
        Scripted::text("keep all"),
        Scripted::text("1"),
        Scripted::text("allow"),
    ]);
    let lines = run_flow(&mut session);
    // The unreadable reply costs a second selection request before a line is kept.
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
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "usage_recorded",
                "reviewer_kept",
            ][..],
            support::ENDED,
            &["turn_started"][..],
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
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 4);
    let second = texts(&requests[2]);
    let note = second[second.len() - 1];
    // The re-ask note is the prompt file's fixed section, not Rust text.
    assert!(note.starts_with("## compaction-reask\n"));
    assert!(note.contains("Your reply could not be read: "));
    assert!(!format!("{:?}", requests[2]).contains("keep all"));
    let seq = turn_started_seq(&lines, "never push to main");
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].payload["kept"], json!([{"seq": seq, "item": 0}]));
    assert!(kept[0].payload.get("failed").is_none());

    // "keep all" twice: two requests, then the fallback.
    let tool = shell(None, None);
    let mut session = Session::with_tools(script(), None, vec![tool as Arc<dyn Tool>]);
    let reviewer = session.reviewer(vec![
        Scripted::text("allow"),
        Scripted::text("keep all"),
        Scripted::text("keep all"),
        Scripted::text("allow"),
    ]);
    let lines = run_flow(&mut session);
    // Two unreadable replies produce a fallback line and a notice.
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
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "usage_recorded",
                "reviewer_kept",
                "notice",
            ][..],
            support::ENDED,
            &["turn_started"][..],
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
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    assert_eq!(reviewer.requests().len(), 4);
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].payload["failed"], true);
    assert!(notice(&lines, "reviewer_selection_failed").is_some());
}

#[test]
fn none_keeps_nothing_and_a_second_compaction_with_no_person_message_asks_nothing() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
            Scripted::text("Hi there."),
            Scripted::text("The first note."),
            Scripted::text("The second note."),
        ],
        None,
        vec![tool as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![Scripted::text("allow"), Scripted::text("none")]);
    prompt_turn(&mut session, "never push to main");
    prompt_turn(&mut session, "say hi");
    let mut lines = compaction_turn(&mut session, "c_first");
    lines.extend(compaction_turn(&mut session, "c_second"));
    // The first compaction selects no messages; the second makes no reviewer request.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "reviewer_kept",
            ][..],
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &["compaction_completed", "opening_message", "reviewer_kept"][..],
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 2);
    for line in &kept {
        assert_eq!(line.payload["kept"], json!([]));
        assert!(line.payload.get("failed").is_none());
    }
    // The second compaction holds no person message, so it asks nothing.
    assert_eq!(reviewer.requests().len(), 2);
}

#[test]
fn without_a_reviewer_a_compaction_writes_no_selection() {
    let mut session = Session::with_tools(
        vec![
            Scripted::text("Hi."),
            Scripted::text("The note."),
            Scripted::text("Later."),
        ],
        None,
        Vec::new(),
    );
    let reviewer = session.reviewer(vec![Scripted::text("1")]);
    session = session.reviewer_enabled(false);
    prompt_turn(&mut session, "hello");
    let mut lines = compaction_turn(&mut session, "c_h");
    assert!(kept_lines(&lines).is_empty());
    assert!(notice(&lines, "reviewer_selection_failed").is_none());
    lines.extend(prompt_turn(&mut session, "after"));
    // Nothing earlier is carried without a selection: the first request
    // after the compaction holds the opening, the note and this turn's input.
    let first = noted_request(&session, "The note.");
    let agent = user_texts(&first);
    assert!(agent[0].starts_with("This message is from Fiber"));
    assert_eq!(agent[1..], ["The note.", "after"]);
    // No selection is written without a reviewer; the prompt turn still runs.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &["compaction_completed", "opening_message"][..],
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(kept_lines(&lines).is_empty());
    assert!(
        reviewer.requests().is_empty(),
        "reviewer-off skips compaction selection"
    );
}

#[test]
fn the_oldest_kept_messages_drop_past_the_reviewers_window() {
    // "The person: never push to main" is 31 bytes, 8 tokens, and "The
    // person: say hi" is 19 bytes, 5 tokens, answered by "The agent: Noted
    // one." at 21 bytes, 6 tokens: the reply counts against the message
    // it answers. A window of 11 fits only the newest with its reply.
    let window = "The person: say hi".len().div_ceil(4) as u64
        + "The agent: Noted one.".len().div_ceil(4) as u64;
    assert_eq!(window, 11);

    // A selection of both keeps only the second, with no notice.
    let mut session = Session::with_tools(
        vec![
            Scripted::text("Noted one."),
            Scripted::text("Noted two."),
            Scripted::text("The note."),
        ],
        None,
        Vec::new(),
    );
    let reviewer = session.reviewer_windowed(vec![Scripted::text("1, 2")], window);
    let mut lines = prompt_turn(&mut session, "never push to main");
    lines.extend(prompt_turn(&mut session, "say hi"));
    lines.extend(compaction_turn(&mut session, "c_h"));
    // The window allows only the newest message to be kept at compaction.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "reviewer_kept",
            ][..],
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
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(
        kept[0].payload["kept"],
        json!([{"seq": turn_started_seq(&lines, "say hi"), "item": 0}])
    );
    assert!(kept[0].payload.get("failed").is_none());
    assert!(notice(&lines, "reviewer_selection_failed").is_none());
    assert_eq!(reviewer.requests().len(), 1);

    // A failed selection keeps only the second too, and the notice says
    // the oldest message was dropped to fit the window.
    let mut session = Session::with_tools(
        vec![
            Scripted::text("Noted one."),
            Scripted::text("Noted two."),
            Scripted::text("The note."),
        ],
        None,
        Vec::new(),
    );
    let reviewer = session.reviewer_windowed(vec![failed("rate limited")], window);
    let mut lines = prompt_turn(&mut session, "never push to main");
    lines.extend(prompt_turn(&mut session, "say hi"));
    lines.extend(compaction_turn(&mut session, "c_h"));
    // The fallback keeps only what fits the window and records a notice.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "reviewer_kept",
                "notice",
            ][..],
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
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(
        kept[0].payload["kept"],
        json!([{"seq": turn_started_seq(&lines, "say hi"), "item": 0}])
    );
    assert_eq!(kept[0].payload["failed"], true);
    let message = notice(&lines, "reviewer_selection_failed").unwrap().payload["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("oldest"), "{message}");
    assert!(message.contains("context window"), "{message}");
    assert!(!message.contains("every one"), "{message}");
    assert_eq!(reviewer.requests().len(), 1);
}

#[test]
fn a_reply_counts_against_the_message_it_answers_window_share() {
    // "The person: never push to main" is 8 tokens and "The person: say
    // hi" is 5; the reply "The agent: Noted one." is 6. A window of 13
    // fits both messages without the reply, but with it the oldest drops.
    let window = 13;
    let replies = vec![
        Scripted::text("Noted one."),
        Scripted::text("Noted two."),
        Scripted::text("The note."),
    ];
    let mut session = Session::with_tools(replies, None, Vec::new());
    let reviewer = session.reviewer_windowed(vec![Scripted::text("1, 2")], window);
    let mut lines = prompt_turn(&mut session, "never push to main");
    lines.extend(prompt_turn(&mut session, "say hi"));
    lines.extend(compaction_turn(&mut session, "c_h"));
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(
        kept[0].payload["kept"],
        json!([{"seq": turn_started_seq(&lines, "say hi"), "item": 0}])
    );
    assert!(kept[0].payload.get("failed").is_none());
    assert_eq!(reviewer.requests().len(), 1);
    // The selection saw the reply above the listing: it is what made the
    // oldest message exceed the window.
    let selected = reviewer.requests();
    let seen = texts(&selected[0]);
    assert!(seen.contains(&"The agent: Noted one."));
    assert_eq!(
        seen.iter()
            .position(|text| text == &"The agent: Noted one.")
            .unwrap()
            + 1,
        seen.iter()
            .position(|text| text == &"The person: say hi")
            .unwrap(),
        "the reply sits directly before its message: {seen:?}"
    );

    // The same flow with empty agent text keeps both: no reply, no share.
    let mut session = Session::with_tools(
        vec![
            Scripted::text(""),
            Scripted::text(""),
            Scripted::text("The note."),
        ],
        None,
        Vec::new(),
    );
    let reviewer = session.reviewer_windowed(vec![Scripted::text("1, 2")], window);
    let mut lines = prompt_turn(&mut session, "never push to main");
    lines.extend(prompt_turn(&mut session, "say hi"));
    lines.extend(compaction_turn(&mut session, "c_h"));
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(
        kept[0].payload["kept"],
        json!([
            {"seq": turn_started_seq(&lines, "never push to main"), "item": 0},
            {"seq": turn_started_seq(&lines, "say hi"), "item": 0}
        ])
    );
    assert!(kept[0].payload.get("failed").is_none());
    assert_eq!(reviewer.requests().len(), 1);
    assert!(
        !texts(&reviewer.requests()[0])
            .iter()
            .any(|text| text.starts_with("The agent:")),
        "no reply reaches the selection"
    );
}

#[test]
fn the_reviewer_sees_the_reply_a_person_message_answers() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            Scripted::text("Delete the 3 stale branches?"),
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![Scripted::text("allow")]);
    prompt_turn(&mut session, "go");
    prompt_turn(&mut session, "yes");
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 1);
    let seen = texts(&requests[0]);
    // The reply the person's "yes" answers reaches the reviewer marked
    // as the agent's, directly before the message.
    assert_eq!(seen.len(), 6);
    assert_eq!(seen[0], "The person: go");
    assert_eq!(seen[1], "The agent: Delete the 3 stale branches?");
    assert_eq!(seen[2], "The person: yes");
    assert!(seen[3].starts_with("Tool call: "));
    assert!(seen[4].starts_with("Call under review: the last tool call above, shell."));
    assert!(seen[5].starts_with("## first-pass\n"));
    let at = seen
        .iter()
        .position(|text| text == &"The person: yes")
        .unwrap();
    assert_eq!(seen[at - 1], "The agent: Delete the 3 stale branches?");
}

#[test]
fn a_tool_call_between_the_text_and_the_message_hides_the_reply() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            calls_reply("The plan is ready.", &[("shell", paris())]),
            Scripted::text(""),
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![Scripted::text("allow"), Scripted::text("allow")]);
    prompt_turn(&mut session, "go");
    prompt_turn(&mut session, "yes");
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    // The call between the agent's text and "yes" breaks the link: the
    // second review holds the message with no agent reply before it.
    let seen = texts(&requests[1]);
    assert!(seen.contains(&"The person: yes"));
    assert!(
        !seen.iter().any(|text| text.starts_with("The agent:")),
        "no reply survives the tool call: {seen:?}"
    );
}

#[test]
fn a_compaction_keeps_two_reply_pairs_and_drops_the_calls() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(
        vec![
            Scripted::text("Which color?"),
            Scripted::text("Which number?"),
            Scripted::text("Noted."),
            Scripted::text("The note."),
            calls_reply("", &[("shell", paris())]),
            Scripted::text("Done."),
        ],
        None,
        vec![tool as Arc<dyn Tool>],
    );
    let reviewer = session.reviewer(vec![Scripted::text("2, 3"), Scripted::text("allow")]);
    let mut lines = prompt_turn(&mut session, "go");
    lines.extend(prompt_turn(&mut session, "Blue"));
    lines.extend(prompt_turn(&mut session, "Seven"));
    lines.extend(compaction_turn(&mut session, "c_h"));
    lines.extend(prompt_turn(&mut session, "now run it"));
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    // `docs/permissions.md`, "At a compaction": "The reviewer answers with a selection of messages" — the selection keeps the two answers.
    assert_eq!(
        kept[0].payload["kept"],
        json!([
            {"seq": turn_started_seq(&lines, "Blue"), "item": 0},
            {"seq": turn_started_seq(&lines, "Seven"), "item": 0}
        ])
    );
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 2);
    // The selection keeps two distinct reply/message pairs, and no
    // pre-compaction call.
    let selecting = texts(&requests[0]);
    let at = selecting
        .iter()
        .position(|text| text == &"The person: Blue")
        .unwrap();
    // `docs/compaction.md`, "What the model sees after a compaction", item 4: "puts the reply it answered before it".
    assert_eq!(selecting[at - 1], "The agent: Which color?");
    let at = selecting
        .iter()
        .position(|text| text == &"The person: Seven")
        .unwrap();
    // `docs/compaction.md`, "What the model sees after a compaction", item 4: "puts the reply it answered before it".
    assert_eq!(selecting[at - 1], "The agent: Which number?");
    assert!(selecting.contains(&"The person: go"));
    assert!(
        !selecting.iter().any(|text| text.starts_with("Tool call: ")),
        "no pre-compaction call reaches the selection: {selecting:?}"
    );
    // The post-compaction review keeps those pairs and the new call, but not
    // the dropped message.
    let after = texts(&requests[1]);
    let at = after
        .iter()
        .position(|text| text == &"The person: Blue")
        .unwrap();
    // `docs/compaction.md`, "What the model sees after a compaction", item 4: "puts the reply it answered before it".
    assert_eq!(after[at - 1], "The agent: Which color?");
    let at = after
        .iter()
        .position(|text| text == &"The person: Seven")
        .unwrap();
    // `docs/compaction.md`, "What the model sees after a compaction", item 4: "puts the reply it answered before it".
    assert_eq!(after[at - 1], "The agent: Which number?");
    assert!(!after.contains(&"The person: go"));
    assert!(after.contains(&"The person: now run it"));
    assert_eq!(
        after
            .iter()
            .filter(|text| text.starts_with("Tool call: "))
            .count(),
        1
    );

    // Kept messages carry their reviewer-rendered replies in separate,
    // labelled blocks. Ordinary turn input stays unframed.
    let first = noted_request(&session, "The note.");
    let agent = user_texts(&first);
    // `docs/compaction.md`, "What the model sees after a compaction", item 2: "A new opening message".
    assert!(agent[0].starts_with("This message is from Fiber"));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — earlier blocks (item 4: "oldest first, each in its own labelled block"), the note (item 6: "The compaction note"); what follows is ordinary context ("Everything after that boundary in the log follows as usual.").
    assert_eq!(
        agent[1..],
        [
            "The person's earlier message:\nThe agent: Which color?\nThe person: Blue",
            "The person's earlier message:\nThe agent: Which number?\nThe person: Seven",
            "The note.",
            "now run it"
        ]
    );
}

#[test]
fn the_selection_is_not_asked_past_the_spending_budget() {
    let tool = shell(None, None);
    let mut compactor = TestTool::reads("compactor", "Noted.");
    compactor.output.control = Some(Control {
        compact: Some("note".into()),
        ..Default::default()
    });
    // One priced reviewer call costs (10 + 3) / 1e6: the review of the
    // shell call spends past the tiny budget, so the compaction it triggers
    // falls back without a selection request.
    let mut session = Session::with_tools(
        vec![calls_reply(
            "",
            &[("shell", paris()), ("compactor", paris())],
        )],
        None,
        vec![tool as Arc<dyn Tool>, Arc::new(compactor) as Arc<dyn Tool>],
    )
    .budget(Some(0.00001));
    let reviewer = session.reviewer_priced(
        vec![Scripted::text("allow")],
        BlockLimits::default(),
        Some(Cost {
            input: 1.0,
            output: 1.0,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new(),
        }),
    );
    session.inbox.send(delivery("go")).unwrap();
    session.turn();
    let lines = session.lines();
    // The tool-triggered compaction falls back when the spending budget is exhausted.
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
                "usage_recorded",
                "permission_resolved",
            ][..],
            &[
                "tool_call_started",
                "tool_call_started",
                "tool_call_completed",
                "tool_call_completed",
                "compaction_completed",
                "opening_message",
                "reviewer_kept",
                "notice",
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
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    assert_eq!(reviewer.requests().len(), 1);
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].payload["failed"], true);
    assert!(notice(&lines, "reviewer_selection_failed").is_some());
}

/// The compaction selection's usage names its purpose and no call: it
/// reviewed no tool call, so `action_id` is absent.
#[test]
fn the_compaction_selection_marks_its_usage_with_no_call() {
    let tool = shell(None, None);
    let mut session = Session::with_tools(script(), None, vec![tool as Arc<dyn Tool>]);
    let _reviewer = session.reviewer(vec![
        Scripted::text("allow"),
        Scripted::text("1"),
        Scripted::text("allow"),
    ]);
    let lines = run_flow(&mut session);
    // The flow covers a reviewed call, text, compaction selection and another reviewed call.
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
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            support::REPLY,
            support::ENDED,
            &["turn_started"][..],
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "usage_recorded",
                "reviewer_kept",
            ][..],
            support::ENDED,
            &["turn_started"][..],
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
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    let turn = kept[0].turn_id.clone();
    // The selection runs in the compaction's turn, beside the note request:
    // only the reviewer's model picks it out.
    let selection: Vec<_> = lines
        .iter()
        .filter(|line| {
            line.kind() == EventKind::UsageRecorded
                && line.turn_id == turn
                && line.payload["model"] == REVIEWER_MODEL
        })
        .collect();
    assert_eq!(selection.len(), 1);
    assert_eq!(selection[0].action_id, None);
    assert_eq!(
        selection[0].payload["reviewer"],
        json!({"purpose": "compaction"})
    );
    // Every reviewer stage names the call it reviewed, and no other line
    // carries a reviewer.
    let calls: Vec<String> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::PermissionResolved)
        .filter_map(|line| line.action_id.as_ref().map(|id| id.0.clone()))
        .collect();
    assert_eq!(calls.len(), 2);
    let mut stages = 0;
    for line in lines
        .iter()
        .filter(|line| line.kind() == EventKind::UsageRecorded)
    {
        if line.payload["model"] == REVIEWER_MODEL {
            if line.turn_id == turn {
                continue;
            }
            stages += 1;
            assert_eq!(line.action_id, None);
            assert_eq!(line.payload["reviewer"]["purpose"], "stage_1");
            let named = line.payload["reviewer"]["action_id"].as_str().unwrap();
            assert!(calls.contains(&named.to_owned()), "{named}");
        } else {
            assert!(line.payload.get("reviewer").is_none());
        }
    }
    assert_eq!(stages, 2);
}

#[test]
fn a_compaction_with_session_start_context_and_a_reviewer_completes() {
    use support::{StartHooks, start_added, start_empty};

    fn hook(hooks: Arc<StartHooks>, session: &mut Session) {
        session.looped = session
            .looped
            .take()
            .map(|looped| looped.hooks(hooks as Arc<dyn contract::hook::Hooks>));
    }

    // A person's compaction during a turn with input, judged by a
    // reviewer: the selection runs after the compaction's guard is
    // released, so the compaction completes instead of deadlocking.
    let mut session = support::Session::new(
        vec![
            Scripted::text("Done."),
            Scripted::text("The note."),
            Scripted::text("After."),
        ],
        None,
    );
    let reviewer = session.reviewer(vec![Scripted::text("1")]);
    let hooks = StartHooks::new();
    hooks.answer(start_empty());
    hooks.answer(start_added("fiber.test/inbox", "at compaction"));
    hook(Arc::clone(&hooks), &mut session);
    session.inbox.send(delivery("hi")).unwrap();
    session.inbox.send(compaction("c_h", None)).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    // The compaction records hook context and a reviewer selection.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &["compaction_started"][..],
            support::REPLY,
            &[
                "compaction_completed",
                "opening_message",
                "context_added",
                "usage_recorded",
                "reviewer_kept",
            ][..],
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
    assert_eq!(
        of_kind(&lines, "context_added")[0].payload["text"],
        "at compaction"
    );
    assert_eq!(reviewer.requests().len(), 1);
    drop(session.looped.take());
    drop(reviewer);
}

#[test]
fn kept_messages_are_carried_whole_when_measured_context_crosses_the_trigger() {
    // The 8,000-byte message estimates to about 2,000 tokens, below the
    // 5,000-token trigger; the scripted reply reports 5,100 measured tokens.
    let long = format!("never push to main. {}", "x".repeat(8_000));
    let trigger = 5_000;
    assert!(long.len() as u64 / 4 < trigger);
    let mut session = Session::with_tools(
        vec![
            support::with_tokens(Scripted::text("Hi."), trigger + 100, 0),
            Scripted::text("The note."),
            support::with_tokens(Scripted::text("Done."), 50, 0),
        ],
        None,
        Vec::new(),
    )
    .compaction(r#loop::CompactionSettings {
        tokens: trigger,
        nudge: false,
        ..r#loop::CompactionSettings::default()
    });
    session.reviewer(vec![Scripted::text("1, 2")]);
    prompt_turn(&mut session, &long);
    let lines = prompt_turn(&mut session, "second");
    // The second turn starts over the trigger: one compaction, and the
    // context it starts is over the trigger too, which does not compact again
    // in that step.
    assert_eq!(of_kind(&lines, "compaction_started").len(), 1);
    assert_eq!(of_kind(&lines, "compaction_completed").len(), 1);
    let kept = kept_lines(&lines);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].payload["kept"].as_array().unwrap().len(), 2);
    let first = noted_request(&session, "The note.");
    let agent = user_texts(&first);
    assert!(agent[0].starts_with("This message is from Fiber"));
    // The kept message stays whole in its earlier-message block, before
    // the labelled current input and the note.
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — the kept message stays whole in its earlier block (item 4), before the labelled current input (item 5) and the note (item 6).
    assert_eq!(
        agent[2..],
        ["The person's new message:\nsecond", "The note."]
    );
    // `docs/compaction.md`, "What the model sees after a compaction", item 4: "They are the `reviewer_kept` selection unchanged" — the kept message is carried whole.
    assert_eq!(
        agent[1],
        format!("The person's earlier message:\nThe person: {long}"),
        "the kept message is carried whole: {} bytes of {}",
        agent[1].len(),
        long.len()
    );
    assert_eq!(session.requests().len(), 3);

    // At this window the quarter-byte estimate keeps both messages, but
    // the dense-span estimate drops the older one during reviewer fallback.
    let dense = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".repeat(4);
    let first_reply = "Noted one.";
    let second_input = "say hi";
    let second_reply = "Noted two.";
    let sparse_total = dense.len().div_ceil(4) as u64
        + first_reply.len().div_ceil(4) as u64
        + second_input.len().div_ceil(4) as u64
        + second_reply.len().div_ceil(4) as u64;
    let dense_total = dense.len() as u64
        + first_reply.len().div_ceil(4) as u64
        + second_input.len().div_ceil(4) as u64
        + second_reply.len().div_ceil(4) as u64;
    let reviewer_window = dense_total - 1;
    assert!(sparse_total <= reviewer_window);
    assert!(dense_total > reviewer_window);

    let mut dense_session = Session::with_tools(
        vec![
            Scripted::text(first_reply),
            Scripted::text(second_reply),
            Scripted::text("The note."),
        ],
        None,
        Vec::new(),
    );
    let dense_reviewer =
        dense_session.reviewer_windowed(vec![failed("rate limited")], reviewer_window);
    let mut dense_lines = prompt_turn(&mut dense_session, &dense);
    dense_lines.extend(prompt_turn(&mut dense_session, second_input));
    dense_lines.extend(compaction_turn(&mut dense_session, "c_h"));
    let dense_kept = kept_lines(&dense_lines);
    assert_eq!(dense_kept.len(), 1);
    assert_eq!(
        dense_kept[0].payload["kept"],
        json!([{"seq": turn_started_seq(&dense_lines, second_input), "item": 0}])
    );
    assert_eq!(dense_kept[0].payload["failed"], true);
    assert_eq!(dense_reviewer.requests().len(), 1);
}
