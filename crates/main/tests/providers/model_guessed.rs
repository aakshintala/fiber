//! The `model_guessed` notice in `fiber ask`'s output
//! (`docs/model-routing.md`, "Which models exist, and what Fiber knows about
//! them").

#![allow(
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use fakes::ProviderServer;
use serde_json::{Value, json};
use support::{Output, Setup, hello_inline_completed as hello, is_status};

/// The setup's provider, its cached list also naming `nova`, which nothing
/// knows.
fn setup(server: &ProviderServer) -> Setup {
    let setup = Setup::new();
    setup.provider(server);
    let row = |id: &str| {
        json!({"id": id, "protocol": "openai-responses",
               "base_url": format!("{}/v1", server.url())})
    };
    let mut known = row("m");
    known["context_window"] = json!(100_000);
    config::write_model_cache(&setup.home(), "fake", &json!([known, row("nova")])).unwrap();
    setup
}

/// Runs `fiber ask` with `args` to completion: its session id and its
/// `model_guessed` messages.
#[track_caller]
fn ask(setup: &Setup, args: &[&str]) -> (String, Vec<String>) {
    let output: Output =
        support::run_to_exit(setup.deadline, "`fiber ask`", setup.fiber(args)).into();
    assert_eq!(output.code, Some(0), "stderr: {}", output.stderr);
    let lines: Vec<Value> = output
        .stdout
        .lines()
        .filter(|line| !is_status(line))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let messages = lines
        .iter()
        .filter(|line| line["kind"] == "notice" && line["payload"]["code"] == "model_guessed")
        .map(|line| line["payload"]["message"].as_str().unwrap().to_owned())
        .collect();
    (
        lines[0]["session_id"].as_str().unwrap().to_owned(),
        messages,
    )
}

#[test]
fn a_new_model_is_noticed_once_and_again_on_resume() {
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    let setup = setup(&server);
    let expected = "Fiber doesn't know fake/nova yet, so it is guessing: 128000 tokens of \
                    context, 8192 of output, text input only, price unknown. No thinking levels \
                    are available.";

    let (id, messages) = ask(&setup, &["ask", "--model", "fake/nova", "hi"]);
    assert_eq!(messages, [expected]);

    let (_, resumed) = ask(&setup, &["ask", "--resume", &id, "hi"]);
    assert_eq!(resumed, [expected]);
}

#[test]
fn a_known_model_is_not_noticed() {
    let server = ProviderServer::start([hello()]).unwrap();
    let setup = setup(&server);
    let (_, messages) = ask(&setup, &["ask", "hi"]);
    assert_eq!(messages, Vec::<String>::new());
}
