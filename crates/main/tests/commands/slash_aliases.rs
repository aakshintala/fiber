//! Binary-level tests of the slash aliases (see #3442): the built
//! `fiber` on a pty, typing each alias and asserting the same screen or
//! action as its canonical command, with the alias on the same
//! slash-list row.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use serde_json::json;
use std::fs;
use support::hold::Hold;
use support::pty::Run;
use support::{Deadline, Setup, write_json};

/// The terminal emits this synchronized-output marker after each frame
/// (`docs/tui.md`, "Performance").
const FRAME_END: &[u8] = b"\x1b[?2026l";

/// The terminal on home: an offline model keeps boot free of the
/// network, and teardown stops the hub explicitly, so `wait` stays within
/// the test's deadline.
fn terminal(setup: &Setup) -> support::DetachedTerminal {
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m"}),
    );
    support::DetachedTerminal::spawn(
        setup,
        120,
        32,
        &[],
        &[
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
            ("TERM", "xterm-256color"),
        ],
    )
}

/// A setup whose `/rules` view lists one standing rule.
fn rules_setup() -> Setup {
    let setup = Setup::new();
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "git status",
                "added": 1000, "session_id": "s_aaa"})
        ),
    )
    .unwrap();
    setup
}

/// Quits from home after Ctrl+C clears any remaining input, then checks
/// the restored terminal and a clean exit.
fn quit(mut run: support::DetachedTerminal, command: &str) {
    let __pty_mark_1 = run.write(b"\x03");
    let __pty_mark_2 = run.wait_bytes(__pty_mark_1, FRAME_END, "the cleared home-input frame");
    let __pty_mark_3 = run.write(b"/quit\r");
    run.wait_screen(__pty_mark_3, "the restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    run.stop_hub();
    let finished = run.run.wait();
    assert_eq!(finished.status.code(), Some(0), "{command}");
}

/// The first grid row containing `needle`.
fn row_with(grid: &support::pty::Grid, needle: &str, command: &str) -> String {
    grid.rows
        .iter()
        .find(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} for {command} in\n{}", grid.contents))
        .clone()
}

/// Types `prefix`, waits for the slash-list row and its frame to finish,
/// types `rest`, and returns the output offset before `rest`.
fn run_slash(run: &mut Run, prefix: &str, row: &str, rest: &str, command: &str) -> usize {
    let __pty_mark_4 = run.write(prefix.as_bytes());
    let what = format!("the slash-list row for {command}");
    run.wait_screen(__pty_mark_4, &what, |grid| grid.contents.contains(row));
    let __pty_mark_5 = run.wait_bytes(__pty_mark_4, FRAME_END, "the slash-list frame");
    let rest_input = run.output().len();
    let __pty_mark_6 = run.write(rest.as_bytes());
    rest_input
}

/// Opens a command's view, returns the row containing `marker`, then
/// closes the view and quits.
fn view_row(
    setup: &Setup,
    command: &str,
    prefix: &str,
    row: &str,
    rest: &str,
    marker: &str,
) -> String {
    let mut run = terminal(setup);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_7 = run.ready();
    run_slash(&mut run, prefix, row, rest, command);
    let view = run.wait_screen(__pty_mark_7, "the command view", |grid| {
        grid.contents.contains(marker)
    });
    let __pty_mark_8 = run.wait_bytes(__pty_mark_7, FRAME_END, "the command view frame");
    let found = row_with(&view, marker, command);

    run.write(b"\x1b[27u"); // Kitty-protocol Esc
    run.wait_screen(__pty_mark_8, "the closed command view", |grid| {
        !grid.contents.contains(marker)
    });
    let __pty_mark_9 = run.wait_bytes(__pty_mark_8, FRAME_END, "the closed command view frame");
    quit(run, command);
    found
}

/// The rebinding screen's footer line after running `command` through
/// `prefix` plus `rest`, for the row `row`.
fn rebinding_footer(command: &str, prefix: &str, row: &str, rest: &str) -> String {
    view_row(&Setup::new(), command, prefix, row, rest, "Enter rebind")
}

#[test]
fn keymap_opens_the_rebinding_screen_like_keys() {
    // The row shows `/keybindings` before `/keymap` (`docs/tui.md`, "Slash commands").
    let keys = rebinding_footer("/keys", "/keys", "keys /keybindings /keymap", "\r");
    let keymap = rebinding_footer("/keymap", "/keymap", "keys /keybindings /keymap", "\r");
    assert_eq!(keymap, keys);
}

/// The standing-rules row after running `command` through `prefix`
/// plus `rest`, for the row `row`.
fn rules_row(command: &str, prefix: &str, row: &str, rest: &str) -> String {
    view_row(
        &rules_setup(),
        command,
        prefix,
        row,
        rest,
        "allow shell:git status",
    )
}

#[test]
fn permissions_opens_the_standing_rules_like_rules() {
    // The table and alias rule set this row order (`docs/tui.md`, "Slash commands").
    let rules = rules_row("/rules", "/rules", "rules /permissions", "\r");
    let permissions = rules_row("/permissions", "/permissions", "rules /permissions", "\r");
    assert_eq!(permissions, rules);
}

/// The home notice after running `command` through `prefix` plus
/// `rest`, for the row `row`.
fn home_notice(command: &str, prefix: &str, row: &str, rest: &str, notice: &str) -> String {
    let setup = Setup::new();
    let mut run = terminal(&setup);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_10 = run.ready();
    run_slash(&mut run, prefix, row, rest, command);
    let grid = run.wait_screen(__pty_mark_10, "the home notice", |grid| {
        grid.contents.contains(notice)
    });
    let __pty_mark_11 = run.wait_bytes(__pty_mark_10, FRAME_END, "the home notice frame");
    let found = row_with(&grid, notice, command);
    quit(run, command);
    found
}

#[test]
fn stop_asks_to_close_all_like_close() {
    // The table and alias rule set this row order (`docs/tui.md`, "Slash commands").
    let row = "close /stop";
    let close = home_notice(
        "/close all",
        "/close",
        row,
        " all\r",
        "No sessions to close.",
    );
    let stop = home_notice("/stop all", "/sto", row, "p all\r", "No sessions to close.");
    assert_eq!(stop, close);
}

/// The `/jobs` slash-list row, carrying its aliases.
const JOBS_ROW: &str = "jobs /tasks /ps";

/// A setup whose scripted turn starts one background shell job, held
/// on a FIFO: the job reports its group id on the ready FIFO, then
/// blocks until `/close` stops it. The fake provider installs first;
/// the scripted `config.json` lands after `setup.provider`, which
/// rewrites it. Returns the setup with its provider server, held to
/// the test's end, the job's ready FIFO and its release.
fn jobs_setup() -> (Setup, fakes::ProviderServer, fakes::children::Ready, Hold) {
    let setup = Setup::new();
    let workspace = setup.workspace();
    // The job reports its group id here; the read opens before the
    // run, so the first line is never lost.
    let ready_fifo = setup.root.path().join("ready.fifo");
    fakes::fifo(&ready_fifo);
    let ready = fakes::children::Ready::at(&ready_fifo, &|| setup.deadline.left());
    let command = format!(
        "echo $$ > '{}'; head -n 1 '{}'",
        ready_fifo.display(),
        workspace.join("hold").display()
    );
    write_json(
        &workspace.join("s.json"),
        &json!({"steps": [
            {"tool_calls": [{"name": "shell",
                "arguments": {"command": command, "run_in_background": true}}]},
            {"text": ["Done."]},
        ]}),
    );
    // The reviewer allows far more calls than the turn makes, so no
    // approval stalls the job's start.
    write_json(
        &workspace.join("r.json"),
        &json!({"steps": [
            {"text": ["allow"]}, {"text": ["allow"]},
            {"text": ["allow"]}, {"text": ["allow"]},
        ]}),
    );
    let server = fakes::ProviderServer::start([]).unwrap();
    setup.provider(&server);
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "scripted/s.json",
            "reviewer": {"model": "scripted/r.json"},
        }),
    );
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": command}),
        ),
    )
    .unwrap();
    // The helper's guard kills the job's group if the test fails before
    // the release lets the read finish.
    let hold = Hold::park(&setup, &command);
    (setup, server, ready, hold)
}

