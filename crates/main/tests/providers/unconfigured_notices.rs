//! Binary-level tests that a model whose per-account host setting has no
//! value raises no `model_unconfigured` notice at launch, while a value that
//! is not a host still does (`docs/errors.md`, "Registry"): the built `fiber`
//! runs in its own process group with its own `FIBER_HOME`, holding the
//! first-party bedrock and vertex packages with no region and no project set.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use fakes::wire::text_reply;
use fakes::{ProviderServer, models_dev_url};
use serde_json::json;
use support::{Setup, run_to_exit, write_json};

/// What a model left out for a missing host says, whichever package names it.
const NEEDS_SETTING: &str = "for its base URL, which has no value";

/// What a model left out for a value that is not a host says.
const NOT_A_HOST: &str = "needs the setting `region` for its base URL, whose value is not a host.";

/// Installs the bedrock and vertex packages with their own endpoints, and the
/// credential sources they look for, so neither is hidden for want of a
/// login. No region and no project is set anywhere.
fn install_unset_hosts(setup: &Setup) {
    for (name, credentials) in [
        ("bedrock", ".aws/credentials"),
        ("vertex", ".config/gcloud/credentials.db"),
    ] {
        let credentials = setup.root.path().join(credentials);
        std::fs::create_dir_all(credentials.parent().unwrap()).unwrap();
        std::fs::write(credentials, "fixture credential source").unwrap();
        let to = setup.root.path().join(format!("pkg-{name}"));
        support::package::copy_package(name, &to, "https://", "https://");
        let mut command = setup.fiber(&["extension", "install", to.to_str().unwrap()]);
        command.env("FIBER_MODELS_DEV_URL", models_dev_url().unwrap());
        let installed = run_to_exit(setup.deadline, "fiber extension install", command);
        assert_eq!(installed.status.code(), Some(0), "{installed:?}");
    }
}

/// Everything a run printed: stdout, then stderr.
fn printed(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8(output.stdout.clone()).unwrap(),
        String::from_utf8(output.stderr.clone()).unwrap()
    )
}

/// Runs `fiber ask` with `args` to its exit.
fn ask(setup: &Setup, args: &[&str]) -> std::process::Output {
    let mut command = setup.fiber(args);
    command.env("FIBER_MODELS_DEV_URL", models_dev_url().unwrap());
    run_to_exit(setup.deadline, "fiber ask", command)
}

/// The one line stdout holds when the process failed before any session, as
/// its `fiber_exited` error: the code and the message. The count is
/// `docs/errors.md`, "Before a session exists": "`fiber ask` still prints one
/// `fiber_exited` line on stdout".
fn pre_session_error(output: &std::process::Output) -> (String, String) {
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{stdout:?}");
    let line: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(line["kind"], "fiber_exited");
    assert_eq!(line.get("session_id"), None);
    let error = &line["payload"]["error"];
    (
        error["code"].as_str().unwrap().to_owned(),
        error["message"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn a_successful_ask_raises_no_notice_for_unset_hosts() {
    let setup = Setup::new();
    let server = ProviderServer::start_responding(|_| text_reply("ok")).unwrap();
    setup.provider(&server);
    install_unset_hosts(&setup);
    let output = ask(&setup, &["ask", "hi"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = printed(&output);
    assert!(!text.contains("model_unconfigured"), "{text}");
    assert!(!text.contains(NEEDS_SETTING), "{text}");
    assert!(!text.contains("bedrock/"), "{text}");
    assert!(!text.contains("vertex/"), "{text}");
}

#[test]
fn an_ask_naming_an_unknown_model_omits_the_unset_hosts() {
    let setup = Setup::new();
    let server = ProviderServer::start_responding(|_| text_reply("ok")).unwrap();
    setup.provider(&server);
    install_unset_hosts(&setup);
    let output = ask(&setup, &["ask", "--model", "fake/nope", "hi"]);
    assert_ne!(output.status.code(), Some(0), "{output:?}");
    let (code, message) = pre_session_error(&output);
    assert_ne!(code, "model_unconfigured", "{message}");
    let text = printed(&output);
    assert!(!text.contains("model_unconfigured"), "{text}");
    assert!(!text.contains(NEEDS_SETTING), "{message}\n{text}");
    assert!(!text.contains("bedrock/"), "{text}");
    assert!(!text.contains("vertex/"), "{text}");
}

#[test]
fn an_ask_with_no_model_chosen_omits_the_unset_hosts() {
    let setup = Setup::without_provider();
    install_unset_hosts(&setup);
    let output = ask(&setup, &["ask", "hi"]);
    assert_ne!(output.status.code(), Some(0), "{output:?}");
    let (code, message) = pre_session_error(&output);
    assert_eq!(code, "no_model", "{message}");
    let text = printed(&output);
    assert!(!text.contains("model_unconfigured"), "{text}");
    assert!(!text.contains(NEEDS_SETTING), "{message}\n{text}");
    assert!(!text.contains("bedrock/"), "{text}");
    assert!(!text.contains("vertex/"), "{text}");
}

#[test]
fn an_invalid_host_value_still_raises_the_notice_beside_a_silent_missing_one() {
    let setup = Setup::new();
    let server = ProviderServer::start_responding(|_| text_reply("ok")).unwrap();
    setup.provider(&server);
    install_unset_hosts(&setup);
    write_json(
        &setup.home().join("config/bedrock.json"),
        &json!({"region": "127.0.0.1@evil.example/x"}),
    );
    let output = ask(&setup, &["ask", "hi"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = printed(&output);
    assert!(text.contains("model_unconfigured"), "{text}");
    assert!(text.contains(NOT_A_HOST), "{text}");
    // Vertex's project still has no value: no notice for it.
    assert!(!text.contains("`project`"), "{text}");
    assert!(!text.contains(NEEDS_SETTING), "{text}");
}
