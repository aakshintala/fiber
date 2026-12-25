//! Binary-level test of a crashed session's rail card after a resume
//! (`docs/tui.md`, "The rail"): two terminals on one hub, one that saw the
//! session die and one that resumes it, both show the card live before
//! any new turn.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::sync::{Arc, Mutex};

use fakes::ProviderServer;
use serde_json::json;

use crate::support::pty::{Mark, Run};
use crate::support::{
    self, SessionGuard, Setup, TRUECOLOUR, close_session, connect_hub, hello, start_session,
    write_json,
};

/// Waits until both sessions' cards draw, both live and idle.
fn wait_both_ready(run: &mut Run, after: Mark, what: &str) {
    run.wait_screen(after, what, |grid| {
        grid.contents.contains("kept live")
            && grid.contents.contains("doomed one")
            && grid.rows.iter().filter(|row| row.contains("READY")).count() == 2
            && !grid.contents.contains("CRASHED")
    });
}

/// Leaves the terminal. Reaping it waits for the hub to exit, so the test
/// reaps both runs after the last client has left.
fn quit(run: &mut Run) {
    let ended = run.write(b"\x03\x03\r");
    run.wait_screen(ended, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
}

#[test]
fn a_resumed_crashed_session_is_live_on_every_terminals_rail() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider(&server);
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "hub": {"idle_exit_ms": 1000}}),
    );
    let hub = Arc::new(Mutex::new(None));
    let (control, _) = connect_hub(&setup, &hub);

    // One workspace for both: `fiber resume` finds a session from its
    // project, so the doomed one is killed by id.
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &workspace);
    let kept = start_session(&control, &workspace, "kept live");
    let doomed = start_session(&control, &workspace, "doomed one");

    let mut watching = Run::spawn(&setup, 160, 48, &["resume", &kept], &TRUECOLOUR);
    let ready = watching.ready();
    wait_both_ready(&mut watching, ready, "both sessions idle");

    support::kill_matching(setup.deadline, &doomed).unwrap();
    fakes::try_matching_exits(&doomed, setup.deadline).unwrap();
    watching.wait_screen(ready, "the crashed card", |grid| {
        grid.rows
            .iter()
            .filter(|row| row.contains("CRASHED"))
            .count()
            == 1
    });

    // The resume runs no turn: the two replies above are all there are.
    let crashed = watching.write(b"");
    let mut resuming = Run::spawn(&setup, 160, 48, &["resume", &doomed], &TRUECOLOUR);
    let resumed = resuming.ready();
    wait_both_ready(
        &mut resuming,
        resumed,
        "both cards live where it was resumed",
    );
    wait_both_ready(&mut watching, crashed, "both cards live elsewhere");
    assert_eq!(server.requests().len(), 2, "no turn ran after the resume");

    for id in [&kept, &doomed] {
        close_session(&support::Socket::connect(
            setup.deadline,
            &setup.session_socket(id),
        ));
    }
    guard.wait_gone();
    quit(&mut resuming);
    quit(&mut watching);
    drop(control);
    for terminal in [resuming, watching] {
        assert_eq!(terminal.wait().status.code(), Some(0));
    }
    hub.lock().unwrap().take().expect("the starter ran").wait();
}
