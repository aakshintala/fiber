//! Binary-level tests of `fiber ask --resume` (`docs/testing.md`, "Levels"):
//! the built `fiber` runs in its own process group with its own
//! `FIBER_HOME`, holding an ordinary provider whose base URL is the fake
//! server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    reason = "test helpers; a failure is the test's; a live test prints its outcome"
)]

use crate::support;

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;

use contract::events::{
    Event, SessionStarted, ToolCallRequested, ToolCallStarted, TurnStarted, Variables,
    VariablesSource,
};
use contract::shapes::{ContentPart, DeclaredEffects, Origin, Sender};
use contract::{ActionId, CommandId, SessionId, TurnId};
use fakes::{ProviderServer, Request, Response};
use serde_json::{Value, json};
use support::{
    Deadline, KillGroup, KindName, Setup, first_line, function_call,
    hello_inline_completed as hello, is_status, spawn_watched, stream, text_reply,
};

const FRESH_SESSION_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
];
const RESUMED_PROCESS_START: &[&str] = &["fiber_started", "extensions_loaded", "preamble_built"];
const RESUMED_MODEL_SWITCH_START: &[&str] = &[
    "fiber_started",
    "extensions_loaded",
    "model_changed",
    "preamble_built",
];
const OPENING_MESSAGE: &[&str] = &["opening_message"];
const TEXT_TURN: &[&str] = &[
    "turn_started",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const QUIET_TURN: &[&str] = &[
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const PROCESS_EXIT: &[&str] = &["fiber_exited"];
const FIRST_SESSION_TEXT_TURN: &[&[&str]] = &[FRESH_SESSION_START, TEXT_TURN, PROCESS_EXIT];
const RESUMED_TEXT_TURN: &[&[&str]] = &[RESUMED_PROCESS_START, TEXT_TURN, PROCESS_EXIT];
const RESUMED_OPENING_TEXT_TURN: &[&[&str]] = &[
    RESUMED_PROCESS_START,
    OPENING_MESSAGE,
    TEXT_TURN,
    PROCESS_EXIT,
];
const RESUMED_SWITCHED_OPENING_TEXT_TURN: &[&[&str]] = &[
    RESUMED_MODEL_SWITCH_START,
    OPENING_MESSAGE,
    TEXT_TURN,
    PROCESS_EXIT,
];
const RESUMED_SWITCHED_TEXT_TURN: &[&[&str]] =
    &[RESUMED_MODEL_SWITCH_START, TEXT_TURN, PROCESS_EXIT];
const HAND_BUILT_OLD_TOOL_HISTORY: &[&str] = &[
    "session_started",
    "turn_started",
    "tool_call_requested",
    "tool_call_started",
    "tool_call_requested",
];
const HAND_BUILT_RESUME_LOG: &[&[&str]] = &[
    HAND_BUILT_OLD_TOOL_HISTORY,
    RESUMED_PROCESS_START,
    OPENING_MESSAGE,
    QUIET_TURN,
    PROCESS_EXIT,
];
const MODEL_SWITCHED_LIVE_SESSION_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "model_changed",
    "preamble_built",
    "opening_message",
];
const MODEL_SWITCHED_LIVE_SESSION_TURN: &[&[&str]] =
    &[MODEL_SWITCHED_LIVE_SESSION_START, QUIET_TURN];
const RESUMED_APPROVAL_RESULT: &[&str] = &[
    "opening_message",
    "permission_requested",
    "permission_resolved",
    "tool_call_completed",
    "step_started",
];
const RESUMED_APPROVAL_REPLY: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const RESUMED_NEXT_PROMPT_TURN: &[&str] = &[
    "turn_started",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const RESUMED_SUSPENDED_APPROVAL_AND_NEXT_TURN: &[&[&str]] = &[
    RESUMED_PROCESS_START,
    RESUMED_APPROVAL_RESULT,
    RESUMED_APPROVAL_REPLY,
    RESUMED_NEXT_PROMPT_TURN,
    PROCESS_EXIT,
];
const SESSION_FIRST_DOC: &str =
    r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#;
const PROCESS_START_DOC: &str = r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#;
const PROCESS_END_DOC: &str =
    r#"`docs/events.md`, "`fiber_exited`": Durable. The last line a process writes for a session."#;

#[track_caller]
fn assert_session_order(lines: &[Value]) {
    let position = |kind: &str| lines.iter().position(|line| line["kind"] == kind);
    let session_started = position("session_started");
    if let Some(session_started) = session_started {
        assert_eq!(
            session_started, 0,
            "`session_started` must be first (`docs/events.md`, `Session and turn`)",
        );
    }
    if let Some(fiber_exited) = position("fiber_exited") {
        assert_eq!(
            fiber_exited,
            lines.len() - 1,
            "`fiber_exited` must be last (`docs/events.md`, `Process boundary`)",
        );
    }
    if let Some(preamble_built) = position("preamble_built") {
        for (kind, start) in [
            ("session_started", session_started),
            ("fiber_started", position("fiber_started")),
        ] {
            if let Some(start) = start {
                assert!(
                    start < preamble_built,
                    "`{kind}` precedes `preamble_built` (`docs/events.md`, `Preamble`)",
                );
            }
        }
    }
}

fn assert_flat_kinds(lines: &[Value], expected: &[impl KindName]) {
    let without_identity = support::workspace_identity::without_optional_workspace_identity(lines);
    support::assert_kinds_multiset(&without_identity, expected, &[], None, support::COUNT_DOC);
    assert_session_order(lines);
}

fn assert_expected_kinds(lines: &[Value], segments: &[&[&str]]) {
    assert_flat_kinds(lines, &segments.concat());
}

trait SetupExt: Sized {
    fn new_with_fa_root() -> Self;
    fn provider_models(&self, server: &ProviderServer, models: &[&str], default: &str);
    fn resume_sessions(&self) -> PathBuf;
    fn resume_run_in_workspace(&self, args: &[&str]) -> RawRun;
    fn resume_run_in_workspace_with_env(
        &self,
        args: &[&str],
        extra_env: &[(&str, &std::ffi::OsStr)],
    ) -> RawRun;
    fn resume_run_from_with_env(
        &self,
        args: &[&str],
        cwd: &Path,
        extra_env: &[(&str, &std::ffi::OsStr)],
    ) -> RawRun;
}

impl SetupExt for Setup {
    fn new_with_fa_root() -> Self {
        let deadline = Deadline::start();
        let root = fakes::TempDir::new("fa");
        fs::create_dir_all(root.path().join("h")).unwrap();
        fs::set_permissions(
            root.path().join("h"),
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        fs::create_dir_all(root.path().join("w")).unwrap();
        Self {
            deadline,
            root,
            hub_slots: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Installs a provider `fake` with `models` on `openai-responses` at the
    /// fake server, and makes `default` the configured model.
    fn provider_models(&self, server: &ProviderServer, models: &[&str], default: &str) {
        let url = format!("{}/v1", server.url());
        let ids: Vec<Value> = models
            .iter()
            .map(|m| {
                json!({"id": m, "protocol": "openai-responses", "base_url": url, "context_window": 100000})
            })
            .collect();
        install_providers(
            self,
            server,
            &[("fake", "FIBER_TEST_FAKE_KEY", ids)],
            default,
        );
    }

    /// The project's sessions directory.
    fn resume_sessions(&self) -> PathBuf {
        let workspace = fs::canonicalize(self.workspace()).unwrap();
        let key = log::project_key(&workspace);
        self.home().join("projects").join(key).join("sessions")
    }

    /// Runs `fiber` with `args` in its own process group, waiting under the
    /// test's [`Deadline`]. A watchdog beside it kills that group if this process
    /// dies first.
    #[track_caller]
    fn resume_run_in_workspace(&self, args: &[&str]) -> RawRun {
        self.resume_run_in_workspace_with_env(args, &[])
    }

    /// Runs `fiber` with additional environment entries for a process-level fake.
    #[track_caller]
    fn resume_run_in_workspace_with_env(
        &self,
        args: &[&str],
        extra_env: &[(&str, &std::ffi::OsStr)],
    ) -> RawRun {
        let workspace = self.workspace();
        self.resume_run_from_with_env(args, &workspace, extra_env)
    }

    #[track_caller]
    fn resume_run_from_with_env(
        &self,
        args: &[&str],
        cwd: &Path,
        extra_env: &[(&str, &std::ffi::OsStr)],
    ) -> RawRun {
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .envs(extra_env.iter().copied())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (child, watchdog) = spawn_watched(&mut command);
        let group = child.id();
        let guard = KillGroup(group);
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(child.wait_with_output()).unwrap());
        let output = match self.deadline.recv(&finished) {
            Ok(output) => output.unwrap(),
            Err(_) => support::expired(
                self.deadline,
                group,
                &finished,
                &format!("`fiber {}` to exit", args.join(" ")),
            ),
        };
        assert!(
            !fakes::group_alive(group),
            "`fiber` left a process in its group behind"
        );
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        RawRun::from(output)
    }
}

fn write(file: &Path, value: &Value) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, value.to_string()).unwrap();
}

/// One finished run that keeps stdout's raw lines: the resume tests compare
/// them against the session log. Shared behaviour (`kinds`, `session_id`)
/// comes from the inner run.
struct RawRun {
    run: support::Run,
    raw: Vec<String>,
}

impl std::ops::Deref for RawRun {
    type Target = support::Run;

    fn deref(&self) -> &Self::Target {
        &self.run
    }
}

impl From<Output> for RawRun {
    fn from(output: Output) -> Self {
        let stdout = String::from_utf8(output.stdout).unwrap();
        let raw: Vec<String> = stdout
            .lines()
            .filter(|l| !is_status(l))
            .map(str::to_owned)
            .collect();
        let lines = raw
            .iter()
            .map(|l| serde_json::from_str(l).unwrap_or(Value::Null))
            .collect();
        Self {
            run: support::Run {
                code: output.status.code(),
                lines,
                stderr: String::from_utf8(output.stderr).unwrap(),
            },
            raw,
        }
    }
}

impl RawRun {
    fn last(&self) -> &Value {
        self.lines.last().expect("stdout has a line")
    }

    /// Stdout's durable lines for its session, one per line with the newline.
    fn durable(&self) -> String {
        self.raw
            .iter()
            .zip(&self.lines)
            .filter(|(_, l)| {
                l.get("seq").is_some() && l["session_id"] == self.lines[0]["session_id"]
            })
            .map(|(raw, _)| format!("{raw}\n"))
            .collect()
    }
}

/// The one line stdout holds when the process failed before any session.
fn assert_pre_session(run: &RawRun, exit: i32, code: &str) {
    assert_eq!(run.code, Some(exit), "stderr: {}", run.stderr);
    assert_flat_kinds(&run.lines, &["fiber_exited"]);
    let line = run.last();
    assert_eq!(line.get("session_id"), None);
    assert_eq!(line["payload"]["exit_code"], exit);
    assert_eq!(line["payload"]["error"]["code"], code);
    let message = line["payload"]["error"]["message"].as_str().unwrap();
    assert_eq!(run.stderr, format!("fiber: {message}\n"));
}

/// A session log left by hand: `session_started`, then `events`.
fn hand_built(setup: &Setup, id: &str, events: Vec<(Event, Option<TurnId>, Option<ActionId>)>) {
    let sessions = setup.resume_sessions();
    let log = log::Log::create(
        &sessions,
        SessionId(id.into()),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                fs::canonicalize(setup.workspace())
                    .unwrap()
                    .display()
                    .to_string(),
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
    for (event, turn, action) in events {
        log.append(&event, turn, action).unwrap();
    }
}

fn turn_started(text: &str) -> Event {
    Event::TurnStarted(TurnStarted {
        input: vec![contract::events::InputItem::Message {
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

fn requested(name: &str) -> Event {
    Event::ToolCallRequested(ToolCallRequested {
        name: name.into(),
        arguments: json!({"city": "Paris"}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    })
}

fn started() -> Event {
    Event::ToolCallStarted(ToolCallStarted {
        always_reviewed: false,
        declared: DeclaredEffects {
            effects: Vec::new(),
            reversible: true,
            paths: None,
            confined: false,
        },
        arguments: None,
        changed_by: None,
    })
}

fn t() -> TurnId {
    TurnId("t_1".into())
}

fn a(id: &str) -> ActionId {
    ActionId(id.into())
}

#[test]
fn a_second_ask_with_a_unique_prefix_continues_the_session() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);

    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert_expected_kinds(&first.lines, FIRST_SESSION_TEXT_TURN);
    let id = first.session_id().to_owned();
    let prefix = &id[..8];

    let second = setup.resume_run_in_workspace(&["ask", "--resume", prefix, "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    assert_eq!(second.session_id(), id);
    assert_eq!(second.lines[0]["payload"]["resumed"], true);
    // No `session_started`: the session keeps its first line. No
    // `opening_message` either: the log already holds one.
    assert_expected_kinds(&second.lines, RESUMED_TEXT_TURN);

    // Stdout's durable lines are the log's tail, byte for byte, and `seq`
    // continues across the two processes.
    let log = fs::read_to_string(setup.resume_sessions().join(&id).join("events.jsonl")).unwrap();
    assert!(log.starts_with(&first.durable()));
    assert_eq!(&log[first.durable().len()..], &second.durable());
    let seqs: Vec<u64> = log
        .lines()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["seq"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert_eq!(seqs, (0..seqs.len() as u64).collect::<Vec<_>>());

    // The second request holds the first turn and the new prompt.
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let body = String::from_utf8_lossy(&requests[1].body);
    assert!(body.contains("one"), "{body}");
    assert!(body.contains("Hello."), "{body}");
    assert!(body.contains("two"), "{body}");
}

#[test]
fn a_resumed_run_sends_the_fixed_results_and_writes_no_call_started() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    hand_built(
        &setup,
        "s_8594f72ac76a7064",
        vec![
            (turn_started("one"), Some(t()), None),
            (requested("search"), Some(t()), Some(a("a_1"))),
            (started(), Some(t()), Some(a("a_1"))),
            (requested("read"), Some(t()), Some(a("a_2"))),
        ],
    );

    let run = setup.resume_run_in_workspace(&["ask", "--resume", "s_8594f72ac76a7064", "two"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.session_id(), "s_8594f72ac76a7064");
    assert_eq!(run.lines[0]["payload"]["resumed"], true);
    assert_expected_kinds(&run.lines, RESUMED_OPENING_TEXT_TURN);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(
        body.contains("Its outcome is unknown: it may have run."),
        "{body}"
    );
    assert!(body.contains("It never ran."), "{body}");

    // The resumed run re-runs nothing: the log's only `tool_call_started`
    // is the crash's own.
    let log = fs::read_to_string(
        setup
            .resume_sessions()
            .join("s_8594f72ac76a7064")
            .join("events.jsonl"),
    )
    .unwrap();
    let log_lines = support::complete_lines(&log);
    support::assert_kinds_multiset(
        &log_lines,
        &HAND_BUILT_RESUME_LOG.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    assert_session_order(&log_lines);
    support::assert_session_process_boundaries(
        &log_lines,
        "s_8594f72ac76a7064",
        SESSION_FIRST_DOC,
        PROCESS_START_DOC,
        PROCESS_END_DOC,
    );
}

#[test]
fn resume_flag_beats_the_logs_last_model() {
    // The opaque reasoning item the recorded model produced: the resumed
    // request must not send it to the new model.
    const MARKER: &str = "MARKER-OLD-REASONING-m2";
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider_models(&server, &["m1", "m2"], "fake/m1");
    // The session ran on `fake/m2`: its preamble records that model, and
    // its reasoning carries no later switch, so the rebuild seeds from the
    // recorded reference itself.
    hand_built(
        &setup,
        "s_14f487c4b8ffdcdc",
        vec![
            (
                Event::PreambleBuilt(contract::events::PreambleBuilt {
                    built_in_off: false,
                    script_only: Vec::new(),
                    reason: contract::events::PreambleReason::Start,
                    model: "fake/m2".into(),
                    context_window: 100000,
                    trigger_at: None,
                    budget: None,
                    thinking: None,
                    tool_choice: "auto".into(),
                    cache_lifetime: contract::events::CacheLifetime::OneHour,
                    credential: None,
                    system_prompt: String::new(),
                    tools: Vec::new(),
                    replaced: Vec::new(),
                }),
                None,
                None,
            ),
            (msg_started(), Some(t()), Some(a("a_1"))),
            (
                Event::ReasoningCompleted(contract::events::ReasoningCompleted {
                    text: "old thought".into(),
                    provider_item: Some(json!({
                        "type": "reasoning",
                        "encrypted_content": MARKER,
                        "summary": "old thought",
                    })),
                }),
                Some(t()),
                Some(a("a_1")),
            ),
            (
                Event::TextCompleted(contract::events::TextCompleted {
                    text: "old words".into(),
                    provider_item: None,
                }),
                Some(t()),
                Some(a("a_1")),
            ),
        ],
    );

    let run = setup.resume_run_in_workspace(&[
        "ask",
        "--resume",
        "s_14f487c4b8ffdcdc",
        "--model",
        "fake/m1",
        "two",
    ]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, RESUMED_SWITCHED_OPENING_TEXT_TURN);
    let changed = run
        .lines
        .iter()
        .find(|l| l["kind"] == "model_changed")
        .unwrap();
    assert_eq!(changed["payload"]["before"]["model"], "fake/m2");
    assert_eq!(changed["payload"]["before"]["cache_lifetime"], "1h");
    assert_eq!(changed["payload"]["after"]["model"], "fake/m1");
    assert_eq!(changed["payload"]["after"]["cache_lifetime"], "1h");
    assert_eq!(changed["payload"]["source"], "driver");
    let built = run
        .lines
        .iter()
        .find(|l| l["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built["payload"]["model"], "fake/m1");
    assert_eq!(built["payload"]["reason"], "resume");

    let requests: Vec<Request> = server.requests();
    assert_eq!(requests.len(), 1);
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("\"model\":\"m1\""), "{body}");
    // The recorded model's readable text crosses the switch as plain
    // assistant text, but its opaque reasoning never reaches the new model.
    assert!(body.contains("old words"), "{body}");
    assert!(!body.contains(MARKER), "{body}");
}

#[test]
fn resume_without_flag_keeps_recorded_model() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider_models(&server, &["m1", "m2"], "fake/m1");
    hand_built(&setup, "s_14f487c4b8ffdcdc", vec![]);
    // The session used `fake/m2` before the crash.
    record_switch(&setup, "s_14f487c4b8ffdcdc", "fake/m1", "fake/m2");

    let run = setup.resume_run_in_workspace(&["ask", "--resume", "s_14f487c4b8ffdcdc", "two"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // A resume that switches nothing records nothing: no `model_changed`.
    assert_expected_kinds(&run.lines, RESUMED_OPENING_TEXT_TURN);
    let built = run
        .lines
        .iter()
        .find(|l| l["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built["payload"]["model"], "fake/m2");

    let requests: Vec<Request> = server.requests();
    assert_eq!(requests.len(), 1);
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("\"model\":\"m2\""), "{body}");
}

#[test]
fn resume_with_c_model_beats_the_logs_last_model() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider_models(&server, &["m1", "m2"], "fake/m1");
    hand_built(&setup, "s_14f487c4b8ffdcdc", vec![]);
    // The session used `fake/m2` before the crash.
    record_switch(&setup, "s_14f487c4b8ffdcdc", "fake/m1", "fake/m2");

    let run = setup.resume_run_in_workspace(&[
        "ask",
        "--resume",
        "s_14f487c4b8ffdcdc",
        "-c",
        "model=fake/m1",
        "two",
    ]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, RESUMED_SWITCHED_OPENING_TEXT_TURN);
    let built = run
        .lines
        .iter()
        .find(|l| l["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built["payload"]["model"], "fake/m1");

    let requests: Vec<Request> = server.requests();
    assert_eq!(requests.len(), 1);
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("\"model\":\"m1\""), "{body}");
}

#[test]
fn resume_with_an_unknown_model_fails_before_any_session_line() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider_models(&server, &["m1", "m2"], "fake/m1");
    hand_built(&setup, "s_14f487c4b8ffdcdc", vec![]);
    let events = setup
        .resume_sessions()
        .join("s_14f487c4b8ffdcdc")
        .join("events.jsonl");
    let before = fs::read(&events).unwrap();

    let run = setup.resume_run_in_workspace(&[
        "ask",
        "--resume",
        "s_14f487c4b8ffdcdc",
        "--model",
        "fake/nope",
        "two",
    ]);
    assert_pre_session(&run, 1, "no_model");
    assert_eq!(fs::read(&events).unwrap(), before);
}

/// Installs providers from already-built model objects, then makes
/// `default` the configured model: the single write/plan/commit every
/// model fixture shares. Each entry names a provider, its credential env,
/// and its models.
fn install_providers(
    setup: &Setup,
    server: &ProviderServer,
    providers: &[(&str, &str, Vec<Value>)],
    default: &str,
) {
    let source = setup.root.path().join("src");
    let url = format!("{}/v1", server.url());
    // The manifest declares the models' URL.
    let mut table = serde_json::Map::new();
    for (name, _, _) in providers {
        table.insert((*name).to_owned(), json!([url]));
    }
    write(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": table}),
    );
    for (name, env, models) in providers {
        write(
            &source.join(format!("providers/{name}.json")),
            &json!({
                "name": *name,
                "credential": {"env": *env},
                "models": models,
            }),
        );
    }
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    write(
        &setup.home().join("config.json"),
        &json!({"model": default}),
    );
}

/// As [`Setup::provider_models`], with every model declaring the `low`
/// and `high` thinking levels and defaulting to `low`.
fn provider_models_with_thinking(
    setup: &Setup,
    server: &ProviderServer,
    models: &[&str],
    default: &str,
) {
    let url = format!("{}/v1", server.url());
    let ids: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({"id": m, "protocol": "openai-responses", "base_url": url, "context_window": 100000,
                "thinking_levels": ["low", "high"], "thinking_default": "low"})
        })
        .collect();
    install_providers(
        setup,
        server,
        &[("fake", "FIBER_TEST_FAKE_KEY", ids)],
        default,
    );
}

/// Appends a `model_changed` recording the session's move from `before`
/// to `after`, with no thinking on either side.
fn record_switch(setup: &Setup, id: &str, before: &str, after: &str) {
    let sessions = setup.resume_sessions();
    let log = log::Log::open(
        &sessions,
        SessionId(id.into()),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    log.append(
        &Event::ModelChanged(contract::events::ModelChanged {
            before: contract::events::ModelSettings {
                model: before.into(),
                thinking: None,
                cache_lifetime: contract::events::CacheLifetime::OneHour,
                credential: None,
            },
            after: contract::events::ModelSettings {
                model: after.into(),
                thinking: None,
                cache_lifetime: contract::events::CacheLifetime::OneHour,
                credential: None,
            },
            source: contract::events::SwitchSource::Driver,
        }),
        Some(t()),
        Some(a("a_1")),
    )
    .unwrap();
}

#[test]
fn resume_with_a_model_level_suffix_applies_it_for_the_session() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    provider_models_with_thinking(&setup, &server, &["m1", "m2"], "fake/m1");
    hand_built(&setup, "s_14f487c4b8ffdcdc", vec![]);
    record_switch(&setup, "s_14f487c4b8ffdcdc", "fake/m1", "fake/m2");

    let run = setup.resume_run_in_workspace(&[
        "ask",
        "--resume",
        "s_14f487c4b8ffdcdc",
        "--model",
        "fake/m1:high",
        "two",
    ]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, RESUMED_SWITCHED_OPENING_TEXT_TURN);
    let built = run
        .lines
        .iter()
        .find(|l| l["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built["payload"]["model"], "fake/m1");
    assert_eq!(built["payload"]["thinking"], "high");
}

#[test]
fn resume_with_a_level_the_new_model_does_not_declare_fails_first() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    provider_models_with_thinking(&setup, &server, &["m1", "m2"], "fake/m1");
    hand_built(&setup, "s_14f487c4b8ffdcdc", vec![]);
    record_switch(&setup, "s_14f487c4b8ffdcdc", "fake/m1", "fake/m2");
    let events = setup
        .resume_sessions()
        .join("s_14f487c4b8ffdcdc")
        .join("events.jsonl");
    let before = fs::read(&events).unwrap();

    let run = setup.resume_run_in_workspace(&[
        "ask",
        "--resume",
        "s_14f487c4b8ffdcdc",
        "--model",
        "fake/m1:max",
        "two",
    ]);
    assert_pre_session(&run, 1, "invalid_arguments");
    assert_eq!(fs::read(&events).unwrap(), before);
}

#[test]
fn resume_without_a_suffix_keeps_the_recorded_thinking_choice() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    provider_models_with_thinking(&setup, &server, &["m1", "m2"], "fake/m1");

    let first = setup.resume_run_in_workspace(&["ask", "--model", "fake/m2:high", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    let second = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    // The first run already wrote the opening message, so the resume
    // writes none.
    let built = second
        .lines
        .iter()
        .find(|l| l["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built["payload"]["model"], "fake/m2");
    assert_eq!(built["payload"]["thinking"], "high");
    assert!(
        !second
            .lines
            .iter()
            .any(|line| line["kind"] == "model_changed"),
        "resuming without a model choice must not log model_changed"
    );
    assert_expected_kinds(&second.lines, RESUMED_TEXT_TURN);
}

#[test]
fn resume_with_a_model_and_no_level_takes_the_new_models_default() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    provider_models_with_thinking(&setup, &server, &["m1", "m2"], "fake/m1");

    let first = setup.resume_run_in_workspace(&["ask", "--model", "fake/m2:high", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    let second =
        setup.resume_run_in_workspace(&["ask", "--resume", &id, "--model", "fake/m1", "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    assert_expected_kinds(&second.lines, RESUMED_SWITCHED_TEXT_TURN);
    let changed = second
        .lines
        .iter()
        .find(|line| line["kind"] == "model_changed")
        .unwrap();
    assert_eq!(changed["payload"]["source"], "driver");
    assert_eq!(changed["payload"]["before"]["model"], "fake/m2");
    assert_eq!(changed["payload"]["before"]["thinking"], "high");
    assert_eq!(changed["payload"]["after"]["model"], "fake/m1");
    assert_eq!(changed["payload"]["after"]["thinking"], "low");
    let built = second
        .lines
        .iter()
        .find(|line| line["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built["payload"]["model"], "fake/m1");
    assert_eq!(built["payload"]["thinking"], "low");
}

/// Installs providers `fake` (models `m1`, `m2`) and `other` (model `m1`)
/// on `openai-responses` at the fake server, and makes `fake/m1` the
/// configured model.
fn two_providers(setup: &Setup, server: &ProviderServer) {
    let url = format!("{}/v1", server.url());
    let models = |ids: &[&str]| {
        ids.iter()
            .map(|m| {
                json!({"id": m, "protocol": "openai-responses", "base_url": url, "context_window": 100000})
            })
            .collect::<Vec<Value>>()
    };
    install_providers(
        setup,
        server,
        &[
            ("fake", "FIBER_TEST_FAKE_KEY", models(&["m1", "m2"])),
            ("other", "FIBER_TEST_OTHER_KEY", models(&["m1"])),
        ],
        "fake/m1",
    );
}

#[test]
fn resume_with_model_to_a_new_provider_keeps_or_asks_the_label() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    two_providers(&setup, &server);
    config::store_credential(
        &setup.home(),
        "fake",
        "work",
        &config::Secret::new("work-key\n".into()),
    )
    .unwrap();
    config::store_credential(
        &setup.home(),
        "other",
        "home",
        &config::Secret::new("home-key\n".into()),
    )
    .unwrap();
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m1", "providers": {"fake": {"credential": "work"}}}),
    );
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();
    let events = setup.resume_sessions().join(&id).join("events.jsonl");
    let before = fs::read(&events).unwrap();

    // The recorded label `work` names no credential on `other`: resolving
    // fails before any session line is written.
    let run =
        setup.resume_run_in_workspace(&["ask", "--resume", &id, "--model", "other/m1", "two"]);
    assert_pre_session(&run, 1, "credential_missing");
    assert_eq!(fs::read(&events).unwrap(), before);

    // The asked label resolves against the new provider instead.
    let run = setup.resume_run_in_workspace(&[
        "ask",
        "--resume",
        &id,
        "--model",
        "other/m1",
        "--credential",
        "home",
        "two",
    ]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // The first run already wrote the opening message, so the resume
    // writes none.
    assert_expected_kinds(&run.lines, RESUMED_SWITCHED_TEXT_TURN);
    let built = run
        .lines
        .iter()
        .find(|l| l["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built["payload"]["model"], "other/m1");
    assert_eq!(built["payload"]["credential"], "home");
}

#[test]
fn resume_failures_end_stdout_with_a_pre_session_fiber_exited() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    // Two sessions sharing the prefix `s_`: the id is `s_` plus hex, so a
    // manual pair under it is ambiguous.
    for id in ["s_aaaaaaaaaaaaaaa1", "s_aaaaaaaaaaaaaaa2"] {
        hand_built(&setup, id, vec![]);
    }

    // `--resume` with no value, and with an empty value, are usage errors.
    assert_pre_session(
        &setup.resume_run_in_workspace(&["ask", "--resume"]),
        2,
        "usage",
    );
    assert_pre_session(
        &setup.resume_run_in_workspace(&["ask", "--resume", ""]),
        2,
        "usage",
    );
    // An ambiguous prefix is a usage error naming the matches.
    let ambiguous = setup.resume_run_in_workspace(&["ask", "--resume", "s_aaaaaaaaaaaaaaa", "x"]);
    assert_pre_session(&ambiguous, 2, "usage");
    assert!(
        ambiguous.stderr.contains("s_aaaaaaaaaaaaaaa1"),
        "{}",
        ambiguous.stderr
    );
    assert!(
        ambiguous.stderr.contains("s_aaaaaaaaaaaaaaa2"),
        "{}",
        ambiguous.stderr
    );
    // An unknown id is `session_not_found`.
    assert_pre_session(
        &setup.resume_run_in_workspace(&["ask", "--resume", "s_nope", "x"]),
        1,
        "session_not_found",
    );
    assert!(server.requests().is_empty());
}

#[test]
fn a_held_session_fails_session_held() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert_expected_kinds(&first.lines, FIRST_SESSION_TEXT_TURN);
    let id = first.session_id().to_owned();
    assert_eq!(server.requests().len(), 1);

    // The test holds the log's lock, as a live session would.
    let _held = log::Log::open(
        &setup.resume_sessions(),
        SessionId(id.clone()),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let run = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_pre_session(&run, 1, "session_held");
    assert!(run.stderr.contains(&id), "{}", run.stderr);
    // The failed resume sent nothing: the only request is the first run's.
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_failure_before_the_session_leaves_the_log_untouched() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert_expected_kinds(&first.lines, FIRST_SESSION_TEXT_TURN);
    let id = first.session_id().to_owned();
    let events = setup.resume_sessions().join(&id).join("events.jsonl");
    let before = fs::read(&events).unwrap();
    // The credential the session used is gone: resolving the model fails
    // before any session line is written.
    let source = setup.home().join("extensions/fake/providers/fake.json");
    let text = fs::read_to_string(&source)
        .unwrap()
        .replace("FIBER_TEST_FAKE_KEY", "FIBER_TEST_UNSET_KEY");
    fs::write(&source, text).unwrap();

    let run = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_pre_session(&run, 1, "credential_missing");
    assert_eq!(fs::read(&events).unwrap(), before);
    assert!(setup.resume_sessions().join(&id).is_dir());
}

#[test]
fn a_failed_resumed_turn_prints_its_error_on_stderr() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), Response::status(503, "{}")]).unwrap();
    setup.provider(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "retry": {"attempts": 0}}),
    );

    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert_eq!(first.stderr, "");
    let id = first.session_id().to_owned();

    let run = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    assert_flat_kinds(
        &run.lines,
        &[
            "fiber_started",
            "extensions_loaded",
            "preamble_built",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
            "fiber_exited",
        ],
    );
    let exited = &run.last()["payload"];
    assert_eq!(exited["exit_code"], 1);
    assert_eq!(exited["error"]["code"], "provider_unavailable");
    let message = exited["error"]["message"].as_str().unwrap();
    assert_eq!(
        run.stderr,
        format!("fiber: {message}\nProvider said: {{}}\n")
    );
}

/// Sets `providers.fake.credential` to `label` and stores `labels` as
/// `credentials/fake/<label>`, each holding `<label>-key`.
fn labels(setup: &Setup, label: &str, stored: &[&str]) {
    for name in stored {
        config::store_credential(
            &setup.home(),
            "fake",
            name,
            &config::Secret::new(format!("{name}-key\n")),
        )
        .unwrap();
    }
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "providers": {"fake": {"credential": label}}}),
    );
}

/// The kinds of one successful `ask`: a new session, or a resume of one.
fn ask_kinds(resumed: bool) -> Vec<&'static str> {
    let mut kinds = if resumed {
        vec!["fiber_started", "extensions_loaded", "preamble_built"]
    } else {
        vec![
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "preamble_built",
            "opening_message",
        ]
    };
    kinds.extend([
        "turn_started",
        "step_started",
        "assistant_message_started",
        "assistant_message_delta",
        "assistant_message_delta",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
        "fiber_exited",
    ]);
    kinds
}

fn preamble_label(run: &RawRun) -> Value {
    let built = run.lines.iter().find(|l| l["kind"] == "preamble_built");
    built.unwrap()["payload"]["credential"].clone()
}

#[test]
fn a_fresh_session_records_its_workspace_identity_once() {
    let setup = Setup::new_with_fa_root();
    let workspace = setup.workspace();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    fs::write(workspace.join("root.txt"), "root").unwrap();
    fakes::git::git(&workspace, &["add", "root.txt"]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "root"]);
    let root = fakes::git::git(&workspace, &["rev-list", "--max-parents=0", "HEAD"]);
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    server.hold();

    let running = start(&setup, &["ask", "one"]);
    let started = first_line(setup.deadline, &running.stdout, None);
    assert_eq!(started["kind"], "session_started");
    let id = started["session_id"].as_str().unwrap().to_owned();
    assert!(
        server.await_requests(1, setup.deadline),
        "the held response was requested"
    );

    let identified = loop {
        let line = setup
            .deadline
            .recv(&running.stdout)
            .expect("waited for workspace_identified while the session was alive");
        let line: Value = serde_json::from_str(&line).unwrap();
        if line["kind"] == "workspace_identified" {
            break line;
        }
    };
    assert_eq!(identified["payload"]["root_commits"], json!([root]));
    server.release();
    finish(running);

    let events = log::sessions_dir(&setup.home(), &worktree::project(&workspace))
        .join(&id)
        .join("events.jsonl");
    let events = fs::read_to_string(events).unwrap();
    let identified: Vec<Value> = events
        .lines()
        .filter_map(|line| {
            let line: Value = serde_json::from_str(line).unwrap();
            (line["kind"] == "workspace_identified").then_some(line)
        })
        .collect();
    assert_eq!(identified.len(), 1, "{events}");
    assert_eq!(identified[0]["payload"]["root_commits"], json!([root]));
}

#[test]
fn a_blocked_identity_read_is_cancelled_before_a_clean_worktree_is_removed() {
    let setup = Setup::new_with_fa_root();
    let workspace = setup.workspace();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    fs::write(workspace.join("first.txt"), "first").unwrap();
    fakes::git::git(&workspace, &["add", "first.txt"]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "first root"]);

    let path = std::env::var_os("PATH").unwrap_or_default();
    let real_git = std::env::split_paths(&path)
        .map(|directory| directory.join("git"))
        .find(|candidate| candidate.is_file())
        .and_then(|candidate| candidate.canonicalize().ok())
        .expect("the test environment has Git");
    // The checked-in fixture stays on PATH as committed, so the test never
    // executes a file it wrote in the same run (`docs/testing.md`, "Waits
    // and timeouts").
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../worktree/tests/fixtures/fake-git-hang");
    let fake_path =
        std::env::join_paths(std::iter::once(fixture_dir).chain(std::env::split_paths(&path)))
            .unwrap();
    let pid_file = setup.root.path().join("identity-git.pid");

    let server = ProviderServer::start([hello()]).unwrap();
    server.hold();
    setup.provider(&server);
    let mut command = Command::new(crate::support::fiber_release_binary());
    command
        .args(["ask", "--worktree", "one"])
        .current_dir(&workspace)
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", fake_path)
        .env("HOME", setup.root.path())
        .env("FIBER_HOME", setup.home())
        .env("FIBER_TEST_FAKE_KEY", "sk-test")
        .env("FIBER_FAKE_GIT_REAL", real_git)
        .env("FIBER_FAKE_GIT_ROOTS_PID_FILE", &pid_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (child, watchdog) = spawn_watched(&mut command);
    let group = child.id();
    let guard = KillGroup(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()).unwrap());

    assert!(
        server.await_requests(1, setup.deadline),
        "the one-turn prompt reached the held provider"
    );
    let blocked_pid_file = pid_file.clone();
    fakes::wait_until(
        "the identity Git process to block",
        setup.deadline,
        move || blocked_pid_file.is_file(),
    );
    let git_pid = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();
    server.release();
    let output = match setup.deadline.recv(&finished) {
        Ok(output) => output.unwrap(),
        Err(_) => support::expired(
            setup.deadline,
            group,
            &finished,
            "the one-turn session to cancel its blocked identity read",
        ),
    };
    assert!(
        !fakes::group_alive(group),
        "the session process group exited"
    );
    std::mem::forget(guard);
    watchdog.stand_down(setup.deadline.cleanup_phase());

    let run = RawRun::from(output);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        fakes::pids_exit(&[git_pid], setup.deadline),
        "the blocked fake Git process was reaped"
    );
    let started = run
        .lines
        .iter()
        .find(|line| line["kind"] == "session_started")
        .expect("the one-turn session started");
    let worktree = PathBuf::from(started["payload"]["worktree"]["path"].as_str().unwrap());
    assert!(!worktree.exists(), "the clean worktree was removed");

    let session = run.session_id();
    let events = log::sessions_dir(&setup.home(), &worktree::project(&workspace))
        .join(session)
        .join("events.jsonl");
    assert!(
        fs::read_to_string(events).unwrap().lines().all(|line| {
            serde_json::from_str::<Value>(line)
                .is_ok_and(|event| event["kind"] != "workspace_identified")
        }),
        "the cancelled identity read wrote no event"
    );
}

#[test]
fn a_resume_with_an_identity_and_missing_workspace_keeps_no_longer_exists() {
    let setup = Setup::new_with_fa_root();
    let repository = setup.workspace();
    fakes::git::git(&repository, &["init", "--quiet"]);
    fs::write(repository.join("root.txt"), "root").unwrap();
    fakes::git::git(&repository, &["add", "root.txt"]);
    fakes::git::git(&repository, &["commit", "--quiet", "-m", "root"]);
    let workspace = repository.join("nested");
    fs::create_dir(&workspace).unwrap();
    let root = fakes::git::git(&repository, &["rev-list", "--max-parents=0", "HEAD"]);
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    server.hold();

    let running = start_in(&setup, &workspace, &["ask", "one"]);
    let started = first_line(setup.deadline, &running.stdout, None);
    assert_eq!(started["kind"], "session_started");
    let id = started["session_id"].as_str().unwrap().to_owned();
    assert!(
        server.await_requests(1, setup.deadline),
        "the first prompt reached the held provider"
    );
    let identified = loop {
        let line = setup
            .deadline
            .recv(&running.stdout)
            .expect("waited for workspace_identified while the session was alive");
        let line: Value = serde_json::from_str(&line).unwrap();
        if line["kind"] == "workspace_identified" {
            break line;
        }
    };
    assert_eq!(identified["payload"]["root_commits"], json!([root]));
    server.release();
    finish(running);

    let events = log::sessions_dir(&setup.home(), &worktree::project(&workspace))
        .join(&id)
        .join("events.jsonl");
    let before = fs::read(&events).unwrap();
    fs::remove_dir_all(&workspace).unwrap();
    let resumed =
        setup.resume_run_from_with_env(&["ask", "--resume", &id, "two"], &repository, &[]);
    assert_pre_session(&resumed, 1, "io_failed");
    assert!(
        resumed
            .stderr
            .contains(&format!("{} no longer exists", workspace.display())),
        "stderr: {}",
        resumed.stderr
    );
    assert_eq!(server.requests().len(), 1, "the refused prompt never ran");
    assert_eq!(
        fs::read(&events).unwrap(),
        before,
        "the refusal wrote nothing"
    );
}

#[test]
fn a_resume_with_a_matching_repository_root_is_allowed() {
    let setup = Setup::new_with_fa_root();
    let workspace = setup.workspace();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    fs::write(workspace.join("first.txt"), "first").unwrap();
    fakes::git::git(&workspace, &["add", "first.txt"]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "first root"]);
    let root = fakes::git::git(&workspace, &["rev-list", "--max-parents=0", "HEAD"]);
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();
    let session_dir = log::sessions_dir(&setup.home(), &worktree::project(&workspace)).join(&id);
    let events = session_dir.join("events.jsonl");

    fs::write(workspace.join("second.txt"), "second").unwrap();
    fakes::git::git(&workspace, &["add", "second.txt"]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "second commit"]);

    let resumed = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_eq!(resumed.code, Some(0), "stderr: {}", resumed.stderr);
    assert_flat_kinds(&resumed.lines, &ask_kinds(true));
    assert!(
        resumed
            .lines
            .iter()
            .all(|line| line["kind"] != "workspace_identified"),
        "a resume writes no workspace identity event"
    );
    let logged: Vec<Value> = fs::read_to_string(events)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let line: Value = serde_json::from_str(line).unwrap();
            (line["kind"] == "workspace_identified").then_some(line)
        })
        .collect();
    assert_eq!(logged.len(), 1, "resume did not append a second identity");
    assert_eq!(logged[0]["payload"]["root_commits"], json!([root]));
    assert_eq!(
        server.requests().len(),
        2,
        "the resumed prompt reached the provider"
    );
}

#[test]
fn a_resume_without_recorded_identity_keeps_legacy_behavior() {
    let setup = Setup::new_with_fa_root();
    let workspace = setup.workspace();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);

    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert!(
        first
            .lines
            .iter()
            .all(|line| line["kind"] != "workspace_identified"),
        "an empty repository has no identity event"
    );
    let id = first.session_id().to_owned();
    let events = log::sessions_dir(&setup.home(), &worktree::project(&workspace))
        .join(&id)
        .join("events.jsonl");

    fs::write(workspace.join("root.txt"), "root").unwrap();
    fakes::git::git(&workspace, &["add", "root.txt"]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "root"]);

    let resumed = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_eq!(resumed.code, Some(0), "stderr: {}", resumed.stderr);
    assert_flat_kinds(&resumed.lines, &ask_kinds(true));
    assert_eq!(
        server.requests().len(),
        2,
        "the resumed prompt reached the provider"
    );
    let after = fs::read_to_string(&events).unwrap();
    assert!(
        after.lines().all(|line| {
            serde_json::from_str::<Value>(line)
                .is_ok_and(|event| event["kind"] != "workspace_identified")
        }),
        "legacy session remains without a workspace identity event"
    );
}

#[test]
fn a_resume_refuses_a_workspace_with_no_recorded_repository_roots() {
    let setup = Setup::new_with_fa_root();
    let workspace = setup.workspace();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    fs::write(workspace.join("old-root.txt"), "old").unwrap();
    fakes::git::git(&workspace, &["add", "old-root.txt"]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "old root"]);
    let recorded_root = fakes::git::git(&workspace, &["rev-list", "--max-parents=0", "HEAD"]);
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();
    let session_dir = log::sessions_dir(&setup.home(), &worktree::project(&workspace)).join(&id);
    let events = session_dir.join("events.jsonl");
    let before = fs::read(&events).unwrap();
    let identified: Vec<Value> = first
        .lines
        .iter()
        .filter(|line| line["kind"] == "workspace_identified")
        .cloned()
        .collect();
    assert_eq!(identified.len(), 1, "the fresh session identified once");
    assert_eq!(
        identified[0]["payload"]["root_commits"],
        json!([recorded_root])
    );

    fs::remove_dir_all(workspace.join(".git")).unwrap();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    fs::write(workspace.join("new-root.txt"), "new").unwrap();
    fakes::git::git(&workspace, &["add", "new-root.txt"]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "new root"]);

    let resumed = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_pre_session(&resumed, 1, "io_failed");
    assert!(
        resumed.stderr.contains(&format!(
            "{} now holds a different repository",
            workspace.display()
        )),
        "stderr: {}",
        resumed.stderr
    );
    assert_eq!(
        server.requests().len(),
        1,
        "the refused prompt never reached the provider"
    );
    assert_eq!(
        fs::read(events).unwrap(),
        before,
        "the refused resume wrote nothing"
    );
}

