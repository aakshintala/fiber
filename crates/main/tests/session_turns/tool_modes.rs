//! A resume of a session that used a tool since switched off still builds a
//! request the provider accepts (`docs/tools.md`, "Which tools the model
//! sees" and "Requests without tools").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;

use fakes::{ProviderServer, Request, Watchdog};
use serde_json::{Value, json};
use support::{KillGroup, Run, Setup, function_call, hello_inline_completed as hello, stream};

fn ask(setup: &Setup, args: &[&str]) -> Run {
    let child = setup.fiber(args).spawn().unwrap();
    let group = child.id();
    let _guard = KillGroup(group);
    let _watchdog = Watchdog::group(group);
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(child.wait_with_output()).unwrap());
    let output = match setup.deadline.recv(&finished) {
        Ok(output) => output.unwrap(),
        Err(_) => support::expired(setup.deadline, group, &finished, "`fiber ask` to exit"),
    };
    let run = support::run_from(output);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    run
}

fn body(request: &Request) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

fn declares(body: &Value, name: &str) -> bool {
    body["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == name))
}

fn items_of<'a>(body: &'a Value, kind: &str) -> Vec<&'a Value> {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == kind)
        .collect()
}

#[test]
fn a_resume_after_a_used_tool_is_switched_off_builds_a_valid_request() {
    let read = function_call("call_1", "read", &json!({"path": "a.txt"}));
    let server = ProviderServer::start([stream(&[read]), hello(), hello(), hello()]).unwrap();
    let setup = Setup::new();
    setup.provider(&server);
    fs::write(setup.root.path().join("a.txt"), "alpha\n").unwrap();
    let id = ask(&setup, &["ask", "read a.txt"]).session_id().to_owned();

    ask(
        &setup,
        &["ask", "--resume", &id, "-c", "tools.read.mode=off", "again"],
    );
    let sent = body(&server.requests()[2]);
    assert!(!declares(&sent, "read"), "{sent}");
    assert!(declares(&sent, "write"), "{sent}");
    assert_eq!(items_of(&sent, "function_call").len(), 1, "{sent}");
    assert_eq!(items_of(&sent, "function_call_output").len(), 1, "{sent}");

    ask(
        &setup,
        &["ask", "--resume", &id, "-c", "tools_default=off", "more"],
    );
    let sent = body(&server.requests()[3]);
    assert!(sent.get("tools").is_none(), "{sent}");
    assert!(sent.get("tool_choice").is_none(), "{sent}");
    assert!(items_of(&sent, "function_call").is_empty(), "{sent}");
    assert!(items_of(&sent, "function_call_output").is_empty(), "{sent}");
    assert!(sent.to_string().contains("alpha"), "{sent}");
}
