//! Binary-level test that a hub `start` with `overrides` passes each one
//! to the session it spawns as `-c` (`docs/invocation.md`, "What the hub
//! speaks"): the built `fiber` runs `hub serve` in its own process group
//! with its own `FIBER_HOME`, the session's resolved configuration holds
//! the override, and a malformed override rejects the start with the
//! session's usage sentence.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::sync::{Arc, Mutex};

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::*;

/// The verbatim count rules the multiset calls cite
/// (`docs/testing.md`, "Event streams"): the general set-with-counts rule,
/// plus the one-`clients`-line-per-attach promise for the counted `clients`
/// line.
const COUNT_DOC: &str = r#"`docs/testing.md`, "Event streams": - the event kinds as a set with counts, so a duplicated or missing event fails; `docs/testing.md`, "Event streams": Where its count is fixed, such as one `clients` line per attach, the test asserts the count, so a duplicate or a missing line still fails"#;

/// Verbatim lifecycle sources for the session-boundary assertions below.
const SESSION_FIRST_DOC: &str =
    r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#;
const PROCESS_START_DOC: &str = r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#;
const PROCESS_END_DOC: &str =
    r#"`docs/events.md`, "`fiber_exited`": Durable. The last line a process writes for a session."#;
const ASSISTANT_REPLY_ORDER_DOC: &str = r#"`docs/events.md`, "`assistant_message_completed`": A reply's items are logged in the order the model produced them: its `text_completed`, `reasoning_completed` and `tool_call_requested` lines follow its `assistant_message_started` in that order, and its `assistant_message_completed` closes it."#;

/// The durable log of session `id`, wherever its project is.
fn session_log(setup: &Setup, id: &str) -> Vec<Value> {
    let path = std::fs::read_dir(setup.home().join("projects"))
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .join("sessions")
                .join(id)
                .join("events.jsonl")
        })
        .find(|log| log.is_file())
        .expect("the session's log exists");
    support::complete_lines(&std::fs::read_to_string(path).unwrap())
}

/// The complete stream from the subscription through `fiber_exited`,
/// asserted as a set: the replayed start, the full retried turn, the
/// `close` acknowledgement and the exit. The ephemeral `clients` line is
/// counted too: the hub sends a `start`'s first prompt once the `full`
/// `subscribe` is accepted or 1 second after its answer, so on a loaded
/// machine `clients` can fall after the loop's first lines, and only its
/// presence is pinned.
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
    "retry_scheduled",
];
const OVERRIDE_RETRY_REPLY_KINDS: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "permission_resolved",
    "tool_call_delta",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
    "tool_call_requested",
    "permission_resolved",
    "tool_call_delta",
    "tool_call_started",
    "tool_call_completed",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const OVERRIDE_SESSION_EXIT_KINDS: &[&str] = &["command_accepted", "fiber_exited"];