/// A setup whose scripted turn answers at once: the attached session
/// holds no job.
fn empty_setup() -> (Setup, fakes::ProviderServer) {
    let setup = Setup::new();
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [
            {"text": ["Done."]},
        ]}),
    );
    let server = fakes::ProviderServer::start([]).unwrap();
    setup.provider(&server);
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "scripted/s.json",
        }),
    );
    (setup, server)
}

/// Waits under `deadline` until no session socket remains beside the
/// hub's: the closed session has exited, so `/quit` meets no live
/// session and asks nothing. A session-close wait, so the caller
/// passes the cleanup phase.
fn until_no_sessions(deadline: Deadline, setup: &Setup, what: &str) {
    let run = setup.home().join("run");
    fakes::wait_until(what, deadline, move || {
        fs::read_dir(&run)
            .unwrap_or_else(|error| panic!("reading {}: {error}", run.display()))
            .map(|entry| entry.unwrap_or_else(|error| panic!("reading {}: {error}", run.display())))
            .all(|entry| entry.file_name().to_string_lossy() == "hub")
    });
}

/// The scripted run: spawns after the scripted `config.json` lands,
/// since `terminal()` also writes its offline-model configuration.
fn scripted(setup: &Setup) -> support::DetachedTerminal {
    support::DetachedTerminal::spawn(
        setup,
        120,
        32,
        &[],
        &[
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
            ("TERM", "xterm-256color"),
        ],
    )
}

