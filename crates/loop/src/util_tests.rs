//! The process-wide variables source (`docs/invocation.md`, "A session's environment").
//!
//! Each test runs in its own nextest process, so setting the source here
//! never leaks into another test.
//!
//! The write path every event takes, and what a completed compaction leaves
//! the reviewer's input holding (`docs/permissions.md`, "At a compaction").

use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use contract::commands::Compact;
use contract::emit::Emit;
use contract::events::{
    CacheLifetime, CompactionCompleted, Event, EventKind, InputItem, Note, Outcome,
    ToolCallRequested, TurnOutcome, TurnStarted, VariablesSource,
};
use contract::inbox::{Ack, Delivery, Message};
use contract::provider::{Delta, Provider, ReplyAction, ToolDefinition};
use contract::shapes::{ContentPart, DeclaredEffects, Effect, Failure, Origin, Sender};
use contract::tool::{Bound, Cancel, Effects, EffectsError, Output, Tool};
use contract::{ActionId, CommandId, ErrorCode, TurnId};
use fakes::Deadline;
use serde_json::{Map, Value, json};

use super::{set_variables_source, variables, variables_source};
use crate::{BlockLimits, Model, Reviewer, TurnCancel};

#[test]
fn unset_source_is_inherited() {
    assert_eq!(variables_source(), VariablesSource::Inherited);
    assert_eq!(variables().source, VariablesSource::Inherited);
}

#[test]
fn setting_login_shell_is_observed() {
    set_variables_source(VariablesSource::LoginShell);
    assert_eq!(variables_source(), VariablesSource::LoginShell);
    assert_eq!(variables().source, VariablesSource::LoginShell);
}

#[test]
fn variables_include_session_id_name_without_value() {
    let variables = variables();
    assert!(variables.names.contains(&"FIBER_SESSION_ID".into()));
}

#[test]
fn variables_do_not_duplicate_inherited_session_id_name() {
    let variables = super::variables_from([
        ("PATH".into(), "/bin".into()),
        ("FIBER_SESSION_ID".into(), "s_stale".into()),
    ]);
    assert_eq!(variables.names, ["FIBER_SESSION_ID".to_owned()]);
}

/// How long a test waits for a driven turn to end.
const DEADLINE: Duration = Duration::from_secs(10);

/// A tool whose calls only read, and return one line.
struct ProbeTool;

impl Tool for ProbeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "probe".to_owned(),
            description: "A reading tool.".to_owned(),
            input_schema: json!({"type": "object"}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            deny_paths: Vec::new(),
            declared: DeclaredEffects {
                effects: vec![Effect::Reads],
                reversible: true,
                paths: None,
                confined: false,
            },
            subject: None,
            prefix: None,
            // Every call meets the reviewer, so the driven tests read
            // what each reviewer request carried.
            always_reviewed: true,
            review_when_confined: false,
            hosts: None,
        })
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        Output {
            content: vec![ContentPart::Text {
                text: "Ran it.".into(),
            }],
            ..Output::default()
        }
    }

    fn bound(&self) -> Bound {
        Bound::DEFAULT
    }
}

fn harness(script: Vec<fakes::Scripted>) -> crate::test_world::Started {
    crate::test_world::Builder::new(script)
        .tools(vec![Arc::new(ProbeTool) as Arc<dyn Tool>])
        .answerable(false)
        .wire(|looped| looped.cancelled_by(Arc::new(TurnCancel::default())))
        .build()
}

/// Holds the started world while its loop runs on the bounded turn thread.
struct TurnWorld {
    started: Option<crate::test_world::Started>,
}

impl TurnWorld {
    fn new(started: crate::test_world::Started) -> Self {
        Self {
            started: Some(started),
        }
    }

    /// Runs one turn on its own thread, failing at [`DEADLINE`]
    /// naming the missing turn end.
    #[track_caller]
    fn turn(&mut self) -> Option<TurnOutcome> {
        let mut started = self.started.take().expect("turn world is available");
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            let outcome = started.looped.turn().unwrap();
            done.send((started, outcome)).unwrap();
        });
        let (started, outcome) = Deadline::after(DEADLINE)
            .recv(&finished)
            .expect("the turn ended in time");
        self.started = Some(started);
        outcome
    }
}

