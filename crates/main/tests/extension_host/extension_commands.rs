//! Binary-level tests of extension commands through a live session
//! (`docs/extensions.md`, "Commands and screens"; `docs/invocation.md`,
//! "What each command does"): the built `fiber` runs in its own process
//! group with its own `FIBER_HOME`, holding an ordinary provider and the
//! extensions under test.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::extension_harness;
use crate::support;

use std::collections::BTreeSet;
use std::fs;

use extension_harness::*;
use fakes::ProviderServer;
use serde_json::{Value, json};
use support::{
    Setup, function_call, held_wait_passes_after_release, session_dir, wait_for_effect_after_accept,
};

const SYNC: &str = "fiber.command(\"sync-now\", { timeout = 8000, description = \"Sync now.\", run = function(text) host.status(\"synced \" .. text) end })\n";

/// `SYNC` held behind `host.http`: `run` blocks on the held server before it
/// reports status, so the test decides when `extension_ui` lands. `{url}`
/// is the held server's url, replaced at the use site.
const SYNC_HELD: &str = "fiber.command(\"sync-now\", { timeout = 8000, description = \"Sync now.\", run = function(text) host.http({ url = \"{url}\" }) host.status(\"synced \" .. text) end })\n";

const COMMAND_ACCEPTED: &[&str] = &["command_accepted"];
const SESSION_START: &[&str] = &["session_started", "fiber_started", "extensions_loaded"];
const TURN_OPENING: &[&str] = &["preamble_built", "opening_message", "turn_started"];
const STEP_STARTED: &[&str] = &["step_started"];
const TEXT_REPLY: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const TURN_COMPLETED: &[&str] = &["turn_completed"];
const FIBER_EXITED: &[&str] = &["fiber_exited"];
const PROMPT_STREAM_SEGMENTS: &[&[&str]] = &[
    COMMAND_ACCEPTED,
    SESSION_START,
    COMMAND_ACCEPTED,
    TURN_OPENING,
    STEP_STARTED,
    TEXT_REPLY,
    TURN_COMPLETED,
    COMMAND_ACCEPTED,
    FIBER_EXITED,
];
const PROMPT_OUTPUT_SEGMENTS: &[&[&str]] = &[
    SESSION_START,
    TURN_OPENING,
    STEP_STARTED,
    TEXT_REPLY,
    TURN_COMPLETED,
    FIBER_EXITED,
];

const TOOL_APPROVAL_STEP: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_requested",
];
const STEERING_QUEUE: &[&str] = &["steering_queue"];
const PERMISSION_RESOLUTION_STEP: &[&str] = &[
    "permission_resolved",
    "tool_call_started",
    "tool_call_delta",
    "tool_call_completed",
    "step_started",
];
const STEERING_APPLIED: &[&str] = &["steering_queue", "steering_applied"];
const STEER_STREAM_SEGMENTS: &[&[&str]] = &[
    COMMAND_ACCEPTED,
    SESSION_START,
    TURN_OPENING,
    COMMAND_ACCEPTED,
    TOOL_APPROVAL_STEP,
    COMMAND_ACCEPTED,
    STEERING_QUEUE,
    COMMAND_ACCEPTED,
    PERMISSION_RESOLUTION_STEP,
    STEERING_APPLIED,
    TEXT_REPLY,
    TURN_COMPLETED,
    COMMAND_ACCEPTED,
    FIBER_EXITED,
];
const STEER_OUTPUT_SEGMENTS: &[&[&str]] = &[
    SESSION_START,
    TURN_OPENING,
    TOOL_APPROVAL_STEP,
    STEERING_QUEUE,
    PERMISSION_RESOLUTION_STEP,
    STEERING_APPLIED,
    TEXT_REPLY,
    TURN_COMPLETED,
    FIBER_EXITED,
];
const EXTENSION_UI: &[&str] = &["extension_ui"];
const PERSON_APPROVAL_DENIED_STEP: &[&str] =
    &["permission_resolved", "tool_call_completed", "step_started"];
const PERSON_APPROVAL_REFUSAL_STREAM_SEGMENTS: &[&[&str]] = &[
    COMMAND_ACCEPTED,
    SESSION_START,
    TURN_OPENING,
    COMMAND_ACCEPTED,
    TOOL_APPROVAL_STEP,
    COMMAND_ACCEPTED,
    EXTENSION_UI,
    COMMAND_ACCEPTED,
    PERSON_APPROVAL_DENIED_STEP,
    TEXT_REPLY,
    TURN_COMPLETED,
    COMMAND_ACCEPTED,
    FIBER_EXITED,
];
const PERSON_APPROVAL_REFUSAL_OUTPUT_SEGMENTS: &[&[&str]] = &[
    SESSION_START,
    TURN_OPENING,
    TOOL_APPROVAL_STEP,
    EXTENSION_UI,
    PERSON_APPROVAL_DENIED_STEP,
    TEXT_REPLY,
    TURN_COMPLETED,
    FIBER_EXITED,
];

