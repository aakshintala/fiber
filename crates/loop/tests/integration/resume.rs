//! Resuming a session (`docs/events.md`, "Resume"): the fixed results for
//! calls a crash left without one, and the state a resume folds back.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

type History = support::History<HistoryTag>;
struct HistoryTag;
use support::{
    assistant, compaction_done, compaction_started, fiber_started, hosted_requested, job_completed,
    job_started, kinds, kinds_of, message_started, opening_of, result_of, texts,
};
use support::{completed_event, requested, standing_request, started, user_turn};

use contract::events::{Empty, Environment, Event, EventKind, OpeningMessage};
use contract::provider::Input;
use contract::shapes::DeclaredEffects;
use contract::{ActionId, Envelope, SessionId};
use log::Log;
use serde_json::json;

const MODEL: &str = "fake/model-1";

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::mpsc;

use contract::clock::Clock;
use contract::events::{
    CompactionCompleted, DecidedBy, Decision, Grant, Note, Outcome, PermissionResolved,
    ReviewerRef, SessionStarted, UsageRecorded, Variables, VariablesSource,
};
use contract::inbox::Delivery;
use contract::provider::Provider;
use contract::shapes::Tokens;
use contract::tool::Tool;
use contract::{ErrorCode, GenerationId};
use fakes::{Deadline, MUST_SUCCEED_WITHIN, Scripted, ScriptedProvider};
use r#loop::{Loop, Model};

/// `PromptInputs` over temp `home` with a fixed shell: the opening message
/// reads no real files.
fn resume_prompt(home: &std::path::Path) -> r#loop::PromptInputs {
    let clock: std::sync::Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    r#loop::PromptInputs::new(
        home.to_path_buf(),
        "/bin/sh".into(),
        home.join("events.jsonl").display().to_string(),
        clock,
        fakes::CONTEXT_WINDOW,
    )
}

impl History {
    fn tid(&self) -> contract::TurnId {
        contract::TurnId("t_1".into())
    }

    fn write(&self, event: Event, action: Option<&str>) {
        self.log
            .append(&event, Some(self.tid()), action.map(|a| ActionId(a.into())))
            .unwrap();
    }

    /// Freezes the history: the lines a resume folds.
    fn freeze(&mut self) {
        self.history_len = self.lines().len();
    }

    fn model() -> Model {
        Model {
            reference: support::MODEL.into(),
            cost: None,
            subscription: false,
        }
    }

    /// `PromptInputs` over a temp home with a fixed shell: the opening
    /// message reads no real files.
    fn prompt(&self) -> r#loop::PromptInputs {
        resume_prompt(self.root.path())
    }

    fn resume(&mut self, tools: Vec<(String, Arc<dyn Tool>)>) -> Loop {
        // As `parts_with` does without `--credential`: the session keeps
        // the recorded label, so a resume that switches nothing writes no
        // `model_changed` (`docs/model-routing.md`, "Which credential a
        // session uses").
        let recorded = r#loop::resumed(&self.dir).unwrap().credential;
        self.resume_on(
            tools,
            recorded.as_deref(),
            contract::events::CacheLifetime::OneHour,
        )
    }

    /// As [`History::resume`], with the session on `credential` with
    /// `lifetime`: what a resume switching the credential label runs on.
    fn resume_on(
        &mut self,
        tools: Vec<(String, Arc<dyn Tool>)>,
        credential: Option<&str>,
        lifetime: contract::events::CacheLifetime,
    ) -> Loop {
        let mut prompt = self.prompt();
        prompt.credential = credential.map(str::to_owned);
        prompt.cache_lifetime = lifetime;
        self.resume_session(tools, Self::model(), prompt)
    }

    /// Resumes on `model` with `prompt`: the single `Loop::resume` the
    /// wrappers share. Takes the inbox as it is: `resume_with` renews it
    /// first, while `resume_on` keeps a delivery queued before the resume.
    fn resume_session(
        &mut self,
        tools: Vec<(String, Arc<dyn Tool>)>,
        model: Model,
        prompt: r#loop::PromptInputs,
    ) -> Loop {
        Loop::resume(
            r#loop::Session {
                log: Arc::clone(&self.log),
                provider: Arc::clone(&self.provider) as Arc<dyn contract::provider::Provider>,
                model,
                prompt,
                inbox: self.inbox_rx.take().unwrap(),
                tools,
                permissions: r#loop::Permissions {
                    workspace: self.workspace.clone(),
                    credentials: self.credentials.clone(),
                    credential_files: Vec::new(),
                    rules: self.rules.clone(),
                },
            },
            r#loop::resumed(&self.dir).unwrap(),
        )
        .unwrap()
    }

    /// Sends `prompt`, then runs one turn, failing at [`support::DEADLINE`].
    #[track_caller]
    fn run(&mut self, looped: Loop, prompt: &str) -> contract::events::TurnOutcome {
        self.inbox_tx
            .send(Delivery::Prompt(
                support::message(prompt),
                support::ignore(),
            ))
            .unwrap();
        let mut looped = looped;
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let outcome = looped.turn().unwrap().unwrap();
            done.send((looped, outcome)).unwrap();
        });
        let (looped, outcome) = Deadline::after(support::DEADLINE)
            .recv(&finished)
            .expect("turn ended");
        let _ = looped;
        outcome
    }

    /// Sends an optional prompt, then drives the session through its run
    /// boundary and closes the inbox so the run exits after pending work.
    #[track_caller]
    fn run_to_close(&mut self, looped: Loop, prompt: Option<&str>) -> r#loop::Summary {
        if let Some(prompt) = prompt {
            self.inbox_tx
                .send(Delivery::Prompt(
                    support::message(prompt),
                    support::ignore(),
                ))
                .unwrap();
        }
        let (closed_tx, closed_rx) = mpsc::channel();
        drop(closed_rx);
        drop(std::mem::replace(&mut self.inbox_tx, closed_tx));
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let ran = looped.run();
            done.send(
                ran.result
                    .map(|()| ran.summary)
                    .map_err(|error| format!("{error:?}")),
            )
            .unwrap();
        });
        Deadline::after(support::DEADLINE)
            .recv(&finished)
            .expect("run ended")
            .expect("run succeeded")
    }

    /// The history's kinds, in order: the lines the resume folds.
    fn history_kinds(&self) -> Vec<EventKind> {
        self.lines()[..self.history_len]
            .iter()
            .map(|l| l.kind())
            .collect()
    }

    /// The lines written since [`History::freeze`], and their kinds.
    fn new_lines(&self) -> Vec<Envelope> {
        self.lines()[self.history_len..].to_vec()
    }

    fn new_kinds(&self) -> Vec<EventKind> {
        self.new_lines().iter().map(|l| l.kind()).collect()
    }

    fn usage(id: &str, model: &str, cost: Option<f64>) -> Event {
        Event::UsageRecorded(UsageRecorded {
            generation_id: GenerationId(id.into()),
            model: model.into(),
            tokens: Tokens {
                input: 10,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 3,
            },
            web_searches: None,
            cost,
            subscription: None,
            extension: None,
            origin_session_id: None,
            reviewer: None,
            warming: None,
            input_bytes: 1,
            input_media: None,
        })
    }
}

#[test]
fn the_first_request_after_resume_carries_the_earlier_turn_the_fixed_result_and_the_prompt() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(Event::AssistantMessageStarted(Empty {}), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &([
            EventKind::SessionStarted,
            EventKind::TurnStarted,
            EventKind::AssistantMessageStarted,
            EventKind::ToolCallRequested,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let looped = history.resume(Vec::new());
    let outcome = history.run(looped, "two");

    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let conversation = &requests[0].conversation;
    assert_eq!(conversation.len(), 5);
    // The log holds no opening message, so the resume writes one at its
    // first turn, at the front of the context.
    assert!(
        matches!(&conversation[0], Input::User { text , ..} if text.starts_with("This message is from Fiber"))
    );
    assert!(matches!(&conversation[1], Input::User { text , ..} if text == "one"));
    let Input::ToolCall { action_id, .. } = &conversation[2] else {
        panic!("{conversation:?}");
    };
    assert_eq!(action_id.0, "a_1");
    let (id, text, is_error) = result_of(&conversation[3]);
    assert_eq!(id.0, "a_1");
    assert_eq!(text, "It never ran.");
    assert!(is_error);
    assert!(matches!(&conversation[4], Input::User { text , ..} if text == "two"));
    // `sent` is the conversation's length at the dead process's last
    // `assistant_message_started`: the previous request ended after "one".
    assert_eq!(requests[0].previous_end, Some(1));
    // The cache key is the session's own id.
    assert_eq!(requests[0].cache_key, "s_77ceec1a9c3f6d4a");

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn resume_writes_no_session_started_and_seq_continues() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(requested("read", "Paris"), Some("a_1"));
    history.freeze();

    let looped = history.resume(Vec::new());
    history.run(looped, "two");

    let lines = history.lines();
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.kind() == EventKind::SessionStarted)
            .count(),
        1
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(lines.iter().map(|l| l.kind()).collect::<Vec<_>>()),
        &([
            EventKind::SessionStarted,
            EventKind::TurnStarted,
            EventKind::ToolCallRequested,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let seqs: Vec<u64> = lines.iter().map(|l| l.seq.unwrap().0).collect();
    assert_eq!(seqs, (0..lines.len() as u64).collect::<Vec<_>>());
}

#[test]
fn a_session_grant_from_before_the_resume_is_honoured() {
    let mut tool = support::TestTool::declaring(
        "exec",
        "done",
        vec![contract::shapes::Effect::Executes],
        None,
    );
    tool.subject = Some("run tests".into());
    let tool = Arc::new(tool);
    let mut history = History::new(vec![
        support::tool_call_reply("Go.", &["exec"]),
        Scripted::text("Done."),
    ]);
    history.write(user_turn("one"), None);
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(
        Event::PermissionResolved(PermissionResolved {
            call: None,
            request_id: None,
            decision: Decision::Allow,
            decided_by: DecidedBy::Person,
            reason: None,
            feedback: None,
            grant: Some(Grant {
                tool: "exec".into(),
                prefix: "run tests".into(),
            }),
            rule: None,
            reviewer: None,
            error: None,
            hosts: None,
        }),
        Some("a_1"),
    );
    history.write(started(), Some("a_1"));
    history.write(completed_event("done"), Some("a_1"));
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &([
            EventKind::SessionStarted,
            EventKind::TurnStarted,
            EventKind::ToolCallRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let looped = history.resume(vec![("builtin".into(), tool.clone() as Arc<dyn Tool>)]);
    let outcome = history.run(looped, "two");

    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    assert_eq!(tool.ran().len(), 1);
    // No new `permission_requested`: the grant decided the call.
    assert!(
        !history
            .new_kinds()
            .contains(&EventKind::PermissionRequested),
        "{:?}",
        history.new_kinds()
    );
    // The decision rode the grant.
    let resolved = history
        .new_lines()
        .into_iter()
        .find(|l| l.kind() == EventKind::PermissionResolved)
        .unwrap();
    assert_eq!(resolved.payload["decision"], "allow");
    assert_eq!(resolved.payload["decided_by"], "session_grant");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn budget_counts_spend_from_before_the_resume() {
    let mut history = History::new(vec![]);
    history.write(user_turn("one"), None);
    history.write(History::usage("g1", support::MODEL, Some(5.0)), Some("a_1"));
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &([
            EventKind::SessionStarted,
            EventKind::TurnStarted,
            EventKind::UsageRecorded,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let looped = history.resume(Vec::new()).budget(Some(1.0));
    let outcome = history.run(looped, "two");

    assert_eq!(outcome, contract::events::TurnOutcome::Failed);
    assert!(history.provider.requests().is_empty());
    let kinds = history.new_kinds();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let completed = history
        .new_lines()
        .into_iter()
        .find(|l| l.kind() == EventKind::TurnCompleted)
        .unwrap();
    assert_eq!(completed.payload["error"]["code"], "budget_exceeded");
}

#[test]
fn reviewer_denies_from_before_the_resume_count_toward_the_session_limit() {
    let mut history = History::new(vec![
        support::tool_call_reply("Go.", &["exec"]),
        Scripted::text("After."),
    ]);
    let mut tool = support::TestTool::declaring(
        "exec",
        "done",
        vec![contract::shapes::Effect::Executes],
        None,
    );
    tool.subject = Some("run tests".into());
    let tool = Arc::new(tool);
    for _ in 0..20 {
        history.write(
            Event::PermissionResolved(PermissionResolved {
                call: None,
                request_id: None,
                decision: Decision::Deny,
                decided_by: DecidedBy::Reviewer,
                reason: Some("no".into()),
                feedback: None,
                grant: None,
                rule: None,
                reviewer: Some(ReviewerRef {
                    model: "fake/reviewer-1".into(),
                    stage: 2,
                }),
                error: None,
                hosts: None,
            }),
            Some("a_old"),
        );
    }
    history.freeze();
    let mut expected = vec![EventKind::SessionStarted];
    expected.extend(vec![EventKind::PermissionResolved; 20]);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &(expected),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let reviewer = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("check"),
        Scripted::text("it writes\nblock"),
    ]));
    let (tx, rx) = mpsc::channel();
    let looped = Loop::resume(
        r#loop::Session {
            log: Arc::clone(&history.log),
            provider: Arc::clone(&history.provider) as Arc<dyn Provider>,
            model: History::model(),
            prompt: history.prompt(),
            inbox: rx,
            tools: vec![("builtin".into(), tool.clone() as Arc<dyn Tool>)],
            permissions: r#loop::Permissions {
                workspace: history.workspace.clone(),
                credentials: history.credentials.clone(),
                credential_files: Vec::new(),
                rules: history.rules.clone(),
            },
        },
        r#loop::resumed(&history.dir).unwrap(),
    )
    .unwrap()
    .answerable(false)
    .reviewer(
        Ok(r#loop::Reviewer {
            provider: reviewer,
            model: Model {
                reference: "fake/reviewer-1".into(),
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
    history.inbox_tx = tx;
    let outcome = history.run(looped, "two");

    // The 21st session block escalates with no person to answer: the turn
    // fails `blocked`.
    assert_eq!(outcome, contract::events::TurnOutcome::Failed);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let completed = history
        .new_lines()
        .into_iter()
        .find(|l| l.kind() == EventKind::TurnCompleted)
        .unwrap();
    assert_eq!(completed.payload["error"]["code"], "blocked");
    assert_eq!(
        completed.payload["error"]["message"],
        "The reviewer blocked 21 calls and no person can answer."
    );
}

#[track_caller]
fn resume_after_prior_denials(decided_by: DecidedBy) -> (History, contract::events::TurnOutcome) {
    let mut history = History::new(vec![
        support::tool_call_reply("Go.", &["exec"]),
        Scripted::text("After."),
    ]);
    let mut tool = support::TestTool::declaring(
        "exec",
        "done",
        vec![contract::shapes::Effect::Executes],
        None,
    );
    tool.subject = Some("run tests".into());
    let tool = Arc::new(tool);
    let mut expected = vec![EventKind::SessionStarted];
    if decided_by == DecidedBy::NoReviewer {
        // Reach 19 session blocks while each person answer resets the run;
        // the resumed block then isolates the session-count threshold.
        for round in 0..6 {
            for _ in 0..2 {
                history.write(
                    Event::PermissionResolved(PermissionResolved {
                        call: None,
                        request_id: None,
                        decision: Decision::Deny,
                        decided_by,
                        reason: Some("no reviewer".into()),
                        feedback: None,
                        grant: None,
                        rule: None,
                        reviewer: None,
                        error: None,
                        hosts: None,
                    }),
                    Some("a_old"),
                );
                expected.push(EventKind::PermissionResolved);
            }
            let id = format!("r_prior_{round}");
            history.write(
                review_request_with(
                    &id,
                    Escalation::ConsecutiveBlocks {
                        reason: "it writes".into(),
                    },
                ),
                Some("a_old"),
            );
            history.write(person_denied(&id), Some("a_old"));
            expected.extend([
                EventKind::PermissionRequested,
                EventKind::PermissionResolved,
            ]);
        }
        history.write(
            Event::PermissionResolved(PermissionResolved {
                call: None,
                request_id: None,
                decision: Decision::Deny,
                decided_by,
                reason: Some("no reviewer".into()),
                feedback: None,
                grant: None,
                rule: None,
                reviewer: None,
                error: None,
                hosts: None,
            }),
            Some("a_old"),
        );
        expected.push(EventKind::PermissionResolved);
    } else {
        for _ in 0..20 {
            history.write(
                Event::PermissionResolved(PermissionResolved {
                    call: None,
                    request_id: None,
                    decision: Decision::Deny,
                    decided_by,
                    reason: Some("no".into()),
                    feedback: None,
                    grant: None,
                    rule: None,
                    reviewer: None,
                    error: None,
                    hosts: None,
                }),
                Some("a_old"),
            );
            expected.push(EventKind::PermissionResolved);
        }
    }
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &(expected),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let reviewer = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("check"),
        Scripted::text("it writes\nblock"),
    ]));
    let (tx, rx) = mpsc::channel();
    let looped = Loop::resume(
        r#loop::Session {
            log: Arc::clone(&history.log),
            provider: Arc::clone(&history.provider) as Arc<dyn Provider>,
            model: History::model(),
            prompt: history.prompt(),
            inbox: rx,
            tools: vec![("builtin".into(), tool.clone() as Arc<dyn Tool>)],
            permissions: r#loop::Permissions {
                workspace: history.workspace.clone(),
                credentials: history.credentials.clone(),
                credential_files: Vec::new(),
                rules: history.rules.clone(),
            },
        },
        r#loop::resumed(&history.dir).unwrap(),
    )
    .unwrap()
    .answerable(false)
    .reviewer(
        Ok(r#loop::Reviewer {
            provider: reviewer,
            model: Model {
                reference: "fake/reviewer-1".into(),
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
    history.inbox_tx = tx;
    let outcome = history.run(looped, "two");
    (history, outcome)
}

#[test]
fn no_reviewer_denies_from_before_the_resume_count_toward_the_session_limit() {
    let (history, outcome) = resume_after_prior_denials(DecidedBy::NoReviewer);

    // The 20th session block reaches the session threshold while the
    // consecutive count remains below its limit; no person can answer.
    assert_eq!(outcome, contract::events::TurnOutcome::Failed);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let completed = history
        .new_lines()
        .into_iter()
        .find(|l| l.kind() == EventKind::TurnCompleted)
        .unwrap();
    assert_eq!(completed.payload["error"]["code"], "blocked");
    assert_eq!(
        completed.payload["error"]["message"],
        "20 calls were blocked and no person can answer."
    );
}

#[test]
fn non_reviewer_denies_from_before_the_resume_do_not_count() {
    let (history, outcome) = resume_after_prior_denials(DecidedBy::Budget);

    // The first counted block denies the call; the turn completes.
    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn resumed_after_two_consecutive_blocks_escalates_next_block() {
    // `docs/permissions.md`, "What happens on a block": 3 consecutive
    // blocks interrupt the person with an escalation.
    let mut history = History::new(vec![
        support::tool_call_reply("Go.", &["exec"]),
        Scripted::text("After."),
    ]);
    let mut tool = support::TestTool::declaring(
        "exec",
        "done",
        vec![contract::shapes::Effect::Executes],
        None,
    );
    tool.subject = Some("run tests".into());
    let tool = Arc::new(tool);
    history.write(reviewer_denied(), Some("a_old"));
    history.write(reviewer_denied(), Some("a_old"));
    history.freeze();

    let reviewer = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("check"),
        Scripted::text("it writes\nblock"),
    ]));
    let looped = history
        .resume(vec![("builtin".into(), tool as Arc<dyn Tool>)])
        .reviewer(
            Ok(r#loop::Reviewer {
                provider: reviewer,
                model: Model {
                    reference: "fake/reviewer-1".into(),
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
    let watcher = history.log.watch();
    let inbox = history.inbox_tx.clone();
    let replied = std::thread::spawn(move || {
        let (_, lines) = support::read_until(watcher, "a permission_requested line", |line| {
            line.kind() == EventKind::PermissionRequested
        });
        let id = lines.last().unwrap().payload["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (delivery, seen) = reply_delivery(&id, Decision::Deny);
        inbox.send(delivery).unwrap();
        seen
    });
    let outcome = history.run(looped, "two");
    let seen = replied.join().unwrap();

    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    assert!(is_accepted(&seen), "the escalation answer was accepted");
    let raises = new_of(&history, "permission_requested");
    assert_eq!(raises.len(), 1);
    assert_eq!(
        raises[0].payload["escalation"]["cause"], "consecutive_blocks",
        "escalation: {:?}",
        raises[0].payload["escalation"]
    );
}

// debt: restored_block_mix_matches_live_limit plus review_request_with stay beside the 15 fold rows and the sibling loop test, ceiling: one loop test and one helper pinning the 20-live-block mix, headless resume and 21st-block Failed, upgrade trigger: drop only if the acceptance no longer requires a loop test holding each kind of block
#[test]
fn restored_block_mix_matches_live_limit() {
    // `docs/permissions.md`, "What happens on a block": 3 consecutive
    // blocks, or 20 in a session, hand the call to a person as an
    // escalation, and a reviewer that fails is a block. 6 rounds of (2
    // reviewer denies plus 1 person-answered consecutive-blocks
    // escalation), then 1 reviewer deny plus 1 person-answered
    // session-blocks escalation: 20 live-reachable blocks. Block 19 leaves
    // consecutive at 1 and session at 19; block 20 reaches the session
    // limit and escalates as session blocks, so no third consecutive
    // reviewer deny ever stands.
    let mut history = History::new(vec![
        support::tool_call_reply("Go.", &["exec"]),
        Scripted::text("After."),
    ]);
    let mut tool = support::TestTool::declaring(
        "exec",
        "done",
        vec![contract::shapes::Effect::Executes],
        None,
    );
    tool.subject = Some("run tests".into());
    let tool = Arc::new(tool);
    for round in 0..6 {
        let id = format!("r_esc_{}", round * 3);
        history.write(reviewer_denied(), Some("a_old"));
        history.write(reviewer_denied(), Some("a_old"));
        history.write(
            review_request_with(
                &id,
                Escalation::ConsecutiveBlocks {
                    reason: "it writes".into(),
                },
            ),
            Some("a_old"),
        );
        history.write(person_denied(&id), Some("a_old"));
    }
    history.write(reviewer_denied(), Some("a_old"));
    history.write(
        review_request_with(
            "r_esc_19",
            Escalation::SessionBlocks {
                reason: "it writes".into(),
            },
        ),
        Some("a_old"),
    );
    history.write(person_denied("r_esc_19"), Some("a_old"));
    history.freeze();
    // The pre-resume log holds the 20 counted blocks in write order
    // (`docs/permissions.md`, "What happens on a block").
    let mut expected = vec![EventKind::SessionStarted];
    for _ in 0..6 {
        expected.extend([
            EventKind::PermissionResolved,
            EventKind::PermissionResolved,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
        ]);
    }
    expected.extend([
        EventKind::PermissionResolved,
        EventKind::PermissionRequested,
        EventKind::PermissionResolved,
    ]);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &(expected),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let reviewer = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("check"),
        Scripted::text("it writes\nblock"),
    ]));
    let looped = history
        .resume_headless(vec![("builtin".into(), tool.clone() as Arc<dyn Tool>)])
        .reviewer(
            Ok(r#loop::Reviewer {
                provider: reviewer,
                model: Model {
                    reference: "fake/reviewer-1".into(),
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
    let outcome = history.run(looped, "two");

    // The 21st session block escalates with no person to answer: the turn
    // fails `blocked` (`docs/permissions.md`, "What happens on a block").
    assert_eq!(outcome, contract::events::TurnOutcome::Failed);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let completed = history
        .new_lines()
        .into_iter()
        .find(|l| l.kind() == EventKind::TurnCompleted)
        .unwrap();
    assert_eq!(completed.payload["error"]["code"], "blocked");
}

#[test]
fn the_reviewers_first_request_contains_the_earlier_tool_calls() {
    let mut history = History::new(vec![
        support::tool_call_reply("Go.", &["exec"]),
        Scripted::text("Done."),
    ]);
    let mut tool = support::TestTool::declaring(
        "exec",
        "done",
        vec![contract::shapes::Effect::Executes],
        None,
    );
    tool.subject = Some("run tests".into());
    let tool = Arc::new(tool);
    history.write(user_turn("one"), None);
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(completed_event("Paris."), Some("a_1"));
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &([
            EventKind::SessionStarted,
            EventKind::TurnStarted,
            EventKind::ToolCallRequested,
            EventKind::ToolCallCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let reviewer = Arc::new(ScriptedProvider::new(vec![Scripted::text("allow")]));
    let reviewer_provider = Arc::clone(&reviewer);
    let (tx, rx) = mpsc::channel();
    let looped = Loop::resume(
        r#loop::Session {
            log: Arc::clone(&history.log),
            provider: Arc::clone(&history.provider) as Arc<dyn Provider>,
            model: History::model(),
            prompt: history.prompt(),
            inbox: rx,
            tools: vec![("builtin".into(), tool.clone() as Arc<dyn Tool>)],
            permissions: r#loop::Permissions {
                workspace: history.workspace.clone(),
                credentials: history.credentials.clone(),
                credential_files: Vec::new(),
                rules: history.rules.clone(),
            },
        },
        r#loop::resumed(&history.dir).unwrap(),
    )
    .unwrap()
    .reviewer(
        Ok(r#loop::Reviewer {
            provider: reviewer,
            model: Model {
                reference: "fake/reviewer-1".into(),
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
    history.inbox_tx = tx;
    let outcome = history.run(looped, "two");

    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::UsageRecorded,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requests = reviewer_provider.requests();
    assert_eq!(requests.len(), 1);
    // The reviewer's key is the session's id plus `reviewer`.
    assert_eq!(requests[0].cache_key, "s_77ceec1a9c3f6d4a:reviewer");
    let conversation = &requests[0].conversation;
    assert!(matches!(&conversation[0], Input::User { text , ..} if text == "The person: one"));
    assert!(
        matches!(&conversation[1], Input::User { text , ..} if text.contains("\"read\"")),
        "{conversation:?}"
    );
}

#[test]
fn sent_counts_the_fixed_results_flushed_at_the_last_request() {
    // a1 is requested and never completed; the dead process's second
    // `assistant_message_started` flushes its fixed result into the rebuilt
    // conversation, so `sent` counts it.
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(message_started(), Some("a_0"));
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &([
            EventKind::SessionStarted,
            EventKind::TurnStarted,
            EventKind::ToolCallRequested,
            EventKind::AssistantMessageStarted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let looped = history.resume(Vec::new());
    history.run(looped, "two");

    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let conversation = &requests[0].conversation;
    assert_eq!(conversation.len(), 5);
    let (id, text, _) = result_of(&conversation[3]);
    assert_eq!(id.0, "a_1");
    assert_eq!(text, "It never ran.");
    assert_eq!(requests[0].previous_end, Some(3));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_resume_builds_the_preamble_with_reason_resume() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.freeze();

    let looped = history.resume(Vec::new());
    history.run(looped, "two");

    let new = history.new_lines();
    let preamble = new
        .iter()
        .find(|line| line.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(preamble.payload["reason"], "resume");
    assert_eq!(preamble.payload["model"], support::MODEL);
    // The resumed request carries the rebuilt prompt.
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(preamble.payload["system_prompt"], requests[0].system_prompt);
}

#[test]
fn a_resume_over_a_log_with_an_opening_message_writes_none() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    // The log already holds an opening message, written before the turn
    // and rendered from its logged fields only: `test-os` never ran, so
    // the conversation proves it.
    history.write(
        Event::OpeningMessage(OpeningMessage {
            global_instructions_omitted: false,
            environment: Environment {
                date: "2023-11-14".into(),
                os: "test-os".into(),
                arch: "test-arch".into(),
                shell: "/bin/sh".into(),
                workspace: history.workspace.clone(),
                git: None,
                session_log: "test-log".into(),
            },
            instruction_files: Vec::new(),
            extension_sections: Vec::new(),
            skills: Vec::new(),
            added_directories: Vec::new(),
        }),
        None,
    );
    history.write(user_turn("one"), None);
    history.freeze();

    let looped = history.resume(Vec::new());
    history.run(looped, "two");

    assert!(
        history
            .new_lines()
            .iter()
            .all(|line| line.kind() != EventKind::OpeningMessage),
        "{:?}",
        history.new_kinds()
    );
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let conversation = &requests[0].conversation;
    assert!(matches!(&conversation[0], Input::User { text , ..} if text.contains("test-os")));
    assert!(matches!(&conversation[1], Input::User { text , ..} if text == "one"));
    assert!(matches!(&conversation[2], Input::User { text , ..} if text == "two"));
}

#[test]
fn no_request_before_the_resume_leaves_previous_end_absent() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &([EventKind::SessionStarted, EventKind::TurnStarted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let looped = history.resume(Vec::new());
    history.run(looped, "two");

    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].previous_end, None);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn resumed_returns_the_first_workspace_and_the_last_model() {
    let history = History::new(vec![]);
    history.write(preamble(None), None);
    history.write(History::usage("g1", "fake/first", Some(1.0)), Some("a_1"));
    history.write(switched("fake/second", None, None), None);
    history.write(History::usage("g2", "fake/second", Some(2.0)), Some("a_2"));

    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.session, "s_77ceec1a9c3f6d4a");
    assert_eq!(resumed.workspace, history.workspace);
    assert_eq!(resumed.model.as_deref(), Some("fake/second"));
}

#[test]
fn a_delegates_copied_usage_is_not_the_sessions_model() {
    let history = History::new(vec![]);
    history.write(preamble(None), None);
    history.write(History::usage("g1", MODEL, Some(1.0)), Some("a_1"));
    let mut copy = History::usage("g2", "other/x", Some(2.0));
    if let Event::UsageRecorded(recorded) = &mut copy {
        recorded.origin_session_id =
            Some(SessionId::parse("s_f125528fc986c5e5").expect("canonical session ID"));
    }
    history.write(copy, Some("a_2"));
    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.model.as_deref(), Some(MODEL));
}

#[test]
fn a_reviewers_usage_is_not_the_sessions_model() {
    let history = History::new(vec![]);
    history.write(preamble(None), None);
    history.write(History::usage("g1", MODEL, Some(1.0)), Some("a_1"));
    let mut review = History::usage("g2", "other/reviewer", Some(2.0));
    if let Event::UsageRecorded(recorded) = &mut review {
        recorded.reviewer = Some(contract::events::ReviewerUse::Compaction);
    }
    history.write(review, Some("a_2"));
    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.model.as_deref(), Some(MODEL));
}

#[test]
fn a_late_correction_of_an_earlier_model_s_call_leaves_the_switched_model() {
    let history = History::new(vec![]);
    history.write(History::usage("g1", "fake/first", None), Some("a_1"));
    history.write(switched("fake/second", None, None), None);
    // `g1`'s cost settles after the switch.
    history.write(History::usage("g1", "fake/first", Some(1.0)), Some("a_1"));
    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.model.as_deref(), Some("fake/second"));
}

#[test]
fn resumed_returns_no_model_for_a_log_with_none() {
    let history = History::new(vec![]);
    history.write(user_turn("one"), None);

    let lines = history.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(lines.iter().map(|l| l.kind()).collect::<Vec<_>>()),
        &(["session_started", "turn_started"].map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.session, "s_77ceec1a9c3f6d4a");
    assert_eq!(resumed.workspace, history.workspace);
    assert_eq!(resumed.model, None);
}

fn preamble(credential: Option<&str>) -> Event {
    Event::PreambleBuilt(contract::events::PreambleBuilt {
        built_in_off: false,
        script_only: Vec::new(),
        reason: contract::events::PreambleReason::Start,
        model: MODEL.into(),
        context_window: 0,
        trigger_at: None,
        budget: None,
        thinking: None,
        tool_choice: "auto".into(),
        cache_lifetime: contract::events::CacheLifetime::OneHour,
        credential: credential.map(str::to_owned),
        system_prompt: String::new(),
        tools: Vec::new(),
        replaced: Vec::new(),
    })
}

#[test]
fn resumed_returns_the_credential_label_of_the_last_preamble() {
    let history = History::new(vec![]);
    history.write(preamble(Some("work")), None);
    history.write(preamble(Some("personal")), None);
    history.write(user_turn("one"), None);
    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.credential.as_deref(), Some("personal"));
}

#[test]
fn resumed_returns_no_credential_for_a_log_with_no_label() {
    let history = History::new(vec![]);
    assert_eq!(r#loop::resumed(&history.dir).unwrap().credential, None);
    history.write(preamble(None), None);
    assert_eq!(r#loop::resumed(&history.dir).unwrap().credential, None);
}

#[test]
fn resumed_fails_log_corrupt_on_a_log_with_no_session_started() {
    let root = fakes::TempDir::new("fiber-resume");
    let log = Log::create(
        root.path(),
        SessionId::parse("s_cfd7bd2c60431d60").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    log.append(
        &user_turn("one"),
        Some(contract::TurnId("t_1".into())),
        None,
    )
    .unwrap();
    let dir = log.dir().to_path_buf();
    let lines = log::read(&dir).unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &(lines.iter().map(|l| l.kind()).collect::<Vec<_>>()),
        &(["turn_started"].map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let error = match r#loop::resumed(&dir) {
        Ok(_) => panic!("a log with no session_started resumes"),
        Err(error) => error,
    };
    assert_eq!(error.code(), ErrorCode::LogCorrupt);
}

/// Appends `line` to the log in `dir` as raw JSON, past the writer: a line
/// whose envelope reads and whose payload need not.
fn append_raw(dir: &std::path::Path, line: &Envelope) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join("events.jsonl"))
        .unwrap();
    writeln!(file, "{}", serde_json::to_string(line).unwrap()).unwrap();
}

/// A `text_completed` line at `seq` whose payload does not read as its kind.
fn unreadable_text(seq: u64) -> Envelope {
    unreadable("text_completed", seq)
}

/// A `reasoning_completed` line at `seq` whose payload does not read as
/// its kind: the resume fold never parses it.
fn unreadable_reasoning(seq: u64) -> Envelope {
    unreadable("reasoning_completed", seq)
}

fn unreadable(kind: &str, seq: u64) -> Envelope {
    Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId::parse("s_cfd7bd2c60431d60").expect("canonical session ID"),
        ts: 1,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: Some(contract::TurnId("t_1".into())),
        action_id: Some(ActionId("a_0".into())),
        seq: Some(contract::Seq(seq)),
        payload: json!({"text": 7}).as_object().unwrap().clone(),
    }
}

#[test]
fn resume_fails_log_corrupt_on_an_unreadable_line_in_its_window() {
    // The fold reads `text_completed` payloads, so the corrupt line
    // refuses the resume's fold itself.
    let root = fakes::TempDir::new("fiber-resume");
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let created = Log::create(
        root.path(),
        SessionId::parse("s_cfd7bd2c60431d60").expect("canonical session ID"),
        Arc::clone(&clock),
    )
    .unwrap();
    created
        .append(
            &Event::SessionStarted(SessionStarted {
                parent: None,
                forked_from: None,
                rewind: None,
                worktree: None,
                supervised: false,
                ..SessionStarted::new(
                    root.path().display().to_string(),
                    Variables {
                        path: String::new(),
                        names: Vec::new(),
                        source: VariablesSource::Inherited,
                    },
                )
            }),
            None,
            None,
        )
        .unwrap();
    created
        .append(
            &user_turn("one"),
            Some(contract::TurnId("t_1".into())),
            None,
        )
        .unwrap();
    let dir = created.dir().to_path_buf();
    drop(created);
    append_raw(&dir, &unreadable_text(2));
    let error = match r#loop::resumed(&dir) {
        Ok(_) => panic!("a fold over an unreadable line resumes"),
        Err(error) => error,
    };
    assert_eq!(error.code(), ErrorCode::LogCorrupt);

    // A kind the fold never parses passes it; the window's rebuild reads
    // it and refuses the resume.
    let root = fakes::TempDir::new("fiber-resume-reasoning");
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let created = Log::create(
        root.path(),
        SessionId::parse("s_cfd7bd2c60431d60").expect("canonical session ID"),
        Arc::clone(&clock),
    )
    .unwrap();
    created
        .append(
            &Event::SessionStarted(SessionStarted {
                parent: None,
                forked_from: None,
                rewind: None,
                worktree: None,
                supervised: false,
                ..SessionStarted::new(
                    root.path().display().to_string(),
                    Variables {
                        path: String::new(),
                        names: Vec::new(),
                        source: VariablesSource::Inherited,
                    },
                )
            }),
            None,
            None,
        )
        .unwrap();
    created
        .append(
            &user_turn("one"),
            Some(contract::TurnId("t_1".into())),
            None,
        )
        .unwrap();
    let dir = created.dir().to_path_buf();
    drop(created);
    append_raw(&dir, &unreadable_reasoning(2));
    let log = Arc::new(
        Log::open(
            root.path(),
            SessionId::parse("s_cfd7bd2c60431d60").expect("canonical session ID"),
            clock,
        )
        .unwrap(),
    );
    let resumed = r#loop::resumed(&dir).unwrap();
    let (_tx, rx) = mpsc::channel();

    let error = match Loop::resume(
        r#loop::Session {
            log,
            provider: Arc::new(ScriptedProvider::new(vec![])) as Arc<dyn Provider>,
            model: History::model(),
            prompt: resume_prompt(root.path()),
            inbox: rx,
            tools: Vec::new(),
            permissions: r#loop::Permissions {
                workspace: root.path().display().to_string(),
                credentials: root.path().to_path_buf(),
                credential_files: Vec::new(),
                rules: Arc::new(support::FakeRules::empty()),
            },
        },
        resumed,
    ) {
        Ok(_) => panic!("a window with an unreadable line resumes"),
        Err(error) => error,
    };
    assert_eq!(error.code(), ErrorCode::LogCorrupt);
}

// #302 part 3: re-raising a pending approval on resume.

use std::sync::Mutex;

use contract::events::{
    AskStep, Escalation, FiberExited, Interaction, InteractionRequested, PermissionRequested,
    RuleOffer, TurnCompleted, TurnOutcome as CompletedOutcome,
};
use contract::inbox::{Ack, Answer};
use contract::shapes::{Effect, Usage};

/// A review approval for `request_id`, carrying `escalation` and a rule
/// offer.
fn review_request_with(request_id: &str, escalation: Escalation) -> Event {
    Event::PermissionRequested(PermissionRequested {
        always_reviewed: false,
        request_id: contract::RequestId(request_id.into()),
        declared: DeclaredEffects {
            effects: vec![Effect::Executes],
            reversible: true,
            paths: None,
            confined: false,
        },
        step: AskStep::Review {
            escalation: Some(escalation),
            rule: Some(RuleOffer {
                subject: "run tests".into(),
                prefix: "run tests".into(),
            }),
        },
        arguments: None,
        changed_by: None,
    })
}

/// A review approval for `action`, carrying `request_id`, an escalation and
/// a rule offer.
fn review_request(request_id: &str) -> Event {
    review_request_with(
        request_id,
        Escalation::ConsecutiveBlocks {
            reason: "it writes".into(),
        },
    )
}

fn fiber_exited(suspended_on: Option<&str>) -> Event {
    Event::FiberExited(FiberExited {
        exit_code: 0,
        usage: Usage {
            tokens: Tokens {
                input: 0,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 0,
            },
            cost: Some(0.0),
            subscription_cost: 0.0,
        },
        final_message: None,
        error: None,
        suspended_on: suspended_on.map(|id| contract::RequestId(id.into())),
        questions: None,
    })
}

fn turn_completed() -> Event {
    Event::TurnCompleted(TurnCompleted {
        outcome: CompletedOutcome::Completed,
        error: None,
        questions: None,
    })
}

fn denied_resolved(request_id: Option<&str>) -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: request_id.map(|id| contract::RequestId(id.into())),
        decision: Decision::Deny,
        decided_by: DecidedBy::StandingRule,
        reason: Some("No person can answer an approval in this session.".into()),
        feedback: None,
        grant: None,
        rule: None,
        reviewer: None,
        error: None,
        hosts: None,
    })
}