impl std::ops::Deref for TurnWorld {
    type Target = crate::test_world::Started;

    fn deref(&self) -> &Self::Target {
        self.started.as_ref().expect("turn world is available")
    }
}

impl std::ops::DerefMut for TurnWorld {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.started.as_mut().expect("turn world is available")
    }
}

/// Gives the loop a reviewer answering `script`, returning its provider so
/// the test reads what each reviewer request carried.
fn attach_reviewer(
    mut world: crate::test_world::Started,
    script: Vec<fakes::Scripted>,
) -> (crate::test_world::Started, Arc<fakes::ScriptedProvider>) {
    let provider = Arc::new(fakes::ScriptedProvider::new(script));
    world.looped = world.looped.reviewer(
        Ok(Reviewer {
            provider: Arc::clone(&provider) as Arc<dyn Provider>,
            model: Model {
                reference: "fake/reviewer".into(),
                cost: None,
                subscription: false,
            },
            thinking_levels: Vec::new(),
            cache_lifetime: CacheLifetime::OneHour,
            reviewer_history_cutting: true,
            context_window: 1_000_000,
        }),
        BlockLimits::default(),
    );
    (world, provider)
}

/// Sends the person's `text` as the next turn's prompt.
fn prompt(world: &crate::test_world::Started, text: &str) {
    world
        .inbox
        .send(Delivery::Prompt(
            Message {
                content: vec![ContentPart::Text { text: text.into() }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: Some(CommandId("c_go".into())),
                },
            },
            Ack(Box::new(|_| {})),
        ))
        .unwrap();
}

/// Sends the person's `compact` command.
fn compaction(world: &crate::test_world::Started) {
    world
        .inbox
        .send(Delivery::Compaction(
            CommandId("c_h".into()),
            Compact { instructions: None },
            Ack(Box::new(|_| {})),
        ))
        .unwrap();
}

/// The `seq` of the `turn_started` line holding the person's `text`.
#[track_caller]
fn turn_started_seq(world: &crate::test_world::Started, text: &str) -> u64 {
    log::read(&world.dir)
        .unwrap()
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
        .unwrap_or_else(|| panic!("no turn_started holds {text:?}"))
        .seq
        .unwrap()
        .0
}

/// A model reply requesting one `probe` call.
fn call_reply() -> fakes::Scripted {
    let arguments = json!({"city": "Paris"});
    let mut end = fakes::reply("Checking.");
    end.actions.push(ReplyAction::ToolCall(ToolCallRequested {
        name: "probe".into(),
        arguments: arguments.clone(),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    }));
    fakes::Scripted {
        deltas: vec![
            Delta::Text(contract::events::TextDelta {
                text: "Checking.".into(),
            }),
            Delta::ToolCallArguments(contract::events::ToolCallArgumentsDelta {
                index: 0,
                name: Some("probe".into()),
                text: arguments.to_string(),
            }),
        ],
        end: Ok(end),
    }
}

/// A person's message as a `turn_started` event.
fn person_turn(text: &str) -> Event {
    Event::TurnStarted(TurnStarted {
        input: vec![InputItem::Message {
            content: vec![ContentPart::Text { text: text.into() }],
            sender: Sender {
                origin: Origin::Driver,
                command_id: Some(CommandId("c_1".into())),
            },
            git: None,
            changed_by: None,
        }],
    })
}

