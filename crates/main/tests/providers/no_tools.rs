//! With every tool off, the request the binary sends on each protocol
//! declares no tool and carries no tool's guideline (`docs/tools.md`,
//! "Which tools the model sees").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::sync::mpsc;
use std::thread;

use fakes::{ProviderServer, Response, Watchdog};
use serde_json::{Value, json};
use support::{KillGroup, SessionGuard, Setup};

/// Installs a provider with model `m` on `protocol`, named after it, at
/// `url`.
fn install(setup: &Setup, protocol: &str, url: &str) {
    let source = setup.root.path().join(format!("src-{protocol}"));
    let mut manifest = json!({"name": protocol, "version": "v0.0.0", "fiber": "0.0.0", "api": 1});
    manifest["providers"] = Value::Object(
        [(protocol.to_owned(), json!([format!("{url}/v1")]))]
            .into_iter()
            .collect(),
    );
    support::write_json(&source.join("extension.json"), &manifest);
    support::write_json(
        &source.join(format!("providers/{protocol}.json")),
        &json!({
            "name": protocol,
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [{"id": "m", "protocol": protocol, "base_url": format!("{url}/v1"), "context_window": 100000}]
        }),
    );
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &extensions::Request::Path(source),
        "0.0.0",
        None,
    );
}

/// The body of the first request `fiber ask` sends on `protocol` with
/// `extra` arguments. The provider refuses it, so the run itself fails.
fn first_request(protocol: &str, extra: &[&str]) -> Value {
    let server =
        ProviderServer::start([Response::status(400, r#"{"error":{"message":"no"}}"#)]).unwrap();
    let setup = Setup::new();
    install(&setup, protocol, &server.url());
    let model = format!("{protocol}/m");
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": model, "reviewer": {"model": model}, "model_lists": {"models_dev": false}}),
    );
    let mut args = vec!["ask"];
    args.extend_from_slice(extra);
    args.push("hi");
    let child = setup.fiber(&args).spawn().unwrap();
    let group = child.id();
    let _guard = KillGroup(group);
    let _sessions = SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.workspace().to_string_lossy(),
    );
    let _watchdog = Watchdog::group(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()).unwrap());
    if setup.deadline.recv(&finished).is_err() {
        support::expired(setup.deadline, group, &finished, "`fiber ask` to exit");
    }
    let requests = server.requests();
    let first = requests.first().expect("fiber sent a request");
    serde_json::from_slice(&first.body).unwrap()
}

/// Every object key and every string in `value`, at any depth.
fn walk(value: &Value, keys: &mut Vec<String>, strings: &mut String) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                keys.push(key.clone());
                walk(value, keys, strings);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| walk(item, keys, strings)),
        Value::String(text) => {
            strings.push_str(text);
            strings.push('\n');
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// The text under each tool's heading in the system prompt's tools section.
fn guidelines(sent: &str) -> Vec<String> {
    let (_, tools) = sent.split_once("\n# Tools\n").expect("a tools section");
    let tools = tools.split("\n# ").next().unwrap_or(tools);
    tools
        .split("\n### ")
        .skip(1)
        .filter_map(|section| section.split_once("\n\n"))
        .filter_map(|(_, text)| text.lines().find(|line| !line.trim().is_empty()))
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_tool_off_sends_no_definition_and_no_guideline_on_any_protocol() {
    for protocol in [
        "anthropic-messages",
        "openai-responses",
        "openai-completions",
        "google-generative-ai",
        "bedrock-converse",
    ] {
        let (mut keys, mut on) = (Vec::new(), String::new());
        walk(&first_request(protocol, &[]), &mut keys, &mut on);
        let guidelines = guidelines(&on);
        assert!(!guidelines.is_empty(), "{protocol}: {on}");

        let body = first_request(
            protocol,
            &[
                "-c",
                "tools_default=off",
                "-c",
                "tools.\"codemode\".mode=off",
            ],
        );
        let (mut keys, mut off) = (Vec::new(), String::new());
        walk(&body, &mut keys, &mut off);
        for forbidden in ["tools", "tool_choice", "toolConfig", "toolChoice"] {
            assert!(
                !keys.iter().any(|key| key == forbidden),
                "{protocol} sent {forbidden}: {body}"
            );
        }
        assert!(!off.contains("\n# Tools\n"), "{protocol}: {off}");
        for guideline in &guidelines {
            assert!(!off.contains(guideline), "{protocol}: {guideline}");
        }
    }
}