/// Types `command` with a job running and asserts the jobs list opens
/// on its heading and job row, then closes the list, closes the
/// session and quits.
fn running_case(command: &str) {
    // The command table and alias rule place `/jobs` after `/delegates`
    // (`docs/tui.md`, "Slash commands").
    let (setup, _server, ready, release) = jobs_setup();
    let mut run = scripted(&setup);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_12 = run.ready();
    let __pty_mark_13 = run.write(b"go\r");
    // Child readiness: the background job's group id.
    let group = ready.wait(setup.deadline)[0];
    // The finished turn plus the Jobs rail chip's `1 running` are the
    // stronger signal: Fiber has folded `job_started`, so the job list
    // holds the job.
    run.wait_screen(__pty_mark_13, "the finished turn", |grid| {
        grid.contents.contains("Done.") && grid.contents.contains("1 running")
    });
    // The slash row carries the aliases; Enter opens the list.
    let __pty_mark_14 = run.write(command.as_bytes());
    run.wait_screen(__pty_mark_14, "the slash-list row", |grid| {
        grid.contents.contains(JOBS_ROW)
    });
    let __pty_mark_15 = run.wait_bytes(__pty_mark_14, FRAME_END, "the slash-list frame");
    let __pty_mark_16 = run.write(b"\r");
    // The Jobs card has this heading and one row per job (`docs/tui.md`, "Swapped views").
    let view = run.wait_screen(__pty_mark_16, "the jobs list", |grid| {
        grid.contents.contains("Jobs · 1 running")
    });
    let __pty_mark_17 = run.wait_bytes(__pty_mark_16, FRAME_END, "the jobs list frame");
    let _heading = row_with(&view, "Jobs · 1 running", command);
    assert!(
        view.rows.iter().any(|row| row.contains("◆")),
        "the listed job row for {command} in\n{}",
        view.contents
    );
    // Esc closes the list again, back on the conversation.
    run.write(b"\x1b[27u"); // Kitty-protocol Esc
    let _closed = run.wait_screen(__pty_mark_17, "the closed jobs list", |grid| {
        !grid.contents.contains("Jobs · 1 running") && grid.contents.contains("Done.")
    });
    let __pty_mark_18 = run.wait_bytes(__pty_mark_17, FRAME_END, "the closed jobs list frame");
    // `/close` returns home and stops the held job: its group empties.
    // `/close` stops the session's jobs (`docs/tui.md`, "Quit"); a command
    // ends when its group empties, and stopping sends SIGTERM/SIGKILL
    // (`docs/tools.md`, "Running a command").
    let __pty_mark_19 = run.write(b"/close\r");
    run.wait_screen(__pty_mark_19, "home after /close", |grid| {
        grid.contents.contains("Enter starts a session")
    });
    assert!(
        fakes::group_empties(group, setup.deadline.cleanup_phase()),
        "the held job's group empties after /close for {command}"
    );
    // The session itself has exited before `/quit` may meet it.
    until_no_sessions(
        setup.deadline.cleanup_phase(),
        &setup,
        "the closed session to exit",
    );
    release.stand_down(setup.deadline.cleanup_phase());
    quit(run, command);
}

