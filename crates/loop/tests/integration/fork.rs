//! Forks inherit the logged preamble and history, but admit their own first
//! task through the ordinary turn path (`docs/delegates.md`, "Forks").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use contract::events::{CacheLifetime, EventKind, LoadedExtension};
use contract::events::{Event, JobStarted, Parent, SessionNamed, TurnOutcome};
use contract::hook::{BeforeMessageAnswer, BeforeMessageOutcome, Hooks, Replaced};
use contract::inbox::{Ack, Delivery};
use contract::provider::Input;
use contract::shapes::{ContentPart, Point, Worktree};
use contract::tool::Tool;
use contract::{ErrorCode, JobId, Seq, SessionId};
use fakes::{Deadline, Scripted, ScriptedProvider};
use r#loop::{
    Continuation, Loop, Model, Permissions, PromptInputs, PromptPatch, ReloadPrepared,
    ReloadSettings, Rewound, fork_task,
};
use serde_json::{Value, json};
use support::{
    DEADLINE, MODEL, Session, StartHooks, TestTool, calls_reply, delivery, kinds, paris,
    start_added, with_tokens,
};

const FORK: &str = "s_666f726b00000000";
const FORK_TURN: &[EventKind] = &[
    EventKind::SessionStarted,
    EventKind::PreambleBuilt,
    EventKind::TurnStarted,
    EventKind::StepStarted,
    EventKind::AssistantMessageStarted,
    EventKind::TextCompleted,
    EventKind::UsageRecorded,
    EventKind::AssistantMessageCompleted,
    EventKind::TurnCompleted,
];

fn task() -> String {
    fork_task(
        &SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
        1,
        "check it",
        "",
        true,
    )
}

fn tool(name: &'static str) -> Arc<dyn Tool> {
    Arc::new(TestTool::declaring(name, "done", Vec::new(), None))
}

