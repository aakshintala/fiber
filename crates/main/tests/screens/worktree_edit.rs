//! Binary-level journey of work in a separate worktree from the terminal
//! (`docs/tui.md`, "Home"): the new worktree switch, an edit, an interrupt
//! and a close, after which the worktree still holds the edit
//! (`docs/delegates.md`, "Worktrees").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use support::pty::Run;
use support::{Setup, function_call, git, stream};

/// The `session_started` payload of the one session under `setup`'s home.
fn started(setup: &Setup) -> Value {
    let mut found = Vec::new();
    for project in fs::read_dir(setup.home().join("projects"))
        .unwrap()
        .flatten()
    {
        let Ok(sessions) = fs::read_dir(project.path().join("sessions")) else {
            continue;
        };
        for session in sessions.flatten() {
            let log = fs::read_to_string(session.path().join("events.jsonl")).unwrap();
            found.extend(
                log.lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .filter(|line| line["kind"] == "session_started"),
            );
        }
    }
    assert_eq!(found.len(), 1, "one session");
    found.remove(0)
}

#[test]
fn an_interrupted_worktree_session_keeps_its_edit_after_close() {
    let setup = Setup::new();
    let edit = stream(&[function_call(
        "e1",
        "edit",
        &json!({"path": "notes.txt", "edits": [{"old_text": "bravo", "new_text": "BRAVO"}]}),
    )]);
    // The reply after the edit never finishes, so Esc finds the turn
    // running.
    let stalled = Response::stall(200, "", 100_000).header("content-type", "text/event-stream");
    let server = ProviderServer::start([edit, stalled]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "hub": {"idle_exit_ms": 1000}}),
    );
    let workspace = setup.workspace();
    let before = "alpha\nbravo\ncharlie\n";
    fs::write(workspace.join("notes.txt"), before).unwrap();
    git(setup.deadline, &workspace, &["init", "--quiet"]);
    git(setup.deadline, &workspace, &["add", "."]);
    git(
        setup.deadline,
        &workspace,
        &["commit", "--quiet", "-m", "first"],
    );

    let mut run = Run::spawn(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    let ready = run.ready();
    run.wait_screen(ready, "the worktree switch", |screen| {
        screen.contents.contains("[ ] new worktree")
    });
    // ↓ focuses the workspace chip, → the switch beside it, Enter toggles.
    let focus = run.write(b"\x1b[B\x1b[C\r");
    run.wait_screen(focus, "the switch on", |screen| {
        screen.contents.contains("[x] new worktree")
    });
    let guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.home().display().to_string(),
    );
    let sent = run.write(b"edit it\r");
    run.wait_screen(sent, "the running turn", |screen| {
        screen.contents.contains("Esc to interrupt")
    });
    assert!(
        server.await_requests(2, setup.deadline),
        "the edit's result reached the provider"
    );
    let escape = run.write(b"\x1b[27u");
    run.wait_screen(escape, "the interrupted turn", |screen| {
        screen.contents.contains("interrupted")
    });
    let first = started(&setup);
    let id = first["session_id"].as_str().unwrap().to_owned();
    run.write(b"/close\r");
    let socket = setup.home().join("run").join(&id);
    let (done, gone) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while socket.exists() {
            std::thread::yield_now();
        }
        done.send(()).unwrap_or(());
    });
    assert!(
        setup.deadline.recv(&gone).is_ok(),
        "waited until the deadline for the closed session to exit"
    );
    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
    guard.wait_gone();

    let path = PathBuf::from(first["payload"]["workspace"].as_str().unwrap());
    let branch = first["payload"]["worktree"]["branch"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(path.join("notes.txt")).unwrap(),
        "alpha\nBRAVO\ncharlie\n"
    );
    assert!(!git(setup.deadline, &workspace, &["branch", "--list", branch]).is_empty());
    assert_eq!(
        fs::read_to_string(workspace.join("notes.txt")).unwrap(),
        before
    );
}
