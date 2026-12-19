//! Binary-level `store: false` capture for opencode-go (`docs/testing.md`,
//! "Levels"): the built `fiber` runs in its own process group against the
//! fake opencode-go server, and the test asserts `"store": false` on the
//! `openai-completions` request it sends on the wire.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::Setup;

#[test]
fn opencode_go_completions_request_sends_store_false() {
    let quota = support::package::opencode_quota();
    let chunks = [
        json!({"id":"chatcmpl-test","object":"chat.completion.chunk","choices":[
            {"index":0,"delta":{"role":"assistant","content":"Hi"},"finish_reason":null}]}),
        json!({"id":"chatcmpl-test","object":"chat.completion.chunk","choices":[
            {"index":0,"delta":{},"finish_reason":"stop"}]}),
        json!({"id":"chatcmpl-test","choices":[],"usage":{"prompt_tokens":1,
            "completion_tokens":1,"total_tokens":2}}),
    ];
    let mut body: String = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect();
    body.push_str("data: [DONE]\n\n");
    let completion = Response::stream(body);
    let server = ProviderServer::start_responding(move |request| {
        match request.path.split('?').next().unwrap_or_default() {
            "/zen/go/v1/usage" => Response::status(200, quota.clone()),
            "/zen/go/v1/chat/completions" => completion.clone(),
            _ => Response::status(
                500,
                r#"{"error":"fakes: no scripted response for this request"}"#,
            ),
        }
    })
    .unwrap();
    let setup = Setup::new();
    let to = setup.root.path().join("pkg-opencode");
    support::package::copy_package("opencode", &to, "https://opencode.ai", &server.url());
    let installed = support::run_to_exit(
        setup.deadline,
        "`fiber extension install` to exit",
        setup.fiber(&["extension", "install", to.to_str().unwrap()]),
    );
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&installed.stderr)
    );

    let mut ask = setup.fiber(&["ask", "--model", "opencode-go/minimax-m4", "hi"]);
    ask.env("OPENCODE_API_KEY", "sk-test-opencode-go");
    ask.current_dir(setup.workspace());
    let run = support::run_to_exit(setup.deadline, "`fiber ask` to exit", ask);
    assert_eq!(
        run.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let requests = server.requests();
    let calls: Vec<_> = requests
        .iter()
        .filter(|request| request.path == "/zen/go/v1/chat/completions")
        .collect();
    assert!(
        !calls.is_empty(),
        "no /zen/go/v1/chat/completions request reached the fake"
    );
    for request in &calls {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["store"], Value::Bool(false));
    }
}
