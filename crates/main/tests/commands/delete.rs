//! Binary-level tests of session deletion (`docs/invocation.md`,
//! "Deleting and pruning"): CLI cases start without a hub, and `/delete`
//! pty journeys run against the hub the built `fiber` starts. Every run
//! and every wait carries a deadline.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};
use support::*;

const FORK: &str = "s_00000000000000d2";
const MOVED: &str = "s_00000000000000d3";
const ONE_TURN_KINDS: &[&str] = &[
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];

fn recent_rows(answer: &Value) -> Vec<String> {
    answer["payload"]["result"]["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(format!(
                "{}@{}",
                row["session_id"].as_str()?,
                row["ts"].as_u64()?
            ))
        })
        .collect()
}

fn ask_recent(feed: &Socket, setup: &Setup, id: &str, what: &str) -> Vec<String> {
    feed.send(
        &json!({"id": id, "command": "recent",
        "args": {"project": project(setup).to_string_lossy()}})
        .to_string(),
    );
    let answer = recv_answer(feed, id, what);
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    assert_eq!(answer["payload"]["command_id"], id);
    recent_rows(&answer)
}

/// Appends a `moved` last line to `dir`'s log naming `next`: the parent's
/// post-move state, as `fiber sessions delete` meets it.
fn append_moved(dir: &Path, old: &str, next: &str) {
    let line = json!({"kind": "moved", "session_id": old, "ts": 1,
        "schema_version": 1, "seq": 3,
        "payload": {"new_session_id": next, "seq": 1, "workspace": "/w2"}});
    let mut log = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    log.push_str(&format!("{line}\n"));
    fs::write(dir.join("events.jsonl"), log).unwrap();
}

/// Session `id` in another project's sessions, continuing `from`: the
/// cross-project moved child, as `fiber sessions delete` meets it.
fn moved_child(setup: &Setup, id: &str, from: &str) -> PathBuf {
    let workspace = setup.root.path().join("elsewhere");
    fs::create_dir_all(&workspace).unwrap();
    let dir = log::sessions_dir(&setup.home(), &worktree::project(&workspace)).join(id);
    fs::create_dir_all(dir.join("artifacts")).unwrap();
    let first = json!({"kind": "session_started", "session_id": id, "ts": 0,
        "schema_version": 1, "seq": 0,
        "payload": {"workspace": workspace,
        "variables": {"path": "/usr/bin", "names": [], "source": "inherited"},
        "forked_from": {"session_id": from, "seq": 1}}});
    fs::write(dir.join("events.jsonl"), format!("{first}\n")).unwrap();
    fs::write(dir.join("artifacts/a_1.txt"), b"bytes").unwrap();
    fs::write(dir.join("session.lock"), b"").unwrap();
    dir
}

/// The hub idles out soon after the run's connection closes, so none
/// lingers past the test.
fn setup() -> Setup {
    let setup = Setup::new();
    write_json(&setup.home().join("config.json"), &json!({}));
    setup
}

/// The workspace's project directory, as the command derives it.
fn project(setup: &Setup) -> PathBuf {
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    log::sessions_dir(&setup.home(), &worktree::project(&workspace))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Session `id` in the workspace's project, continuing `from`: its log,
/// an artifact and an unheld lock file. The first line starts the session
/// in this workspace, so `resolve` keeps it.
fn session(setup: &Setup, id: &str, from: Option<&str>) -> PathBuf {
    let dir = project(setup).join("sessions").join(id);
    fs::create_dir_all(dir.join("artifacts")).unwrap();
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let mut payload = json!({"workspace": workspace,
        "variables": {"path": "/usr/bin", "names": [], "source": "inherited"}});
    if let Some(from) = from {
        payload["forked_from"] = json!({"session_id": from, "seq": 1});
    }
    let first = json!({"kind": "session_started", "session_id": id, "ts": 0,
        "schema_version": 1, "seq": 0, "payload": payload});
    fs::write(dir.join("events.jsonl"), format!("{first}\n")).unwrap();
    fs::write(dir.join("artifacts/a_1.txt"), b"bytes").unwrap();
    fs::write(dir.join("session.lock"), b"").unwrap();
    dir
}

/// Runs `fiber sessions delete` with `args` in the workspace, stdin null.
#[track_caller]
fn delete(setup: &Setup, args: &[&str]) -> std::process::Output {
    let mut all = vec!["sessions", "delete"];
    all.extend_from_slice(args);
    let mut command = setup.fiber(&all);
    command.current_dir(setup.workspace());
    run_to_exit(setup.deadline, "fiber sessions delete", command)
}

fn stop_hub(setup: &Setup) {
    let output = run_to_exit(setup.deadline, "fiber stop", setup.fiber(&["stop"]));
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Accepts one connection, blocking: `None` is the stand-in ending,
/// `stop` set before a client connected.
fn accept_unless_stopped(listener: &UnixListener, stop: &AtomicBool) -> Option<UnixStream> {
    match listener.accept() {
        Ok((stream, _)) if !stop.load(Ordering::SeqCst) => Some(stream),
        _ => None,
    }
}

/// Sets `stop` when dropped, then connects to the socket so a thread
/// blocked in `accept` wakes and ends on every path, including a test
/// panic. The stream drops at once.
struct StopGuard {
    stop: Arc<AtomicBool>,
    socket: PathBuf,
}

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        match UnixStream::connect(&self.socket) {
            Ok(_) | Err(_) => {}
        }
    }
}