/// Types `command` with an attached session but no job: the notice
/// shows and no list opens.
fn empty_case(command: &str) {
    // The command table and alias rule place `/jobs` after `/delegates`
    // (`docs/tui.md`, "Slash commands").
    let (setup, _server) = empty_setup();
    let mut run = scripted(&setup);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_20 = run.ready();
    let __pty_mark_21 = run.write(b"go\r");
    run.wait_screen(__pty_mark_21, "the finished turn", |grid| {
        grid.contents.contains("Done.")
    });
    let __pty_mark_22 = run.write(command.as_bytes());
    run.wait_screen(__pty_mark_22, "the slash-list row", |grid| {
        grid.contents.contains(JOBS_ROW)
    });
    let __pty_mark_23 = run.wait_bytes(__pty_mark_22, FRAME_END, "the slash-list frame");
    let __pty_mark_24 = run.write(b"\r");
    let grid = run.wait_screen(__pty_mark_24, "the empty notice", |grid| {
        grid.contents.contains("No jobs running")
    });
    let __pty_mark_25 = run.wait_bytes(__pty_mark_24, FRAME_END, "the empty notice frame");
    // No list opens: the conversation stays on screen, with no empty frame.
    assert!(grid.contents.contains("Done."), "{command}");
    assert!(!grid.contents.contains("Nothing running."), "{command}");
    let _notice = row_with(&grid, "No jobs running", command);
    // `/close` returns home; `/quit` exits once the session has.
    let __pty_mark_26 = run.write(b"/close\r");
    run.wait_screen(__pty_mark_26, "home after /close", |grid| {
        grid.contents.contains("Enter starts a session")
    });
    until_no_sessions(
        setup.deadline.cleanup_phase(),
        &setup,
        "the closed session to exit",
    );
    quit(run, command);
}

#[test]
fn jobs_opens_the_running_jobs_list() {
    running_case("/jobs");
}

#[test]
fn tasks_opens_the_running_jobs_list_like_jobs() {
    running_case("/tasks");
}

#[test]
fn ps_opens_the_running_jobs_list_like_jobs() {
    running_case("/ps");
}

#[test]
fn jobs_shows_no_jobs_running_with_no_job() {
    empty_case("/jobs");
}

#[test]
fn jobs_on_home_shows_no_session_on_screen() {
    // The command table and alias rule place `/jobs` after `/delegates`
    // (`docs/tui.md`, "Slash commands").
    let command = "/jobs";
    let setup = Setup::new();
    let mut run = terminal(&setup);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_27 = run.ready();
    run_slash(&mut run, command, JOBS_ROW, "\r", command);
    let grid = run.wait_screen(__pty_mark_27, "the home notice", |grid| {
        grid.contents.contains("No session on screen.")
    });
    let __pty_mark_28 = run.wait_bytes(__pty_mark_27, FRAME_END, "the home notice frame");
    // Nothing opens: home stays on screen, with no jobs frame.
    assert!(
        grid.contents.contains("Enter starts a session"),
        "{command}"
    );
    assert!(!grid.contents.contains("Nothing running."), "{command}");
    let _notice = row_with(&grid, "No session on screen.", command);
    quit(run, command);
}