#[test]
fn a_new_session_uses_and_records_the_label_the_configuration_names() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    labels(&setup, "work", &["work", "other"]);

    let run = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_flat_kinds(&run.lines, &ask_kinds(false));
    assert_eq!(preamble_label(&run), "work");
    let requests = server.requests();
    assert_eq!(
        requests[0].header("authorization"),
        Some(fakes::fingerprint("Bearer work-key").as_str())
    );
}

#[test]
fn a_session_with_no_label_set_uses_the_default_label() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);

    let run = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_flat_kinds(&run.lines, &ask_kinds(false));
    assert_eq!(preamble_label(&run), "default");
    assert_eq!(
        server.requests()[0].header("authorization"),
        Some(fakes::fingerprint("Bearer sk-test").as_str())
    );
}

#[test]
fn a_resumed_session_keeps_its_label_when_the_configuration_changes() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    labels(&setup, "work", &["work", "other"]);
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    labels(&setup, "other", &[]);
    let second = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    assert_flat_kinds(&first.lines, &ask_kinds(false));
    assert_flat_kinds(&second.lines, &ask_kinds(true));
    assert_eq!(preamble_label(&second), "work");
    let requests = server.requests();
    assert_eq!(
        requests[1].header("authorization"),
        Some(fakes::fingerprint("Bearer work-key").as_str())
    );
}