#[test]
fn a_delegate_left_by_a_cascade_is_exported_and_deleted_by_its_own_id() {
    let setup = setup();
    let parent = session(&setup, ROOT, None);
    let fork = session(&setup, FORK, Some(ROOT));
    let delegate = session(&setup, MOVED, None);
    let log = delegate.join("events.jsonl");
    let mut first: Value = serde_json::from_str(&fs::read_to_string(&log).unwrap()).unwrap();
    first["payload"]["parent"] = json!({"session_id": ROOT, "delegate_id": "j_1"});
    fs::write(&log, format!("{first}\n")).unwrap();

    let output = self::delete(&setup, &["--cascade", "--yes", ROOT]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(!parent.exists() && !fork.exists() && delegate.exists());

    let mut export = setup.fiber(&["sessions", "export", MOVED, "out"]);
    export.current_dir(setup.workspace());
    let output = run_to_exit(setup.deadline, "fiber sessions export", export);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(
        fs::read_to_string(setup.workspace().join("out/events.jsonl")).unwrap(),
        format!("{first}\n")
    );

    let output = self::delete(&setup, &["--yes", MOVED]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(!delegate.exists());
    stop_hub(&setup);
}

#[test]
fn a_delete_that_meets_an_exiting_hub_waits_and_starts_a_new_one() {
    let setup = setup();
    let dir = session(&setup, ROOT, None);
    fs::create_dir_all(setup.home().join("run")).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let _guard = StopGuard {
        stop: Arc::clone(&stop),
        socket: setup.hub_socket(),
    };
    let (ready_tx, ready_rx) = mpsc::channel();
    let (released_tx, released_rx) = mpsc::channel();
    let home = setup.home();
    let deadline = setup.deadline;
    let thread_stop = Arc::clone(&stop);
    thread::spawn(move || {
        // The exiting hub: the `run/` lock as `listen::lock` takes it,
        // then `run/hub` bound 0600. The lock drops before the unlink,
        // the unlink before the held stream drops, so the hub the client
        // starts always gets the lock.
        let run = home.join("run");
        let lock = File::open(&run).ok();
        let locked = lock.filter(|file| file.try_lock().is_ok());
        let socket = run.join("hub");
        fs::remove_file(&socket).unwrap_or(());
        let Ok(listener) = UnixListener::bind(&socket) else {
            fs::remove_file(&socket).unwrap_or(());
            return;
        };
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap_or(());
        ready_tx.send(()).unwrap_or(());
        let Some(first) = accept_unless_stopped(&listener, &thread_stop) else {
            drop(locked);
            fs::remove_file(&socket).unwrap_or(());
            return;
        };
        drop(first);
        let Some(held) = accept_unless_stopped(&listener, &thread_stop) else {
            drop(locked);
            fs::remove_file(&socket).unwrap_or(());
            return;
        };
        drop(locked);
        fs::remove_file(&socket).unwrap_or(());
        drop(held);
        drop(listener);
        released_tx.send(()).unwrap_or(());
    });
    assert!(
        deadline.recv(&ready_rx).is_ok(),
        "the exiting hub is ready before the delete runs"
    );
    let output = delete(&setup, &["--yes", ROOT]);
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(text(&output.stdout), format!("{ROOT}\n"), "{stderr}");
    assert!(!dir.exists(), "the session is gone: {stderr}");
    assert!(
        deadline.recv(&released_rx).is_ok(),
        "the client outlasted both of the exiting hub's connections: {stderr}"
    );
    assert!(
        setup.hub_log().contains("hub_started"),
        "a real hub started: {stderr}"
    );
    stop_hub(&setup);
}

#[test]
fn yes_starts_a_hub_that_removes_the_session_and_keeps_its_worktree_and_row() {
    let setup = setup();
    let dir = session(&setup, ROOT, None);
    let worktree = project(&setup).join("worktrees").join(ROOT);
    fs::create_dir_all(&worktree).unwrap();
    fs::write(worktree.join("file"), b"kept").unwrap();
    let row = json!({"session_id": ROOT, "ts": 1, "project": "p", "workspace": "/w", "name": "n", "how": "exited"});
    fs::write(setup.home().join("recent.jsonl"), format!("{row}\n")).unwrap();
    let rows = fs::read(setup.home().join("recent.jsonl")).unwrap();
    assert!(!setup.hub_socket().exists(), "no hub runs beforehand");
    let output = delete(&setup, &["--yes", "s_00000000000000d"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), format!("{ROOT}\n"));
    assert!(!dir.exists(), "the log and artifacts are gone");
    assert_eq!(fs::read(worktree.join("file")).unwrap(), b"kept");
    assert_eq!(fs::read(setup.home().join("recent.jsonl")).unwrap(), rows);
    assert!(
        setup.hub_log().contains("hub_started"),
        "{}",
        setup.hub_log()
    );
    stop_hub(&setup);
}

#[test]
fn a_held_session_exits_one_and_stays() {
    let setup = setup();
    let dir = session(&setup, ROOT, None);
    let lock = File::open(dir.join("session.lock")).unwrap();
    lock.try_lock().unwrap();
    let output = delete(&setup, &["--yes", ROOT]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(stderr.contains("is held by another process"), "{stderr}");
    assert!(dir.join("events.jsonl").is_file());
    assert_eq!(text(&output.stdout), "");
    drop(lock);
    stop_hub(&setup);
}

#[test]
fn dependents_exit_one_naming_the_fork_and_cascade_removes_both() {
    let setup = setup();
    let root = session(&setup, ROOT, None);
    let fork = session(&setup, FORK, Some(ROOT));
    let output = delete(&setup, &["--yes", ROOT]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(stderr.contains(FORK), "{stderr}");
    assert!(stderr.contains("--cascade"), "{stderr}");
    assert!(root.is_dir() && fork.is_dir());
    let output = delete(&setup, &["--cascade", "--yes", ROOT]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), format!("{ROOT}\n{FORK}\n"));
    assert!(!root.exists() && !fork.exists());
    stop_hub(&setup);
}

#[test]
fn dependents_exit_one_naming_the_moved_child_and_cascade_removes_both() {
    let setup = setup();
    let root = session(&setup, ROOT, None);
    append_moved(&root, ROOT, MOVED);
    let moved = moved_child(&setup, MOVED, ROOT);
    // The moved child continues the parent across projects: deleting the
    // parent names it and refuses without `--cascade`.
    let output = delete(&setup, &["--yes", ROOT]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(stderr.contains(MOVED), "{stderr}");
    assert!(stderr.contains("--cascade"), "{stderr}");
    assert!(root.is_dir() && moved.is_dir());
    let output = delete(&setup, &["--cascade", "--yes", ROOT]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), format!("{ROOT}\n{MOVED}\n"));
    assert!(!root.exists() && !moved.exists());
    stop_hub(&setup);
}

#[test]
fn without_yes_and_without_a_terminal_it_is_usage_and_removes_nothing() {
    let setup = setup();
    let dir = session(&setup, ROOT, None);
    let output = delete(&setup, &[ROOT]);
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("--yes"));
    assert!(dir.join("events.jsonl").is_file());
    assert!(
        !setup.home().join("logs").join("hub.log").exists(),
        "no hub was started"
    );
}

// `/delete` in the terminal (`docs/tui.md`, "Slash commands"): the
// journeys below drive the built terminal in a pty, type the command,
// and assert on the screen. Every run and every wait carries a
// deadline.

/// The pty size the journeys draw on.
const COLS: u16 = 160;
const ROWS: u16 = 48;

/// A config naming the workspace script, with the hub exiting once no
/// client stays connected. Sessions idle out only after a minute, so a
/// journey's driving never races their idle exit.
fn scripted(setup: &Setup, steps: Value) {
    write_json(&setup.workspace().join("s.json"), &json!({"steps": steps}));
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json",
            "session": {"idle_exit_ms": 60000}}),
    );
}

/// The stored session ids, or `None` while the first session directory is
/// still being created.
fn stored_at(dir: &Path) -> Option<Vec<String>> {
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

/// The ids of the sessions stored under the workspace, sorted.
fn stored(setup: &Setup) -> Vec<String> {
    let dir = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    stored_at(&dir).unwrap_or_else(|| panic!("session directory {} does not exist", dir.display()))
}

/// Waits for exactly `count` sessions to be stored before reading their ids.
fn wait_stored(setup: &Setup, count: usize) -> Vec<String> {
    let dir = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    fakes::wait_until("the stored session rows", setup.deadline, move || {
        stored_at(&dir).is_some_and(|ids| ids.len() == count)
    });
    stored(setup)
}

/// Whether the session's lock is held: only a running session holds it.
fn lock_held(setup: &Setup, id: &str) -> bool {
    File::open(session_dir(setup, id).join("session.lock"))
        .is_ok_and(|lock| lock.try_lock().is_err())
}

/// The hub feed on a fresh socket: the watcher keeps its own
/// subscription, so session lines and feed lines never share a socket.
fn feed(client: &Socket) {
    client.send(r#"{"id":"c_feed","command":"feed"}"#);
    let ack = recv_answer(client, "c_feed", "the feed acknowledgement");
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    assert_eq!(ack["payload"]["command_id"], "c_feed");
}

fn state_lines<'a>(feed_lines: &'a [Value], id: &str) -> impl Iterator<Item = &'a Value> {
    feed_lines
        .iter()
        .filter(move |line| line["session_id"] == id || line["payload"]["session_id"] == id)
}

#[test]
fn delete_timeout_state_lines_match_payload_session_ids() {
    let lines = [json!({"kind": "session_deleted", "payload": {"session_id": "s1"}})];
    assert_eq!(state_lines(&lines, "s1").count(), 1);
    let diagnostic = delete_timeout_diagnostics_from_states(&["s1"], &lines);
    assert!(
        diagnostic
            .contains("s1: {\"kind\":\"session_deleted\",\"payload\":{\"session_id\":\"s1\"}}")
    );
}

/// Every delete notice the terminal ever drew, from its raw output: the
/// screen at a deadline no longer shows one that has expired.
fn notices_shown(output: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(output)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let found: Vec<&str> = [
        "Not deleted",
        "Delete failed",
        "Delete status unknown",
        "Stop refused",
        "is already in progress",
        "The sessions remain stopped",
    ]
    .into_iter()
    .flat_map(|needle| text.match_indices(needle).map(|(at, _)| &text[at..]))
    .map(|tail| {
        &tail[..tail
            .char_indices()
            .nth(160)
            .map_or(tail.len(), |(at, _)| at)]
    })
    .collect();
    if found.is_empty() {
        "delete notices drawn: none".to_owned()
    } else {
        format!("delete notices drawn: {found:?}")
    }
}

