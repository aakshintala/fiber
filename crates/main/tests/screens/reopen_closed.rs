//! Binary-level test of opening a session closed through the hub, with
//! the same hub still running (`docs/invocation.md`, "Lifecycle"): from
//! the Home row, `fiber resume <id>` and `fiber continue`.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::path::Path;

use fakes::ProviderServer;
use serde_json::{Value, json};

use crate::support::pty::{Mark, Run};
use crate::support::{self, text_reply, write_json};

const ENV: &[(&str, &str)] = &[("FIBER_TEST_FAKE_KEY", "sk-test")];
const QUIT: &[u8] = b"\x03\x03\r";

fn terminal(setup: &support::Setup, args: &[&str]) -> Run {
    Run::spawn(setup, 120, 32, args, ENV)
}

/// Types `prompt` into the opened session and waits for `reply` and the
/// finished turn, so the session is idle afterwards.
fn prompt(run: &mut Run, prompt: &str, reply: &str) -> Mark {
    let typed = run.write(format!("{prompt}\r").as_bytes());
    run.wait_screen(typed, reply, |grid| grid.contents.contains(reply));
    run.turn_finished(typed)
}

/// Closes the session on screen with `command` and waits for its process
/// to exit.
fn close(setup: &support::Setup, run: &mut Run, command: &str, socket: &Path) -> Mark {
    let typed = run.write(format!("{command}\r").as_bytes());
    let socket = socket.to_owned();
    fakes::wait_until("the closed session to exit", setup.deadline, move || {
        !socket.exists()
    });
    typed
}

/// Leaves the terminal. Reaping it waits for the hub to exit, so the
/// test reaps every run after the last client has left.
fn quit(run: &mut Run) {
    let ended = run.write(QUIT);
    run.wait_screen(ended, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
}

/// Starts `fiber` with `args`, which must open the session showing
/// `earlier`.
fn opened(setup: &support::Setup, args: &[&str], earlier: &str) -> Run {
    let mut run = terminal(setup, args);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let ready = run.ready();
    run.wait_screen(ready, earlier, |grid| grid.contents.contains(earlier));
    run
}

#[test]
fn a_session_closed_through_the_hub_opens_again_while_the_hub_runs() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([
        text_reply("First."),
        text_reply("Second."),
        text_reply("Third."),
        text_reply("Fourth."),
    ])
    .unwrap();
    setup.provider(&server);
    // The first terminal stays connected to the end, so one hub runs
    // throughout and keeps its closed mark.
    let config = setup.home().join("config.json");
    let mut settings: Value = serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    settings["hub"] = json!({"idle_exit_ms": 200});
    write_json(&config, &settings);

    // It starts the hub and the session, then closes it.
    let mut first = terminal(&setup, &[]);
    first.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    first.ready();
    prompt(&mut first, "one", "First.");
    let ids = log::started_sessions(&setup.home());
    let [session] = ids.as_slice() else {
        panic!("one session: {}", ids.len());
    };
    let id = session.id.0.clone();
    let socket = setup.session_socket(&id);
    let closed = close(&setup, &mut first, "/close", &socket);

    // The Home row, over the connection that closed it. `/resume` focuses
    // an exited row, so home must list it as one first.
    first.wait_screen(closed, "the row under exited", |grid| {
        grid.contents.contains("exited · 1")
    });
    let listed = first.write(b"/resume\r");
    first.wait_screen(listed, "the exited row focused", |grid| {
        grid.contents.contains("Delete delete")
    });
    let entered = first.write(b"\r");
    first.wait_screen(entered, "the earlier reply", |grid| {
        grid.contents.contains("First.")
    });
    prompt(&mut first, "two", "Second.");
    close(&setup, &mut first, "/stop", &socket);

    // A terminal that opens nothing leaves the session closed.
    let mut list = terminal(&setup, &["resume"]);
    list.wait_screen_any("the session list", |grid| grid.contents.contains("one"));
    quit(&mut list);
    assert!(!socket.exists(), "nobody opened it");

    let mut run = opened(&setup, &["resume", &id], "Second.");
    prompt(&mut run, "three", "Third.");
    close(&setup, &mut run, "/close", &socket);
    quit(&mut run);

    let mut latest = opened(&setup, &["continue"], "Third.");
    prompt(&mut latest, "four", "Fourth.");
    close(&setup, &mut latest, "/close", &socket);
    quit(&mut latest);

    quit(&mut first);
    for terminal in [list, run, latest, first] {
        assert_eq!(terminal.wait().status.code(), Some(0));
    }
    assert_eq!(server.requests().len(), 4, "each prompt ran one turn");
}