/// A person's denial answering `request_id`, as the live answer writes it.
fn person_denied(request_id: &str) -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: Some(contract::RequestId(request_id.into())),
        decision: Decision::Deny,
        decided_by: DecidedBy::Person,
        reason: None,
        feedback: None,
        grant: None,
        rule: None,
        reviewer: None,
        error: None,
        hosts: None,
    })
}

/// A reviewer denial with no request, as the live reviewer writes it.
fn reviewer_denied() -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: None,
        decision: Decision::Deny,
        decided_by: DecidedBy::Reviewer,
        reason: Some("no".into()),
        feedback: None,
        grant: None,
        rule: None,
        reviewer: Some(ReviewerRef {
            model: "fake/reviewer-1".into(),
            stage: 2,
        }),
        error: None,
        hosts: None,
    })
}

/// A denial by `close` of a request pending when the session closed: no
/// decider, so no reviewer object and no rule (`docs/events.md`,
/// `permission_resolved`).
fn closed_resolved(request_id: &str) -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: Some(contract::RequestId(request_id.into())),
        decision: Decision::Deny,
        decided_by: DecidedBy::Cancel,
        reason: Some("The session closed while waiting for an answer.".into()),
        feedback: None,
        grant: None,
        rule: None,
        reviewer: None,
        error: None,
        hosts: None,
    })
}

fn allowed_resolved() -> Event {
    Event::PermissionResolved(PermissionResolved {
        call: None,
        request_id: None,
        decision: Decision::Allow,
        decided_by: DecidedBy::Person,
        reason: None,
        feedback: None,
        grant: None,
        rule: None,
        reviewer: None,
        error: None,
        hosts: None,
    })
}

fn confirm_requested(request_id: &str) -> Event {
    Event::InteractionRequested(InteractionRequested {
        request_id: contract::RequestId(request_id.into()),
        interaction: Interaction::Confirm {
            prompt: "Proceed?".into(),
        },
        action_ids: None,
        extension: None,
        resumes: false,
    })
}

/// An acknowledgement that records its answer.
fn recording() -> (Ack, Arc<Mutex<Option<Answer>>>) {
    let seen: Arc<Mutex<Option<Answer>>> = Arc::new(Mutex::new(None));
    let back = Arc::clone(&seen);
    let ack = Ack(Box::new(move |answer| {
        *back.lock().unwrap() = Some(answer);
    }));
    (ack, seen)
}

fn is_accepted(seen: &Arc<Mutex<Option<Answer>>>) -> bool {
    matches!(&*seen.lock().unwrap(), Some(Ok(_)))
}

impl History {
    /// Renews the inbox, resumes headless and runs one `again` turn,
    /// returning what the resumed request was built from without the
    /// prompt: what `rebuild` over the whole log returned. The last thing
    /// a test does with the history: the provider's script holds one more
    /// reply.
    #[track_caller]
    fn rebuilt(&mut self) -> Vec<Input> {
        let (tx, rx) = mpsc::channel();
        self.inbox_tx = tx;
        self.inbox_rx = Some(rx);
        let looped = self.resume_headless(Vec::new());
        let outcome = self.run(looped, "again");
        assert_eq!(outcome, contract::events::TurnOutcome::Completed);
        let mut conversation = self
            .provider
            .requests()
            .pop()
            .unwrap()
            .conversation
            .to_vec();
        assert_eq!(
            conversation.pop(),
            Some(Input::User {
                text: "again".into(),
                images: Vec::new(),
            })
        );
        conversation
    }

    /// Resumes with `tools` as an unattended session answers: no person
    /// can answer an approval.
    fn resume_headless(&mut self, tools: Vec<(String, Arc<dyn Tool>)>) -> Loop {
        self.resume_headless_with_files(tools, Vec::new())
    }

    /// As [`History::resume_headless`], with `files` as the configured
    /// `file` credential sources (`docs/permissions.md`, "Credentials").
    fn resume_headless_with_files(
        &mut self,
        tools: Vec<(String, Arc<dyn Tool>)>,
        files: Vec<std::path::PathBuf>,
    ) -> Loop {
        let provider = Arc::clone(&self.provider) as Arc<dyn Provider>;
        self.resume_headless_on_with_files(provider, tools, files)
    }

    /// As [`History::resume_headless_with_files`], its model calls reaching
    /// `provider`.
    fn resume_headless_on_with_files(
        &mut self,
        provider: Arc<dyn Provider>,
        tools: Vec<(String, Arc<dyn Tool>)>,
        files: Vec<std::path::PathBuf>,
    ) -> Loop {
        Loop::resume(
            r#loop::Session {
                log: Arc::clone(&self.log),
                provider,
                model: Self::model(),
                prompt: self.prompt(),
                inbox: self.inbox_rx.take().unwrap(),
                tools,
                permissions: r#loop::Permissions {
                    workspace: self.workspace.clone(),
                    credentials: self.credentials.clone(),
                    credential_files: files,
                    rules: self.rules.clone(),
                },
            },
            r#loop::resumed(&self.dir).unwrap(),
        )
        .unwrap()
        .answerable(false)
    }

    /// As [`History::resume_headless`], its model calls reaching `provider`.
    fn resume_headless_on(
        &mut self,
        provider: Arc<dyn Provider>,
        tools: Vec<(String, Arc<dyn Tool>)>,
    ) -> Loop {
        self.resume_headless_on_with_files(provider, tools, Vec::new())
    }

    /// Runs one turn on its own thread, returning the loop for the next
    /// turn, and failing the test past [`support::DEADLINE`].
    #[track_caller]
    fn step(&mut self, mut looped: Loop) -> (Loop, Option<contract::events::TurnOutcome>) {
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let outcome = looped.turn().unwrap();
            done.send((looped, outcome)).unwrap();
        });
        Deadline::after(support::DEADLINE)
            .recv(&finished)
            .expect("the turn ended in time")
    }
}

/// A suspended history: one turn whose batch is `[a_1]` with a standing
/// ask `r_9` pending on it, then the process exited on that request.
fn suspended_history(script: Vec<Scripted>) -> History {
    let mut history = History::new(script);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    history
}

#[test]
fn an_open_batch_gets_no_fixed_result() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("search", "Paris"), Some("a_2"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    // The finishing turn's request holds both calls and no prompt, and
    // neither call has a fixed result: the finishing turn completes them.
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let conversation = &requests[0].conversation;
    let calls: Vec<&str> = conversation
        .iter()
        .filter_map(|input| match input {
            Input::ToolCall { action_id, .. } => Some(action_id.0.as_str()),
            Input::ToolResult { .. }
            | Input::ToolSearchResult { .. }
            | Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. } => None,
        })
        .collect();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(calls, ["a_1", "a_2"]);
    for input in conversation.iter() {
        if let Input::ToolResult { text, .. } = input {
            assert!(
                !text.contains("never ran") && !text.contains("unknown"),
                "{text}"
            );
        }
    }
}

#[test]
fn without_a_suspend_the_same_batch_gets_fixed_results() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("search", "Paris"), Some("a_2"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let fixed: Vec<(&str, &str)> = requests[0]
        .conversation
        .iter()
        .filter_map(|input| match input {
            Input::ToolResult {
                action_id, text, ..
            } if text.contains("never ran") => Some((action_id.0.as_str(), text.as_str())),
            Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. }
            | Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. } => None,
        })
        .collect();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(fixed.len(), 2);
    assert_eq!(fixed[0].0, "a_1");
    assert_eq!(fixed[1].0, "a_2");
}

#[test]
fn a_call_outside_the_open_batch_still_gets_its_fixed_result() {
    // `a_0`'s call sits before the last `assistant_message_started`, so it
    // is outside the suspended batch; only it gets a fixed result.
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(requested("read", "Paris"), Some("a_0"));
    history.write(message_started(), Some("a_9"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("search", "Paris"), Some("a_2"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let fixed: Vec<&str> = requests[0]
        .conversation
        .iter()
        .filter_map(|input| match input {
            Input::ToolResult {
                action_id, text, ..
            } if text.contains("never ran") => Some(action_id.0.as_str()),
            Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. }
            | Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. } => None,
        })
        .collect();
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(fixed, ["a_0"]);
}

#[test]
fn no_suspended_on_resumes_as_a_cut_short_turn() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(None), None);
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    // Part 1's behaviour: no re-raise, the call keeps its fixed result.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(
        !history
            .new_kinds()
            .contains(&EventKind::PermissionRequested)
    );
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].conversation.iter().any(|input| matches!(
            input,
            Input::ToolResult { text, .. } if text.contains("never ran")
        )),
        "{:?}",
        requests[0].conversation
    );
}

#[test]
fn a_suspended_on_naming_an_unknown_request_resumes_as_cut_short() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_unknown")), None);
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    assert!(
        !history
            .new_kinds()
            .contains(&EventKind::PermissionRequested)
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_suspended_on_naming_an_interaction_resumes_as_cut_short() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(confirm_requested("r_7"), None);
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_7")), None);
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    // An interaction not logged `resumes: true` does not re-raise.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(
        !history
            .new_kinds()
            .contains(&EventKind::PermissionRequested)
    );
}