#[test]
fn a_resume_whose_label_no_longer_exists_fails_before_the_session() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    labels(&setup, "work", &["work", "other"]);
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert_flat_kinds(&first.lines, &ask_kinds(false));
    let id = first.session_id().to_owned();
    let events = setup.resume_sessions().join(&id).join("events.jsonl");
    let before = fs::read(&events).unwrap();

    fs::remove_file(setup.home().join("credentials/fake/work")).unwrap();
    labels(&setup, "other", &[]);
    let run = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_pre_session(&run, 1, "credential_missing");
    assert!(
        run.stderr.contains("credentials/fake/work")
            && run
                .stderr
                .contains("The labels for `fake` are: default, other."),
        "{}",
        run.stderr
    );
    assert_eq!(fs::read(&events).unwrap(), before);
}

/// A `fiber ask` still running, with its stdout kept drained and its stderr
/// kept for the failure, if any.
struct Running {
    child: Child,
    watchdog: fakes::Watchdog,
    group: u32,
    guard: KillGroup,
    stdout: mpsc::Receiver<String>,
    stderr: mpsc::Receiver<String>,
    deadline: Deadline,
}

/// Starts `fiber` with `args` in its own process group, as [`Setup::fiber`]
/// runs it, but returns before it exits.
#[track_caller]
fn start(setup: &Setup, args: &[&str]) -> Running {
    let workspace = setup.workspace();
    start_in(setup, &workspace, args)
}

