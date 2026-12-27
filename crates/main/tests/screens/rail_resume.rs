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

use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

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
fn workspace_exit_diagnostics_show_session_tails_and_hub_resumes() {
    let setup = Setup::new();
    let workspace = setup.root.path().to_path_buf();
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&workspace));
    let session = sessions.join("s_test");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(
        session.join("events.jsonl"),
        "{\"kind\":\"fiber_started\"}\n{\"kind\":\"fiber_exited\"}\n",
    )
    .unwrap();
    std::fs::create_dir_all(setup.home().join("logs")).unwrap();
    std::fs::write(
        setup.home().join("logs/hub.log"),
        "{\"code\":\"session_resumed\"}\n{\"code\":\"other\"}\n",
    )
    .unwrap();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), workspace.to_str().unwrap());
    let text = support::workspace_exit_diagnostics(&guard.home, &guard.workspace);
    assert!(text.contains("session s_test:"), "{text}");
    assert!(text.contains("fiber_started"), "{text}");
    assert!(text.contains("fiber_exited"), "{text}");
    assert!(text.contains("session_resumed"), "{text}");
    assert!(!text.contains("other"), "{text}");
}

/// Interposes on the next terminal connection, holding its first real
/// `commands` line without blocking later lines or the terminal's frames.
/// No binary hook is needed: the already-connected clients keep their sockets.
fn hold_commands(setup: &Setup) -> mpsc::Receiver<(UnixStream, String)> {
    let socket = setup.home().join("run/hub");
    let moved = setup.home().join("run/held-hub");
    std::fs::rename(&socket, &moved).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let deadline = setup.deadline;
    let (held, line) = mpsc::channel();
    thread::spawn(move || {
        let (terminal, _) = listener.accept().unwrap();
        let hub = UnixStream::connect(&moved).unwrap();
        std::fs::remove_file(&socket).unwrap();
        std::fs::rename(&moved, &socket).unwrap();
        drop(listener);
        for stream in [&terminal, &hub] {
            stream.set_read_timeout(Some(deadline.left())).unwrap();
            stream.set_write_timeout(Some(deadline.left())).unwrap();
        }
        let mut replies = hub.try_clone().unwrap();
        let mut output = terminal.try_clone().unwrap();
        let forwarding = thread::spawn(move || {
            // Disconnects can interrupt forwarding or close an already-closed socket.
            std::io::copy(&mut replies, &mut output).unwrap_or(0);
            output.shutdown(Shutdown::Both).unwrap_or(());
        });
        let mut input = BufReader::new(terminal);
        let mut hub = hub;
        let mut held = Some(held);
        loop {
            let mut line = String::new();
            match input.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            if value.get("command").and_then(serde_json::Value::as_str) == Some("commands")
                && let Some(held) = held.take()
            {
                held.send((hub.try_clone().unwrap(), line)).unwrap();
                continue;
            }
            if hub.write_all(line.as_bytes()).is_err() {
                break;
            }
        }
        // A held line cannot keep the client alive: EOF drops all its
        // pending commands, just as an ordinary terminal disconnect does.
        hub.shutdown(Shutdown::Both).unwrap_or(());
        forwarding.join().unwrap();
    });
    line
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
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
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
    let held = hold_commands(&setup);
    let mut resuming = Run::spawn(&setup, 160, 48, &["resume", &doomed], &TRUECOLOUR);
    let resumed = resuming.ready();
    wait_both_ready(
        &mut resuming,
        resumed,
        "both cards live where it was resumed",
    );
    wait_both_ready(&mut watching, crashed, "both cards live elsewhere");
    assert_eq!(server.requests().len(), 2, "no turn ran after the resume");
    let (mut late, line) = setup
        .deadline
        .recv(&held)
        .expect("commands held after READY");

    // READY is not a command-drain barrier: it drew while this real
    // terminal's commands line was held. Lifecycle in docs/invocation.md
    // permits a late line to be "re-routed after the clean exit".
    let watch = support::HubLogWatch::register(&setup.home().join("logs/hub.log")).unwrap();
    quit(&mut resuming);
    quit(&mut watching);
    support::wait_for_watched_line(
        &watch,
        setup.deadline,
        "both terminals disconnected, leaving only control",
        |log| {
            let connected = log.matches("\"client_connected\"").count();
            let disconnected = log.matches("\"client_disconnected\"").count();
            connected >= 3 && connected == disconnected + 1
        },
    );
    // `client_disconnected` follows the read loop, unregister and
    // close_all in hub::connection::serve_from. No full subscribe or
    // rerouted line from either terminal can start a session after it.
    for id in [&kept, &doomed] {
        close_session(&support::Socket::connect(
            setup.deadline,
            &setup.session_socket(id),
        ));
    }
    assert!(
        late.write_all(line.as_bytes()).is_err(),
        "the held commands line cannot reach the hub after the terminal leaves"
    );
    guard.wait_gone();
    drop(control);
    for terminal in [resuming, watching] {
        assert_eq!(terminal.wait().status.code(), Some(0));
    }
    hub.lock().unwrap().take().expect("the starter ran").wait();
}