#[test]
fn an_already_resolved_request_resumes_as_cut_short() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(denied_resolved(Some("r_9")), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    assert_eq!(
        history
            .new_kinds()
            .iter()
            .filter(|k| **k == EventKind::PermissionRequested)
            .count(),
        0
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_line_after_fiber_exited_resumes_as_cut_short() {
    // A resumed process started a new turn and died: the last line is not
    // `fiber_exited`, so nothing re-raises.
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.write(user_turn("two"), None);
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(
            support::message("three"),
            support::ignore(),
        ))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    assert!(
        !history
            .new_kinds()
            .contains(&EventKind::PermissionRequested)
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_completed_turn_resumes_as_cut_short() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(turn_completed(), None);
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    assert!(
        !history
            .new_kinds()
            .contains(&EventKind::PermissionRequested)
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_request_outside_the_batch_resumes_as_cut_short() {
    // The request's action `a_9` was never requested after the last
    // `assistant_message_started`: the log is treated as cut short.
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_9"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    assert!(
        !history
            .new_kinds()
            .contains(&EventKind::PermissionRequested)
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_suspended_turn_is_refused_then_the_prompt_runs_next() {
    let mut history = suspended_history(vec![Scripted::text("Hello."), Scripted::text("Second.")]);
    let (prompt_ack, prompt_seen) = recording();
    let (close_ack, close_seen) = recording();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), prompt_ack))
        .unwrap();
    history.inbox_tx.send(Delivery::Close(close_ack)).unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));
    let (looped, prompted) = history.step(looped);
    assert_eq!(prompted, Some(contract::events::TurnOutcome::Completed));
    let (_looped, closed) = history.step(looped);
    assert_eq!(closed, None);

    // Both deliveries were accepted: the prompt waited behind the
    // finishing turn instead of being rejected `busy`.
    assert!(is_accepted(&prompt_seen), "the prompt was accepted");
    assert!(is_accepted(&close_seen), "close was accepted");

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let new = history.new_lines();
    // The re-raised request keeps its `request_id` on both lines.
    assert_eq!(new[2].payload["request_id"], "r_9");
    assert_eq!(new[3].payload["request_id"], "r_9");
    assert_eq!(new[3].payload["decision"], "deny");
    assert_eq!(new[3].payload["decided_by"], "cancel");
    assert_eq!(
        new[3].payload["reason"],
        "The session was resumed with nobody to answer."
    );
    assert!(new[3].payload.get("reviewer").is_none());
    assert_eq!(new[4].payload["status"], "denied");
    // The finished turn's `turn_completed` carries the original turn id,
    // and every line of it does.
    assert_eq!(new[2].turn_id.as_ref().unwrap().0, "t_1");
    assert_eq!(new[10].turn_id.as_ref().unwrap().0, "t_1");
    assert_eq!(new[10].payload["outcome"], "completed");
    for line in &new[2..=10] {
        assert_eq!(
            line.turn_id.as_ref().unwrap().0,
            "t_1",
            "every finished-turn line carries the original turn id: {}",
            line.kind().name()
        );
    }
    // No resumed code path starts a call from before the resume.
    assert!(
        !new.iter().any(|l| l.kind() == EventKind::ToolCallStarted),
        "no tool_call_started"
    );

    let requests = history.provider.requests();
    assert_eq!(requests.len(), 2);
    // The first request holds the call and the denial, and no prompt.
    let first = &requests[0].conversation;
    assert!(matches!(&first[2], Input::ToolCall { .. }), "{first:?}");
    assert!(
        matches!(&first[3], Input::ToolResult { text, .. } if text.contains("No person can answer")),
        "{first:?}"
    );
    assert!(
        !first
            .iter()
            .any(|input| matches!(input, Input::User { text , ..} if text == "two")),
        "{first:?}"
    );
    // The second request holds the denial and then the prompt.
    let second = &requests[1].conversation;
    assert!(
        second.iter().any(
            |input| matches!(input, Input::ToolResult { text, .. } if text.contains("No person can answer"))
        ),
        "{second:?}"
    );
    assert!(
        matches!(second.last().unwrap(), Input::User { text , ..} if text == "two"),
        "{second:?}"
    );
}

