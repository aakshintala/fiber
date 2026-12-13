//! Binary-level tests that session startup groups providers with empty host
//! settings but keeps a per-model notice for a value that is not a host.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use fakes::ProviderServer;
use serde_json::json;
use support::{Run, Setup, run_from, run_to_exit};

const BEDROCK_ORIGIN: &str = "https://bedrock-runtime.{region}.amazonaws.com";
const VERTEX_ORIGIN: &str = "https://aiplatform.googleapis.com";
const BEDROCK_NOTICE: &str = "The model `bedrock/amazon.nova-2-lite-v1:0` needs the setting `region` for its base URL, whose value is not a host.";

/// Runs `fiber` with `args` and the extra environment `env` to its exit
/// under the test's deadline.
#[track_caller]
fn run(setup: &Setup, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut command = setup.fiber(args);
    command.envs(env.iter().copied());
    run_from(run_to_exit(
        setup.deadline,
        &format!("fiber {}", args.join(" ")),
        command,
    ))
}

/// Installs a first-party package copied into this test's Fiber home. The
/// Bedrock endpoint keeps `{region}` and Vertex keeps `{project}` in its URL.
fn install_bedrock_and_vertex(setup: &Setup) {
    for (name, origin, replacement) in [
        ("bedrock", BEDROCK_ORIGIN, "http://{region}"),
        ("vertex", VERTEX_ORIGIN, "http://127.0.0.1:9"),
    ] {
        let to = setup.root.path().join(format!("pkg-{name}"));
        support::package::copy_package(name, &to, origin, replacement);
        let installed = run(setup, &["extension", "install", to.to_str().unwrap()], &[]);
        assert_eq!(installed.code, Some(0), "stderr: {}", installed.stderr);
    }
}

/// Installs the fake provider the session selects and the two providers whose
/// per-account host settings are intentionally left empty.
fn setup_with_unconfigured_providers() -> (Setup, ProviderServer) {
    let setup = Setup::new();
    let server = ProviderServer::start([support::text_reply("answered")]).unwrap();
    setup.provider(&server);
    install_bedrock_and_vertex(&setup);
    (setup, server)
}

/// The positive model call proves the fake server answered the session.
fn assert_answered(run: &Run, server: &ProviderServer) {
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.first("text_completed")["payload"]["text"], "answered");
    assert!(
        !server.requests().is_empty(),
        "the fake server answered a request"
    );
}

#[test]
fn empty_bedrock_and_vertex_hosts_raise_no_startup_notice() {
    let (setup, server) = setup_with_unconfigured_providers();

    let run = run(&setup, &["ask", "hi"], &[]);

    assert_answered(&run, &server);
    let notices = run.all("notice");
    assert!(
        notices
            .iter()
            .all(|notice| notice["payload"]["code"] != "model_unconfigured"),
        "no empty host raises model_unconfigured: {notices:?}"
    );
    assert!(
        run.stderr.lines().all(|line| {
            !line.contains("Startup notices:")
                && !line.contains("bedrock/")
                && !line.contains("vertex/")
        }),
        "stderr has no startup-notice lines for these models: {}",
        run.stderr
    );
}

#[test]
fn empty_bedrock_and_vertex_hosts_do_not_notice_on_model_selection_failure() {
    let (setup, _server) = setup_with_unconfigured_providers();

    let run = run(&setup, &["ask", "--model", "fake/unknown-model", "hi"], &[]);

    // `no_model` exits 1 (`docs/errors.md`, "Before a session exists"); exit 2 is `usage` only.
    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("has no model `unknown-model`"),
        "the ask reaches model-selection failure: {}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("bedrock/") && !run.stderr.contains("vertex/"),
        "startup notices on model-selection failure do not name providers with empty hosts: {}",
        run.stderr
    );
}

#[test]
fn a_non_host_value_still_notices_while_an_empty_host_stays_silent() {
    let (setup, server) = setup_with_unconfigured_providers();
    support::write_json(
        &setup.home().join("config/bedrock.json"),
        &json!({"region": "us-west-2/not-a-host"}),
    );

    let run = run(&setup, &["ask", "hi"], &[]);

    assert_answered(&run, &server);
    let notices = run.all("notice");
    assert!(
        notices.iter().any(|notice| {
            notice["payload"]["code"] == "model_unconfigured"
                && notice["payload"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .any(|line| {
                        line == format!(
                            "- {BEDROCK_NOTICE} (extension `github.com/aakshintala/fiber/providers/bedrock`)"
                        )
                    })
        }),
        "the invalid Bedrock host keeps its exact model_unconfigured notice: {notices:?}"
    );
    assert!(
        notices.iter().all(|notice| {
            notice["payload"]["code"] != "model_unconfigured"
                || !notice["payload"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .any(|line| line.contains("The model `vertex/"))
        }),
        "Vertex's empty project remains silent: {notices:?}"
    );
}
