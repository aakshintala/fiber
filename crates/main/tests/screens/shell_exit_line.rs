//! The `!` shell command's completed row on the real terminal (`docs/tui.md`, "The input box").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;
use crate::support::pty::{Grid, Run};
use support::Setup;

/// A session that answers its first prompt without a live provider.
fn setup() -> Setup {
    let setup = Setup::new();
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
    setup
}

/// Whether the screen has a row with exactly `text` after trimming its padding.
fn has_row(grid: &Grid, text: &str) -> bool {
    grid.rows.iter().any(|row| row.trim() == text)
}

#[test]
fn bang_exit_code_is_shown_once() {
    let setup = setup();
    let mut run = Run::spawn(&setup, 120, 32, &[], &[]);
    run.ready();

    // Start a session first; `!` is handled as a shell command on an
    // attached session, not as a request to create one.
    let prompt = run.write(b"start session\r");
    run.turn_finished(prompt);

    let command = run.write(b"!echo hi; exit 3\r");
    let screen = run.wait_screen(command, "the completed `!` shell row", |grid| {
        has_row(grid, "! echo hi; exit 3") && has_row(grid, "hi") && has_row(grid, "exit 3")
    });
    assert!(
        has_row(&screen, "hi"),
        "the shell output is shown: {}",
        screen.contents
    );
    let exit_rows = screen
        .rows
        .iter()
        .filter(|row| row.trim() == "exit 3")
        .count();
    assert_eq!(
        exit_rows, 1,
        "the shell exit appears once: {}",
        screen.contents
    );
    assert!(
        !screen.contents.contains("Exit code 3."),
        "the duplicate error is absent: {}",
        screen.contents
    );

    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}