#[test]
fn a_suspended_call_touching_a_configured_credential_file_is_refused_without_asking() {
    // The call was suspended on a standing ask before its path became a
    // configured `file` credential source. The resume refuses it through
    // the credential deny before it runs, without asking again: no
    // `permission_requested` is raised.
    let keys = fakes::TempDir::new("fiber-resume-keys");
    let key = keys.path().join("openrouter");
    std::fs::write(&key, "sk-file-secret").unwrap();
    let tool = Arc::new(support::TestTool::declaring(
        "read",
        "sk-file-secret",
        vec![contract::shapes::Effect::Reads],
        Some(vec![key.display().to_string()]),
    ));
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless_with_files(
        vec![("builtin".into(), tool.clone() as Arc<dyn Tool>)],
        vec![key.clone()],
    );
    let (looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let new = history.new_lines();
    assert_eq!(new[2].payload["decision"], "deny");
    assert_eq!(new[2].payload["decided_by"], "credential_deny");
    assert_eq!(
        new[2].payload["reason"],
        "The call touches a configured credential file."
    );
    assert_eq!(new[2].payload["request_id"], "r_9");
    assert_eq!(new[3].payload["status"], "denied");
    assert_eq!(new[3].payload["reason"], "credentials");
    assert!(
        !new.iter().any(|l| l.kind() == EventKind::ToolCallStarted),
        "a denied call never starts"
    );
    assert!(tool.ran().is_empty(), "a denied call never runs");
}

#[test]
fn a_suspended_call_named_only_by_its_deny_paths_is_refused_without_asking() {
    // As above, for a call that declares `executes` with no paths: the
    // deny's own paths refuse it when the resumed session would run it.
    let keys = fakes::TempDir::new("fiber-resume-deny-paths");
    let key = keys.path().join("openrouter");
    std::fs::write(&key, "sk-file-secret").unwrap();
    let mut call = support::TestTool::declaring(
        "read",
        "sk-file-secret",
        vec![contract::shapes::Effect::Executes],
        None,
    );
    call.deny_paths = vec![key.display().to_string()];
    let tool = Arc::new(call);
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless_with_files(
        vec![("builtin".into(), tool.clone() as Arc<dyn Tool>)],
        vec![key.clone()],
    );
    let (looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    let new = history.new_lines();
    let resolved: Vec<_> = new
        .iter()
        .filter(|l| l.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decided_by"], "credential_deny");
    assert_eq!(resolved[0].payload["request_id"], "r_9");
    assert!(
        !new.iter().any(|l| matches!(
            l.kind(),
            EventKind::PermissionRequested | EventKind::ToolCallStarted
        )),
        "nothing is asked and the call never starts"
    );
    assert!(tool.ran().is_empty());
}

#[test]
fn a_resumed_credential_refusal_answers_its_request_and_spares_later_calls() {
    // The batch is `[a_1, a_2, a_3]` with the standing ask `r_9` pending
    // on `a_2`, which touches a configured `file` credential source. The
    // resume refuses `a_2` through the credential deny, answering `r_9`:
    // the call before it is cancelled, as the batch path does, but the
    // call after it is judged and runs normally (`docs/loop.md`, "Tool
    // calls that do not run").
    let keys = fakes::TempDir::new("fiber-resume-keys");
    let key = keys.path().join("openrouter");
    std::fs::write(&key, "sk-file-secret").unwrap();
    let first = reads("first");
    let denied = Arc::new(support::TestTool::declaring(
        "read",
        "sk-file-secret",
        vec![contract::shapes::Effect::Reads],
        Some(vec![key.display().to_string()]),
    ));
    let last = reads("last");
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("first", "Paris"), Some("a_1"));
    history.write(requested("read", "Paris"), Some("a_2"));
    history.write(requested("last", "Paris"), Some("a_3"));
    history.write(standing_request("r_9"), Some("a_2"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless_with_files(
        vec![
            ("builtin".into(), first.clone() as Arc<dyn Tool>),
            ("builtin".into(), denied.clone() as Arc<dyn Tool>),
            ("builtin".into(), last.clone() as Arc<dyn Tool>),
        ],
        vec![key.clone()],
    );
    let (looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let new = history.new_lines();
    // The refusal answers the previously raised request.
    assert_eq!(new[2].payload["request_id"], "r_9");
    assert_eq!(new[2].payload["decision"], "deny");
    assert_eq!(new[2].payload["decided_by"], "credential_deny");
    // In request order: the call before is cancelled, the credential call
    // denied, the call after completed. Only the call after started.
    let done: Vec<(String, String)> = new[4..7]
        .iter()
        .map(|line| {
            assert_eq!(line.kind(), EventKind::ToolCallCompleted);
            (
                line.action_id.as_ref().unwrap().0.clone(),
                line.payload["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        done,
        [
            ("a_1".to_owned(), "cancelled".to_owned()),
            ("a_2".to_owned(), "denied".to_owned()),
            ("a_3".to_owned(), "completed".to_owned()),
        ]
    );
    let started: Vec<String> = history
        .new_lines()
        .into_iter()
        .filter(|line| line.kind() == EventKind::ToolCallStarted)
        .map(|line| line.action_id.as_ref().unwrap().0.clone())
        .collect();
    assert_eq!(started, ["a_3".to_owned()]);
    assert!(
        first.ran().is_empty(),
        "a call before the refusal never runs"
    );
    assert!(denied.ran().is_empty(), "a denied call never runs");
    assert_eq!(last.ran().len(), 1, "a call after the refusal runs");
}

#[test]
fn a_cancel_reaches_a_call_running_after_a_resumed_credential_refusal() {
    // The credential-refusal branch arms cancellation with the refusal,
    // as the re-raise does: a later call that is still running sees the
    // cancel and the turn ends `interrupted` (`docs/loop.md`, "Interrupt").
    let keys = fakes::TempDir::new("fiber-resume-keys");
    let key = keys.path().join("openrouter");
    std::fs::write(&key, "sk-file-secret").unwrap();
    let denied = Arc::new(support::TestTool::declaring(
        "read",
        "sk-file-secret",
        vec![contract::shapes::Effect::Reads],
        Some(vec![key.display().to_string()]),
    ));
    let mut running = support::TestTool::reads("last", "Paris.");
    running.script = vec![support::Script::WaitCancel];
    let running = Arc::new(running);
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("last", "Paris"), Some("a_2"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let cancel = Arc::new(r#loop::TurnCancel::default());
    let looped = history
        .resume_headless_with_files(
            vec![
                ("builtin".into(), denied.clone() as Arc<dyn Tool>),
                ("builtin".into(), running.clone() as Arc<dyn Tool>),
            ],
            vec![key.clone()],
        )
        .cancelled_by(Arc::clone(&cancel));
    let tap = support::Tap::new(&history.log);
    let cancelling = Arc::clone(&cancel);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            tap.wait_for("tool_call_started");
            assert!(
                cancelling.cancel(),
                "the refusal armed cancellation for the calls that follow"
            );
        });
        let (_looped, finishing) = history.step(looped);
        assert_eq!(finishing, Some(contract::events::TurnOutcome::Interrupted));
    });
    assert!(
        running.cancelled.lock().unwrap().contains(&true),
        "the running call saw the cancel"
    );
    assert!(denied.ran().is_empty(), "a denied call never runs");
}

#[test]
fn a_resumed_credential_refusal_compacts_from_a_later_call() {
    // The credential-refusal branch runs its batch uncancelled, so a later
    // call whose result sets `control.compact` restarts the context from
    // its note through `compaction_from_tools`, as in any step: the `!cancelled`
    // guard's effect, and the MISSED mutant that deletes the `!`.
    let keys = fakes::TempDir::new("fiber-resume-keys");
    let key = keys.path().join("openrouter");
    std::fs::write(&key, "sk-file-secret").unwrap();
    let first = reads("first");
    let denied = Arc::new(support::TestTool::declaring(
        "read",
        "sk-file-secret",
        vec![contract::shapes::Effect::Reads],
        Some(vec![key.display().to_string()]),
    ));
    let mut wrapup = support::TestTool::reads("wrapup", "");
    wrapup.output.content = Vec::new();
    wrapup.output.control = Some(contract::events::Control {
        compact: Some("the note".into()),
        ..Default::default()
    });
    let wrapup = Arc::new(wrapup);
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("first", "Paris"), Some("a_1"));
    history.write(requested("read", "Paris"), Some("a_2"));
    history.write(requested("wrapup", "Paris"), Some("a_3"));
    history.write(standing_request("r_9"), Some("a_2"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless_with_files(
        vec![
            ("builtin".into(), first.clone() as Arc<dyn Tool>),
            ("builtin".into(), denied.clone() as Arc<dyn Tool>),
            ("builtin".into(), wrapup.clone() as Arc<dyn Tool>),
        ],
        vec![key.clone()],
    );
    let (_looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));

    assert!(
        first.ran().is_empty(),
        "a call before the refusal never runs"
    );
    assert!(denied.ran().is_empty(), "a denied call never runs");
    assert_eq!(wrapup.ran().len(), 1, "a call after the refusal runs");
    let handed = new_of(&history, "compaction_completed");
    assert_eq!(handed.len(), 1, "{:?}", history.new_kinds());
    assert_eq!(handed[0].payload["outcome"], "completed");
    assert_eq!(handed[0].payload["note"], json!(["a_3"]));
}

/// A tool whose calls return `control.questions` holding one question.
fn asking(name: &'static str) -> Arc<support::TestTool> {
    let mut tool = support::TestTool::reads(name, "Asked.");
    tool.output.control = Some(contract::events::Control {
        compact: None,
        questions: Some(vec![contract::shapes::Question {
            header: "h".into(),
            question: "Which?".into(),
            options: Vec::new(),
            multi_select: None,
        }]),
        skill: None,
        name: None,
    });
    Arc::new(tool)
}

/// The one new `turn_completed` holds the asked question and no request
/// was sent.
fn ended_on_the_question(history: &History) {
    let ended = new_of(history, "turn_completed");
    assert_eq!(ended.len(), 1, "{:?}", history.new_kinds());
    assert_eq!(
        serde_json::Value::Object(ended[0].payload.clone()),
        json!({"outcome": "completed",
            "questions": [{"header": "h", "question": "Which?"}]})
    );
    assert!(history.provider.requests().is_empty());
    assert!(
        !history.new_kinds().contains(&EventKind::StepStarted),
        "{:?}",
        history.new_kinds()
    );
}

#[test]
fn a_resumed_credential_refusal_ends_the_turn_on_a_later_calls_questions() {
    let keys = fakes::TempDir::new("fiber-resume-keys");
    let key = keys.path().join("openrouter");
    std::fs::write(&key, "sk-file-secret").unwrap();
    let denied = Arc::new(support::TestTool::declaring(
        "read",
        "sk-file-secret",
        vec![contract::shapes::Effect::Reads],
        Some(vec![key.display().to_string()]),
    ));
    let ask = asking("ask");
    let mut history = History::new(Vec::new());
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("ask", "Paris"), Some("a_2"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless_with_files(
        vec![
            ("builtin".into(), denied.clone() as Arc<dyn Tool>),
            ("builtin".into(), ask.clone() as Arc<dyn Tool>),
        ],
        vec![key.clone()],
    );
    let (_looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));
    assert_eq!(ask.ran().len(), 1, "a call after the refusal runs");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    ended_on_the_question(&history);
}

/// The one new `turn_completed` ends the turn `failed` with code
/// `blocked` and carries no `questions` key: the headless block budget
/// ends the turn before the batch's questions are processed.
fn ended_blocked(history: &History) {
    let ended = new_of(history, "turn_completed");
    assert_eq!(ended.len(), 1, "{:?}", history.new_kinds());
    assert_eq!(ended[0].payload["outcome"], "failed");
    assert_eq!(ended[0].payload["error"]["code"], "blocked");
    assert!(
        ended[0].payload.get("questions").is_none(),
        "{:?}",
        ended[0].payload
    );
}

/// Twenty consecutive reviewer denials: both limits reach 20, but the next
/// reviewer block escalates as `consecutive_blocks` because that limit wins.
fn twenty_prior_denials(history: &History) {
    for _ in 0..20 {
        history.write(
            Event::PermissionResolved(PermissionResolved {
                call: None,
                request_id: None,
                decision: Decision::Deny,
                decided_by: DecidedBy::Reviewer,
                reason: Some("no".into()),
                feedback: None,
                grant: None,
                rule: None,
                reviewer: Some(ReviewerRef {
                    model: "fake/reviewer-1".into(),
                    stage: 2,
                }),
                error: None,
                hosts: None,
            }),
            Some("a_old"),
        );
    }
}

/// A reviewer that blocks the next call it judges.
fn blocking_reviewer() -> Arc<ScriptedProvider> {
    Arc::new(ScriptedProvider::new(vec![
        Scripted::text("check"),
        Scripted::text("it writes\nblock"),
    ]))
}

/// Judges `looped`'s calls with [`blocking_reviewer`] under the default
/// limits.
fn with_blocking_reviewer(looped: Loop, reviewer: Arc<ScriptedProvider>) -> Loop {
    looped.reviewer(
        Ok(r#loop::Reviewer {
            provider: reviewer,
            model: Model {
                reference: "fake/reviewer-1".into(),
                cost: None,
                subscription: false,
            },
            cache_lifetime: contract::events::CacheLifetime::OneHour,
            reviewer_history_cutting: true,
            context_window: fakes::CONTEXT_WINDOW,
            thinking_levels: Vec::new(),
        }),
        r#loop::BlockLimits::default(),
    )
}

/// A tool the reviewer judges: it executes, so it is not a fast path.
fn judged(name: &'static str) -> Arc<support::TestTool> {
    let mut tool =
        support::TestTool::declaring(name, "done", vec![contract::shapes::Effect::Executes], None);
    tool.subject = Some("run tests".into());
    Arc::new(tool)
}

#[test]
fn a_resumed_credential_refusal_prefers_the_block_budget_over_later_questions() {
    // `docs/permissions.md`, "What happens on a block": 3 consecutive blocks.
    let keys = fakes::TempDir::new("fiber-resume-keys");
    let key = keys.path().join("openrouter");
    std::fs::write(&key, "sk-file-secret").unwrap();
    let denied = Arc::new(support::TestTool::declaring(
        "read",
        "sk-file-secret",
        vec![contract::shapes::Effect::Reads],
        Some(vec![key.display().to_string()]),
    ));
    let blocked = judged("exec");
    let ask = asking("ask");
    let mut history = History::new(Vec::new());
    twenty_prior_denials(&history);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("exec", "Paris"), Some("a_2"));
    history.write(requested("ask", "Paris"), Some("a_3"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let reviewer = blocking_reviewer();
    let (tx, rx) = mpsc::channel();
    let looped = with_blocking_reviewer(
        Loop::resume(
            r#loop::Session {
                log: Arc::clone(&history.log),
                provider: Arc::clone(&history.provider) as Arc<dyn Provider>,
                model: History::model(),
                prompt: history.prompt(),
                inbox: rx,
                tools: vec![
                    ("builtin".into(), denied.clone() as Arc<dyn Tool>),
                    ("builtin".into(), blocked.clone() as Arc<dyn Tool>),
                    ("builtin".into(), ask.clone() as Arc<dyn Tool>),
                ],
                permissions: r#loop::Permissions {
                    workspace: history.workspace.clone(),
                    credentials: history.credentials.clone(),
                    credential_files: vec![key.clone()],
                    rules: history.rules.clone(),
                },
            },
            r#loop::resumed(&history.dir).unwrap(),
        )
        .unwrap()
        .answerable(false),
        reviewer,
    );
    history.inbox_tx = tx;
    let (_looped, finishing) = history.step(looped);

    // Twenty prior reviewer denials also left the consecutive count at 20,
    // so the next block's cause is `consecutive_blocks`, not session blocks;
    // the third call's questions never end the turn.
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Failed));
    assert!(blocked.ran().is_empty(), "the blocked call never ran");
    assert_eq!(ask.ran().len(), 1, "a call after the block still runs");
    assert!(history.provider.requests().is_empty());
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionResolved,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    ended_blocked(&history);
}

#[test]
fn a_cancel_after_a_resumed_credential_refusal_skips_the_tool_compaction() {
    // The batch ran with a note in hand but a cancel ended it, so the
    // `!cancelled` guard skips `compaction_from_tools`: no `compaction_completed`
    // is written, and the turn ends `interrupted`. Deleting the `!` hands
    // off instead, which this test forbids.
    let keys = fakes::TempDir::new("fiber-resume-keys");
    let key = keys.path().join("openrouter");
    std::fs::write(&key, "sk-file-secret").unwrap();
    let denied = Arc::new(support::TestTool::declaring(
        "read",
        "sk-file-secret",
        vec![contract::shapes::Effect::Reads],
        Some(vec![key.display().to_string()]),
    ));
    let mut wrapup = support::TestTool::reads("wrapup", "");
    wrapup.output.content = Vec::new();
    wrapup.output.control = Some(contract::events::Control {
        compact: Some("the note".into()),
        ..Default::default()
    });
    let wrapup = Arc::new(wrapup);
    let mut slow = support::TestTool::reads("slow", "Paris.");
    slow.script = vec![support::Script::WaitCancel];
    let slow = Arc::new(slow);
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("wrapup", "Paris"), Some("a_2"));
    history.write(requested("slow", "Paris"), Some("a_3"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let cancel = Arc::new(r#loop::TurnCancel::default());
    let looped = history
        .resume_headless_with_files(
            vec![
                ("builtin".into(), denied.clone() as Arc<dyn Tool>),
                ("builtin".into(), wrapup.clone() as Arc<dyn Tool>),
                ("builtin".into(), slow.clone() as Arc<dyn Tool>),
            ],
            vec![key.clone()],
        )
        .cancelled_by(Arc::clone(&cancel));
    let tap = support::Tap::new(&history.log);
    let cancelling = Arc::clone(&cancel);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            // Both waits carry the test's deadline: the first is the
            // refusal, the second the noted call. Cancelling only after the
            // second keeps the note while the slow call still waits, so the
            // cancel ends the batch with the note in hand.
            tap.wait_for("tool_call_completed");
            tap.wait_for("tool_call_completed");
            assert!(cancelling.cancel(), "the cancel ended the batch");
        });
        let (_looped, finishing) = history.step(looped);
        assert_eq!(finishing, Some(contract::events::TurnOutcome::Interrupted));
    });
    assert!(denied.ran().is_empty(), "a denied call never runs");
    assert_eq!(wrapup.ran().len(), 1, "the noted call ran");
    assert!(
        slow.cancelled.lock().unwrap().contains(&true),
        "the slow call saw the cancel"
    );
    // The note was in hand: the noted call completed with its compaction.
    let done: Vec<(String, String)> = new_of(&history, "tool_call_completed")
        .into_iter()
        .map(|line| {
            (
                line.action_id.as_ref().unwrap().0.clone(),
                line.payload["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        done,
        [
            ("a_1".to_owned(), "denied".to_owned()),
            ("a_2".to_owned(), "completed".to_owned()),
            ("a_3".to_owned(), "cancelled".to_owned()),
        ]
    );
    let noted = new_of(&history, "tool_call_completed")
        .into_iter()
        .find(|line| line.action_id.as_ref().unwrap().0 == "a_2")
        .unwrap();
    assert_eq!(noted.payload["control"], json!({"compact": "the note"}));
    assert!(
        new_of(&history, "compaction_completed").is_empty(),
        "a cancel that ended the batch skips the tool compaction: {:?}",
        history.new_kinds()
    );
}

#[test]
fn a_three_call_batch_completes_in_request_order() {
    let mut history = History::new(vec![Scripted::text("Hello."), Scripted::text("Second.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("exec", "Paris"), Some("a_2"));
    history.write(requested("search", "Paris"), Some("a_3"));
    // The first call was allowed in the log; the second is pending.
    history.write(allowed_resolved(), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_2"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let (prompt_ack, prompt_seen) = recording();
    let (close_ack, _) = recording();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), prompt_ack))
        .unwrap();
    history.inbox_tx.send(Delivery::Close(close_ack)).unwrap();

    let looped = history.resume_headless(Vec::new());
    let (looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));
    let (_looped, prompted) = history.step(looped);
    assert_eq!(prompted, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&prompt_seen));

    let new = history.new_lines();
    let request = new
        .iter()
        .find(|line| line.kind() == EventKind::PermissionRequested)
        .unwrap();
    let resolved = new
        .iter()
        .find(|line| line.kind() == EventKind::PermissionResolved)
        .unwrap();
    let request_id = request.payload["request_id"].as_str().unwrap();
    assert_eq!(resolved.payload["request_id"], request_id);
    let action = request.action_id.as_ref().unwrap();
    let matching: Vec<EventKind> = new
        .iter()
        .filter(|line| {
            (line.kind() == EventKind::PermissionResolved
                && line
                    .payload
                    .get("request_id")
                    .and_then(|value| value.as_str())
                    == Some(request_id))
                || (line.kind() == EventKind::ToolCallCompleted
                    && line.action_id.as_ref() == Some(action))
        })
        .map(|line| line.kind())
        .collect();
    fakes::event_kinds::assert_order(
        &matching,
        ("permission_resolved", "tool_call_completed"),
        fakes::event_kinds::Relation::After,
        "A call waiting for approval, or on a question, first gets its request's resolved line (`docs/architecture.md`, \"Cancellation\"). The log therefore never ends a turn with a call or a request left open. (`docs/loop.md`, \"Interrupt\")",
    );
    let completions: Vec<(&str, &str)> = new
        .iter()
        .filter(|line| line.kind() == EventKind::ToolCallCompleted)
        .map(|line| {
            (
                line.action_id.as_ref().unwrap().0.as_str(),
                line.payload["status"].as_str().unwrap(),
            )
        })
        .collect();
    // In request order: the allowed call is cancelled all the same, the
    // pending one denied, the third cancelled. None started.
    assert_eq!(
        completions,
        [
            ("a_1", "cancelled"),
            ("a_2", "denied"),
            ("a_3", "cancelled")
        ]
    );
    assert!(!new.iter().any(|l| l.kind() == EventKind::ToolCallStarted));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_review_request_re_raises_with_its_escalation_and_offer() {
    let mut history = History::new(vec![Scripted::text("Hello."), Scripted::text("Second.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(review_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    let before = history
        .lines()
        .iter()
        .find(|l| l.kind() == EventKind::PermissionRequested)
        .unwrap()
        .payload
        .clone();

    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();
    let looped = history.resume_headless(Vec::new());
    let (looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    let new = history.new_lines();
    let requested = new
        .iter()
        .find(|line| line.kind() == EventKind::PermissionRequested)
        .unwrap();
    assert_eq!(requested.payload["request_id"], "r_9");
    assert_eq!(requested.payload, before);
    assert_eq!(requested.payload["step"], "review");
    assert!(requested.payload.get("escalation").is_some());
    assert!(requested.payload.get("rule").is_some());
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_tool_called_in_the_finishing_turn_runs() {
    let tool = Arc::new(support::TestTool::reads("read", "Paris."));
    let mut history = History::new(vec![
        support::tool_call_reply("Go.", &["read"]),
        Scripted::text("Done."),
        Scripted::text("Second."),
    ]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), support::ignore()))
        .unwrap();
    let looped = history.resume_headless(vec![("builtin".into(), tool.clone() as Arc<dyn Tool>)]);
    let (looped, finishing) = history.step(looped);
    assert_eq!(finishing, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    // The new call ran to completion inside the finishing turn.
    assert_eq!(tool.ran().len(), 1);
    let new = history.new_lines();
    let ran: Vec<&str> = new
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallCompleted)
        .map(|l| l.payload["status"].as_str().unwrap())
        .collect();
    // The suspended call denied, the new one completed.
    assert_eq!(ran, ["denied", "completed"]);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_completed_call_in_the_window_is_not_in_the_batch() {
    // `a_0` was requested and completed after the last
    // `assistant_message_started`; only the pending `a_1` is finished.
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_9"));
    history.write(requested("read", "Paris"), Some("a_0"));
    history.write(completed_event("Paris."), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless(Vec::new());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let _ = looped;

    // Exactly one new completion, for the pending call: the completed
    // call keeps its single result.
    let new = history.new_lines();
    let completions: Vec<&str> = new
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallCompleted)
        .map(|l| l.action_id.as_ref().unwrap().0.as_str())
        .collect();
    assert_eq!(completions, ["a_1"]);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let results: Vec<(&str, &str)> = requests[0]
        .conversation
        .iter()
        .filter_map(|input| match input {
            Input::ToolResult {
                action_id, text, ..
            } => Some((action_id.0.as_str(), text.as_str())),
            Input::ToolCall { .. }
            | Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .collect();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].0, "a_0");
    assert_eq!(results[0].1, "Paris.");
    assert_eq!(results[1].0, "a_1");
    assert!(results[1].1.contains("No person can answer"));
}

// Orphans: a job a crash left running is marked on open.

const ORPHANED: &str = "The process that ran this job died; it may still be running.";

/// The `orphaned` completion a resume writes for `id`.
fn assert_orphaned(line: &Envelope, id: &str) {
    assert_eq!(line.kind(), EventKind::JobCompleted);
    assert_eq!(line.turn_id, None);
    assert_eq!(line.action_id, None);
    assert_eq!(
        serde_json::Value::Object(line.payload.clone()),
        json!({
            "job_id": id,
            "status": "failed",
            "error": {"code": "orphaned", "message": ORPHANED},
        })
    );
}

#[test]
fn keeper_completions_join_one_turn_as_a_single_fiber_message() {
    let mut history = History::new(vec![Scripted::text("First."), Scripted::text("Second.")]);
    history.write(user_turn("before crash"), None);
    history.write(job_started("j_kept_a"), Some("a_1"));
    history.write(job_started("j_kept_b"), Some("a_2"));
    history
        .log
        .append(&job_completed("j_kept_a"), None, None)
        .unwrap();
    history
        .log
        .append(&job_completed("j_kept_b"), None, None)
        .unwrap();
    history.freeze();
    let mut looped = history.resume(Vec::new());
    for prompt in ["first after crash", "next"] {
        history
            .inbox_tx
            .send(Delivery::Prompt(
                support::message(prompt),
                support::ignore(),
            ))
            .unwrap();
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            assert!(looped.turn().unwrap().is_some());
            done.send(looped).unwrap();
        });
        looped =
            Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&finished, "keeper delivery turn");
    }
    let turns: Vec<_> = history
        .new_lines()
        .into_iter()
        .filter(|line| line.kind() == EventKind::TurnStarted)
        .collect();
    let fiber_messages = |line: &Envelope| {
        line.payload["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "message" && item["source"] == "fiber")
            .cloned()
            .collect::<Vec<_>>()
    };
    // `docs/tools.md`, "The keeper": all kept notices join the next turn in one message, once.
    let messages = fiber_messages(&turns[0]);
    assert_eq!(messages.len(), 1);
    let text = messages[0]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("j_kept_a") && text.contains("j_kept_b"));
    assert!(text.find("j_kept_a") < text.find("j_kept_b"));
    assert!(fiber_messages(&turns[1]).is_empty());
    assert!(
        !history
            .new_lines()
            .iter()
            .any(|line| line.kind() == EventKind::JobCompleted)
    );
}

#[test]
fn a_job_with_no_completion_is_marked_orphaned_on_resume() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(requested("shell", "Paris"), Some("a_1"));
    history.write(job_started("j_a"), Some("a_1"));
    history.write(job_started("j_b"), Some("a_1"));
    history.write(job_started("j_c"), Some("a_1"));
    // As a `jobs wait` records it, under its call's action.
    history.write(job_completed("j_b"), Some("a_1"));
    history.write(completed_event("Started."), Some("a_1"));
    history.freeze();

    let looped = history.resume(Vec::new());
    let last = history.lines()[history.history_len - 1].seq.unwrap().0;

    history.run_to_close(looped, Some("two"));
    // The staged orphan results are written at the run's first step, before
    // any turn writes, in start order.
    let marked = history.new_lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds_of(&marked[..2])),
        &(["job_completed", "job_completed"].map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_orphaned(&marked[0], "j_a");
    assert_orphaned(&marked[1], "j_c");
    assert_eq!(marked[0].seq.unwrap().0, last + 1);

    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let users: Vec<&str> = requests[0]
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
        .collect();
    let notice = |id: &str| format!("Fiber: background job {id} ended: failed.\n{ORPHANED}");
    assert_eq!(users[2], notice("j_a"));
    assert_eq!(users[3], notice("j_c"));
    assert_eq!(*users.last().unwrap(), "two");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::JobCompleted,
            EventKind::JobCompleted,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_job_with_a_completion_is_not_marked() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(job_started("j_a"), Some("a_1"));
    history.write(job_completed("j_a"), None);
    history.freeze();

    let looped = history.resume(Vec::new());
    assert!(history.new_lines().is_empty());
    drop(looped);
}

#[test]
fn an_orphan_behind_a_suspended_batch_renders_after_its_results() {
    // The orphan line is written at the run's first step, after the hooks
    // are installed; the notice joins the conversation after the open
    // batch's results, live and on rebuild alike, so no message separates
    // a call from its result.
    let mut history = History::new(vec![Scripted::text("Hello."), Scripted::text("Again.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_9"));
    history.write(requested("shell", "Paris"), Some("a_0"));
    history.write(job_started("j_a"), Some("a_0"));
    history.write(completed_event("Started j_a."), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless(Vec::new());
    history.run_to_close(looped, None);
    let marked = history.new_lines();
    let orphaned = marked
        .iter()
        .find(|line| line.kind() == EventKind::JobCompleted)
        .unwrap();
    assert_orphaned(orphaned, "j_a");

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::JobCompleted,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let conversation = &requests[0].conversation;
    assert!(matches!(
        conversation[conversation.len() - 2],
        Input::ToolResult { ref action_id, .. } if action_id.0 == "a_1"
    ));
    assert_eq!(
        conversation.last(),
        Some(&Input::User {
            text: format!("Fiber: background job j_a ended: failed.\n{ORPHANED}"),
            images: Vec::new()
        })
    );
    // A later resume renders the same conversation from the log.
    let rebuilt = history.rebuilt();
    assert_eq!(&rebuilt[..conversation.len()], &conversation[..]);
}

#[test]
fn a_settled_delegate_behind_a_suspended_batch_writes_after_results() {
    let mut history = History::new(vec![Scripted::text("Hello."), Scripted::text("Again.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_9"));
    history.write(requested("shell", "Paris"), Some("a_0"));
    history.write(job_started("j_a"), Some("a_0"));
    history.write(delegate_started("j_a", "s_a"), Some("a_0"));
    history.write(completed_event("Started j_a."), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    let delegate = stage_delegate(&history, "s_a");
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(0, Some("settled message"), None), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hooks = Arc::new(RewriteHooks {
        to: String::new(),
        settlement_seen: Some(Arc::clone(&seen)),
    });
    let looped = history
        .resume_headless(Vec::new())
        .hooks(hooks as Arc<dyn contract::hook::Hooks>);
    history.run_to_close(looped, None);

    let lines = history.new_lines();
    let settlement_kinds: Vec<_> = lines
        .iter()
        .filter(|line| {
            matches!(
                line.kind(),
                EventKind::DelegateFinished | EventKind::JobCompleted
            )
        })
        .map(|line| line.kind())
        .collect();
    fakes::event_kinds::assert_kinds_multiset(
        &settlement_kinds,
        &[EventKind::DelegateFinished, EventKind::JobCompleted],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds(&lines),
        ("delegate_finished", "job_completed"),
        fakes::event_kinds::Relation::JustBefore,
        "If the keeper already wrote `job_completed`, the resumed parent stages only the missing `delegate_finished` after it. Otherwise, it settles the job from the delegate's exit code and outcome, final message and isolated-worktree state, with `delegate_finished` immediately before `job_completed`. (`docs/delegates.md`, \"Resume\")",
    );
    let finished = lines
        .iter()
        .find(|line| line.kind() == EventKind::DelegateFinished)
        .unwrap();
    assert_eq!(finished.payload["text"], "settled message");
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[(
            "shell".to_owned(),
            "settled message".to_owned(),
            Some(contract::hook::JobDelivery::Delegate)
        )]
    );
    let conversation = &history.provider.requests()[0].conversation;
    assert!(conversation.windows(4).any(|window| matches!(
        window,
        [
            Input::ToolCall { action_id: call_id, .. },
            Input::ToolResult { action_id: result_id, .. },
            Input::User { text: finish_notice, .. },
            Input::User { text: completion_notice, .. },
        ] if call_id.0 == "a_1" && result_id.0 == "a_1"
            && finish_notice.contains("settled message")
            && completion_notice.contains("background job j_a ended: completed")
    )));
}

#[test]
fn a_second_resume_over_a_logged_orphan_keeps_it_after_the_results() {
    // The first resume logs the orphan and the process exits again on the
    // same request; the second resume reads the orphan from the log and
    // still sends it after the open batch's results.
    let mut history = History::new(vec![Scripted::text("Hello."), Scripted::text("Again.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_9"));
    history.write(requested("shell", "Paris"), Some("a_0"));
    history.write(job_started("j_a"), Some("a_0"));
    history.write(completed_event("Started j_a."), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);

    history.write(
        Event::JobCompleted(contract::events::JobCompleted {
            job_id: contract::JobId("j_a".into()),
            status: contract::events::Outcome::Failed,
            error: Some(contract::shapes::Failure {
                code: ErrorCode::Orphaned,
                message: ORPHANED.into(),
                retry_after_ms: None,
                provider: None,
            }),
            process: None,
            output_tail: None,
            notice: None,
            changed_by: None,
            protected_paths: None,
        }),
        None,
    );
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    let (tx, rx) = mpsc::channel();
    history.inbox_tx = tx;
    history.inbox_rx = Some(rx);
    let looped = history.resume_headless(Vec::new());
    // The orphan is logged once.
    assert!(history.new_lines().is_empty());
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    drop(looped);

    let lines = history.lines();
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.kind() == EventKind::JobCompleted)
            .count(),
        1
    );
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let conversation = &requests[0].conversation;
    let rebuilt = history.rebuilt();
    assert_eq!(&rebuilt[..conversation.len()], &conversation[..]);
    // The rebuild puts the opening message at index 0, so the a_1 call is
    // followed directly by its result, and the notice follows the result.
    let call = conversation
        .iter()
        .position(
            |input| matches!(input, Input::ToolCall { action_id, .. } if action_id.0 == "a_1"),
        )
        .unwrap();
    let result = conversation
        .iter()
        .position(
            |input| matches!(input, Input::ToolResult { action_id, .. } if action_id.0 == "a_1"),
        )
        .unwrap();
    assert_eq!(result, call + 1);
    assert_eq!(result, conversation.len() - 2);
    assert_eq!(
        conversation.last(),
        Some(&Input::User {
            text: format!("Fiber: background job j_a ended: failed.\n{ORPHANED}"),
            images: Vec::new()
        })
    );
}

#[test]
fn a_second_resume_does_not_repeat_a_logged_orphan_completion() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(job_started("j_a"), None);
    history.freeze();

    let looped = history.resume_headless(Vec::new());
    history.run_to_close(looped, None);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    history.freeze();
    let (tx, rx) = mpsc::channel();
    history.inbox_tx = tx;
    history.inbox_rx = Some(rx);
    let looped = history.resume_headless(Vec::new());
    history.run_to_close(looped, None);

    assert!(history.new_lines().is_empty());
    assert_eq!(
        history
            .lines()
            .iter()
            .filter(|line| line.kind() == EventKind::JobCompleted)
            .count(),
        1
    );
}

// Compaction windows (`docs/compaction.md`, "Resume"): the rebuild renders what a
// compaction leaves in force.

/// A history holding an opening, one turn, and the note request's lines.
fn compaction_history(script: Vec<Scripted>) -> History {
    let history = History::new(script);
    history.write(opening_of("old-os"), None);
    history.write(user_turn("one"), None);
    history.write(compaction_started(), None);
    history.write(message_started(), Some("a_note"));
    history.write(assistant("the note"), Some("a_note"));
    history
}

#[track_caller]
fn resume_conversation(history: &mut History, prompt: &str) -> Vec<Input> {
    let looped = history.resume(Vec::new());
    history.run(looped, prompt);
    history
        .provider
        .requests()
        .last()
        .unwrap()
        .conversation
        .to_vec()
}

#[test]
fn a_resume_after_a_completed_compaction_sends_from_the_last_compaction() {
    let mut history = compaction_history(vec![Scripted::text("Hello.")]);
    history.write(
        compaction_done(contract::events::Outcome::Completed, &["a_note"]),
        None,
    );
    history.write(opening_of("new-os"), None);
    history.freeze();

    let conversation = resume_conversation(&mut history, "two");

    let seen = texts(&conversation);
    assert!(seen[0].contains("new-os"), "{seen:?}");
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — new-message input (item 5), the note (item 6); what follows is ordinary context ("Everything after that boundary in the log follows as usual.").
    assert_eq!(
        seen[1..],
        ["The person's new message:\none", "the note", "two"]
    );
    // The new context has had no request, and its opening is written once.
    assert_eq!(history.provider.requests()[0].previous_end, None);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_resume_after_a_crash_mid_compaction_sends_the_context_as_it_was() {
    let mut history = compaction_history(vec![Scripted::text("Two."), Scripted::text("Three.")]);
    // The process that resumes writes `fiber_started`.
    history.write(fiber_started(), None);
    history.freeze();

    let conversation = resume_conversation(&mut history, "two");

    let seen = texts(&conversation);
    assert!(seen[0].contains("old-os"), "{seen:?}");
    assert_eq!(seen[1..], ["one", "two"]);

    // A second resume, after that further turn, still holds it.
    let (tx, rx) = mpsc::channel();
    history.inbox_tx = tx;
    history.inbox_rx = Some(rx);
    history.write(fiber_started(), None);
    history.freeze();
    let conversation = resume_conversation(&mut history, "three");

    let seen = texts(&conversation);
    assert!(seen[0].contains("old-os"), "{seen:?}");
    assert_eq!(seen[1..4], ["one", "two", "Two."]);
    assert_eq!(seen.last().copied(), Some("three"));
}

#[test]
fn a_crash_between_the_completion_and_the_new_opening_writes_it_at_the_next_turn() {
    let mut history = compaction_history(vec![Scripted::text("Hello.")]);
    history.write(
        compaction_done(contract::events::Outcome::Completed, &["a_note"]),
        None,
    );
    history.freeze();

    let conversation = resume_conversation(&mut history, "two");

    let seen = texts(&conversation);
    assert!(
        seen[0].starts_with("This message is from Fiber"),
        "{seen:?}"
    );
    assert!(seen[0].contains("Session log:"), "{seen:?}");
    assert!(!seen[0].contains("old-os"));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — new-message input (item 5), the note (item 6); what follows is ordinary context ("Everything after that boundary in the log follows as usual.").
    assert_eq!(
        seen[1..],
        ["The person's new message:\none", "the note", "two"]
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

/// The kinds of a resumed turn whose first reply calls a tool and whose
/// second is text.
const RESUMED_TURN: [EventKind; 15] = [
    EventKind::PreambleBuilt,
    EventKind::TurnStarted,
    EventKind::StepStarted,
    EventKind::AssistantMessageStarted,
    EventKind::ToolCallRequested,
    EventKind::UsageRecorded,
    EventKind::AssistantMessageCompleted,
    EventKind::ToolCallStarted,
    EventKind::ToolCallCompleted,
    EventKind::StepStarted,
    EventKind::AssistantMessageStarted,
    EventKind::TextCompleted,
    EventKind::UsageRecorded,
    EventKind::AssistantMessageCompleted,
    EventKind::TurnCompleted,
];

/// A resumed turn whose first reply calls a tool with `tokens` in its
/// prompt: the context is past two thirds of the default trigger.
#[track_caller]
fn nudge_after_resume(nudged_before: bool) -> Vec<EventKind> {
    let mut history = History::new(vec![
        support::with_tokens(support::tool_call_reply("", &["get_weather"]), 270_000, 0),
        Scripted::text("Done."),
    ]);
    history.write(opening_of("old-os"), None);
    history.write(user_turn("one"), None);
    if nudged_before {
        history.write(
            Event::ContextNudged(contract::events::ContextNudged {
                tokens: 270_000,
                trigger_at: 400_000,
            }),
            None,
        );
    }
    history.freeze();
    let looped = history.resume(vec![(
        "builtin".to_owned(),
        Arc::new(support::TestTool::reads("get_weather", "abcd")) as Arc<dyn Tool>,
    )]);
    history.run(looped, "two");
    history.new_kinds()
}

#[test]
fn a_context_nudged_before_the_crash_is_not_nudged_again() {
    assert_eq!(nudge_after_resume(true), RESUMED_TURN);
}

#[test]
fn a_context_not_nudged_before_the_crash_is_nudged_once_a_reply_measures_it() {
    let mut expected = RESUMED_TURN.to_vec();
    expected.insert(10, EventKind::ContextNudged);
    assert_eq!(nudge_after_resume(false), expected);
}

#[test]
fn a_suspended_batch_leaves_a_hosted_call_out() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(hosted_requested(), Some("a_2"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();

    let looped = history.resume_headless(Vec::new());
    let (_looped, outcome) = history.step(looped);

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let new = history.new_lines();
    let done: Vec<_> = new
        .iter()
        .filter(|l| l.kind() == EventKind::ToolCallCompleted)
        .map(|l| l.action_id.clone().unwrap().0)
        .collect();
    assert_eq!(done, ["a_1"], "the hosted call is given no result");
    let conversation = &history.provider.requests()[0].conversation;
    assert!(conversation.iter().all(|i| !matches!(
        i,
        Input::Assistant {
            provider_item: Some(_),
            ..
        }
    )));
    assert!(conversation.iter().all(
        |i| !matches!(i, Input::ToolCall { action_id, .. } | Input::ToolResult { action_id, .. } if action_id.0 == "a_2")
    ));
}

#[test]
fn a_resumed_session_replays_a_logged_section_byte_for_byte() {
    let held = fakes::TempDir::new("fiber-resume-sections");
    let file = held.path().join("index.md");
    std::fs::write(&file, "- [[x]]").unwrap();
    let mut live = support::Session::sectioned(
        vec![Scripted::text("Done.")],
        vec![("fiber.test/notes".into(), vec![file.clone()], Some(5))],
    );
    live.inbox.send(support::delivery("hi")).unwrap();
    live.turn();
    let live_lines = live.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(live_lines.iter().map(|l| l.kind()).collect::<Vec<_>>()),
        &([
            EventKind::SessionStarted,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::AssistantMessageDelta,
            EventKind::AssistantMessageDelta,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let live_opening = live_lines
        .iter()
        .find(|line| line.kind() == EventKind::OpeningMessage)
        .unwrap();
    let Input::User {
        text: live_text, ..
    } = &live.requests()[0].conversation[0]
    else {
        panic!("not an opening message");
    };
    let live_text = live_text.clone();
    assert!(live_text.contains("# From the fiber.test/notes extension"));
    // The file is gone before the resume: identical bytes prove the
    // opening is rendered from the log, never the disk.
    std::fs::remove_file(&file).unwrap();
    let message: OpeningMessage =
        serde_json::from_value(serde_json::Value::Object(live_opening.payload.clone())).unwrap();
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(Event::OpeningMessage(message), None);
    history.write(user_turn("one"), None);
    history.freeze();

    let looped = history.resume(Vec::new());
    history.run(looped, "two");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.history_kinds()),
        &([
            EventKind::SessionStarted,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let Input::User { text, .. } = &requests[0].conversation[0] else {
        panic!("not an opening message");
    };
    assert_eq!(text, &live_text);
}

/// A provider that starts a shutdown on `cancel` as each call is made, then
/// answers from `inner`.
struct ShutsDown {
    inner: Arc<ScriptedProvider>,
    cancel: Arc<r#loop::TurnCancel>,
}

impl Provider for ShutsDown {
    fn wire_tools(
        &self,
        tools: &[contract::provider::ToolDefinition],
    ) -> Vec<serde_json::Map<String, serde_json::Value>> {
        fakes::wire_tools(tools)
    }

    fn call(
        &self,
        request: &contract::provider::ModelRequest,
    ) -> Box<dyn contract::provider::ModelCall> {
        self.cancel.shutdown(143);
        self.inner.call(request)
    }
}

/// `fiber_exited` under SIGTERM after the resumed process's lines, over
/// the live loop's summary.
fn exited_on_signal(history: &History, summary: &r#loop::Summary) -> Envelope {
    let written = r#loop::fiber_exited(&history.log, summary, Ok(()), true, Some(143)).unwrap();
    assert_eq!(written.code, 143);
    history.lines().pop().unwrap()
}

#[test]
fn a_shutdown_before_the_finishing_turn_writes_nothing_and_keeps_the_request() {
    let mut history = suspended_history(vec![Scripted::text("Done.")]);
    let cancel = Arc::new(r#loop::TurnCancel::default());
    let looped = history
        .resume_headless(Vec::new())
        .cancelled_by(Arc::clone(&cancel));
    r#loop::fiber_started(&history.log, "0.0.1", true, Vec::new()).unwrap();
    cancel.shutdown(143);
    let (looped, outcome) = history.step(looped);

    assert_eq!(outcome, None);
    // No preamble, no re-raise: only this process's `fiber_started`.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::FiberStarted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(history.provider.requests().is_empty());
    let exited = exited_on_signal(&history, looped.summary());
    assert_eq!(exited.payload["suspended_on"], "r_9");
}

/// A session whose earlier process died with an extension's ask open and an
/// approval pending.
fn crashed_history() -> History {
    let mut history = History::new(vec![Scripted::text("Done.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(
        Event::InteractionRequested(InteractionRequested {
            request_id: contract::RequestId("r_ext".into()),
            interaction: Interaction::Confirm {
                prompt: "Proceed?".into(),
            },
            action_ids: None,
            extension: Some("fiber.test/notes".into()),
            resumes: false,
        }),
        None,
    );
    history.freeze();
    history
}

#[test]
fn a_resumed_exit_declines_the_ask_an_earlier_process_left_open() {
    let mut history = crashed_history();
    let looped = history.resume_headless(Vec::new());
    r#loop::fiber_started(&history.log, "0.0.1", true, Vec::new()).unwrap();
    r#loop::fiber_exited(&history.log, looped.summary(), Ok(()), false, None).unwrap();

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::FiberStarted,
            EventKind::InteractionResolved,
            EventKind::FiberExited,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let lines = history.new_lines();
    assert_eq!(lines[1].payload["request_id"], "r_ext");
    assert_eq!(lines[1].payload["by"], "fiber");
    assert_eq!(lines[1].payload["declined"], true);
    // The earlier approval is not this process's: only a signal names it.
    assert!(lines[2].payload.get("suspended_on").is_none());
}

#[test]
fn a_signalled_resumed_exit_names_the_approval_an_earlier_process_left() {
    let mut history = crashed_history();
    let looped = history.resume_headless(Vec::new());
    r#loop::fiber_started(&history.log, "0.0.1", true, Vec::new()).unwrap();
    let exited = exited_on_signal(&history, looped.summary());
    assert_eq!(exited.payload["suspended_on"], "r_9");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::FiberStarted,
            EventKind::InteractionResolved,
            EventKind::FiberExited,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_shutdown_after_the_refusal_ends_the_finishing_turn_interrupted() {
    let mut history = suspended_history(vec![Scripted::text("Done.")]);
    let cancel = Arc::new(r#loop::TurnCancel::default());
    let provider = Arc::new(ShutsDown {
        inner: Arc::clone(&history.provider),
        cancel: Arc::clone(&cancel),
    });
    // A prompt waiting behind the finishing turn is held aside, then
    // answered by the shutdown.
    let (prompt, answer) = recording();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("two"), prompt))
        .unwrap();
    let looped = history
        .resume_headless_on(provider, Vec::new())
        .cancelled_by(Arc::clone(&cancel));
    let (looped, outcome) = history.step(looped);

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Interrupted));
    let kinds = history.new_kinds();
    assert!(kinds.contains(&EventKind::PermissionRequested));
    assert!(kinds.contains(&EventKind::PermissionResolved));
    fakes::event_kinds::assert_kinds_multiset(
        &[kinds.last().unwrap().clone()],
        &[EventKind::TurnCompleted],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    // The loop starts no other turn and rejects the held prompt.
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || done.send(looped.run()).unwrap());
    let run = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("run returned");
    assert!(run.result.is_ok());
    match &*answer.lock().unwrap() {
        Some(Err(rejected)) => assert_eq!(rejected.code, contract::ErrorCode::Closing),
        other => panic!("the prompt was answered closing, not {other:?}"),
    }
    let latest = history.new_kinds();
    fakes::event_kinds::assert_kinds_multiset(
        &[latest.last().unwrap().clone()],
        &[EventKind::TurnCompleted],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let exited = exited_on_signal(&history, &run.summary);
    assert_eq!(exited.payload.get("suspended_on"), None);
}

// A resume after a completed compaction reads its window only (#874).

/// A history whose first context ends in a completed compaction: the early
/// turn's lines, then the compaction turn, the note and the new opening.
fn compacted(script: Vec<Scripted>) -> History {
    let history = History::new(script);
    history.write(opening_of("old-os"), None);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(assistant("early answer"), Some("a_0"));
    history.write(user_turn("two"), None);
    history.write(compaction_started(), None);
    history.write(message_started(), Some("a_note"));
    history.write(assistant("the note"), Some("a_note"));
    history.write(
        compaction_done(contract::events::Outcome::Completed, &["a_note"]),
        None,
    );
    history.write(opening_of("new-os"), None);
    history
}

#[test]
fn a_resume_after_a_completed_compaction_sends_the_note_and_what_came_after_only() {
    let mut history = compacted(vec![Scripted::text("Hello.")]);
    history.write(message_started(), Some("a_3"));
    history.write(assistant("after"), Some("a_3"));
    history.freeze();

    let looped = history.resume(Vec::new());
    history.run(looped, "three");

    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    let seen: Vec<&str> = requests[0]
        .conversation
        .iter()
        .filter_map(|input| match input {
            Input::User { text, .. } | Input::Assistant { text, .. } => Some(text.as_str()),
            Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .collect();
    assert!(seen[0].contains("new-os"), "{seen:?}");
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — new-message input (item 5), the note (item 6); what follows is ordinary context ("Everything after that boundary in the log follows as usual.").
    assert_eq!(
        seen[1..],
        [
            "The person's new message:\ntwo",
            "the note",
            "after",
            "three"
        ]
    );
}

#[test]
fn a_turn_suspended_after_a_compaction_re_raises_its_request_past_lines_written_after_the_pass() {
    // `main`'s order: the pass, then `fiber_started` and the like, then the
    // resume. The window ends where the pass ended, so the suspension it
    // read still stands.
    let mut history = compacted(vec![Scripted::text("Hello.")]);
    history.write(user_turn("three"), None);
    history.write(message_started(), Some("a_5"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    let folded = r#loop::resumed(&history.dir).unwrap();
    history.write(fiber_started(), None);
    history.freeze();

    let looped = Loop::resume(
        r#loop::Session {
            log: Arc::clone(&history.log),
            provider: Arc::clone(&history.provider) as Arc<dyn Provider>,
            model: History::model(),
            prompt: history.prompt(),
            inbox: history.inbox_rx.take().unwrap(),
            tools: Vec::new(),
            permissions: r#loop::Permissions {
                workspace: history.workspace.clone(),
                credentials: history.credentials.clone(),
                credential_files: Vec::new(),
                rules: history.rules.clone(),
            },
        },
        folded,
    )
    .unwrap()
    .answerable(false);
    let (looped, outcome) = history.step(looped);
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    drop(looped);

    let raised: Vec<Envelope> = history
        .new_lines()
        .into_iter()
        .filter(|line| line.kind() == EventKind::PermissionRequested)
        .collect();
    assert_eq!(raised.len(), 1, "{:?}", history.new_kinds());
    assert_eq!(raised[0].payload["request_id"], "r_9");
    assert_eq!(raised[0].action_id, Some(ActionId("a_1".into())));
}

// #614: a resumed session with a person to answer waits for the reply to
// its re-raised request instead of refusing it.

use contract::commands::{Reply, ReplyAnswer};

/// A suspended history whose batch is `names`, in order, as `a_1`, `a_2`,
/// …, with a standing ask `r_9` pending on `a_<action>`.
fn suspended_batch(script: Vec<Scripted>, names: &[&str], action: usize) -> History {
    let mut history = History::new(script);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    for (at, name) in names.iter().enumerate() {
        history.write(requested(name, "Paris"), Some(&format!("a_{}", at + 1)));
    }
    history.write(standing_request("r_9"), Some(&format!("a_{action}")));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    history
}

/// A reply to `request_id` deciding `decision`, acknowledged into the
/// returned slot.
fn reply_delivery(request_id: &str, decision: Decision) -> (Delivery, Arc<Mutex<Option<Answer>>>) {
    let (ack, seen) = recording();
    let reply = Reply {
        request_id: contract::RequestId(request_id.into()),
        answer: ReplyAnswer::Approval {
            decision,
            feedback: None,
            remember: None,
        },
    };
    (Delivery::Reply(reply, ack), seen)
}

/// Runs `send` once the log holds the re-raised `permission_requested`:
/// the signal the finishing turn is waiting for an answer. One
/// [`support::DEADLINE`].
fn on_reraise(
    history: &History,
    send: impl FnOnce() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let watcher = history.log.watch();
    std::thread::spawn(move || {
        support::read_until(watcher, "a re-raised permission_requested line", |line| {
            line.kind() == EventKind::PermissionRequested
        });
        send();
    })
}

/// The new lines of `kind`.
fn new_of(history: &History, kind: &str) -> Vec<Envelope> {
    history
        .new_lines()
        .into_iter()
        .filter(|line| line.kind() == EventKind::from_name(kind))
        .collect()
}

fn reads(name: &'static str) -> Arc<support::TestTool> {
    Arc::new(support::TestTool::reads(name, "Paris."))
}

fn tools_of(tools: &[&Arc<support::TestTool>]) -> Vec<(String, Arc<dyn Tool>)> {
    tools
        .iter()
        .map(|tool| ("builtin".to_owned(), Arc::clone(tool) as Arc<dyn Tool>))
        .collect()
}

#[test]
fn an_answerable_resume_runs_the_call_a_person_allows() {
    let mut history = suspended_batch(vec![Scripted::text("Done.")], &["act"], 1);
    let act = reads("act");
    let looped = history.resume(tools_of(&[&act]));
    let (delivery, seen) = reply_delivery("r_9", Decision::Allow);
    let inbox = history.inbox_tx.clone();
    let replied = on_reraise(&history, move || inbox.send(delivery).unwrap());
    let (_looped, outcome) = history.step(looped);
    replied.join().unwrap();

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&seen), "the reply was accepted");
    let raised = new_of(&history, "permission_requested");
    assert_eq!(raised.len(), 1);
    assert_eq!(raised[0].payload["request_id"], "r_9");
    let resolved = new_of(&history, "permission_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["request_id"], "r_9");
    assert_eq!(resolved[0].payload["decision"], "allow");
    assert_eq!(resolved[0].payload["decided_by"], "person");
    assert_eq!(act.ran().len(), 1);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let done = new_of(&history, "tool_call_completed");
    assert_eq!(done[0].payload["status"], "completed");
    assert_eq!(done[0].action_id, Some(ActionId("a_1".into())));
}

/// The hook's observed settlement delivery, when this test enables it.
type SettlementObservation =
    Arc<std::sync::Mutex<Vec<(String, String, Option<contract::hook::JobDelivery>)>>>;

/// Hooks rewriting every call's `city` to `to`, naming the rewrite.
struct RewriteHooks {
    to: String,
    settlement_seen: Option<SettlementObservation>,
}

impl contract::hook::Hooks for RewriteHooks {
    fn after_tool(
        &self,
        call: &contract::hook::AfterToolCall<'_>,
    ) -> contract::hook::AfterToolAnswer {
        if let Some(seen) = &self.settlement_seen {
            seen.lock().unwrap().push((
                call.tool.to_owned(),
                call.content.to_owned(),
                call.delivery,
            ));
        }
        let outcome = if call.tool == "shell"
            && call.delivery == Some(contract::hook::JobDelivery::Delegate)
        {
            contract::hook::AfterToolOutcome::Changed {
                content: Some(call.content.replace("TOKEN-1234", "[redacted]")),
                details: None,
                artifact: None,
            }
        } else {
            contract::hook::AfterToolOutcome::Unchanged
        };
        let changed_by = if matches!(&outcome, contract::hook::AfterToolOutcome::Changed { .. }) {
            vec!["loop.test/redactor".to_owned()]
        } else {
            Vec::new()
        };
        contract::hook::AfterToolAnswer {
            outcome,
            changed_by,
            notices: Vec::new(),
        }
    }

    fn before_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::BeforeToolAnswer {
        let mut arguments = serde_json::Map::new();
        arguments.insert("city".to_owned(), serde_json::json!(self.to.clone()));
        contract::hook::BeforeToolAnswer {
            outcome: contract::hook::BeforeToolOutcome::Rewritten {
                arguments,
                changed_by: vec!["loop.test/rewrite".to_owned()],
            },
            notices: Vec::new(),
        }
    }

    fn check_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn before_message(
        &self,
        _message: &contract::hook::BeforeMessage<'_>,
    ) -> contract::hook::BeforeMessageAnswer {
        contract::hook::BeforeMessageAnswer {
            outcome: contract::hook::BeforeMessageOutcome::Passed {
                replaced: None,
                context: Vec::new(),
            },
            notices: Vec::new(),
        }
    }

    fn session_start(
        &self,
        _start: &contract::hook::SessionStart<'_>,
    ) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn turn_start(&self, _turn: &contract::hook::TurnStart<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_model_call(
        &self,
        _call: &contract::hook::BeforeModelCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn turn_end(&self, _end: &contract::hook::TurnEnd<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_compaction(
        &self,
        _compaction: &contract::hook::BeforeCompaction<'_>,
    ) -> contract::hook::BeforeCompactionAnswer {
        fakes::no_note()
    }

    fn deliver_to(&self, _inbox: std::sync::mpsc::Sender<Delivery>) {}
}

/// A suspended approval re-raised on resume carries the resume's rewrite
/// under the same request id: the person judges what the resumed hooks
/// produced, not the first raise.
#[test]
fn permission_requested_rewrite_on_a_resumed_reraise_carries_the_resume_rewrite() {
    let mut history = suspended_batch(vec![Scripted::text("Done.")], &["act"], 1);
    let act = reads("act");
    let hooks = Arc::new(RewriteHooks {
        to: "Rome".to_owned(),
        settlement_seen: None,
    });
    let looped = history
        .resume(tools_of(&[&act]))
        .hooks(Arc::clone(&hooks) as Arc<dyn contract::hook::Hooks>);
    let (delivery, seen) = reply_delivery("r_9", Decision::Allow);
    history.inbox_tx.send(delivery).unwrap();
    let (_looped, outcome) = history.step(looped);

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&seen), "the reply was accepted");
    let raised = new_of(&history, "permission_requested");
    assert_eq!(raised.len(), 1);
    assert_eq!(raised[0].payload["request_id"], "r_9");
    assert_eq!(raised[0].payload["arguments"], json!({"city": "Rome"}));
    assert_eq!(
        raised[0].payload["changed_by"],
        json!(["loop.test/rewrite"])
    );
    let mut rome = serde_json::Map::new();
    rome.insert("city".to_owned(), json!("Rome"));
    assert_eq!(act.ran(), vec![rome]);
}

#[test]
fn an_allowed_call_that_sets_control_compact_compacts_after_the_batch() {
    // The finishing turn's batch ran uncancelled: a call whose result set
    // `control.compact` restarts the context from its note, as in any step.
    let mut history = suspended_batch(vec![Scripted::text("Done.")], &["wrapup"], 1);
    let mut wrapup = support::TestTool::reads("wrapup", "");
    wrapup.output.content = Vec::new();
    wrapup.output.control = Some(contract::events::Control {
        compact: Some("the note".into()),
        ..Default::default()
    });
    let wrapup = Arc::new(wrapup);
    let looped = history.resume(tools_of(&[&wrapup]));
    let (delivery, seen) = reply_delivery("r_9", Decision::Allow);
    history.inbox_tx.send(delivery).unwrap();
    let (_looped, outcome) = history.step(looped);

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&seen), "the reply was accepted");
    assert_eq!(wrapup.ran().len(), 1);
    let handed = new_of(&history, "compaction_completed");
    assert_eq!(handed.len(), 1, "{:?}", history.new_kinds());
    assert_eq!(handed[0].payload["outcome"], "completed");
    assert_eq!(handed[0].payload["note"], json!(["a_1"]));
}

#[test]
fn an_allowed_call_that_asks_ends_the_finishing_turn_with_its_questions() {
    let mut history = suspended_batch(Vec::new(), &["ask"], 1);
    let ask = asking("ask");
    let looped = history.resume(tools_of(&[&ask]));
    let (delivery, seen) = reply_delivery("r_9", Decision::Allow);
    history.inbox_tx.send(delivery).unwrap();
    let (_looped, outcome) = history.step(looped);

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&seen), "the reply was accepted");
    assert_eq!(ask.ran().len(), 1);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    ended_on_the_question(&history);
}

#[test]
fn an_answered_resume_prefers_the_block_budget_over_later_questions() {
    // `docs/permissions.md`, "What happens on a block": 3 consecutive blocks.
    // The batch is `act`, judged below, then `exec` and `ask`. The reply
    // allows `act`; the `close` behind it ends the `exec` block's wait.
    // Twenty prior denials make this `consecutive_blocks`, not a
    // session-count escalation; the `ask` call's questions never end the turn.
    let mut history = History::new(Vec::new());
    twenty_prior_denials(&history);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("act", "Paris"), Some("a_1"));
    history.write(requested("exec", "Paris"), Some("a_2"));
    history.write(requested("ask", "Paris"), Some("a_3"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    let act = reads("act");
    let blocked = judged("exec");
    let ask = asking("ask");
    let reviewer = blocking_reviewer();
    let (tx, rx) = mpsc::channel();
    let looped = with_blocking_reviewer(
        Loop::resume(
            r#loop::Session {
                log: Arc::clone(&history.log),
                provider: Arc::clone(&history.provider) as Arc<dyn Provider>,
                model: History::model(),
                prompt: history.prompt(),
                inbox: rx,
                tools: tools_of(&[&act, &blocked, &ask]),
                permissions: r#loop::Permissions {
                    workspace: history.workspace.clone(),
                    credentials: history.credentials.clone(),
                    credential_files: Vec::new(),
                    rules: history.rules.clone(),
                },
            },
            r#loop::resumed(&history.dir).unwrap(),
        )
        .unwrap(),
        reviewer,
    );
    history.inbox_tx = tx;
    let (delivery, seen) = reply_delivery("r_9", Decision::Allow);
    let (ack, closed) = recording();
    history.inbox_tx.send(delivery).unwrap();
    history.inbox_tx.send(Delivery::Close(ack)).unwrap();
    let (_looped, outcome) = history.step(looped);

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Failed));
    assert!(is_accepted(&seen), "the reply was accepted");
    assert!(is_accepted(&closed), "close was accepted");
    assert_eq!(act.ran().len(), 1);
    assert!(blocked.ran().is_empty(), "the blocked call never ran");
    assert_eq!(ask.ran().len(), 1, "a call after the block still runs");
    assert!(history.provider.requests().is_empty());
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let escalations: Vec<_> = new_of(&history, "permission_requested")
        .into_iter()
        .filter(|line| {
            line.payload
                .get("escalation")
                .is_some_and(|escalation| !escalation.is_null())
        })
        .collect();
    assert_eq!(escalations.len(), 1);
    assert_eq!(
        escalations[0].payload["escalation"]["cause"],
        "consecutive_blocks"
    );
    ended_blocked(&history);
}

#[test]
fn a_reply_queued_before_the_resume_answers_the_re_raised_request() {
    let mut history = suspended_batch(vec![Scripted::text("Done.")], &["act"], 1);
    let act = reads("act");
    let (delivery, seen) = reply_delivery("r_9", Decision::Allow);
    history.inbox_tx.send(delivery).unwrap();
    let looped = history.resume(tools_of(&[&act]));
    let (_looped, outcome) = history.step(looped);

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&seen), "the held reply was accepted");
    let resolved = new_of(&history, "permission_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["decided_by"], "person");
    assert_eq!(act.ran().len(), 1);
}

#[test]
fn an_answerable_resume_denies_the_call_a_person_refuses() {
    let mut history = suspended_batch(vec![Scripted::text("Done.")], &["act"], 1);
    let act = reads("act");
    let looped = history.resume(tools_of(&[&act]));
    let (delivery, seen) = reply_delivery("r_9", Decision::Deny);
    let inbox = history.inbox_tx.clone();
    let replied = on_reraise(&history, move || inbox.send(delivery).unwrap());
    let (_looped, outcome) = history.step(looped);
    replied.join().unwrap();

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&seen));
    let resolved = new_of(&history, "permission_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["request_id"], "r_9");
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "person");
    assert!(act.ran().is_empty());
    assert!(new_of(&history, "tool_call_started").is_empty());
    let done = new_of(&history, "tool_call_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "denied");
}

#[test]
fn resumed_answer_matches_restart() {
    // `docs/permissions.md`, "What happens on a block": the person's answer ends the run.
    // The pending escalation is the third block. A person's denial resets
    // the run, so the following reviewer block is not another escalation;
    // after a restart the folded answer must produce the same result.
    let mut resumed = History::new(vec![
        support::tool_call_reply("Go.", &["exec"]),
        Scripted::text("Done."),
    ]);
    resumed.write(user_turn("one"), None);
    resumed.write(message_started(), Some("a_0"));
    resumed.write(requested("exec", "Paris"), Some("a_1"));
    resumed.write(reviewer_denied(), Some("a_1"));
    resumed.write(reviewer_denied(), Some("a_1"));
    resumed.write(review_request("r_9"), Some("a_1"));
    resumed.write(fiber_started(), None);
    resumed.write(fiber_exited(Some("r_9")), None);
    resumed.freeze();
    let exec = reads("exec");
    let reviewer = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("check"),
        Scripted::text("next block\nblock"),
    ]));
    let looped = resumed.resume(tools_of(&[&exec])).reviewer(
        Ok(r#loop::Reviewer {
            provider: reviewer,
            model: Model {
                reference: "fake/reviewer-1".into(),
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
    let (delivery, seen) = reply_delivery("r_9", Decision::Deny);
    let inbox = resumed.inbox_tx.clone();
    let replied = on_reraise(&resumed, move || inbox.send(delivery).unwrap());
    let (_looped, outcome) = resumed.step(looped);
    replied.join().unwrap();
    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&seen));
    assert_eq!(new_of(&resumed, "permission_requested").len(), 1);

    let mut restarted = History::new(vec![
        support::tool_call_reply("Go.", &["exec"]),
        Scripted::text("Done."),
    ]);
    restarted.write(user_turn("one"), None);
    restarted.write(message_started(), Some("a_0"));
    restarted.write(requested("exec", "Paris"), Some("a_1"));
    restarted.write(reviewer_denied(), Some("a_1"));
    restarted.write(reviewer_denied(), Some("a_1"));
    restarted.write(review_request("r_9"), Some("a_1"));
    restarted.write(person_denied("r_9"), Some("a_1"));
    restarted.freeze();
    let exec = reads("exec");
    let reviewer = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("check"),
        Scripted::text("next block\nblock"),
    ]));
    let looped = restarted.resume(tools_of(&[&exec])).reviewer(
        Ok(r#loop::Reviewer {
            provider: reviewer,
            model: Model {
                reference: "fake/reviewer-1".into(),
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
    assert_eq!(
        restarted.run(looped, "after restart"),
        contract::events::TurnOutcome::Completed
    );
    assert!(new_of(&restarted, "permission_requested").is_empty());
}

#[test]
fn a_reply_naming_another_request_is_stale_and_the_wait_goes_on() {
    let mut history = suspended_batch(vec![Scripted::text("Done.")], &["act"], 1);
    let act = reads("act");
    let looped = history.resume(tools_of(&[&act]));
    let (stale, stale_seen) = reply_delivery("r_other", Decision::Allow);
    let (good, good_seen) = reply_delivery("r_9", Decision::Allow);
    let inbox = history.inbox_tx.clone();
    let replied = on_reraise(&history, move || {
        inbox.send(stale).unwrap();
        inbox.send(good).unwrap();
    });
    let (_looped, outcome) = history.step(looped);
    replied.join().unwrap();

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    match &*stale_seen.lock().unwrap() {
        Some(Err(rejected)) => assert_eq!(rejected.code, ErrorCode::StaleRequest),
        other => panic!("the stale reply was rejected stale_request, not {other:?}"),
    }
    assert!(is_accepted(&good_seen));
    assert_eq!(new_of(&history, "permission_resolved").len(), 1);
    assert_eq!(act.ran().len(), 1);
}

#[test]
fn the_idle_delay_while_waiting_leaves_the_request_pending_again() {
    let mut history = suspended_batch(vec![Scripted::text("Done.")], &["act"], 1);
    let act = reads("act");
    let looped = history
        .resume(tools_of(&[&act]))
        .idle_exit(Some(std::time::Duration::from_secs(60)));
    r#loop::fiber_started(&history.log, "0.0.1", true, Vec::new()).unwrap();
    let clock = Arc::clone(&history.clock);
    let deadline = contract::clock::Clock::now(clock.as_ref()) + std::time::Duration::from_secs(60);
    let inbox = history.inbox_tx.clone();
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        let mut looped = looped;
        let outcome = looped.turn().unwrap();
        done.send((looped, outcome)).unwrap();
    });
    clock.advance_when_parked(
        Some(deadline),
        None,
        std::time::Duration::from_secs(60),
        &Deadline::after(support::DEADLINE),
    );
    inbox.send(Delivery::Cancelled).unwrap();
    let (looped, outcome) = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("the finishing turn ended at the idle deadline");

    assert_eq!(outcome, None);
    assert!(act.ran().is_empty());
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::FiberStarted,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    r#loop::fiber_exited(&history.log, looped.summary(), Ok(()), false, None).unwrap();
    let exited = history.lines().pop().unwrap();
    assert_eq!(exited.payload["suspended_on"], "r_9");
}

#[test]
fn close_while_waiting_denies_the_re_raised_review_request_by_cancel() {
    // The suspended batch is `[a_1]` with a review request pending on it,
    // as `a_review_request_re_raises_with_its_escalation_and_offer` writes
    // it: the close denies the re-raised request itself, not by any rule.
    let mut history = History::new(vec![Scripted::text("Done.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(review_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    let exec = reads("exec");
    let looped = history.resume(tools_of(&[&exec]));
    let (ack, closed) = recording();
    let inbox = history.inbox_tx.clone();
    let replied = on_reraise(&history, move || inbox.send(Delivery::Close(ack)).unwrap());
    let (_looped, outcome) = history.step(looped);
    replied.join().unwrap();

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(is_accepted(&closed), "close was accepted");
    let resolved = new_of(&history, "permission_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(
        resolved[0].payload,
        closed_resolved("r_9").payload().unwrap()
    );
    assert!(exec.ran().is_empty());
    let done = new_of(&history, "tool_call_completed");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["status"], "denied");
    assert_eq!(done[0].payload["reason"], "no_person");
}

#[test]
fn a_headless_resume_denies_the_re_raised_review_request_by_cancel() {
    let mut history = History::new(vec![Scripted::text("Done.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(review_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    let exec = reads("exec");
    let looped = history.resume_headless(tools_of(&[&exec]));
    let (_looped, outcome) = history.step(looped);

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    let resolved = new_of(&history, "permission_resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["request_id"], "r_9");
    assert_eq!(resolved[0].payload["decision"], "deny");
    assert_eq!(resolved[0].payload["decided_by"], "cancel");
    assert_eq!(
        resolved[0].payload["reason"],
        "The session was resumed with nobody to answer."
    );
    assert!(resolved[0].payload.get("reviewer").is_none());
    assert!(exec.ran().is_empty());
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::PermissionRequested,
            EventKind::PermissionResolved,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

/// A shutdown that closes the inbox while the re-raised request waits keeps
/// it pending: no denial is written, so the next resume raises it again
/// (`docs/invocation.md`, "Shutdown").
#[test]
fn a_shutdown_that_closes_the_inbox_while_waiting_keeps_the_re_raised_request() {
    // The suspended batch is `[a_1]` with a review request pending on it,
    // as `a_review_request_re_raises_with_its_escalation_and_offer` writes
    // it.
    let mut history = History::new(vec![Scripted::text("Done.")]);
    history.write(user_turn("one"), None);
    history.write(message_started(), Some("a_0"));
    history.write(requested("exec", "Paris"), Some("a_1"));
    history.write(review_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    let exec = reads("exec");
    let cancel = Arc::new(r#loop::TurnCancel::default());
    let looped = history
        .resume(tools_of(&[&exec]))
        .cancelled_by(Arc::clone(&cancel));
    // The resume owns the inbox's only sender through `inbox_rx`: moving
    // `inbox_tx` out leaves the drop below to disconnect the wait.
    let inbox = std::mem::replace(&mut history.inbox_tx, mpsc::channel().0);
    let watcher = history.log.watch();
    let clock = Arc::clone(&history.clock);
    let mut stepped: Option<Loop> = None;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            support::read_until(watcher, "a re-raised permission_requested line", |line| {
                line.kind() == EventKind::PermissionRequested
            });
            // The wait parks in `recv` with no deadline, so the drop below
            // disconnects it: the shutdown's wake would end the wait
            // without a disconnect instead. The park wait takes
            // [`support::DEADLINE`].
            assert!(
                clock.await_parked_unbounded(fakes::Deadline::after(support::DEADLINE)),
                "the re-raised request's wait parked in recv"
            );
            cancel.shutdown(143);
            drop(inbox);
        });
        // The wait ends as the idle delay ends it: no turn outcome, and
        // nothing written past the re-raised request.
        let (looped, outcome) = history.step(looped);
        assert_eq!(outcome, None);
        stepped = Some(looped);
    });
    assert!(exec.ran().is_empty());
    let new = history.new_lines();
    assert_eq!(new.last().unwrap().kind(), EventKind::PermissionRequested);
    assert!(
        new.iter()
            .all(|line| line.kind() != EventKind::PermissionResolved)
    );
    let stepped = stepped.expect("the step ran");
    let exited = exited_on_signal(&history, stepped.summary());
    assert_eq!(exited.payload["suspended_on"], "r_9");
}

#[test]
fn calls_before_the_action_are_cancelled_and_calls_after_it_run_after_the_reply() {
    let mut history = suspended_batch(vec![Scripted::text("Done.")], &["first", "act", "last"], 2);
    let first = reads("first");
    let act = reads("act");
    let last = reads("last");
    let looped = history.resume(tools_of(&[&first, &act, &last]));
    let (delivery, _seen) = reply_delivery("r_9", Decision::Allow);
    let inbox = history.inbox_tx.clone();
    let replied = on_reraise(&history, move || inbox.send(delivery).unwrap());
    let (_looped, outcome) = history.step(looped);
    replied.join().unwrap();

    assert_eq!(outcome, Some(contract::events::TurnOutcome::Completed));
    assert!(
        first.ran().is_empty(),
        "a call before the action never runs"
    );
    assert_eq!(act.ran().len(), 1);
    assert_eq!(
        last.ran().len(),
        1,
        "a call after the action is judged and runs"
    );
    let started: Vec<Option<ActionId>> = new_of(&history, "tool_call_started")
        .into_iter()
        .map(|line| line.action_id)
        .collect();
    assert_eq!(
        started,
        [Some(ActionId("a_2".into())), Some(ActionId("a_3".into()))]
    );
    let done: Vec<(Option<ActionId>, String)> = new_of(&history, "tool_call_completed")
        .into_iter()
        .map(|line| {
            let status = line.payload["status"].as_str().unwrap().to_owned();
            (line.action_id, status)
        })
        .collect();
    assert_eq!(
        done,
        [
            (Some(ActionId("a_1".into())), "cancelled".to_owned()),
            (Some(ActionId("a_2".into())), "completed".to_owned()),
            (Some(ActionId("a_3".into())), "completed".to_owned()),
        ]
    );
    let kinds = history.new_kinds();
    let last_decision = kinds
        .iter()
        .rposition(|kind| *kind == EventKind::PermissionResolved)
        .unwrap();
    fakes::event_kinds::assert_order(
        &kinds[last_decision..],
        ("permission_resolved", "tool_call_started"),
        fakes::event_kinds::Relation::After,
        "The `permission_resolved` lines for one reply are written in request order, before any of that reply's `tool_call_started`, whichever verdict arrives first. (`docs/permissions.md`, \"What the log records\")",
    );
}

fn switched(after: &str, thinking: Option<&str>, credential: Option<&str>) -> Event {
    Event::ModelChanged(contract::events::ModelChanged {
        before: contract::events::ModelSettings {
            model: support::MODEL.into(),
            thinking: None,
            cache_lifetime: contract::events::CacheLifetime::OneHour,
            credential: Some("work".into()),
        },
        after: contract::events::ModelSettings {
            model: after.into(),
            thinking: thinking.map(str::to_owned),
            cache_lifetime: contract::events::CacheLifetime::OneHour,
            credential: credential.map(str::to_owned),
        },
        source: contract::events::SwitchSource::Driver,
    })
}

#[test]
fn resumed_folds_model_credential_and_thinking_from_the_last_switch() {
    let mut history = History::new(vec![]);
    history.write(preamble(Some("work")), None);
    history.write(
        switched("fake/second", Some("high"), Some("personal")),
        None,
    );
    history.write(switched("fake/third", None, None), None);
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds_of(&history.lines())),
        &(vec![
            "session_started",
            "preamble_built",
            "model_changed",
            "model_changed",
        ]
        .into_iter()
        .map(EventKind::from_name)
        .collect::<Vec<EventKind>>()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.model.as_deref(), Some("fake/third"));
    assert_eq!(resumed.credential, None);
    assert_eq!(resumed.thinking.as_deref(), None);
}

#[test]
fn resumed_folds_thinking_from_the_latest_preamble_without_a_switch() {
    let mut history = History::new(vec![]);
    let Event::PreambleBuilt(mut built) = preamble(None) else {
        panic!("preamble helper returns PreambleBuilt");
    };
    built.thinking = Some("high".into());
    history.write(Event::PreambleBuilt(built), None);
    history.freeze();

    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.thinking.as_deref(), Some("high"));
}

#[test]
fn resumed_keeps_the_switch_thinking_as_the_session_choice() {
    let mut history = History::new(vec![]);
    history.write(preamble(Some("work")), None);
    history.write(switched("fake/second", Some("high"), Some("work")), None);
    history.freeze();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds_of(&history.lines())),
        &(vec!["session_started", "preamble_built", "model_changed"]
            .into_iter()
            .map(EventKind::from_name)
            .collect::<Vec<EventKind>>()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let resumed = r#loop::resumed(&history.dir).unwrap();
    assert_eq!(resumed.thinking.as_deref(), Some("high"));
    assert_eq!(resumed.model.as_deref(), Some("fake/second"));
    assert_eq!(resumed.credential.as_deref(), Some("work"));
}

#[test]
fn resumed_thinking_seeds_the_session_choice_for_the_next_switch() {
    use std::sync::{Arc, Mutex};

    let mut history = History::new(vec![Scripted::text("Hello."), Scripted::text("Again.")]);
    history.write(preamble(Some("work")), None);
    history.write(switched("fake/second", Some("high"), Some("work")), None);
    history.freeze();

    let recorded: Arc<Mutex<Vec<Option<contract::ThinkingLevel>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&recorded);
    let next = Arc::new(ScriptedProvider::new(vec![Scripted::text("New.")]));
    let prepare: r#loop::Prepare = Arc::new(
        move |args: &contract::commands::ModelArgs,
              _label: Option<&str>,
              chosen: Option<contract::ThinkingLevel>| {
            seen.lock().unwrap().push(chosen);
            let thinking = match &args.thinking {
                Some(level) => Some(level.parse().map_err(|_| contract::inbox::Rejection {
                    code: contract::ErrorCode::InvalidArguments,
                    message: "bad thinking".into(),
                })?),
                None => chosen,
            };
            let kept = thinking.or(chosen);
            Ok(r#loop::Prepared {
                provider: Arc::clone(&next) as Arc<dyn contract::provider::Provider>,
                model: r#loop::Model {
                    reference: "fake/third".into(),
                    cost: None,
                    subscription: false,
                },
                thinking: kept,
                chosen: kept,
                credential: Some("work".into()),
                cache_lifetime: contract::events::CacheLifetime::OneHour,
                context_window: fakes::CONTEXT_WINDOW,
                addendum: None,
                compaction: r#loop::CompactionSettings::default(),
                reviewer: Err(contract::shapes::Failure {
                    code: contract::ErrorCode::NoModel,
                    message: r#loop::NO_MODEL_MESSAGE.into(),
                    retry_after_ms: None,
                    provider: None,
                }),
                web_search: r#loop::Hosted::Keep,
                notices: Vec::new(),
                applied: None,
                credential_files: Vec::new(),
                observe: None,
                reviewer_observe: None,
            })
        },
    );
    let looped = history
        .resume(Vec::new())
        .switcher(prepare, r#loop::Switchable { chosen: None });
    // A model-only switch after the resume is given the folded choice.
    history
        .inbox_tx
        .send(Delivery::Model(
            contract::commands::ModelArgs {
                model: "fake/third".into(),
                thinking: None,
            },
            support::ignore(),
        ))
        .unwrap();
    history
        .inbox_tx
        .send(Delivery::Prompt(support::message("go"), support::ignore()))
        .unwrap();
    history.run_to_close(looped, None);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![Some(contract::ThinkingLevel::High)],
        "the folded thinking seeds `chosen`"
    );
    // The resume starts the process on its session model, which differs
    // from the recorded one: it records that switch as a driver would
    // (`docs/events.md`, "`model_changed`"), then the inbox switches to
    // the third model.
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds_of(&history.lines())),
        &([
            &[
                "session_started",
                "preamble_built",
                "model_changed",
                "model_changed",
                "model_changed",
                "preamble_built",
                "opening_message",
                "turn_started",
            ],
            support::STEP,
            &[
                "assistant_message_started",
                "text_completed",
                "usage_recorded",
                "assistant_message_completed",
            ],
            support::ENDED,
        ]
        .concat()
        .into_iter()
        .map(EventKind::from_name)
        .collect::<Vec<EventKind>>()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

/// A `preamble_built` with `credential` and `lifetime`: `preamble` builds
/// the one-hour one.
fn preamble_with(credential: Option<&str>, lifetime: contract::events::CacheLifetime) -> Event {
    Event::PreambleBuilt(contract::events::PreambleBuilt {
        built_in_off: false,
        script_only: Vec::new(),
        reason: contract::events::PreambleReason::Start,
        model: MODEL.into(),
        context_window: 0,
        trigger_at: None,
        budget: None,
        thinking: None,
        tool_choice: "auto".into(),
        cache_lifetime: lifetime,
        credential: credential.map(str::to_owned),
        system_prompt: String::new(),
        tools: Vec::new(),
        replaced: Vec::new(),
    })
}

#[test]
fn a_resume_switching_the_label_records_model_changed_before_the_build() {
    use contract::events::CacheLifetime;
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(
        preamble_with(Some("work"), CacheLifetime::FiveMinutes),
        None,
    );
    history.freeze();

    let looped = history.resume_on(Vec::new(), Some("home"), CacheLifetime::OneHour);
    history.run_to_close(looped, Some("hi"));

    // The recorded settings are `before`, exactly as the log last had
    // them; the session's current ones are `after`
    // (`docs/events.md`, "`model_changed`").
    let new = history.new_lines();
    fakes::event_kinds::assert_order(
        &history.new_kinds(),
        ("model_changed", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let changed = new
        .iter()
        .find(|line| line.kind() == EventKind::ModelChanged)
        .unwrap();
    let preamble = new
        .iter()
        .find(|line| line.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(
        changed.payload["before"],
        serde_json::json!({
            "model": MODEL,
            "cache_lifetime": "5m",
            "credential": "work",
        })
    );
    assert_eq!(
        changed.payload["after"],
        serde_json::json!({
            "model": MODEL,
            "cache_lifetime": "1h",
            "credential": "home",
        })
    );
    assert_eq!(changed.payload["source"], "driver");
    assert_eq!(preamble.payload["reason"], "resume");
    assert_eq!(preamble.payload["credential"], "home");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::ModelChanged,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

impl History {
    /// As [`History::resume`], with the session on `model` with `thinking`:
    /// what a resume that starts the process runs on after `--model`
    /// (`docs/model-routing.md`, "Choosing the model"). Renews the inbox,
    /// as a second resume in one test must.
    fn resume_with(
        &mut self,
        tools: Vec<(String, Arc<dyn Tool>)>,
        model: &str,
        thinking: Option<contract::ThinkingLevel>,
    ) -> Loop {
        // A second resume in one test: the first took the inbox, so renew
        // it before resuming.
        let (tx, rx) = mpsc::channel();
        self.inbox_tx = tx;
        self.inbox_rx = Some(rx);
        let recorded = r#loop::resumed(&self.dir).unwrap().credential;
        let mut prompt = self.prompt();
        prompt.credential = recorded;
        prompt.thinking = thinking;
        self.resume_session(
            tools,
            Model {
                reference: model.into(),
                cost: None,
                subscription: false,
            },
            prompt,
        )
    }
}

#[test]
fn a_resume_switching_the_model_drops_the_recorded_reasoning() {
    use contract::provider::Input;
    let mut history = History::new(vec![
        support::reasoning_reply("old thought", "Hello."),
        Scripted::text("Again."),
    ]);
    let looped = history.resume_headless(Vec::new());
    history.run_to_close(looped, Some("one"));
    history.freeze();

    // The session now runs on another model reference, as a `--model`
    // resume that starts the process does.
    let looped = history.resume_with(Vec::new(), "fake/model-2", None);
    history.run_to_close(looped, Some("two"));

    // The switch is recorded before the resumed build, with the recorded
    // settings as `before`.
    let new = history.new_lines();
    fakes::event_kinds::assert_order(
        &history.new_kinds(),
        ("model_changed", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let changed = new
        .iter()
        .find(|line| line.kind() == EventKind::ModelChanged)
        .unwrap();
    let preamble = new
        .iter()
        .find(|line| line.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(changed.payload["before"]["model"], support::MODEL);
    assert_eq!(changed.payload["after"]["model"], "fake/model-2");
    assert_eq!(changed.payload["source"], "driver");
    assert_eq!(preamble.payload["model"], "fake/model-2");
    // The recorded model's reasoning keeps its producer's stamp, so the
    // request layer sends it only to that model and the new model never
    // sees it (`docs/loop.md`, "What the model is sent").
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 2);
    let reasoning: Vec<&String> = requests[1]
        .conversation
        .iter()
        .filter_map(|input| match input {
            Input::Reasoning { model, .. } => Some(model),
            Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. }
            | Input::User { .. }
            | Input::Assistant { .. } => None,
        })
        .collect();
    assert_eq!(
        reasoning,
        [support::MODEL],
        "{:#?}",
        requests[1].conversation
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::ModelChanged,
            EventKind::PreambleBuilt,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_resume_switching_only_thinking_records_one_model_changed() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    let mut built = preamble_with(None, contract::events::CacheLifetime::OneHour);
    if let Event::PreambleBuilt(inner) = &mut built {
        inner.thinking = Some("low".into());
    }
    history.write(built, None);
    history.freeze();

    let looped = history.resume_with(
        Vec::new(),
        support::MODEL,
        Some(contract::ThinkingLevel::High),
    );
    history.run_to_close(looped, Some("hi"));

    let new = history.new_lines();
    let changed = new
        .iter()
        .find(|line| line.kind() == EventKind::ModelChanged)
        .unwrap();
    assert_eq!(changed.payload["before"]["model"], support::MODEL);
    assert_eq!(changed.payload["before"]["thinking"], "low");
    assert_eq!(changed.payload["after"]["model"], support::MODEL);
    assert_eq!(changed.payload["after"]["thinking"], "high");
    assert_eq!(changed.payload["source"], "driver");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::ModelChanged,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_resume_after_a_switch_records_the_switch_after_as_before() {
    use contract::events::CacheLifetime;
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(preamble(Some("work")), None);
    history.write(switched("fake/second", None, Some("personal")), None);
    history.freeze();

    let looped = history.resume_on(Vec::new(), Some("home"), CacheLifetime::OneHour);
    history.run_to_close(looped, Some("hi"));

    let new = history.new_lines();
    let changed = new
        .iter()
        .find(|line| line.kind() == EventKind::ModelChanged)
        .unwrap();
    assert_eq!(changed.payload["before"]["model"], "fake/second");
    assert_eq!(changed.payload["before"]["credential"], "personal");
    assert_eq!(changed.payload["after"]["credential"], "home");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::ModelChanged,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_resume_with_the_recorded_label_records_nothing() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(preamble(Some("work")), None);
    history.freeze();

    let looped = history.resume_on(
        Vec::new(),
        Some("work"),
        contract::events::CacheLifetime::OneHour,
    );
    history.run(looped, "hi");

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_resume_with_a_label_but_no_recorded_one_records_nothing() {
    // A valid `preamble_built` without the `credential` field folds to
    // settings with `credential: None`: no label to switch from.
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(preamble(None), None);
    history.freeze();

    let looped = history.resume_on(
        Vec::new(),
        Some("home"),
        contract::events::CacheLifetime::OneHour,
    );
    history.run(looped, "hi");

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_resume_with_a_label_but_no_recorded_settings_records_nothing() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.freeze();

    let looped = history.resume_on(
        Vec::new(),
        Some("home"),
        contract::events::CacheLifetime::OneHour,
    );
    history.run(looped, "hi");

    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn a_resume_switching_the_label_marks_orphans_first() {
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(preamble(Some("work")), None);
    history.write(job_started("j_a"), Some("a_1"));
    history.freeze();

    let looped = history.resume_on(
        Vec::new(),
        Some("home"),
        contract::events::CacheLifetime::OneHour,
    );
    history.run_to_close(looped, Some("hi"));

    let new = history.new_lines();
    assert_eq!(new[0].kind(), EventKind::JobCompleted);
    assert_orphaned(&new[0], "j_a");
    assert_eq!(new[1].kind(), EventKind::ModelChanged);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::JobCompleted,
            EventKind::ModelChanged,
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

fn naming_tool(name: &'static str, called: &str) -> Arc<support::TestTool> {
    let mut tool = support::TestTool::reads(name, "Named.");
    tool.output.control = Some(contract::events::Control {
        compact: None,
        questions: None,
        skill: None,
        name: Some(called.into()),
    });
    Arc::new(tool)
}

fn named(name: Option<&str>, by: contract::events::NamedBy) -> Event {
    Event::SessionNamed(contract::events::SessionNamed {
        name: name.map(str::to_owned),
        by,
    })
}

fn naming_script() -> Vec<Scripted> {
    vec![
        support::calls_reply("", &[("name", json!({"city": "Paris"}))]),
        Scripted::text("Done."),
    ]
}

#[test]
fn a_pinned_history_fails_the_naming_call() {
    use contract::events::NamedBy;
    let tool = naming_tool("name", "Theirs");
    let mut history = History::new(naming_script());
    history.write(user_turn("one"), None);
    history.write(named(Some("Mine"), NamedBy::Person), Some("a_0"));
    history.freeze();

    let looped = history.resume(tools_of(&[&tool]));
    let outcome = history.run(looped, "hi");
    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    let kinds = history.new_kinds();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let done = new_of(&history, "tool_call_completed");
    assert_eq!(done.len(), 1, "{kinds:?}");
    assert_eq!(done[0].payload["status"], "failed");
    assert_eq!(done[0].payload["error"]["code"], "name_pinned");
    assert_eq!(
        done[0].payload["error"]["message"],
        "the person named this session"
    );
    assert_eq!(
        done[0].payload["content"],
        json!([{"type": "text", "text": "the person named this session"}])
    );
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 2);
    let result = requests[1]
        .conversation
        .iter()
        .find_map(|input| match input {
            Input::ToolResult { text, is_error, .. } if *is_error => Some(text.clone()),
            Input::ToolResult { .. } | Input::ToolSearchResult { .. } => None,
            Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. } => None,
        })
        .expect("an error tool result");
    assert_eq!(result, "the person named this session");
}

#[test]
fn a_cleared_person_name_unpins_the_session() {
    use contract::events::NamedBy;
    let tool = naming_tool("name", "Theirs");
    let mut history = History::new(naming_script());
    history.write(user_turn("one"), None);
    history.write(named(Some("Mine"), NamedBy::Person), Some("a_0"));
    history.write(named(None, NamedBy::Person), Some("a_1"));
    history.freeze();

    let looped = history.resume(tools_of(&[&tool]));
    let outcome = history.run(looped, "hi");
    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::ToolCallStarted,
            EventKind::SessionNamed,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let named_lines = new_of(&history, "session_named");
    assert_eq!(named_lines.len(), 1, "{:?}", history.new_kinds());
    assert_eq!(named_lines[0].payload["name"], "Theirs");
    assert_eq!(named_lines[0].payload["by"], "model");
}

#[test]
fn a_model_name_never_pins_the_session() {
    use contract::events::NamedBy;
    let tool = naming_tool("name", "Theirs");
    let mut history = History::new(naming_script());
    history.write(user_turn("one"), None);
    history.write(named(Some("Old"), NamedBy::Model), Some("a_0"));
    history.freeze();

    let looped = history.resume(tools_of(&[&tool]));
    let outcome = history.run(looped, "hi");
    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::ToolCallStarted,
            EventKind::SessionNamed,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let named_lines = new_of(&history, "session_named");
    assert_eq!(named_lines.len(), 1, "{:?}", history.new_kinds());
    assert_eq!(named_lines[0].payload["name"], "Theirs");
}

#[test]
fn a_person_name_before_a_compaction_still_pins_the_session() {
    use contract::events::{NamedBy, Outcome};
    let tool = naming_tool("name", "Theirs");
    let mut history = History::new(naming_script());
    history.write(user_turn("one"), None);
    history.write(named(Some("Mine"), NamedBy::Person), Some("a_0"));
    history.write(support::compaction_started(), Some("a_1"));
    history.write(
        support::compaction_done(Outcome::Completed, &[]),
        Some("a_1"),
    );
    history.freeze();

    let looped = history.resume(tools_of(&[&tool]));
    let outcome = history.run(looped, "hi");
    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let done = new_of(&history, "tool_call_completed");
    assert_eq!(done.len(), 1, "{:?}", history.new_kinds());
    assert_eq!(done[0].payload["error"]["code"], "name_pinned");
}

#[test]
fn known_hosts_resume_restores_every_source_but_reviews_an_unknown_host() {
    use contract::events::{EventKind, InstructionFile, InstructionReason, InstructionSent};
    use contract::shapes::Effect;
    let names = ["person", "instructions", "surfaced", "allowed", "unknown"];
    let calls: Vec<_> = names.iter().map(|name| (*name, support::paris())).collect();
    let mut history = History::new(vec![
        support::calls_reply("", &calls),
        Scripted::text("Done."),
    ]);
    history.write(user_turn("Read https://person.test/"), None);
    history.write(
        Event::InstructionFile(InstructionFile {
            path: "AGENTS.md".into(),
            reason: InstructionReason::OwnEdit,
            extension: None,
            content: Some("https://instructions.test/".into()),
            sent: InstructionSent::Full,
            size: None,
        }),
        None,
    );
    let mut surfaced = completed_event("Page text https://unknown.test/");
    if let Event::ToolCallCompleted(result) = &mut surfaced {
        result.hosts_surfaced = vec!["https://surfaced.test/".into()];
    }
    history.write(surfaced, Some("source"));
    history.write(
        Event::PermissionResolved(PermissionResolved {
            request_id: None,
            decision: Decision::Allow,
            decided_by: DecidedBy::Person,
            reason: None,
            feedback: None,
            grant: None,
            rule: None,
            reviewer: None,
            call: None,
            error: None,
            hosts: Some(vec!["https://allowed.test/".into()]),
        }),
        Some("earlier"),
    );
    history.write(
        Event::TurnCompleted(contract::events::TurnCompleted {
            outcome: contract::events::TurnOutcome::Completed,
            error: None,
            questions: None,
        }),
        None,
    );
    history.freeze();
    let tools: Vec<_> = names
        .iter()
        .map(|name| {
            let mut tool =
                support::TestTool::declaring(name, "Fetched.", vec![Effect::Network], None);
            tool.hosts = Some(vec![format!("https://{name}.test/path?q=1")]);
            Arc::new(tool)
        })
        .collect();
    let reviewer = Arc::new(ScriptedProvider::new(vec![
        Scripted::text("allow"),
        Scripted::text("allow"),
    ]));
    let looped = history
        .resume(
            tools
                .iter()
                .map(|tool| ("builtin".into(), tool.clone() as Arc<dyn Tool>))
                .collect(),
        )
        .reviewer(
            Ok(r#loop::Reviewer {
                provider: reviewer.clone(),
                model: Model {
                    reference: "fake/reviewer-1".into(),
                    cost: None,
                    subscription: false,
                },
                cache_lifetime: contract::events::CacheLifetime::OneHour,
                reviewer_history_cutting: true,
                context_window: fakes::CONTEXT_WINDOW,
                thinking_levels: vec![],
            }),
            r#loop::BlockLimits::default(),
        );
    assert_eq!(
        history.run(looped, "continue"),
        contract::events::TurnOutcome::Completed
    );
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::PreambleBuilt,
            EventKind::OpeningMessage,
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::ToolCallRequested,
            EventKind::ToolCallRequested,
            EventKind::ToolCallRequested,
            EventKind::ToolCallRequested,
            EventKind::ToolCallRequested,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::UsageRecorded,
            EventKind::PermissionResolved,
            EventKind::UsageRecorded,
            EventKind::PermissionResolved,
            EventKind::ToolCallStarted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::ToolCallCompleted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::UsageRecorded,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(reviewer.requests().len(), 2);
    let resolved: Vec<_> = history
        .new_lines()
        .into_iter()
        .filter(|line| line.kind() == EventKind::PermissionResolved)
        .collect();
    assert_eq!(resolved.len(), 2);
    for (line, host) in resolved.iter().zip(["instructions", "unknown"]) {
        assert_eq!(
            line.payload["hosts"],
            json!([format!("https://{host}.test/path?q=1")])
        );
        assert_eq!(line.payload["decision"], "allow");
        assert_eq!(line.payload["decided_by"], "reviewer");
    }
    for tool in tools {
        assert_eq!(tool.ran().len(), 1);
    }
}

fn usage_copy(id: &str, cost: Option<f64>, origin: &str) -> Event {
    let Event::UsageRecorded(mut line) = History::usage(id, MODEL, cost) else {
        panic!("the test usage is a usage_recorded");
    };
    line.origin_session_id = Some(support::fixture_id(origin));
    Event::UsageRecorded(line)
}

fn delegate_started(job: &str, session: &str) -> Event {
    Event::DelegateStarted(contract::events::DelegateStarted {
        job_id: contract::JobId(job.into()),
        delegate_session_id: support::fixture_id(session),
        model: MODEL.into(),
        workspace: "/w".into(),
        worktree: None,
        forked_from: None,
    })
}

fn stage_delegate(history: &History, session: &str) -> Arc<Log> {
    Arc::new(
        Log::create(
            history.root.path(),
            support::fixture_id(session),
            Arc::clone(&history.clock) as Arc<dyn contract::clock::Clock>,
        )
        .unwrap(),
    )
}

/// Resumes for the backfill's side effects only: no model switch, so no
/// `model_changed`; no reviewer and no turns run.
fn resume_for_backfill(history: &mut History) -> r#loop::Summary {
    resume_with_finish(history, None)
}

/// Resumes as [`resume_for_backfill`] does, with the settle's worktree
/// inspection installed: the settled finish reports through `finish`, or
/// with no worktree when it is `None`.
fn resume_with_finish(
    history: &mut History,
    finish: Option<contract::jobs::FinishWorktree>,
) -> r#loop::Summary {
    let (tx, rx) = mpsc::channel();
    drop(tx);
    let mut folded = r#loop::resumed(&history.dir).unwrap();
    folded.settle_finish = finish;
    let looped = Loop::resume(
        r#loop::Session {
            log: Arc::clone(&history.log),
            provider: Arc::clone(&history.provider) as Arc<dyn Provider>,
            model: History::model(),
            prompt: history.prompt(),
            inbox: rx,
            tools: Vec::new(),
            permissions: r#loop::Permissions {
                workspace: history.workspace.clone(),
                credentials: history.credentials.clone(),
                credential_files: Vec::new(),
                rules: history.rules.clone(),
            },
        },
        folded,
    )
    .unwrap();
    history.run_to_close(looped, None)
}

fn copies_of(lines: &[Envelope], generation: &str) -> Vec<Envelope> {
    lines
        .iter()
        .filter(|line| {
            line.kind() == EventKind::UsageRecorded && line.payload["generation_id"] == generation
        })
        .cloned()
        .collect()
}

/// The exited totals over the resumed loop's summary, as its ledger folds
/// it: the spend the backfilled copies leave behind. Only what the resume
/// wrote counts: lines an earlier process left behind are that process's,
/// never this one's (`docs/events.md`, `fiber_exited`).
fn exited_cost(history: &History, summary: &r#loop::Summary) -> Option<f64> {
    r#loop::fiber_exited(&history.log, summary, Ok(()), false, None).unwrap();
    let all = log::read(&history.dir).unwrap();
    let exited = all.last().unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &[exited.kind()],
        &[EventKind::FiberExited],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    exited.payload["usage"]["cost"].as_f64()
}

#[test]
fn an_orphaned_delegate_s_records_are_backfilled_after_its_orphan_marking() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    // The delegate's log holds an initial record and its correction; the
    // parent copied neither before crashing. No terminal event is written:
    // the released lock below is the completion edge, not any last line.
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.10)), None, None)
        .unwrap();
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.18)), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    let looped = resume_for_backfill(&mut history);
    // The orphan is marked before the backfill's copies: `job_completed`
    // first, then the delegate's records in delegate-log order, each
    // naming the delegate as the origin.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::JobCompleted,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let found = copies_of(&history.new_lines(), "g_1");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].payload["cost"], 0.10);
    assert_eq!(found[1].payload["cost"], 0.18);
    for line in &found {
        assert!(line.action_id.is_none());
        assert!(line.turn_id.is_none());
        assert_eq!(line.payload["origin_session_id"], "s_6368696c64000000");
    }
    assert_eq!(exited_cost(&history, &looped), Some(0.18));
}

