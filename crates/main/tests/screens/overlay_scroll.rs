//! The overflowing `/feedback` overlay keeps its title and footer fixed
//! while the near-budget fallback link scrolls to the attach instruction.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use serde_json::json;
use support::Setup;
use support::pty::Run;

/// A configured home that skips the model picker without starting a session.
fn setup() -> Setup {
    let setup = Setup::new();
    support::write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [{"text": ["unused"]}]}),
    );
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json", "hub": {"idle_exit_ms": 10000}}),
    );
    setup
}

#[test]
fn feedback_fallback_scrolls_to_the_last_row_with_fixed_title_and_footer() {
    let setup = setup();
    let mut run = Run::spawn(&setup, 80, 24, &[], &[("TERM", "xterm-256color")]);
    // The end of the first frame proves the input reader is running.
    let __pty_mark_1 = run.ready();

    let description = "a".repeat(8192);
    let mut paste = Vec::with_capacity(description.len().saturating_add(32));
    paste.extend_from_slice(b"\x1b[200~/feedback ");
    paste.extend_from_slice(description.as_bytes());
    paste.extend_from_slice(b"\x1b[201~\r");
    let __pty_mark_2 = run.write(&paste);

    run.wait_screen(__pty_mark_2, "feedback at the top of its body", |screen| {
        screen.rows.iter().any(|row| row.contains("Feedback"))
            && screen.rows.iter().any(|row| row.contains("Wrote"))
            && screen
                .rows
                .iter()
                .any(|row| row.contains("y copy link · Esc close"))
            && screen.rows.iter().any(|row| row.contains("PgUp/PgDn page"))
            && screen
                .rows
                .iter()
                .any(|row| row.contains("aaaaaaaa") && row.contains("↓"))
            && !screen
                .rows
                .iter()
                .any(|row| row.contains(contract::feedback::ATTACH_INSTRUCTION))
    });

    // Page repeatedly without sleeping; each stroke is a regular TUI key.
    let __pty_mark_3 = run.write(&b"\x1b[6~".repeat(64));
    run.wait_screen(__pty_mark_3, "the final feedback body row", |screen| {
        screen.rows.iter().any(|row| row.contains("Feedback"))
            && screen
                .rows
                .iter()
                .any(|row| row.contains(contract::feedback::ATTACH_INSTRUCTION))
            && screen
                .rows
                .iter()
                .any(|row| row.contains("y copy link · Esc close"))
            && screen
                .rows
                .iter()
                .any(|row| row.contains("aaaaaaaa") && row.contains("↑"))
            && screen.rows.iter().any(|row| {
                row.contains(contract::feedback::ATTACH_INSTRUCTION) && !row.contains("↓")
            })
    });

    let __pty_mark_4 = run.write(b"\x1b[27u");
    run.wait_screen(
        __pty_mark_4,
        "feedback closes with an empty draft",
        |screen| {
            !screen.rows.iter().any(|row| row.contains("Feedback"))
                && !screen.rows.iter().any(|row| row.contains("[Pasted text"))
                && !screen.rows.iter().any(|row| row.contains("/feedback"))
        },
    );
    let __pty_mark_5 = run.write(b"/quit\r");
    run.wait_screen(__pty_mark_5, "the terminal is restored", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}
