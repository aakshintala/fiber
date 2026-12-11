//! Binary-level regression for a missing sibling keeper: `fiber ask` must
//! report the startup failure before a session exists, rather than start a
//! session that later fails each shell call.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]

use crate::support::{self, Setup};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;

#[test]
fn missing_keeper_fails_once_at_session_start() {
    let setup = Setup::without_provider();
    let server = fakes::ProviderServer::start_responding(|_| support::text_reply("ok")).unwrap();
    setup.provider(&server);
    let fiber = setup.root.path().join("bin/fiber");
    std::fs::create_dir_all(fiber.parent().unwrap()).unwrap();
    std::fs::copy(support::fiber_release_binary(), &fiber).unwrap();
    std::fs::set_permissions(&fiber, std::fs::Permissions::from_mode(0o700)).unwrap();
    let keeper = fiber.with_file_name("fiber-keeper");
    assert!(!keeper.exists(), "the test install has no sibling keeper");

    let output = fakes::wait_output(
        setup
            .fiber_at(&fiber, &["ask", "Say hello."])
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
        "fiber ask with no sibling keeper",
    );

    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "one pre-session verdict: {lines:?}");
    let exited = &lines[0];
    assert_eq!(exited["kind"], "fiber_exited");
    assert!(exited.get("session_id").is_none(), "no session exists");
    assert_eq!(exited["payload"]["exit_code"], 1);
    let error = &exited["payload"]["error"];
    assert_eq!(error["code"], "keeper_missing");
    let message = error["message"].as_str().expect("failure message");
    assert!(message.contains(&keeper.display().to_string()), "{message}");
    assert!(message.contains("fiber update"), "{message}");
    assert!(message.contains("install.sh"), "{message}");
    assert!(
        !lines.iter().any(|line| {
            line["kind"] == "tool_call_completed"
                && line["payload"]["status"] == "failed"
                && line["payload"]["error"]["code"] == "tool_error"
        }),
        "no shell call fails separately: {lines:?}"
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!("fiber: {message}\n")
    );
}
