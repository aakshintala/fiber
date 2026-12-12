//! Binary-level tests that bare `fiber --model`/`-c` open the terminal
//! and ride each hub `start` in `overrides`, while any subcommand keeps
//! them a usage error (`docs/invocation.md`, "Commands and flags").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::write_json;

const OVERRIDE_SESSION_START_KINDS: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
];
const OVERRIDE_FAILED_ATTEMPT_KINDS: &[&str] = &[
    "turn_started",
    "step_started",
    "assistant_message_started",
    "usage_recorded",
    "assistant_message_completed",
];
const OVERRIDE_RETRY_REPLY_KINDS: &[&str] = &[
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const ASSISTANT_REPLY_ORDER_DOC: &str = r#"`docs/events.md`, "`assistant_message_completed`": A reply's items are logged in the order the model produced them: its `text_completed`, `reasoning_completed` and `tool_call_requested` lines follow its `assistant_message_started` in that order, and its `assistant_message_completed` closes it."#;

/// Installs a provider `fake` with model `m` on `openai-responses` at the
/// fake server, with no model configured and no retry in the file: the
/// run's `--model` is the session's only model, and its `-c` is the only
/// retry layer. The hub idles out 200 ms after its last client leaves,
/// so no hub lingers.
fn provider_without_model(setup: &support::Setup, server: &ProviderServer) {
    let source = setup.root.path().join("src");
    write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    write_json(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [{"id": "m", "protocol": "openai-responses", "base_url": format!("{}/v1", server.url()), "context_window": 100000}]
        }),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    write_json(
        &setup.home().join("config.json"),
        &json!({"hub": {"idle_exit_ms": 200}, "retry": {
            "attempts": 0, "initial_delay_ms": 0, "max_delay_ms": 0,
        }}),
    );
}

/// Spawns `fiber` with `args` on a `cols` by `rows` terminal through the
/// shared driver, with the fake key in the child's environment.
fn terminal(setup: &support::Setup, cols: u16, rows: u16, args: &[&str]) -> support::pty::Run {
    support::pty::Run::spawn(
        setup,
        cols,
        rows,
        args,
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    )
}

/// The project's sessions directory, through the canonical workspace,
/// as the project key names it.
fn sessions(setup: &support::Setup) -> std::path::PathBuf {
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let key = log::project_key(&workspace);
    setup.home().join("projects").join(key).join("sessions")
}

/// Every event line of the one session in [`sessions`], in order.
fn session_events(setup: &support::Setup) -> Vec<Value> {
    let mut ids: Vec<String> = fs::read_dir(sessions(setup))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(ids.len(), 1, "one session");
    let log = sessions(setup)
        .join(ids.pop().unwrap())
        .join("events.jsonl");
    let text = fs::read_to_string(&log).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn bare_fiber_with_model_and_dash_c_starts_each_session_with_both_overrides() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([Response::status(503, "{}"), support::hello()]).unwrap();
    provider_without_model(&setup, &server);
    let mut run = terminal(
        &setup,
        120,
        32,
        &["--model", "fake/m", "-c", "retry.attempts=2"],
    );
    // The first frame draws the input line: with no model configured,
    // only the run's `--model` sets the chip, so a prompt starts a
    // session instead of opening the picker.
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_1 = run.ready();
    let __pty_mark_2 = run.write(b"say hi\r");
    // The reply streams in; the turn's close says it finished. Attempts
    // 0 in the file would fail the first 503 at once, so a finished
    // turn proves the `-c` layer rode the `start`.
    run.wait_screen(__pty_mark_2, "the first delta", |grid| {
        grid.contents.contains("Hel")
    });
    let __pty_mark_3 = run.turn_finished(__pty_mark_2);
    // The turn just ended, so quitting either exits at once or asks
    // first; the Enter leaves the session running, and exiting prints
    // its resume line.
    let __pty_mark_4 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_4,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    // The `start` carried both overrides: the session ran on the run's
    // model, and retried the 503 under the run's retry layer. Attempts
    // 0 in the file would fail the turn at once, so one failed call
    // before the answer proves the `-c` layer rode the `start`.
    // (`retry_scheduled` itself is ephemeral: it never reaches the log.)
    // The client's process exited, but the hub's idle grace is still in
    // flight, so this live log has no `fiber_exited` yet.
    let events = session_events(&setup);
    // The first attempt fails the 503, and the retry answers.
    let mut expected = Vec::new();
    expected.extend_from_slice(OVERRIDE_SESSION_START_KINDS);
    expected.extend_from_slice(OVERRIDE_FAILED_ATTEMPT_KINDS);
    expected.extend_from_slice(OVERRIDE_RETRY_REPLY_KINDS);
    support::assert_kinds_multiset(&events, &expected, &[], None, support::COUNT_DOC);

    let kinds = support::kinds(&events);
    assert_eq!(
        kinds.first(),
        Some(&"session_started"),
        r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("session_started", "fiber_started"),
        fakes::event_kinds::Relation::JustBefore,
        r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("fiber_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": `preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request."#,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("preamble_built", "turn_started"),
        fakes::event_kinds::Relation::After,
        r#"`docs/events.md`, "`preamble_built`": Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens."#,
    );
    for start in events
        .iter()
        .filter(|line| line["kind"] == "assistant_message_started")
    {
        let action_id = start["action_id"]
            .as_str()
            .expect("assistant_message_started carries an action id");
        let action: Vec<Value> = events
            .iter()
            .filter(|line| line["action_id"] == action_id)
            .cloned()
            .collect();
        fakes::event_kinds::assert_order(
            &action,
            ("assistant_message_started", "assistant_message_completed"),
            fakes::event_kinds::Relation::After,
            ASSISTANT_REPLY_ORDER_DOC,
        );
        if action.iter().any(|line| line["kind"] == "text_completed") {
            fakes::event_kinds::assert_order(
                &action,
                ("assistant_message_started", "text_completed"),
                fakes::event_kinds::Relation::After,
                ASSISTANT_REPLY_ORDER_DOC,
            );
            fakes::event_kinds::assert_order(
                &action,
                ("text_completed", "assistant_message_completed"),
                fakes::event_kinds::Relation::After,
                ASSISTANT_REPLY_ORDER_DOC,
            );
        }
    }
    assert!(
        events
            .iter()
            .any(|line| line["kind"] == "usage_recorded" && line["payload"]["model"] == "fake/m"),
        "the session ran on the run's model: {events:?}"
    );
    let failed = events
        .iter()
        .filter(|line| {
            line["kind"] == "assistant_message_completed" && line["payload"]["outcome"] == "failed"
        })
        .count();
    assert_eq!(failed, 1, "{events:?}");
    assert!(
        events
            .iter()
            .any(|line| line["kind"] == "text_completed" && line["payload"]["text"] == "Hello."),
        "the retried call answered: {events:?}"
    );
}

#[test]
fn model_and_dash_c_with_a_subcommand_stay_a_usage_error() {
    for args in [
        ["--model", "fake/m", "sessions"],
        ["-c", "retry.attempts=2", "sessions"],
    ] {
        let setup = support::Setup::new();
        let mut command = setup.fiber(&args);
        command.current_dir(setup.workspace());
        let output = support::run_to_exit(
            setup.deadline,
            &format!("`fiber {}`", args.join(" ")),
            command,
        );
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with("fiber: "), "{stderr}");
        assert!(
            stderr.ends_with("Run `fiber --help` for usage.\n"),
            "{stderr}"
        );
    }
}
