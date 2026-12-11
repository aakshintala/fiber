//! `extension_exec` is written once at the drain that takes it, idle or
//! mid-turn, and starts no turn (`docs/extensions.md`, "Host calls").

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use contract::GenerationId;
use contract::SessionId;
use contract::commands::Name;
use contract::events::UsageRecorded;
use contract::events::{
    Answer, CallStatus, Control, EventKind, ExtensionExec, ExtensionLog, Interaction,
    InteractionRequested, InteractionResolved, NamedBy, ResolvedBy, ShellCommand,
    ShellCommandStarted,
};
use contract::inbox::{Ack, Delivery, Handshake};
use contract::shapes::Process;
use contract::shapes::Tokens;
use contract::shapes::Worktree;
use contract::{ErrorCode, RequestId, TurnId};
use log::Log;

use super::{TurnInput, Waited};
use crate::naming::{Named, PINNED};
use crate::rewind::command::REWOUND_CLOSING;
use crate::{Loop, Model};
use fakes::{Deadline, NoRules};

const DEADLINE: Duration = Duration::from_secs(10);

fn logged(message: &str) -> ExtensionLog {
    ExtensionLog {
        extension: "fiber.test/notes".into(),
        message: message.into(),
    }
}

fn diag_text(home: &fakes::TempDir) -> String {
    std::fs::read_to_string(
        home.path()
            .join("logs")
            .join("session-s_05c85dd431fb8428.log"),
    )
    .unwrap_or_default()
}

fn saved_kinds(home: &fakes::TempDir) -> Vec<EventKind> {
    log::read(&home.path().join("s_05c85dd431fb8428"))
        .unwrap_or_default()
        .into_iter()
        .map(|line| line.kind())
        .collect()
}

fn exec(program: &str) -> ExtensionExec {
    ExtensionExec {
        extension: "fiber.test/notes".into(),
        program: program.into(),
        args: vec!["status".into()],
        cwd: "/w".into(),
        process: Process {
            exit_code: Some(0),
            signal: None,
            timed_out: false,
        },
    }
}

fn started() -> (Loop, Arc<Log>, log::Watcher, fakes::TempDir) {
    started_with(None)
}

/// [`started`] with `worktree` on `session_started`.
fn started_with(worktree: Option<Worktree>) -> (Loop, Arc<Log>, log::Watcher, fakes::TempDir) {
    let (looped, log, watched, home, _inbox, _provider) = world(worktree, Vec::new());
    (looped, log, watched, home)
}

fn started_with_clock(
    clock: Arc<dyn contract::clock::Clock>,
) -> (Loop, Arc<Log>, log::Watcher, fakes::TempDir) {
    let (looped, log, watched, home, _inbox, _provider) = world_with_clock(None, Vec::new(), clock);
    (looped, log, watched, home)
}

/// A started loop with its inbox still held by the test and `script` as
/// its provider's replies.
fn world(
    worktree: Option<Worktree>,
    script: Vec<fakes::Scripted>,
) -> (
    Loop,
    Arc<Log>,
    log::Watcher,
    fakes::TempDir,
    mpsc::Sender<Delivery>,
    Arc<fakes::ScriptedProvider>,
) {
    world_with_clock(worktree, script, fakes::clock::FakeClock::new())
}

fn world_with_clock(
    worktree: Option<Worktree>,
    script: Vec<fakes::Scripted>,
    clock: Arc<dyn contract::clock::Clock>,
) -> (
    Loop,
    Arc<Log>,
    log::Watcher,
    fakes::TempDir,
    mpsc::Sender<Delivery>,
    Arc<fakes::ScriptedProvider>,
) {
    let home = fakes::TempDir::new("fiber-exec-inbox");
    let workspace = home.path().join("workspace");
    let credentials = home.path().join("credentials");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&credentials).unwrap();
    let log = Arc::new(
        Log::create(
            home.path(),
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&clock),
        )
        .unwrap(),
    );
    let (inbox, rx) = mpsc::channel::<Delivery>();
    let provider = Arc::new(fakes::ScriptedProvider::new(script));
    let looped = Loop::start(
        crate::Session {
            log: Arc::clone(&log),
            provider: Arc::clone(&provider) as Arc<dyn contract::provider::Provider>,
            model: Model {
                reference: "fake/model".into(),
                cost: None,
                subscription: false,
            },
            prompt: crate::prompt::PromptInputs::new(
                home.path().to_path_buf(),
                "/bin/sh".into(),
                home.path()
                    .join("s_05c85dd431fb8428/events.jsonl")
                    .display()
                    .to_string(),
                Arc::clone(&clock) as Arc<dyn contract::clock::Clock>,
                fakes::CONTEXT_WINDOW,
            ),
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: workspace.display().to_string(),
                credentials,
                credential_files: Vec::new(),
                rules: Arc::new(NoRules),
            },
        },
        worktree,
    )
    .unwrap();
    let watched = log.watch();
    (looped, log, watched, home, inbox, provider)
}

