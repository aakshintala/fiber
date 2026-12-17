//! Binary-level test of the reviewer-off startup event (`docs/testing.md`,
//! "Levels"): a `fiber ask` process starts with its own Fiber home, uses a
//! fake provider, and exposes the durable event on its event stream.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

#[path = "support/mod.rs"]
mod support;

use fakes::ProviderServer;
use serde_json::json;
use support::{
    COUNT_DOC, Relation, Setup, assert_kinds_multiset, function_call, run_to_exit, stream,
    text_reply,
};

const START_AND_TOOL_CALL: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "reviewer_disabled",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "tool_call_delta",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
];
const FINAL_REPLY: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const REVIEWER_DISABLED_ORDER_DOC: &str = r#"`docs/events.md`, "`reviewer_disabled`": A new session writes it after `session_started` and before its first `preamble_built`."#;

#[test]
fn reviewer_disabled_is_visible_in_the_binary_event_stream() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        stream(&[function_call(
            "shell_0",
            "shell",
            &json!({"command": "printf reviewer-off"}),
        )]),
        text_reply("done"),
    ])
    .unwrap();
    setup.provider(&server);

    let output = run_to_exit(
        setup.deadline,
        "fiber ask",
        setup.fiber(&["ask", "-c", "reviewer.enabled=false", "run the command"]),
    );
    let run = support::run_from(output);
    assert_eq!(run.code, Some(0), "{}", run.stderr);

    let resolved = run.first("permission_resolved");
    assert_eq!(resolved["payload"]["decision"], "allow");
    assert_eq!(resolved["payload"]["decided_by"], "reviewer_disabled");
    let completed = run.first("tool_call_completed");
    assert_eq!(completed["payload"]["status"], "completed");
    assert_eq!(
        completed["payload"]["content"][0]["text"],
        "reviewer-off\nExit code 0.\n"
    );

    assert_kinds_multiset(
        &run.lines,
        &[START_AND_TOOL_CALL, FINAL_REPLY].concat(),
        &[],
        None,
        COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &run.lines,
        ("session_started", "reviewer_disabled"),
        Relation::After,
        REVIEWER_DISABLED_ORDER_DOC,
    );
    fakes::event_kinds::assert_order(
        &run.lines,
        ("reviewer_disabled", "preamble_built"),
        Relation::After,
        REVIEWER_DISABLED_ORDER_DOC,
    );
    assert_eq!(run.first("reviewer_disabled")["payload"], json!({}));
}
