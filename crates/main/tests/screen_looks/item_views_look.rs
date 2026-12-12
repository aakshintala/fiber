//! Binary-level tests of the delegate view and a job's pty view
//! (`docs/tui.md`, "Swapped views"): the real binary on a 160x48 pty in
//! truecolour, with the scripted provider answering, draws the doc's
//! swapped-view rows (top row, bold breadcrumb, `surface` status card,
//! live-screen line, `turn` slab, input hints).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::io::Write as _;
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};

use serde_json::json;
use support::hold::Hold;
use support::pty::{Colour, Grid, Mark, Run};
use support::{Deadline, Setup, TRUECOLOUR, write_json};

/// `error` in the dark theme.
const ERROR: Colour = Colour::Rgb(255, 93, 115);
/// `surface` in the dark theme.
const SURFACE: Colour = Colour::Rgb(26, 26, 34);
/// `turn` in the dark theme.
const TURN: Colour = Colour::Rgb(16, 16, 23);

/// The reviewer answers and the allow-rules both fixtures share: the
/// parent's steps differ, but every tool call is allowed either way.
fn write_shared(setup: &Setup, command: &str) {
    write_json(
        &setup.workspace().join("r.json"),
        &json!({"steps": [
            {"text": ["allow"]}, {"text": ["allow"]},
            {"text": ["allow"]}, {"text": ["allow"]},
        ]}),
    );
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "scripted/s.json", "reviewer": {"model": "scripted/r.json"},
            "roles": {"delegate": "fiber:scripted/d.json"},
            "hub": {"idle_exit_ms": 1000}
        }),
    );
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n",
            json!({"decision": "allow", "tool": "delegate_spawn", "prefix": ""}),
            json!({"decision": "allow", "tool": "shell", "prefix": command}),
        ),
    )
    .unwrap();
}

/// A two-request delegate script for the footer-close proof: its first
/// tool call blocks on the held `head`, and its only remaining response
/// is not needed while the item view is open. The parent script has only
/// two responses too: spawn the delegate, then answer.
fn footer_close_setup() -> (Setup, Hold) {
    let setup = Setup::new();
    let command = format!("head -n 1 {}", setup.workspace().join("hold").display());
    write_json(
        &setup.workspace().join("d.json"),
        &json!({"steps": [
            {"tool_calls": [{"name": "shell", "arguments": {"command": command}}],
             "usage": {"input": 650000}},
            {"text": ["Reviewed."]}
        ]}),
    );
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [
            {"tool_calls": [{"name": "delegate_spawn", "arguments": {
                "description": "review the parser", "prompt": "go",
                "model": "fiber:scripted/d.json"}}], "usage": {"input": 1200}},
            {"text": ["Done."]}
        ]}),
    );
    write_shared(&setup, &command);
    let hold = Hold::park(&setup, &command);
    (setup, hold)
}

/// Only the delegate is held: the parent spawns one delegate whose
/// blocking step runs `head -n 1 <hold>` in the background, then
/// answers. The background move is immediate, so the panel row draws
/// without the foreground's 30-second move wait; the held job still
/// parks the delegate until the test releases it. No tty job starts,
/// so releasing the hold finishes the delegate alone.
fn delegate_setup() -> (Setup, Hold) {
    let setup = Setup::new();
    let command = format!("head -n 1 {}", setup.workspace().join("hold").display());
    write_json(
        &setup.workspace().join("d.json"),
        &json!({"steps": [
            {"tool_calls": [{"name": "shell", "arguments": {"command": command, "run_in_background": true}}]},
            {"text": ["Reviewed."]},
            {"text": ["Steered."]},
            // The tool result, the steer and the shell's own end each
            // start a turn; the spare covers no further turn.
            {"text": ["Settled."]},
            {"text": ["Resting."]},
        ]}),
    );
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [
            {"tool_calls": [{"name": "delegate_spawn", "arguments": {
                "description": "review the parser", "prompt": "go",
                "model": "fiber:scripted/d.json"}}],
             "usage": {"input": 1200}},
            {"text": ["Done."]},
            // The delegate's finish is the parent's next input; the
            // spare covers no further turn.
            {"text": ["Noted."]},
            {"text": ["Calm."]},
        ]}),
    );
    write_shared(&setup, &command);
    let hold = Hold::park(&setup, &command);
    (setup, hold)
}