fn delete_timeout_diagnostics_from_states(ids: &[&str], feed_lines: &[Value]) -> String {
    ids.iter()
        .map(|id| {
            let lines = state_lines(feed_lines, id)
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            format!(
                "{id}: {}",
                if lines.is_empty() {
                    "no state line in captured hub feed".to_owned()
                } else {
                    lines.join("; ")
                }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn delete_timeout_diagnostics(setup: &Setup, ids: &[&str], feed_lines: &[Value]) -> String {
    let directories = ids
        .iter()
        .map(|id| format!("{id}: {}", session_dir(setup, id).exists()))
        .collect::<Vec<_>>()
        .join(", ");
    let states = delete_timeout_diagnostics_from_states(ids, feed_lines);
    format!(
        "session directories: {directories}; hub session states: {states}; hub log tail:\n{}\n",
        hub_log_tail(&setup.hub_log())
    )
}

fn parent_leave_failure_diagnostics(setup: &Setup, id: &str) -> String {
    let events = fs::read_to_string(session_dir(setup, id).join("events.jsonl"))
        .unwrap_or_else(|error| format!("<unavailable: {error}>"));
    let logs_dir = setup.home().join("logs");
    let mut logs = match fs::read_dir(logs_dir) {
        Ok(entries) => {
            let mut files = entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .collect::<Vec<_>>();
            files.sort_by_key(|entry| entry.file_name());
            files
                .into_iter()
                .map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let contents = fs::read_to_string(entry.path())
                        .unwrap_or_else(|error| format!("<unavailable: {error}>"));
                    format!("{name}:\n{contents}")
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        Err(error) => format!("<unavailable: {error}>"),
    };
    if logs.is_empty() {
        logs.push_str("none available");
    }
    format!(
        "parent events.jsonl:\n{events}\nHub log:\n{}\nFiber-home diagnostic logs:\n{logs}",
        setup.hub_log()
    )
}

/// A standing rule allowing the blocked script's shell call, so the
/// turn runs instead of waiting on an approval.
fn allow_shell(setup: &Setup, command: &str) {
    write_json(
        &setup.home().join("rules"),
        &json!({"decision": "allow", "tool": "shell", "prefix": command}),
    );
}

/// The terminal on a session blocked in a FIFO shell script, then any
/// trailing scripted steps: subscribes the feed before spawning the
/// parent, waits for its status and running job, and returns the run,
/// guard, session id, FIFO handles and watcher. The caller holds the
/// handles until the session stops: dropping the release handle would
/// hand the shell end of file and end the turn.
fn launch_blocked(
    setup: &Setup,
    tail: &[Value],
    background: bool,
) -> (
    support::DetachedTerminal,
    SessionGuard,
    String,
    File,
    fakes::Watchdog,
    Socket,
) {
    let held = setup.workspace().join("held");
    fakes::fifo(&held);
    // Held read-write, the FIFO always has a writer: opening it never
    // blocks, and the shell's `read` waits for a line the journey only
    // writes when the turn may end.
    let release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&held)
        .unwrap();
    let script = setup.workspace().join("wait.sh");
    fs::write(
        &script,
        format!("read -r _ < {}\necho done\n", held.display()),
    )
    .unwrap();
    let watchdog = fakes::Watchdog::matching(script.to_str().unwrap());
    let command = format!("sh {}", script.display());
    let foreground = json!({"tool_calls": [{"name": "shell", "arguments": {"command": command}}]});
    let mut steps = if background {
        // Keep the turn active while the immediate job remains listed.
        vec![
            json!({"tool_calls": [{"name": "shell", "arguments": {
                "command": command,
                "run_in_background": true
            }}]}),
            foreground,
        ]
    } else {
        vec![foreground]
    };
    steps.extend(tail.iter().cloned());
    scripted(setup, Value::Array(steps));
    allow_shell(setup, &command);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let hub = Arc::new(Mutex::new(None));
    let (client, _) = support::connect_detached_hub(setup, &hub);
    let feed_watch = Socket::connect(setup.deadline, &setup.hub_socket());
    feed(&feed_watch);
    let mut run = support::DetachedTerminal::new(
        support::pty::Run::spawn(setup, COLS, ROWS, &[], &[]),
        hub,
        client,
    );
    let __pty_mark_1 = run.ready();
    let __pty_mark_2 = run.write(b"run it\r");
    run.wait_screen(__pty_mark_2, "the running shell job", |grid| {
        grid.rows
            .iter()
            .any(|row| row.contains("Jobs") && row.contains("1 running"))
    });
    let a = wait_stored(setup, 1).into_iter().next().unwrap();
    until(
        &feed_watch,
        "the parent's session_status in the Hub feed",
        |line| line["kind"] == "session_status" && line["session_id"] == a.as_str(),
    );
    (run, guard, a, release, watchdog, feed_watch)
}

/// Quits the terminal from any screen and reaps what remains: Ctrl-C
/// twice leaves an attached session for the resume line, and quits from
/// home; either way the run exits cleanly.
pub(crate) fn quit_pty(mut run: support::DetachedTerminal, guard: SessionGuard) {
    let __pty_mark_3 = run.write(b"\x03\x03\r");
    run.stop_hub();
    let output = run.run.wait();
    assert_eq!(output.status.code(), Some(0));
    guard.wait_gone();
}

/// `/delete` with no session on screen shows the shared no-session
/// notice and changes nothing.
#[test]
fn no_session_delete_shows_the_shared_notice() {
    let setup = Setup::new();
    scripted(&setup, json!([]));
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let mut run = support::DetachedTerminal::spawn(&setup, COLS, ROWS, &[], &[]);
    let __pty_mark_4 = run.ready();
    // `ready` means the first frame drew, not that the Hub link is up;
    // offline `/delete` is deliberately a no-op and preserves the draft.
    let hub_log = setup.home().join("logs").join("hub.log");
    fakes::wait_until("the terminal's Hub connection", setup.deadline, move || {
        fs::read_to_string(&hub_log).is_ok_and(|log| log.contains("client_connected"))
    });
    let __pty_mark_5 = run.write(b"/delete");
    run.wait_screen(
        __pty_mark_5,
        "the /delete draft and its completion row",
        |grid| grid.contents.contains("/delete") && grid.contents.contains("Stops, then deletes"),
    );
    let __pty_mark_6 = run.write(b"\r");
    let notice = run.wait_screen(__pty_mark_6, "the no-session notice", |grid| {
        grid.contents.contains("No session on screen.")
    });
    assert!(notice.contents.contains("No session on screen."));
    quit_pty(run, guard);
}

/// Esc cancels `/delete` and the live session answers a distinct second
/// prompt in the same uninterrupted session: the log holds one
/// `fiber_started`, both `turn_completed` events, and no `fiber_exited`
/// between them. The log is the assertion source: durable output equals
/// the log byte for byte.
#[test]
fn esc_keeps_the_live_session_for_a_second_prompt() {
    let setup = Setup::new();
    scripted(&setup, json!([{"text": ["first."]}, {"text": ["second."]}]));
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let mut run = support::DetachedTerminal::spawn(&setup, COLS, ROWS, &[], &[]);
    let __pty_mark_7 = run.ready();
    let __pty_mark_8 = run.write(b"run it\r");
    let first = run.wait_screen(__pty_mark_8, "the first reply", |grid| {
        grid.contents.contains("first.")
    });
    assert!(first.contents.contains("run it"));
    let a = wait_stored(&setup, 1).into_iter().next().unwrap();
    // Rendered reply text is not proof the turn ended: `text_completed`
    // precedes `turn_completed` in the log below, so the screen can show
    // the reply while the first turn is still live. The persisted
    // `turn_completed` event is the turn-end signal; typing before it lands
    // steers the next prompt into the live turn.
    let first_dir = session_dir(&setup, &a);
    fakes::wait_until("the first turn to complete", setup.deadline, move || {
        fs::read_to_string(first_dir.join("events.jsonl"))
            .is_ok_and(|events| events.contains("turn_completed"))
    });
    let __pty_mark_9 = run.write(b"/delete\r");
    let question = run.wait_screen(__pty_mark_9, "the delete question", |grid| {
        grid.contents.contains("It cannot be undone")
    });
    assert!(question.contents.contains("It cannot be undone"));
    let __pty_mark_10 = run.write(b"\x1b[27u");
    let back = run.wait_screen(__pty_mark_10, "the session after Esc", |grid| {
        grid.contents.contains("first.") && !grid.contents.contains("It cannot be undone")
    });
    assert!(back.contents.contains("first."));
    assert!(
        lock_held(&setup, &a),
        "the session is still running after Esc"
    );
    let __pty_mark_11 = run.write(b"again\r");
    run.wait_screen(__pty_mark_11, "the second reply", |grid| {
        grid.contents.contains("second.")
    });
    let dir = session_dir(&setup, &a);
    assert!(dir.is_dir(), "the session directory stays");
    // Rendered reply text is not proof the turn ended: `text_completed`
    // precedes `turn_completed` in the log, so the screen can show the
    // second reply while the second turn is still live. The two persisted
    // `turn_completed` events are the turn-end signal; quitting before the
    // second lands races the write the multiset below reads.
    let second_dir = dir.clone();
    fakes::wait_until("the second turn to complete", setup.deadline, move || {
        fs::read_to_string(second_dir.join("events.jsonl")).is_ok_and(|events| {
            support::complete_lines(&events)
                .iter()
                .filter(|line| line["kind"] == "turn_completed")
                .count()
                == 2
        })
    });
    quit_pty(run, guard);
    let events: Vec<Value> = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let kinds = support::kinds(&events);
    assert!(
        !kinds.contains(&"fiber_exited"),
        "no exit between the turns: {kinds:?}"
    );
    // The order the docs promise: `session_started` is always the log's
    // first line and `fiber_started` follows it in a new session, each
    // written once by the one process here (`docs/events.md`, "Process
    // boundary"). `extensions_loaded` is written at each process start
    // before the first model request, `preamble_built` follows the
    // start before the next model request, and `opening_message` is
    // written at session start (`docs/events.md`, "`extensions_loaded`",
    // "`preamble_built`", "`opening_message`"). The docs promise no
    // relative order among those three, so the test pins only that each
    // appears once between the start and the first turn. Each turn then
    // opens its one step before the assistant message (`docs/loop.md`,
    // "One step"). `usage_recorded` is promised only as one line per model
    // call (`docs/events.md`, "`usage_recorded`"), with no position against
    // the message lines, so the turns below are a set with counts
    // (`docs/testing.md`, "Event streams") and only the documented pairs
    // are pinned as orders.
    assert_eq!(kinds[0], "session_started", "the log starts: {kinds:?}");
    assert_eq!(
        kinds[1], "fiber_started",
        "the new session follows: {kinds:?}"
    );
    for prologue in ["session_started", "fiber_started"] {
        assert_eq!(
            kinds.iter().filter(|kind| **kind == prologue).count(),
            1,
            "one process, one {prologue}: {kinds:?}"
        );
    }
    let first_turn = kinds
        .iter()
        .position(|kind| *kind == "turn_started")
        .unwrap_or_else(|| panic!("a first turn: {kinds:?}"));
    for prologue in ["extensions_loaded", "preamble_built", "opening_message"] {
        assert_eq!(
            kinds.iter().filter(|kind| **kind == prologue).count(),
            1,
            "one {prologue} with no reload or compaction: {kinds:?}"
        );
        let at = kinds
            .iter()
            .position(|kind| *kind == prologue)
            .unwrap_or_else(|| panic!("a {prologue}: {kinds:?}"));
        assert!(
            at > 1 && at < first_turn,
            "{prologue} sits between the start and the first turn: {kinds:?}"
        );
    }
    // No doc puts `usage_recorded` before or after the message lines, so
    // the two turns are a set with counts; the orders below pin only pairs
    // the docs promise.
    let first_event = events
        .iter()
        .position(|line| line["kind"] == "turn_started")
        .unwrap_or_else(|| panic!("a first turn: {kinds:?}"));
    support::assert_kinds_multiset(
        &events[first_event..],
        &[ONE_TURN_KINDS, ONE_TURN_KINDS].concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    // Each turn opens its one step before the assistant message
    // (`docs/loop.md`, "One step": step 1 writes `step_started`, step 4
    // sends the request each `assistant_message_started` precedes in
    // `docs/events.md`, "`assistant_message_started`"), whose items follow
    // `assistant_message_started` in order with `assistant_message_completed`
    // closing it (`docs/events.md`, "`text_completed`"), inside a turn that
    // runs from `turn_started` to `turn_completed` (`docs/loop.md`,
    // "Starting a turn" and "Ending a turn"; `docs/events.md`,
    // "`step_started`", a step ends where the next `step_started` or the
    // `turn_completed` is).
    let mut turn_started = Vec::new();
    let mut step_started = Vec::new();
    let mut message_started = Vec::new();
    let mut text = Vec::new();
    let mut message_completed = Vec::new();
    let mut turn_completed = Vec::new();
    for (at, kind) in kinds.iter().enumerate().skip(first_turn) {
        match *kind {
            "turn_started" => turn_started.push(at),
            "step_started" => step_started.push(at),
            "assistant_message_started" => message_started.push(at),
            "text_completed" => text.push(at),
            "assistant_message_completed" => message_completed.push(at),
            "turn_completed" => turn_completed.push(at),
            _ => {}
        }
    }
    for (turn, what) in [(0, "the first turn"), (1, "the second turn")] {
        assert!(
            turn_started[turn] < step_started[turn]
                && step_started[turn] < message_started[turn]
                && message_started[turn] < text[turn]
                && text[turn] < message_completed[turn]
                && message_completed[turn] < turn_completed[turn],
            "{what} runs in the documented order: {kinds:?}"
        );
    }
    assert!(
        turn_completed[0] < turn_started[1],
        "the second turn starts after the first completes: {kinds:?}"
    );
}

/// `/delete` on the live parent stops it through the app and deletes the
/// exact confirmed set: the feed reports the parent leaving exited
/// before the parent's and both forks' directories are gone, and home is
/// empty after.
#[test]
fn delete_after_stop_completion_removes_the_parent_and_its_forks() {
    let setup = Setup::new();
    let (mut run, guard, a, _release, _watchdog, feed_watch) = launch_blocked(&setup, &[], true);
    let b = "s_00000000000000b1";
    let c = "s_00000000000000c1";
    session(&setup, b, Some(&a));
    session(&setup, c, Some(&a));
    assert!(lock_held(&setup, &a), "the parent is live at delete time");
    let __pty_mark_12 = run.write(b"/delete\r");
    let question = run.wait_screen(__pty_mark_12, "the delete question", |grid| {
        grid.contents.contains("It cannot be undone")
            && grid.contents.contains("delete all")
            && grid.contents.contains(b)
            && grid.contents.contains(c)
    });
    assert!(question.contents.contains("It cannot be undone"));
    let __pty_mark_13 = run.write(b"\r");
    let leaving = a.clone();
    if let Err(failure) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        until(&feed_watch, "the parent to leave", move |line| {
            line["kind"] == "session_left"
                && line["payload"]["session_id"] == leaving.as_str()
                && line["payload"]["how"] == "exited"
        });
    })) {
        let message = failure
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| failure.downcast_ref::<&str>().copied())
            .unwrap_or("parent leave wait failed");
        panic!(
            "{message}\n{}",
            parent_leave_failure_diagnostics(&setup, &a)
        );
    }
    let expected = [a.clone(), b.to_owned(), c.to_owned()];
    let mut feed_lines = Vec::new();
    let mut recent_answers = Vec::new();
    run.wait_screen_leading(__pty_mark_13,
        "home after delete",
        |grid| grid.contents.contains("No sessions yet."),
        || {
            // The feed transcript proves nothing by itself; the screen proves
            // the terminal refreshed. Collect the feed only to explain a
            // screen timeout, and never let this diagnostic become a gate.
            let diagnostic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                until(&feed_watch, "delete feed diagnostics", |line| {
                    feed_lines.push(line.clone());
                    if line["kind"] == "session_deleted" {
                        let id = format!("c_recent_{}", recent_answers.len());
                        let rows = ask_recent(
                            &feed_watch,
                            &setup,
                            &id,
                            "the test's recent answer after session_deleted",
                        );
                        recent_answers.push((line["ts"].clone(), rows));
                    }
                    expected.iter().all(|expected_id| {
                        feed_lines.iter().any(|seen| {
                            seen["kind"] == "session_deleted"
                                && seen["payload"]["session_id"] == expected_id.as_str()
                        })
                    })
                });
                let id = "c_recent_timeout";
                let rows = ask_recent(
                    &feed_watch,
                    &setup,
                    id,
                    "the test's recent answer at the home wait expiry",
                );
                recent_answers.push((Value::String("home timeout".to_owned()), rows));
                String::new()
            }));
            let feed = feed_lines
                .iter()
                .map(|line| format!("ts={} {line}", line["ts"]))
                .collect::<Vec<_>>()
                .join("\n");
            let recents = recent_answers
                .iter()
                .map(|(at, rows)| format!("at {at}: {rows:?}"))
                .collect::<Vec<_>>()
                .join("; ");
            let failure = diagnostic
                .err()
                .map(|panic| panic.downcast_ref::<String>().cloned().unwrap_or_else(|| "feed diagnostic failed".to_owned()))
                .unwrap_or_default();
            format!(
                "delete diagnostics; feed after delete:\n{feed}\nrecent answers: {recents}\n{failure}\n{}",
                delete_timeout_diagnostics(&setup, &[&a, b, c], &feed_lines)
            )
        },
    );
    assert!(
        !session_dir(&setup, &a).exists()
            && !session_dir(&setup, b).exists()
            && !session_dir(&setup, c).exists(),
        "the parent and both forks are gone"
    );
    drop(feed_watch);
    quit_pty(run, guard);
}