#[test]
fn hub_start_with_overrides_runs_the_session_with_them_as_dash_c() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        Response::status(503, "{}"),
        support::stream(&[
            support::function_call(
                "call_client_value",
                "shell",
                &json!({"command": "printenv CLIENT_VALUE"}),
            ),
            support::function_call(
                "call_session_id",
                "shell",
                &json!({"command": "printenv FIBER_SESSION_ID"}),
            ),
        ]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "retry": {
            "attempts": 0, "initial_delay_ms": 0, "max_delay_ms": 0,
        }}),
    );
    std::fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "printenv"})
        ),
    )
    .unwrap();

    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    client.send(
        &json!({
            "id": "c_start",
            "command": "start",
            "args": {
                "workspace": workspace,
                "overrides": ["retry.attempts=2"],
                "env": ["CLIENT_VALUE=from-client", "FIBER_SESSION_ID=client-value"],
                "content": [{"type": "text", "text": PROMPT}],
            },
        })
        .to_string(),
    );
    let started = recv_answer(&client, "c_start", "the start acknowledgement");
    assert_eq!(started["kind"], "command_accepted", "{started}");
    let id = started["payload"]["result"]["session_id"]
        .as_str()
        .expect("the start answers with a session id")
        .to_owned();

    let sub = subscribe(&client, &id);
    let mut stream = until(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    // Attempts 0 in the file would fail the first 503 at once: one
    // `retry_scheduled` reaching attempt 3 proves the override resolved.
    let scheduled: Vec<_> = stream
        .iter()
        .filter(|line| line["kind"] == "retry_scheduled")
        .collect();
    assert_eq!(scheduled.len(), 1, "{stream:?}");
    assert_eq!(scheduled[0]["payload"]["last_attempt"], 3);
    assert!(
        stream
            .iter()
            .any(|line| line["kind"] == "text_completed" && line["payload"]["text"] == "Hello."),
        "the fake model's text arrived through the hub: {stream:?}"
    );
    let shell_outputs: Vec<String> = stream
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .map(|line| {
            line["payload"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        shell_outputs,
        vec![
            "from-client\nExit code 0.\n".to_owned(),
            format!("{id}\nExit code 0.\n")
        ]
    );

    client.send(&json!({"id": "c_close", "session_id": id, "command": "close"}).to_string());
    let tail = until_after(&client, &sub, "fiber_exited", |line| {
        line["kind"] == "fiber_exited"
    });
    stream.extend(tail);
    let mut session_events = Vec::with_capacity(stream.len());
    for line in &stream {
        let hub_line: contract::HubLine =
            serde_json::from_value(line.clone()).expect("the stream line has a typed kind");
        if hub_line.kind() == contract::HubEventKind::Attention {
            // `attention` is best effort, and a session can exit before the
            // hub sees it idle (`docs/invocation.md`, "Attention"). Set it
            // aside unless it is the line under test (`docs/testing.md`,
            // "Event streams").
            continue;
        }
        session_events.push(line.clone());
    }
    let clients = session_events
        .iter()
        .filter(|line| line["kind"] == "clients")
        .count();
    assert_eq!(clients, 1, "{stream:?}");
    let mut expected = vec!["clients"];
    expected.extend_from_slice(OVERRIDE_SESSION_START_KINDS);
    expected.extend_from_slice(OVERRIDE_FAILED_ATTEMPT_KINDS);
    expected.extend_from_slice(OVERRIDE_RETRY_REPLY_KINDS);
    expected.extend_from_slice(OVERRIDE_SESSION_EXIT_KINDS);
    support::assert_kinds_multiset(&session_events, &expected, &["clients"], None, COUNT_DOC);
    for start in session_events
        .iter()
        .filter(|line| line["kind"] == "assistant_message_started")
    {
        let action_id = start["action_id"]
            .as_str()
            .expect("assistant_message_started carries an action id");
        let action: Vec<Value> = session_events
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
    let log = session_log(&setup, &id);
    let started = log
        .iter()
        .find(|line| line["kind"] == "session_started")
        .expect("the session records its start");
    assert_eq!(
        started["payload"]["env"],
        json!(["CLIENT_VALUE=from-client", "FIBER_SESSION_ID=client-value"])
    );
    assert!(
        !started["payload"]["variables"]["names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "CLIENT_VALUE"),
        "client pairs stay out of the Fiber session process environment"
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&log),
        ("session_started", "fiber_started"),
        fakes::event_kinds::Relation::JustBefore,
        PROCESS_START_DOC,
    );
    support::assert_session_process_boundaries(
        &log,
        &id,
        SESSION_FIRST_DOC,
        PROCESS_START_DOC,
        PROCESS_END_DOC,
    );
    guard.wait_gone();
    drop(client);
    hub.lock()
        .unwrap()
        .take()
        .expect("the hub ran")
        .kill_and_wait();
}

#[test]
fn hub_start_with_a_malformed_override_rejects_with_the_session_sentence() {
    let setup = Setup::new();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    for (id, args, expected_code, expected_name, suffix) in [
        (
            "c_1",
            json!({"workspace": workspace.clone(), "overrides": ["nokey"]}),
            "usage",
            "",
            " Run `fiber --help` for usage.",
        ),
        (
            "c_2",
            json!({"workspace": workspace.clone(), "overrides": ["--worktree"]}),
            "usage",
            "",
            " Run `fiber --help` for usage.",
        ),
        (
            "c_3",
            json!({"workspace": workspace.clone(), "env": ["SECRET=do-not-echo\u{0}tail"]}),
            "invalid_arguments",
            "SECRET",
            "",
        ),
    ] {
        client.send(&json!({"id": id, "command": "start", "args": args}).to_string());
        let rejected = recv_answer(&client, id, "the start rejection");
        assert_eq!(rejected["kind"], "command_rejected", "{rejected}");
        assert_eq!(rejected["payload"]["command_id"], id);
        assert_eq!(rejected["payload"]["code"], expected_code);
        let message = rejected["payload"]["message"].as_str().unwrap();
        assert!(message.ends_with(suffix), "{message}");
        assert!(message.contains(expected_name), "{message}");
        assert!(!message.contains("do-not-echo"), "{message}");
        assert!(!message.contains("SECRET="), "{message}");
        // No session started: no socket, and the workspace is untouched.
        let run = setup.home().join("run");
        if run.is_dir() {
            assert!(
                std::fs::read_dir(&run).unwrap().all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("s_")),
                "no session socket is left"
            );
        }
        assert!(
            std::fs::read_dir(&workspace).unwrap().next().is_none(),
            "the workspace gained no worktree"
        );
        assert!(server.requests().is_empty());
    }
    drop(client);
    hub.lock()
        .unwrap()
        .take()
        .expect("the hub ran")
        .kill_and_wait();
    drop(guard);
}