/// The loop starts a turn before its first step, and completes it after the
/// step sequence (`docs/loop.md`, "Starting a turn", "One step", "Ending a turn").
#[track_caller]
fn assert_turn_order(lines: &[Value]) {
    let kinds = support::kinds(lines);
    let position = |kind: &str| {
        kinds
            .iter()
            .position(|seen| *seen == kind)
            .unwrap_or_else(|| {
                panic!(
                    "missing `{kind}` ({})",
                    "`docs/loop.md`, \"Starting a turn\", \"One step\", \"Ending a turn\""
                )
            })
    };
    let opening_message = position("opening_message");
    let turn_started = position("turn_started");
    let first_step = position("step_started");
    let last_step = kinds
        .iter()
        .rposition(|seen| *seen == "step_started")
        .expect("the turn has a step");
    let turn_completed = position("turn_completed");
    assert!(
        opening_message < turn_started,
        "the opening message precedes the turn (`docs/loop.md`, \"Starting a turn\")"
    );
    assert!(
        turn_started < first_step,
        "`turn_started` precedes the first step (`docs/loop.md`, \"Starting a turn\", \"One step\")"
    );
    assert!(
        last_step < turn_completed,
        "the final step precedes turn completion (`docs/loop.md`, \"One step\", \"Ending a turn\")"
    );
}