struct CommandTool(&'static str);
impl contract::tool::Tool for CommandTool {
    fn definition(&self) -> contract::provider::ToolDefinition {
        contract::provider::ToolDefinition {
            name: self.0.into(),
            description: "command fixture".into(),
            input_schema: serde_json::json!({"type":"object"}),
            deferred: false,
            hosted: None,
        }
    }
    fn effects(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<contract::tool::Effects, contract::tool::EffectsError> {
        Ok(contract::tool::Effects {
            declared: contract::shapes::DeclaredEffects {
                effects: vec![contract::shapes::Effect::Reads],
                reversible: true,
                paths: None,
                confined: false,
            },
            subject: None,
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
        })
    }
    fn run(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
        _: &dyn contract::tool::Cancel,
        _: &dyn contract::emit::Emit,
    ) -> contract::tool::Output {
        contract::tool::Output::default()
    }
}

fn inner_delivery(name: &str) -> Delivery {
    Delivery::InnerCall(contract::inbox::InnerCallRequest {
        extension: "ext".into(),
        command: contract::CommandId("c_1".into()),
        name: name.into(),
        arguments: serde_json::json!({}),
        cancel: Arc::new(fakes::CancelToken::new()),
        taken: Box::new(|| {}),
        answer: Box::new(|_| {}),
    })
}

#[test]
fn running_admission_holds_a_command_request_without_writing_it() {
    let (mut looped, _log, _watched, home) = started();
    let watchdog = fakes::Watchdog::matching(&home.path().display().to_string());
    looped
        .admit_running(inner_delivery("a"), &TurnId("t_1".into()))
        .unwrap();
    assert_eq!(looped.deferred.len(), 1);
    assert!(matches!(
        looped.deferred.front(),
        Some(Delivery::InnerCall(_))
    ));
    assert_eq!(saved_kinds(&home), [EventKind::SessionStarted]);
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

struct Unanswered(Arc<std::sync::atomic::AtomicBool>);
impl Drop for Unanswered {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn an_alone_request_after_command_end_or_shutdown_writes_nothing_and_never_calls_taken() {
    for shutdown in [false, true] {
        let (mut looped, _log, _watched, home) = started();
        let watchdog = fakes::Watchdog::matching(&home.path().display().to_string());
        let source = Arc::new(fakes::CancelToken::new());
        if shutdown {
            looped.cancel.shutdown(143);
        } else {
            source.cancel();
        }
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = Unanswered(dropped.clone());
        let taken = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let taking = taken.clone();
        let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let answering = answered.clone();
        let request = contract::inbox::InnerCallRequest {
            extension: "ext".into(),
            command: contract::CommandId("c_1".into()),
            name: "a".into(),
            arguments: serde_json::json!({}),
            cancel: source,
            taken: Box::new(move || {
                taking.store(true, std::sync::atomic::Ordering::SeqCst);
            }),
            answer: Box::new(move |_| {
                answering.store(true, std::sync::atomic::Ordering::SeqCst);
                drop(guard);
            }),
        };
        fakes::within(
            "drop stopped command request",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || {
                looped.run_alone(request).unwrap();
            },
        );
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!taken.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!answered.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(saved_kinds(&home), [EventKind::SessionStarted]);
        watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    }
}

#[test]
fn the_drain_runs_commands_in_order_and_preserves_interleaved_model_switches() {
    for order in [
        vec!["switch", "a"],
        vec!["a", "switch"],
        vec!["a", "switch", "b"],
    ] {
        let (mut looped, _log, _watched, home) = started();
        let watchdog = fakes::Watchdog::matching(&home.path().display().to_string());
        for name in ["a", "b"] {
            let tool: Arc<dyn contract::tool::Tool> = Arc::new(CommandTool(name));
            looped.tools.insert(
                name.into(),
                ("test".into(), tool.clone(), tool.definition()),
            );
        }
        for item in &order {
            let delivery = if *item == "switch" {
                Delivery::Model(
                    serde_json::from_value(serde_json::json!({"model":"fake/other"})).unwrap(),
                    ignore(),
                )
            } else {
                inner_delivery(item)
            };
            looped.deferred.push_back(delivery);
        }
        let looped = fakes::within(
            "boundary command drain",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || {
                looped.drain(&TurnId("t_1".into())).unwrap();
                looped
            },
        );
        assert_eq!(looped.deferred.len(), 1);
        assert!(matches!(
            looped.deferred.front(),
            Some(Delivery::Model(_, _))
        ));
        let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
        let requested: Vec<_> = lines
            .iter()
            .filter(|line| line.kind() == EventKind::ToolCallRequested)
            .map(|line| line.payload["name"].as_str().unwrap())
            .collect();
        let expected: Vec<_> = order
            .iter()
            .copied()
            .filter(|item| *item != "switch")
            .collect();
        assert_eq!(requested, expected);
        assert!(lines.iter().all(|line| line.turn_id.is_none()));
        let mut kinds = vec![EventKind::SessionStarted];
        for _ in &requested {
            kinds.extend([
                EventKind::ToolCallRequested,
                EventKind::ToolCallStarted,
                EventKind::ToolCallCompleted,
            ]);
        }
        assert_eq!(
            lines.iter().map(|line| line.kind()).collect::<Vec<_>>(),
            kinds
        );
        watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    }
}

#[test]
fn start_records_the_worktree_on_session_started() {
    let (_looped, _log, _watched, home) = started_with(Some(Worktree {
        path: "/w".to_owned(),
        branch: "fiber/s_test".to_owned(),
        repository: Some("/r/.git".to_owned()),
    }));
    let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert_eq!(
        lines[0].payload["worktree"],
        serde_json::json!({"path": "/w", "branch": "fiber/s_test", "repository": "/r/.git"}),
    );
    let (_looped, _log, _watched, home) = started();
    let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
    assert_eq!(lines[0].kind(), EventKind::SessionStarted);
    assert!(!lines[0].payload.contains_key("worktree"));
}

fn extension_job() -> Delivery {
    let id = contract::JobId("j_extension".into());
    Delivery::ExtensionJob(
        contract::events::JobStarted {
            job_id: id.clone(),
            tool: None,
            extension: Some("fiber.test/notes".into()),
            description: "scan".into(),
            output_path: "/child/events.jsonl".into(),

            pgid: None,
            start_time: None,
            kind: None,
        },
        contract::events::DelegateStarted {
            job_id: id,
            delegate_session_id: SessionId::parse("s_efdc31613ea05900")
                .expect("canonical session ID"),
            harness: "fiber".into(),
            model: "fake/model".into(),
            workspace: "/w".into(),
            worktree: None,
            forked_from: None,
        },
    )
}

#[test]
fn an_extension_job_start_is_written_without_turn_or_action_at_each_drain() {
    for running in [false, true] {
        let (mut looped, _log, _watched, home) = started();
        let mut input = TurnInput::of(Vec::new());
        if running {
            looped
                .admit_running(extension_job(), &TurnId("t_test".into()))
                .unwrap();
        } else {
            looped.admit_idle(extension_job(), &mut input).unwrap();
        }
        let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
        assert_eq!(
            lines.iter().map(|line| line.kind()).collect::<Vec<_>>(),
            ["session_started", "job_started", "delegate_started"].map(EventKind::from_name)
        );
        assert!(
            lines
                .iter()
                .all(|line| line.turn_id.is_none() && line.action_id.is_none())
        );
        assert_eq!(lines[1].payload["extension"], "fiber.test/notes");
        assert!(!lines[1].payload.contains_key("tool"));
        assert_eq!(lines[2].payload["job_id"], "j_extension");
        assert!(input.pieces.is_empty());
        assert!(looped.queued.is_empty());
        assert!(looped.deferred.is_empty());
    }
}

#[test]
fn an_extension_delegate_counts_as_a_delegate_not_an_ordinary_job() {
    let (mut looped, _log, _watched, home) = started();
    looped
        .admit_idle(extension_job(), &mut TurnInput::of(Vec::new()))
        .unwrap();
    let mut fold = crate::status::Fold::new(
        "/w".into(),
        "/w".into(),
        "fake/model".into(),
        None,
        Box::new(|| vec![contract::JobId("j_extension".into())]),
        Box::new(|| None),
        Box::new(|| 0),
    );
    fold.go_live();
    for line in log::read(&home.path().join("s_05c85dd431fb8428")).unwrap() {
        fold.observe(&line);
    }
    let status = fold.status();
    assert_eq!(status.delegates, 1);
    assert_eq!(status.jobs, 0);
}

#[test]
fn an_extension_exec_idle_is_written_once_and_starts_no_turn() {
    let (mut looped, _log, mut watched, _home) = started();
    let mut input = TurnInput::of(Vec::new());
    looped
        .admit_idle(Delivery::ExtensionExec(exec("git")), &mut input)
        .unwrap();
    assert!(
        input.pieces.is_empty(),
        "extension_exec starts no turn idle"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("extension_exec arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before extension_exec");
    assert_eq!(line.kind(), EventKind::ExtensionExec);
    assert!(line.turn_id.is_none(), "extension_exec carries no turn");
}

#[test]
fn an_extension_exec_mid_turn_is_written_once_and_queues_nothing() {
    let (mut looped, _log, mut watched, _home) = started();
    let turn = contract::TurnId("t_test".into());
    looped
        .admit_running(Delivery::ExtensionExec(exec("git")), &turn)
        .unwrap();
    assert!(
        looped.queued.is_empty(),
        "extension_exec queues nothing mid-turn"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("extension_exec arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before extension_exec");
    assert_eq!(line.kind(), EventKind::ExtensionExec);
    assert!(line.turn_id.is_none(), "extension_exec carries no turn");
}

#[test]
fn an_extension_log_idle_is_live_ephemeral_and_diagnostic_and_starts_no_turn() {
    let (mut looped, _log, mut watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    looped
        .admit_idle(Delivery::ExtensionLog(logged("hello")), &mut input)
        .unwrap();
    assert!(input.pieces.is_empty(), "extension_log starts no turn idle");
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("extension_log arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before extension_log");
    assert_eq!(line.kind(), EventKind::ExtensionLog);
    assert!(line.turn_id.is_none(), "extension_log carries no turn");
    assert!(line.seq.is_none(), "extension_log is ephemeral");
    assert_eq!(line.payload["extension"], "fiber.test/notes");
    assert_eq!(line.payload["message"], "hello");
    assert!(
        !saved_kinds(&home).contains(&EventKind::ExtensionLog),
        "extension_log is never saved"
    );
    assert!(
        diag_text(&home).ends_with("\"message\":\"fiber.test/notes: hello\"}\n"),
        "one line in logs/session-s_05c85dd431fb8428.log"
    );
}

#[test]
fn an_extension_log_mid_turn_is_live_ephemeral_and_diagnostic_and_queues_nothing() {
    let (mut looped, _log, mut watched, home) = started();
    let turn = contract::TurnId("t_test".into());
    looped
        .admit_running(Delivery::ExtensionLog(logged("hello")), &turn)
        .unwrap();
    assert!(
        looped.queued.is_empty(),
        "extension_log queues nothing mid-turn"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("extension_log arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before extension_log");
    assert_eq!(line.kind(), EventKind::ExtensionLog);
    assert!(line.turn_id.is_none(), "extension_log carries no turn");
    assert!(line.seq.is_none(), "extension_log is ephemeral");
    assert!(
        !saved_kinds(&home).contains(&EventKind::ExtensionLog),
        "extension_log is never saved"
    );
    assert!(
        diag_text(&home).ends_with("\"message\":\"fiber.test/notes: hello\"}\n"),
        "one line in logs/session-s_05c85dd431fb8428.log"
    );
}

fn usage(generation: &str) -> UsageRecorded {
    UsageRecorded {
        generation_id: GenerationId(generation.to_owned()),
        model: "scripted/s.json".to_owned(),
        tokens: Tokens {
            input: 10,
            cache_read: 0,
            cache_write: std::collections::BTreeMap::new(),
            output: 3,
        },
        input_bytes: 100,
        input_media: None,
        web_searches: None,
        cost: Some(0.01),
        subscription: None,
        extension: Some("fiber.test/notes".to_owned()),
        origin_session_id: None,
        reviewer: None,
        warming: None,
    }
}

/// An extension's `host.model` usage line is written once at the idle drain
/// and starts no turn.
#[test]
fn an_extension_usage_idle_is_written_once_and_starts_no_turn() {
    let (mut looped, _log, mut watched, _home) = started();
    let mut input = TurnInput::of(Vec::new());
    looped
        .admit_idle(Delivery::ExtensionUsage(usage("g_usage")), &mut input)
        .unwrap();
    assert!(
        input.pieces.is_empty(),
        "extension usage starts no turn idle"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("extension usage arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before extension usage");
    assert_eq!(line.kind(), EventKind::UsageRecorded);
    assert!(line.turn_id.is_none(), "extension usage carries no turn");
    assert_eq!(line.payload["generation_id"], "g_usage");
    assert_eq!(line.payload["extension"], "fiber.test/notes");
}

fn asked(id: &str) -> InteractionRequested {
    InteractionRequested {
        request_id: RequestId(id.into()),
        interaction: Interaction::Confirm {
            prompt: "Overwrite?".into(),
        },
        action_ids: None,
        extension: Some("fiber.test/notes".into()),
        resumes: false,
    }
}

fn resolved(id: &str) -> InteractionResolved {
    InteractionResolved {
        request_id: RequestId(id.into()),
        by: ResolvedBy::Person,
        git: None,
        answer: Answer::Confirmed { confirmed: true },
    }
}

fn git_setup(workspace: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(args)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn a_person_resolution_records_git_facts_for_the_matching_ask() {
    let (mut looped, _log, _watched, home) = started_with_clock(Arc::new(support::clock::System));
    let workspace = home.path().join("workspace");
    git_setup(&workspace, &["init", "-q", "-b", "topic"]);
    git_setup(
        &workspace,
        &["config", "user.email", "fiber@example.invalid"],
    );
    git_setup(&workspace, &["config", "user.name", "Fiber test"]);
    std::fs::write(workspace.join("file"), "test").unwrap();
    git_setup(&workspace, &["add", "file"]);
    git_setup(&workspace, &["commit", "-q", "-m", "initial"]);
    git_setup(
        &workspace,
        &["remote", "add", "origin", "https://example.invalid/repo"],
    );

    let mut input = TurnInput::of(Vec::new());
    looped
        .admit_idle(Delivery::Interaction(asked("r_person_git")), &mut input)
        .unwrap();
    looped
        .admit_idle(
            Delivery::Resolved(resolved("r_person_git"), Ack(Box::new(|_| {}))),
            &mut input,
        )
        .unwrap();

    let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.kind() == EventKind::InteractionRequested)
            .count(),
        1
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.kind() == EventKind::InteractionResolved)
            .count(),
        1
    );
    let requested = lines
        .iter()
        .find(|line| line.kind() == EventKind::InteractionRequested)
        .expect("the ask is recorded");
    let resolved = lines
        .iter()
        .find(|line| line.kind() == EventKind::InteractionResolved)
        .expect("the answer is recorded");
    assert_eq!(requested.payload["request_id"], "r_person_git");
    assert_eq!(resolved.payload["request_id"], "r_person_git");
    assert_eq!(resolved.payload["by"], "person");
    assert_eq!(
        resolved.payload["git"],
        serde_json::json!({"branch": "topic", "upstream": "origin"})
    );
}

#[test]
fn an_interaction_idle_is_written_once_and_starts_no_turn() {
    let (mut looped, _log, mut watched, _home) = started();
    let mut input = TurnInput::of(Vec::new());
    looped
        .admit_idle(Delivery::Interaction(asked("r_1")), &mut input)
        .unwrap();
    assert!(input.pieces.is_empty(), "interaction starts no turn idle");
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("interaction_requested arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before interaction_requested");
    assert_eq!(line.kind(), EventKind::InteractionRequested);
    assert!(
        line.turn_id.is_none(),
        "interaction_requested carries no turn"
    );
    assert!(
        line.action_id.is_none(),
        "interaction_requested carries no action"
    );
    assert_eq!(line.payload["extension"], "fiber.test/notes");
}

#[test]
fn an_interaction_mid_turn_is_written_once_and_queues_nothing() {
    let (mut looped, _log, mut watched, _home) = started();
    let turn = TurnId("t_test".into());
    looped
        .admit_running(Delivery::Interaction(asked("r_1")), &turn)
        .unwrap();
    assert!(
        looped.queued.is_empty(),
        "interaction queues nothing mid-turn"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("interaction_requested arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before interaction_requested");
    assert_eq!(line.kind(), EventKind::InteractionRequested);
    assert!(
        line.turn_id.is_none(),
        "interaction_requested carries no turn"
    );
}

#[test]
fn a_resolved_idle_is_written_then_acked() {
    let (mut looped, _log, mut watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    let (tx, rx) = mpsc::channel();
    let dir = home.path().join("s_05c85dd431fb8428");
    let ack = Ack(Box::new(move |answer| {
        let seen = log::read(&dir)
            .unwrap_or_default()
            .into_iter()
            .map(|line| line.kind())
            .collect::<Vec<_>>();
        let _sent = tx.send((answer.is_ok(), seen));
    }));
    looped
        .admit_idle(Delivery::Resolved(resolved("r_1"), ack), &mut input)
        .unwrap();
    assert!(input.pieces.is_empty(), "resolved starts no turn idle");
    let (accepted, seen) = Deadline::after(DEADLINE).recv(&rx).expect("the ack runs");
    assert!(accepted, "resolved accepts its ack");
    assert_eq!(
        seen.last().cloned(),
        Some(EventKind::InteractionResolved),
        "the ack runs only once its line is in the log"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("interaction_resolved arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before interaction_resolved");
    assert_eq!(line.kind(), EventKind::InteractionResolved);
    assert!(
        line.turn_id.is_none(),
        "interaction_resolved carries no turn"
    );
}

#[test]
fn a_resolved_mid_turn_is_written_then_acked_and_queues_nothing() {
    let (mut looped, _log, mut watched, home) = started();
    let turn = TurnId("t_test".into());
    let (tx, rx) = mpsc::channel();
    let dir = home.path().join("s_05c85dd431fb8428");
    let ack = Ack(Box::new(move |answer| {
        let seen = log::read(&dir)
            .unwrap_or_default()
            .into_iter()
            .map(|line| line.kind())
            .collect::<Vec<_>>();
        let _sent = tx.send((answer.is_ok(), seen));
    }));
    looped
        .admit_running(Delivery::Resolved(resolved("r_1"), ack), &turn)
        .unwrap();
    assert!(looped.queued.is_empty(), "resolved queues nothing mid-turn");
    let (accepted, seen) = Deadline::after(DEADLINE).recv(&rx).expect("the ack runs");
    assert!(accepted, "resolved accepts its ack");
    assert_eq!(
        seen.last().cloned(),
        Some(EventKind::InteractionResolved),
        "the ack runs only once its line is in the log"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("interaction_resolved arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before interaction_resolved");
    assert_eq!(line.kind(), EventKind::InteractionResolved);
}

#[test]
fn interaction_lines_while_an_approval_waits_are_written_and_the_wait_goes_on() {
    let (mut looped, _log, mut watched, _home) = started();
    let pending = RequestId("r_approval".into());
    let turn = TurnId("t_test".into());
    let waited = looped
        .take_while_waiting(&pending, Delivery::Interaction(asked("r_1")), &turn)
        .unwrap();
    assert!(matches!(waited, Waited::Again));
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer.is_ok());
    }));
    let waited = looped
        .take_while_waiting(&pending, Delivery::Resolved(resolved("r_1"), ack), &turn)
        .unwrap();
    assert!(matches!(waited, Waited::Again));
    assert!(Deadline::after(DEADLINE).recv(&rx).expect("the ack runs"));
    let wait = Deadline::after(DEADLINE);
    let first = watched
        .recv_timeout(wait.left())
        .expect("interaction_requested arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before interaction_requested");
    let second = watched
        .recv_timeout(wait.left())
        .expect("interaction_resolved arrives in time")
        .expect("the log outlives the turn")
        .expect("the log ended before interaction_resolved");
    assert_eq!(first.kind(), EventKind::InteractionRequested);
    assert_eq!(second.kind(), EventKind::InteractionResolved);
}

fn ignore() -> Ack {
    Ack(Box::new(|_| {}))
}

fn reply(request_id: &str) -> Delivery {
    Delivery::Reply(
        contract::commands::Reply {
            request_id: RequestId(request_id.into()),
            answer: contract::commands::ReplyAnswer::Approval {
                decision: contract::events::Decision::Allow,
                feedback: None,
                remember: None,
            },
        },
        ignore(),
    )
}

fn prompt() -> Delivery {
    Delivery::Prompt(
        contract::inbox::Message {
            content: Vec::new(),
            sender: contract::shapes::Sender {
                origin: contract::shapes::Origin::Driver,
                command_id: None,
            },
        },
        ignore(),
    )
}

fn steer() -> Delivery {
    Delivery::Steer(
        contract::inbox::Message {
            content: Vec::new(),
            sender: contract::shapes::Sender {
                origin: contract::shapes::Origin::Driver,
                command_id: None,
            },
        },
        ignore(),
    )
}

fn close() -> Delivery {
    Delivery::Close(ignore())
}

fn name(text: &str) -> Delivery {
    Delivery::Name(Name { text: text.into() }, ignore())
}

fn control_with(name: Option<&str>) -> Control {
    Control {
        compact: None,
        questions: None,
        skill: None,
        name: name.map(str::to_owned),
    }
}

/// The ack's answer, failing at [`DEADLINE`].
fn answered(rx: &mpsc::Receiver<contract::inbox::Answer>) -> contract::inbox::Answer {
    Deadline::after(DEADLINE).recv(rx).expect("the ack runs")
}

fn held_kinds(looped: &Loop) -> Vec<&str> {
    looped
        .deferred
        .iter()
        .map(|held| match held {
            Delivery::Prompt(..) => "prompt",
            Delivery::Steer(..) => "steer",
            Delivery::Reply(reply, _) => {
                if reply.request_id.0 == "r_1" {
                    "reply r_1"
                } else {
                    "reply other"
                }
            }
            Delivery::Close(_) => "close",
            Delivery::SteerDrop(..)
            | Delivery::Name(..)
            | Delivery::AddDirectory(..)
            | Delivery::Sandbox(..)
            | Delivery::Message(..)
            | Delivery::Model(..)
            | Delivery::Reload(..)
            | Delivery::McpReconnect(..)
            | Delivery::Credential(..)
            | Delivery::Rewind(..)
            | Delivery::ChangeWorkspace(..)
            | Delivery::Compaction(..)
            | Delivery::Job(_)
            | Delivery::JobLine(_)
            | Delivery::ExtensionExec(_)
            | Delivery::InnerCall(_)
            | Delivery::ExtensionLog(_)
            | Delivery::ProposeNotes(..)
            | Delivery::ExtensionJob(..)
            | Delivery::ExtensionUsage(_)
            | Delivery::DelegateUsage { .. }
            | Delivery::Interaction(_)
            | Delivery::Resolved(..)
            | Delivery::Shell(..)
            | Delivery::ShellStarted(..)
            | Delivery::Cancelled => "other",
        })
        .collect()
}

#[test]
fn take_held_answer_returns_the_matching_reply_and_keeps_the_rest_in_order() {
    let (mut looped, _log, _watched, _home) = started();
    looped.deferred.push_back(prompt());
    looped.deferred.push_back(steer());
    looped.deferred.push_back(reply("r_2"));
    looped.deferred.push_back(reply("r_1"));
    let taken = looped.take_held_answer(&RequestId("r_1".into()));
    assert!(matches!(taken, Some(Delivery::Reply(reply, _)) if reply.request_id.0 == "r_1"));
    assert_eq!(held_kinds(&looped), ["prompt", "steer", "reply other"]);
}

#[test]
fn take_held_answer_prefers_an_earlier_close_to_a_later_reply() {
    let (mut looped, _log, _watched, _home) = started();
    looped.deferred.push_back(reply("r_9"));
    looped.deferred.push_back(close());
    looped.deferred.push_back(reply("r_1"));
    let taken = looped.take_held_answer(&RequestId("r_1".into()));
    assert!(matches!(taken, Some(Delivery::Close(_))));
    assert_eq!(held_kinds(&looped), ["reply other", "reply r_1"]);
}

#[test]
fn take_held_answer_with_only_stale_replies_returns_none_and_keeps_them() {
    let (mut looped, _log, _watched, _home) = started();
    looped.deferred.push_back(reply("r_9"));
    looped.deferred.push_back(reply("r_8"));
    assert!(looped.take_held_answer(&RequestId("r_1".into())).is_none());
    assert_eq!(held_kinds(&looped), ["reply other", "reply other"]);
}

#[test]
fn a_person_name_idle_is_written_then_acked_and_pins() {
    let (mut looped, _log, mut watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    let (tx, rx) = mpsc::channel();
    let dir = home.path().join("s_05c85dd431fb8428");
    let ack = Ack(Box::new(move |answer| {
        let seen = log::read(&dir)
            .unwrap_or_default()
            .into_iter()
            .map(|line| line.kind())
            .collect::<Vec<_>>();
        let _sent = tx.send((answer, seen));
    }));
    looped
        .admit_idle(
            Delivery::Name(
                Name {
                    text: "Mine".into(),
                },
                ack,
            ),
            &mut input,
        )
        .unwrap();
    assert!(input.pieces.is_empty(), "a name starts no turn idle");
    let (answer, seen) = Deadline::after(DEADLINE).recv(&rx).expect("the ack runs");
    assert!(
        matches!(answer, Ok(None)),
        "a name accepts its ack with no answer"
    );
    assert_eq!(
        seen,
        [EventKind::SessionStarted, EventKind::SessionNamed],
        "the ack runs only once its line is in the log"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("session_named arrives in time")
        .expect("the log outlives the drain")
        .expect("the log ended before session_named");
    assert_eq!(line.kind(), EventKind::SessionNamed);
    assert_eq!(line.payload["name"], "Mine");
    assert_eq!(line.payload["by"], "person");
    assert!(
        line.turn_id.is_none(),
        "the person's session_named carries no turn"
    );
    assert!(
        line.action_id.is_none(),
        "the person's session_named carries no action"
    );
    let Named::Pinned(failure) = looped
        .naming
        .judge(CallStatus::Completed, Some(&control_with(Some("x"))))
    else {
        panic!("the person's name pins the session");
    };
    assert_eq!(failure.code, ErrorCode::NamePinned);
    assert_eq!(failure.message, PINNED);
}

#[test]
fn an_empty_person_name_writes_null_and_unpins() {
    let (mut looped, _log, _watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    looped.admit_idle(name("Mine"), &mut input).unwrap();
    looped.admit_idle(name(""), &mut input).unwrap();
    assert_eq!(
        saved_kinds(&home),
        [
            EventKind::SessionStarted,
            EventKind::SessionNamed,
            EventKind::SessionNamed
        ],
    );
    let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap_or_default();
    let cleared = lines
        .iter()
        .filter(|line| line.kind() == EventKind::SessionNamed)
        .nth(1)
        .expect("the clear writes a second session_named");
    assert!(
        cleared.payload["name"].is_null(),
        "a clear writes name null"
    );
    assert_eq!(cleared.payload["by"], "person");
    let Named::Write(wrote) = looped
        .naming
        .judge(CallStatus::Completed, Some(&control_with(Some("x"))))
    else {
        panic!("the clear unpins the session");
    };
    assert_eq!(wrote.by, NamedBy::Model);
}

#[test]
fn a_person_name_after_close_is_accepted() {
    let (mut looped, _log, _watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    looped.take_close(ignore());
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer);
    }));
    looped
        .admit_idle(
            Delivery::Name(
                Name {
                    text: "Mine".into(),
                },
                ack,
            ),
            &mut input,
        )
        .unwrap();
    assert!(
        matches!(answered(&rx), Ok(None)),
        "a name after close is accepted"
    );
    assert_eq!(
        saved_kinds(&home),
        [EventKind::SessionStarted, EventKind::SessionNamed]
    );
    assert!(
        matches!(
            looped
                .naming
                .judge(CallStatus::Completed, Some(&control_with(Some("x")))),
            Named::Pinned(_)
        ),
        "the name after close pins"
    );
}

#[test]
fn a_person_name_mid_turn_is_written_with_no_turn_and_queues_nothing() {
    let (mut looped, _log, mut watched, home) = started();
    let turn = TurnId("t_test".into());
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer);
    }));
    looped
        .admit_running(
            Delivery::Name(
                Name {
                    text: "Mine".into(),
                },
                ack,
            ),
            &turn,
        )
        .unwrap();
    assert!(looped.queued.is_empty(), "a name queues nothing mid-turn");
    assert!(
        matches!(answered(&rx), Ok(None)),
        "a name mid-turn is accepted"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("session_named arrives in time")
        .expect("the log outlives the drain")
        .expect("the log ended before session_named");
    assert_eq!(line.kind(), EventKind::SessionNamed);
    assert_eq!(line.payload["name"], "Mine");
    assert_eq!(line.payload["by"], "person");
    assert!(
        line.turn_id.is_none(),
        "the person's session_named carries no turn"
    );
    assert_eq!(
        saved_kinds(&home),
        [EventKind::SessionStarted, EventKind::SessionNamed],
        "a name writes no steering_queue line"
    );
    assert!(
        matches!(
            looped
                .naming
                .judge(CallStatus::Completed, Some(&control_with(Some("x")))),
            Named::Pinned(_)
        ),
        "the mid-turn name pins"
    );
}

#[test]
fn a_person_name_while_an_approval_waits_is_written_and_the_wait_goes_on() {
    let (mut looped, _log, mut watched, home) = started();
    let pending = RequestId("r_approval".into());
    let turn = TurnId("t_test".into());
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer);
    }));
    let waited = looped
        .take_while_waiting(
            &pending,
            Delivery::Name(
                Name {
                    text: "Mine".into(),
                },
                ack,
            ),
            &turn,
        )
        .unwrap();
    assert!(matches!(waited, Waited::Again));
    assert!(
        matches!(answered(&rx), Ok(None)),
        "a name during an approval wait is accepted"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("session_named arrives in time")
        .expect("the log outlives the wait")
        .expect("the log ended before session_named");
    assert_eq!(line.kind(), EventKind::SessionNamed);
    assert_eq!(line.payload["name"], "Mine");
    assert_eq!(line.payload["by"], "person");
    assert_eq!(
        saved_kinds(&home),
        [EventKind::SessionStarted, EventKind::SessionNamed]
    );
}

#[test]
fn a_person_name_after_rewound_is_refused_and_writes_nothing() {
    let (mut looped, _log, _watched, home) = started();
    looped.rewound = true;
    let mut input = TurnInput::of(Vec::new());
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer);
    }));
    looped
        .admit_idle(
            Delivery::Name(
                Name {
                    text: "Mine".into(),
                },
                ack,
            ),
            &mut input,
        )
        .unwrap();
    match answered(&rx) {
        Err(rejection) => {
            assert_eq!(rejection.code, ErrorCode::Closing);
            assert_eq!(rejection.message, REWOUND_CLOSING);
        }
        Ok(_) => panic!("a name after rewound is refused"),
    }
    assert_eq!(saved_kinds(&home), [EventKind::SessionStarted]);
    assert!(
        matches!(
            looped
                .naming
                .judge(CallStatus::Completed, Some(&control_with(Some("x")))),
            Named::Write(_)
        ),
        "a refused name leaves the session unpinned"
    );
}