#[test]
fn a_backfill_skips_the_records_the_parent_already_copied() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    // The initial record reached the parent live, before the crash.
    history.write(usage_copy("g_1", Some(0.10), "s_child"), None);
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.10)), None, None)
        .unwrap();
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.18)), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    let looped = resume_for_backfill(&mut history);
    // Only the correction is appended: the already-copied prefix is
    // skipped by ordered occurrence, even though the ledger's latest
    // value already equals the correction's.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted, EventKind::UsageRecorded]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let found = copies_of(&history.new_lines(), "g_1");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].payload["cost"], 0.18);
    assert_eq!(found[0].payload["origin_session_id"], "s_6368696c64000000");
    assert_eq!(exited_cost(&history, &looped), Some(0.18));
}

/// `event` as an ephemeral line of `session`: a `usage_recorded` with no
/// `seq`, which no resume counts or copies.
fn ephemeral(session: &str, event: &Event) -> Envelope {
    Envelope {
        kind: EventKind::from_name(event.kind()),
        session_id: support::fixture_id(session),
        ts: 1,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: None,
        payload: event.payload().unwrap(),
    }
}

#[test]
fn a_backfill_does_not_count_an_ephemeral_copy_as_the_parents() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    // The parent log holds only an ephemeral copy: it is no durable
    // record, so the delegate's line is still missing.
    append_raw(
        &history.dir,
        &ephemeral("s_parent", &usage_copy("g_1", Some(0.10), "s_child")),
    );
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.10)), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted, EventKind::UsageRecorded]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(copies_of(&history.new_lines(), "g_1").len(), 1);
}

