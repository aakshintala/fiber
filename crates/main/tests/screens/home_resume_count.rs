//! Binary-level test of home's exited count after an exited session is
//! resumed from home in the same terminal (`docs/tui.md`, "The session
//! list"): "A session coming back to life asks the exited count again".

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]

use std::sync::{Arc, Mutex};

use fakes::ProviderServer;
use serde_json::json;

use crate::support::pty::Run;
use crate::support::{
    self, SessionGuard, Setup, TRUECOLOUR, close_session, connect_hub, hello, start_session,
    write_json,
};

#[test]
fn a_session_resumed_from_home_leaves_the_exited_count() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "hub": {"idle_exit_ms": 1000}}),
    );
    let hub = Arc::new(Mutex::new(None));
    let (control, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let ids = ["one", "two", "three"].map(|name| start_session(&control, &workspace, name));
    assert!(
        server.await_requests(3, setup.deadline),
        "each session ran its turn"
    );
    for id in &ids {
        close_session(&support::Socket::connect(
            setup.deadline,
            &setup.session_socket(id),
        ));
    }

    let mut run = Run::spawn(&setup, 120, 32, &["resume"], &TRUECOLOUR);
    run.wait_screen_any("three exited sessions", |grid| {
        grid.contents.contains("exited · 3")
    });
    // Down to the second exited row, then Enter resumes it here.
    run.write(b"\x1b[B");
    run.write(b"\r");
    let ready = run.ready();
    run.wait_screen(ready, "the resumed session's conversation", |grid| {
        grid.contents.contains("Hello.")
    });
    let left = run.write(b"\x1b[D\x1b[D");
    run.wait_screen(left, "two exited sessions and no more row", |grid| {
        grid.contents.contains("1 live")
            && grid.contents.contains("exited · 2")
            && !grid.contents.contains("1 more")
    });

    let ended = run.write(b"\x03\x03\r");
    run.wait_screen(ended, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    for id in &ids {
        let socket = setup.session_socket(id);
        if socket.exists() {
            close_session(&support::Socket::connect(setup.deadline, &socket));
        }
    }
    guard.wait_gone();
    drop(control);
    assert_eq!(run.wait().status.code(), Some(0));
    hub.lock().unwrap().take().unwrap().wait();
}
