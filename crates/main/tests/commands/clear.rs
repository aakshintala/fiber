//! Binary-level tests of `/clear` (`docs/tui.md`, "Clearing"): mid-turn
//! `/clear` switches to a new empty session at once while the old one
//! closes politely, and clearing past an asided approval asks first.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::sync::{Arc, Mutex};

use serde_json::json;
use support::pty::Run;
use support::{
    DetachedHub, SessionGuard, Setup, Socket, connect_detached_hub, session_dir, stop_detached,
    subscribe, until, until_after, write_json,
};

/// The pty size the journeys draw on.
const COLS: u16 = 160;
const ROWS: u16 = 48;

/// A config naming the workspace script, with the hub exiting once no
/// client stays connected: the run and the watchers hold it up while the
/// test moves, and quitting lets it go. A waiting session stays waiting
/// until the test moves it.
fn scripted(setup: &Setup, steps: serde_json::Value) {
    write_json(&setup.workspace().join("s.json"), &json!({"steps": steps}));
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json"}),
    );
}

/// A global standing rule file with one rule.
fn allow_rule(setup: &Setup, rule: serde_json::Value) {
    fs::write(setup.home().join("rules"), format!("{rule}\n")).unwrap();
}

/// The ids of the sessions stored under the workspace, sorted.
fn stored(setup: &Setup) -> Vec<String> {
    let dir = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    stored_at(&dir).unwrap_or_else(|| panic!("session directory {} does not exist", dir.display()))
}

/// The stored session ids, or `None` while the first session directory is
/// still being created.
fn stored_at(dir: &std::path::Path) -> Option<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => panic!("read session directory {}: {error}", dir.display()),
    };
    let mut ids: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    ids.sort();
    Some(ids)
}

/// Waits for exactly `count` sessions to be stored before reading their ids.
fn wait_stored(setup: &Setup, count: usize) -> Vec<String> {
    let dir = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    fakes::wait_until("the stored session rows", setup.deadline, move || {
        stored_at(&dir).is_some_and(|ids| ids.len() == count)
    });
    stored(setup)
}

/// The new session's log holds no user text: the clear attached an empty
/// conversation.
fn assert_empty_conversation(setup: &Setup, id: &str, what: &str) {
    let log = fs::read_to_string(session_dir(setup, id).join("events.jsonl")).unwrap();
    assert!(
        !log.contains(what),
        "the new session never saw the old prompt: {log}"
    );
}

/// Quits the terminal to the resume line and waits for a clean exit.
fn quit(mut run: Run, hub: Arc<Mutex<Option<DetachedHub>>>) {
    let __pty_mark_1 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_1,
        "the primary screen with the resume line",
        |grid| {
            !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
        },
    );
    stop_detached(&hub);
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// Tears the hub down once the assertions hold: the attached terminal
/// quits, and the run's wait plus the guard reap whatever session
/// processes remain. A leftover session may already have exited once the
/// terminal detached, so no close goes over its socket.
fn finish(hub: Arc<Mutex<Option<DetachedHub>>>, guard: SessionGuard, run: Run) {
    quit(run, Arc::clone(&hub));
    guard.wait_gone();
}

/// Tears the hub down from the home screen, which prints no resume line:
/// quits and waits for a clean exit, then reaps whatever remains.
fn finish_home(hub: Arc<Mutex<Option<DetachedHub>>>, guard: SessionGuard, mut run: Run) {
    let __pty_mark_2 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_2, "the primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    stop_detached(&hub);
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    guard.wait_gone();
}