fn parent() -> Session {
    let mut session = Session::with_tools(
        vec![
            Scripted::text("one-done"),
            calls_reply("working", &[("test_tool", paris())]),
            Scripted::text("two-done"),
        ],
        None,
        vec![tool("test_tool")],
    );
    session.inbox.send(delivery("one")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    session.inbox.send(delivery("two")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    session
}

// Each point is immediately before a logged model request.
fn point(dir: &std::path::Path, request: usize) -> Point {
    let lines = log::read(dir).unwrap();
    let line = lines
        .iter()
        .filter(|line| line.kind() == EventKind::AssistantMessageStarted)
        .nth(request)
        .unwrap();
    Point {
        session_id: line.session_id.clone(),
        seq: Seq(line.seq.unwrap().0 - 1),
        project: None,
    }
}

struct StartOptions {
    worktree: Option<Worktree>,
    tools: Vec<Arc<dyn Tool>>,
    script: Vec<Scripted>,
    reviewer_enabled: bool,
}

fn start(
    session: &Session,
    id: &str,
    from: Point,
    how: Continuation,
    worktree: Option<Worktree>,
    tools: Vec<Arc<dyn Tool>>,
    script: Vec<Scripted>,
) -> (Loop, mpsc::Sender<Delivery>, Arc<ScriptedProvider>, PathBuf) {
    start_with_reviewer(
        session,
        id,
        from,
        how,
        StartOptions {
            worktree,
            tools,
            script,
            reviewer_enabled: true,
        },
    )
}

fn start_with_reviewer(
    session: &Session,
    id: &str,
    from: Point,
    how: Continuation,
    options: StartOptions,
) -> (Loop, mpsc::Sender<Delivery>, Arc<ScriptedProvider>, PathBuf) {
    let StartOptions {
        worktree,
        tools,
        script,
        reviewer_enabled,
    } = options;
    let home = session.dir.parent().unwrap().to_path_buf();
    let clock: Arc<dyn contract::clock::Clock> = session.clock.clone();
    let log = Arc::new(log::Log::create(&home, support::fixture_id(id), clock.clone()).unwrap());
    let dir = log.dir().to_path_buf();
    let provider = Arc::new(ScriptedProvider::new(script));
    let (tx, rx) = mpsc::channel();
    let mut prompt = PromptInputs::new(
        home,
        "/bin/sh".into(),
        dir.join("events.jsonl").display().to_string(),
        clock,
        fakes::CONTEXT_WINDOW,
    );
    prompt.credential = Some("work".into());
    let looped = Loop::rewound(
        r#loop::Session {
            log,
            provider: provider.clone(),
            model: Model {
                reference: MODEL.into(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: rx,
            tools: tools
                .into_iter()
                .map(|tool| ("builtin".into(), tool))
                .collect(),
            permissions: Permissions {
                workspace: session.workspace.display().to_string(),
                credentials: session.credentials.clone(),
                credential_files: Vec::new(),
                rules: session.rules.clone(),
            },
        },
        Rewound {
            factory: None,
            overrides: Vec::new(),
            from,
            worktree,
            how: how.with_reviewer_enabled(reviewer_enabled),
        },
    )
    .unwrap();
    (looped, tx, provider, dir)
}

const REVIEWER_DISABLED_ORDER_DOC: &str = r#"`docs/events.md`, "`reviewer_disabled`": A new session writes it after `session_started` and before its first `preamble_built`."#;

#[test]
fn rewind_and_fork_record_disabled_mode_exactly_when_disabled() {
    let source = parent();
    let cases = [
        (
            "point-fork",
            Continuation::Fork {
                parent: None,
                name: None,
            },
        ),
        (
            "point-rwnd",
            Continuation::Rewind {
                note: String::new(),
                summary: None,
                name: None,
            },
        ),
    ];

    for (id, how) in cases {
        let (_, _, _, dir) = start_with_reviewer(
            &source,
            id,
            point(&source.dir, 1),
            how,
            StartOptions {
                worktree: None,
                tools: Vec::new(),
                script: Vec::new(),
                reviewer_enabled: false,
            },
        );
        let lines = log::read(&dir).unwrap();
        let event_kinds = kinds(&lines);
        fakes::event_kinds::assert_kinds_multiset(
            &event_kinds,
            &["session_started", "reviewer_disabled", "preamble_built"].map(EventKind::from_name),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
        fakes::event_kinds::assert_order(
            &event_kinds,
            ("session_started", "reviewer_disabled"),
            fakes::event_kinds::Relation::After,
            REVIEWER_DISABLED_ORDER_DOC,
        );
        fakes::event_kinds::assert_order(
            &event_kinds,
            ("reviewer_disabled", "preamble_built"),
            fakes::event_kinds::Relation::After,
            REVIEWER_DISABLED_ORDER_DOC,
        );
        let marker = lines
            .iter()
            .find(|line| line.kind() == EventKind::ReviewerDisabled)
            .unwrap();
        assert!(marker.payload.is_empty());
    }

    let enabled_cases = [
        (
            "on-fork",
            Continuation::Fork {
                parent: None,
                name: None,
            },
        ),
        (
            "on-rwnd",
            Continuation::Rewind {
                note: String::new(),
                summary: None,
                name: None,
            },
        ),
    ];
    for (id, how) in enabled_cases {
        let (_, _, _, dir) = start_with_reviewer(
            &source,
            id,
            point(&source.dir, 1),
            how,
            StartOptions {
                worktree: None,
                tools: Vec::new(),
                script: Vec::new(),
                reviewer_enabled: true,
            },
        );
        fakes::event_kinds::assert_kinds_multiset(
            &kinds(&log::read(&dir).unwrap()),
            &["session_started", "preamble_built"].map(EventKind::from_name),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
    }
}

#[test]
fn rewind_writer_reports_fork_and_rewind_to_session_start() {
    let source = parent();
    let from = point(&source.dir, 1);

    let (fork, tx, _, _) = start(
        &source,
        "hook-fork",
        from.clone(),
        Continuation::Fork {
            parent: None,
            name: None,
        },
        None,
        Vec::new(),
        vec![Scripted::text("fork-done")],
    );
    let fork_hooks = StartHooks::new();
    let _fork = turn(fork.hooks(fork_hooks.clone()), &tx, &task());
    assert_eq!(fork_hooks.seen()[0].0, "Fork");

    let (rewind, tx, _, _) = start(
        &source,
        "hook-rewind",
        from,
        Continuation::Rewind {
            note: String::new(),
            summary: None,
            name: None,
        },
        None,
        Vec::new(),
        vec![Scripted::text("rewind-done")],
    );
    let rewind_hooks = StartHooks::new();
    let _rewind = turn(rewind.hooks(rewind_hooks.clone()), &tx, "continue");
    assert_eq!(rewind_hooks.seen()[0].0, "Rewind");
}

#[test]
fn an_isolated_fork_records_its_effective_worktree_instead_of_the_inherited_one() {
    let parent = parent();
    let home = parent.dir.parent().unwrap().to_path_buf();
    let log = Arc::new(
        log::Log::create(
            &home,
            SessionId::parse("s_401d9e6119faa1e3").expect("canonical session ID"),
            parent.clock.clone(),
        )
        .unwrap(),
    );
    let dir = log.dir().to_path_buf();
    let (_tx, rx) = mpsc::channel();
    let inherited = Worktree {
        path: "/inherited".into(),
        branch: "parent".into(),
        repository: Some("/repo".into()),
    };
    let effective = Worktree {
        path: "/isolated".into(),
        branch: "fork".into(),
        repository: Some("/repo".into()),
    };
    let looped = Loop::rewound_with_worktree(
        r#loop::Session {
            log,
            provider: Arc::new(ScriptedProvider::new(vec![Scripted::text("done")])),
            model: Model {
                reference: MODEL.into(),
                cost: None,
                subscription: false,
            },
            prompt: PromptInputs::new(
                home,
                "/bin/sh".into(),
                dir.join("events.jsonl").display().to_string(),
                parent.clock.clone(),
                fakes::CONTEXT_WINDOW,
            ),
            inbox: rx,
            tools: Vec::new(),
            permissions: Permissions {
                workspace: "/isolated".into(),
                credentials: parent.credentials.clone(),
                credential_files: Vec::new(),
                rules: parent.rules.clone(),
            },
        },
        Rewound {
            from: point(&parent.dir, 2),
            worktree: Some(inherited),
            how: Continuation::Fork {
                parent: Some(Parent {
                    session_id: SessionId::parse("s_05c85dd431fb8428")
                        .expect("canonical session ID"),
                    delegate_id: JobId("j_fork".into()),
                }),
                name: None,
            },
            factory: None,
            overrides: vec!["delegate.mode=must-not-record".to_owned()],
        },
        Some(effective.clone()),
    )
    .unwrap();
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(["session_started", "preamble_built"].map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(
        lines[0].payload["worktree"],
        serde_json::to_value(effective).unwrap()
    );
    assert_eq!(lines[0].payload["workspace"], "/isolated");
    assert!(lines[0].payload.get("overrides").is_none());
    drop(looped);
}

fn fork(
    session: &Session,
    from: Point,
    tools: Vec<Arc<dyn Tool>>,
    script: Vec<Scripted>,
) -> (Loop, mpsc::Sender<Delivery>, Arc<ScriptedProvider>, PathBuf) {
    let parent = Parent {
        session_id: from.session_id.clone(),
        delegate_id: JobId("j_fork".into()),
    };
    start(
        session,
        FORK,
        from,
        Continuation::Fork {
            parent: Some(parent),
            name: None,
        },
        None,
        tools,
        script,
    )
}

fn turn(mut looped: Loop, tx: &mpsc::Sender<Delivery>, text: &str) -> Loop {
    let mut prompt = support::message(text);
    prompt.sender.command_id = Some(contract::CommandId("c_fork_task".into()));
    tx.send(Delivery::Prompt(prompt, support::ignore()))
        .unwrap();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let outcome = looped.turn();
        done.send((looped, outcome)).unwrap();
    });
    let (looped, outcome) =
        Deadline::after(DEADLINE).recv_or_fail(&finished, "the fork turn ended");
    assert_eq!(outcome.unwrap(), Some(TurnOutcome::Completed));
    looped
}

fn user(input: &Input) -> &str {
    match input {
        Input::User { text, .. } => text,
        other @ (Input::Assistant { .. }
        | Input::Reasoning { .. }
        | Input::ToolCall { .. }
        | Input::ToolResult { .. }
        | Input::ToolSearchResult { .. }) => panic!("expected user input, got {other:?}"),
    }
}

fn definitions(dir: &std::path::Path, reason: &str) -> Vec<serde_json::Map<String, Value>> {
    let lines = log::read(dir).unwrap();
    lines
        .iter()
        .rev()
        .find(|line| line.kind() == EventKind::PreambleBuilt && line.payload["reason"] == reason)
        .unwrap()
        .payload["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["definition"].as_object().unwrap().clone())
        .collect()
}

#[test]
fn a_fork_writes_parent_and_forked_from_and_no_rewind_before_its_prompt() {
    for worktree in [None, Some(worktree())] {
        let mut session = Session::new(
            vec![Scripted::text("one-done"), Scripted::text("two-done")],
            None,
        );
        session.inbox.send(delivery("one")).unwrap();
        assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        session
            .log
            .append(
                &Event::SessionNamed(SessionNamed {
                    name: Some("parent name".into()),
                    by: contract::events::NamedBy::Person,
                }),
                None,
                None,
            )
            .unwrap();
        session.inbox.send(delivery("two")).unwrap();
        assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        let from = point(&session.dir, 1);
        let (b, tx, _, dir) = start(
            &session,
            FORK,
            from.clone(),
            Continuation::Fork {
                parent: Some(Parent {
                    session_id: SessionId::parse("s_05c85dd431fb8428")
                        .expect("canonical session ID"),
                    delegate_id: JobId("j_fork".into()),
                }),
                name: None,
            },
            worktree.clone(),
            Vec::new(),
            vec![Scripted::text("fork-done")],
        );
        let lines = log::read(&dir).unwrap();
        assert_eq!(lines[0].kind(), EventKind::SessionStarted);
        assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
        fakes::event_kinds::assert_kinds_multiset(
            &(kinds(&lines)),
            &(["session_started", "preamble_built"].map(EventKind::from_name)),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
        assert_eq!(
            lines[0].payload["parent"],
            json!({"session_id":"s_05c85dd431fb8428", "delegate_id":"j_fork"})
        );
        assert_eq!(
            lines[0].payload["forked_from"],
            json!({"session_id":"s_05c85dd431fb8428", "seq": from.seq.0})
        );
        assert!(lines[0].payload.get("rewind").is_none());
        assert_eq!(
            lines[0].payload.get("worktree").cloned(),
            worktree.map(|w| serde_json::to_value(w).unwrap())
        );
        let _b = turn(b, &tx, &task());
        let lines = log::read(&dir).unwrap();
        assert_eq!(lines[0].kind(), EventKind::SessionStarted);
        assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
        fakes::event_kinds::assert_kinds_multiset(
            &(kinds(&lines)),
            &([
                "session_started",
                "preamble_built",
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
        assert!(
            lines
                .iter()
                .all(|line| line.session_id == support::fixture_id(FORK))
        );
        let old = log::read(&session.dir).unwrap();
        assert!(
            lines
                .iter()
                .all(|line| !old.iter().any(|parent| parent == line))
        );
        assert!(!lines.iter().any(|line| {
            serde_json::to_string(&line.payload)
                .unwrap()
                .contains("\"one\"")
        }));
    }
}

fn worktree() -> Worktree {
    Worktree {
        path: "/w/fork".into(),
        branch: "fork".into(),
        repository: Some("/w".into()),
    }
}

#[test]
fn a_forks_first_request_is_the_parents_through_its_history_then_its_first_turn() {
    let session = parent();
    let own = tool("test_tool");
    let own_definition = own.definition();
    let (b, tx, provider, dir) = fork(
        &session,
        point(&session.dir, 2),
        vec![own],
        vec![Scripted::text("fork-done")],
    );
    let _b = turn(b, &tx, &task());
    let requests = provider.requests();
    let first = &requests[0];
    let parent = &session.provider.requests()[2];
    assert_eq!(first.system_prompt, parent.system_prompt);
    assert_eq!(first.thinking, parent.thinking);
    assert_eq!(first.tool_choice, parent.tool_choice);
    assert_eq!(first.cache_lifetime, parent.cache_lifetime);
    assert_eq!(first.previous_end, parent.previous_end);
    assert_eq!(first.cache_key, "s_05c85dd431fb8428");
    let k = parent.conversation.len();
    assert_eq!(first.conversation[..k], parent.conversation[..]);
    assert_eq!(first.conversation.len(), k + 1);
    assert_eq!(user(&first.conversation[k]), task());
    assert_eq!(
        first.sent_tools.as_ref().unwrap(),
        &definitions(&session.dir, "start")
    );
    assert_eq!(first.tools, vec![own_definition]);
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        FORK_TURN,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let input = &lines
        .iter()
        .find(|line| line.kind() == EventKind::TurnStarted)
        .unwrap()
        .payload["input"];
    assert_eq!(input[0]["content"][0]["text"], task());
}

#[test]
fn a_fork_of_a_rewound_parent_keys_on_the_original_root() {
    let session = parent();
    let (mid, tx, _, mid_dir) = start(
        &session,
        "s_mid",
        point(&session.dir, 0),
        Continuation::Rewind {
            note: "continued".into(),
            summary: None,
            name: None,
        },
        None,
        Vec::new(),
        vec![Scripted::text("mid-done")],
    );
    let _mid = turn(mid, &tx, "middle");
    let (b, tx, provider, _) = fork(
        &session,
        point(&mid_dir, 0),
        Vec::new(),
        vec![Scripted::text("fork-done")],
    );
    let _b = turn(b, &tx, &task());
    assert_eq!(provider.requests()[0].cache_key, "s_05c85dd431fb8428");
}

#[test]
fn a_session_start_context_sits_between_the_prefix_and_fork_task() {
    let session = parent();
    let hooks = StartHooks::new();
    hooks.answer(start_added("fiber.test/start", "hook says hi"));
    let (b, tx, provider, dir) = fork(
        &session,
        point(&session.dir, 2),
        Vec::new(),
        vec![Scripted::text("fork-done")],
    );
    let _b = turn(b.hooks(hooks), &tx, &task());
    let parent = &session.provider.requests()[2];
    let first = &provider.requests()[0];
    let k = parent.conversation.len();
    assert_eq!(first.conversation[..k], parent.conversation[..]);
    assert_eq!(first.conversation.len(), k + 2);
    assert_eq!(user(&first.conversation[k]), "hook says hi");
    assert_eq!(user(&first.conversation[k + 1]), task());
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &([
            "session_started",
            "preamble_built",
            "context_added",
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
    assert_eq!(lines[2].payload["hook"], "session_start");
    assert_eq!(lines[2].payload["text"], "hook says hi");
    assert_eq!(lines[3].payload["input"][0]["content"][0]["text"], task());
}

#[test]
fn an_isolated_forks_workspace_notice_follows_start_context_without_changing_the_prefix() {
    let session = parent();
    let hooks = StartHooks::new();
    hooks.answer(start_added("fiber.test/start", "hook says hi"));
    let (b, tx, provider, dir) = fork(
        &session,
        point(&session.dir, 2),
        Vec::new(),
        vec![Scripted::text("fork-done")],
    );
    let notice = r#loop::fork_workspace("/fork", "/parent");
    let task = fork_task(
        &SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
        1,
        "check it",
        &notice,
        true,
    );
    let _b = turn(b.hooks(hooks), &tx, &task);
    let parent = &session.provider.requests()[2];
    let first = &provider.requests()[0];
    let k = parent.conversation.len();
    // First-turn context stays between the inherited prefix and task.
    assert_eq!(first.conversation[..k], parent.conversation[..]);
    assert_eq!(first.conversation.len(), k + 2);
    assert_eq!(user(&first.conversation[k]), "hook says hi");
    assert_eq!(user(&first.conversation[k + 1]), task);
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &([
            "session_started",
            "preamble_built",
            "context_added",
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
    assert_eq!(lines[3].payload["input"][0]["content"][0]["text"], task);
}

struct MessageHooks(Mutex<Option<BeforeMessageAnswer>>);

impl Hooks for MessageHooks {
    fn before_message(&self, _: &contract::hook::BeforeMessage<'_>) -> BeforeMessageAnswer {
        self.0.lock().unwrap().take().unwrap()
    }
    fn after_tool(&self, _: &contract::hook::AfterToolCall<'_>) -> contract::hook::AfterToolAnswer {
        contract::hook::AfterToolAnswer {
            outcome: contract::hook::AfterToolOutcome::Unchanged,
            changed_by: Vec::new(),
            notices: Vec::new(),
        }
    }
    fn before_tool(
        &self,
        _: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::BeforeToolAnswer {
        contract::hook::BeforeToolAnswer {
            outcome: contract::hook::BeforeToolOutcome::Unchanged,
            notices: Vec::new(),
        }
    }
    fn check_tool(&self, _: &contract::hook::BeforeToolCall<'_>) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }
    fn session_start(&self, _: &contract::hook::SessionStart<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }
    fn turn_start(&self, _: &contract::hook::TurnStart<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }
    fn before_model_call(
        &self,
        _: &contract::hook::BeforeModelCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }
    fn turn_end(&self, _: &contract::hook::TurnEnd<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }
    fn before_compaction(
        &self,
        _: &contract::hook::BeforeCompaction<'_>,
    ) -> contract::hook::BeforeCompactionAnswer {
        fakes::no_note()
    }
    fn deliver_to(&self, _: mpsc::Sender<Delivery>) {}
}

#[test]
fn a_before_message_replacement_replaces_the_fork_task() {
    let session = parent();
    let hooks = Arc::new(MessageHooks(Mutex::new(Some(BeforeMessageAnswer {
        outcome: BeforeMessageOutcome::Passed {
            replaced: Some(Replaced {
                content: vec![ContentPart::Text {
                    text: "replaced task".into(),
                }],
                changed_by: vec!["fiber.test/scrub".into()],
            }),
            context: Vec::new(),
        },
        notices: Vec::new(),
    }))));
    let (b, tx, provider, dir) = fork(
        &session,
        point(&session.dir, 2),
        Vec::new(),
        vec![Scripted::text("fork-done")],
    );
    let _b = turn(b.hooks(hooks), &tx, &task());
    let requests = provider.requests();
    let first = &requests[0];
    let parent = &session.provider.requests()[2];
    let k = parent.conversation.len();
    assert_eq!(first.conversation[..k], parent.conversation[..]);
    assert_eq!(first.conversation.len(), k + 1);
    assert_eq!(user(&first.conversation[k]), "replaced task");
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        FORK_TURN,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let input = &lines
        .iter()
        .find(|line| line.kind() == EventKind::TurnStarted)
        .unwrap()
        .payload["input"];
    assert_eq!(input.as_array().unwrap().len(), 1);
    assert_eq!(input[0]["type"], "message");
    assert_eq!(
        input[0]["content"],
        json!([{"type":"text", "text":"replaced task"}])
    );
    assert_eq!(input[0]["changed_by"], json!(["fiber.test/scrub"]));
    assert!(
        !lines.iter().any(|line| {
            serde_json::to_string(&line.payload)
                .unwrap()
                .contains("you are a fork of session")
        }),
        "{lines:?}"
    );
    assert!(!format!("{requests:?}").contains("you are a fork of session"));
}

#[test]
fn a_before_message_refusal_sends_nothing_and_logs_nothing() {
    let session = parent();
    let hooks = Arc::new(MessageHooks(Mutex::new(Some(BeforeMessageAnswer {
        outcome: BeforeMessageOutcome::Refused(contract::hook::Refusal {
            extension: "fiber.test/guard".into(),
            reason: "no way".into(),
        }),
        notices: Vec::new(),
    }))));
    let (b, tx, provider, dir) = fork(&session, point(&session.dir, 2), Vec::new(), Vec::new());
    let mut b = b.hooks(hooks);
    let (acked, ack) = mpsc::channel();
    let mut prompt = support::message(&task());
    prompt.sender.command_id = Some(contract::CommandId("c_fork_task".into()));
    tx.send(Delivery::Prompt(
        prompt,
        Ack(Box::new(move |answer| acked.send(answer).unwrap())),
    ))
    .unwrap();
    tx.send(Delivery::Close(support::ignore())).unwrap();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        done.send(b.turn()).unwrap();
    });
    let deadline = Deadline::after(DEADLINE);
    let rejection = deadline
        .recv_or_fail(&ack, "the fork task was refused")
        .unwrap_err();
    assert_eq!(rejection.code, ErrorCode::MessageRefused);
    assert_eq!(
        rejection.message,
        "Extension fiber.test/guard refused the message: no way"
    );
    assert_eq!(
        deadline
            .recv_or_fail(&finished, "the refused fork closed")
            .unwrap(),
        None
    );
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(["session_started", "preamble_built"].map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(provider.requests().is_empty());
}

#[test]
fn a_job_the_parent_left_running_is_no_orphan_in_the_fork() {
    let mut session = Session::new(
        vec![Scripted::text("one-done"), Scripted::text("two-done")],
        None,
    );
    session.inbox.send(delivery("one")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    session
        .log
        .append(
            &Event::JobStarted(JobStarted {
                job_id: JobId("j_orphan".into()),
                tool: None,
                extension: None,
                description: "running".into(),
                output_path: "jobs/j_orphan".into(),

                pgid: None,
                start_time: None,
                kind: None,
            }),
            None,
            None,
        )
        .unwrap();
    session.inbox.send(delivery("two")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));
    let (b, tx, provider, dir) = fork(
        &session,
        point(&session.dir, 1),
        Vec::new(),
        vec![Scripted::text("fork-done")],
    );
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(["session_started", "preamble_built"].map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let _b = turn(b, &tx, &task());
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        FORK_TURN,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.kind() == EventKind::JobCompleted)
    );
    assert!(!format!("{:?}", provider.requests()[0].conversation).contains("j_orphan"));
    assert_eq!(provider.requests().len(), 1);
}

fn prepared() -> ReloadPrepared {
    ReloadPrepared {
        prompt: PromptPatch {
            system: Some("Reloaded system bytes.".into()),
            append: None,
            extensions: Vec::new(),
            extension_dirs: Vec::new(),
            extension_sections: Vec::new(),
            skills_disabled: Vec::new(),
            cache_lifetime: CacheLifetime::FiveMinutes,
            deferrals: Default::default(),
            modes: Default::default(),
        },
        tools: vec![("builtin".into(), tool("probe"))],
        extensions: vec![LoadedExtension {
            name: "fresh".into(),
            version: "2".into(),
            replaces: Vec::new(),
        }],
        notices: Vec::new(),
        server_sync: r#loop::ServerSync {
            servers: contract::events::ReloadedServers {
                kept: Vec::new(),
                restarted: Vec::new(),
                started: Vec::new(),
                stopped: Vec::new(),
            },
            server_records: Vec::new(),
            server_failures: Vec::new(),
            new_prompts: None,
        },
        extension_failures: Vec::new(),
        hooks: None,
        connection: None,
        reviewer: Err(contract::shapes::Failure {
            code: ErrorCode::NoModel,
            message: "no reviewer".into(),
            retry_after_ms: None,
            provider: None,
        }),
        reviewer_observe: None,
        credential_files: Vec::new(),
        settings: ReloadSettings {
            reviewer_notes: "new notes".into(),
            limits: Default::default(),
            retry: Default::default(),
            compaction: Default::default(),
            budget: None,
            idle_exit: None,
            warm_cap: None,
        },
        installed: Box::new(|| {}),
    }
}

#[test]
fn a_fork_after_a_reload_sends_the_reloaded_tools_and_runs_one() {
    for after_point in [false, true] {
        let mut session = Session::new(
            vec![
                Scripted::text("one-done"),
                Scripted::text("two-done"),
                Scripted::text("three-done"),
            ],
            None,
        );
        session.inbox.send(delivery("one")).unwrap();
        assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        session.looped = Some(
            session
                .looped
                .take()
                .unwrap()
                .reloader(Arc::new(|_| Ok(prepared()))),
        );
        if after_point {
            session.inbox.send(delivery("two")).unwrap();
            assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        }
        session
            .inbox
            .send(Delivery::Reload(support::ignore()))
            .unwrap();
        session.inbox.send(delivery("reloaded")).unwrap();
        assert_eq!(session.turn(), Some(TurnOutcome::Completed));
        let own = tool("probe");
        let own_definition = own.definition();
        let (b, tx, provider, dir) = fork(
            &session,
            point(&session.dir, 1),
            vec![own],
            vec![
                calls_reply("probe it", &[("probe", paris())]),
                Scripted::text("fork-done"),
            ],
        );
        let _b = turn(b, &tx, &task());
        let first = &provider.requests()[0];
        let reason = if after_point { "start" } else { "reload" };
        assert_eq!(
            first.sent_tools.as_ref().unwrap(),
            &definitions(&session.dir, reason)
        );
        assert_eq!(
            first
                .sent_tools
                .as_ref()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "probe"),
            !after_point
        );
        // The fork has the tools its parent declared before the point, and
        // no others (`docs/delegates.md`, "Forks").
        let declared = if after_point {
            Vec::new()
        } else {
            vec![own_definition]
        };
        assert_eq!(first.tools, declared);
        let lines = log::read(&dir).unwrap();
        assert_eq!(lines[0].kind(), EventKind::SessionStarted);
        assert_eq!(lines[1].kind(), EventKind::PreambleBuilt);
        fakes::event_kinds::assert_kinds_multiset(
            &support::kinds(&lines),
            &[
                &["session_started", "preamble_built", "turn_started"][..],
                support::STEP,
                &[
                    "assistant_message_started",
                    "text_completed",
                    "tool_call_requested",
                    "usage_recorded",
                    "assistant_message_completed",
                    "tool_call_completed",
                ],
                if after_point {
                    &[][..]
                } else {
                    &["tool_call_started"][..]
                },
                support::STEP,
                &[
                    "assistant_message_started",
                    "text_completed",
                    "usage_recorded",
                    "assistant_message_completed",
                ],
                support::ENDED,
            ]
            .concat(),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
        let completion = lines
            .iter()
            .find(|line| line.kind() == EventKind::ToolCallCompleted)
            .unwrap();
        if after_point {
            assert_eq!(completion.payload["status"], "failed");
            assert_eq!(completion.payload["error"]["code"], "unknown_tool");
        } else {
            assert_eq!(completion.payload["status"], "completed");
        }
    }
}

#[test]
fn a_hub_fork_starts_with_a_parentless_forked_from_record() {
    let mut parent = Session::new(vec![Scripted::text("source")], None);
    parent.inbox.send(delivery("one")).unwrap();
    assert_eq!(parent.turn(), Some(TurnOutcome::Completed));
    let from = point(&parent.dir, 0);
    let (looped, _, _, dir) = start(
        &parent,
        FORK,
        from.clone(),
        Continuation::Fork {
            parent: None,
            name: None,
        },
        None,
        Vec::new(),
        Vec::new(),
    );
    let started = log::read(&dir)
        .unwrap()
        .into_iter()
        .find(|line| line.kind() == EventKind::SessionStarted)
        .unwrap();
    assert_eq!(
        started.payload["forked_from"],
        json!({"session_id": from.session_id.0, "seq": from.seq.0})
    );
    assert!(started.payload.get("parent").is_none());
    assert!(started.payload.get("rewind").is_none());
    drop(looped);
}

/// The text every rendered input carries, joined: model-visible words
/// without the request scaffolding around them.
fn texts(conversation: &[Input]) -> String {
    let mut out = String::new();
    for input in conversation {
        match input {
            Input::User { text, .. }
            | Input::Assistant { text, .. }
            | Input::Reasoning { text, .. }
            | Input::ToolResult { text, .. } => {
                out.push_str(text);
                out.push('\n');
            }
            Input::ToolCall { .. } | Input::ToolSearchResult { .. } => {}
        }
    }
    out
}

/// A fork past the nudge threshold names its own log in the nudge and in
/// the compaction note request, not its parent's (`docs/compaction.md`,
/// "Looking back").
#[test]
fn a_forked_nudge_and_note_name_the_forks_own_log() {
    let session = parent();
    let (b, tx, provider, dir) = fork(
        &session,
        point(&session.dir, 1),
        vec![tool("test_tool")],
        vec![
            with_tokens(calls_reply("", &[("test_tool", paris())]), 266_666, 0),
            with_tokens(calls_reply("", &[("test_tool", paris())]), 399_999, 0),
            Scripted::text("The note."),
            Scripted::text("fork-done"),
        ],
    );
    let expected = dir.join("events.jsonl").display().to_string();
    let _b = turn(b, &tx, &task());
    let requests = provider.requests();
    // All four scripted replies run in the one fork turn.
    assert_eq!(requests.len(), 4);
    // The fork's first request carries the pre-point parent turn ("one" was
    // answered before the point) and not the past-point reply ("two-done"
    // answers the request after the point).
    let first = texts(&requests[0].conversation);
    assert!(first.contains("one-done"), "{first:?}");
    assert!(!first.contains("two-done"), "{first:?}");
    // The nudge names the fork's own log: 266_666 measured tokens plus the
    // one-token tool result trips the two-thirds check at 266_667.
    let nudge = user(requests[1].conversation.last().unwrap());
    assert!(
        nudge.starts_with("Fiber: your context holds 266667 tokens. At 400000 tokens"),
        "{nudge:?}"
    );
    assert!(nudge.contains(&expected), "{nudge:?}");
    assert!(
        nudge.ends_with(&format!("{FORK}/events.jsonl.")),
        "{nudge:?}"
    );
    assert!(!nudge.contains("s_05c85dd431fb8428"), "{nudge:?}");
    // The automatic compaction at 400_000 tokens asks for the note against
    // the fork's own log too.
    let asked = user(requests[2].conversation.last().unwrap());
    assert!(
        asked.starts_with("Fiber is about to restart your context."),
        "{asked:?}"
    );
    assert!(
        asked.contains(&format!("The session log is at {expected}.")),
        "{asked:?}"
    );
}