#[test]
fn a_backfill_skips_an_ephemeral_line_in_the_delegates_log() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.10)), None, None)
        .unwrap();
    drop(delegate);
    append_raw(
        &history
            .root
            .path()
            .join(support::fixture_id("s_child").as_str()),
        &ephemeral("s_child", &History::usage("g_2", MODEL, Some(0.50))),
    );
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted, EventKind::UsageRecorded]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(copies_of(&history.new_lines(), "g_2").is_empty());
}

#[test]
fn a_backfill_appends_nothing_the_parent_already_holds() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    history.write(usage_copy("g_1", Some(0.10), "s_child"), None);
    history.write(usage_copy("g_1", Some(0.18), "s_child"), None);
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.10)), None, None)
        .unwrap();
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.18)), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    let looped = resume_for_backfill(&mut history);
    // The orphan is still marked, but no copy is appended twice.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    // The exit reports this process's calls only: the resume wrote no
    // usage, so the cost is 0, not the earlier process's 0.18
    // (`docs/events.md`, `fiber_exited`: `usage` is "this process's model
    // calls for the session").
    assert_eq!(exited_cost(&history, &looped), Some(0.0));
}

#[test]
fn a_backfill_matches_occurrences_in_order_not_the_latest_value() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    // The parent holds only the first A of the delegate's A, B, A: the
    // ledger's latest value already equals the last record, yet the
    // middle correction and the repeated payload are both missing.
    history.write(usage_copy("g_1", Some(0.10), "s_child"), None);
    let delegate = stage_delegate(&history, "s_child");
    for cost in [Some(0.10), Some(0.15), Some(0.10)] {
        delegate
            .append(&History::usage("g_1", MODEL, cost), None, None)
            .unwrap();
    }
    drop(delegate);
    history.freeze();

    let looped = resume_for_backfill(&mut history);
    // Occurrence matching appends B and the second A: comparing against
    // the latest value would have appended nothing.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::JobCompleted,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let found = copies_of(&history.new_lines(), "g_1");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].payload["cost"], 0.15);
    assert_eq!(found[1].payload["cost"], 0.10);
    assert_eq!(exited_cost(&history, &looped), Some(0.10));
}