/// A fork held at confirm time refuses the whole delete at its stop: the
/// live parent leaves exited on the feed, then the hub refuses the held
/// fork's close as `session_held`, so no delete goes out. The refusal
/// uses the captured target name because the held fork has no feed row,
/// both directories stay, and the command settles on Home.
#[test]
fn held_fork_refusal_keeps_both_sessions() {
    let setup = Setup::new();
    let (mut run, guard, a, _release, _watchdog, feed_watch) = launch_blocked(&setup, &[], true);
    let b = "s_00000000000000b1";
    let b_dir = session(&setup, b, Some(&a));
    let held = File::open(b_dir.join("session.lock")).unwrap();
    held.try_lock().unwrap();
    assert!(lock_held(&setup, b), "the fork reads held");
    assert!(lock_held(&setup, &a), "the parent is live at delete time");
    let __pty_mark_14 = run.write(b"/delete\r");
    let question = run.wait_screen(__pty_mark_14, "the delete question", |grid| {
        grid.contents.contains("It cannot be undone")
            && grid.contents.contains("delete all")
            && grid.contents.contains(b)
    });
    assert!(question.contents.contains(b));
    let __pty_mark_15 = run.write(b"\r");
    let leaving = a.clone();
    until(&feed_watch, "the parent to leave", move |line| {
        line["kind"] == "session_left"
            && line["payload"]["session_id"] == leaving.as_str()
            && line["payload"]["how"] == "exited"
    });
    // The delete's exact-set refusal carries the structured `held`
    // data. The held fork has no feed or recent row, so its display uses
    // the captured target name: `Not deleted: run it is running again.
    // Nothing was deleted.` (`delete.rs`, "Not deleted"; the refusal's
    // `session_held` code).
    let refused = run.wait_screen(__pty_mark_15, "the held refusal", |grid| {
        grid.contents.contains("session_held")
            && grid.contents.contains("Not deleted:")
            && grid.contents.contains("run it is running again")
            && grid.contents.contains("Nothing was deleted")
    });
    assert!(refused.contents.contains("session_held"));
    assert!(refused.contents.contains("Not deleted:"));
    assert!(refused.contents.contains("run it is running again"));
    assert!(refused.contents.contains("Nothing was deleted"));
    assert!(
        refused.contents.contains("no live sessions"),
        "the refused command settles on Home"
    );
    assert!(session_dir(&setup, &a).exists(), "the stopped parent stays");
    assert!(b_dir.exists(), "the held fork stays");
    drop(feed_watch);
    drop(held);
    quit_pty(run, guard);
    assert!(
        session_dir(&setup, &a).exists(),
        "no retry deletes the parent after"
    );
    assert!(b_dir.exists(), "no retry deletes the fork after");
}