#[track_caller]
fn start_in(setup: &Setup, cwd: &Path, args: &[&str]) -> Running {
    let mut command = Command::new(crate::support::fiber_release_binary());
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", setup.root.path())
        .env("FIBER_HOME", setup.home())
        .env("FIBER_TEST_FAKE_KEY", "sk-test")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, watchdog) = spawn_watched(&mut command);
    let group = child.id();
    let guard = KillGroup(group);
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut buf = String::new();
        match std::io::Read::read_to_string(&mut reader, &mut buf) {
            Ok(_) | Err(_) => {}
        }
        match err_tx.send(buf) {
            Ok(()) | Err(_) => {}
        }
    });
    let (tx, stdout_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            match tx.send(line.unwrap()) {
                Ok(()) => {}
                Err(mpsc::SendError(_)) => break,
            }
        }
    });
    Running {
        child,
        watchdog,
        group,
        guard,
        stdout: stdout_rx,
        stderr: err_rx,
        deadline: setup.deadline,
    }
}

/// Reads `stdout` until a `clients` line arrives, each line taking what
/// remains of the test's [`Deadline`].
#[track_caller]
fn until_clients(deadline: Deadline, stdout: &mpsc::Receiver<String>) -> Value {
    loop {
        let line = deadline
            .recv(stdout)
            .expect("waited until the deadline for a clients line");
        let line: Value = serde_json::from_str(&line).unwrap();
        if line["kind"] == "clients" {
            return line;
        }
    }
}