/// Dropping the helper without any release write reaps the parked holder:
/// the parent-death cleanup path, which is the leak this helper closes.
/// The pre-drop guard pins the test against vacuity: `try_matching_exits`
/// passes when nothing matches, so without a live match on the holder's
/// own pid the reap below would prove nothing.
#[test]
fn hold_drop_releases_and_reaps_the_holder() {
    let setup = Setup::new();
    // Per-process like the job command, not per-hold: a sibling test
    // process can match by pid prefix; the absolute path keeps the helper
    // on its hold-path derivation.
    let command = format!(
        "head -n 1 {} #{}",
        setup.workspace().join("hold").display(),
        std::process::id()
    );
    let hold = support::hold::Hold::park(&setup, &command);
    // A second read+write handle, held open across the drop below: the
    // helper's own handle closing must not EOF-release the holder, so the
    // reap proves the watchdog kill rather than the EOF path. Still no
    // release write anywhere in this test.
    let second = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(setup.workspace().join("hold"))
        .unwrap();
    let mut holder = Command::new("sh")
        .arg("-c")
        .arg(&command)
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = holder.id();
    assert!(fakes::pid_alive(pid), "the holder lives before the drop");
    let pattern = setup.workspace().join("hold").to_str().unwrap().to_owned();
    let listed = pattern.clone();
    let wait = setup.deadline.start_wait();
    fakes::wait_until(
        "the holder to park",
        setup.deadline,
        move || match fakes::matching(&listed, wait.left() / 2) {
            Ok(pids) => pids.contains(&pid),
            Err(error) => panic!("listing the holder to park: {error}"),
        },
    );
    drop(hold);
    fakes::try_matching_exits(pattern.as_str(), setup.deadline)
        .unwrap_or_else(|error| panic!("the dropped helper reaps its holder: {error}"));
    drop(second);
    let _exited = holder.wait();
}

/// Only the tty job is held: the parent starts one scripted `shell`
/// (with `tty: true`) running `head -n 1 hold` in the workspace, then
/// answers. No delegate spawns, so releasing the hold finishes the job
/// alone. The command stays short on purpose: the absolute hold path
/// would push the status row's stop and outcome under the row's cut.
/// The command returns with the setup: the panel names the job row by
/// it, so the test clicks only the row that names it.
fn job_setup() -> (Setup, Hold, String) {
    let setup = Setup::new();
    // A shell comment with this process id scopes the watchdog's pattern
    // to this test process, not to this hold: a sibling test process
    // whose pid extends this pid still matches by prefix.
    let command = format!("head -n 1 hold #{}", std::process::id());
    let workdir = setup.workspace().to_string_lossy().into_owned();
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [
            {"tool_calls": [{"name": "shell", "arguments": {
                "command": command, "workdir": workdir,
                "tty": true, "run_in_background": true}}]},
            {"text": ["Done."]},
            // A background job's end is the model's next input; the
            // spare covers no further turn.
            {"text": ["Noted."]},
            {"text": ["Calm."]},
        ]}),
    );
    write_shared(&setup, &command);
    let hold = Hold::park(&setup, &command);
    (setup, hold, command)
}

/// The panel row of the parked delegate: the `●` the panel draws for a
/// delegate whose job is running, then its description.
const PARKED_ROW: &str = "● review the parser";

/// The binary started at 160x48 and prompted, so the target item starts.
fn start_run(setup: &Setup) -> (Run, Mark) {
    let mut run = Run::spawn(setup, 160, 48, &[], &TRUECOLOUR);
    run.ready();
    let start_mark = run.write(b"go\r");
    (run, start_mark)
}

