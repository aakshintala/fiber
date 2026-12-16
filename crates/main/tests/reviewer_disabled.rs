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
use support::{Setup, function_call, run_to_exit, stream, text_reply};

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
        setup.fiber(&[
            "ask",
            "-c",
            "reviewer.enabled=false",
            "run the command",
        ]),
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

    let started = run
        .kinds()
        .iter()
        .position(|kind| *kind == "session_started")
        .unwrap();
    let disabled = run
        .kinds()
        .iter()
        .position(|kind| *kind == "reviewer_disabled")
        .unwrap();
    let preamble = run
        .kinds()
        .iter()
        .position(|kind| *kind == "preamble_built")
        .unwrap();
    assert!(
        started < disabled,
        "session_started precedes reviewer_disabled"
    );
    assert!(
        disabled < preamble,
        "reviewer_disabled precedes the first prompt"
    );
    assert_eq!(run.first("reviewer_disabled")["payload"], json!({}));
}