/// Waits for `running` to exit successfully under the test's [`Deadline`].
#[track_caller]
fn finish(running: Running) {
    let Running {
        mut child,
        watchdog,
        group,
        guard,
        stdout,
        stderr,
        deadline,
    } = running;
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()).unwrap());
    let status = match deadline.recv(&finished) {
        Ok(status) => status.unwrap(),
        Err(_) => support::expired(deadline, group, &finished, "fiber to exit"),
    };
    let stderr = deadline
        .recv(&stderr)
        .expect("waited until the deadline for stderr to close");
    assert!(status.success(), "stderr: {stderr}");
    assert!(
        !fakes::group_alive(group),
        "fiber left a process in its group"
    );
    // The group is empty. Skip the drop, which would kill it again.
    std::mem::forget(guard);
    drop(stdout);
    watchdog.stand_down(deadline.cleanup_phase());
}

/// One finished background run: its exit code, stdout's lines, and stderr.
struct Finished {
    code: Option<i32>,
    lines: Vec<Value>,
    stderr: String,
}

/// Waits for `running` to exit under the test's [`Deadline`], killing its
/// group on expiry like [`Setup::fiber`] does, and returns what it printed. Its
/// stdout sender is dropped once the process closes stdout, so collecting
/// the lines ends once the process has exited.
#[track_caller]
fn finish_output(running: Running) -> Finished {
    let Running {
        mut child,
        watchdog,
        group,
        guard,
        stdout,
        stderr,
        deadline,
    } = running;
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()).unwrap());
    let status = match deadline.recv(&finished) {
        Ok(status) => status.unwrap(),
        Err(_) => support::expired(deadline, group, &finished, "`fiber` to exit"),
    };
    assert!(
        !fakes::group_alive(group),
        "`fiber` left a process in its group behind"
    );
    std::mem::forget(guard);
    watchdog.stand_down(deadline.cleanup_phase());
    let stderr = deadline
        .recv(&stderr)
        .expect("waited until the deadline for stderr to close");
    let mut lines = Vec::new();
    loop {
        match deadline.recv(&stdout) {
            Ok(line) if is_status(&line) => {}
            Ok(line) => lines.push(serde_json::from_str(&line).unwrap()),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("waited until the deadline for stdout to close");
            }
        }
    }
    Finished {
        code: status.code(),
        lines,
        stderr,
    }
}