/// `/clear` mid-turn switches to a new empty conversation at once, on the
/// `start` answer, while the old session closes politely: its stream marks
/// `closing` before it leaves once its turn finishes, and home keeps its
/// card reading CLOSING until then. The shell call waits on a FIFO the
/// test holds, so the turn still runs when `/clear` lands.
#[test]
fn clear_switches_to_a_new_empty_session_and_closes_the_old() {
    let setup = Setup::new();
    let held = setup.workspace().join("held");
    fakes::fifo(&held);
    // Held read-write, the FIFO always has a writer: opening it never
    // blocks, and the shell's `read` waits for the line the test writes
    // to release the turn.
    let release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&held)
        .unwrap();
    // One plain command, so a standing rule can match it; the guard kills
    // the shell if the test fails before the release.
    let script = setup.workspace().join("wait.sh");
    // The script says it runs before it holds, so the test can move it to
    // a job without waiting out the 30 seconds that moves it by itself.
    let started = setup.workspace().join("started");
    fakes::fifo(&started);
    fs::write(
        &script,
        format!(
            "echo started > {}\nread -r _ < {}\necho done\n",
            started.display(),
            held.display()
        ),
    )
    .unwrap();
    let _job_guard = fakes::Watchdog::matching(script.to_str().unwrap());
    let command = format!("sh {}", script.display());
    scripted(
        &setup,
        json!([
            {"tool_calls": [{"name": "shell", "arguments": {"command": command}}]},
            {"text": ["done."]},
        ]),
    );
    // A shell call is reviewed; a global standing rule allows this one, so
    // the turn runs instead of waiting on an approval.
    allow_rule(
        &setup,
        json!({"decision": "allow", "tool": "shell", "prefix": command}),
    );
    let hub: Arc<Mutex<Option<DetachedHub>>> = Arc::new(Mutex::new(None));
    let (control, _) = connect_detached_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let mut run = Run::spawn(&setup, COLS, ROWS, &[], &[]);
    let __pty_mark_3 = run.ready();
    let __pty_mark_4 = run.write(b"run it\r");
    crate::wait_started(&setup, started);
    let a = wait_stored(&setup, 1).into_iter().next().unwrap();
    let watch = Socket::connect(setup.deadline, &setup.hub_socket());
    let sub = subscribe(&watch, &a);
    crate::move_to_job(&watch, &a);
    run.wait_screen(__pty_mark_4, "A's running shell job", |grid| {
        grid.rows
            .iter()
            .any(|row| row.contains("Jobs") && row.contains("1 running"))
    });
    // The live job keeps the old session open until release.
    assert!(
        !fakes::matching("wait.sh", setup.deadline.left() / 2)
            .unwrap()
            .is_empty(),
        "the shell waits on the FIFO"
    );
    let __pty_mark_5 = run.write(b"/clear\r");
    // The polite close folds first, while the shell still waits on the
    // FIFO: the hub reports the old session closing.
    until(&watch, "the polite close to fold", |line| {
        line["kind"] == "session_status" && line["payload"]["closing"] == json!(true)
    });
    // The switch folded: the new session shows an empty conversation.
    run.wait_screen(__pty_mark_5, "the new empty session", |grid| {
        !grid.contents.contains("run it")
    });
    // Home keeps the old session as a live CLOSING row while its shell
    // waits on the FIFO.
    let __pty_mark_6 = run.write(b"/home\r");
    run.wait_screen(__pty_mark_6, "the old row closing", |grid| {
        grid.contents.contains("CLOSING")
    });
    // The release lets the old turn finish; only the finished turn lets
    // the old session leave.
    std::io::Write::write_all(&mut &release, b"\n").unwrap();
    until_after(&watch, &sub, "A to exit", |line| {
        line["kind"] == "fiber_exited"
    });
    // `/clear` starts a new session while the old one finishes
    // (`docs/tui.md`, "Clearing").
    let ids = wait_stored(&setup, 2);
    assert_eq!(ids.len(), 2, "the old and the new session: {ids:?}");
    let b = ids.into_iter().find(|id| id != &a).unwrap();
    assert_empty_conversation(&setup, &b, "run it");
    // The old row leaves with its session.
    run.wait_screen(__pty_mark_6, "the old row gone", |grid| {
        !grid.contents.contains("CLOSING")
    });
    drop((watch, control));
    finish_home(hub, guard, run);
}