/// Every session log under `sessions` as its complete events, in
/// directory order. A missing sessions dir or log is no events yet, not
/// an error; a trailing fragment is a line still being written and is
/// left out.
fn session_events(sessions: &std::path::Path) -> Vec<Vec<serde_json::Value>> {
    let entries = match fs::read_dir(sessions) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("read sessions {}: {error}", sessions.display()),
    };
    let mut logs = Vec::new();
    for entry in entries {
        let entry = entry.unwrap();
        let path = entry.path().join("events.jsonl");
        match fs::read_to_string(&path) {
            Ok(text) => logs.push(support::complete_lines(&text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("read session log {}: {error}", path.display()),
        }
    }
    logs
}

/// Whether the session log holds the parent turn's completion after its
/// "Done." text: the turn is durably done, so the panel rows it drew are
/// final until the test's own click expands them. The finished title
/// never emits while an item is held, so no byte wait can read it; the
/// log's `turn_completed` is the readiness signal instead.
fn turn_completed_after_done(sessions: &std::path::Path) -> bool {
    session_events(sessions).iter().any(|events| {
        let Some(done) = events.iter().position(|event| {
            event["kind"] == "text_completed" && event["payload"]["text"] == "Done."
        }) else {
            return false;
        };
        let Some(turn_id) = events[done]["turn_id"].as_str() else {
            return false;
        };
        events
            .iter()
            .skip(done + 1)
            .any(|event| event["kind"] == "turn_completed" && event["turn_id"] == turn_id)
    })
}

/// Whether the delegate's first request has had its usage copied to the parent.
fn delegate_usage_copied(sessions: &std::path::Path) -> bool {
    session_events(sessions).iter().flatten().any(|event| {
        event["kind"] == "usage_recorded" && !event["payload"]["origin_session_id"].is_null()
    })
}

/// Whether the delegate's own session log shows its turns done: the
/// log (the one holding the "Reviewed." text) holds the wake turn that
/// answers the jobs-pending notice ("Steered.") completed, and every
/// `turn_started` has its `turn_completed`. The delegate's log is absent
/// at the parent's `turn_completed`, and the wake turn starts after
/// "Reviewed." completes, so neither the parent's completion nor the
/// first turn's end proves the delegate has stopped moving the panel row.
fn delegate_turns_done(sessions: &std::path::Path) -> bool {
    session_events(sessions).iter().any(|events| {
        let said = |words: &str| {
            events.iter().find(|event| {
                event["kind"] == "text_completed" && event["payload"]["text"] == words
            })
        };
        if said("Reviewed.").is_none() {
            return false;
        }
        let completed = |turn_id: &serde_json::Value| {
            events
                .iter()
                .any(|event| event["kind"] == "turn_completed" && event["turn_id"] == *turn_id)
        };
        let woke = said("Steered.").is_some_and(|event| completed(&event["turn_id"]));
        let paired = events
            .iter()
            .filter(|event| event["kind"] == "turn_started")
            .all(|event| completed(&event["turn_id"]));
        woke && paired
    })
}

/// Writes `events` as one session's log under `sessions`, one JSON line
/// each, the last one newline-terminated.
fn write_session_log(sessions: &std::path::Path, name: &str, events: &[serde_json::Value]) {
    let dir = sessions.join(name);
    fs::create_dir_all(&dir).unwrap();
    let mut text = events
        .iter()
        .map(|event| event.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    text.push('\n');
    fs::write(dir.join("events.jsonl"), text).unwrap();
}

fn turn(kind: &str, turn_id: &str) -> serde_json::Value {
    json!({"kind": kind, "turn_id": turn_id})
}

fn said(words: &str, turn_id: &str) -> serde_json::Value {
    json!({"kind": "text_completed", "turn_id": turn_id, "payload": {"text": words}})
}

/// The first turn done, then the wake turn: `wake` is how much of it the
/// log holds.
fn delegate_events(wake: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let mut events = vec![
        turn("turn_started", "t1"),
        said("Reviewed.", "t1"),
        turn("turn_completed", "t1"),
    ];
    events.extend_from_slice(wake);
    events
}

fn full_wake() -> Vec<serde_json::Value> {
    vec![
        turn("turn_started", "t2"),
        said("Steered.", "t2"),
        turn("turn_completed", "t2"),
    ]
}

#[test]
fn delegate_turns_done_is_false_without_a_sessions_dir() {
    let root = fakes::TempDir::new("fd");
    assert!(!delegate_turns_done(&root.path().join("absent")));
}

#[test]
fn delegate_turns_done_is_false_before_the_delegate_log_exists() {
    let root = fakes::TempDir::new("fd");
    write_session_log(
        root.path(),
        "parent",
        &[said("Done.", "p1"), turn("turn_completed", "p1")],
    );
    assert!(!delegate_turns_done(root.path()));
}

#[test]
fn delegate_turns_done_is_false_for_a_log_that_never_said_reviewed() {
    let root = fakes::TempDir::new("fd");
    write_session_log(root.path(), "other", &full_wake());
    assert!(!delegate_turns_done(root.path()));
}

#[test]
fn delegate_turns_done_is_false_while_a_turn_is_open() {
    let root = fakes::TempDir::new("fd");
    let open = [turn("turn_started", "t1"), said("Reviewed.", "t1")];
    write_session_log(root.path(), "d", &open);
    assert!(!delegate_turns_done(root.path()));
}

#[test]
fn delegate_turns_done_is_false_while_the_wake_turn_is_open() {
    let root = fakes::TempDir::new("fd");
    let wake = [turn("turn_started", "t2"), said("Steered.", "t2")];
    write_session_log(root.path(), "d", &delegate_events(&wake));
    assert!(!delegate_turns_done(root.path()));
}

#[test]
fn delegate_turns_done_is_false_before_the_wake_turn_starts() {
    let root = fakes::TempDir::new("fd");
    write_session_log(root.path(), "d", &delegate_events(&[]));
    assert!(!delegate_turns_done(root.path()));
}

#[test]
fn delegate_turns_done_is_false_while_a_later_turn_is_open() {
    let root = fakes::TempDir::new("fd");
    let mut wake = full_wake();
    wake.push(turn("turn_started", "t3"));
    write_session_log(root.path(), "d", &delegate_events(&wake));
    assert!(!delegate_turns_done(root.path()));
}

#[test]
fn delegate_turns_done_is_true_when_every_turn_is_paired_and_the_wake_ran() {
    let root = fakes::TempDir::new("fd");
    write_session_log(root.path(), "d", &delegate_events(&full_wake()));
    assert!(delegate_turns_done(root.path()));
}

#[test]
fn delegate_turns_done_ignores_a_trailing_fragment() {
    let root = fakes::TempDir::new("fd");
    // The wake turn's completion is on disk but its newline has not
    // landed, so the line is still being written and does not count.
    let mut events = delegate_events(&full_wake());
    let last = events.pop().unwrap().to_string();
    write_session_log(root.path(), "d", &events);
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(root.path().join("d").join("events.jsonl"))
        .unwrap();
    log.write_all(last.as_bytes()).unwrap();
    assert!(!delegate_turns_done(root.path()));
    log.write_all(b"\n").unwrap();
    assert!(delegate_turns_done(root.path()));
}

/// The job row, wherever the panel lays it out, or none before it draws.
fn job_row_index(rows: &[String], command: &str) -> Option<usize> {
    rows.iter().position(|row| row.contains(command))
}

/// Which read the last grid seen by the item-view-open wait implies, in
/// words: the job row never drew, it drew somewhere other than the row
/// clicked, or it is still on the row clicked. Failure-path words only;
/// it runs only on expiry. The trailing newline is the separator the
/// leading wait leaves to its caller.
fn item_view_open_lead(rows: &[String], command: &str, clicked: u16) -> String {
    match job_row_index(rows, command) {
        None => {
            "the job row is at no y: the job never registered or the panel dropped it\n".to_owned()
        }
        Some(y) if y as u16 != clicked => format!(
            "the job row is at y={y}, not at the y={clicked} that was clicked: the panel reflowed under the click\n"
        ),
        Some(y) => format!(
            "the job row is still at y={y}, the y that was clicked: the click did not open the view\n"
        ),
    }
}

/// The first row containing `needle`, or a panic naming it.
fn row_with(grid: &Grid, needle: &str) -> u16 {
    grid.rows
        .iter()
        .position(|row| row.contains(needle))
        .map(|y| y as u16)
        .unwrap_or_else(|| panic!("{needle:?} in\n{}", grid.contents))
}

/// The column where `needle` starts on `y`, matching the cells one by
/// one, so a wide cell before it changes nothing, or a panic naming it.
fn col_at(grid: &Grid, y: u16, needle: &str) -> u16 {
    let want: Vec<char> = needle.chars().collect();
    if want.is_empty() {
        panic!("{needle:?} on row {y}");
    }
    let (width, _) = grid.size();
    (0..width)
        .find(|x| {
            want.iter().enumerate().all(|(dx, ch)| {
                let xi = x + dx as u16;
                xi < width && grid.cell(xi, y).symbol == ch.to_string()
            })
        })
        .unwrap_or_else(|| panic!("{needle:?} on row {y}"))
}

/// Every cell of `needle` on `y` is bold, or a panic naming it.
fn assert_bold(grid: &Grid, y: u16, needle: &str) {
    let x = col_at(grid, y, needle);
    for (dx, ch) in needle.chars().enumerate() {
        let cell = grid.cell(x + dx as u16, y);
        assert_eq!(cell.symbol, ch.to_string(), "cell {}", x + dx as u16);
        assert!(cell.bold, "bold {} on row {y}", x + dx as u16);
    }
}

/// Every non-blank cell of `needle` on `y` is dim, or a panic naming it.
fn assert_dim(grid: &Grid, y: u16, needle: &str) {
    let x = col_at(grid, y, needle);
    for (dx, ch) in needle.chars().enumerate() {
        let cell = grid.cell(x + dx as u16, y);
        assert_eq!(cell.symbol, ch.to_string(), "cell {}", x + dx as u16);
        if ch != ' ' {
            assert!(cell.dim, "dim {} on row {y}", x + dx as u16);
        }
    }
}

/// Opens the panel row holding `needle`: clicks its text, then waits
/// for the item view's top row. The caller waits for the delegate's
/// own turns to finish (`delegate_turns_done`) first, so the row's
/// position is final: the parent's `turn_completed` alone is not
/// enough, since the delegate's jobs-pending wake can still move the
/// row after it. With the wake done the one held item parks on the
/// test-held FIFO, so later folds only tick in place.
fn open_row(run: &mut Run, from: Mark, needle: &str, top: &str) -> (Grid, Mark) {
    run.wait_screen(from, "the panel lists the row", |grid| {
        grid.contents.contains(needle)
    });
    let click_mark = run.click_where("the panel row", |grid| {
        let y = row_with(grid, needle);
        Some((col_at(grid, y, needle), y))
    });
    let grid = run.wait_screen(click_mark, "the item view opens", |grid| {
        grid.contents.contains(top)
    });
    (grid, click_mark)
}

/// Every cell spelling `needle` on `y` sits on `tint`, or a panic: the
/// slab shows past short text but the needle pins its ground, clear of
/// the rail and panel text sharing the row.
fn assert_span_tint(grid: &Grid, y: u16, needle: &str, tint: Colour) {
    let x = col_at(grid, y, needle);
    for (dx, ch) in needle.chars().enumerate() {
        let cell = grid.cell(x + dx as u16, y);
        assert_eq!(cell.symbol, ch.to_string(), "cell {}", x + dx as u16);
        assert_eq!(cell.bg, tint, "tint {} on row {y}", x + dx as u16);
    }
}

#[test]
fn the_delegate_view_matches_the_doc() {
    let (setup, hold) = delegate_setup();
    let (mut run, start_mark) = start_run(&setup);
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    fakes::wait_until("the parent turn's completion", setup.deadline, {
        let sessions = sessions.clone();
        move || turn_completed_after_done(&sessions)
    });
    // The parent's turn completing does not park the delegate: its log
    // does not exist yet, and after "Reviewed." the jobs-pending notice
    // starts a wake turn that can still move the panel row. The row is
    // final once the delegate's own turns are done. The finished title
    // never emits while an item is held, so the session log, not
    // `turn_finished`, is the readiness signal here.
    fakes::wait_until("the delegate's turns to complete", setup.deadline, {
        let sessions = sessions.clone();
        move || delegate_turns_done(&sessions)
    });
    run.wait_screen(start_mark, "the delegate parks", |grid| {
        grid.contents.contains(PARKED_ROW)
            && grid.contents.contains("Done.")
            && grid.contents.contains("completed")
    });
    let top = "Delegate  ◆ review the parser";
    let (grid, _item_mark) = open_row(&mut run, start_mark, PARKED_ROW, top);
    // The top row names the view; the breadcrumb is bold.
    let y_top = row_with(&grid, top);
    assert_bold(&grid, y_top, "Delegate");
    assert_dim(&grid, y_top, "◆ review the parser");
    let crumb = row_with(&grid, "› ◆ review the parser");
    assert_bold(&grid, crumb, "› ◆ review the parser");
    // The status card sits on the `surface` tint: the harness, the
    // model, the calls with the elapsed time and the session, then the
    // stop target with that same session. The card rows sit below the
    // header's own top row, so they anchor to it: the panel's session
    // list names the same harness and model on its own rows.
    let card = y_top + 2;
    // settled: the grid came from the completed item-view screen wait.
    let card_row = &grid.rows[card as usize];
    assert!(
        card_row.contains("harness fiber"),
        "the card's first row:\n{card_row}"
    );
    let model = card_row
        .split(" · model ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .filter(|model| !model.is_empty())
        // settled: the grid came from the completed item-view screen wait.
        .unwrap_or_else(|| panic!("the model in\n{}", grid.contents))
        .to_owned();
    let model_segment = format!(" · model {model}");
    assert_dim(&grid, card, &model_segment);
    assert_span_tint(&grid, card, "harness fiber", SURFACE);
    assert_span_tint(&grid, card, &model_segment, SURFACE);
    // No held status names no level: past the model, the `surface` slab
    // is blank until the panel's own ground.
    let seg_at = col_at(&grid, card, &model_segment);
    let seg_end = seg_at + model_segment.chars().count() as u16;
    let (width, _) = grid.size();
    let mut x = seg_end;
    // settled: the grid came from the completed item-view screen wait.
    while x < width && grid.cell(x, card).bg == SURFACE {
        // settled: the grid came from the completed item-view screen wait.
        assert_eq!(grid.cell(x, card).symbol, " ", "blank past the model {x}");
        x += 1;
    }
    let calls = y_top + 3;
    // settled: the grid came from the completed item-view screen wait.
    let calls_row = &grid.rows[calls as usize];
    assert!(
        calls_row.contains("calls · elapsed"),
        "the card's second row:\n{calls_row}"
    );
    let elapsed = calls_row
        .split("elapsed ")
        .nth(1)
        .and_then(|rest| rest.split(" · session ").next())
        .filter(|elapsed| elapsed.contains('s'))
        // settled: the grid came from the completed item-view screen wait.
        .unwrap_or_else(|| panic!("the elapsed value in\n{}", grid.contents))
        .to_owned();
    assert!(
        calls_row.contains(&format!("elapsed {elapsed} · session ")),
        "the elapsed value draws:\n{calls_row}"
    );
    let session = calls_row
        .split("session ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .filter(|id| id.starts_with("s_"))
        // settled: the grid came from the completed item-view screen wait.
        .unwrap_or_else(|| panic!("the session id in\n{}", grid.contents))
        .to_owned();
    assert_dim(&grid, calls, "calls · elapsed");
    assert_dim(&grid, calls, &session);
    assert_span_tint(&grid, calls, "calls · elapsed", SURFACE);
    assert_span_tint(&grid, calls, &session, SURFACE);
    let stop = format!("■ stop {session}");
    let y_stop = y_top + 4;
    assert!(
        // settled: the grid came from the completed item-view screen wait.
        grid.rows[y_stop as usize].contains(&stop),
        "the stop row:\n{}",
        // settled: the grid came from the completed item-view screen wait.
        grid.rows[y_stop as usize]
    );
    assert_span_tint(&grid, y_stop, &stop, SURFACE);
    let stop_at = col_at(&grid, y_stop, &stop);
    for (dx, ch) in stop.chars().enumerate() {
        // settled: the grid came from the completed item-view screen wait.
        let cell = grid.cell(stop_at + dx as u16, y_stop);
        assert_eq!(cell.symbol, ch.to_string(), "cell {}", stop_at + dx as u16);
        assert_eq!(cell.fg, ERROR, "error stop {}", stop_at + dx as u16);
    }
    // The slab runs past the stop label.
    let stop_len = stop.chars().count() as u16;
    for x in stop_at + stop_len..stop_at + stop_len + 5 {
        assert_eq!(grid.cell(x, y_stop).bg, SURFACE, "slab past the stop {x}");
    }
    // The input hint names the delegate, dim, with the caret clear of it.
    let hint = "steering goes to ◆ review the parser";
    let y_hint = row_with(&grid, hint);
    assert_dim(&grid, y_hint, hint);
    let caret = (0..160)
        .find(|x| {
            let cell = grid.cell(*x, y_hint);
            cell.symbol == " " && cell.inverse
        })
        .unwrap_or_else(|| panic!("the caret in\n{}", grid.contents));
    assert!(
        caret < col_at(&grid, y_hint, hint),
        "the hint never covers the caret"
    );
    // Typing steers: the draft sends and the box clears back to the hint.
    let steer_mark = run.write(b"go on");
    run.wait_screen(steer_mark, "the draft shows the steer", |grid| {
        grid.contents.contains("go on")
    });
    let send_mark = run.write(b"\r");
    run.wait_screen(send_mark, "the steer sends and the draft clears", |grid| {
        !grid.contents.contains("go on")
            && grid
                .contents
                .contains("steering goes to ◆ review the parser")
    });
    let cleanup = setup.deadline.cleanup_phase();
    finish_and_quit(
        run,
        hold,
        cleanup,
        start_mark,
        "steering goes to ◆ review the parser",
    );
}

#[test]
fn the_item_views_esc_close_target_closes_them() {
    let (setup, _hold) = footer_close_setup();
    let (mut run, start_mark) = start_run(&setup);
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    fakes::wait_until("the parent turn's completion", setup.deadline, {
        let sessions = sessions.clone();
        move || turn_completed_after_done(&sessions)
    });
    fakes::wait_until("the delegate usage copied", setup.deadline, move || {
        delegate_usage_copied(&sessions)
    });
    run.wait_screen(start_mark, "the parent reply and held delegate", |grid| {
        grid.contents.contains("Done.") && grid.contents.contains("review the parser")
    });

    let top = "Delegate  ◆ review the parser";
    let (_opened, item_mark) = open_row(&mut run, start_mark, "review the parser", top);
    // The running delegate's working line reserves a row below the item
    // view. Wait for it before reading the footer, because its first paint
    // reflows the footer by one row.
    let grid = run.wait_screen(
        item_mark,
        "the item's settled footer and working line",
        |grid| {
            grid.rows[0].contains(top)
                && grid.contents.contains("or click to interrupt")
                && grid.rows.iter().any(|row| row.contains("Esc close"))
        },
    );
    // settled: the wait above checked this item's final title, footer and working line.
    assert!(!grid.rows[0].contains("Esc returns"));
    let footer = row_with(&grid, "Esc close");
    assert_bold(&grid, footer, "Esc");
    assert_dim(&grid, footer, " close");
    let close_mark = run.click_where("the item's Esc close footer", |grid| {
        // settled: click_where resolves this target in the frame it will act on.
        let y = grid.rows.iter().position(|row| row.contains("Esc close"))?;
        let y = u16::try_from(y).ok()?;
        Some((col_at(grid, y, "Esc close").saturating_add(4), y))
    });
    let closed = run.wait_screen(
        close_mark,
        "the parent conversation after footer close",
        |grid| grid.contents.contains("Done.") && !grid.contents.contains(top),
    );
    assert!(
        // settled: the close wait above checked the final parent conversation.
        !closed.contents.contains("no step for request"),
        "the two-request delegate script was exhausted:\n{}",
        // settled: this is the same final frame returned by the close wait.
        closed.contents
    );

    run.write(b"\x03\x03\r");
    let exited = run.wait();
    assert_eq!(exited.status.code(), Some(0));
}

#[test]
fn job_row_predicate_rejects_the_pre_expansion_grid() {
    let command = "head -n 1 hold";
    let pre_expansion = vec![
        "Jobs                1 running ▸".to_owned(),
        "▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄".to_owned(),
    ];
    let old_predicate_accepted = pre_expansion
        .iter()
        .position(|row| row.contains("Jobs"))
        .and_then(|title| pre_expansion.get(title + 1))
        .is_some_and(|row| !row.trim().is_empty());

    assert!(
        old_predicate_accepted,
        "the old predicate accepts this grid"
    );
    assert_eq!(job_row_index(&pre_expansion, command), None);
}

#[test]
fn item_view_open_lead_names_the_read_the_last_grid_implies() {
    let command = "head -n 1 hold #7";
    let clicked = 20u16;
    let rows_with_job_at = |y: usize| -> Vec<String> {
        (0..24)
            .map(|i| {
                if i == y {
                    format!("job j_1 · {command}")
                } else {
                    format!("filler row {i}")
                }
            })
            .collect()
    };
    let missing = vec!["Jobs  1 running".to_owned(), "Done.".to_owned()];
    let below = rows_with_job_at(clicked as usize - 1);
    let at = rows_with_job_at(clicked as usize);
    let above = rows_with_job_at(clicked as usize + 1);

    let no_row = item_view_open_lead(&missing, command, clicked);
    let reflowed_below = item_view_open_lead(&below, command, clicked);
    let still_there = item_view_open_lead(&at, command, clicked);
    let reflowed_above = item_view_open_lead(&above, command, clicked);

    assert_eq!(
        no_row,
        "the job row is at no y: the job never registered or the panel dropped it\n"
    );
    assert_eq!(
        reflowed_below,
        format!(
            "the job row is at y={}, not at the y={clicked} that was clicked: the panel reflowed under the click\n",
            clicked - 1
        )
    );
    assert_eq!(
        still_there,
        format!(
            "the job row is still at y={clicked}, the y that was clicked: the click did not open the view\n"
        )
    );
    assert_eq!(
        reflowed_above,
        format!(
            "the job row is at y={}, not at the y={clicked} that was clicked: the panel reflowed under the click\n",
            clicked + 1
        )
    );
}

#[test]
fn fifo_release_written_before_reader_opens_is_read() {
    let setup = Setup::new();
    let fifo = setup.workspace().join("hold");
    fakes::fifo(&fifo);
    let mut release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();

    // Write the release before the reader opens the FIFO, and keep the
    // O_RDWR end alive until it reads the line.
    release.write_all(b"\n").unwrap();
    let child = Command::new("head")
        .arg("-n")
        .arg("1")
        .arg(&fifo)
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let output = fakes::wait_output(child, "the FIFO reader to exit");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"\n");
}

#[test]
fn the_job_pty_view_matches_the_doc() {
    let (setup, hold, command) = job_setup();
    let (mut run, start_mark) = start_run(&setup);
    // The Jobs card starts closed; its title toggles the list. The
    // completed turn is the session-event signal that makes the held
    // command stable. The later grid predicate identifies that command's
    // row, rather than accepting any non-blank row below the title. The
    // finished title never emits while an item is held, so the turn's
    // completion — not `turn_finished` — is the readiness signal here.
    // No session event lands between the two clicks; only the first
    // click's own expansion changes the screen.
    // A frame with "READY", no Jobs card and a collapsed "Ran 1 command"
    // means either the shell call opened no job or the job ended before
    // step 2; the event path cannot lose a job that opened. The
    // session-log tail shows which: `job_started` shows the job opened;
    // `job_completed` carries `process.exit_code`, `process.signal` and
    // `error.code` in the raw lines.
    let sessions_dir = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    fakes::wait_until("the parent turn's completion", setup.deadline, {
        let sessions = sessions_dir.clone();
        move || turn_completed_after_done(&sessions)
    });
    run.wait_screen_reporting(
        start_mark,
        "the tty job starts",
        |grid| {
            grid.contents.contains("Jobs")
                && grid.contents.contains("Done.")
                && grid.contents.contains("completed")
        },
        || support::session_logs_tail(&sessions_dir),
    );
    let title_mark = run.click_where("the Jobs title", |grid| {
        let title = row_with(grid, "Jobs");
        Some((col_at(grid, title, "Jobs"), title))
    });
    run.wait_screen(title_mark, "the job row draws", |grid| {
        job_row_index(&grid.rows, &command).is_some()
    });
    let clicked = std::cell::Cell::new(0u16);
    let job_click_mark = run.click_where("the job row", |grid| {
        let job = job_row_index(&grid.rows, &command)? as u16;
        let (width, _) = grid.size();
        let job_x = (0..width)
            .find(|x| grid.cell(*x, job).symbol != " ")
            .unwrap_or_else(|| panic!("the job row in\n{}", grid.contents));
        clicked.set(job);
        Some((job_x, job))
    });
    // The lead reads the last grid the wait saw and names which read it
    // implies; it runs only on expiry.
    let last: std::cell::RefCell<Option<Vec<String>>> = std::cell::RefCell::new(None);
    let grid = run.wait_screen_leading(
        job_click_mark,
        "the item view opens",
        |grid| {
            *last.borrow_mut() = Some(grid.rows.clone());
            grid.contents.contains(&command) && grid.contents.contains("type into the job")
        },
        || {
            item_view_open_lead(
                last.borrow().as_deref().unwrap_or(&[]),
                &command,
                clicked.get(),
            )
        },
    );
    // The flat card keeps the id on its first row and the running metadata
    // on its second. The command remains in the breadcrumb only.
    let job_row = row_with(&grid, "job ");
    let id = grid.rows[job_row as usize]
        .split("job ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .filter(|id| id.starts_with("j_"))
        .unwrap_or_else(|| panic!("the job id in\n{}", grid.contents))
        .to_owned();
    assert!(grid.rows[0].contains("Job  /jobs"), "{}", grid.rows[0]);
    assert!(grid.rows[1].contains(&command), "{}", grid.rows[1]);
    assert!(!grid.rows[0].contains(&command), "{}", grid.rows[0]);
    assert!(
        grid.rows[job_row as usize].contains(&format!("job {id}")),
        "{}",
        grid.rows[job_row as usize]
    );
    assert!(
        !grid.rows[job_row as usize].contains(&command),
        "the card does not repeat the command:\n{}",
        grid.rows[job_row as usize]
    );
    assert_span_tint(&grid, job_row, &format!("job {id}"), SURFACE);

    let status = job_row.saturating_add(1);
    let row = &grid.rows[status as usize];
    let running = row
        .split("running ")
        .nth(1)
        .and_then(|rest| rest.split(" · ").next())
        .filter(|elapsed| elapsed.contains('s'))
        .unwrap_or_else(|| panic!("the running time in\n{row}"))
        .to_owned();
    assert!(row.contains(&format!("running {running}")), "{row}");
    assert!(!row.contains(&id), "the status row omits the id:\n{row}");
    assert!(
        !row.contains(&command),
        "the status row omits the command:\n{row}"
    );
    assert_dim(&grid, status, &format!("running {running}"));
    assert_span_tint(&grid, status, &format!("running {running}"), SURFACE);

    let stop = "■ stop";
    let y_stop = row_with(&grid, stop);
    let stop_row = &grid.rows[y_stop as usize];
    assert!(
        !stop_row.contains(&id),
        "the stop omits the id:\n{stop_row}"
    );
    assert_span_tint(&grid, y_stop, stop, SURFACE);
    let stop_at = col_at(&grid, y_stop, stop);
    for (dx, ch) in stop.chars().enumerate() {
        let cell = grid.cell(stop_at + dx as u16, y_stop);
        assert_eq!(cell.symbol, ch.to_string(), "cell {}", stop_at + dx as u16);
        assert_eq!(cell.fg, ERROR, "error stop {}", stop_at + dx as u16);
    }
    for x in stop_at.saturating_sub(3)..stop_at {
        assert!(grid.cell(x, y_stop).dim, "dim separator {x}");
    }
    // The live-screen line is dim; a blank row separates it from the
    // screen's 80-column `turn` slab.
    let live = row_with(&grid, "live screen · 80 columns × 24 rows from attach");
    assert_dim(
        &grid,
        live,
        "live screen · 80 columns × 24 rows from attach",
    );
    let slab = col_at(&grid, job_row, &format!("job {id}"));
    let (width, _) = grid.size();
    assert!(slab + 80 < width, "the 80-column slab fits");
    for x in slab..slab + 80 {
        assert_eq!(
            grid.cell(x, live + 1).symbol,
            " ",
            "blank row before the slab at {x}"
        );
        assert_ne!(grid.cell(x, live + 1).bg, TURN, "blank gap at {x}");
    }
    for y in live + 2..live + 12 {
        for x in slab..slab + 80 {
            assert_eq!(grid.cell(x, y).bg, TURN, "screen tint {x},{y}");
        }
        assert_ne!(grid.cell(slab + 80, y).bg, TURN, "the slab ends at 80");
    }
    // The input hint names job input, dim, with the caret clear of it.
    // The tty job is never typed into: typing would complete `head`
    // and end the fixture.
    let hint = "type into the job";
    let y_hint = row_with(&grid, hint);
    assert_dim(&grid, y_hint, hint);
    let caret = (0..160)
        .find(|x| {
            let cell = grid.cell(*x, y_hint);
            cell.symbol == " " && cell.inverse
        })
        .unwrap_or_else(|| panic!("the caret in\n{}", grid.contents));
    assert!(
        caret < col_at(&grid, y_hint, hint),
        "the hint never covers the caret"
    );
    let cleanup = setup.deadline.cleanup_phase();
    finish_and_quit(run, hold, cleanup, start_mark, "type into the job");
}

/// Writes the release line so `head` reads it and exits and the one
/// held item finishes, closes the view, quits, and asserts the exit:
/// every wait is a screen predicate. The release is a written line,
/// never a dropped writer: the test's open end keeps the pipe alive
/// until the held `head` reads the line, while dropping the last writer
/// before `head` opens the FIFO strands it there forever
/// (`docs/testing.md`, "Waits and timeouts"). The holder already exited
/// on this path, so the helper stands its watchdog down instead of
/// dropping into its kill; a panic before the stand-down still drops
/// into the kill.
/// (`docs/testing.md`, "Running tests").
fn finish_and_quit(
    mut run: Run,
    mut hold: Hold,
    deadline: Deadline,
    from: Mark,
    closed_needle: &str,
) {
    hold.release().write_all(b"\n").unwrap();
    run.wait_screen(from, "the finish folds", |grid| {
        !grid.contents.contains("■ stop")
            && (grid.contents.contains("completed") || grid.contents.contains("failed"))
    });
    // Esc is kitty `CSI 27u`: a lone `0x1b` would hold as an unfinished
    // sequence and never close the view.
    let close_mark = run.write(b"\x1b[27u");
    run.wait_screen(close_mark, "the view closes", |grid| {
        !grid.contents.contains(closed_needle)
    });
    run.write(b"\x03\x03\r");
    let exited = run.wait();
    assert_eq!(exited.status.code(), Some(0));
    hold.stand_down(deadline);
}
