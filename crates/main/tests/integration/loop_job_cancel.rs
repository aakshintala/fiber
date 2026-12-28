//! Cancellation while the production jobs wait is parked.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender as MpscSender};
use std::thread;

use contract::clock::Clock;
use contract::events::{EventKind, TurnOutcome};
use contract::inbox::{Ack, Delivery};
use contract::provider::{Provider, ReplyAction, ToolDefinition};
use contract::rules::Rules;
use contract::shapes::{ContentPart, DeclaredEffects, Origin, Sender};
use contract::tool::{Bound, Cancel, Effects, EffectsError, Output, Tool};
use contract::{Envelope, SessionId};
use fakes::{Deadline, MUST_SUCCEED_WITHIN, Scripted, ScriptedProvider};
use log::{Log, Watcher};
use r#loop::{Loop, Model, Permissions, PromptInputs, TurnCancel};
use serde_json::{Map, Value, json};

const CANCELLED_SESSION_KINDS: &[&str] = &[
    "session_started",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
];
const CANCELLED_MODEL_REPLY_KINDS: &[&str] = &[
    "assistant_message_delta",
    "tool_call_arguments_delta",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
];
const CANCELLED_TOOL_RESULT_KINDS: &[&str] =
    &["tool_call_started", "tool_call_completed", "turn_completed"];

fn assert_doc_order<T: Eq + std::fmt::Debug>(actual: &[T], expected: &[T], doc: &str) {
    let mut start = 0;
    for kind in expected {
        let offset = actual[start..]
            .iter()
            .position(|actual| actual == kind)
            .unwrap_or_else(|| panic!("missing or out-of-order {kind:?} ({doc})"));
        start += offset + 1;
    }
}

struct Session {
    looped: Option<Loop>,
    inbox: MpscSender<Delivery>,
    cancel: Arc<TurnCancel>,
    workspace: PathBuf,
    lines: Option<Watcher>,
    _home: fakes::TempDir,
}

impl Session {
    fn with_tool(tool: Arc<dyn Tool>, script: Vec<Scripted>) -> Self {
        let home = fakes::TempDir::new("fiber-loop-job-cancel");
        let workspace = home.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let credentials = home.path().join("credentials");
        std::fs::create_dir_all(&credentials).unwrap();
        let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
        let id = SessionId("s_95220d1905b19273".into());
        let log = Arc::new(Log::create(home.path(), id.clone(), Arc::clone(&clock)).unwrap());
        let lines = Some(log.watch());
        let (inbox, rx) = mpsc::channel();
        let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(script));
        let prompt_clock: Arc<dyn Clock> = clock;
        let session_log = home
            .path()
            .join(&id.0)
            .join("events.jsonl")
            .display()
            .to_string();
        let mut prompt = PromptInputs::new(
            home.path().to_path_buf(),
            "/bin/sh".into(),
            session_log,
            prompt_clock,
            fakes::CONTEXT_WINDOW,
        );
        prompt.credential = Some("work".into());
        let looped = Loop::start(
            r#loop::Session {
                log,
                provider,
                model: Model {
                    reference: "fake/model-1".into(),
                    cost: None,
                    subscription: false,
                },
                prompt,
                inbox: rx,
                tools: vec![("builtin".into(), tool)],
                permissions: Permissions {
                    workspace: workspace.display().to_string(),
                    credentials,
                    credential_files: Vec::new(),
                    rules: Arc::new(fakes::NoRules) as Arc<dyn Rules>,
                },
            },
            None,
        )
        .unwrap();
        let cancel = Arc::new(TurnCancel::default());
        Self {
            looped: Some(looped.cancelled_by(Arc::clone(&cancel))),
            inbox,
            cancel,
            workspace,
            lines,
            _home: home,
        }
    }

    fn turn(&mut self) -> Option<TurnOutcome> {
        let mut looped = self.looped.take().unwrap();
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            let outcome = looped.turn().unwrap();
            done.send((looped, outcome)).unwrap();
        });
        let (looped, outcome) = Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&finished)
            .expect("the turn ended in time");
        self.looped = Some(looped);
        outcome
    }

    fn lines(&mut self) -> Vec<Envelope> {
        let mut watcher = self.lines.take().unwrap();
        let lines = fakes::within(
            "a turn_completed line",
            Deadline::after(MUST_SUCCEED_WITHIN),
            move || {
                let mut lines = Vec::new();
                loop {
                    match watcher.recv() {
                        Ok(Some(line)) => {
                            let done = line.kind() == EventKind::TurnCompleted;
                            lines.push(line);
                            if done {
                                return (watcher, lines);
                            }
                        }
                        Ok(None) => panic!("the log ended before turn_completed"),
                        Err(error) => panic!("the log failed before turn_completed: {error}"),
                    }
                }
            },
        );
        self.lines = Some(lines.0);
        lines
            .1
            .into_iter()
            .filter(|line| line.kind() != EventKind::SessionStatus)
            .collect()
    }
}