#[test]
fn a_resume_after_a_backfill_appends_no_further_copies() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.10)), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted, EventKind::UsageRecorded]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    history.freeze();
    // The first resume settled the orphan and copied the record: the
    // second finds no orphan and no missing copy, and writes nothing.
    drop(resume_for_backfill(&mut history));
    assert!(history.new_kinds().is_empty());
}

#[test]
fn a_backfill_keeps_generations_and_grandchild_origins_distinct() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    history.write(usage_copy("g_1", Some(0.25), "s_child"), None);
    // Interleaved generations, and a line whose origin a grandchild
    // already set: the parent holds none of them.
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.25)), None, None)
        .unwrap();
    delegate
        .append(&History::usage("g_2", MODEL, Some(0.125)), None, None)
        .unwrap();
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.5)), None, None)
        .unwrap();
    let Event::UsageRecorded(mut grand) = History::usage("g_3", MODEL, Some(0.125)) else {
        panic!("the test usage is a usage_recorded");
    };
    grand.origin_session_id =
        Some(SessionId::parse("s_c49aa7853b0ccd37").expect("canonical session ID"));
    delegate
        .append(&Event::UsageRecorded(grand), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    let looped = resume_for_backfill(&mut history);
    // Delegate-log order after the already-copied g_1 prefix: the g_2
    // record names the direct delegate, the grandchild's line still names
    // the grandchild.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::JobCompleted,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let lines = history.new_lines();
    let usages: Vec<_> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::UsageRecorded)
        .collect();
    assert_eq!(usages[0].payload["generation_id"], "g_2");
    assert_eq!(usages[0].payload["origin_session_id"], "s_6368696c64000000");
    assert_eq!(usages[1].payload["generation_id"], "g_1");
    assert_eq!(usages[1].payload["cost"], 0.5);
    assert_eq!(usages[1].payload["origin_session_id"], "s_6368696c64000000");
    assert_eq!(usages[2].payload["generation_id"], "g_3");
    assert_eq!(usages[2].payload["origin_session_id"], "s_c49aa7853b0ccd37");
    assert_eq!(exited_cost(&history, &looped), Some(0.75));
}

#[test]
fn a_mapped_orphan_without_a_log_keeps_its_marking_and_copies_nothing() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_9"), None);
    history.write(delegate_started("j_9", "s_gone"), None);
    // No delegate directory was staged: the log is gone with its writer.
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let marked: Vec<_> = history
        .new_lines()
        .into_iter()
        .filter(|line| line.kind() == EventKind::JobCompleted)
        .collect();
    assert_eq!(marked.len(), 1);
    assert_eq!(marked[0].payload["job_id"], "j_9");
}

#[test]
fn an_orphan_without_a_delegate_start_copies_nothing() {
    let mut history = History::new(Vec::new());
    // No `delegate_started`: nothing maps the job to a delegate log.
    history.write(job_started("j_8"), None);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

/// A delegate log's clean exit, as the writer left it: the exit code with
/// the final message the parent delivers.
fn exited_with_message(text: &str) -> Event {
    settle_exit(0, Some(text), None)
}

/// A delegate log's exit line: the code, the final message when one was
/// left, and the failure when the process reported one.
fn settle_exit(code: i32, text: Option<&str>, error: Option<contract::shapes::Failure>) -> Event {
    Event::FiberExited(contract::events::FiberExited {
        exit_code: code,
        usage: contract::shapes::Usage {
            tokens: Tokens {
                input: 0,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 0,
            },
            cost: Some(0.0),
            subscription_cost: 0.0,
        },
        final_message: text.map(|text| contract::events::FinalMessage {
            final_action_id: ActionId("a_9".into()),
            text: text.into(),
        }),
        error,
        suspended_on: None,
        questions: None,
    })
}

/// The parent side of the settle pair: two Fiber delegates started and
/// never ended, `s_settle`'s log ending in a clean `fiber_exited` with a
/// final message, `s_orphan`'s log holding no exit.
fn two_delegate_history() -> History {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_settle"), None);
    history.write(delegate_started("j_settle", "s_settle"), None);
    history.write(job_started("j_orphan"), None);
    history.write(delegate_started("j_orphan", "s_orphan"), None);
    let settle = stage_delegate(&history, "s_settle");
    settle.append(&fiber_started(), None, None).unwrap();
    settle
        .append(&exited_with_message("migrated 3 queries"), None, None)
        .unwrap();
    drop(settle);
    let orphan = stage_delegate(&history, "s_orphan");
    orphan.append(&fiber_started(), None, None).unwrap();
    drop(orphan);
    history.freeze();
    history
}

#[test]
fn a_resumed_parent_settles_a_delegate() {
    let mut history = two_delegate_history();
    drop(resume_for_backfill(&mut history));
    let lines = history.new_lines();
    // The settled job reports the delegate's clean exit, not a death: the
    // content pins the bug, not the mere presence of a report.
    let completed = lines
        .iter()
        .find(|line| line.kind() == EventKind::JobCompleted && line.payload["job_id"] == "j_settle")
        .unwrap();
    assert_eq!(completed.payload["status"], "completed");
    let finished = lines
        .iter()
        .find(|line| {
            line.kind() == EventKind::DelegateFinished && line.payload["job_id"] == "j_settle"
        })
        .unwrap();
    assert_eq!(finished.payload["text"], "migrated 3 queries");
    // The settled pair first, in orphan order: the finish immediately
    // before its completion, then the still-orphaned job.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::DelegateFinished,
            EventKind::JobCompleted,
            EventKind::JobCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[0].payload["job_id"], "j_settle");
    assert_eq!(lines[1].payload["job_id"], "j_settle");
    assert_eq!(lines[2].payload["job_id"], "j_orphan");
}

#[test]
fn a_resumed_parent_orphans_a_delegate() {
    let mut history = two_delegate_history();
    drop(resume_for_backfill(&mut history));
    let lines = history.new_lines();
    // No `fiber_exited` in the log: the orphan marking stands, with the
    // orphaned code and message.
    let marked = lines
        .iter()
        .find(|line| line.kind() == EventKind::JobCompleted && line.payload["job_id"] == "j_orphan")
        .unwrap();
    assert_eq!(marked.payload["status"], "failed");
    assert_eq!(marked.payload["error"]["code"], "orphaned");
    assert_eq!(
        marked.payload["error"]["message"],
        "The process that ran this job died; it may still be running."
    );
}

#[test]
fn a_settle_skips_a_missing_delegate_log() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_9"), None);
    history.write(delegate_started("j_9", "s_gone"), None);
    // No delegate directory was staged: the log is gone with its writer,
    // so the settle skips it and the orphan marking stands.
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let lines = history.new_lines();
    let marked = lines
        .iter()
        .find(|line| line.payload["job_id"] == "j_9")
        .unwrap();
    assert_eq!(marked.payload["status"], "failed");
    assert_eq!(marked.payload["error"]["code"], "orphaned");
}

#[test]
fn a_settled_large_message_cuts_text_and_records_artifact() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_big"), None);
    history.write(delegate_started("j_big", "s_big"), None);
    let delegate = stage_delegate(&history, "s_big");
    delegate.append(&fiber_started(), None, None).unwrap();
    // Over the 16 KiB bound, so the settle cuts it as the live path does.
    let full = "x".repeat(17_000);
    delegate
        .append(&settle_exit(0, Some(&full), None), None, None)
        .unwrap();
    let final_file = delegate.dir().join("artifacts/final.md");
    drop(delegate);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::DelegateFinished, EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let lines = history.new_lines();
    assert_eq!(lines[0].payload["job_id"], "j_big");
    let text = lines[0].payload["text"].as_str().unwrap();
    assert!(text.len() < full.len(), "the text is cut: {}", text.len());
    assert!(text.starts_with(&"x".repeat(16_384)));
    assert!(text.contains("bytes cut"), "{text}");
    assert_eq!(lines[0].payload["artifact"], "artifacts/final.md");
    assert_eq!(
        lines[0].payload["artifact_absolute"],
        final_file.display().to_string()
    );
    assert!(
        text.contains(&final_file.display().to_string()),
        "the cut notice names the file: {text}"
    );
    assert_eq!(lines[1].payload["status"], "completed");
    // The full text survives in the delegate's own final-message file.
    let saved = std::fs::read(&final_file).unwrap();
    assert_eq!(saved, full.as_bytes());
}

#[test]
fn a_settled_delegate_finish_is_redacted_before_completion_and_backfill() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_redact"), None);
    history.write(delegate_started("j_redact", "s_redact"), None);
    let delegate = stage_delegate(&history, "s_redact");
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&History::usage("g_redact", MODEL, Some(0.25)), None, None)
        .unwrap();
    delegate
        .append(
            &settle_exit(0, Some("token TOKEN-1234 here"), None),
            None,
            None,
        )
        .unwrap();
    let final_file = delegate.dir().join("artifacts/final.md");
    drop(delegate);
    history.freeze();

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hooks = Arc::new(RewriteHooks {
        to: String::new(),
        settlement_seen: Some(Arc::clone(&seen)),
    });
    let looped = history
        .resume(Vec::new())
        .hooks(hooks as Arc<dyn contract::hook::Hooks>);
    history.run_to_close(looped, None);

    let lines = history.new_lines();
    fakes::event_kinds::assert_kinds_multiset(
        &lines[..3]
            .iter()
            .map(|line| line.kind())
            .collect::<Vec<_>>(),
        &[
            EventKind::DelegateFinished,
            EventKind::JobCompleted,
            EventKind::UsageRecorded,
        ],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[0].payload["text"], "token [redacted] here");
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[(
            "shell".to_owned(),
            "token TOKEN-1234 here".to_owned(),
            Some(contract::hook::JobDelivery::Delegate)
        )]
    );
    assert_eq!(std::fs::read(final_file).unwrap(), b"token [redacted] here");
}

#[test]
fn a_current_run_finish_without_completion_is_not_written_twice() {
    let mut history = History::new(vec![Scripted::text("Noted.")]);
    history.write(job_started("j_duplicate"), None);
    history.write(delegate_started("j_duplicate", "s_duplicate"), None);
    let Event::FiberExited(exit) = settle_exit(0, Some("already recorded"), None) else {
        unreachable!();
    };
    let prior_finish =
        Event::DelegateFinished(exit.delegate_finished(&contract::JobId("j_duplicate".into())));
    history.write(prior_finish, None);
    let delegate = stage_delegate(&history, "s_duplicate");
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(0, Some("already recorded"), None), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hooks = Arc::new(RewriteHooks {
        to: String::new(),
        settlement_seen: Some(Arc::clone(&seen)),
    });
    let looped = history
        .resume(Vec::new())
        .hooks(hooks as Arc<dyn contract::hook::Hooks>);
    history.run_to_close(looped, Some("continue"));
    assert!(seen.lock().unwrap().is_empty());

    let lines = history.new_lines();
    let completions = lines
        .iter()
        .filter(|line| line.kind() == EventKind::JobCompleted)
        .collect::<Vec<_>>();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].payload["job_id"], "j_duplicate");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.kind() == EventKind::DelegateFinished)
            .count(),
        0
    );
    let requests = history.provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].conversation.iter().any(|input| matches!(input,
        Input::User { text, .. } if text.contains("j_duplicate")
    )));
}

#[test]
fn a_previous_run_finish_does_not_suppress_the_current_run_finish() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_reopened"), None);
    history.write(delegate_started("j_reopened", "s_reopened"), None);
    let Event::FiberExited(exit) = settle_exit(0, Some("old"), None) else {
        unreachable!();
    };
    let old_finish =
        Event::DelegateFinished(exit.delegate_finished(&contract::JobId("j_reopened".into())));
    history.write(old_finish, None);
    history.write(job_started("j_reopened"), None);
    let delegate = stage_delegate(&history, "s_reopened");
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(1, Some("new"), None), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    let lines = history.new_lines();
    assert_eq!(lines.len(), 2);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[EventKind::DelegateFinished, EventKind::JobCompleted],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds(&lines),
        ("delegate_finished", "job_completed"),
        fakes::event_kinds::Relation::JustBefore,
        "If the keeper already wrote `job_completed`, the resumed parent stages only the missing `delegate_finished` after it. Otherwise, it settles the job from the delegate's exit code and outcome, final message and isolated-worktree state, with `delegate_finished` immediately before `job_completed`. (`docs/delegates.md`, \"Resume\")",
    );
    let finished = lines
        .iter()
        .find(|line| line.kind() == EventKind::DelegateFinished)
        .unwrap();
    assert_eq!(finished.payload["text"], "new");
}

#[test]
fn a_current_parent_run_without_a_matching_delegate_start_stays_orphaned() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_no_start"), None);
    history.write(delegate_started("j_no_start", "s_no_start"), None);
    let delegate = stage_delegate(&history, "s_no_start");
    delegate
        .append(&settle_exit(0, Some("unmatched exit"), None), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let completed = &history.new_lines()[0];
    assert_eq!(completed.payload["status"], "failed");
    assert_eq!(completed.payload["error"]["code"], "orphaned");
}

#[test]
fn a_delegate_exit_from_a_run_without_a_parent_start_does_not_settle_the_job() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_mismatch"), None);
    history.write(delegate_started("j_mismatch", "s_mismatch"), None);
    let delegate = stage_delegate(&history, "s_mismatch");
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(0, Some("first run"), None), None, None)
        .unwrap();
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(1, Some("unmatched run"), None), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let completed = &history.new_lines()[0];
    assert_eq!(completed.payload["status"], "failed");
    assert_eq!(completed.payload["error"]["code"], "orphaned");
}

#[test]
fn two_parent_starts_settle_only_from_the_matching_latest_delegate_run() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_two_runs"), None);
    history.write(delegate_started("j_two_runs", "s_two_runs"), None);
    history.write(job_started("j_two_runs"), None);
    let delegate = stage_delegate(&history, "s_two_runs");
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(0, Some("old answer"), None), None, None)
        .unwrap();
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(1, Some("current answer"), None), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    let lines = history.new_lines();
    assert_eq!(lines.len(), 2);
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[EventKind::DelegateFinished, EventKind::JobCompleted],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds(&lines),
        ("delegate_finished", "job_completed"),
        fakes::event_kinds::Relation::JustBefore,
        "If the keeper already wrote `job_completed`, the resumed parent stages only the missing `delegate_finished` after it. Otherwise, it settles the job from the delegate's exit code and outcome, final message and isolated-worktree state, with `delegate_finished` immediately before `job_completed`. (`docs/delegates.md`, \"Resume\")",
    );
    let finished = lines
        .iter()
        .find(|line| line.kind() == EventKind::DelegateFinished)
        .unwrap();
    let completed = lines
        .iter()
        .find(|line| line.kind() == EventKind::JobCompleted)
        .unwrap();
    assert_eq!(finished.payload["text"], "current answer");
    assert_eq!(completed.payload["process"]["exit_code"], 1);
}