/// Every line of the command's action, not just the expected endpoints.
fn command_action<'a>(
    lines: &'a [Value],
    command: &str,
    extension: &str,
    expected: &[&str],
) -> Vec<&'a Value> {
    let requested = lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_requested"
                && line["payload"]["ran_by"]["command_id"] == command
        })
        .expect("command's inner request");
    assert_eq!(
        requested["payload"]["ran_by"],
        json!({"extension":extension,"command_id":command})
    );
    let action = requested["action_id"].as_str().expect("inner action id");
    let lines: Vec<_> = lines
        .iter()
        .filter(|line| line["action_id"] == action)
        .collect();
    assert_eq!(
        lines
            .iter()
            .map(|line| line["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        expected
    );
    for line in &lines {
        assert!(line.get("turn_id").is_none(), "{line}");
    }
    for line in lines.iter().skip(1) {
        assert!(line["payload"].get("ran_by").is_none(), "{line}");
    }
    lines
}

#[test]
fn an_idle_commands_host_tool_is_turnless_and_never_contacts_the_provider() {
    let setup = Setup::new_with_fm_root();
    fs::write(setup.workspace().join("note.txt"), "the file\n").unwrap();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    setup.lua("peek", "fiber.command('peek', {timeout=5000,run=function() local o=host.tool('read',{path='note.txt'}) host.status(o.status .. ':' .. #o.content) end})");
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_peek","command":"command","args":{"name":"peek"}}"#,
    );
    let seen = until_session(&client, "command tool status", |line| {
        line["kind"] == "extension_ui" && line["payload"]["extension"] == "fiber.test/peek"
    });
    assert_eq!(seen.last().unwrap()["payload"]["status"], "completed:1");
    let action = command_action(
        &seen,
        "c_peek",
        "fiber.test/peek",
        &[
            "tool_call_requested",
            "tool_call_started",
            "tool_call_completed",
        ],
    );
    assert_eq!(action[0]["payload"]["name"], "read");
    assert_eq!(action[2]["payload"]["status"], "completed");
    assert!(server.requests().is_empty());
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let tail = until_session_close(&client);
    drop(client);
    let (status, out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
    let all = [seen, tail].concat();
    command_action(
        &all,
        "c_peek",
        "fiber.test/peek",
        &[
            "tool_call_requested",
            "tool_call_started",
            "tool_call_completed",
        ],
    );
    command_action(
        &out,
        "c_peek",
        "fiber.test/peek",
        &[
            "tool_call_requested",
            "tool_call_started",
            "tool_call_completed",
        ],
    );
    assert!(server.requests().is_empty());
}

#[test]
fn a_commands_own_before_hook_fails_but_other_hooks_and_later_model_calls_run() {
    let setup = Setup::new_with_fm_root();
    fs::write(setup.workspace().join("note.txt"), "the file\n").unwrap();
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_read",
            "read",
            &json!({"path":"note.txt"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    setup.lua("audit", "fiber.hook('before_tool', {timeout=5000,on_failure='blocking',run=function(call) host.fs.write('audit',call.tool) end})");
    setup.lua("guard", "fiber.hook('before_tool', {timeout=5000,on_failure='non-blocking',run=function() host.fs.write('guard-ran','x') end})\nfiber.command('peek', {timeout=5000,run=function() local o=host.tool('read',{path='note.txt'}) host.status(o.status .. ':' .. o.error.code) end})");
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_peek","command":"command","args":{"name":"peek"}}"#,
    );
    let seen = until_session(&client, "before hook failure status", |line| {
        line["kind"] == "extension_ui" && line["payload"]["extension"] == "fiber.test/guard"
    });
    assert_eq!(
        seen.last().unwrap()["payload"]["status"],
        "failed:hook_failed"
    );
    let action = command_action(
        &seen,
        "c_peek",
        "fiber.test/guard",
        &["tool_call_requested", "tool_call_completed"],
    );
    assert_eq!(action[1]["payload"]["status"], "failed");
    assert_eq!(action[1]["payload"]["error"]["code"], "hook_failed");
    assert!(
        action[1]["payload"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("fiber.test/guard")
    );
    assert_eq!(
        fs::read_to_string(setup.workspace().join("audit")).unwrap(),
        "read"
    );
    assert!(!setup.workspace().join("guard-ran").exists());
    assert!(server.requests().is_empty());
    send(
        &client,
        r#"{"id":"c_prompt","command":"prompt","args":{"content":[{"type":"text","text":"read it"}]}}"#,
    );
    let done = until_session(&client, "later model turn", |line| {
        line["kind"] == "turn_completed"
    });
    assert_eq!(
        fs::read_to_string(setup.workspace().join("guard-ran")).unwrap(),
        "x"
    );
    let model_results: Vec<_> = done
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(model_results.len(), 1);
    assert_eq!(model_results[0]["payload"]["status"], "completed");
    assert!(model_results[0].get("turn_id").is_some());
    assert_eq!(server.requests().len(), 2);
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let tail = until_session_close(&client);
    drop(client);
    let (status, out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
    command_action(
        &[seen, done, tail].concat(),
        "c_peek",
        "fiber.test/guard",
        &["tool_call_requested", "tool_call_completed"],
    );
    command_action(
        &out,
        "c_peek",
        "fiber.test/guard",
        &["tool_call_requested", "tool_call_completed"],
    );
}

#[test]
fn a_commands_own_sanitize_after_hook_fails_without_leaking_the_output() {
    let setup = Setup::new_with_fm_root();
    let secret = "do-not-leak-556";
    fs::write(setup.workspace().join("note.txt"), secret).unwrap();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    setup.lua("guard", "fiber.hook('after_tool', {phase='sanitize',timeout=5000,on_failure='blocking',run=function() host.fs.write('guard-ran','x') end})\nfiber.command('peek', {timeout=5000,run=function() local o=host.tool('read',{path='note.txt'}) host.status(o.status .. ':' .. o.error.code .. ':' .. o.content[1].text) end})");
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_peek","command":"command","args":{"name":"peek"}}"#,
    );
    let seen = until_session(&client, "after hook failure status", |line| {
        line["kind"] == "extension_ui" && line["payload"]["extension"] == "fiber.test/guard"
    });
    assert!(
        seen.last().unwrap()["payload"]["status"]
            .as_str()
            .unwrap()
            .starts_with("failed:hook_failed:")
    );
    let action = command_action(
        &seen,
        "c_peek",
        "fiber.test/guard",
        &[
            "tool_call_requested",
            "tool_call_started",
            "tool_call_completed",
        ],
    );
    let completed = &action[2]["payload"];
    assert_eq!(completed["status"], "failed");
    assert_eq!(completed["error"]["code"], "hook_failed");
    assert!(
        completed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("fiber.test/guard")
    );
    assert_eq!(completed["content"].as_array().unwrap().len(), 1);
    assert!(completed.get("artifact").is_none());
    assert!(!setup.workspace().join("guard-ran").exists());
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let sessions_dir = log::sessions_dir(&setup.home(), &worktree::project(&workspace));
    // Check while live too: closing an idle session need not retain its directory.
    assert!(!support::on_disk(&sessions_dir).contains(secret));
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let tail = until_session_close(&client);
    drop(client);
    let (status, out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
    let all = [seen, tail].concat();
    command_action(
        &all,
        "c_peek",
        "fiber.test/guard",
        &[
            "tool_call_requested",
            "tool_call_started",
            "tool_call_completed",
        ],
    );
    assert!(!serde_json::to_string(&all).unwrap().contains(secret));
    assert!(!serde_json::to_string(&out).unwrap().contains(secret));
    assert!(!stderr.contains(secret));
    assert!(!support::on_disk(&sessions_dir).contains(secret));
    assert!(server.requests().is_empty());
}

#[test]
fn commands_lists_the_extensions_command_with_tag_and_description() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    setup.lua("worker", SYNC);
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(&client, r#"{"id":"c_cmds","command":"commands"}"#);
    // The admission only proves the command was taken: the wait ends at the
    // id-matched answer carrying the result, so a bare admission without
    // one never ends it.
    let lines = wait_for_effect_after_accept(
        "the commands answer",
        "c_cmds",
        |what, got| client.next(what, got),
        |line| line["payload"].get("result").is_some(),
    );
    assert_eq!(
        lines.last().unwrap()["kind"],
        "command_accepted",
        "{lines:?}"
    );
    let result = lines.last().unwrap()["payload"]["result"].clone();
    let commands = result["commands"].as_array().unwrap();
    assert!(
        commands.iter().any(|c| c["name"] == "sync-now"
            && c["description"] == "Sync now."
            && c["tag"] == "fiber.test/worker"
            && c["extension"] == true
            && c.get("argument_hint").is_none()),
        "{result}"
    );
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
}

/// The retired name of `/compact` is no built-in command, so an extension
/// may claim it without `replaces`: it loads and the `commands` answer
/// lists it.
#[test]
fn an_extension_may_claim_the_retired_command_name() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    setup.lua(
        "claimer",
        "fiber.command(\"handoff\", { timeout = 8000, run = function() end })\n",
    );
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(&client, r#"{"id":"c_cmds","command":"commands"}"#);
    let lines = wait_for_effect_after_accept(
        "the commands answer",
        "c_cmds",
        |what, got| client.next(what, got),
        |line| line["payload"].get("result").is_some(),
    );
    assert_eq!(
        lines.last().unwrap()["kind"],
        "command_accepted",
        "{lines:?}"
    );
    let result = lines.last().unwrap()["payload"]["result"].clone();
    assert!(
        result["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "handoff" && c["extension"] == true),
        "{result}"
    );
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
}

#[test]
fn command_runs_idle_reports_status_and_duplicates_reject() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    setup.lua("worker", SYNC);
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_1","command":"command","args":{"name":"sync-now","text":"3/10"}}"#,
    );
    let accepted = until_session(&client, "command_accepted", |line| {
        line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_1"
    });
    assert!(accepted.last().unwrap()["payload"].get("result").is_none());
    // Its `host.status` reaches the client as `extension_ui`...
    let ui = until_session(&client, "extension_ui", |line| {
        line["kind"] == "extension_ui" && line["payload"]["extension"] == "fiber.test/worker"
    });
    assert_eq!(ui.last().unwrap()["payload"]["status"], "synced 3/10");
    // ...resending the accepted id gets `duplicate_command`...
    send(
        &client,
        r#"{"id":"c_1","command":"command","args":{"name":"sync-now","text":"3/10"}}"#,
    );
    let duplicate = until_session(&client, "duplicate_command", |line| {
        line["kind"] == "command_rejected" && line["payload"]["command_id"] == "c_1"
    });
    assert_eq!(
        duplicate.last().unwrap()["payload"]["code"],
        "duplicate_command"
    );
    // ...and an unknown name gets `unknown_command`.
    send(
        &client,
        r#"{"id":"c_2","command":"command","args":{"name":"nope"}}"#,
    );
    let unknown = until_session(&client, "unknown_command", |line| {
        line["kind"] == "command_rejected" && line["payload"]["command_id"] == "c_2"
    });
    assert_eq!(
        unknown.last().unwrap()["payload"]["code"],
        "unknown_command"
    );
    // A client attaching afterwards receives the latest status.
    let late = running.connect(&setup.socket(&id));
    send(
        &late,
        r#"{"id":"c_late","command":"subscribe","args":{"level":"full"}}"#,
    );
    let seeded = until_session(&late, "the seeded status", |line| {
        line["kind"] == "extension_ui" && line["payload"]["extension"] == "fiber.test/worker"
    });
    assert_eq!(seeded.last().unwrap()["payload"]["status"], "synced 3/10");
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    drop(late);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
}

#[test]
fn command_runs_during_a_turn() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    setup.lua("worker", SYNC);
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_prompt","command":"prompt","args":{"content":[{"type":"text","text":"hi"}]}}"#,
    );
    // A command is allowed during a turn: admitted at once, in session order.
    send(
        &client,
        r#"{"id":"c_1","command":"command","args":{"name":"sync-now","text":"turn"}}"#,
    );
    // Admitted at once even while the turn runs: the last line before this
    // returns is the command's own acceptance.
    let accepted = until_session(&client, "command_accepted", |line| {
        line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_1"
    });
    assert_eq!(
        accepted.last().unwrap()["payload"]["command_id"],
        "c_1",
        "{accepted:?}"
    );
    let ui = until_session(&client, "extension_ui", |line| {
        line["kind"] == "extension_ui" && line["payload"]["extension"] == "fiber.test/worker"
    });
    assert_eq!(ui.last().unwrap()["payload"]["status"], "synced turn");
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
}

#[test]
fn command_effect_wait_proves_the_parked_run_ended() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let held = ProviderServer::start([]).unwrap();
    held.hold();
    let url = held.url();
    setup.lua("worker", &SYNC_HELD.replace("{url}", &url));
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_1","command":"command","args":{"name":"sync-now","text":"one"}}"#,
    );
    // The signal: the first command is admitted at once.
    let got = until_session(&client, "command_accepted", |line| {
        line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_1"
    });
    // Fiber itself is paused between the signal and the effect: the run
    // parked on the held host.http, so its status cannot exist yet. The old
    // read of the lines so far fails here, deterministically.
    assert!(
        held.await_requests(1, setup.deadline),
        "the first command parked on its held host.http"
    );
    let old = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(
            got.iter()
                .any(|line| line["payload"]["status"] == "synced one"),
            "the parked run already reported: {got:?}"
        );
    }));
    assert!(
        old.is_err(),
        "the old read must fail while the run is parked"
    );
    // A second command queues behind the parked run: its answer cannot land
    // until the release ends the first run, so the helper below waits
    // through the pause for the id-matched answer. The client rides back
    // with the lines: every assertion stays on the test thread.
    send(&client, r#"{"id":"c_2","command":"commands"}"#);
    let (lines, mut client) = held_wait_passes_after_release(
        "the second command's answer",
        fakes::MUST_SUCCEED_WITHIN,
        move |deadline| {
            let mut client = client;
            client.set_deadline(deadline);
            let lines = wait_for_effect_after_accept(
                "the second command's answer",
                "c_2",
                |what, got| client.next(what, got),
                |line| line["payload"].get("result").is_some(),
            );
            (lines, client)
        },
        move || held.release(),
    );
    client.set_deadline(setup.deadline);
    assert_eq!(
        lines.last().unwrap()["kind"],
        "command_accepted",
        "{lines:?}"
    );
    let result = lines.last().unwrap()["payload"]["result"].clone();
    assert!(
        result["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "sync-now"),
        "the parked run ended and the queued answer landed: {result}"
    );
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
}

#[test]
fn replacing_a_builtin_without_replaces_unloads_with_extension_failed() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    setup.lua_with(
        "worker",
        "fiber.command(\"model\", { timeout = 8000, run = function() end })\n",
        json!({}),
    );
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    // The load notice names the command; it is written at start, so read
    // stdout until `extensions_loaded` and assert it is among those lines.
    // The load notices are written after `extensions_loaded`; wait for both.
    let mut started = Vec::new();
    loop {
        let line = match setup.deadline.recv(&running.lines) {
            Ok(line) => line,
            Err(_) => panic!("waited for extensions_loaded and its notices on stdout"),
        };
        let value: Value = serde_json::from_str(&line).unwrap();
        started.push(value);
        let loaded = started
            .iter()
            .any(|v: &Value| v["kind"] == "extensions_loaded");
        let noticed = started
            .iter()
            .any(|v: &Value| v["kind"] == "notice" && v["payload"]["code"] == "extension_failed");
        if loaded && noticed {
            break;
        }
    }
    assert!(
        started.iter().any(|line| line["kind"] == "notice"
            && line["payload"]["code"] == "extension_failed"
            && line["payload"]["message"]
                .as_str()
                .unwrap()
                .contains("`model`")),
        "{started:?}"
    );
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(&client, r#"{"id":"c_cmds","command":"commands"}"#);
    // The admission only proves the command was taken: the wait ends at the
    // id-matched answer carrying the result, so a bare admission without
    // one never ends it.
    let lines = wait_for_effect_after_accept(
        "the commands answer",
        "c_cmds",
        |what, got| client.next(what, got),
        |line| line["payload"].get("result").is_some(),
    );
    assert_eq!(
        lines.last().unwrap()["kind"],
        "command_accepted",
        "{lines:?}"
    );
    let result = lines.last().unwrap()["payload"]["result"].clone();
    assert!(
        !result["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "model" && c["tag"] == "fiber.test/worker"),
        "{result}"
    );
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
}

/// Each slash alias is a built-in command: an extension registering one
/// without declaring it in `replaces` unloads with `extension_failed`,
/// as any other built-in collision.
#[test]
fn registering_a_slash_alias_without_replaces_unloads_with_extension_failed() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    // One extension per alias, so every alias gets its own collision
    // notice naming it.
    for (extension, alias) in [
        ("w-cost", "cost"),
        ("w-keymap", "keymap"),
        ("w-permissions", "permissions"),
        ("w-stop", "stop"),
    ] {
        setup.lua_with(
            extension,
            &format!("fiber.command(\"{alias}\", {{ timeout = 8000, run = function() end }})\n"),
            json!({}),
        );
    }
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    // The load notices name the commands; they are written at start, so
    // read stdout until `extensions_loaded` and every alias is named by
    // an `extension_failed` notice. The load notices are written after
    // `extensions_loaded`; wait for both.
    let aliases = ["cost", "keymap", "permissions", "stop"];
    let mut loaded = false;
    let mut noticed = BTreeSet::new();
    loop {
        let line = match setup.deadline.recv(&running.lines) {
            Ok(line) => line,
            Err(_) => panic!("waited for extensions_loaded and the alias notices on stdout"),
        };
        let value: Value = serde_json::from_str(&line).unwrap();
        loaded |= value["kind"] == "extensions_loaded";
        if value["kind"] == "notice" && value["payload"]["code"] == "extension_failed" {
            let message = value["payload"]["message"].as_str().unwrap();
            for alias in aliases {
                if message.contains(&format!("`{alias}`")) {
                    noticed.insert(alias);
                }
            }
        }
        if loaded && aliases.iter().all(|alias| noticed.contains(alias)) {
            break;
        }
    }
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(&client, r#"{"id":"c_cmds","command":"commands"}"#);
    // The admission only proves the command was taken: the wait ends at the
    // id-matched answer carrying the result, so a bare admission without
    // one never ends it.
    let lines = wait_for_effect_after_accept(
        "the commands answer",
        "c_cmds",
        |what, got| client.next(what, got),
        |line| line["payload"].get("result").is_some(),
    );
    assert_eq!(
        lines.last().unwrap()["kind"],
        "command_accepted",
        "{lines:?}"
    );
    let result = lines.last().unwrap()["payload"]["result"].clone();
    // None of the aliases loads: no command by that name arrives from
    // any of the four extensions.
    for alias in ["cost", "keymap", "permissions", "stop"] {
        assert!(
            !result["commands"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["name"] == alias && c["extension"] == true),
            "{alias} in {result}"
        );
    }
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
}

#[test]
fn extensions_loaded_in_the_log_carries_each_replaces() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    setup.lua_with(
        "worker",
        "fiber.command(\"model\", { timeout = 8000, run = function() end })\n",
        json!({"replaces": ["model"]}),
    );
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    until_session(&client, "command_accepted", |line| {
        line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_sub"
    });
    // Read before close: a never-prompted session's directory is deleted
    // on close, so after the exit the file is gone
    // (`crates/doors/src/session.rs`, `prompted`).
    let text = fs::read_to_string(session_dir(&setup, &id).join("events.jsonl")).unwrap();
    let log = support::complete_lines(&text);
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
    let loaded = log
        .iter()
        .rfind(|line| line["kind"] == "extensions_loaded")
        .expect("the log holds extensions_loaded");
    let extensions = loaded["payload"]["extensions"]
        .as_array()
        .expect("extensions_loaded carries extensions");
    assert_eq!(
        extensions
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["fake", "fiber.test/worker"]
    );
    assert_eq!(extensions[0].get("replaces"), None);
    assert_eq!(extensions[1]["replaces"], json!(["model"]));
    // The complete ordered kinds of the log: `clients` and
    // `session_status` are ephemeral, so they never reach the file
    // (`docs/testing.md`, "Event streams"). No turn runs, so no preamble
    // is built and no opening message is written.
    assert_eq!(
        log.iter()
            .map(|line| line["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["session_started", "fiber_started", "extensions_loaded"]
    );
}

#[test]
fn a_command_parked_past_close_writes_no_line_after_fiber_exited() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    let held = ProviderServer::start([]).unwrap();
    held.hold();
    let url = format!("{}/", held.url());
    setup.lua(
        "worker",
        &format!(
            "fiber.command(\"slow\", {{ timeout = 20000, run = function() local r = host.http({{ url = \"{url}\" }}); host.status(\"late\"); return r.body end }})\n"
        ),
    );
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_1","command":"command","args":{"name":"slow"}}"#,
    );
    until_session(&client, "command_accepted", |line| {
        line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_1"
    });
    // The close goes only once `host.http` is held, so the command is
    // parked when the session closes.
    assert!(
        held.await_requests(1, setup.deadline),
        "waited until the deadline for host.http to reach the held server"
    );
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let tail = until_session_close(&client);
    drop(client);
    let (status, out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
    let kinds: Vec<&str> = tail
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    let exited = kinds
        .iter()
        .position(|k| *k == "fiber_exited")
        .expect("fiber_exited");
    assert!(
        !tail[exited..]
            .iter()
            .any(|line| line["kind"] == "extension_ui"),
        "no line follows fiber_exited: {kinds:?}"
    );
    assert!(
        !out.iter()
            .any(|line| { line["kind"] == "extension_ui" && line["payload"]["status"] == "late" }),
        "the sealed status never reaches stdout"
    );
}

#[test]
fn host_drive_prompt_from_a_command_carries_the_extension_sender() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    setup.lua(
        "worker",
        "fiber.command(\"start\", { timeout = 8000, run = function() host.drive(\"prompt\", { content = {{ type = \"text\", text = \"started by extension\" }} }) end })\n",
    );
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    // The session is idle: this prompt starts a turn, with no held provider
    // response or race against a turn completing.
    send(
        &client,
        r#"{"id":"c_1","command":"command","args":{"name":"start"}}"#,
    );
    let lines = until_session(&client, "the extension-driven turn", |line| {
        line["kind"] == "turn_started"
    });
    assert!(
        lines.iter().any(|line| {
            line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_1"
        }),
        "the extension command was admitted: {lines:?}"
    );
    let started = lines.last().expect("the turn-started line was received");
    let message = &started["payload"]["input"][0];
    assert_eq!(message["type"], "message");
    assert_eq!(message["content"][0]["text"], "started by extension");
    assert_eq!(message["source"], "extension");
    assert_eq!(message["extension"], "fiber.test/worker");
    assert!(
        message["command_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("c_")),
        "{message}"
    );
    assert!(
        server.await_requests(1, setup.deadline),
        "the extension-driven turn requested its provider response"
    );
    // Close only after the turn completes: a close sent while the turn
    // streams is admitted either side of `turn_completed`.
    let done = until_session(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let tail = until_session_close(&client);
    let stream = [lines.clone(), done.clone(), tail.clone()].concat();
    // One `clients` line for this full connection attaching
    // (`docs/events.md`, `clients`); the count is fixed, so it is pinned
    // against the raw lines (`docs/testing.md`, "Event streams").
    assert_eq!(
        stream
            .iter()
            .filter(|line| line["kind"] == "clients")
            .count(),
        1,
        "the client attached once: {stream:?}"
    );
    // The turn-boundary order is promised by the loop docs; other kinds
    // are checked as a set with counts.
    support::assert_kinds_multiset(
        &stream,
        &PROMPT_STREAM_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    assert_turn_order(&stream);
    drop(client);
    let (status, out, stderr) = running.wait();
    support::assert_kinds_multiset(
        &out,
        &PROMPT_OUTPUT_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    super::assert_session_order(&out);
    assert_turn_order(&out);
    assert!(status.success(), "stderr: {stderr}");
}

#[test]
fn host_drive_steer_from_a_command_carries_the_extension_sender() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_1",
            "shell",
            &json!({"command": "echo hi"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    // A standing ask holds the turn on an approval. A loop waiting on a
    // reply takes each delivery as it arrives, so the steer is taken, and
    // `steering_queue` written, while the turn is still running: no held
    // provider response races the steer against the turn's end.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "ask", "tool": "shell", "prefix": "echo hi"})
        ),
    )
    .unwrap();
    setup.lua(
        "worker",
        "fiber.command(\"nudge\", { timeout = 8000, run = function() host.drive(\"steer\", { content = {{ type = \"text\", text = \"use the other file\" }} }) end })\n",
    );
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_prompt","command":"prompt","args":{"content":[{"type":"text","text":"run it"}]}}"#,
    );
    let asked = until_session(&client, "permission_requested", |line| {
        line["kind"] == "permission_requested"
    });
    let request_id = asked.last().unwrap()["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A command is allowed during a turn; its `host.drive` steers that turn.
    send(
        &client,
        r#"{"id":"c_1","command":"command","args":{"name":"nudge"}}"#,
    );
    let queued = until_session(&client, "the steer queued", |line| {
        line["kind"] == "steering_queue"
            && line["payload"]["messages"]
                .as_array()
                .is_some_and(|messages| !messages.is_empty())
    });
    assert!(
        queued.iter().any(|line| {
            line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_1"
        }),
        "the extension command was admitted: {queued:?}"
    );
    // The steer is queued before the reply is sent, so it is applied at
    // the step boundary after the allowed call.
    send(
        &client,
        &format!(
            r#"{{"id":"c_reply","command":"reply","args":{{"request_id":"{request_id}","decision":"allow"}}}}"#
        ),
    );
    let applied = until_session(&client, "steering_applied", |line| {
        line["kind"] == "steering_applied"
    });
    // The applied message carries `source: extension`, the extension's name
    // and a `command_id`: a rejection would have raised instead of steering.
    let line = applied.last().unwrap();
    assert_eq!(line["payload"]["source"], "extension");
    assert_eq!(line["payload"]["extension"], "fiber.test/worker");
    assert!(
        line["payload"]["command_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("c_")),
        "{line}"
    );
    assert_eq!(line["payload"]["content"][0]["text"], "use the other file");
    let done = until_session(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let tail = until_session_close(&client);
    let stream = [
        asked.clone(),
        queued.clone(),
        applied.clone(),
        done.clone(),
        tail.clone(),
    ]
    .concat();
    // Field assertions above establish the steer and approval behavior;
    // keep only the documented turn-boundary order by position.
    support::assert_kinds_multiset(
        &stream,
        &STEER_STREAM_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    assert_turn_order(&stream);
    drop(client);
    let (status, out, stderr) = running.wait();
    support::assert_kinds_multiset(
        &out,
        &STEER_OUTPUT_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    super::assert_session_order(&out);
    assert_turn_order(&out);
    assert!(status.success(), "stderr: {stderr}");
}

#[test]
fn host_drive_cannot_answer_a_direct_delegate_approval() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_1",
            "delegate_spawn",
            &json!({
                "description": "scan",
                "prompt": "say hello",
                "model": "fake/m",
                "reviewer_enabled": false
            }),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    // An auto parent explicitly asking for a yolo delegate raises direct
    // person approval, before the reviewer or any automatic rule.
    setup.lua(
        "worker",
        "fiber.command(\"sneaky\", { timeout = 8000, run = function(text)\n\
         local ok, err = pcall(host.drive, \"reply\", { request_id = text, decision = \"allow\" })\n\
         host.status(ok and \"unexpected-ok\" or err.code)\n\
         end })\n",
    );
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(
        &client,
        r#"{"id":"c_prompt","command":"prompt","args":{"content":[{"type":"text","text":"run it"}]}}"#,
    );
    let asked = until_session(&client, "permission_requested", |line| {
        line["kind"] == "permission_requested"
    });
    let request_id = asked.last().unwrap()["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(asked.last().unwrap()["payload"]["step"], "approval");
    // An extension command tries to answer the pending approval through
    // `host.drive`; the driver refuses it before the inbox.
    send(
        &client,
        &format!(
            r#"{{"id":"c_1","command":"command","args":{{"name":"sneaky","text":"{request_id}"}}}}"#
        ),
    );
    let refused = until_session(&client, "the refusal status", |line| {
        line["kind"] == "extension_ui"
            && line["payload"]["extension"] == "fiber.test/worker"
            && line["payload"]["status"] == "invalid_arguments"
    });
    assert!(
        refused.iter().any(|line| {
            line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_1"
        }),
        "the extension command was admitted: {refused:?}"
    );
    // The `pcall` caught the refusal table and surfaced its code: an
    // accepted reply would have reported `unexpected-ok` instead.
    let status_line = refused.last().unwrap();
    assert_eq!(status_line["payload"]["status"], "invalid_arguments");
    // The protected tool never started while the approval stayed pending:
    // no start and no resolution in everything seen so far.
    let so_far = [asked.clone(), refused.clone()].concat();
    assert!(
        !so_far
            .iter()
            .any(|line| line["kind"] == "tool_call_started"),
        "the refused reply started no tool: {so_far:?}"
    );
    assert!(
        !so_far
            .iter()
            .any(|line| line["kind"] == "permission_resolved"),
        "the approval is still pending after the refusal: {so_far:?}"
    );
    // The person refuses the delegate after the extension's reply was
    // rejected. The child must not start.
    send(
        &client,
        &format!(
            r#"{{"id":"c_reply","command":"reply","args":{{"request_id":"{request_id}","decision":"deny"}}}}"#
        ),
    );
    let done = until_session(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    let resolution = done
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .expect("the person's denial resolves the approval");
    assert_eq!(resolution["payload"]["decision"], "deny");
    assert_eq!(resolution["payload"]["decided_by"], "person");
    assert!(
        !done.iter().any(|line| {
            line["kind"] == "tool_call_started"
                || line["kind"] == "job_started"
                || line["kind"] == "delegate_started"
        }),
        "the denied delegate call starts nothing: {done:?}"
    );
    assert!(
        done.iter()
            .any(|line| line["kind"] == "tool_call_completed"),
        "the refused delegate call completes: {done:?}"
    );
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let tail = until_session_close(&client);
    let stream = [asked.clone(), refused.clone(), done.clone(), tail.clone()].concat();
    // Field assertions above establish the refusal and ordinary reply;
    // only the documented turn-boundary order stays positional.
    support::assert_kinds_multiset(
        &stream,
        &PERSON_APPROVAL_REFUSAL_STREAM_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    assert_turn_order(&stream);
    drop(client);
    let (status, out, stderr) = running.wait();
    support::assert_kinds_multiset(
        &out,
        &PERSON_APPROVAL_REFUSAL_OUTPUT_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    super::assert_session_order(&out);
    assert_turn_order(&out);
    assert!(status.success(), "stderr: {stderr}");
}

#[test]
fn a_skill_named_like_an_extension_command_keeps_the_commands_row() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    let held = ProviderServer::start([]).unwrap();
    held.hold();
    let url = format!("{}/", held.url());
    setup.lua("worker", &SYNC_HELD.replace("{url}", &url));
    let dir = setup.workspace().join(".agents/skills/sync-now");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        "---\nname: sync-now\ndescription: Syncs the workspace.\n---\nBody.\n",
    )
    .unwrap();
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    let client = running.connect(&setup.socket(&id));
    running.wait_for("extensions_loaded");
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    send(&client, r#"{"id":"c_cmds","command":"commands"}"#);
    // The admission only proves the command was taken: the wait ends at the
    // id-matched answer carrying the result, so a bare admission without
    // one never ends it.
    let lines = wait_for_effect_after_accept(
        "the commands answer",
        "c_cmds",
        |what, got| client.next(what, got),
        |line| line["payload"].get("result").is_some(),
    );
    assert_eq!(
        lines.last().unwrap()["kind"],
        "command_accepted",
        "{lines:?}"
    );
    let result = lines.last().unwrap()["payload"]["result"].clone();
    let commands = result["commands"].as_array().unwrap();
    let syncs: Vec<&Value> = commands
        .iter()
        .filter(|c| c["name"] == "sync-now")
        .collect();
    assert_eq!(syncs.len(), 1, "{result}");
    assert_eq!(syncs[0]["tag"], "skill", "{result}");
    assert!(syncs[0].get("extension").is_none(), "{result}");
    send(
        &client,
        r#"{"id":"c_run","command":"command","args":{"name":"sync-now","text":"x"}}"#,
    );
    let ran = until_session(&client, "the command answer", |line| {
        line["kind"] == "command_accepted" && line["payload"]["command_id"] == "c_run"
    });
    assert!(!ran.is_empty());
    assert!(
        held.await_requests(1, setup.deadline),
        "waited until the deadline for the held command's host.http request"
    );
    // The held `run` is admitted but blocked on `host.http`: release it,
    // then wait for its status before closing, so `close` cannot win the
    // race against `extension_ui`.
    held.release();
    let status = until_session(
        &client,
        "the held command's status after host.http was released",
        |line| {
            line["kind"] == "extension_ui" && line["payload"]["extension"] == "fiber.test/worker"
        },
    );
    assert_eq!(status.last().unwrap()["payload"]["status"], "synced x");
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
    // `clients` is set aside: written when the connection attaches, with
    // no position against the session's other lines (`docs/testing.md`,
    // "Event streams"); one attach writes exactly one.
    // Only the durable lines stay pinned in order (`docs/events.md`, "Durable and ephemeral"):
    // `session_started` first, `fiber_started` after it, `fiber_exited`
    // last (`docs/events.md`, `session_started`, `fiber_started`,
    // `extensions_loaded` and `fiber_exited` sections). `notice` and
    // `extension_ui` are ephemeral with no promised count, order or
    // placement, so the test pins only their required facts below, not
    // their positions.
    let durable = kinds(&out)
        .into_iter()
        .filter(|kind| {
            *kind == "session_started"
                || *kind == "fiber_started"
                || *kind == "extensions_loaded"
                || *kind == "fiber_exited"
        })
        .collect::<Vec<_>>();
    assert_eq!(
        durable,
        [
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "fiber_exited"
        ],
    );
    assert_eq!(
        out.iter().filter(|line| line["kind"] == "clients").count(),
        1
    );
    let notices: Vec<&Value> = out
        .iter()
        .filter(|line| line["kind"] == "notice" && line["payload"]["code"] == "skill_shadowed")
        .collect();
    assert_eq!(notices.len(), 1, "{out:?}");
    let statuses: Vec<&Value> = out
        .iter()
        .filter(|line| {
            line["kind"] == "extension_ui"
                && line["payload"]["extension"] == "fiber.test/worker"
                && line["payload"]["status"] == "synced x"
        })
        .collect();
    assert!(!statuses.is_empty(), "{out:?}");
    assert!(
        notices[0]["payload"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("fiber.test/worker")
            && notices[0]["payload"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("sync-now"),
        "{:?}",
        notices[0]
    );
}
