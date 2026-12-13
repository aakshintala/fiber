//! Captures Anthropic request bodies for thinking-level mappings.
//!
//! The binary runs against a fake package listing and provider server, per
//! `docs/testing/fakes.md`, "Model calls".

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::Setup;

const MODEL: &str = "claude-haiku-4-5-20251001";
const ALIAS: &str = "claude-haiku-4-5";

fn server(model: &str) -> ProviderServer {
    let listing = Response::status(
        200,
        json!({"data": [{"id": model}], "has_more": false}).to_string(),
    );
    let rejected = Response::status(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"captured by the test"}}"#,
    );
    ProviderServer::start_responding(move |request| {
        match request.path.split('?').next().unwrap_or_default() {
            "/v1/models" => listing.clone(),
            "/v1/messages" => rejected.clone(),
            _ => Response::status(500, "unexpected request"),
        }
    })
    .unwrap()
}

fn install(setup: &Setup, server: &ProviderServer) {
    let to = setup.root.path().join("pkg-anthropic");
    support::package::copy_package("anthropic", &to, "https://api.anthropic.com", &server.url());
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

    let config_path = setup.home().join("config.json");
    let mut config: Value = match fs::read(&config_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => panic!("reading {}: {error}", config_path.display()),
    };
    config["model_lists"]["models_dev"] = json!(false);
    support::write_json(&config_path, &config);
}

fn assert_request(model: &str, level: &str, expected_thinking: Option<Value>) {
    let setup = Setup::without_provider();
    let server = server(model);
    install(&setup, &server);

    let reference = format!("anthropic/{model}:{level}");
    let mut command = setup.fiber(&["ask", "--model", &reference, "hi"]);
    command.env("ANTHROPIC_API_KEY", "sk-test-anthropic");
    command.current_dir(setup.workspace());
    let _ = support::run_to_exit(setup.deadline, "`fiber ask` to exit", command);

    let requests = server.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.path.starts_with("/v1/models")),
        "the package did not list its live model: {requests:?}"
    );
    let request = requests
        .iter()
        .find(|request| request.path.split('?').next() == Some("/v1/messages"))
        .unwrap_or_else(|| panic!("no Anthropic message request: {requests:?}"));
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["model"], model, "request body: {body}");
    assert_eq!(body["max_tokens"], 64_000, "request body: {body}");
    assert_eq!(
        body.get("thinking"),
        expected_thinking.as_ref(),
        "request body: {body}"
    );
    assert!(body.get("output_config").is_none(), "request body: {body}");
}

#[test]
fn haiku_off_omits_thinking() {
    assert_request(MODEL, "off", None);
}

#[test]
fn haiku_minimal_sends_1024_budget() {
    assert_request(
        MODEL,
        "minimal",
        Some(json!({"type": "enabled", "budget_tokens": 1024})),
    );
}

#[test]
fn haiku_low_sends_2048_budget() {
    assert_request(
        MODEL,
        "low",
        Some(json!({"type": "enabled", "budget_tokens": 2048})),
    );
}

#[test]
fn haiku_medium_sends_8192_budget() {
    assert_request(
        MODEL,
        "medium",
        Some(json!({"type": "enabled", "budget_tokens": 8192})),
    );
}

#[test]
fn haiku_high_sends_16384_budget() {
    assert_request(
        MODEL,
        "high",
        Some(json!({"type": "enabled", "budget_tokens": 16_384})),
    );
}

#[test]
fn haiku_alias_off_omits_thinking() {
    assert_request(ALIAS, "off", None);
}

#[test]
fn haiku_alias_minimal_sends_1024_budget() {
    assert_request(
        ALIAS,
        "minimal",
        Some(json!({"type": "enabled", "budget_tokens": 1024})),
    );
}

#[test]
fn haiku_alias_low_sends_2048_budget() {
    assert_request(
        ALIAS,
        "low",
        Some(json!({"type": "enabled", "budget_tokens": 2048})),
    );
}

#[test]
fn haiku_alias_medium_sends_8192_budget() {
    assert_request(
        ALIAS,
        "medium",
        Some(json!({"type": "enabled", "budget_tokens": 8192})),
    );
}

#[test]
fn haiku_alias_high_sends_16384_budget() {
    assert_request(
        ALIAS,
        "high",
        Some(json!({"type": "enabled", "budget_tokens": 16_384})),
    );
}
