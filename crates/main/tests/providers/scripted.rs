//! Binary-level tests of the built-in `scripted` provider
//! (`docs/model-routing.md`, "The scripted provider"): the built `fiber`
//! runs in its own process group with its own `FIBER_HOME`, a session names
//! `scripted/<path>`, and the script in its workspace answers its requests.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::process::Output;
use std::sync::{Arc, Mutex};

use fakes::ProviderServer;
use serde_json::{Value, json};
use support::{
    HubProc, Run, SessionGuard, Setup, connect_hub, hello, kinds, recv_answer, run_to_exit,
    subscribe, until, until_after, write_json,
};

trait RunExt: Sized {
    fn from_output(output: Output) -> Self;
    fn durable(&self) -> Vec<&str>;
    fn of(&self, kind: &str) -> Vec<&Value>;
    fn scripted_last(&self) -> &Value;
}

impl RunExt for Run {
    fn from_output(output: Output) -> Self {
        let stdout = String::from_utf8(output.stdout).unwrap();
        Self {
            code: output.status.code(),
            lines: stdout
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// The kinds of the durable lines, those carrying `seq`, in order.
    fn durable(&self) -> Vec<&str> {
        self.lines
            .iter()
            .filter(|line| line.get("seq").is_some())
            .map(|line| line["kind"].as_str().unwrap())
            .collect()
    }

    /// Every line of `kind`, in order.
    fn of(&self, kind: &str) -> Vec<&Value> {
        self.lines
            .iter()
            .filter(|line| line["kind"] == kind)
            .collect()
    }

    fn scripted_last(&self) -> &Value {
        self.lines.last().unwrap()
    }
}

/// Writes `script` as `w/<name>`.
fn script(setup: &Setup, name: &str, script: &Value) {
    write_json(&setup.workspace().join(name), script);
}

/// Writes `config.json` as `global` plus `reviewer.model` naming
/// `scripted/r.json`.
fn reviewed_by_script(setup: &Setup, mut global: Value) {
    global["reviewer"] = json!({"model": "scripted/r.json"});
    write_json(&setup.home().join("config.json"), &global);
}

/// `fiber <args>` run from the workspace to its exit.
fn fiber(setup: &Setup, args: &[&str]) -> Run {
    let mut command = setup.fiber(args);
    command.current_dir(setup.workspace());
    Run::from_output(run_to_exit(setup.deadline, "fiber", command))
}

/// Installs `fiber.test/<short>` with entry script `init`.
fn install_lua(setup: &Setup, short: &str, init: &str) {
    let source = setup.root.path().join(format!("ext-{short}"));
    std::fs::create_dir_all(&source).unwrap();
    write_json(
        &source.join("extension.json"),
        &json!({"name": format!("fiber.test/{short}"), "version": "v2.0.0",
            "fiber": "0.1.0", "api": 1}),
    );
    std::fs::write(source.join("init.lua"), init).unwrap();
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.1.0",
        None,
    );
}

/// `fiber ask --model scripted/s.json hi`.
fn ask(setup: &Setup) -> Run {
    fiber(setup, &["ask", "--model", "scripted/s.json", "hi"])
}

const COUNT_DOC: &str = r#"`docs/testing.md`, "Event streams": - the event kinds as a set with counts, so a duplicated or missing event fails"#;

const TEXT_TURN_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
];
const TEXT_TURN_END: &[&str] = &[
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];

/// The resumed form of a text turn: no `session_started` and no
/// `opening_message`.
const RESUMED_TURN_START: &[&str] = &[
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const RESUMED_TURN_END: &[&str] = &["fiber_exited"];

/// The hub stream's start-turn kinds, without retry lines or `clients`.
const SCRIPTED_START_KINDS_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "text_completed",
];
const SCRIPTED_START_KINDS_END: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];

const DURABLE_TOOL_TURN_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
];
const DURABLE_TOOL_TURN_END: &[&str] = &[
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];

const REVIEWED_COMPACTION_LOG_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
];
const REVIEWED_COMPACTION_LOG_MIDDLE: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "usage_recorded",
    "compaction_started",
    "assistant_message_started",
];
const REVIEWED_COMPACTION_LOG_END: &[&str] = &[
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "compaction_completed",
    "opening_message",
    "usage_recorded",
    "reviewer_kept",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
];
const REVIEWED_COMPACTION_LOG_TAIL: &[&str] = &[
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];

/// Checks only documented session-order positions.
#[track_caller]
fn assert_session_order(kinds: &[impl AsRef<str>]) {
    let position = |kind: &str| kinds.iter().position(|actual| actual.as_ref() == kind);
    let session_started = position("session_started");
    if let Some(session_started) = session_started {
        assert_eq!(
            session_started, 0,
            "`session_started` must be first (`docs/events.md`, \"`session_started`\")"
        );
    }
    if let Some(fiber_exited) = position("fiber_exited") {
        assert_eq!(
            fiber_exited,
            kinds.len() - 1,
            r#"`fiber_exited` must be last (`docs/events.md`, "`fiber_exited`")"#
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
                    "`{kind}` must precede `preamble_built` (`docs/events.md`, \"`preamble_built`\")"
                );
            }
        }
    }
}

