//! The branch in a repository with no commits, on the real terminal: the
//! side panel (`docs/tui.md`, "Git") and `/status`.

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]

use crate::support;
use crate::support::pty::Run;
use support::Setup;

#[test]
fn the_panel_and_status_show_the_branch_before_the_first_commit() {
    let setup = Setup::new();
    support::git(
        setup.deadline,
        &setup.workspace(),
        &["init", "--quiet", "--initial-branch=unborn-trunk"],
    );
    support::write_json(
        &setup.workspace().join("s.json"),
        &serde_json::json!({"steps": [{"text": ["Ready."]}]}),
    );
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({
            "model": "scripted/s.json",
            "hub": {"idle_exit_ms": 200},
            "tui": {"rail": {"shown": false}}
        }),
    );
    let mut run = Run::spawn(&setup, 200, 32, &[], &[]);
    run.ready();

    let prompt = run.write(b"start session\r");
    run.turn_finished(prompt);
    run.wait_screen(prompt, "the side panel's branch", |grid| {
        grid.rows
            .iter()
            .any(|row| row.contains("git  unborn-trunk"))
    });

    let status = run.write(b"/status\r");
    run.wait_screen(status, "the branch beside /status's workspace", |grid| {
        grid.contents.contains("· unborn-trunk")
    });

    // Esc as the kitty keyboard protocol encodes it, so it cannot join the
    // next key.
    let closed = run.write(b"\x1b[27u");
    run.wait_screen(closed, "the closed /status view", |grid| {
        !grid.contents.contains("Esc close")
    });
    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}
