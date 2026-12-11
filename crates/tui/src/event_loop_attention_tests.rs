//! Tests for the attention bytes at the loop level: an `attention` line's
//! bytes reach the tty after the frame, and a failed write keeps the
//! terminal running.

use super::Input;
use super::tests::{feed, new_loop};
use crate::link::Line;
use contract::HubEventKind;
use ratatui::backend::TestBackend;
use std::fs::File;

/// One waiting `attention` line for `s_aaaaaaaaaaaaaaaa`.
fn waiting() -> Input {
    Input::Hub(Line::Hub(contract::HubLine {
        kind: HubEventKind::Attention,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({
            "session_id": "s_aaaaaaaaaaaaaaaa",
            "name": "fix tests",
            "workspace": "/w",
            "reason": "waiting",
            "summary": "approval: Run cargo test",
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    }))
}

#[test]
fn an_attention_line_writes_its_bytes_after_the_frame() {
    let dir = fakes::TempDir::new("tui-attention");
    let path = dir.path().join("tty");
    let tty = File::create(&path).unwrap_or_else(|err| panic!("create: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    lp.app.set_osc9(true);
    assert_eq!(feed(&mut lp, vec![waiting()]), 0);
    let bytes = std::fs::read(&path).unwrap_or_else(|err| panic!("read: {err}"));
    let needle = "\x1b]9;Fiber: fix tests needs you: approval: Run cargo test\x07";
    assert_eq!(
        bytes
            .windows(needle.len())
            .filter(|window| *window == needle.as_bytes())
            .count(),
        1
    );
}

#[test]
fn a_failed_write_keeps_the_terminal_running() {
    let dir = fakes::TempDir::new("tui-attention-failed");
    let path = dir.path().join("tty");
    File::create(&path).unwrap_or_else(|err| panic!("create: {err}"));
    // Open read-only, so every write fails.
    let tty = File::open(&path).unwrap_or_else(|err| panic!("open: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    assert_eq!(
        feed(&mut lp, vec![waiting(), Input::Bytes(b"x".to_vec())]),
        0
    );
    assert_eq!(lp.app.take_alerts(), Vec::<u8>::new());
    assert_eq!(lp.app.draft(), "x");
}

/// One finished `attention` line for `s_aaaaaaaaaaaaaaaa`.
fn finished() -> Input {
    Input::Hub(Line::Hub(contract::HubLine {
        kind: HubEventKind::Attention,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: serde_json::json!({
            "session_id": "s_aaaaaaaaaaaaaaaa",
            "name": "fix tests",
            "workspace": "/w",
            "reason": "finished",
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    }))
}

fn running_turn() -> Input {
    Input::Hub(Line::Session(crate::app::testkit::envelope(
        "s_aaaaaaaaaaaaaaaa",
        "turn_started",
        serde_json::json!({"input": [{"type": "message", "source": "driver",
            "content": [{"type": "text", "text": "prompt"}]}]}),
    )))
}

fn completed_turn() -> Input {
    Input::Hub(Line::Session(crate::app::testkit::envelope(
        "s_aaaaaaaaaaaaaaaa",
        "turn_completed",
        serde_json::json!({"outcome": "completed"}),
    )))
}

#[test]
fn finished_attention_does_not_write_before_the_turn_completes() {
    let dir = fakes::TempDir::new("tui-attention-title-running");
    let path = dir.path().join("tty");
    let tty = File::create(&path).unwrap_or_else(|err| panic!("create: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));

    assert_eq!(feed(&mut lp, vec![running_turn(), finished()]), 0);

    let bytes = std::fs::read(&path).unwrap_or_else(|err| panic!("read: {err}"));
    let finished_title = "\x1b]2;✓ fiber · finished\x07";
    let title_prefix = b"\x1b]2;";
    assert!(
        bytes
            .windows(title_prefix.len())
            .any(|window| window == title_prefix),
        "no window title was written: {bytes:?}"
    );
    assert!(
        !bytes
            .windows(finished_title.len())
            .any(|window| window == finished_title.as_bytes()),
        "finished title was written while the turn was running: {bytes:?}"
    );
}

#[test]
fn the_attention_title_is_written_once_and_restored_after() {
    let dir = fakes::TempDir::new("tui-attention-title");
    let path = dir.path().join("tty");
    let tty = File::create(&path).unwrap_or_else(|err| panic!("create: {err}"));
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), Some(tty));
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(
        feed(
            &mut lp,
            vec![
                running_turn(),
                completed_turn(),
                finished(),
                Input::Hub(Line::Hub(super::tests::hello())),
                Input::Bytes(b"x".to_vec()),
            ]
        ),
        0
    );
    let bytes = std::fs::read(&path).unwrap_or_else(|err| panic!("read: {err}"));
    let finished = "\x1b]2;✓ fiber · finished\x07";
    let plain = "\x1b]2;fiber\x07";
    let at = |needle: &str| {
        bytes
            .windows(needle.len())
            .position(|window| window == needle.as_bytes())
    };
    // Written once: the unrelated hub line writes nothing again.
    assert_eq!(
        bytes
            .windows(finished.len())
            .filter(|window| *window == finished.as_bytes())
            .count(),
        1
    );
    // The stroke restores the normal title after it.
    let (Some(before), Some(after)) = (at(finished), at(plain)) else {
        panic!("titles: {bytes:?}");
    };
    assert!(after > before);
}

#[test]
fn a_left_press_anywhere_ends_a_finished_title() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    lp.app
        .attach(contract::SessionId("s_aaaaaaaaaaaaaaaa".to_owned()));
    assert_eq!(
        feed(
            &mut lp,
            vec![
                running_turn(),
                completed_turn(),
                finished(),
                Input::Bytes("\x1b[<0;30;5M\x1b[<0;30;5m".as_bytes().to_vec()),
            ]
        ),
        0
    );
    assert_eq!(lp.app.title(), "fiber");
}

/// An event that writes nothing never waits behind a Kitty chunk: empty
/// alerts return before taking the terminal-output lock.
#[test]
fn empty_alerts_write_nothing_without_the_output_lock() {
    let (mut lp, _) = new_loop(TestBackend::new(60, 12), None);
    assert!(lp.app.take_alerts().is_empty());
    let (queued_tx, queued_rx) = std::sync::mpsc::channel();
    lp.tty_lock.set_queued_hook(queued_tx);
    lp.write_alerts();
    assert!(
        queued_rx.try_recv().is_err(),
        "an event that writes nothing must not wait behind a Kitty chunk"
    );
}
