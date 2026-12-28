//! Recovery after a session process dies during a turn, including a torn log tail.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test assertions"
)]

use std::fs::{self, OpenOptions};
use std::io::Write;

use fakes::ProviderServer;
use serde_json::json;

use crate::support::{self, pty::Run, text_reply};

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "t-2792: quarantined on macOS; finds no session process there, not yet shown fixed"
)]
fn killed_mid_turn_with_a_torn_tail_resumes_in_terminal_and_ask() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([
        text_reply("Earlier answer."),
        support::journey::stalled(),
        text_reply("Terminal answer."),
        text_reply("Ask answer."),
    ])
    .unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}}),
    );

    let mut first = Run::spawn(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    first.ready();
    let prompt = first.write(b"Remember the amber lighthouse.\r");
    first.wait_screen(prompt, "the earlier answer", |grid| {
        grid.contents.contains("Earlier answer.")
    });
    first.turn_finished(prompt);
    let sessions = log::started_sessions(&setup.home());
    assert_eq!(sessions.len(), 1);
    let id = sessions[0].id.0.clone();

    let pending = first.write(b"A turn interrupted by a crash.\r");
    first.wait_screen(pending, "the stalled reply", |grid| {
        grid.contents.contains("Working")
    });
    // Match the id, not the workspace path, which can be spelled more than one way.
    let session_match = format!("--id={id}");
    let pids = fakes::matching(&session_match, setup.deadline.left() / 2).unwrap();
    assert_eq!(pids.len(), 1, "one session process: {pids:?}");
    assert!(fakes::kill_pid(pids[0], "KILL").unwrap());
    fakes::try_matching_exits(&session_match, setup.deadline).unwrap();
    let quit = first.write(b"\x03\x03\r");
    first.wait_screen(quit, "the restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    first.wait();

    let log = support::session_dir(&setup, &id).join("events.jsonl");
    let tear = || {
        let mut file = OpenOptions::new().append(true).open(&log).unwrap();
        file.write_all(b"{\"kind\":\"torn").unwrap();
    };
    tear();
    let mut resumed = Run::spawn(
        &setup,
        120,
        32,
        &["resume", &id],
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    );
    resumed.wait_screen_any("the earlier conversation", |grid| {
        grid.contents.contains("Remember the amber lighthouse.")
            && grid.contents.contains("Earlier answer.")
    });
    let next = resumed.write(b"Continue in the terminal.\r");
    resumed.wait_screen(next, "the new terminal answer", |grid| {
        grid.contents.contains("Terminal answer.")
    });
    resumed.turn_finished(next);
    let quit = resumed.write(b"\x03\x03\r");
    resumed.wait_screen(quit, "the restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    resumed.wait();

    tear();
    let mut ask = setup.fiber(&["ask", "--resume", &id, "Continue through ask."]);
    ask.current_dir(setup.workspace());
    let answer = support::run_from(support::run_to_exit(
        setup.deadline,
        "fiber ask --resume",
        ask,
    ));
    assert_eq!(answer.code, Some(0), "stderr: {}", answer.stderr);
    assert!(
        answer
            .lines
            .iter()
            .any(|line| line.to_string().contains("Ask answer."))
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    for (index, prompt) in [
        (2, "Continue in the terminal."),
        (3, "Continue through ask."),
    ] {
        let body = String::from_utf8_lossy(&requests[index].body);
        for expected in ["Remember the amber lighthouse.", "Earlier answer.", prompt] {
            assert!(
                body.contains(expected),
                "request missing {expected}: {body}"
            );
        }
    }
    let log_text = fs::read_to_string(log).unwrap();
    assert!(
        !log_text.contains("{\"kind\":\"torn"),
        "the torn fragments were truncated"
    );
    for line in log_text.lines() {
        serde_json::from_str::<serde_json::Value>(line).unwrap();
    }
}
