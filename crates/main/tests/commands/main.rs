//! The `commands` test binary: one module per file in this directory, so a
//! test's name is `<file>::<test>`. A flaky test files its issue under
//! the file (`docs/testing/running.md`, "Flaky tests").

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

#[path = "../extension_harness/mod.rs"]
mod extension_harness;
#[path = "../support/hub_start.rs"]
mod hub_start;
#[path = "../support/mod.rs"]
mod support;

mod archive;
mod change_workspace;
mod changed_files_editor;
mod clear;
mod completion;
mod config;
mod delete;
mod diagnostics;
mod doctor;
mod doctor_command;
mod exit_alias;
mod feedback;
mod import;
mod install_script;
mod name_session;
mod project_path;
mod prune;
mod pwd;
mod release_install;
mod release_notes;
mod release_pack;
mod resume;
mod setup;
mod slash_aliases;
mod startup_log;
mod stdout_errors;
mod tui_silent_exit;
mod tui_startup_failure;
mod update;

/// Once the script that writes `started` runs, moves its shell call to a
/// job with the `background` command, on `client`, which subscribes to
/// `session`.
#[allow(
    clippy::indexing_slicing,
    reason = "a test helper; a failure is the test's"
)]
#[track_caller]
fn move_to_job(client: &support::Socket, session: &str) {
    client.send(
        &serde_json::json!({"id": "c_background", "session_id": session, "command": "background"})
            .to_string(),
    );
    let moved = support::recv_answer(client, "c_background", "the background acknowledgement");
    assert_eq!(moved["kind"], "command_accepted", "{moved}");
}

/// Waits for the script to say it runs through the FIFO `started`.
#[allow(clippy::unwrap_used, reason = "a test helper; a failure is the test's")]
#[track_caller]
fn wait_started(setup: &support::Setup, started: std::path::PathBuf) {
    support::bounded(setup.deadline, "the shell to start", move || {
        std::fs::read_to_string(&started).unwrap()
    });
}