/// A real live fork delegate is in a cascading delete set but absent from
/// the feed: its close goes out, the parent reports exited, and deletion
/// completes without waiting for a delegate feed row.
#[test]
fn cascading_delete_waits_for_live_parent_exit_not_delegate_feed_row() {
    let setup = Setup::new();
    let hold = setup.workspace().join("delegate.hold.fifo");
    fakes::fifo(&hold);
    let hold_arg = hold.to_string_lossy().into_owned();
    let server_parent = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let body = String::from_utf8_lossy(&request.body);
        if !body.contains("\"tools\":[") || body.contains("\"tools\":[]") {
            return text_reply("allow");
        }
        if body.contains("Started delegate") {
            return hello();
        }
        if body.contains("you are a fork of session") {
            return stream(&[function_call(
                "call_hold",
                "shell",
                &json!({"command": format!("read line < '{hold_arg}'")}),
            )]);
        }
        stream(&[function_call(
            "call_fork",
            "delegate_fork",
            &json!({"description": "work", "prompt": "run the fork"}),
        )])
    })
    .unwrap();
    setup.provider(&server_parent);
    setup.reviewer_in_prose();
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "reviewer": {"model": "fake/m"},
            "session": {"idle_exit_ms": 3600000}}),
    );
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n",
            json!({"decision": "allow", "tool": "delegate_fork", "prefix": ""}),
            json!({"decision": "allow", "tool": "shell", "prefix": ""})
        ),
    )
    .unwrap();

    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let mut run = support::DetachedTerminal::spawn(
        &setup,
        COLS,
        ROWS,
        &[],
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    );
    let __pty_mark_16 = run.ready();
    let __pty_mark_17 = run.write(b"run it\r");
    let sessions_dir = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    fakes::wait_until("the delegate start event", setup.deadline, move || {
        stored_at(&sessions_dir).is_some_and(|ids| {
            ids.iter().any(|id| {
                fs::read_to_string(sessions_dir.join(id).join("events.jsonl"))
                    .is_ok_and(|events| events.contains("delegate_started"))
            })
        })
    });
    let parent = stored(&setup)
        .into_iter()
        .find(|id| {
            fs::read_to_string(session_dir(&setup, id).join("events.jsonl"))
                .is_ok_and(|events| events.contains("delegate_started"))
        })
        .unwrap();
    let parent_dir = session_dir(&setup, &parent);
    let events = fs::read_to_string(parent_dir.join("events.jsonl")).unwrap();
    let delegate = events
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["kind"] == "delegate_started")
        .unwrap()["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(delegate, parent);
    fakes::wait_until(
        "the parent's delegate-fork turn to finish",
        setup.deadline,
        move || {
            fs::read_to_string(parent_dir.join("events.jsonl"))
                .is_ok_and(|events| events.contains("turn_completed"))
        },
    );
    // A writer opening the FIFO proves the real delegate shell is blocked
    // in its read, so the delegate is still running when delete confirms.
    let hold_writer = support::bounded(setup.deadline, "the delegate shell to hold", {
        let hold = hold.clone();
        move || fs::OpenOptions::new().write(true).open(hold).unwrap()
    });

    let feed_watch = Socket::connect(setup.deadline, &setup.hub_socket());
    feed(&feed_watch);
    let parent_status = parent.clone();
    let mut hub_lines = until(&feed_watch, "the parent in the live feed", |line| {
        line["kind"] == "session_status" && line["session_id"] == parent_status.as_str()
    });
    let __pty_mark_18 = run.write(b"/delete\r");
    let question = run.wait_screen(__pty_mark_18, "the cascading delete question", |grid| {
        grid.contents.contains("It cannot be undone")
            && grid.contents.contains("delete all")
            && grid.contents.contains(&delegate)
    });
    assert!(question.contents.contains(&delegate));
    let __pty_mark_19 = run.write(b"\r");

    let leaving = parent.clone();
    let exited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        until(&feed_watch, "the parent to leave exited", |line| {
            hub_lines.push(line.clone());
            line["kind"] == "session_left"
                && line["payload"]["session_id"] == leaving.as_str()
                && line["payload"]["how"] == "exited"
        });
    }));
    assert!(
        exited.is_ok(),
        "parent exit missing; hub: {}; parent log: {}",
        setup.hub_log(),
        fs::read_to_string(session_dir(&setup, &parent).join("events.jsonl")).unwrap_or_default()
    );
    let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run.wait_screen_leading(
        __pty_mark_19,
        "home after the exact-set delete",
        |grid| grid.contents.contains("No sessions yet."),
        || {
            let recent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ask_recent(
                    &feed_watch,
                    &setup,
                    "c_recent_cascade_timeout",
                    "the test's recent answer at the cascade home wait expiry",
                )
            }));
            let recent = match recent {
                Ok(rows) => format!("hub recent session states: {rows:?}"),
                Err(_) => "hub recent session states unavailable".to_owned(),
            };
            // What a delete sees now: each lock, and the hub's own dry run for
            // the parent's cascade (a still-held session would be named in it).
            let locks = format!(
                "locks held: parent {}, delegate {}",
                lock_held(&setup, &parent),
                lock_held(&setup, &delegate)
            );
            let dry_run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                feed_watch.send(
                    &json!({"id": "c_dry_run_timeout", "command": "delete",
                        "args": {"session": parent, "cascade": true, "dry_run": true}})
                    .to_string(),
                );
                recv_answer(
                    &feed_watch,
                    "c_dry_run_timeout",
                    "the test's delete dry run at the cascade home wait expiry",
                )
            }));
            let dry_run = match dry_run {
                Ok(answer) => format!("hub dry run: {answer}"),
                Err(_) => "hub dry run unavailable".to_owned(),
            };
            // The delete reached the Hub when the feed carries `session_deleted`
            // for the parent; drain the feed for it, never gating the report.
            let parent_id = parent.clone();
            drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                until(&feed_watch, "the cascade's delete feed diagnostics", |line| {
                    hub_lines.push(line.clone());
                    line["kind"] == "session_deleted"
                        && line["payload"]["session_id"] == parent_id.as_str()
                });
            })));
            let delete_delivered = hub_lines.iter().any(|line| {
                line["kind"] == "session_deleted"
                    && line["payload"]["session_id"] == parent.as_str()
            });
            format!(
                "parent exit observed: {}; session_deleted observed: {delete_delivered}; {locks}; {dry_run}; {}; {recent}",
                exited.is_ok(),
                delete_timeout_diagnostics(&setup, &[&parent, &delegate], &hub_lines)
            )
        },
        )
    }));
    if let Err(payload) = waited {
        let base = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|held| (*held).to_owned())
            })
            .unwrap_or_default();
        panic!("{base}\n{}", notices_shown(&run.output()));
    }
    assert!(
        !session_dir(&setup, &parent).exists(),
        "the parent was deleted"
    );
    assert!(
        !session_dir(&setup, &delegate).exists(),
        "the delegate was deleted"
    );
    drop(hold_writer);
    drop(feed_watch);
    quit_pty(run, guard);
}