/// One `probe` call as a `tool_call_requested` event.
fn probe_call() -> Event {
    Event::ToolCallRequested(ToolCallRequested {
        name: "probe".into(),
        arguments: json!({"city": "Paris"}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    })
}

fn compaction_completed() -> Event {
    Event::CompactionCompleted(CompactionCompleted {
        outcome: Outcome::Completed,
        error: None,
        note: Some(Note::Actions {
            note: vec![ActionId("a_note".into())],
        }),
        tokens_before: 1000,
        instructions: None,
    })
}

fn compaction_failed() -> Event {
    Event::CompactionCompleted(CompactionCompleted {
        outcome: Outcome::Failed,
        error: Some(Failure {
            code: ErrorCode::ContextOverflow,
            message: "the note did not fit".into(),
            retry_after_ms: None,
            provider: None,
        }),
        note: None,
        tokens_before: 1000,
        instructions: None,
    })
}

fn compaction_cancelled() -> Event {
    Event::CompactionCompleted(CompactionCompleted {
        outcome: Outcome::Cancelled,
        error: None,
        note: None,
        tokens_before: 1000,
        instructions: None,
    })
}

fn user_text(input: &contract::provider::Input) -> &str {
    match input {
        contract::provider::Input::User { text, .. } => text.as_str(),
        contract::provider::Input::Assistant { .. }
        | contract::provider::Input::Reasoning { .. }
        | contract::provider::Input::ToolCall { .. }
        | contract::provider::Input::ToolResult { .. }
        | contract::provider::Input::ToolSearchResult { .. } => {
            panic!("a reviewer item is always a user item")
        }
    }
}

#[test]
fn a_completed_compaction_write_resets_the_reviewer_cursor_and_drops_calls() {
    let mut driven = harness(Vec::new());
    let looped = &mut driven.looped;
    let turn = TurnId("t_1".into());
    let action = ActionId("a_1".into());
    looped
        .write(&person_turn("never push to main"), Some(&turn), None)
        .unwrap();
    looped
        .write(&probe_call(), Some(&turn), Some(&action))
        .unwrap();
    // A review ran before the compaction, so its prefix end is set.
    looped.reviewer_sent = Some(2);
    looped
        .write(&compaction_completed(), Some(&turn), None)
        .unwrap();
    assert_eq!(looped.reviewer_sent, None);
    assert_eq!(looped.reviewed.len(), 1, "{:?}", looped.reviewed);
    assert_eq!(
        user_text(&looped.reviewed[0].input),
        "The person: never push to main"
    );
}

#[test]
fn a_failed_or_cancelled_compaction_write_changes_neither_cursor_nor_input() {
    for event in [compaction_failed(), compaction_cancelled()] {
        let mut driven = harness(Vec::new());
        let looped = &mut driven.looped;
        let turn = TurnId("t_1".into());
        let action = ActionId("a_1".into());
        looped
            .write(&person_turn("never push to main"), Some(&turn), None)
            .unwrap();
        looped
            .write(&probe_call(), Some(&turn), Some(&action))
            .unwrap();
        looped.reviewer_sent = Some(2);
        let before = looped.reviewed.clone();
        looped.write(&event, Some(&turn), None).unwrap();
        assert_eq!(looped.reviewer_sent, Some(2));
        assert_eq!(looped.reviewed.len(), before.len());
        assert_eq!(looped.reviewed, before);
    }
}

#[test]
fn an_ordinary_write_keeps_the_reviewer_cursor() {
    let mut driven = harness(Vec::new());
    let looped = &mut driven.looped;
    let turn = TurnId("t_1".into());
    looped.reviewer_sent = Some(1);
    looped
        .write(&person_turn("say hi"), Some(&turn), None)
        .unwrap();
    assert_eq!(looped.reviewer_sent, Some(1));
    assert_eq!(looped.reviewed.len(), 1);
}

#[test]
fn a_durable_write_carries_the_log_seq_into_the_reviewed_identity() {
    let mut driven = harness(Vec::new());
    {
        let looped = &mut driven.looped;
        let turn = TurnId("t_1".into());
        looped
            .write(&person_turn("never push to main"), Some(&turn), None)
            .unwrap();
    }
    // The identity is the durable line's own `seq`: the fold renders
    // nothing for a person message with none, so a later `reviewer_kept`
    // always names a line the log holds.
    let seq = turn_started_seq(&driven, "never push to main");
    let looped = &driven.looped;
    assert_eq!(
        format!("{:?}", looped.reviewed[0].shown),
        format!("Person(KeptMessage {{ seq: Seq({seq}), item: 0 }})")
    );
    assert_eq!(
        user_text(&looped.reviewed[0].input),
        "The person: never push to main"
    );
}

#[test]
fn a_poisoned_log_error_converts_to_the_exact_loop_error() {
    // No deterministic in-test write failure reaches `Log::append`
    // without failure injection (`unsafe` is denied, and no new seam may
    // be added for this): this pins the conversion half, that a refused
    // append surfaces the poison verbatim instead of a bare failure.
    let poisoned = log::Error::Poisoned {
        session: "s_1".into(),
        cause: "a failed write".into(),
    };
    let error = crate::Error::from(poisoned);
    assert!(
        matches!(
            &error,
            crate::Error::Log(log::Error::Poisoned { session, cause })
            if session == "s_1" && cause == "a failed write"
        ),
        "{error:?}"
    );
}

#[test]
fn a_reviewerless_compaction_cut_drops_pre_compaction_calls_from_reviewed() {
    let mut driven = TurnWorld::new(harness(vec![
        call_reply(),
        fakes::Scripted::text("Done."),
        fakes::Scripted::text("The note."),
        call_reply(),
        fakes::Scripted::text("Done."),
    ]));
    prompt(&driven, "never push to main");
    assert_eq!(driven.turn(), Some(TurnOutcome::Completed));
    compaction(&driven);
    assert_eq!(driven.turn(), Some(TurnOutcome::Completed));
    prompt(&driven, "now run it");
    assert_eq!(driven.turn(), Some(TurnOutcome::Completed));
    let looped = &driven.looped;
    // Both person messages survive word for word; only the post-cut call
    // stays, exactly once. The last reply stays held at the tail: no
    // person message answers it yet.
    let texts: Vec<&str> = looped
        .reviewed
        .iter()
        .map(|item| user_text(&item.input))
        .collect();
    assert_eq!(
        texts,
        [
            "The person: never push to main",
            "The person: now run it",
            r#"Tool call: {"tool":"probe","arguments":{"city":"Paris"}}"#,
            "The agent: Done.",
        ],
        "{texts:?}"
    );
    assert_eq!(looped.reviewer_sent, None);
    let first = turn_started_seq(&driven, "never push to main");
    let second = turn_started_seq(&driven, "now run it");
    assert_eq!(
        format!("{:?}", looped.reviewed[0].shown),
        format!("Person(KeptMessage {{ seq: Seq({first}), item: 0 }})")
    );
    assert_eq!(
        format!("{:?}", looped.reviewed[1].shown),
        format!("Person(KeptMessage {{ seq: Seq({second}), item: 0 }})")
    );
}

#[test]
fn the_selection_request_after_the_cut_sends_no_previous_end() {
    let mut driven = TurnWorld::new(harness(vec![
        call_reply(),
        fakes::Scripted::text("Done."),
        fakes::Scripted::text("The note."),
        call_reply(),
        fakes::Scripted::text("Done."),
    ]));
    let started = driven.started.take().unwrap();
    let (started, reviewer) = attach_reviewer(
        started,
        vec![
            fakes::Scripted::text("allow"),
            fakes::Scripted::text("1"),
            fakes::Scripted::text("check"),
            fakes::Scripted::text("allow"),
        ],
    );
    driven.started = Some(started);
    prompt(&driven, "never push to main");
    assert_eq!(driven.turn(), Some(TurnOutcome::Completed));
    compaction(&driven);
    assert_eq!(driven.turn(), Some(TurnOutcome::Completed));
    prompt(&driven, "now run it");
    assert_eq!(driven.turn(), Some(TurnOutcome::Completed));
    let requests = reviewer.requests();
    assert_eq!(requests.len(), 4);
    // The first review and the first review after the compaction both send
    // the whole input: no stale prefix end survives the cut.
    assert_eq!(requests[0].previous_end, None);
    // The selection itself restarts from the kept persons: the pre-cut
    // call is gone before the reviewer chooses.
    assert_eq!(requests[1].previous_end, None);
    let selecting: Vec<&str> = requests[1].conversation.iter().map(user_text).collect();
    assert_eq!(selecting.len(), 2, "{selecting:?}");
    assert_eq!(selecting[0], "The person: never push to main");
    assert!(
        !selecting.iter().any(|text| text.starts_with("Tool call: ")),
        "{selecting:?}"
    );
    assert_eq!(requests[2].previous_end, None);
    // A second review in the same context reuses its prefix: only a
    // cut, a resume or a model switch clears the cursor.
    assert!(
        requests[3].previous_end.is_some(),
        "{:?}",
        requests[3].previous_end
    );
}