#[test]
fn session_order_asserts_documented_positions() {
    assert_session_order(&[
        "session_started",
        "fiber_started",
        "preamble_built",
        "fiber_exited",
    ]);
    for invalid in [
        vec![
            "fiber_started",
            "session_started",
            "preamble_built",
            "fiber_exited",
        ],
        vec![
            "session_started",
            "fiber_started",
            "preamble_built",
            "fiber_exited",
            "turn_completed",
        ],
        vec![
            "preamble_built",
            "session_started",
            "fiber_started",
            "fiber_exited",
        ],
        vec![
            "session_started",
            "preamble_built",
            "fiber_started",
            "fiber_exited",
        ],
    ] {
        assert!(std::panic::catch_unwind(|| assert_session_order(&invalid)).is_err());
    }
}

/// The `sessions` directory of the workspace's project.
fn sessions(setup: &Setup) -> std::path::PathBuf {
    let workspace = std::fs::canonicalize(setup.workspace()).unwrap();
    let key = log::project_key(&workspace);
    setup.home().join("projects").join(key).join("sessions")
}

/// The session `run` started.
fn session_id(run: &Run) -> &str {
    run.of("session_started")[0]["session_id"].as_str().unwrap()
}

/// The session's `events.jsonl` lines.
fn log_lines(setup: &Setup, id: &str) -> Vec<Value> {
    std::fs::read_to_string(sessions(setup).join(id).join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The kinds of the session's `events.jsonl`, in order.
fn log_kinds(setup: &Setup, id: &str) -> Vec<String> {
    support::kinds(&log_lines(setup, id))
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// [`kinds`] without `clients`, after checking `lines` hold exactly one.
/// The hub sends a `start`'s first prompt once the requester's `full`
/// `subscribe` is accepted or 1 second after its answer, whichever comes
/// first (`docs/invocation.md`, "What the hub speaks"), so on a loaded
/// machine the ephemeral `clients` line can fall after the loop's first
/// lines: only its presence is pinned, not its position.
fn kinds_with_one_clients_line(lines: &[Value]) -> Vec<&str> {
    // One `clients` line per attach is fixed (`docs/testing.md`, "Event
    // streams"), so the count is pinned against the raw lines.
    let clients = lines
        .iter()
        .filter(|line| line["kind"] == "clients")
        .count();
    assert_eq!(clients, 1, "{lines:?}");
    kinds(lines)
}

#[test]
fn ordered_projection_preserves_the_raw_single_attach_count() {
    for count in 0..=2 {
        let mut lines = support::expected(&[
            "fiber_started",
            "session_status",
            "attention",
            "date_changed",
            "fiber_exited",
        ]);
        lines.extend(support::expected(&vec!["clients"; count]));
        let result = std::panic::catch_unwind(|| kinds_with_one_clients_line(&lines));
        if count == 1 {
            assert_eq!(result.unwrap(), ["fiber_started", "fiber_exited"]);
        } else {
            assert!(result.is_err(), "accepted {count} attaches");
        }
    }
}

/// A two-step script answering one line of text per request.
fn two_steps() -> Value {
    json!({"steps": [{"text": "One."}, {"text": "Two."}]})
}

#[test]
fn a_scripted_text_step_answers_with_no_provider_installed() {
    let setup = Setup::new();
    script(
        &setup,
        "s.json",
        &json!({"steps": [{"text": ["Hel", "lo."], "usage": {"input": 12, "output": 2}}]}),
    );
    let run = ask(&setup);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let durable = run.durable();
    let expected = [TEXT_TURN_START, TEXT_TURN_END].concat();
    support::assert_kinds_multiset(&durable, &expected, &[], None, COUNT_DOC);
    assert_session_order(&durable);
    assert_eq!(run.of("text_completed")[0]["payload"]["text"], "Hello.");
    let usage = &run.of("usage_recorded")[0]["payload"];
    assert_eq!(usage["model"], "scripted/s.json");
    assert_eq!(usage["cost"], Value::Null);
    assert_eq!(run.of("assistant_message_delta").len(), 2);
}

#[test]
fn a_tool_call_step_runs_the_tool_and_the_next_request_takes_the_next_step() {
    let setup = Setup::new();
    std::fs::write(setup.workspace().join("notes.md"), "The note.\n").unwrap();
    script(
        &setup,
        "s.json",
        &json!({"steps": [
            {"tool_calls": [{"name": "read", "arguments": {"path": "notes.md"}}]},
            {"text": "Done."}
        ]}),
    );
    let run = ask(&setup);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let completed = run.of("tool_call_completed");
    assert_eq!(completed.len(), 1);
    assert!(
        completed[0].to_string().contains("The note."),
        "{}",
        completed[0]
    );
    assert_eq!(run.of("usage_recorded").len(), 2);
    assert_eq!(run.of("text_completed")[0]["payload"]["text"], "Done.");
}

/// A read-only `sed` with stderr discarded takes the permission fast path:
/// no reviewer call, so every usage names the session script and no
/// `permission_resolved` is decided by a reviewer.
#[test]
fn a_sed_read_with_stderr_discarded_takes_the_fast_path_with_no_reviewer_call() {
    let setup = Setup::new();
    let notes: String = (1..=7).map(|n| format!("line {n}\n")).collect();
    std::fs::write(setup.workspace().join("notes.md"), notes).unwrap();
    script(
        &setup,
        "s.json",
        &json!({"steps": [
            {"tool_calls": [{"name": "shell", "arguments": {"command": "sed -n '1,5p' notes.md 2>/dev/null"}}]},
            {"text": "Done."}
        ]}),
    );
    script(&setup, "r.json", &json!({"steps": []}));
    reviewed_by_script(&setup, json!({}));
    let run = ask(&setup);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let completed = run.of("tool_call_completed");
    assert_eq!(completed.len(), 1);
    let payload = completed[0].to_string();
    assert!(payload.contains("line 5"), "{payload}");
    assert!(!payload.contains("line 6"), "{payload}");
    let models: Vec<&str> = run
        .of("usage_recorded")
        .iter()
        .map(|line| line["payload"]["model"].as_str().unwrap())
        .collect();
    assert_eq!(models, ["scripted/s.json", "scripted/s.json"]);
    for resolved in run.of("permission_resolved") {
        assert_ne!(resolved["payload"]["decided_by"], "reviewer", "{resolved}");
    }
    let durable = run.durable();
    assert!(!durable.contains(&"permission_requested"), "{durable:?}");
    assert!(!durable.contains(&"permission_resolved"), "{durable:?}");
    let expected = [DURABLE_TOOL_TURN_START, DURABLE_TOOL_TURN_END].concat();
    support::assert_kinds_multiset(&durable, &expected, &[], None, COUNT_DOC);
    assert_session_order(&durable);
    assert_eq!(
        run.of("text_completed").last().unwrap()["payload"]["text"],
        "Done."
    );
}

/// A read-only `cd` with output discarded takes the permission fast path:
/// the later paths resolve past the join, so no reviewer call names them,
/// and the run still reads the joined file.
#[test]
fn a_cd_read_with_stderr_discarded_takes_the_fast_path_with_no_reviewer_call() {
    let setup = Setup::new();
    std::fs::create_dir(setup.workspace().join("sub")).unwrap();
    std::fs::write(setup.workspace().join("sub").join("n.md"), "The note.\n").unwrap();
    script(
        &setup,
        "s.json",
        &json!({"steps": [
            {"tool_calls": [{"name": "shell", "arguments": {"command": "cd sub && cat n.md 2>/dev/null"}}]},
            {"text": "Done."}
        ]}),
    );
    script(&setup, "r.json", &json!({"steps": []}));
    reviewed_by_script(&setup, json!({}));
    let run = ask(&setup);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let completed = run.of("tool_call_completed");
    let payload = completed
        .first()
        .expect("the tool call completed")
        .to_string();
    assert!(payload.contains("The note."), "{payload}");
    for resolved in run.of("permission_resolved") {
        assert_ne!(resolved["payload"]["decided_by"], "reviewer", "{resolved}");
    }
    let durable = run.durable();
    assert!(!durable.contains(&"permission_requested"), "{durable:?}");
    assert!(!durable.contains(&"permission_resolved"), "{durable:?}");
}

#[test]
fn an_exhausted_script_fails_the_turn_invalid_request() {
    let setup = Setup::new();
    script(
        &setup,
        "s.json",
        &json!({"steps": [{"tool_calls": [{"name": "read", "arguments": {"path": "x.md"}}]}]}),
    );
    let run = ask(&setup);
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    let error = &run.scripted_last()["payload"]["error"];
    assert_eq!(error["code"], "invalid_request");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("s.json"), "{message}");
    assert!(message.contains("request 2"), "{message}");
}

#[test]
fn a_missing_script_fails_before_any_session() {
    let setup = Setup::new();
    let run = ask(&setup);
    assert_eq!(run.code, Some(1));
    assert_eq!(run.lines.len(), 1, "{:?}", run.lines);
    let error = &run.scripted_last()["payload"]["error"];
    assert_eq!(error["code"], "io_failed");
    assert!(error["message"].as_str().unwrap().contains("s.json"));
    assert!(!setup.home().join("projects").exists());
}

#[test]
fn a_malformed_script_fails_config_invalid_naming_the_step() {
    let setup = Setup::new();
    script(
        &setup,
        "s.json",
        &json!({"steps": [{"text": "a"}, {"text": "b", "colour": "red"}]}),
    );
    let run = ask(&setup);
    assert_eq!(run.code, Some(1));
    assert_eq!(run.lines.len(), 1, "{:?}", run.lines);
    let error = &run.scripted_last()["payload"]["error"];
    assert_eq!(error["code"], "config_invalid");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("step 2"), "{message}");
    assert!(message.contains("`colour`"), "{message}");
    assert!(!setup.home().join("projects").exists());
}

#[test]
fn fiber_models_never_lists_the_scripted_provider() {
    let setup = Setup::new();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    script(&setup, "s.json", &json!({"steps": [{"text": "a"}]}));
    let run = fiber(&setup, &["models", "--json"]);
    let listed = run
        .lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(listed.contains("fake/m"), "{listed}\n{}", run.stderr);
    assert!(!listed.contains("scripted"), "{listed}");
}

/// A `shell` call goes to the reviewer (`docs/permissions.md`, "Fast
/// paths"), whose own script answers it with its own steps.
#[test]
fn a_scripted_reviewer_answers_from_its_own_script() {
    let setup = Setup::new();
    script(
        &setup,
        "s.json",
        &json!({"steps": [
            {"tool_calls": [{"name": "shell", "arguments": {"command": "touch made && echo ran"}}]},
            {"text": "Done."}
        ]}),
    );
    script(&setup, "r.json", &json!({"steps": [{"text": "allow"}]}));
    reviewed_by_script(&setup, json!({}));
    let run = ask(&setup);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(setup.workspace().join("made").exists());
    let models: Vec<&str> = run
        .of("usage_recorded")
        .iter()
        .map(|line| line["payload"]["model"].as_str().unwrap())
        .collect();
    assert_eq!(
        models,
        ["scripted/s.json", "scripted/r.json", "scripted/s.json"]
    );
    assert_eq!(
        run.of("text_completed").last().unwrap()["payload"]["text"],
        "Done."
    );
}

/// An exhausted reviewer script is a reviewer failure: the call escalates,
/// and with no answer possible under `fiber ask` it is refused
/// (`docs/permissions.md`, "Headless"), while the session's own steps
/// still serve its turn.
#[test]
fn an_empty_reviewer_script_refuses_the_call_and_the_session_keeps_its_steps() {
    let setup = Setup::new();
    script(
        &setup,
        "s.json",
        &json!({"steps": [
            {"tool_calls": [{"name": "shell", "arguments": {"command": "touch made && echo ran"}}]},
            {"text": "Done."}
        ]}),
    );
    script(&setup, "r.json", &json!({"steps": []}));
    reviewed_by_script(&setup, json!({}));
    let run = ask(&setup);
    let resolved = run.of("permission_resolved");
    assert_eq!(resolved.len(), 1, "{:?}", run.durable());
    let payload = &resolved[0]["payload"];
    assert_eq!(payload["decision"], "deny", "{payload}");
    assert_eq!(payload["decided_by"], "reviewer", "{payload}");
    assert_eq!(payload["reviewer"]["model"], "scripted/r.json", "{payload}");
    assert!(
        payload.to_string().contains("request 1"),
        "the reviewer's failure names its script's request: {payload}"
    );
    assert!(
        !setup.workspace().join("made").exists(),
        "the refused call ran"
    );
    assert_eq!(
        run.of("text_completed").last().unwrap()["payload"]["text"],
        "Done."
    );
    assert_eq!(run.of("turn_completed").len(), 1);
}

/// A session on an installed provider reviewed by a scripted model: startup
/// reads no credential for `scripted`, and the fake server sees only the
/// session's requests.
#[test]
fn a_vendor_session_with_a_scripted_reviewer_reads_no_scripted_credential() {
    let setup = Setup::new();
    let shell = support::stream(&[json!({"type": "response.output_item.done", "item": {
        "type": "function_call", "call_id": "c1", "name": "shell",
        "arguments": "{\"command\":\"touch made && echo ran\"}"
    }})]);
    let server = ProviderServer::start([shell, hello()]).unwrap();
    setup.provider(&server);
    script(&setup, "r.json", &json!({"steps": [{"text": "allow"}]}));
    reviewed_by_script(&setup, json!({"model": "fake/m"}));
    let request_mark = server.mark();
    let run = fiber(&setup, &["ask", "hi"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(server.requests_since(&request_mark).len(), 2);
    let models: Vec<&str> = run
        .of("usage_recorded")
        .iter()
        .map(|line| line["payload"]["model"].as_str().unwrap())
        .collect();
    assert_eq!(models, ["fake/m", "scripted/r.json", "fake/m"]);
    assert!(
        run.of("tool_call_completed")[0].to_string().contains("ran"),
        "{:?}",
        run.of("tool_call_completed")
    );
}

#[test]
fn a_scripted_session_records_no_credential_label() {
    let setup = Setup::new();
    script(&setup, "s.json", &json!({"steps": [{"text": "Hi."}]}));
    let run = ask(&setup);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let durable = run.durable();
    let expected = [TEXT_TURN_START, TEXT_TURN_END].concat();
    support::assert_kinds_multiset(&durable, &expected, &[], None, COUNT_DOC);
    assert_session_order(&durable);
    let built = run.of("preamble_built");
    assert_eq!(built.len(), 1, "{:?}", run.durable());
    assert!(
        built[0].get("payload").unwrap().get("credential").is_none(),
        "{}",
        built[0]
    );
}

#[test]
fn a_scripted_session_ignores_a_configured_label() {
    let setup = Setup::new();
    script(&setup, "s.json", &json!({"steps": [{"text": "Hi."}]}));
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json", "providers": {"scripted": {"credential": "work"}}}),
    );
    let run = fiber(&setup, &["ask", "hi"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let durable = run.durable();
    let expected = [TEXT_TURN_START, TEXT_TURN_END].concat();
    support::assert_kinds_multiset(&durable, &expected, &[], None, COUNT_DOC);
    assert_session_order(&durable);
    let built = run.of("preamble_built");
    assert_eq!(built.len(), 1, "{:?}", run.durable());
    assert!(
        built[0].get("payload").unwrap().get("credential").is_none(),
        "{}",
        built[0]
    );
}

#[test]
fn a_scripted_resume_with_a_label_fails_credential_missing_before_the_session() {
    let setup = Setup::new();
    script(&setup, "s.json", &two_steps());
    let first = fiber(&setup, &["ask", "--model", "scripted/s.json", "one"]);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let durable = first.durable();
    let expected = [TEXT_TURN_START, TEXT_TURN_END].concat();
    support::assert_kinds_multiset(&durable, &expected, &[], None, COUNT_DOC);
    assert_session_order(&durable);
    let id = session_id(&first).to_owned();
    let events = sessions(&setup).join(&id).join("events.jsonl");
    let before = std::fs::read(&events).unwrap();

    let run = fiber(
        &setup,
        &["ask", "--resume", &id, "--credential", "x", "two"],
    );
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert_eq!(run.lines.len(), 1, "{:?}", run.lines);
    assert_eq!(
        run.lines
            .iter()
            .map(|line| line["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["fiber_exited"]
    );
    let error = &run.scripted_last()["payload"]["error"];
    assert_eq!(error["code"], "credential_missing");
    let message = error["message"].as_str().unwrap();
    assert!(message.ends_with("are: none"), "{message}");
    assert_eq!(std::fs::read(&events).unwrap(), before);
}

#[test]
fn a_scripted_resume_without_a_label_records_none() {
    let setup = Setup::new();
    script(&setup, "s.json", &two_steps());
    let first = fiber(&setup, &["ask", "--model", "scripted/s.json", "one"]);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let id = session_id(&first).to_owned();

    let second = fiber(&setup, &["ask", "--resume", &id, "two"]);
    assert_eq!(second.code, Some(0), "{}", second.stderr);
    let durable = second.durable();
    let expected = [RESUMED_TURN_START, RESUMED_TURN_END].concat();
    support::assert_kinds_multiset(&durable, &expected, &[], None, COUNT_DOC);
    assert_session_order(&durable);
    let built = second.of("preamble_built");
    assert_eq!(built.len(), 1, "{:?}", second.durable());
    assert!(
        built[0].get("payload").unwrap().get("credential").is_none(),
        "{}",
        built[0]
    );
}

#[test]
fn a_scripted_log_with_a_recorded_label_still_resumes() {
    let setup = Setup::new();
    script(&setup, "s.json", &two_steps());
    let first = fiber(&setup, &["ask", "--model", "scripted/s.json", "one"]);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let id = session_id(&first).to_owned();
    let events = sessions(&setup).join(&id).join("events.jsonl");
    let text = std::fs::read_to_string(&events).unwrap();
    let rewritten: Vec<String> = text
        .lines()
        .map(|line| {
            let mut value: Value = serde_json::from_str(line).unwrap();
            if value["kind"] == "preamble_built" {
                value["payload"]["credential"] = json!("default");
            }
            serde_json::to_string(&value).unwrap()
        })
        .collect();
    std::fs::write(&events, rewritten.join("\n") + "\n").unwrap();

    let second = fiber(&setup, &["ask", "--resume", &id, "two"]);
    assert_eq!(second.code, Some(0), "{}", second.stderr);
    let mut expected = vec!["fiber_started", "extensions_loaded", "model_changed"];
    expected.extend(RESUMED_TURN_START[2..].iter().copied());
    expected.extend(RESUMED_TURN_END.iter().copied());
    let durable = second.durable();
    support::assert_kinds_multiset(&durable, &expected, &[], None, COUNT_DOC);
    assert_session_order(&durable);
    let built = second.of("preamble_built");
    assert_eq!(built.len(), 1, "{:?}", second.durable());
    assert!(
        built[0].get("payload").unwrap().get("credential").is_none(),
        "{}",
        built[0]
    );
    let changed = second.of("model_changed");
    assert_eq!(changed.len(), 1, "{:?}", second.durable());
    assert_eq!(changed[0]["payload"]["before"]["credential"], "default");
    assert!(
        changed[0]["payload"]["after"].get("credential").is_none(),
        "{}",
        changed[0]
    );
}

#[test]
fn a_delegate_starts_with_a_bare_scripted_role_target() {
    let setup = Setup::new();
    script(
        &setup,
        "s.json",
        &json!({"steps": [
            {"tool_calls": [{"name": "delegate_spawn", "arguments": {
                "description": "child", "prompt": "say hello", "model": "child"
            }}]},
            {"text": "Parent done."},
            {"text": "Parent done."},
            {"text": "Parent done."}
        ]}),
    );
    script(&setup, "r.json", &json!({"steps": [{"text": "allow"}]}));
    script(
        &setup,
        "child.json",
        &json!({"steps": [{"text": "Child done."}]}),
    );
    reviewed_by_script(
        &setup,
        json!({"model": "scripted/s.json", "roles": {"child": "scripted/child.json"}}),
    );
    write_json(
        &setup.home().join("rules"),
        &json!({"decision": "allow", "tool": "delegate_spawn", "prefix": ""}),
    );

    let run = ask(&setup);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        run.of("delegate_started")
            .iter()
            .any(|line| { line["payload"]["model"] == "fiber:scripted/child.json" }),
        "lines: {:?}",
        run.lines
    );
}

#[test]
fn the_credential_command_on_a_scripted_session_is_rejected() {
    let setup = Setup::new();
    script(&setup, "s.json", &two_steps());
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json"}),
    );
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    client.send(
        &json!({
            "id": "c_start",
            "command": "start",
            "args": {"workspace": workspace, "content": [{"type": "text", "text": "hi"}]},
        })
        .to_string(),
    );
    let started = recv_answer(&client, "c_start", "the start acknowledgement");
    assert_eq!(started["kind"], "command_accepted", "{started}");
    let id = started["payload"]["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sub = subscribe(&client, &id);
    let mut stream = until(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    let actual = kinds_with_one_clients_line(&stream);
    let expected = [SCRIPTED_START_KINDS_START, SCRIPTED_START_KINDS_END].concat();
    support::assert_kinds_multiset(&actual, &expected, &[], None, COUNT_DOC);
    assert_session_order(&actual);

    client.send(
        &json!({"id": "c_cred", "session_id": id, "command": "credential", "args": {"label": "x"}})
            .to_string(),
    );
    // Stop on any reply to `c_cred`, then assert it is the rejection:
    // in red the reply is `command_accepted`, and failing on it at once
    // keeps no run waiting the shared budget for a rejection that never
    // arrives.
    let waited = until(&client, "the credential rejection", |line| {
        (line["kind"] == "command_accepted" || line["kind"] == "command_rejected")
            && line["payload"]["command_id"] == "c_cred"
    });
    // `session_status` is an observer-thread line, and `attention` derives
    // from it; neither is pinned (as `kinds` filters them): drop them, then
    // exactly the reply remains.
    let rejected: Vec<Value> = waited
        .into_iter()
        .filter(|line| line["kind"] != "session_status" && line["kind"] != "attention")
        .collect();
    assert_eq!(rejected.len(), 1, "{rejected:?}");
    assert_eq!(rejected[0]["kind"], "command_rejected", "{rejected:?}");
    assert_eq!(rejected[0]["payload"]["code"], "credential_missing");
    let message = rejected[0]["payload"]["message"].as_str().unwrap();
    assert!(message.ends_with("are: none"), "{message}");
    stream.extend(rejected);

    client.send(&json!({"id": "c_close", "session_id": id, "command": "close"}).to_string());
    let tail = until_after(&client, &sub, "fiber_exited", |line| {
        line["kind"] == "fiber_exited"
    });
    stream.extend(tail);
    let mut expected: Vec<&str> = SCRIPTED_START_KINDS_START.to_vec();
    expected.extend(SCRIPTED_START_KINDS_END);
    expected.push("command_rejected");
    expected.extend(["command_accepted", "fiber_exited"]);
    let actual = kinds_with_one_clients_line(&stream);
    support::assert_kinds_multiset(&actual, &expected, &[], None, COUNT_DOC);
    assert_session_order(&actual);

    guard.wait_gone();
    drop(client);
    hub.lock()
        .unwrap()
        .take()
        .expect("the hub ran")
        .kill_and_wait();
    let kinds = log_kinds(&setup, &id);
    let expected = [TEXT_TURN_START, TEXT_TURN_END].concat();
    support::assert_kinds_multiset(&kinds, &expected, &[], None, COUNT_DOC);
    assert_session_order(&kinds);
}

#[test]
fn a_live_scripted_resume_with_a_label_is_rejected() {
    let setup = Setup::new();
    script(&setup, "s.json", &two_steps());
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json"}),
    );
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    client.send(
        &json!({
            "id": "c_start",
            "command": "start",
            "args": {"workspace": workspace, "content": [{"type": "text", "text": "hi"}]},
        })
        .to_string(),
    );
    let started = recv_answer(&client, "c_start", "the start acknowledgement");
    assert_eq!(started["kind"], "command_accepted", "{started}");
    let id = started["payload"]["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sub = subscribe(&client, &id);
    let stream = until(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    let actual = kinds_with_one_clients_line(&stream);
    let expected = [SCRIPTED_START_KINDS_START, SCRIPTED_START_KINDS_END].concat();
    support::assert_kinds_multiset(&actual, &expected, &[], None, COUNT_DOC);
    assert_session_order(&actual);

    let run = fiber(&setup, &["ask", "--resume", &id, "--credential", "x", "hi"]);
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert_eq!(run.lines.len(), 1, "{:?}", run.lines);
    assert_eq!(run.lines[0]["kind"], "fiber_exited");
    let error = &run.lines[0]["payload"]["error"];
    assert_eq!(error["code"], "credential_missing");
    let message = error["message"].as_str().unwrap();
    assert!(message.ends_with("are: none"), "{message}");

    client.send(&json!({"id": "c_close", "session_id": id, "command": "close"}).to_string());
    let _tail = until_after(&client, &sub, "fiber_exited", |line| {
        line["kind"] == "fiber_exited"
    });
    guard.wait_gone();
    drop(client);
    hub.lock()
        .unwrap()
        .take()
        .expect("the hub ran")
        .kill_and_wait();
    let kinds = log_kinds(&setup, &id);
    let expected = [TEXT_TURN_START, TEXT_TURN_END].concat();
    support::assert_kinds_multiset(&kinds, &expected, &[], None, COUNT_DOC);
    assert_session_order(&kinds);
}

/// A reviewed shell call that reaches stage 2, then an automatic compaction,
/// with an extension loaded throughout: the saved log holds exactly three
/// reviewer `usage_recorded` lines, and no other line carries `reviewer`.
/// The extension's `after_tool` hook also makes one `host.model` call, so
/// the log holds one more `usage_recorded` naming the tag extension, and
/// the extension's `before_model_call` hook runs for the session's own
/// calls only. The exclusion is asserted over every usage line in the log.
#[test]
fn a_reviewed_call_then_a_compaction_marks_only_the_reviewer_lines() {
    let setup = Setup::new();
    install_lua(
        &setup,
        "tag",
        "fiber.hook(\"before_model_call\", { timeout = 10000, on_failure = \"non-blocking\",\n\
           run = function(call) host.log(\"checking\") return nil end })\n\
         fiber.hook(\"after_tool\", { timeout = 10000, on_failure = \"non-blocking\",\n\
           run = function(call) host.log(\"seen\")\n\
             local ok, reply = pcall(host.model, { model = \"scripted/e.json\",\n\
               messages = { { role = \"user\", content = \"hi\" } }, max_tokens = 16 })\n\
             host.log(ok and \"model-ok\" or \"model-failed\") end })\n",
    );
    script(
        &setup,
        "s.json",
        // The session's own steps: the tool call, then the compaction note.
        // The extension's `host.model` call connects its own scripted
        // provider for `e.json` below, so it takes no step of this script.
        &json!({"steps": [
            {"tool_calls": [{"name": "shell", "arguments": {"command": "touch made && echo ran"}}],
             "usage": {"input": 1200, "output": 10}},
            {"text": "Compacting."},
            {"text": "Done."}
        ]}),
    );
    script(
        &setup,
        "e.json",
        // The extension's `host.model` call names this model: the reach
        // connects a provider reading this script from its first step.
        &json!({"steps": [
            {"text": "ext", "usage": {"input": 7, "output": 3}},
        ]}),
    );
    script(
        &setup,
        "r.json",
        &json!({"steps": [
            {"text": "check"},
            {"text": "fine\nallow"},
            {"text": "1"}
        ]}),
    );
    reviewed_by_script(
        &setup,
        // The `roles` entry registers `scripted/e.json` for the hook's
        // `host.model` call; no delegate runs, so it stays inert.
        json!({"model": "scripted/s.json", "compaction": {"tokens": 1000},
               "roles": {"ext": "fiber:scripted/e.json"}}),
    );
    let run = ask(&setup);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    // The stage-2 allow ran the call, and the extension's hook saw it.
    assert!(setup.workspace().join("made").exists());
    let seen: Vec<&Value> = run
        .of("extension_log")
        .into_iter()
        .filter(|line| {
            line["payload"]["extension"] == "fiber.test/tag" && line["payload"]["message"] == "seen"
        })
        .collect();
    assert_eq!(seen.len(), 1, "{:?}", run.of("extension_log"));
    assert_eq!(
        run.of("compaction_completed")[0]["payload"]["outcome"],
        "completed"
    );

    let id = session_id(&run).to_owned();
    let log = log_lines(&setup, &id);
    // The whole log's kinds with counts; only its documented session boundaries are ordered.
    let actual = log_kinds(&setup, &id);
    let expected = [
        REVIEWED_COMPACTION_LOG_START,
        REVIEWED_COMPACTION_LOG_MIDDLE,
        REVIEWED_COMPACTION_LOG_END,
        REVIEWED_COMPACTION_LOG_TAIL,
    ]
    .concat();
    support::assert_kinds_multiset(&actual, &expected, &[], None, COUNT_DOC);
    assert_session_order(&actual);
    let usages: Vec<&Value> = log
        .iter()
        .filter(|line| line["kind"] == "usage_recorded")
        .collect();
    // The reviewed call, decided at stage 2.
    let resolved = log
        .iter()
        .find(|line| {
            line["kind"] == "permission_resolved" && line["payload"]["reviewer"]["stage"] == 2
        })
        .unwrap();
    assert_eq!(resolved["payload"]["decision"], "allow");
    let call = resolved.get("action_id").unwrap().clone();
    // Exactly the reviewer's three calls carry `reviewer`.
    let review: Vec<&&Value> = usages
        .iter()
        .filter(|line| line["payload"]["model"] == "scripted/r.json")
        .collect();
    assert_eq!(review.len(), 3);
    let stage = |purpose: &str| {
        review
            .iter()
            .find(|line| line["payload"]["reviewer"]["purpose"] == purpose)
            .unwrap()
    };
    for purpose in ["stage_1", "stage_2"] {
        let line = stage(purpose);
        assert_eq!(
            line["payload"]["reviewer"],
            json!({"purpose": purpose, "action_id": call}),
            "{line}"
        );
        assert!(line.get("action_id").is_none(), "{line}");
    }
    let compaction = stage("compaction");
    assert_eq!(
        compaction["payload"]["reviewer"],
        json!({"purpose": "compaction"})
    );
    assert!(compaction.get("action_id").is_none(), "{compaction}");
    // Nothing else does: neither the session's own calls nor any other
    // line in the log.
    for line in &usages {
        if line["payload"]["model"] != "scripted/r.json" {
            assert!(line["payload"].get("reviewer").is_none(), "{line}");
        }
    }
    // The extension's own model call: exactly one usage line names the
    // tag extension, with the model it named and no reviewer.
    let tagged: Vec<&&Value> = usages
        .iter()
        .filter(|line| line["payload"].get("extension").is_some())
        .collect();
    assert_eq!(tagged.len(), 1, "{usages:?}");
    assert_eq!(tagged[0]["payload"]["extension"], "fiber.test/tag");
    assert_eq!(tagged[0]["payload"]["model"], "scripted/e.json");
    assert!(
        tagged[0]["payload"].get("reviewer").is_none(),
        "{}",
        tagged[0]
    );
    // The session usage total includes the extension line's tokens: the
    // usage `fiber_exited` reports equals the sum over every line.
    let exited = log
        .iter()
        .find(|line| line["kind"] == "fiber_exited")
        .unwrap();
    let mut input = 0;
    let mut output = 0;
    for line in &usages {
        input += line["payload"]["tokens"]["input"].as_u64().unwrap();
        output += line["payload"]["tokens"]["output"].as_u64().unwrap();
    }
    assert_eq!(
        exited["payload"]["usage"]["tokens"],
        json!({"input": input, "cache_read": 0, "cache_write": {}, "output": output}),
        "{usages:?}"
    );
    assert!(exited["payload"]["usage"]["cost"].is_null(), "{exited}");
    // The extension's `before_model_call` hook ran for the session's step
    // sends only: the tool call and the final text. The compaction note sends
    // through `request_note`, which never consults the hooks, and the
    // extension's own call never reaches them either, so neither has a
    // `checking` line.
    let checking = run
        .of("extension_log")
        .into_iter()
        .filter(|line| {
            line["payload"]["extension"] == "fiber.test/tag"
                && line["payload"]["message"] == "checking"
        })
        .count();
    assert_eq!(checking, 2);
    // The extension's own call succeeded inside the hook.
    let model_ok = run
        .of("extension_log")
        .into_iter()
        .filter(|line| line["payload"]["message"] == "model-ok")
        .count();
    assert_eq!(model_ok, 1);
}