/// A cascade that changes between the dry run and the confirm refuses as
/// stale after stopping the live parent: the parent leaves exited on the
/// feed, home keeps its stopped row, the removed fork stays removed, and
/// the notice names the set the delete would remove now.
#[test]
fn stale_set_refusal_returns_home_with_the_stopped_parent() {
    let setup = Setup::new();
    let (mut run, guard, a, _release, _watchdog, feed_watch) = launch_blocked(&setup, &[], true);
    let b = "s_00000000000000b1";
    let c = "s_00000000000000c1";
    session(&setup, b, Some(&a));
    session(&setup, c, Some(&a));
    assert!(lock_held(&setup, &a), "the parent is live at delete time");
    let __pty_mark_20 = run.write(b"/delete\r");
    run.wait_screen(__pty_mark_20, "the delete question", |grid| {
        grid.contents.contains("It cannot be undone")
            && grid.contents.contains("delete all")
            && grid.contents.contains(b)
            && grid.contents.contains(c)
    });
    // The cascade changes while the question stands: the CLI removes one
    // fork, which the confirm must not silently drop from its set.
    let output = delete(&setup, &["--yes", b]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    // The CLI delete is synchronous: once it exits zero, the fork is
    // gone.
    assert!(
        !session_dir(&setup, b).exists(),
        "the CLI removed the fork while the question stood"
    );
    let __pty_mark_21 = run.write(b"\r");
    let leaving = a.clone();
    until(&feed_watch, "the parent to leave", move |line| {
        line["kind"] == "session_left"
            && line["payload"]["session_id"] == leaving.as_str()
            && line["payload"]["how"] == "exited"
    });
    let mut remaining = [a.clone(), c.to_owned()];
    remaining.sort();
    let expected = format!(
        "The sessions this delete would remove are now {}. Nothing was deleted.",
        remaining
            .iter()
            .map(|id| format!("`{id}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let home = run.wait_screen(__pty_mark_21, "home with the stopped parent", |grid| {
        grid.contents.contains(&expected) && grid.contents.contains(c)
    });
    assert!(home.contents.contains(&expected));
    assert!(session_dir(&setup, &a).exists(), "the stopped parent stays");
    assert!(session_dir(&setup, c).exists(), "the kept fork stays");
    drop(feed_watch);
    quit_pty(run, guard);
}

/// Starts a live parent that has finished its first turn, with a subscribed
/// hub feed ready to observe real descendant sessions.
fn launch_ready_parent(setup: &Setup) -> (support::DetachedTerminal, SessionGuard, String, Socket) {
    scripted(setup, json!([{"text": ["parent ready"]}]));
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let mut run = support::DetachedTerminal::spawn(setup, COLS, ROWS, &[], &[]);
    let _ready = run.ready();
    let hub_log = setup.home().join("logs").join("hub.log");
    fakes::wait_until("the terminal's Hub connection", setup.deadline, move || {
        fs::read_to_string(&hub_log).is_ok_and(|log| log.contains("client_connected"))
    });
    let feed_watch = Socket::connect(setup.deadline, &setup.hub_socket());
    feed(&feed_watch);
    let prompt = run.write(b"run it\r");
    let reply = run.wait_screen(prompt, "the parent reply", |grid| {
        grid.contents.contains("parent ready")
    });
    // settled: the parent-reply wait just above matched this screen.
    assert!(reply.contents.contains("parent ready"));
    let parent = wait_stored(setup, 1)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("the parent session started"));
    let parent_log = session_dir(setup, &parent).join("events.jsonl");
    fakes::wait_until("the parent turn to complete", setup.deadline, move || {
        fs::read_to_string(&parent_log).is_ok_and(|events| events.contains("turn_completed"))
    });
    assert!(lock_held(setup, &parent), "the parent remains live");
    (run, guard, parent, feed_watch)
}

/// Forks a real live child from `source` through the subscribed hub, then
/// identifies its live feed status without depending on the command's result
/// field names.
fn fork_session(
    feed_watch: &Socket,
    command_id: &str,
    source: &str,
    workspace: &Path,
    known_sessions: &[&str],
) -> String {
    feed_watch.send(
        &json!({
            "id": command_id,
            "command": "fork",
            "session_id": source,
            "args": {"workspace": workspace},
        })
        .to_string(),
    );
    let mut accepted = false;
    let mut child = None;
    until(
        feed_watch,
        "the fork answer and live child status",
        |line| {
            if line["payload"]["command_id"] == command_id {
                assert_eq!(line["kind"], "command_accepted", "{line}");
                accepted = true;
            }
            if line["kind"] == "session_status"
                && let Some(id) = line["session_id"].as_str()
                && !known_sessions.contains(&id)
            {
                child = Some(id.to_owned());
            }
            accepted && child.is_some()
        },
    );
    child.unwrap_or_else(|| panic!("the hub feed reports a new live child"))
}

/// `/delete` asks with the live hub's exact cascade preview. Esc removes
/// nothing; a later Enter stops and deletes that set, including an exited
/// child, a live child and its grandchild, but not an unrelated session.
#[test]
fn slash_delete_cascade_uses_real_hub_preview_and_esc_cancels_exact_set() {
    let setup = Setup::new();
    let (mut run, guard, parent, feed_watch) = launch_ready_parent(&setup);
    let unrelated = "s_00000000000000e1";
    let unrelated_dir = session(&setup, unrelated, None);
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let child = fork_session(
        &feed_watch,
        "c_fork_child",
        &parent,
        &workspace,
        &[parent.as_str()],
    );
    assert!(lock_held(&setup, &child), "the child is live");
    let grandchild = fork_session(
        &feed_watch,
        "c_fork_grandchild",
        &child,
        &workspace,
        &[parent.as_str(), child.as_str()],
    );
    assert!(lock_held(&setup, &grandchild), "the grandchild is live");
    let exited_child = "s_00000000000000d1";
    let exited_child_dir = session(&setup, exited_child, Some(&parent));

    feed_watch.send(
        &json!({
            "id": "c_delete_preview",
            "command": "delete",
            "args": {"session": parent, "cascade": true, "dry_run": true},
        })
        .to_string(),
    );
    let preview = recv_answer(
        &feed_watch,
        "c_delete_preview",
        "the real hub delete preview",
    );
    assert_eq!(preview["kind"], "command_accepted", "{preview}");
    let mut preview_sessions = preview["payload"]["result"]["sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("the hub preview names sessions: {preview}"))
        .iter()
        .map(|row| {
            row.as_str()
                .unwrap_or_else(|| panic!("preview session id: {row}"))
                .to_owned()
        })
        .collect::<Vec<_>>();
    let mut expected = vec![
        parent.clone(),
        child.clone(),
        grandchild.clone(),
        exited_child.into(),
    ];
    preview_sessions.sort();
    expected.sort();
    assert_eq!(
        preview_sessions, expected,
        "the real hub's complete cascade"
    );
    let mut preview_held = preview["payload"]["result"]["held"]
        .as_array()
        .unwrap_or_else(|| panic!("the hub preview names held sessions: {preview}"))
        .iter()
        .map(|id| {
            id.as_str()
                .unwrap_or_else(|| panic!("held session id: {id}"))
                .to_owned()
        })
        .collect::<Vec<_>>();
    let mut expected_held = vec![parent.clone(), child.clone(), grandchild.clone()];
    preview_held.sort();
    expected_held.sort();
    assert_eq!(
        preview_held, expected_held,
        "the real hub sees all live rows"
    );

    let request = run.write(b"/delete\r");
    let question = run.wait_screen(request, "the real cascade question", |grid| {
        grid.contents.contains("It cannot be undone")
            && grid.contents.contains("delete all")
            && expected.iter().all(|id| grid.contents.contains(id))
            && !grid.contents.contains(unrelated)
    });
    for id in &expected {
        // settled: the question wait just above checked this cascade set.
        assert!(question.contents.contains(id), "the question names {id}");
    }
    let cancel = run.write(b"\x1b[27u");
    let back = run.wait_screen(cancel, "the canceled cascade question", |grid| {
        grid.contents.contains("parent ready") && !grid.contents.contains("It cannot be undone")
    });
    // settled: the cancellation wait just above matched this screen.
    assert!(back.contents.contains("parent ready"));
    assert!(
        session_dir(&setup, &parent).exists(),
        "Esc keeps the parent"
    );
    assert!(
        session_dir(&setup, &child).exists(),
        "Esc keeps the live child"
    );
    assert!(
        session_dir(&setup, &grandchild).exists(),
        "Esc keeps the live grandchild"
    );
    assert!(exited_child_dir.exists(), "Esc keeps the exited child");
    assert!(unrelated_dir.exists(), "Esc keeps the unrelated session");
    assert!(lock_held(&setup, &parent));
    assert!(lock_held(&setup, &child));
    assert!(lock_held(&setup, &grandchild));

    let request = run.write(b"/delete\r");
    let question = run.wait_screen(request, "the confirmed cascade question", |grid| {
        grid.contents.contains("It cannot be undone")
            && expected.iter().all(|id| grid.contents.contains(id))
    });
    for id in &expected {
        // settled: the question wait just above checked this cascade set.
        assert!(question.contents.contains(id), "Enter question names {id}");
    }
    let _confirm = run.write(b"\r");
    let mut deleted = Vec::new();
    let expected_events = expected.clone();
    until(
        &feed_watch,
        "the exact confirmed session deletion events",
        |line| {
            if line["kind"] == "session_deleted"
                && let Some(id) = line["payload"]["session_id"].as_str()
            {
                deleted.push(id.to_owned());
            }
            deleted.len() >= expected_events.len()
        },
    );
    deleted.sort();
    assert_eq!(deleted, expected, "Enter deletes exactly the previewed set");
    for id in &expected {
        assert!(!session_dir(&setup, id).exists(), "Enter deletes {id}");
    }
    assert!(
        unrelated_dir.exists(),
        "Enter preserves the unrelated session"
    );
    drop(feed_watch);
    quit_pty(run, guard);
}

/// `fiber resume` starts with a fresh import-offer home, but `/delete`
/// opens its question with and without a child before the live sessions close.
#[test]
fn resumed_delete_question_appears_with_pending_import_offer() {
    for with_child in [false, true] {
        let setup = Setup::new();
        scripted(
            &setup,
            json!([{"text": ["parent ready"]}, {"text": ["open proven"]}]),
        );
        let workspace = setup.workspace().to_string_lossy().into_owned();
        let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
        let hub = Arc::new(Mutex::new(None));
        let (hub_client, hello) = support::connect_detached_hub(&setup, &hub);
        assert_eq!(hello["kind"], "hub_hello", "the real Hub started");
        let feed_watch = Socket::connect(setup.deadline, &setup.hub_socket());
        feed(&feed_watch);

        let parent = support::start_session(&hub_client, &workspace, "run it");
        assert_eq!(wait_stored(&setup, 1), vec![parent.clone()]);
        let parent_id = parent.clone();
        until(&feed_watch, "the parent's live session_status", |line| {
            line["kind"] == "session_status" && line["session_id"] == parent_id.as_str()
        });
        let parent_log = session_dir(&setup, &parent).join("events.jsonl");
        fakes::wait_until(
            "the parent's first turn to complete",
            setup.deadline,
            move || {
                fs::read_to_string(&parent_log)
                    .is_ok_and(|events| events.contains("turn_completed"))
            },
        );
        assert!(lock_held(&setup, &parent), "the parent remains live");

        let child = if with_child {
            let workspace = fs::canonicalize(setup.workspace()).unwrap();
            let child = fork_session(
                &feed_watch,
                "c_resume_delete_child",
                &parent,
                &workspace,
                &[parent.as_str()],
            );
            assert!(lock_held(&setup, &child), "the child remains live");
            Some(child)
        } else {
            None
        };
        let mut expected = vec![parent.clone()];
        if let Some(child) = &child {
            expected.push(child.clone());
        }

        let receipts =
            ["import-claude-code.json", "import-codex.json"].map(|name| setup.home().join(name));
        assert!(
            receipts.iter().all(|path| !path.exists()),
            "the unseeded home has no import receipt: {receipts:?}"
        );
        let held = hold_open(&setup);
        let resume_args = ["resume", parent.as_str()];
        let mut resumed = support::pty::Run::spawn_unseeded(&setup, COLS, ROWS, &resume_args, &[]);
        let ready = resumed.ready();
        resumed.wait_screen(ready, "the resumed parent", |grid| {
            grid.contents.contains("parent ready")
        });
        // The transcript shows before the open ends, so it is no proof of
        // the end: until then Enter leaves a slash command in the box.
        resumed.write(b"/delete");
        let early = resumed.write(b"\r");
        resumed.wait_screen(early, "the /delete entered during the open", |grid| {
            grid.contents
                .contains("Not sent: the session is still opening.")
                && grid.contents.contains("/delete")
        });
        let erase = resumed.write(&[0x7f; "/delete".len()]);
        resumed.wait_screen(erase, "the emptied box", |grid| {
            !grid.contents.contains("/delete")
        });
        // A message is held through the open (`docs/tui.md`, "Rewind"), so
        // its reply proves the end.
        let message = resumed.write(b"once open\r");
        held.release();
        resumed.wait_screen(message, "the reply to the resumed parent", |grid| {
            grid.contents.contains("open proven")
        });

        let draft = resumed.write(b"/delete");
        resumed.wait_screen(draft, "the /delete draft", |grid| {
            grid.contents.contains("/delete")
        });
        let submit = resumed.write(b"\r");
        let question = resumed.wait_screen(submit, "the resumed /delete question", |grid| {
            grid.contents.contains("It cannot be undone")
                && expected.iter().all(|id| grid.contents.contains(id))
        });
        for id in &expected {
            // settled: the question wait just above checked this cascade set.
            assert!(question.contents.contains(id), "the question names {id}");
        }

        let cancel = resumed.write(b"\x1b[27u");
        resumed.wait_screen(cancel, "the canceled resumed delete question", |grid| {
            grid.contents.contains("parent ready") && !grid.contents.contains("It cannot be undone")
        });
        for id in expected.iter().rev() {
            let session_socket = Socket::connect(setup.deadline, &setup.session_socket(id));
            support::close_session(&session_socket);
        }
        let mut left = Vec::new();
        until(
            &feed_watch,
            "every resumed delete session to leave",
            |line| {
                if line["kind"] == "session_left"
                    && let Some(id) = line["payload"]["session_id"].as_str()
                    && expected.iter().any(|expected| expected == id)
                    && !left.iter().any(|left_id| left_id == id)
                {
                    left.push(id.to_owned());
                }
                left.len() == expected.len()
            },
        );
        left.sort();
        expected.sort();
        assert_eq!(left, expected, "every live session closed before cleanup");
        drop(feed_watch);

        resumed.write(b"\x03\x03\r");
        drop(held);
        stop_hub(&setup);
        let output = resumed.wait();
        assert_eq!(output.status.code(), Some(0));
        guard.wait_gone();
    }
}

/// A terminal's open, held: a stand-in on the hub's socket passes lines both
/// ways but keeps back the `full` subscribe, and what follows it, until
/// [`HeldOpen::release`]. Dropping it puts the hub's socket back.
struct HeldOpen {
    socket: PathBuf,
    real: PathBuf,
    release: mpsc::Sender<()>,
}

impl HeldOpen {
    fn release(&self) {
        self.release.send(()).unwrap();
    }
}

impl Drop for HeldOpen {
    fn drop(&mut self) {
        // The rename replaces the stand-in's socket file.
        fs::rename(&self.real, &self.socket).unwrap_or(());
    }
}

/// Holds the next terminal's open. The hub must already be running.
fn hold_open(setup: &Setup) -> HeldOpen {
    let socket = setup.hub_socket();
    let real = socket.with_file_name("hub.real");
    fs::rename(&socket, &real).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let (release, released) = mpsc::channel::<()>();
    let hub = real.clone();
    let released = Arc::new(Mutex::new(released));
    thread::spawn(move || {
        while let Ok((client, _)) = listener.accept() {
            let server = UnixStream::connect(&hub).unwrap();
            let mut from_hub = server.try_clone().unwrap();
            let mut to_client = client.try_clone().unwrap();
            thread::spawn(move || {
                std::io::copy(&mut from_hub, &mut to_client).unwrap_or(0);
                to_client.shutdown(Shutdown::Both).unwrap_or(());
            });
            let released = Arc::clone(&released);
            thread::spawn(move || relay_holding_open(client, server, &released));
        }
    });
    HeldOpen {
        socket,
        real,
        release,
    }
}

/// Passes `client`'s lines to `server`, waiting on `released` before the
/// first `full` subscribe.
fn relay_holding_open(
    client: UnixStream,
    mut server: UnixStream,
    released: &Mutex<mpsc::Receiver<()>>,
) {
    let mut held = false;
    for line in BufReader::new(client).split(b'\n') {
        let Ok(mut line) = line else { break };
        let full = serde_json::from_slice::<Value>(&line)
            .is_ok_and(|line| line["command"] == "subscribe" && line["args"]["level"] == "full");
        if full && !held {
            held = true;
            // A dropped sender ends the hold too: the test is over.
            released.lock().unwrap().recv().unwrap_or(());
        }
        line.push(b'\n');
        if server.write_all(&line).is_err() {
            break;
        }
    }
    server.shutdown(Shutdown::Both).unwrap_or(());
}

/// The hub's feed scan, held: its keeper probe is blocked reading the lock
/// of a made-up session, before it lists `run/`. No session that starts
/// while this lives is seen by a scan. Dropping it lets the scan go on.
pub(crate) struct HeldScan {
    socket: PathBuf,
    _writer: File,
}

impl Drop for HeldScan {
    fn drop(&mut self) {
        // Unlinked before the writer closes, so no later probe finds it.
        fs::remove_file(&self.socket).unwrap_or(());
    }
}

fn hold_scan(setup: &Setup) -> HeldScan {
    let id = "s_00000000000000f1";
    let dir = setup
        .home()
        .join("projects")
        .join("held-scan")
        .join("sessions")
        .join(id);
    fs::create_dir_all(&dir).unwrap();
    // The feed follows this session for good, so the only later reader of
    // its lock is the keeper probe. A probe is hung up on, which reads as
    // keeper-or-gone.
    let socket = setup.home().join("run").join(id);
    let listener = UnixListener::bind(&socket).unwrap();
    let (followed, follow) = mpsc::channel();
    thread::spawn(move || {
        let mut feeds = Vec::new();
        while let Ok((stream, _)) = listener.accept() {
            let mut line = String::new();
            let read = BufReader::new(&stream).read_line(&mut line);
            if read.is_ok() && line.contains("c_hub_feed_") {
                feeds.push(stream);
                // Nobody waits for a second one.
                followed.send(()).unwrap_or(());
            }
        }
    });
    setup
        .deadline
        .recv(&follow)
        .expect("the hub's feed follows the made-up session");
    let lock = dir.join("session.lock");
    let made = std::process::Command::new("mkfifo")
        .arg(&lock)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo: {made}");
    // Opening a FIFO to write returns once the probe has opened it to read.
    let (parked, probe) = mpsc::channel();
    let opened = lock.clone();
    thread::spawn(move || parked.send(File::options().write(true).open(opened)));
    let writer = setup
        .deadline
        .recv(&probe)
        .expect("the hub's scan parks on the held lock")
        .unwrap();
    // The parked probe keeps its end open; nobody else blocks on it.
    fs::remove_file(&lock).unwrap();
    HeldScan {
        socket,
        _writer: writer,
    }
}

/// Starts a terminal, holds the hub's scan, then runs one turn in a new
/// session no scan has seen.
pub(crate) fn launch_unscanned(
    setup: &Setup,
) -> (
    support::DetachedTerminal,
    SessionGuard,
    String,
    Socket,
    HeldScan,
) {
    scripted(setup, json!([{"text": ["unscanned ready"]}]));
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let mut run = support::DetachedTerminal::spawn(setup, COLS, ROWS, &[], &[]);
    let _ready = run.ready();
    let hub_log = setup.home().join("logs").join("hub.log");
    fakes::wait_until("the terminal's Hub connection", setup.deadline, move || {
        fs::read_to_string(&hub_log).is_ok_and(|log| log.contains("client_connected"))
    });
    let feed_watch = Socket::connect(setup.deadline, &setup.hub_socket());
    feed(&feed_watch);
    let held = hold_scan(setup);
    let prompt = run.write(b"run it\r");
    run.wait_screen(prompt, "the reply", |grid| {
        grid.contents.contains("unscanned ready")
    });
    let id = wait_stored(setup, 1)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("the session started"));
    let log = session_dir(setup, &id).join("events.jsonl");
    fakes::wait_until("the turn to complete", setup.deadline, move || {
        fs::read_to_string(&log).is_ok_and(|events| events.contains("turn_completed"))
    });
    (run, guard, id, feed_watch, held)
}

/// Waits for `kind` for session `id` on the feed, which must have said the
/// session left first.
pub(crate) fn left_then(feed_watch: &Socket, id: &str, kind: &'static str) {
    let id = id.to_owned();
    let mut left = false;
    until(feed_watch, "the session to leave, then go", move |line| {
        let ours = line["payload"]["session_id"] == id.as_str();
        left |= ours && line["kind"] == "session_left";
        let gone = ours && line["kind"] == kind;
        assert!(!gone || left, "session_left comes first: {line}");
        gone
    });
}

/// `/delete` confirmed before any scan sees the session finishes, and Home
/// shows no live row for it.
#[test]
fn slash_delete_before_the_first_scan_sees_the_session_finishes() {
    let setup = Setup::new();
    let (mut run, guard, id, feed_watch, held) = launch_unscanned(&setup);
    let asked = run.write(b"/delete\r");
    run.wait_screen(asked, "the delete question", |grid| {
        grid.contents.contains("It cannot be undone")
    });
    let confirmed = run.write(b"\r");
    left_then(&feed_watch, &id, "session_deleted");
    run.wait_screen(confirmed, "home after delete", |grid| {
        grid.contents.contains("No sessions yet.")
    });
    assert!(!session_dir(&setup, &id).exists());
    drop(held);
    quit_pty(run, guard);
}
