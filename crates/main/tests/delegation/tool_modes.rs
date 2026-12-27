//! Which tools a delegate and a fork are sent when some are switched off
//! (`docs/tools.md`, "Which tools the model sees"): a spawned delegate
//! resolves its own configuration with the parent's `-c` entries, a fork
//! sends its parent's preamble, and a repository switches nothing.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::delegate_provider_message::{
    arm, providers, run_ask, run_ask_with, spawn_call, standing_allow,
};
use crate::support;

use fakes::{ProviderServer, Request};
use serde_json::{Value, json};
use support::{function_call, hello, stream};

/// The names of the tools `request` declares.
fn declared(request: &Request) -> Vec<String> {
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn repository_switching_read_off(setup: &support::Setup) {
    support::write_json(
        &setup.root.path().join(".fiber/config.json"),
        &json!({"tools_default": "off", "tools": {"read": {"mode": "off"}}}),
    );
}

#[test]
fn a_spawned_delegate_resolves_its_own_modes_with_the_parents_overrides() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent =
        ProviderServer::start([stream(&[spawn_call("pb/m")]), hello(), hello(), hello()]).unwrap();
    let child = ProviderServer::start([hello()]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m", "enabled": false},
            "tools": {"write": {"mode": "off"}}}),
    );
    repository_switching_read_off(&setup);

    let run = run_ask(&setup, "delegate it");
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);

    assert!(!child.requests().is_empty(), "{:?}", run.lines);
    let sent = declared(&child.requests()[0]);
    assert!(sent.contains(&"read".to_owned()), "{sent:?}");
    assert!(sent.contains(&"edit".to_owned()), "{sent:?}");
    assert!(!sent.contains(&"write".to_owned()), "{sent:?}");
    let notices: Vec<&str> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "notice")
        .filter_map(|line| line["payload"]["message"].as_str())
        .collect();
    for key in ["`tools_default`", "`tools.read.mode`"] {
        assert!(
            notices.iter().any(|message| message.contains(key)),
            "{key}: {notices:?}"
        );
    }
}

#[test]
fn a_spawned_delegate_carries_the_parents_run_modes() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent =
        ProviderServer::start([stream(&[spawn_call("pb/m")]), hello(), hello(), hello()]).unwrap();
    let child = ProviderServer::start([hello()]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m", "enabled": false}}),
    );

    let run = run_ask_with(
        &setup,
        &[
            "-c",
            "tools_default=off",
            "-c",
            "tools.delegate_spawn.mode=on",
            "-c",
            "tools.read.mode=on",
        ],
        "delegate it",
    );
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);

    assert!(!child.requests().is_empty(), "{:?}", run.lines);
    let mut sent = declared(&child.requests()[0]);
    sent.sort();
    assert_eq!(sent, ["delegate_spawn", "read"]);
}

#[test]
fn a_fork_sends_its_parents_tools() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let fork = function_call(
        "call_fork",
        "delegate_fork",
        &json!({"description": "scan", "prompt": "say hello"}),
    );
    let parent =
        ProviderServer::start([stream(&[fork]), hello(), hello(), hello(), hello()]).unwrap();
    let child = ProviderServer::start([hello()]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m", "enabled": false},
            "tools": {"write": {"mode": "off"}, "ask_user": {"mode": "off"}}}),
    );

    let run = run_ask(&setup, "fork it");
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);

    let requests = parent.requests();
    let first = declared(&requests[0]);
    assert!(first.contains(&"delegate_fork".to_owned()), "{first:?}");
    assert!(first.contains(&"edit".to_owned()), "{first:?}");
    for off in ["write", "ask_user"] {
        assert!(!first.contains(&off.to_owned()), "{first:?}");
    }
    let forked = requests
        .iter()
        .find(|request| String::from_utf8_lossy(&request.body).contains("you are a fork"))
        .expect("the fork sent a request");
    assert_eq!(declared(forked), first);
    // The fork's task leaves out the `ask_user` sentence.
    let body = String::from_utf8_lossy(&forked.body);
    assert!(!body.contains("Ask with `ask_user`"), "{body}");
}