fn shell_delivery(
    command: &str,
    output: &str,
) -> (Delivery, mpsc::Receiver<contract::inbox::Answer>) {
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer);
    }));
    (
        Delivery::Shell(
            ShellCommand {
                command_id: None,
                command: command.into(),
                output: output.into(),
                artifact: None,
                process: Process {
                    exit_code: Some(0),
                    signal: None,
                    timed_out: false,
                },
            },
            ack,
        ),
        rx,
    )
}

#[test]
fn a_sent_shell_idle_is_written_then_acked_and_starts_no_turn() {
    let (mut looped, _log, mut watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    let (delivery, rx) = shell_delivery("echo hi", "hi\n");
    looped.admit_idle(delivery, &mut input).unwrap();
    assert!(input.pieces.is_empty(), "a sent shell starts no turn idle");
    assert!(input.prompts.is_empty(), "a sent shell answers at its take");
    assert!(
        matches!(answered(&rx), Ok(None)),
        "a sent shell is accepted with no answer"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("shell_command arrives in time")
        .expect("the log outlives the drain")
        .expect("the log ended before shell_command");
    assert_eq!(line.kind(), EventKind::ShellCommand);
    assert_eq!(line.payload["command"], "echo hi");
    assert_eq!(line.payload["output"], "hi\n");
    assert_eq!(line.payload["process"]["exit_code"], 0);
    assert!(
        line.turn_id.is_none(),
        "a sent shell_command carries no turn"
    );
    assert!(
        line.action_id.is_none(),
        "a sent shell_command carries no action"
    );
    assert_eq!(
        saved_kinds(&home),
        [EventKind::SessionStarted, EventKind::ShellCommand]
    );
    assert!(
        looped.conversation.is_empty(),
        "the take renders nothing into the conversation"
    );
}

#[test]
fn a_sent_shell_mid_turn_is_written_with_no_turn_and_queues_nothing() {
    let (mut looped, _log, mut watched, home) = started();
    let turn = TurnId("t_test".into());
    let (delivery, rx) = shell_delivery("echo hi", "hi\n");
    looped.admit_running(delivery, &turn).unwrap();
    assert!(
        looped.queued.is_empty(),
        "a sent shell queues nothing mid-turn"
    );
    assert!(
        matches!(answered(&rx), Ok(None)),
        "a sent shell mid-turn is accepted"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("shell_command arrives in time")
        .expect("the log outlives the drain")
        .expect("the log ended before shell_command");
    assert_eq!(line.kind(), EventKind::ShellCommand);
    assert_eq!(line.payload["command"], "echo hi");
    assert!(
        line.turn_id.is_none(),
        "a sent shell_command carries no turn"
    );
    assert!(
        looped.conversation.is_empty(),
        "a mid-turn take never enters that turn's conversation"
    );
    assert_eq!(
        saved_kinds(&home),
        [EventKind::SessionStarted, EventKind::ShellCommand]
    );
}

#[test]
fn three_sent_shells_are_written_in_inbox_order() {
    let (mut looped, _log, _watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    for command in ["a", "b", "c"] {
        let (delivery, rx) = shell_delivery(command, "out\n");
        looped.admit_idle(delivery, &mut input).unwrap();
        assert!(
            matches!(answered(&rx), Ok(None)),
            "each sent shell is accepted"
        );
    }
    let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap_or_default();
    let commands: Vec<String> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::ShellCommand)
        .map(|line| line.payload["command"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(commands, ["a", "b", "c"]);
}

fn started_delivery(
    id: &str,
    command: &str,
    state: Handshake,
) -> (
    Delivery,
    Arc<Mutex<Handshake>>,
    mpsc::Receiver<contract::inbox::Answer>,
) {
    let (tx, rx) = mpsc::channel();
    let ack = Ack(Box::new(move |answer| {
        let _sent = tx.send(answer);
    }));
    let handshake = Arc::new(Mutex::new(state));
    (
        Delivery::ShellStarted(
            ShellCommandStarted {
                command_id: contract::CommandId(id.into()),
                command: command.into(),
            },
            Arc::clone(&handshake),
            ack,
        ),
        handshake,
        rx,
    )
}

#[test]
fn a_sent_shell_start_idle_is_written_fsynced_then_acked_and_starts_no_turn() {
    let (mut looped, log, mut watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    let (delivery, handshake, rx) = started_delivery("c_bang", "sleep 5", Handshake::Pending);
    let before = log.fsyncs();
    looped.admit_idle(delivery, &mut input).unwrap();
    assert_eq!(
        log.fsyncs() - before,
        1,
        "the start is fsynced before its command starts"
    );
    assert!(input.pieces.is_empty(), "a start starts no turn idle");
    assert!(input.prompts.is_empty(), "a start answers at its take");
    assert!(
        matches!(answered(&rx), Ok(None)),
        "a start is accepted with no answer"
    );
    assert_eq!(*handshake.lock().unwrap(), Handshake::Written);
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("shell_command_started arrives in time")
        .expect("the log outlives the drain")
        .expect("the log ended before shell_command_started");
    assert_eq!(line.kind(), EventKind::ShellCommandStarted);
    assert!(line.seq.is_some(), "the start is durable and numbered");
    assert_eq!(line.payload["command_id"], "c_bang");
    assert_eq!(line.payload["command"], "sleep 5");
    assert!(line.turn_id.is_none(), "a start carries no turn");
    assert!(line.action_id.is_none(), "a start carries no action");
    assert_eq!(
        saved_kinds(&home),
        [EventKind::SessionStarted, EventKind::ShellCommandStarted]
    );
    assert!(
        looped.conversation.is_empty(),
        "the take renders nothing into the conversation"
    );
}

#[test]
fn a_sent_shell_start_before_its_end_is_written_before_it_mid_turn() {
    let (mut looped, _log, _watched, home) = started();
    let turn = TurnId("t_test".into());
    let (started_at, _handshake, started_rx) =
        started_delivery("c_bang", "sleep 5", Handshake::Pending);
    let (mut ended_at, ended_rx) = shell_delivery("sleep 5", "");
    if let Delivery::Shell(line, _) = &mut ended_at {
        line.command_id = Some(contract::CommandId("c_bang".into()));
    }
    looped.admit_running(started_at, &turn).unwrap();
    looped.admit_running(ended_at, &turn).unwrap();
    assert!(matches!(answered(&started_rx), Ok(None)));
    assert!(matches!(answered(&ended_rx), Ok(None)));
    // Order: the start comes before its end (`docs/events.md`,
    // "`shell_command_started`": before its `shell_command`; `docs/events.md`,
    // "`shell_command`": its `shell_command_started` comes before it).
    assert_eq!(
        saved_kinds(&home),
        [
            EventKind::SessionStarted,
            EventKind::ShellCommandStarted,
            EventKind::ShellCommand
        ]
    );
}

#[test]
fn a_sent_shell_start_the_worker_abandoned_writes_nothing_and_answers_cancelled() {
    let (mut looped, log, _watched, home) = started();
    let mut input = TurnInput::of(Vec::new());
    let (delivery, handshake, rx) = started_delivery("c_bang", "sleep 5", Handshake::Abandoned);
    let before = log.fsyncs();
    looped.admit_idle(delivery, &mut input).unwrap();
    match answered(&rx) {
        Err(rejection) => assert_eq!(rejection.code, ErrorCode::Cancelled),
        Ok(_) => panic!("an abandoned start is refused"),
    }
    assert_eq!(*handshake.lock().unwrap(), Handshake::Abandoned);
    assert_eq!(log.fsyncs(), before, "nothing was written");
    assert_eq!(saved_kinds(&home), [EventKind::SessionStarted]);
}

/// A `!` whose command could not start ends with its error as the output
/// and neither an exit code nor a signal: one `shell_command` line that
/// joins the next turn's input and reaches the model.
fn a_spawn_failure_end_joins_the_next_turn(message: &str) {
    let (looped, _log, _watched, home, inbox, provider) =
        world(None, vec![fakes::Scripted::text("Done.")]);
    let output = format!("invalid_arguments: {message}");
    let (started_at, _handshake, started_rx) =
        started_delivery("c_bang", "no-such", Handshake::Pending);
    let (mut ended_at, ended_rx) = shell_delivery("no-such", &output);
    if let Delivery::Shell(line, _) = &mut ended_at {
        line.command_id = Some(contract::CommandId("c_bang".into()));
        line.process = Process {
            exit_code: None,
            signal: None,
            timed_out: false,
        };
    }
    inbox.send(started_at).unwrap();
    inbox.send(ended_at).unwrap();
    inbox
        .send(Delivery::Prompt(
            contract::inbox::Message {
                content: vec![contract::shapes::ContentPart::Text { text: "go".into() }],
                sender: contract::shapes::Sender {
                    origin: contract::shapes::Origin::Driver,
                    command_id: None,
                },
            },
            ignore(),
        ))
        .unwrap();
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        let mut looped = looped;
        let outcome = looped.turn();
        let _sent = done.send((looped, outcome));
    });
    let (looped, outcome) = Deadline::after(DEADLINE)
        .recv(&finished)
        .expect("the turn ended");
    outcome.unwrap();
    drop(looped);
    assert!(matches!(answered(&started_rx), Ok(None)));
    assert!(matches!(answered(&ended_rx), Ok(None)));
    let lines = log::read(&home.path().join("s_05c85dd431fb8428")).unwrap();
    let ends: Vec<_> = lines
        .iter()
        .filter(|line| {
            line.kind() == EventKind::ShellCommand && line.payload["command_id"] == "c_bang"
        })
        .collect();
    assert_eq!(ends.len(), 1, "exactly one end line: {ends:?}");
    assert_eq!(ends[0].payload["output"], output.as_str());
    let process = ends[0].payload["process"].as_object().unwrap();
    assert!(
        !process.contains_key("exit_code"),
        "no exit code: {process:?}"
    );
    assert!(!process.contains_key("signal"), "no signal: {process:?}");
    let started: contract::events::TurnStarted = serde_json::from_value(serde_json::Value::Object(
        lines
            .iter()
            .find(|line| line.kind() == EventKind::TurnStarted)
            .unwrap()
            .payload
            .clone(),
    ))
    .unwrap();
    let seq = ends[0].seq.unwrap();
    let joined: Vec<_> = started
        .input
        .iter()
        .filter(|item| matches!(item, contract::events::InputItem::ShellCommand { .. }))
        .collect();
    assert_eq!(joined.len(), 1, "the end joins the turn once: {started:?}");
    assert!(
        matches!(joined[0], contract::events::InputItem::ShellCommand { seq: held } if *held == seq),
        "the end joins by its seq: {joined:?}"
    );
    assert_eq!(
        started.input.len(),
        2,
        "the start joins nothing: {started:?}"
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .conversation
            .iter()
            .any(|input| format!("{input:?}").contains(&output)),
        "the model reads the failure: {:?}",
        requests[0].conversation
    );
}

#[test]
fn a_spawn_failure_end_joins_the_next_turn_for_a_local_start() {
    a_spawn_failure_end_joins_the_next_turn("No such file or directory (os error 2)");
}

#[test]
fn a_spawn_failure_end_joins_the_next_turn_for_a_refused_host_start() {
    a_spawn_failure_end_joins_the_next_turn("the host refused to start the command");
}

#[test]
fn a_sent_shell_while_an_approval_waits_is_written_and_the_wait_goes_on() {
    let (mut looped, _log, mut watched, home) = started();
    let pending = RequestId("r_approval".into());
    let turn = TurnId("t_test".into());
    let (delivery, rx) = shell_delivery("echo hi", "hi\n");
    let waited = looped
        .take_while_waiting(&pending, delivery, &turn)
        .unwrap();
    assert!(matches!(waited, Waited::Again));
    assert!(
        matches!(answered(&rx), Ok(None)),
        "a sent shell during an approval wait is accepted"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("shell_command arrives in time")
        .expect("the log outlives the wait")
        .expect("the log ended before shell_command");
    assert_eq!(line.kind(), EventKind::ShellCommand);
    assert_eq!(line.payload["command"], "echo hi");
    assert_eq!(
        saved_kinds(&home),
        [EventKind::SessionStarted, EventKind::ShellCommand]
    );
}

#[test]
fn a_sent_shell_queued_at_settle_is_written_and_accepted() {
    let (mut looped, _log, mut watched, home) = started();
    looped.cancel.shutdown(143);
    let (delivery, rx) = shell_delivery("echo hi", "hi\n");
    looped.deferred.push_back(delivery);
    looped.settled(Ok(())).unwrap();
    assert!(
        matches!(answered(&rx), Ok(None)),
        "a sent shell at settle is accepted"
    );
    let line = watched
        .recv_timeout(DEADLINE)
        .expect("shell_command arrives in time")
        .expect("the log outlives the settle")
        .expect("the log ended before shell_command");
    assert_eq!(line.kind(), EventKind::ShellCommand);
    assert_eq!(line.payload["command"], "echo hi");
    assert_eq!(
        saved_kinds(&home),
        [EventKind::SessionStarted, EventKind::ShellCommand]
    );
}

#[test]
fn a_sent_shell_after_rewound_is_refused_and_writes_nothing() {
    let (mut looped, _log, _watched, home) = started();
    looped.rewound = true;
    let mut input = TurnInput::of(Vec::new());
    let (delivery, rx) = shell_delivery("echo hi", "hi\n");
    looped.admit_idle(delivery, &mut input).unwrap();
    match answered(&rx) {
        Err(rejection) => {
            assert_eq!(rejection.code, ErrorCode::Closing);
            assert_eq!(rejection.message, REWOUND_CLOSING);
        }
        Ok(_) => panic!("a sent shell after rewound is refused"),
    }
    assert_eq!(saved_kinds(&home), [EventKind::SessionStarted]);
}

/// A reader-admitted steer the drain reconciles: the hook, its verdict and
/// the shared row, without touching `inbox_tests`' other pins.
use std::collections::VecDeque as SteerAnswers;
use std::sync::Mutex as SteerSeen;

use contract::CommandId as SteerId;
use contract::hook::{
    AfterToolAnswer as SteerAfterToolAnswer, AfterToolCall as SteerAfterToolCall,
    AfterToolOutcome as SteerAfterToolOutcome, BeforeMessage as SteerBeforeMessage,
    BeforeMessageAnswer as SteerBeforeMessageAnswer,
    BeforeMessageOutcome as SteerBeforeMessageOutcome, BeforeToolAnswer as SteerBeforeToolAnswer,
    BeforeToolCall as SteerBeforeToolCall, CheckAnswer as SteerCheckAnswer,
    CheckOutcome as SteerCheckOutcome, ContextAnswer as SteerContextAnswer,
    ContextOutcome as SteerContextOutcome, Hooks as SteerHooks, Replaced as SteerReplaced,
};
use contract::inbox::Message as SteerMessage;
use contract::shapes::{ContentPart as SteerContent, Origin as SteerOrigin, Sender as SteerSender};
use contract::steering::Queue as SteerQueue;

/// A one-shot pause inside the hook: the hook fires `entered` and blocks
/// on `release`, so the test drops the entry mid-pass. The release sender
/// drops when the test ends, which releases a still-blocked hook instead
/// of hanging it.
struct HookGate {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

struct FakeSteerHooks {
    seen: SteerSeen<Vec<String>>,
    answers: SteerSeen<SteerAnswers<SteerBeforeMessageAnswer>>,
    gate: SteerSeen<Option<HookGate>>,
}

impl FakeSteerHooks {
    fn answer(&self, answer: SteerBeforeMessageAnswer) {
        self.answers.lock().unwrap().push_back(answer);
    }

    fn arm(&self, gate: HookGate) {
        *self.gate.lock().unwrap() = Some(gate);
    }

    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

fn steer_passed() -> SteerBeforeMessageAnswer {
    SteerBeforeMessageAnswer {
        outcome: SteerBeforeMessageOutcome::Passed {
            replaced: None,
            context: Vec::new(),
        },
        notices: Vec::new(),
    }
}

fn steer_replaced(text: &str, by: &str) -> SteerBeforeMessageAnswer {
    SteerBeforeMessageAnswer {
        outcome: SteerBeforeMessageOutcome::Passed {
            replaced: Some(SteerReplaced {
                content: vec![SteerContent::Text {
                    text: text.to_owned(),
                }],
                changed_by: vec![by.to_owned()],
            }),
            context: Vec::new(),
        },
        notices: Vec::new(),
    }
}

fn steer_refused(by: &str, reason: &str) -> SteerBeforeMessageAnswer {
    SteerBeforeMessageAnswer {
        outcome: SteerBeforeMessageOutcome::Refused(contract::hook::Refusal {
            extension: by.to_owned(),
            reason: reason.to_owned(),
        }),
        notices: Vec::new(),
    }
}

fn steer_failed(by: &str, message: &str) -> SteerBeforeMessageAnswer {
    SteerBeforeMessageAnswer {
        outcome: SteerBeforeMessageOutcome::Failed(contract::hook::HookFailure {
            extension: by.to_owned(),
            message: message.to_owned(),
        }),
        notices: Vec::new(),
    }
}

impl SteerHooks for FakeSteerHooks {
    fn after_tool(&self, _call: &SteerAfterToolCall<'_>) -> SteerAfterToolAnswer {
        SteerAfterToolAnswer {
            outcome: SteerAfterToolOutcome::Unchanged,
            changed_by: Vec::new(),
            notices: Vec::new(),
        }
    }

    fn before_tool(&self, _call: &SteerBeforeToolCall<'_>) -> SteerBeforeToolAnswer {
        SteerBeforeToolAnswer {
            outcome: contract::hook::BeforeToolOutcome::Unchanged,
            notices: Vec::new(),
        }
    }

    fn check_tool(&self, _call: &SteerBeforeToolCall<'_>) -> SteerCheckAnswer {
        SteerCheckAnswer {
            outcome: SteerCheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn before_message(&self, message: &SteerBeforeMessage<'_>) -> SteerBeforeMessageAnswer {
        if let Some(gate) = self.gate.lock().unwrap().take() {
            let _sent = gate.entered.send(());
            let _released = gate.release.recv();
        }
        self.seen
            .lock()
            .unwrap()
            .push(crate::conversation::text(message.content));
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(steer_passed)
    }

    fn session_start(&self, _start: &contract::hook::SessionStart<'_>) -> SteerContextAnswer {
        SteerContextAnswer {
            outcome: SteerContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn turn_start(&self, _turn: &contract::hook::TurnStart<'_>) -> SteerContextAnswer {
        SteerContextAnswer {
            outcome: SteerContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }

    fn before_model_call(&self, _call: &contract::hook::BeforeModelCall<'_>) -> SteerCheckAnswer {
        SteerCheckAnswer {
            outcome: SteerCheckOutcome::Passed,
            notices: Vec::new(),
        }
    }

    fn turn_end(&self, _end: &contract::hook::TurnEnd<'_>) -> SteerContextAnswer {
        SteerContextAnswer {
            outcome: SteerContextOutcome::Added(Vec::new()),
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

fn steer_text(text: &str) -> Vec<SteerContent> {
    vec![SteerContent::Text { text: text.into() }]
}

fn steer_sender(id: &str) -> SteerSender {
    SteerSender {
        origin: SteerOrigin::Driver,
        command_id: Some(SteerId(id.into())),
    }
}

fn steer_message(text: &str, id: &str) -> SteerMessage {
    SteerMessage {
        content: steer_text(text),
        sender: steer_sender(id),
    }
}

fn steer_ignore() -> Ack {
    Ack(Box::new(|_| {}))
}

fn started_with_steering(queue: Arc<SteerQueue>) -> (Loop, Arc<Log>, log::Watcher, fakes::TempDir) {
    let (looped, log, watched, home) = started();
    (looped.steering(queue), log, watched, home)
}

/// The reader's at-once admit: the row appears, answered before the drain.
fn steer_pushed(queue: &SteerQueue, log: &Arc<Log>, id: &str, text: &str) {
    queue
        .push(
            SteerId(id.into()),
            steer_text(text),
            steer_sender(id),
            &**log,
        )
        .unwrap();
}

/// Every `steering_queue` row's message texts, in arrival order: one
/// deadline for the whole drain, never one per row (`docs/testing.md`,
/// "Waits and timeouts").
fn steer_rows(watched: &mut log::Watcher, count: usize) -> Vec<Vec<String>> {
    let wait = Deadline::after(DEADLINE);
    let mut rows = Vec::new();
    while rows.len() < count {
        let line = watched
            .recv_timeout(wait.left())
            .expect("a line arrives in time")
            .expect("the log outlives the drain")
            .expect("the log ended before the row");
        if line.kind() == EventKind::SteeringQueue {
            rows.push(
                line.payload["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|message| message["content"][0]["text"].as_str().unwrap().to_owned())
                    .collect(),
            );
        }
    }
    rows
}

#[test]
fn a_reader_admitted_steer_reconciles_through_the_hook_pass_and_queues_once() {
    let queue = Arc::new(SteerQueue::new());
    let (mut looped, log, mut watched, home) = started_with_steering(Arc::clone(&queue));
    let turn = TurnId("t_test".into());
    steer_pushed(&queue, &log, "c_1", "hello");
    assert_eq!(steer_rows(&mut watched, 1), [vec!["hello".to_owned()]]);
    looped
        .admit_running(
            Delivery::Steer(steer_message("hello", "c_1"), steer_ignore()),
            &turn,
        )
        .unwrap();
    assert_eq!(looped.queued.len(), 1, "one holder");
    looped.apply_steering(&turn).unwrap();
    assert_eq!(steer_rows(&mut watched, 1), [Vec::<String>::new()]);
    assert!(
        saved_kinds(&home).contains(&EventKind::SteeringApplied),
        "the staged steer applies"
    );
}

#[test]
fn apply_claims_clears_and_emits_the_queue_before_logging_the_snapshot() {
    let queue = Arc::new(SteerQueue::new());
    let (mut looped, log, mut watched, _home) = started_with_steering(Arc::clone(&queue));
    let turn = TurnId("t_test".into());
    steer_pushed(&queue, &log, "c_1", "hello");
    looped
        .admit_running(
            Delivery::Steer(steer_message("hello", "c_1"), steer_ignore()),
            &turn,
        )
        .unwrap();
    assert_eq!(steer_rows(&mut watched, 1), [vec!["hello".to_owned()]]);
    looped.apply_steering(&turn).unwrap();
    // The claim is one section: the staged entries leave the queue and
    // the queue emits as the section left it before anything logs, so a
    // drop racing the apply wins by presence instead of logging a steer
    // it already acknowledged. One wait, one deadline
    // (`docs/testing.md`, "Waits and timeouts").
    let wait = Deadline::after(DEADLINE);
    let mut kinds: Vec<EventKind> = Vec::new();
    while !kinds.contains(&EventKind::SteeringApplied) {
        let line = watched
            .recv_timeout(wait.left())
            .expect("a line arrives in time")
            .expect("the log outlives the drain")
            .expect("the log ended before the apply");
        if line.kind() == EventKind::SteeringQueue || line.kind() == EventKind::SteeringApplied {
            kinds.push(line.kind());
        }
    }
    assert_eq!(
        kinds,
        vec![EventKind::SteeringQueue, EventKind::SteeringApplied],
        "the queue clears and emits before the snapshot logs"
    );
}

#[test]
fn a_refused_reader_admitted_steer_removes_the_row_writes_the_notice_and_applies_nothing() {
    let queue = Arc::new(SteerQueue::new());
    let hooks = Arc::new(FakeSteerHooks {
        seen: SteerSeen::new(Vec::new()),
        answers: SteerSeen::new(SteerAnswers::new()),
        gate: SteerSeen::new(None),
    });
    hooks.answer(steer_refused("fiber.test/hooks", "nope"));
    let (mut looped, log, mut watched, home) = started_with_steering(Arc::clone(&queue));
    looped = looped.hooks(hooks.clone());
    let turn = TurnId("t_test".into());
    steer_pushed(&queue, &log, "c_1", "hello");
    looped
        .admit_running(
            Delivery::Steer(steer_message("hello", "c_1"), steer_ignore()),
            &turn,
        )
        .unwrap();
    assert_eq!(hooks.count(), 1, "the drain hooks once");
    assert!(looped.queued.is_empty(), "nothing queues");
    assert_eq!(
        steer_rows(&mut watched, 2),
        [vec!["hello".to_owned()], Vec::<String>::new()]
    );
    looped.apply_steering(&turn).unwrap();
    let kinds = saved_kinds(&home);
    assert!(!kinds.contains(&EventKind::SteeringApplied));
    // The notice is ephemeral: it arrives on the watcher, not the file.
    // Its own wait follows the apply, so its own deadline covers the
    // whole scan (`docs/testing.md`, "Waits and timeouts").
    let wait = Deadline::after(DEADLINE);
    let notice = loop {
        let line = watched
            .recv_timeout(wait.left())
            .expect("a line arrives in time")
            .expect("the log outlives the drain")
            .expect("the log ended before the notice");
        if line.kind() == EventKind::Notice {
            break line;
        }
    };
    assert_eq!(notice.payload["code"], "message_refused");
    assert!(
        notice.payload["message"]
            .as_str()
            .unwrap()
            .contains("fiber.test/hooks"),
        "the notice names the extension"
    );
    assert!(
        notice.payload["message"].as_str().unwrap().contains("nope"),
        "the notice names the reason"
    );
}

#[test]
fn a_replaced_reader_admitted_steer_updates_the_row_and_applies_the_replacement() {
    let queue = Arc::new(SteerQueue::new());
    let hooks = Arc::new(FakeSteerHooks {
        seen: SteerSeen::new(Vec::new()),
        answers: SteerSeen::new(SteerAnswers::new()),
        gate: SteerSeen::new(None),
    });
    hooks.answer(steer_replaced("hooked", "fiber.test/hooks"));
    let (mut looped, log, mut watched, home) = started_with_steering(Arc::clone(&queue));
    looped = looped.hooks(hooks);
    let turn = TurnId("t_test".into());
    steer_pushed(&queue, &log, "c_1", "raw");
    looped
        .admit_running(
            Delivery::Steer(steer_message("raw", "c_1"), steer_ignore()),
            &turn,
        )
        .unwrap();
    assert_eq!(
        steer_rows(&mut watched, 2),
        [vec!["raw".to_owned()], vec!["hooked".to_owned()]]
    );
    looped.apply_steering(&turn).unwrap();
    assert_eq!(steer_rows(&mut watched, 1), [Vec::<String>::new()]);
    let applied: Vec<_> = log::read(&home.path().join("s_05c85dd431fb8428"))
        .unwrap_or_default()
        .into_iter()
        .filter(|line| line.kind() == EventKind::SteeringApplied)
        .collect();
    assert_eq!(applied.len(), 1, "one steering_applied");
    assert_eq!(applied[0].payload["content"][0]["text"], "hooked");
}

#[test]
fn a_steer_dropped_before_its_delivery_never_hooks_and_never_applies() {
    let queue = Arc::new(SteerQueue::new());
    let hooks = Arc::new(FakeSteerHooks {
        seen: SteerSeen::new(Vec::new()),
        answers: SteerSeen::new(SteerAnswers::new()),
        gate: SteerSeen::new(None),
    });
    let (mut looped, log, mut watched, home) = started_with_steering(Arc::clone(&queue));
    looped = looped.hooks(hooks.clone());
    let turn = TurnId("t_test".into());
    steer_pushed(&queue, &log, "c_1", "dropped");
    assert!(queue.remove(&SteerId("c_1".into()), &*log));
    assert_eq!(
        steer_rows(&mut watched, 2),
        [vec!["dropped".to_owned()], Vec::<String>::new()]
    );
    looped
        .admit_running(
            Delivery::Steer(steer_message("dropped", "c_1"), steer_ignore()),
            &turn,
        )
        .unwrap();
    assert_eq!(hooks.count(), 0, "a dropped steer never hooks");
    assert!(looped.queued.is_empty(), "nothing queues");
    looped.apply_steering(&turn).unwrap();
    assert!(!saved_kinds(&home).contains(&EventKind::SteeringApplied));
}

#[test]
fn a_steer_dropped_after_staging_skips_the_apply() {
    let queue = Arc::new(SteerQueue::new());
    let hooks = Arc::new(FakeSteerHooks {
        seen: SteerSeen::new(Vec::new()),
        answers: SteerSeen::new(SteerAnswers::new()),
        gate: SteerSeen::new(None),
    });
    let (mut looped, log, mut watched, home) = started_with_steering(Arc::clone(&queue));
    looped = looped.hooks(hooks.clone());
    let turn = TurnId("t_test".into());
    steer_pushed(&queue, &log, "c_1", "late");
    looped
        .admit_running(
            Delivery::Steer(steer_message("late", "c_1"), steer_ignore()),
            &turn,
        )
        .unwrap();
    assert_eq!(hooks.count(), 1, "the drain hooks once");
    assert_eq!(steer_rows(&mut watched, 1), [vec!["late".to_owned()]]);
    assert!(queue.remove(&SteerId("c_1".into()), &*log));
    looped.apply_steering(&turn).unwrap();
    assert_eq!(steer_rows(&mut watched, 1), [Vec::<String>::new()]);
    assert!(!saved_kinds(&home).contains(&EventKind::SteeringApplied));
}

#[test]
fn a_same_id_session_message_never_rescues_a_dropped_steer() {
    let queue = Arc::new(SteerQueue::new());
    let (mut looped, log, _watched, home) = started_with_steering(Arc::clone(&queue));
    let turn = TurnId("t_test".into());
    steer_pushed(&queue, &log, "c_1", "dropped");
    looped
        .admit_running(
            Delivery::Steer(steer_message("dropped", "c_1"), steer_ignore()),
            &turn,
        )
        .unwrap();
    // Another session's message reuses the same command id, which is not
    // globally unique: its staged entry must not rescue the dropped steer.
    looped
        .admit_message_running(
            super::session_message::for_test(
                "s_d9298a10d1b07358",
                None,
                None,
                "c_1",
                "session says hi",
            ),
            steer_ignore(),
            &turn,
        )
        .unwrap();
    assert_eq!(looped.queued.len(), 2, "steer and message holders");
    assert!(queue.remove(&SteerId("c_1".into()), &*log));
    looped.apply_steering(&turn).unwrap();
    let applied: Vec<_> = log::read(&home.path().join("s_05c85dd431fb8428"))
        .unwrap_or_default()
        .into_iter()
        .filter(|line| line.kind() == EventKind::SteeringApplied)
        .collect();
    assert_eq!(applied.len(), 1, "only the session message applies");
    let text = applied[0].payload["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        text.contains("session says hi"),
        "the survivor is the session message, got {text:?}"
    );
    assert!(
        !text.contains("dropped"),
        "the dropped steer never logs, got {text:?}"
    );
}

/// Whether the started turn carries the steer `id` names.
fn turn_holds(input: &Option<TurnInput>, id: &str) -> bool {
    input.as_ref().is_some_and(|input| {
        input.pieces.iter().any(|piece| match piece {
            crate::jobs::Queued::Steer(message, _) => {
                message.sender.command_id.as_ref() == Some(&SteerId(id.into()))
            }
            crate::jobs::Queued::Job(..)
            | crate::jobs::Queued::Notice(..)
            | crate::jobs::Queued::Line(_)
            | crate::jobs::Queued::Compaction(..)
            | crate::jobs::Queued::Pending(..) => false,
        })
    })
}

#[test]
fn a_drop_before_the_claim_never_starts_the_next_turn() {
    let queue = Arc::new(SteerQueue::new());
    let (mut looped, log, _watched, _home) = started_with_steering(Arc::clone(&queue));
    // A staged steer kept across the turn ending: its holder waits in
    // `queued` for the next turn's start.
    steer_pushed(&queue, &log, "c_1", "kept");
    let turn = TurnId("t_test".into());
    looped
        .admit_running(
            Delivery::Steer(steer_message("kept", "c_1"), steer_ignore()),
            &turn,
        )
        .unwrap();
    assert_eq!(looped.queued.len(), 1, "one holder waits");
    // The first acquisition pauses the next turn's start inside its
    // section. The re-arm lands while it is still blocked there, so the
    // second pause catches its very next acquisition: with the old
    // check-then-claim order that is the claim itself, after the check
    // already passed; with the ruled claim-then-filter order the claim
    // already resolved and the pause is the turn's forget.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (free_tx, free_rx) = mpsc::channel();
    queue.hold_entry_for_test(contract::steering::EntryGate {
        entered: entered_tx,
        release: free_rx,
    });
    let (removed, started) = std::thread::scope(|scope| {
        let waiter = scope.spawn(|| looped.wait_for_turn());
        Deadline::after(DEADLINE)
            .recv(&entered_rx)
            .expect("the start reaches its first acquisition");
        let (entered2_tx, entered2_rx) = mpsc::channel();
        let (free2_tx, free2_rx) = mpsc::channel();
        queue.hold_entry_for_test(contract::steering::EntryGate {
            entered: entered2_tx,
            release: free2_rx,
        });
        let _sent = free_tx.send(());
        Deadline::after(DEADLINE)
            .recv(&entered2_rx)
            .expect("the start reaches its next acquisition");
        // The reader drops before the step boundary and is acknowledged.
        let removed = queue.remove(&SteerId("c_1".into()), &*log);
        let _sent = free2_tx.send(());
        let started = waiter.join().expect("the start ends");
        (removed, started)
    });
    let started = started.expect("the start ends cleanly");
    if removed {
        assert!(
            !turn_holds(&started, "c_1"),
            "a drop the reader acknowledged never starts the next turn"
        );
    } else {
        assert!(
            turn_holds(&started, "c_1"),
            "a drop that lost to the claim leaves the claimed steer"
        );
    }
}

/// A refusal or blocking failure racing a reader-side drop: the hook
/// pauses mid-pass, the reader drops the entry, and the hook's outcome
/// then arrives for an id no longer present. Drop-wins: no holder queues
/// and no notice is published.
fn raced_hook_outcome(answer: SteerBeforeMessageAnswer) {
    let queue = Arc::new(SteerQueue::new());
    let hooks = Arc::new(FakeSteerHooks {
        seen: SteerSeen::new(Vec::new()),
        answers: SteerSeen::new(SteerAnswers::new()),
        gate: SteerSeen::new(None),
    });
    hooks.answer(answer);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (free_tx, free_rx) = mpsc::channel();
    hooks.arm(HookGate {
        entered: entered_tx,
        release: free_rx,
    });
    let (mut looped, log, mut watched, _home) = started_with_steering(Arc::clone(&queue));
    looped = looped.hooks(hooks.clone());
    let turn = TurnId("t_test".into());
    steer_pushed(&queue, &log, "c_1", "raced");
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            looped.admit_running(
                Delivery::Steer(steer_message("raced", "c_1"), steer_ignore()),
                &turn,
            )
        });
        Deadline::after(DEADLINE)
            .recv(&entered_rx)
            .expect("the hook runs mid-pass");
        // The reader drops while the hook is paused and is acknowledged.
        assert!(
            queue.remove(&SteerId("c_1".into()), &*log),
            "the racing drop wins"
        );
        let _sent = free_tx.send(());
        let outcome = waiter.join().expect("the drain thread ends");
        outcome.expect("the drain ends cleanly");
    });
    assert_eq!(hooks.count(), 1, "the hook ran once");
    assert!(looped.queued.is_empty(), "nothing queues");
    // The removal already emitted the empty queue; the losing outcome
    // emits nothing more.
    assert_eq!(
        steer_rows(&mut watched, 2),
        [vec!["raced".to_owned()], Vec::<String>::new()]
    );
    // Any notice would already sit in the watcher: its write is
    // synchronous with the drain above, so one immediate receive decides.
    assert!(
        matches!(watched.try_recv(), Ok(None)),
        "a stale hook outcome publishes no notice"
    );
}

#[test]
fn a_refusal_racing_a_reader_drop_publishes_no_notice() {
    raced_hook_outcome(steer_refused("fiber.test/hooks", "nope"));
}

#[test]
fn a_hook_failure_racing_a_reader_drop_publishes_no_notice() {
    raced_hook_outcome(steer_failed("fiber.test/hooks", "boom"));
}

#[test]
fn running_admission_rejects_a_reconnect_until_the_turn_ends() {
    let (mut looped, _log, _watched, home) = started();
    let watchdog = fakes::Watchdog::matching(&home.path().display().to_string());
    let (tx, rx) = mpsc::channel();
    looped
        .admit_running(
            Delivery::McpReconnect(
                contract::commands::McpServerArgs {
                    server: "db".into(),
                },
                Ack(Box::new(move |answer| {
                    tx.send(answer).unwrap();
                })),
            ),
            &TurnId("t_1".into()),
        )
        .unwrap();
    let Err(rejection) = answered(&rx) else {
        panic!("a running turn rejects the reconnect");
    };
    assert_eq!(rejection.code, ErrorCode::Busy);
    assert_eq!(
        rejection.message,
        "A turn is running; reconnect once it ends."
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}