#[test]
fn a_second_ask_while_the_first_turn_runs_attaches_and_is_rejected() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    server.hold();
    let running = start(&setup, &["ask", "hi"]);
    let started = first_line(setup.deadline, &running.stdout, None);
    assert_eq!(started["kind"], "session_started");
    let id = started["session_id"].as_str().unwrap().to_owned();
    assert!(
        server.await_requests(1, setup.deadline),
        "the held response was requested"
    );

    // The session is held by the live first run, so the second attaches
    // instead of opening a second writer. The `clients` line proves it
    // subscribed before the release below: without it the first run could
    // exit first and the second would resume as a writer. `--model` is
    // ignored on the attach, as a live resume always is
    // (`docs/invocation.md`, "Lifecycle"): even an unconfigured model
    // attaches without resolving.
    let second = start(
        &setup,
        &["ask", "--resume", &id, "--model", "fake/no-such-model", "x"],
    );
    let attached = until_clients(setup.deadline, &running.stdout);
    assert_eq!(attached["payload"]["count"], 1);
    // Its prompt queues behind the held provider call, so the rejection
    // arrives once the loop drains: `closing`, not `busy`. `fiber ask`
    // queues `close` with its prompt (`Session::ask`), and
    // `docs/invocation.md`, "Lifecycle" says "close` ends the session
    // whoever else is attached. It accepts no more prompts, finishes the
    // turn in flight, then any running jobs", so a second prompt to an
    // `ask` session is rejected `closing` (`loop::inbox`, `admit_running`;
    // `closing` is a listed driver rejection in `docs/invocation.md`, "What each command does"). `busy` applies to a session that was not sent
    // `close`, and takes the same attach path, covered at crate level in
    // `doors/tests/integration/attach.rs`.
    server.release();
    let second = finish_output(second);
    assert_eq!(second.code, Some(1), "stderr: {}", second.stderr);
    assert_eq!(second.lines.len(), 1, "{:?}", second.lines);
    let line = &second.lines[0];
    assert_eq!(line["kind"], "fiber_exited");
    assert_eq!(line.get("session_id"), None);
    assert_eq!(line["payload"]["exit_code"], 1);
    assert_eq!(line["payload"]["error"]["code"], "closing");
    // Three `closing` outcomes of the attach race: the loop rejected
    // the queued prompt; the attach saw the session close or its
    // `fiber_exited` before an answer; or the prompt reached the session
    // after the loop's last receive, so its acknowledgement was dropped
    // uncalled (`doors/src/client.rs`). All three are the `closing`
    // failure of an attach that started nothing.
    let message = line["payload"]["error"]["message"].as_str().unwrap();
    assert!(
        message == "The session is closing and takes no new turn."
            || message == format!("session {id} ended before its turn completed")
            || message == "The session ended before answering.",
        "{message}"
    );
    assert_eq!(second.stderr, format!("fiber: {message}\n"));

    finish(running);

    // The log has one `fiber_started`: the attach opened no second writer.
    let log = fs::read_to_string(setup.resume_sessions().join(&id).join("events.jsonl")).unwrap();
    let kinds: Vec<String> = log
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        kinds.iter().filter(|kind| *kind == "fiber_started").count(),
        1,
        "{kinds:?}"
    );
    assert!(
        !kinds.contains(&"clients".to_owned()),
        "the attach's `clients` line is ephemeral, never logged: {kinds:?}"
    );
    // The attach sent no provider request of its own.
    assert_eq!(server.requests().len(), 1);
    // The ignored flag switched nothing: the attach records no
    // `model_changed` either way.
    assert!(
        !kinds.contains(&"model_changed".to_owned()),
        "the attach applies no model: {kinds:?}"
    );
}