fn calls_reply(text: &str, calls: &[(&str, Value)]) -> Scripted {
    let mut end = fakes::reply(text);
    let mut deltas = vec![contract::provider::Delta::Text(
        contract::events::TextDelta { text: text.into() },
    )];
    for (index, (name, arguments)) in calls.iter().enumerate() {
        deltas.push(contract::provider::Delta::ToolCallArguments(
            contract::events::ToolCallArgumentsDelta {
                index: u32::try_from(index).unwrap(),
                name: Some((*name).into()),
                text: arguments.to_string(),
            },
        ));
        end.actions
            .push(ReplyAction::ToolCall(contract::events::ToolCallRequested {
                name: (*name).into(),
                arguments: arguments.clone(),
                provider_id: None,
                repair: None,
                ran_by: None,
                provider_item: None,
            }));
    }
    Scripted {
        deltas,
        end: Ok(end),
    }
}

#[test]
fn cancelling_the_turn_leaves_its_delegates_running() {
    // A delegate survives cancellation of its parent's turn, as every job
    // does: the cancel ends the turn `interrupted` with no stop reaching
    // the registry, and the delegate's end still wakes a later turn
    // (`docs/delegates.md`, "Lifetime").
    // A `Session::blocking` scaffold cannot prove a mid-`jobs wait` cancel,
    // so this test keeps its own wait tool.
    use contract::events::Outcome;
    use contract::jobs::{Jobs, Opening, Stop};
    use contract::shapes::Effect;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A `jobs wait` stand-in that enters the real wait: it signals when
    /// its wait starts, then blocks in the production `JobsTool::wait`
    /// on a job that never ends, so the turn's cancel releases the same
    /// `registry.wait` path a model-held wait parks in.
    struct JobsWait {
        jobs: Arc<jobs::JobsTool>,
        job_id: String,
        entered: mpsc::Sender<()>,
    }
    impl Tool for JobsWait {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "jobs".into(),
                description: "Waits as `jobs wait` does.".into(),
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
                subject: Some(String::new()),
                prefix: None,
                always_reviewed: false,
                review_when_confined: false,
                hosts: None,
            })
        }
        fn run(
            &self,
            _: &Map<String, Value>,
            cancel: &dyn Cancel,
            emit: &dyn contract::emit::Emit,
        ) -> Output {
            let mut arguments = Map::new();
            arguments.insert("action".into(), json!("wait"));
            arguments.insert("job_id".into(), json!(self.job_id.clone()));
            arguments.insert("timeout_ms".into(), json!(60000));
            self.entered.send(()).unwrap();
            self.jobs.run(&arguments, cancel, emit)
        }
        fn bound(&self) -> Bound {
            Bound::DEFAULT
        }
    }

    let wait_home = fakes::TempDir::new("fiber-wait");
    let wait_clock = fakes::clock::FakeClock::new();
    let wait_start = wait_clock.origin();
    let registry = jobs::Registry::new(
        wait_home.path().to_path_buf(),
        Arc::clone(&wait_clock) as Arc<dyn contract::clock::Clock>,
        Arc::new(fakes::Recorder::default()),
    );
    let waiter = registry
        .open(Opening {
            tool: "sleep".into(),
            description: "never ends".into(),
            stop: Stop(Box::new(|| {})),
            input: None,
            lines: false,
            identity: None,
            detached: None,
        })
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let tool = Arc::new(JobsWait {
        jobs: Arc::new(jobs::JobsTool::new(Arc::clone(&registry))),
        job_id: waiter.started.job_id.0.clone(),
        entered: entered_tx,
    });
    // Held while the turn runs: dropping the end would report the waited-on
    // job failed.
    let mut never_ends = Some(waiter);
    let mut session = Session::with_tool(
        tool,
        vec![
            calls_reply(
                "",
                &[(
                    "jobs",
                    json!({"action": "wait", "job_id": "j_pending", "timeout_ms": 60000}),
                )],
            ),
            Scripted::text("Done."),
        ],
    );
    let jobs = fakes::jobs::FakeJobs::new(&session.workspace);
    let looped = session.looped.take().unwrap();
    session.looped = Some(looped.jobs(Arc::clone(&jobs) as Arc<dyn Jobs>));
    let stopped = Arc::new(AtomicBool::new(false));
    let opened = jobs
        .open(Opening {
            tool: "delegate_spawn".into(),
            description: "scan".into(),
            stop: Stop(Box::new({
                let stopped = Arc::clone(&stopped);
                move || stopped.store(true, Ordering::SeqCst)
            })),
            input: None,
            lines: false,
            identity: None,
            detached: None,
        })
        .unwrap();
    let job_id = opened.started.job_id.clone();
    jobs.deliver_to(session.inbox.clone());
    session
        .inbox
        .send(Delivery::Prompt(
            contract::inbox::Message {
                content: vec![ContentPart::Text { text: "hi".into() }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: Some(contract::CommandId("c_hi".into())),
                },
            },
            Ack(Box::new(|_| {})),
        ))
        .unwrap();
    let cancel = Arc::clone(&session.cancel);
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let turn = scope.spawn(|| {
            let outcome = session.turn();
            done_tx.send(outcome).unwrap();
        });
        let entered_ok = Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&entered_rx)
            .is_ok();
        let wait_until = wait_start + std::time::Duration::from_millis(60000);
        let parked_ok =
            entered_ok && wait_clock.await_parked(wait_until, Deadline::after(MUST_SUCCEED_WITHIN));
        let cancelled = parked_ok && cancel.cancel();
        let done = Deadline::after(MUST_SUCCEED_WITHIN).recv(&done_rx);
        if !(entered_ok && parked_ok && cancelled && done.is_ok())
            && let Some(waiter) = never_ends.take()
        {
            let job_id = waiter.started.job_id.clone();
            (waiter.end.0)(contract::events::JobCompleted {
                job_id,
                status: Outcome::Completed,
                error: None,
                process: None,
                output_tail: None,
                notice: None,
                changed_by: None,
                protected_paths: None,
            });
        }
        turn.join().unwrap();
        assert!(entered_ok, "the jobs wait to start");
        assert!(parked_ok, "the jobs wait to park in the registry wait");
        assert!(cancelled);
        let outcome = done.expect("the cancelled turn to end");
        assert_eq!(outcome, Some(TurnOutcome::Interrupted));
    });
    let cut = session.lines();
    let cut_kinds: Vec<_> = cut.iter().map(|line| line.kind()).collect();
    fakes::event_kinds::assert_kinds_multiset(
        &cut_kinds,
        &[
            CANCELLED_SESSION_KINDS,
            CANCELLED_MODEL_REPLY_KINDS,
            CANCELLED_TOOL_RESULT_KINDS,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_doc_order(
        &cut_kinds,
        &[
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::AssistantMessageStarted,
            EventKind::ToolCallArgumentsDelta,
            EventKind::ToolCallRequested,
            EventKind::AssistantMessageCompleted,
            EventKind::ToolCallStarted,
            EventKind::ToolCallCompleted,
            EventKind::TurnCompleted,
        ],
        "`docs/loop.md`, \"One step\" and \"Ending a turn\"; `docs/events.md`, \"Actions\"",
    );
    assert_eq!(cut.last().unwrap().payload["outcome"], "interrupted");
    assert!(!stopped.load(Ordering::SeqCst));
    assert_eq!(jobs.stop_delegates_calls(), 0);
    assert_eq!(jobs.running(), vec![job_id.clone()]);
    (opened.end.0)(contract::events::JobCompleted {
        job_id: job_id.clone(),
        status: Outcome::Completed,
        error: None,
        process: None,
        output_tail: None,
        notice: None,
        changed_by: None,
        protected_paths: None,
    });
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let lines = session.lines();
    let line_kinds: Vec<_> = lines.iter().map(|line| line.kind()).collect();
    fakes::event_kinds::assert_kinds_multiset(
        &line_kinds,
        &[
            "turn_started",
            "step_started",
            "job_completed",
            "assistant_message_started",
            "assistant_message_delta",
            "assistant_message_delta",
            "text_completed",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_doc_order(
        &line_kinds,
        &[
            EventKind::TurnStarted,
            EventKind::StepStarted,
            EventKind::JobCompleted,
            EventKind::AssistantMessageStarted,
            EventKind::TextCompleted,
            EventKind::AssistantMessageCompleted,
            EventKind::TurnCompleted,
        ],
        "`docs/events.md`, \"`job_completed`\", \"Actions\"; `docs/loop.md`, \"One step\" and \"Ending a turn\"",
    );
    let done = lines
        .iter()
        .find(|line| line.kind() == EventKind::JobCompleted)
        .expect("the later turn claims the delegate's end");
    assert_eq!(done.payload["job_id"], job_id.0);
    assert_eq!(done.payload["status"], "completed");
}