#[test]
fn a_stale_exit_from_an_earlier_run_keeps_the_orphan_standing() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_stale"), None);
    history.write(delegate_started("j_stale", "s_stale"), None);
    let delegate = stage_delegate(&history, "s_stale");
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(0, Some("stale"), None), None, None)
        .unwrap();
    // A later run started and never exited: the earlier exit is stale, so
    // no exit settles the job even though the log holds one.
    delegate.append(&fiber_started(), None, None).unwrap();
    drop(delegate);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let lines = history.new_lines();
    assert_eq!(lines[0].payload["job_id"], "j_stale");
    assert_eq!(lines[0].payload["status"], "failed");
    assert_eq!(lines[0].payload["error"]["code"], "orphaned");
}

#[test]
fn a_settled_completion_carries_the_logged_exit_code() {
    let mut history = History::new(Vec::new());
    for (job, session) in [
        ("j_zero", "s_zero"),
        ("j_nonzero", "s_nonzero"),
        ("j_error", "s_error"),
    ] {
        history.write(job_started(job), None);
        history.write(delegate_started(job, session), None);
    }
    let zero = stage_delegate(&history, "s_zero");
    zero.append(&fiber_started(), None, None).unwrap();
    zero.append(&settle_exit(0, Some("done"), None), None, None)
        .unwrap();
    drop(zero);
    let nonzero = stage_delegate(&history, "s_nonzero");
    nonzero.append(&fiber_started(), None, None).unwrap();
    nonzero
        .append(&settle_exit(3, None, None), None, None)
        .unwrap();
    drop(nonzero);
    let error = stage_delegate(&history, "s_error");
    error.append(&fiber_started(), None, None).unwrap();
    error
        .append(
            &settle_exit(
                3,
                Some("almost"),
                Some(contract::shapes::Failure {
                    code: ErrorCode::InvalidArguments,
                    message: "Bad model.".into(),
                    retry_after_ms: None,
                    provider: None,
                }),
            ),
            None,
            None,
        )
        .unwrap();
    drop(error);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    // One settled pair per orphan, in start order.
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::DelegateFinished,
            EventKind::JobCompleted,
            EventKind::DelegateFinished,
            EventKind::JobCompleted,
            EventKind::DelegateFinished,
            EventKind::JobCompleted,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let lines = history.new_lines();
    // Exit 0 completes; the process carries the logged code, no signal,
    // and no timeout.
    assert_eq!(lines[1].payload["job_id"], "j_zero");
    assert_eq!(lines[1].payload["status"], "completed");
    assert!(lines[1].payload.get("error").is_none());
    assert_eq!(lines[1].payload["process"]["exit_code"], 0);
    assert!(lines[1].payload["process"].get("signal").is_none());
    assert_eq!(lines[1].payload["process"]["timed_out"], false);
    // A bare nonzero code fails `nonzero_exit` with the live message.
    assert_eq!(lines[3].payload["job_id"], "j_nonzero");
    assert_eq!(lines[3].payload["status"], "failed");
    assert_eq!(lines[3].payload["error"]["code"], "nonzero_exit");
    assert_eq!(lines[3].payload["error"]["message"], "Exit code 3.");
    assert_eq!(lines[3].payload["process"]["exit_code"], 3);
    assert!(lines[3].payload["process"].get("signal").is_none());
    assert_eq!(lines[3].payload["process"]["timed_out"], false);
    // The logged error wins over the code.
    assert_eq!(lines[5].payload["job_id"], "j_error");
    assert_eq!(lines[5].payload["status"], "failed");
    assert_eq!(lines[5].payload["error"]["code"], "invalid_arguments");
    assert_eq!(lines[5].payload["error"]["message"], "Bad model.");
    // The finishes carry the final messages, empty when absent.
    assert_eq!(lines[0].payload["text"], "done");
    assert_eq!(lines[2].payload["text"], "");
    assert_eq!(lines[4].payload["text"], "almost");
}

#[test]
fn a_session_ended_settled_delegate_is_cancelled_but_bare_129_stays_failed() {
    let mut history = History::new(Vec::new());
    for (job, session) in [
        ("j_session_ended", "s_session_end"),
        ("j_ordinary_129", "s_ordinary_129"),
    ] {
        history.write(job_started(job), None);
        history.write(delegate_started(job, session), None);
    }
    let ended = stage_delegate(&history, "s_session_end");
    ended.append(&fiber_started(), None, None).unwrap();
    ended
        .append(
            &settle_exit(
                129,
                None,
                Some(contract::shapes::Failure {
                    code: contract::ErrorCode::SessionEnded,
                    message: "The session that started this delegate ended.".into(),
                    retry_after_ms: None,
                    provider: None,
                }),
            ),
            None,
            None,
        )
        .unwrap();
    drop(ended);
    let ordinary = stage_delegate(&history, "s_ordinary_129");
    ordinary.append(&fiber_started(), None, None).unwrap();
    ordinary
        .append(&settle_exit(129, None, None), None, None)
        .unwrap();
    drop(ordinary);
    history.freeze();

    drop(resume_for_backfill(&mut history));
    let lines = history.new_lines();
    let session_ended = lines
        .iter()
        .find(|line| {
            line.kind() == EventKind::JobCompleted && line.payload["job_id"] == "j_session_ended"
        })
        .expect("the session-ended delegate was settled");
    assert_eq!(session_ended.payload["status"], "cancelled");
    assert_eq!(session_ended.payload["error"]["code"], "session_ended");
    assert_eq!(session_ended.payload["process"]["exit_code"], 129);

    let ordinary = lines
        .iter()
        .find(|line| {
            line.kind() == EventKind::JobCompleted && line.payload["job_id"] == "j_ordinary_129"
        })
        .expect("the unrelated 129 delegate was settled");
    assert_eq!(ordinary.payload["status"], "failed");
    assert_eq!(ordinary.payload["error"]["code"], "nonzero_exit");
    assert_eq!(ordinary.payload["process"]["exit_code"], 129);
}

/// Resumes on a thread for the writer-coordination waits: the old writer
/// is a log handle the test holds, and the test releases it only after
/// resume has parked on its lock. The result crosses back as text, so the
/// loop itself never has to be `Send`. The test's one deadline bounds the
/// whole wait, parks and completion together.
fn resume_on_thread(
    history: &mut History,
) -> mpsc::Receiver<(Option<r#loop::Summary>, Result<(), String>)> {
    let (tx, inbox) = mpsc::channel();
    drop(tx);
    let session = r#loop::Session {
        log: Arc::clone(&history.log),
        provider: Arc::clone(&history.provider) as Arc<dyn Provider>,
        model: History::model(),
        prompt: history.prompt(),
        inbox,
        tools: Vec::new(),
        permissions: r#loop::Permissions {
            workspace: history.workspace.clone(),
            credentials: history.credentials.clone(),
            credential_files: Vec::new(),
            rules: history.rules.clone(),
        },
    };
    let folded = r#loop::resumed(&history.dir).unwrap();
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        // The loop comes back with the report, so the exit reads the
        // resume's own summary.
        match Loop::resume(session, folded) {
            Ok(looped) => {
                let ran = looped.run();
                let r#loop::Ran { summary, result } = ran;
                done.send((Some(summary), result.map_err(|error| format!("{error:?}"))))
                    .expect("the test waits for the resume");
            }
            Err(error) => done
                .send((None, Err(format!("{error:?}"))))
                .expect("the test waits for the resume"),
        }
    });
    finished
}

/// One writer-completion retry: the bound `Loop::resume` parks a `Busy`
/// lock retry at, so the wait below ends exactly on resume's park.
fn advance_retry(history: &History, deadline: &Deadline) {
    let retry = std::time::Duration::from_millis(50);
    history
        .clock
        .advance_when_parked(Some(history.clock.now() + retry), None, retry, deadline);
}

/// [`advance_retry`] for a retry the held lock must fail again: returns
/// once resume has parked at the next retry, so the test releases the lock
/// only while resume is still waiting on it.
fn advance_to_next_retry(history: &History, deadline: &Deadline) {
    let retry = std::time::Duration::from_millis(50);
    let mark =
        history
            .clock
            .advance_when_parked(Some(history.clock.now() + retry), None, retry, deadline);
    assert!(
        history
            .clock
            .await_parked_since(&mark, Some(history.clock.now() + retry), *deadline)
    );
}

#[test]
fn a_resume_waits_out_a_live_writer_and_backfills_its_final_lines() {
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    // The old writer is still active, holding its session lock with a
    // partial log: no terminal event will ever arrive, only the release.
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.25)), None, None)
        .unwrap();
    history.freeze();
    let before = log::read(&history.dir).unwrap().len();

    let finished = resume_on_thread(&mut history);
    // Resume parks on the held lock: the advance below ends on its park,
    // and the parent log is unchanged, so the snapshot was not taken yet.
    advance_to_next_retry(&history, &deadline);
    assert_eq!(log::read(&history.dir).unwrap().len(), before);
    // The writer's final lines land before it releases: a correction of
    // the partial record and a new generation.
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.5)), None, None)
        .unwrap();
    delegate
        .append(&History::usage("g_2", MODEL, Some(0.125)), None, None)
        .unwrap();
    drop(delegate);
    advance_retry(&history, &deadline);

    // The resume reports exactly the appended lines: the orphan marking
    // and the delegate's full final log in order.
    let (resumed, result) = deadline.recv_or_fail(&finished, "the resume to report");
    result.unwrap();
    let looped = resumed.expect("the resume built a loop");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([
            EventKind::JobCompleted,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
            EventKind::UsageRecorded,
        ]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let first = copies_of(&history.new_lines(), "g_1");
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].payload["cost"], 0.25);
    assert_eq!(first[1].payload["cost"], 0.5);
    let second = copies_of(&history.new_lines(), "g_2");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].payload["origin_session_id"], "s_6368696c64000000");
    assert_eq!(exited_cost(&history, &looped), Some(0.625));
}

#[test]
fn a_resume_backfills_a_writer_that_died_mid_stream() {
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    // The writer dies with its lock held and its log partial: the lock
    // releases with the dead writer, which is the only completion edge.
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.10)), None, None)
        .unwrap();
    history.freeze();
    let before = log::read(&history.dir).unwrap().len();

    let finished = resume_on_thread(&mut history);
    advance_to_next_retry(&history, &deadline);
    assert_eq!(log::read(&history.dir).unwrap().len(), before);
    drop(delegate);
    advance_retry(&history, &deadline);

    let (resumed, result) = deadline.recv_or_fail(&finished, "the resume to report");
    result.unwrap();
    let looped = resumed.expect("the resume built a loop");
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted, EventKind::UsageRecorded]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let found = copies_of(&history.new_lines(), "g_1");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].payload["cost"], 0.10);
    assert_eq!(exited_cost(&history, &looped), Some(0.10));
}

#[test]
fn a_backfill_copies_the_good_prefix_past_a_corrupt_line() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    let delegate = stage_delegate(&history, "s_child");
    delegate
        .append(&History::usage("g_1", MODEL, Some(0.10)), None, None)
        .unwrap();
    // A crash-torn line mid-file: the readable log ends there, as
    // `log::lines` ends it, but the good prefix still backfills.
    std::fs::OpenOptions::new()
        .append(true)
        .open(
            history
                .root
                .path()
                .join(support::fixture_id("s_child").as_str())
                .join("events.jsonl"),
        )
        .unwrap()
        .write_all(b"{not an event line}\n")
        .unwrap();
    delegate
        .append(&History::usage("g_2", MODEL, Some(0.20)), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    let looped = resume_for_backfill(&mut history);
    fakes::event_kinds::assert_kinds_multiset(
        &(history.new_kinds()),
        &([EventKind::JobCompleted, EventKind::UsageRecorded]),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let first = copies_of(&history.new_lines(), "g_1");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].payload["cost"], 0.10);
    assert!(copies_of(&history.new_lines(), "g_2").is_empty());
    assert_eq!(exited_cost(&history, &looped), Some(0.10));
}

#[test]
fn a_settled_message_is_written_whole_to_the_delegates_final_file() {
    for message in ["Done.", ""] {
        let mut history = History::new(Vec::new());
        history.write(job_started("j_file"), None);
        history.write(delegate_started("j_file", "s_file"), None);
        let delegate = stage_delegate(&history, "s_file");
        delegate.append(&fiber_started(), None, None).unwrap();
        delegate
            .append(&settle_exit(0, Some(message), None), None, None)
            .unwrap();
        let file = delegate.dir().join("artifacts/final.md");
        drop(delegate);
        history.freeze();

        drop(resume_for_backfill(&mut history));
        let lines = history.new_lines();
        assert_eq!(lines[0].payload["job_id"], "j_file");
        assert_eq!(lines[0].payload["artifact"], "artifacts/final.md");
        assert_eq!(
            lines[0].payload["artifact_absolute"],
            file.display().to_string()
        );
        // No hook runs on a settle: the file holds the message as the
        // delegate wrote it.
        assert_eq!(std::fs::read(&file).unwrap(), message.as_bytes());
    }
}

/// The delegate's opening `session_started`, carrying its recorded worktree:
/// an isolated delegate's own worktree, with its path, branch and repository.
fn delegate_session_started(worktree: Option<contract::shapes::Worktree>) -> Event {
    Event::SessionStarted(SessionStarted {
        parent: None,
        forked_from: None,
        rewind: None,
        worktree,
        supervised: false,
        ..SessionStarted::new(
            "/w".into(),
            Variables {
                path: String::new(),
                names: Vec::new(),
                source: VariablesSource::Inherited,
            },
        )
    })
}

/// The settle's recording inspection: asserts the settle reports only, then
/// echoes the reported path and branch back with a marker `dirty`.
fn recording_finish() -> contract::jobs::FinishWorktree {
    Arc::new(|end: contract::jobs::EndWorktree| {
        assert!(!end.remove, "a settled finish reports only: {end:?}");
        assert!(
            end.base.is_none(),
            "a settled finish carries no base: {end:?}"
        );
        contract::events::FinishedWorktree {
            worktree: contract::shapes::Worktree {
                path: end.path.display().to_string(),
                branch: end.branch.clone(),
                repository: None,
            },
            dirty: true,
        }
    })
}

/// Stages a parent orphaned on `job` with a delegate log whose first line is
/// `first` and whose latest run exits cleanly with `text`.
fn settle_history(job: &str, session: &str, first: Event, text: &str) -> History {
    let mut history = History::new(Vec::new());
    history.write(job_started(job), None);
    history.write(delegate_started(job, session), None);
    let delegate = stage_delegate(&history, session);
    delegate.append(&first, None, None).unwrap();
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(0, Some(text), None), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();
    history
}

/// The settled pair for `job` in `history`'s new lines.
fn settled_pair(history: &History, job: &str) -> (contract::Envelope, contract::Envelope) {
    let lines = history.new_lines();
    let related: Vec<EventKind> = lines
        .iter()
        .filter(|line| {
            (line.kind() == EventKind::DelegateFinished && line.payload["job_id"] == job)
                || (line.kind() == EventKind::JobCompleted && line.payload["job_id"] == job)
        })
        .map(|line| line.kind())
        .collect();
    fakes::event_kinds::assert_kinds_multiset(
        &related,
        &[EventKind::DelegateFinished, EventKind::JobCompleted],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &related,
        ("delegate_finished", "job_completed"),
        fakes::event_kinds::Relation::JustBefore,
        "If the keeper already wrote `job_completed`, the resumed parent stages only the missing `delegate_finished` after it. Otherwise, it settles the job from the delegate's exit code and outcome, final message and isolated-worktree state, with `delegate_finished` immediately before `job_completed`. (`docs/delegates.md`, \"Resume\")",
    );
    let finished = lines
        .iter()
        .find(|line| line.kind() == EventKind::DelegateFinished && line.payload["job_id"] == job)
        .unwrap()
        .clone();
    let completed = lines
        .iter()
        .find(|line| line.kind() == EventKind::JobCompleted && line.payload["job_id"] == job)
        .unwrap()
        .clone();
    assert_eq!(completed.payload["status"], "completed");
    (finished, completed)
}

#[test]
fn a_settled_finish_reports_the_delegate_worktree() {
    let worktree = contract::shapes::Worktree {
        path: "/work/s_child".into(),
        branch: "fiber/s_child".into(),
        repository: Some("/repo".into()),
    };
    let mut history = settle_history(
        "j_1",
        "s_child",
        delegate_session_started(Some(worktree)),
        "migrated 3 queries",
    );

    drop(resume_with_finish(&mut history, Some(recording_finish())));
    let (finished, _) = settled_pair(&history, "j_1");
    assert_eq!(finished.payload["text"], "migrated 3 queries");
    assert_eq!(finished.payload["worktree"]["path"], "/work/s_child");
    assert_eq!(finished.payload["worktree"]["branch"], "fiber/s_child");
    assert!(finished.payload["worktree"].get("repository").is_none());
    assert_eq!(finished.payload["worktree"]["dirty"], true);
}

#[test]
fn a_settled_finish_without_a_finisher_reports_no_worktree() {
    let mut history = settle_history(
        "j_1",
        "s_child",
        delegate_session_started(Some(contract::shapes::Worktree {
            path: "/work/s_child".into(),
            branch: "fiber/s_child".into(),
            repository: Some("/repo".into()),
        })),
        "migrated 3 queries",
    );

    drop(resume_with_finish(&mut history, None));
    let (finished, _) = settled_pair(&history, "j_1");
    assert_eq!(finished.payload["text"], "migrated 3 queries");
    assert!(finished.payload.get("worktree").is_none());
}

#[test]
fn a_settled_finish_of_a_non_isolated_delegate_reports_no_worktree() {
    let mut history = settle_history("j_1", "s_child", delegate_session_started(None), "done");

    drop(resume_with_finish(&mut history, Some(recording_finish())));
    let (finished, _) = settled_pair(&history, "j_1");
    assert!(finished.payload.get("worktree").is_none());
}

#[test]
fn a_settle_with_a_non_session_first_line_reports_no_worktree() {
    let mut history = History::new(Vec::new());
    history.write(job_started("j_1"), None);
    history.write(delegate_started("j_1", "s_child"), None);
    // A readable first line that is not `session_started`: the exit still
    // settles the job, but there is no recorded worktree to report.
    let delegate = stage_delegate(&history, "s_child");
    delegate.append(&fiber_started(), None, None).unwrap();
    delegate
        .append(&settle_exit(0, Some("done"), None), None, None)
        .unwrap();
    drop(delegate);
    history.freeze();

    drop(resume_with_finish(&mut history, Some(recording_finish())));
    let (finished, _) = settled_pair(&history, "j_1");
    assert!(finished.payload.get("worktree").is_none());
}

/// A hosted search: the provider runs it, so the loop never asks it to.
struct HostedSearch;

impl Tool for HostedSearch {
    fn definition(&self) -> contract::provider::ToolDefinition {
        contract::provider::ToolDefinition {
            name: "web_search".into(),
            description: String::new(),
            input_schema: json!({}),
            deferred: false,
            hosted: Some("web_search_20250305".into()),
        }
    }

    fn effects(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<contract::tool::Effects, contract::tool::EffectsError> {
        Ok(contract::tool::Effects {
            declared: DeclaredEffects {
                effects: vec![contract::shapes::Effect::Network],
                reversible: true,
                paths: None,
                confined: false,
            },
            subject: None,
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
            deny_paths: Vec::new(),
        })
    }

    fn run(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
        _: &dyn contract::tool::Cancel,
        _: &dyn contract::emit::Emit,
    ) -> contract::tool::Output {
        unreachable!("the provider runs a hosted search")
    }
}

/// `docs/tools.md`, "Which tools the model sees": past hosted-search blocks
/// are omitted when hosted search is no longer declared.
#[test]
fn a_resume_with_web_search_off_leaves_out_past_hosted_search_blocks() {
    for on in [true, false] {
        let block = json!({"type": "server_tool_use", "id": "srvtoolu_01"});
        let mut reply = Scripted::text("Found it.");
        let Ok(end) = reply.end.as_mut() else {
            panic!("a reply");
        };
        let Event::ToolCallRequested(call) = hosted_requested() else {
            panic!("a call");
        };
        let Event::ToolCallCompleted(mut completed) = completed_event("a page") else {
            panic!("a completion");
        };
        completed.provider_item = Some(block);
        end.actions.insert(
            0,
            contract::provider::ReplyAction::Hosted(contract::provider::HostedCall {
                call,
                completed,
            }),
        );
        let mut history = History::new(vec![reply, Scripted::text("Done.")]);
        let tools = || {
            vec![(
                "builtin".to_owned(),
                Arc::new(HostedSearch) as Arc<dyn Tool>,
            )]
        };
        let prompt = history.prompt();
        let looped = history.resume_session(tools(), History::model(), prompt);
        history.run(looped, "one");

        let (tx, rx) = mpsc::channel();
        history.inbox_tx = tx;
        history.inbox_rx = Some(rx);
        let mut prompt = history.prompt();
        if !on {
            prompt
                .modes
                .tools
                .insert("web_search".to_owned(), r#loop::ToolMode::Off);
        }
        let looped = history.resume_session(tools(), History::model(), prompt);
        history.run(looped, "two");

        let requests = history.provider.requests();
        let blocks = requests[1]
            .conversation
            .iter()
            .filter(|input| {
                matches!(
                    input,
                    Input::Assistant {
                        provider_item: Some(_),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(blocks, if on { 2 } else { 0 }, "on {on}");
    }
}

/// A turn whose five steps each ran a tool's compaction, suspended in a
/// sixth step that asks for another; with `automatic`, the sixth step
/// compacted automatically first.
fn suspended_after_five_tool_compactions(automatic: bool) -> History {
    use contract::events::{CompactionStarted, CompactionTrigger};

    let compacted = |note: &str| {
        Event::CompactionCompleted(CompactionCompleted {
            outcome: Outcome::Completed,
            error: None,
            note: Some(Note::Hook {
                note_text: note.into(),
                extension: "notes".into(),
            }),
            tokens_before: 10,
            instructions: None,
        })
    };
    let mut history = History::new(vec![Scripted::text("Hello.")]);
    history.write(user_turn("one"), None);
    for _ in 0..5 {
        history.write(Event::StepStarted(Empty {}), None);
        history.write(compacted("tool"), None);
    }
    history.write(Event::StepStarted(Empty {}), None);
    if automatic {
        history.write(
            Event::CompactionStarted(CompactionStarted {
                trigger: CompactionTrigger::Auto,
            }),
            None,
        );
        history.write(compacted("auto"), None);
    }
    history.write(message_started(), Some("a_0"));
    history.write(requested("read", "Paris"), Some("a_1"));
    history.write(requested("wrapup", "Paris"), Some("a_2"));
    history.write(standing_request("r_9"), Some("a_1"));
    history.write(fiber_started(), None);
    history.write(fiber_exited(Some("r_9")), None);
    history.freeze();
    history
}

/// Resumes `history`, allows the pending call and finishes its turn.
fn finish_compacting(history: &mut History) -> contract::events::TurnOutcome {
    let mut wrapup = support::TestTool::reads("wrapup", "");
    wrapup.output.content = Vec::new();
    wrapup.output.control = Some(contract::events::Control {
        compact: Some("the note".into()),
        ..Default::default()
    });
    let wrapup = Arc::new(wrapup);
    let looped = history.resume(tools_of(&[&reads("read"), &wrapup]));
    let (delivery, _) = reply_delivery("r_9", Decision::Allow);
    let inbox = history.inbox_tx.clone();
    let replied = on_reraise(history, move || inbox.send(delivery).unwrap());
    let outcome = history.step(looped).1.unwrap();
    replied.join().unwrap();
    outcome
}

#[test]
fn a_resumed_turn_keeps_its_count_of_tool_compactions() {
    let mut history = suspended_after_five_tool_compactions(false);

    let outcome = finish_compacting(&mut history);

    assert_eq!(outcome, contract::events::TurnOutcome::Failed);
    assert!(new_of(&history, "compaction_completed").is_empty());
    assert_eq!(
        new_of(&history, "turn_completed")[0].payload["error"]["code"],
        "compacted_too_often"
    );
    assert!(history.provider.requests().is_empty());
}

#[test]
fn a_resumed_step_that_already_compacted_is_not_refused() {
    let mut history = suspended_after_five_tool_compactions(true);

    let outcome = finish_compacting(&mut history);

    assert_eq!(outcome, contract::events::TurnOutcome::Completed);
    assert!(new_of(&history, "compaction_completed").is_empty());
}