/// A refused `start` leaves the old conversation on screen and shows its
/// rejection (`docs/tui.md`, "Clearing").
#[test]
fn a_refused_clear_start_keeps_the_old_session_on_screen() {
    let setup = Setup::new();
    scripted(&setup, json!([{"text": ["ready."]}]));
    let hub: Arc<Mutex<Option<DetachedHub>>> = Arc::new(Mutex::new(None));
    let (control, _) = connect_detached_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let mut run = Run::spawn(&setup, COLS, ROWS, &[], &[]);
    let __pty_mark_7 = run.ready();
    let __pty_mark_8 = run.write(b"run it\r");
    let old_screen = run.wait_screen(__pty_mark_8, "the old session reply", |grid| {
        grid.contents.contains("ready.")
    });
    assert!(old_screen.contents.contains("run it"));
    let old = wait_stored(&setup, 1).into_iter().next().unwrap();

    // The hub's start checks that workspace still exists. Renaming it
    // makes the terminal's verbatim path refuse without disturbing old.
    let workspace = setup.workspace();
    // Preserve the canonical project identity: after the rename, macOS
    // cannot resolve the old path's `/var` symlink to `/private/var`.
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&workspace));
    let moved = workspace.with_file_name("w-moved");
    fs::rename(&workspace, &moved).unwrap();
    let __pty_mark_9 = run.write(b"/clear\r");
    let refused = run.wait_screen_reporting(__pty_mark_9,
        "the refused clear start",
        |grid| grid.contents.contains("not an existing directory"),
        || {
            let ids = stored_at(&sessions);
            let session_paths = ids.as_deref().map_or_else(
                || "<session directory unavailable>".to_owned(),
                |ids| {
                    ids.iter()
                        .map(|id| format!("{id}: {}", session_dir(&setup, id).display()))
                        .collect::<Vec<_>>()
                        .join("\n")
                },
            );
            format!(
                "hub log / start reply if any:\n{}\nhub stored session IDs: {ids:?}\nsession paths:\n{session_paths}\nsession event tails:\n{}",
                setup.hub_log(),
                support::session_logs_tail(&sessions),
            )
        },
    );
    assert!(refused.contents.contains("ready."));
    assert_eq!(stored_at(&sessions).unwrap(), vec![old]);
    fs::rename(&moved, &workspace).unwrap();

    drop(control);
    finish(hub, guard, run);
}

/// `/clear` past an asided approval asks first: Esc stays on the old
/// session without starting one, and Enter clears anyway, closing the old
/// session at once once the `start` answers (`docs/tui.md`, "Clearing").
#[test]
fn clear_on_a_waiting_session_closes_it_at_once() {
    let setup = Setup::new();
    scripted(
        &setup,
        json!([
            {"tool_calls": [{"name": "shell", "arguments": {"command": "echo hi"}}]},
            {"text": ["done."]},
        ]),
    );
    // The shell call waits on an approval instead of running.
    allow_rule(
        &setup,
        json!({"decision": "ask", "tool": "shell", "prefix": "echo hi"}),
    );
    let hub: Arc<Mutex<Option<DetachedHub>>> = Arc::new(Mutex::new(None));
    let (control, _) = connect_detached_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let mut run = Run::spawn(&setup, COLS, ROWS, &[], &[]);
    let __pty_mark_10 = run.ready();
    let __pty_mark_11 = run.write(b"run it\r");
    run.wait_screen(__pty_mark_11, "the approval panel", |grid| {
        grid.contents.contains("Approval 1 of 1 · run it")
    });
    let a = wait_stored(&setup, 1).into_iter().next().unwrap();
    let watch = Socket::connect(setup.deadline, &setup.hub_socket());
    let sub = subscribe(&watch, &a);
    // Esc puts the approval aside behind its badge; the session still
    // waits on it.
    let __pty_mark_12 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_12, "the badge for one", |grid| {
        grid.contents
            .contains("1 approvals waiting · click to reopen")
    });
    let __pty_mark_13 = run.write(b"/clear\r");
    run.wait_screen(__pty_mark_13, "the clear question", |grid| {
        grid.contents.contains("Clear") && grid.contents.contains("waits on an approval.")
    });
    // Esc stays: the question closes, the old session stays attached, and
    // no start went out. The consumed command left the draft, so the next
    // `/clear` dispatches fresh.
    let __pty_mark_14 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_14, "stayed on the old session", |grid| {
        grid.contents
            .contains("1 approvals waiting · click to reopen")
            && !grid.contents.contains("waits on an approval.")
    });
    assert_eq!(wait_stored(&setup, 1).len(), 1, "Esc started no session");
    // Enter clears anyway: the new session attaches on the `start` answer,
    // and the old session leaves at once instead of waiting for the
    // approval's answer, which nobody sends.
    let __pty_mark_15 = run.write(b"/clear\r");
    run.wait_screen(__pty_mark_15, "the clear question again", |grid| {
        grid.contents.contains("Clear") && grid.contents.contains("waits on an approval.")
    });
    let __pty_mark_16 = run.write(b"\r");
    until_after(&watch, &sub, "A to exit at once", |line| {
        line["kind"] == "fiber_exited"
    });
    // Enter starts a fresh session while the old one exits
    // (`docs/tui.md`, "Clearing").
    let ids = wait_stored(&setup, 2);
    assert_eq!(ids.len(), 2, "the old and the new session: {ids:?}");
    let b = ids.into_iter().find(|id| id != &a).unwrap();
    assert_empty_conversation(&setup, &b, "run it");
    drop((watch, control));
    finish(hub, guard, run);
}