#[test]
fn a_changed_append_system_changes_the_resumed_request() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);

    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();
    let prefix = &id[..8];

    fs::write(setup.home().join("APPEND_SYSTEM.md"), "Be terse.\n").unwrap();
    let second = setup.resume_run_in_workspace(&["ask", "--resume", prefix, "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let first_body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let second_body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_ne!(first_body["instructions"], second_body["instructions"]);
    assert!(
        second_body["instructions"]
            .as_str()
            .unwrap()
            .contains("Be terse."),
        "{}",
        second_body["instructions"]
    );
}

/// A standing-ask approval carrying `request_id`.
fn ask_request(request_id: &str) -> Event {
    Event::PermissionRequested(contract::events::PermissionRequested {
        always_reviewed: false,
        request_id: contract::RequestId(request_id.into()),
        declared: DeclaredEffects {
            effects: vec![contract::shapes::Effect::Executes],
            reversible: true,
            paths: None,
            confined: false,
        },
        step: contract::events::AskStep::StandingAsk {
            standing_rule: contract::events::StandingRule {
                scope: contract::events::RuleScope::Project,
                prefix: "run tests".into(),
            },
        },
        arguments: None,
        changed_by: None,
    })
}

/// A review approval carrying `request_id`, an escalation and a rule offer.
fn review_request(request_id: &str) -> Event {
    Event::PermissionRequested(contract::events::PermissionRequested {
        always_reviewed: false,
        request_id: contract::RequestId(request_id.into()),
        declared: DeclaredEffects {
            effects: vec![contract::shapes::Effect::Executes],
            reversible: true,
            paths: None,
            confined: false,
        },
        step: contract::events::AskStep::Review {
            escalation: Some(contract::events::Escalation::ConsecutiveBlocks {
                reason: "it writes".into(),
            }),
            rule: Some(contract::events::RuleOffer {
                subject: "run tests".into(),
                prefix: "run tests".into(),
            }),
        },
        arguments: None,
        changed_by: None,
    })
}

fn msg_started() -> Event {
    Event::AssistantMessageStarted(contract::events::Empty {})
}

fn fiber_start() -> Event {
    Event::FiberStarted(contract::events::FiberStarted {
        version: "0.0.0".into(),
        resumed: false,
        gone: Vec::new(),
    })
}

fn fiber_exit(suspended_on: Option<&str>) -> Event {
    Event::FiberExited(contract::events::FiberExited {
        exit_code: 0,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: Default::default(),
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

#[test]
fn a_suspended_approval_is_refused_then_the_prompt_runs_next() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    hand_built(
        &setup,
        "s_ab366bf75fb0f0b9",
        vec![
            (turn_started("one"), Some(t()), None),
            (msg_started(), Some(t()), Some(a("a_0"))),
            (requested("search"), Some(t()), Some(a("a_1"))),
            (ask_request("r_9"), Some(t()), Some(a("a_1"))),
            (fiber_start(), None, None),
            (fiber_exit(Some("r_9")), None, None),
        ],
    );
    let events = setup
        .resume_sessions()
        .join("s_ab366bf75fb0f0b9")
        .join("events.jsonl");
    let before = fs::read(&events).unwrap().len();

    let run = setup.resume_run_in_workspace(&["ask", "--resume", "s_ab366bf75fb0f0b9", "next"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.session_id(), "s_ab366bf75fb0f0b9");
    assert_eq!(run.lines[0]["payload"]["resumed"], true);
    // No `turn_started` for the finishing turn: it completes the
    // suspended one, then the prompt starts its own.
    assert_expected_kinds(&run.lines, RESUMED_SUSPENDED_APPROVAL_AND_NEXT_TURN);

    // The re-raised `request_id` matches the original, on both lines.
    let raised = run
        .lines
        .iter()
        .find(|l| l["kind"] == "permission_requested")
        .unwrap();
    assert_eq!(raised["payload"]["request_id"], "r_9");
    let resolved = run
        .lines
        .iter()
        .find(|l| l["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["request_id"], "r_9");
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["decided_by"], "cancel");
    assert_eq!(
        resolved["payload"]["reason"],
        "The session was resumed with nobody to answer."
    );
    assert!(resolved["payload"].get("reviewer").is_none());

    // Stdout's durable lines are the log's tail, byte for byte.
    let log = fs::read_to_string(&events).unwrap();
    assert_eq!(&log[before..], &run.durable());
}

#[test]
fn a_suspended_review_request_is_denied_by_cancel_on_resume() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    hand_built(
        &setup,
        "s_82fe456b1c0d8e0b",
        vec![
            (turn_started("one"), Some(t()), None),
            (msg_started(), Some(t()), Some(a("a_0"))),
            (requested("exec"), Some(t()), Some(a("a_1"))),
            (review_request("r_9"), Some(t()), Some(a("a_1"))),
            (fiber_start(), None, None),
            (fiber_exit(Some("r_9")), None, None),
        ],
    );
    let events = setup
        .resume_sessions()
        .join("s_82fe456b1c0d8e0b")
        .join("events.jsonl");
    let before = fs::read(&events).unwrap().len();

    let run = setup.resume_run_in_workspace(&["ask", "--resume", "s_82fe456b1c0d8e0b", "next"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.session_id(), "s_82fe456b1c0d8e0b");
    assert_eq!(run.lines[0]["payload"]["resumed"], true);
    // No `turn_started` for the finishing turn: it completes the
    // suspended one, then the prompt starts its own.
    assert_expected_kinds(&run.lines, RESUMED_SUSPENDED_APPROVAL_AND_NEXT_TURN);

    let raised = run
        .lines
        .iter()
        .find(|l| l["kind"] == "permission_requested")
        .unwrap();
    assert_eq!(raised["payload"]["request_id"], "r_9");
    let resolved = run
        .lines
        .iter()
        .find(|l| l["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["request_id"], "r_9");
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["decided_by"], "cancel");
    assert_eq!(
        resolved["payload"]["reason"],
        "The session was resumed with nobody to answer."
    );
    assert!(resolved["payload"].get("reviewer").is_none());

    // Stdout's durable lines are the log's tail, byte for byte.
    let log = fs::read_to_string(&events).unwrap();
    assert_eq!(&log[before..], &run.durable());
}

#[test]
fn a_turn_suspended_after_a_completed_compaction_re_raises_its_approval() {
    // `main`'s order: open, the pass, `fiber_started` and the extension
    // lines, then the resume, whose window ends where the pass ended.
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    let opening = |os: &str| {
        Event::OpeningMessage(contract::events::OpeningMessage {
            global_instructions_omitted: false,
            environment: contract::events::Environment {
                date: "2023-11-14".into(),
                os: os.into(),
                arch: "test-arch".into(),
                shell: "/bin/sh".into(),
                workspace: "/w".into(),
                git: None,
                session_log: "/log/events.jsonl".into(),
            },
            instruction_files: Vec::new(),
            extension_sections: Vec::new(),
            skills: Vec::new(),
            added_directories: Vec::new(),
        })
    };
    let text = |text: &str| {
        Event::TextCompleted(contract::events::TextCompleted {
            text: text.into(),
            provider_item: None,
        })
    };
    hand_built(
        &setup,
        "s_e680236e66874d79",
        vec![
            (opening("old-os"), Some(t()), None),
            (turn_started("early words"), Some(t()), None),
            (msg_started(), Some(t()), Some(a("a_0"))),
            (text("early answer"), Some(t()), Some(a("a_0"))),
            (turn_started("two"), Some(t()), None),
            (
                Event::CompactionStarted(contract::events::CompactionStarted {
                    trigger: contract::events::CompactionTrigger::Auto,
                }),
                Some(t()),
                None,
            ),
            (msg_started(), Some(t()), Some(a("a_note"))),
            (text("the compaction note"), Some(t()), Some(a("a_note"))),
            (
                Event::CompactionCompleted(contract::events::CompactionCompleted {
                    outcome: contract::events::Outcome::Completed,
                    error: None,
                    note: Some(contract::events::Note::Actions {
                        note: vec![a("a_note")],
                    }),
                    tokens_before: 1000,
                    instructions: None,
                }),
                Some(t()),
                None,
            ),
            (opening("new-os"), Some(t()), None),
            (turn_started("three"), Some(t()), None),
            (msg_started(), Some(t()), Some(a("a_5"))),
            (requested("search"), Some(t()), Some(a("a_1"))),
            (ask_request("r_9"), Some(t()), Some(a("a_1"))),
            (fiber_start(), None, None),
            (fiber_exit(Some("r_9")), None, None),
        ],
    );

    let run = setup.resume_run_in_workspace(&["ask", "--resume", "s_e680236e66874d79", "next"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let kinds = run.kinds();
    // The context's opening message is in the window: none is written.
    assert!(!kinds.contains(&"opening_message"), "{kinds:?}");
    let raised = run
        .lines
        .iter()
        .find(|l| l["kind"] == "permission_requested")
        .unwrap();
    assert_eq!(raised["payload"]["request_id"], "r_9");
    assert_eq!(raised["action_id"], "a_1");
    let resolved = run
        .lines
        .iter()
        .find(|l| l["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["request_id"], "r_9");

    // The finishing turn's request is the context after the compaction.
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("the compaction note"), "{body}");
    assert!(body.contains("three"), "{body}");
    assert!(!body.contains("early words"), "{body}");
    assert!(!body.contains("early answer"), "{body}");
}

/// Appends `line` to the session log in `dir` as raw JSON, past the writer:
/// an envelope that reads with a payload that need not read as its kind.
fn append_raw(dir: &Path, line: &contract::Envelope) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join("events.jsonl"))
        .unwrap();
    writeln!(file, "{}", serde_json::to_string(line).unwrap()).unwrap();
}

#[test]
fn an_unreadable_line_before_the_last_compaction_does_not_fail_the_resume() {
    // Only the window a resume actually needs is parsed (`docs/events.md`, "Resume"): the
    // unreadable `reasoning_completed` line sits before the compaction turn's
    // `turn_started`, where the window starts, so the resume never reads
    // its payload.
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let text = |text: &str| {
        Event::TextCompleted(contract::events::TextCompleted {
            text: text.into(),
            provider_item: None,
        })
    };
    hand_built(
        &setup,
        "s_4e8e104082d063e4",
        vec![
            (turn_started("early words"), Some(t()), None),
            (msg_started(), Some(t()), Some(a("a_0"))),
            (text("early answer"), Some(t()), Some(a("a_0"))),
        ],
    );
    // A `reasoning_completed` line, a kind the pass never folds, whose envelope
    // reads but whose payload does not read as its kind (`text` is a
    // number, not a string).
    let dir = setup.resume_sessions().join("s_4e8e104082d063e4");
    let seq = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .count() as u64;
    append_raw(
        &dir,
        &contract::Envelope {
            kind: contract::events::EventKind::ReasoningCompleted,
            session_id: SessionId("s_4e8e104082d063e4".into()),
            ts: 1,
            schema_version: contract::SCHEMA_VERSION,
            turn_id: Some(t()),
            action_id: Some(a("a_0")),
            seq: Some(contract::Seq(seq)),
            payload: json!({"text": 7}).as_object().unwrap().clone(),
        },
    );
    {
        let sessions = setup.resume_sessions();
        let log = log::Log::open(
            &sessions,
            SessionId("s_4e8e104082d063e4".into()),
            fakes::clock::FakeClock::new(),
        )
        .unwrap();
        for (event, action) in [
            (turn_started("two"), None),
            (
                Event::CompactionStarted(contract::events::CompactionStarted {
                    trigger: contract::events::CompactionTrigger::Auto,
                }),
                None,
            ),
            (msg_started(), Some(a("a_note"))),
            (text("the compaction note"), Some(a("a_note"))),
            (
                Event::CompactionCompleted(contract::events::CompactionCompleted {
                    outcome: contract::events::Outcome::Completed,
                    error: None,
                    note: Some(contract::events::Note::Actions {
                        note: vec![a("a_note")],
                    }),
                    tokens_before: 1000,
                    instructions: None,
                }),
                None,
            ),
            (
                Event::OpeningMessage(contract::events::OpeningMessage {
                    global_instructions_omitted: false,
                    environment: contract::events::Environment {
                        date: "2023-11-14".into(),
                        os: "new-os".into(),
                        arch: "test-arch".into(),
                        shell: "/bin/sh".into(),
                        workspace: "/w".into(),
                        git: None,
                        session_log: "/log/events.jsonl".into(),
                    },
                    instruction_files: Vec::new(),
                    extension_sections: Vec::new(),
                    skills: Vec::new(),
                    added_directories: Vec::new(),
                }),
                None,
            ),
        ] {
            log.append(&event, Some(t()), action).unwrap();
        }
    }

    let run = setup.resume_run_in_workspace(&["ask", "--resume", "s_4e8e104082d063e4", "next"]);
    // The resume reads only its window, so the prompt runs: the provider
    // is asked and the turn completes on the context after the compaction.
    // The unreadable line is an earlier process's, which `fiber_exited`
    // does not report, so the process exits 0.
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "stderr: {}", run.stderr);
    assert_eq!(run.session_id(), "s_4e8e104082d063e4");
    assert_eq!(run.lines[0]["payload"]["resumed"], true);
    assert!(
        run.kinds().contains(&"turn_completed"),
        "kinds: {:?}, stderr: {}",
        run.kinds(),
        run.stderr
    );
    let body = String::from_utf8_lossy(&requests[0].body);
    assert!(body.contains("the compaction note"), "{body}");
    assert!(body.contains("next"), "{body}");
    assert!(!body.contains("early answer"), "{body}");
}

#[test]
fn a_resumed_turn_reviews_with_the_notes_on_disk() {
    // A resume is a new process that reads configuration again: notes
    // changed on disk take effect at resume (`docs/permissions.md`,
    // "What the person tells it").
    let setup = Setup::new_with_fa_root();
    let lua = setup.home().join("data/notes/x.lua").display().to_string();
    let server = ProviderServer::start([
        hello(),
        stream(&[function_call(
            "write_lua",
            "write",
            &json!({"path": lua, "content": "return {}\n"}),
        )]),
        text_reply("allow"),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m",
            "reviewer": {"model": "fake/m", "context": "Our org is acme."}}),
    );

    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();
    let prefix = id[..8].to_owned();

    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m",
            "reviewer": {"model": "fake/m", "context": "Our org is globex."}}),
    );
    let second =
        setup.resume_run_in_workspace(&["ask", "--resume", prefix.as_str(), "save the snippet"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);

    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let body: Value = serde_json::from_slice(&requests[2].body).unwrap();
    let instructions = body["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("Our org is globex."),
        "{instructions:?}"
    );
    assert!(
        !instructions.contains("Our org is acme."),
        "{instructions:?}"
    );
}

/// A resume switching the label records `model_changed` with the recorded
/// settings as `before`: the label and every setting the log last had.
#[test]
fn a_resume_with_a_new_label_records_model_changed() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    labels(&setup, "work", &["work", "home"]);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "providers": {"fake": {"credential": "work"}}, "cache": {"lifetime": "5m"}}),
    );
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    // The configuration changes the cache lifetime; the resume switches
    // the label.
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "providers": {"fake": {"credential": "work"}}}),
    );
    let second =
        setup.resume_run_in_workspace(&["ask", "--resume", &id, "--credential", "home", "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    let mut expected = vec!["fiber_started", "extensions_loaded", "model_changed"];
    expected.extend(ask_kinds(true)[2..].iter().copied());
    assert_flat_kinds(&second.lines, &expected);
    let changed = second
        .lines
        .iter()
        .find(|line| line["kind"] == "model_changed")
        .unwrap();
    assert_eq!(
        changed["payload"]["before"],
        json!({"model": "fake/m", "cache_lifetime": "5m", "credential": "work"})
    );
    assert_eq!(
        changed["payload"]["after"],
        json!({"model": "fake/m", "cache_lifetime": "1h", "credential": "home"})
    );
    assert_eq!(changed["payload"]["source"], "driver");
    let built = second
        .lines
        .iter()
        .find(|line| line["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(built["payload"]["reason"], "resume");
    assert_eq!(built["payload"]["credential"], "home");
    let requests = server.requests();
    assert_eq!(
        requests[1].header("authorization"),
        Some(fakes::fingerprint("Bearer home-key").as_str())
    );
}

/// A resume with the recorded label records nothing.
#[test]
fn a_resume_with_the_same_label_records_nothing() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    labels(&setup, "work", &["work", "home"]);
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    let second =
        setup.resume_run_in_workspace(&["ask", "--resume", &id, "--credential", "work", "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    assert_flat_kinds(&second.lines, &ask_kinds(true));
}

/// A resume with a label that names nothing fails before the session, and
/// the log stays byte for byte as it was.
#[test]
fn a_resume_with_an_absent_label_fails_before_the_session() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    labels(&setup, "work", &["work", "home"]);
    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();
    let events = setup.resume_sessions().join(&id).join("events.jsonl");
    let before = fs::read(&events).unwrap();

    let run =
        setup.resume_run_in_workspace(&["ask", "--resume", &id, "--credential", "nope", "two"]);
    assert_pre_session(&run, 1, "credential_missing");
    assert!(run.stderr.contains("home"), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("work"), "stderr: {}", run.stderr);
    assert_eq!(fs::read(&events).unwrap(), before);
}

/// A live resume with a label switches before the prompt's turn: the
/// request carries the new label's key, and the log holds `model_changed`
/// then `preamble_built` before the turn.
#[test]
fn a_live_resume_with_a_new_label_switches_before_the_prompt() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    labels(&setup, "work", &["work", "home"]);
    let id = ::support::mint("s_");
    let workspace = setup.workspace();
    let running = start(
        &setup,
        &[
            "session",
            "--id",
            &id,
            "--workspace",
            workspace.to_str().unwrap(),
        ],
    );
    // The socket is bound before the session's first stdout line, so the
    // line is the signal the socket accepts.
    first_line(setup.deadline, &running.stdout, None);
    let socket = support::Socket::connect(setup.deadline, &setup.home().join("run").join(&id));

    let run =
        setup.resume_run_in_workspace(&["ask", "--resume", &id, "--credential", "home", "hi"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0].header("authorization"),
        Some(fakes::fingerprint("Bearer home-key").as_str())
    );
    let log = fs::read_to_string(setup.resume_sessions().join(&id).join("events.jsonl")).unwrap();
    let log_lines = support::complete_lines(&log);
    assert_expected_kinds(&log_lines, MODEL_SWITCHED_LIVE_SESSION_TURN);

    socket.send(r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#);
    socket.send(r#"{"id":"c_close","command":"close"}"#);
    finish(running);
}

/// A live resume with a label that names nothing is rejected, and no turn
/// starts.
#[test]
fn a_live_resume_with_an_absent_label_is_rejected() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    labels(&setup, "work", &["work", "home"]);
    let id = ::support::mint("s_");
    let workspace = setup.workspace();
    let running = start(
        &setup,
        &[
            "session",
            "--id",
            &id,
            "--workspace",
            workspace.to_str().unwrap(),
        ],
    );
    // The socket is bound before the session's first stdout line, so the
    // line is the signal the socket accepts.
    first_line(setup.deadline, &running.stdout, None);
    let socket = support::Socket::connect(setup.deadline, &setup.home().join("run").join(&id));

    let run =
        setup.resume_run_in_workspace(&["ask", "--resume", &id, "--credential", "nope", "hi"]);
    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    assert_eq!(run.lines.len(), 1, "{:?}", run.lines);
    assert_eq!(
        run.lines[0]["payload"]["error"]["code"],
        "credential_missing"
    );
    let message = run.lines[0]["payload"]["error"]["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("home"), "{message}");
    assert!(message.contains("work"), "{message}");
    assert!(server.requests().is_empty(), "no turn started");
    // Startup is done once `extensions_loaded` prints on stdout: every
    // startup line is in the log by then.
    loop {
        let line = setup
            .deadline
            .recv(&running.stdout)
            .expect("waited until the deadline for extensions_loaded");
        if serde_json::from_str::<Value>(&line).unwrap()["kind"] == "extensions_loaded" {
            break;
        }
    }
    let kinds: Vec<String> = support::complete_lines(
        &fs::read_to_string(setup.resume_sessions().join(&id).join("events.jsonl")).unwrap(),
    )
    .into_iter()
    .map(|line| line["kind"].as_str().unwrap().to_owned())
    .collect();
    assert_eq!(
        kinds,
        ["session_started", "fiber_started", "extensions_loaded"]
            .map(str::to_owned)
            .to_vec(),
    );

    socket.send(r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#);
    socket.send(r#"{"id":"c_close","command":"close"}"#);
    finish(running);
}

#[test]
fn a_resumed_session_declares_delegate_spawn() {
    let setup = Setup::new_with_fa_root();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);

    let first = setup.resume_run_in_workspace(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    let second = setup.resume_run_in_workspace(&["ask", "--resume", &id, "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let names: Vec<_> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"delegate_spawn"), "{names:?}");
    }
}

fn read_call() -> Response {
    stream(&[function_call(
        "c_read",
        "read",
        &json!({"path": "note.txt", "offset": null, "limit": null, "pages": null}),
    )])
}

fn edit_call() -> Response {
    stream(&[function_call(
        "c_edit",
        "edit",
        &json!({"path": "note.txt", "edits": [{"old_text": "v1\n", "new_text": "v2\n"}]}),
    )])
}

fn write_call() -> Response {
    stream(&[function_call(
        "c_write",
        "write",
        &json!({"path": "note.txt", "content": "replaced\n"}),
    )])
}

/// The `tool_call_completed` for the `write` the model called: completions
/// carry no tool name, so the request's `action_id` names it.
fn write_completed(setup: &Setup, id: &str) -> Value {
    let log = fs::read_to_string(setup.resume_sessions().join(id).join("events.jsonl")).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let action = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == "write")
        .unwrap()["action_id"]
        .clone();
    lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
        .unwrap()
        .clone()
}

fn read_completed(setup: &Setup, id: &str) -> Value {
    let log = fs::read_to_string(setup.resume_sessions().join(id).join("events.jsonl")).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let action = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == "read")
        .unwrap()["action_id"]
        .clone();
    lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
        .unwrap()
        .clone()
}

#[test]
fn a_resume_accepts_a_write_of_a_file_the_context_read_and_edited() {
    let setup = Setup::new_with_fa_root();
    fs::write(setup.workspace().join("note.txt"), "v1\n").unwrap();
    let server =
        ProviderServer::start([read_call(), edit_call(), hello(), write_call(), hello()]).unwrap();
    setup.provider(&server);

    let first = setup.resume_run_in_workspace(&["ask", "prepare the note"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert_eq!(
        fs::read(setup.workspace().join("note.txt")).unwrap(),
        b"v2\n"
    );
    let id = first.session_id().to_owned();

    // The read logged the whole file's hash beside its resolved path.
    let completed = read_completed(&setup, &id);
    assert_eq!(completed["payload"]["status"], "completed");
    let resolved = fs::canonicalize(setup.workspace())
        .unwrap()
        .join("note.txt");
    assert_eq!(
        completed["payload"]["details"]["file_seen"]["path"],
        resolved.display().to_string()
    );
    assert!(completed["payload"]["details"]["file_seen"]["hash"].is_u64());

    let second = setup.resume_run_in_workspace(&["ask", "--resume", &id, "replace the note"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    assert_eq!(
        fs::read(setup.workspace().join("note.txt")).unwrap(),
        b"replaced\n"
    );
    let completed = write_completed(&setup, &id);
    assert_eq!(completed["payload"]["status"], "completed", "{completed}");
}

#[test]
fn a_resume_refuses_a_write_when_the_file_changed_while_down() {
    let setup = Setup::new_with_fa_root();
    fs::write(setup.workspace().join("note.txt"), "v1\n").unwrap();
    let server =
        ProviderServer::start([read_call(), edit_call(), hello(), write_call(), hello()]).unwrap();
    setup.provider(&server);

    let first = setup.resume_run_in_workspace(&["ask", "prepare the note"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    fs::write(setup.workspace().join("note.txt"), "outside\n").unwrap();
    let second = setup.resume_run_in_workspace(&["ask", "--resume", &id, "replace the note"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    assert_eq!(
        fs::read(setup.workspace().join("note.txt")).unwrap(),
        b"outside\n"
    );
    let completed = write_completed(&setup, &id);
    assert_eq!(completed["payload"]["status"], "failed", "{completed}");
    assert_eq!(completed["payload"]["error"]["code"], "stale_file");
    assert!(
        completed["payload"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("changed since it was read"),
        "{completed}"
    );
}
