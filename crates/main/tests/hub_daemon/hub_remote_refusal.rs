//! A command refused from a paired device never runs (`docs/invocation.md`,
//! "Remote clients" and "Replying").
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]
use crate::hub_remote_config::{Ws, accepted};
use crate::hub_start;
use crate::support;

use fakes::ProviderServer;
use serde_json::{Value, json};
use std::fs;
use support::*;

/// Reads the device's lines until one of `kind`.
fn until_kind(client: &Ws, setup: &Setup, kind: &str) -> Value {
    loop {
        let line = client.text(setup);
        assert_ne!(line["kind"], "command_rejected", "{line}");
        if line["kind"] == kind {
            return line;
        }
    }
}

#[test]
fn a_command_refused_from_a_paired_device_does_not_run() {
    let setup = Setup::new();
    let marker = setup.workspace().join("refused-marker");
    let command = format!("touch '{}'", marker.display());
    let server = ProviderServer::start([
        stream(&[function_call(
            "refused",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "ask", "tool": "shell", "prefix": command})
        ),
    )
    .unwrap();
    let served = hub_start::serve_installed(
        &setup,
        hub_start::ATTEMPTS,
        &mut hub_start::free_port,
        &mut |port| {
            write_json(
                &setup.home().join("config.json"),
                &json!({"hub":{"port":port},"model":"fake/m","model_lists":{"models_dev":false}}),
            );
            setup.fiber(&["hub", "serve", "--installed"])
        },
    );
    let paired = run_to_exit(
        setup.deadline,
        "pair phone",
        setup.fiber(&["hub", "pair", "phone"]),
    );
    assert!(paired.status.success(), "{paired:?}");
    let code = String::from_utf8(paired.stdout).unwrap().trim().to_owned();
    let mut pairing = Ws::connect(&setup, served.port);
    assert_eq!(pairing.text(&setup)["kind"], "hub_hello");
    pairing.send(
        &setup,
        json!({"id":"p","command":"pair","args":{"code":code}}),
    );
    let token = accepted(pairing.text(&setup))["token"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(pairing);
    let mut device = Ws::connect(&setup, served.port);
    assert_eq!(device.text(&setup)["kind"], "hub_hello");
    device.send(
        &setup,
        json!({"id":"a","command":"authenticate","args":{"token":token}}),
    );
    accepted(device.text(&setup));

    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    device.send(
        &setup,
        json!({"id":"s","command":"start","args":{"workspace":workspace}}),
    );
    let session = accepted(until_kind(&device, &setup, "command_accepted"))["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    device.send(
        &setup,
        json!({"id":"sub","session_id":session,"command":"subscribe","args":{"level":"full"}}),
    );
    until_kind(&device, &setup, "command_accepted");
    device.send(
        &setup,
        json!({"id":"m","session_id":session,"command":"prompt","args":{"content":[{"type":"text","text":"run it"}]}}),
    );
    let asked = until_kind(&device, &setup, "permission_requested");
    let request = asked["payload"]["request_id"].as_str().unwrap();
    device.send(
        &setup,
        json!({"id":"r","session_id":session,"command":"reply","args":{"request_id":request,"decision":"deny"}}),
    );
    let done = until_kind(&device, &setup, "tool_call_completed");
    assert_eq!(done["payload"]["status"], "denied", "{done}");
    until_kind(&device, &setup, "turn_completed");
    assert!(!marker.exists(), "the refused command created its marker");

    device.send(
        &setup,
        json!({"id":"c","session_id":session,"command":"close"}),
    );
    until_kind(&device, &setup, "fiber_exited");
    drop(device);
    guard.wait_gone();
    served.process.kill("TERM");
    assert_eq!(served.process.wait().code(), Some(143));
}
