//! Standing instructions through the binary (`docs/system-prompt.md`,
//! "Instruction files").

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]

use crate::support;

use fakes::ProviderServer;
use support::{Output, Setup, hello, run_to_exit};

#[test]
fn an_agents_md_rule_reaches_the_model() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    std::fs::write(
        setup.workspace().join("AGENTS.md"),
        "Answer in rhyming couplets.\n",
    )
    .unwrap();

    let mut command = setup.fiber(&["ask", "hi"]);
    command.current_dir(setup.workspace());
    let run = Output::from(run_to_exit(setup.deadline, "fiber ask", command));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let body = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    assert!(body.contains("Answer in rhyming couplets."), "{body}");
}

#[test]
fn a_run_can_leave_out_the_global_agents_md() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    std::fs::write(setup.home().join("AGENTS.md"), "Sign every reply.\n").unwrap();
    std::fs::write(
        setup.workspace().join("AGENTS.md"),
        "Answer in rhyming couplets.\n",
    )
    .unwrap();
    // A login in this Fiber home, with no key in the environment.
    config::store_credential(
        &setup.home(),
        "fake",
        "default",
        &config::Secret::new("sk-stored".into()),
    )
    .unwrap();

    let mut command = setup.fiber(&["ask", "-c", "instructions.global=false", "hi"]);
    command
        .current_dir(setup.workspace())
        .env_remove("FIBER_TEST_FAKE_KEY");
    let run = Output::from(run_to_exit(setup.deadline, "fiber ask", command));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(
        server.requests()[0].header("authorization"),
        Some(fakes::fingerprint("Bearer sk-stored").as_str())
    );
    let body = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    assert!(body.contains("Answer in rhyming couplets."), "{body}");
    assert!(!body.contains("Sign every reply."), "{body}");
}
