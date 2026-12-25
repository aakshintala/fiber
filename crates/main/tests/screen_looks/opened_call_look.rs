//! Binary-level test of opened tool calls (`docs/tui.md`, "Tool groups
//! and the ledger"): the real binary on a 160x48 pty in truecolour, with
//! a scripted provider. Each scenario opens the ledger, clicks a call's
//! row, and asserts the text and style of the opened rows.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    reason = "test helpers; a failure is the test's"
)]

use crate::row_text::row_text;
use crate::support;

use std::fs;

use serde_json::json;
use support::pty::{Colour, Grid, Mark, Run};
use support::{Setup, TRUECOLOUR, write_json};

/// The dark theme's added, removed and match colours in truecolour
/// (`crates/tui/src/theme.rs`).
const ADDED: Colour = Colour::Rgb(115, 201, 145);
const REMOVED: Colour = Colour::Rgb(255, 93, 115);
const MATCH: Colour = Colour::Rgb(90, 74, 26);
/// A turn card's background in truecolour.
const TURN: Colour = Colour::Rgb(16, 16, 23);

/// The scripted turn: `steps`, then done.
fn script(setup: &Setup, steps: serde_json::Value) {
    write_json(&setup.workspace().join("s.json"), &json!({"steps": steps}));
}

/// The scripted provider as the model, the rail hidden.
fn config(setup: &Setup) {
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json", "hub": {"idle_exit_ms": 1000},
            "tui": {"rail": {"shown": false}}}),
    );
}

/// A standing rule allowing every shell command, so no approval panel
/// stops the turn. An approval for any other tool is answered on screen.
fn allow_shell(setup: &Setup) {
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": ""})
        ),
    )
    .unwrap();
}

/// The binary started and prompted, returning the run and the Mark the
/// turn's end is waited on.
fn started(setup: &Setup) -> (Run, Mark) {
    let mut run = Run::spawn(setup, 160, 48, &[], &TRUECOLOUR);
    run.ready();
    let from = run.write(b"go\r");
    (run, from)
}

/// A completed frame's end: synchronized output's close marker.
const FRAME_END: &[u8] = b"\x1b[?2026l";

/// Waits until a frame has ended at or after `from`, then until `done`.
/// The close marker is the signal the frame exists
/// (`docs/testing/screens.md`, "Screens"). `done` is false of the grid
/// from before the input, so that grid is not the match.
fn frame_after(
    run: &mut Run,
    from: Mark,
    what: &str,
    done: impl FnMut(&Grid) -> bool,
) -> (Grid, Mark) {
    let _frame_mark = run.wait_bytes(from, FRAME_END, what);
    (run.wait_screen(from, what, done), from)
}

/// Answers any approval, then waits for the reply `done`. Enter is read
/// on the frame after the key, not on the approval frame that asked for it.
fn finish(run: &mut Run, mut from: Mark, done: &str) {
    loop {
        let grid = run.wait_screen(from, "approval or done", |grid| {
            grid.contents.contains("Allow once") || grid.contents.contains(done)
        });
        if grid.contents.contains(done) {
            return;
        }
        from = run.write(b"\r");
        let _frame_mark = run.wait_bytes(from, FRAME_END, "the frame after the approval");
    }
}

/// The first row containing `needle`.
fn find_row(rows: &[String], needle: &str) -> Option<u16> {
    rows.iter()
        .position(|row| row.contains(needle))
        .map(|y| y as u16)
}

/// The turn card's edges on row `y`: the maximal run of card background
/// around the inner column, with blank padding cells at both ends. The
/// edges are derived from the grid, never hard-coded.
fn card_edges(grid: &Grid, y: u16, inner: u16) -> (u16, u16) {
    let mut left = inner;
    while left > 0 && grid.cell(left - 1, y).bg == TURN {
        left -= 1;
    }
    let mut right = inner;
    while grid.cell(right + 1, y).bg == TURN {
        right += 1;
    }
    assert_eq!(grid.cell(left, y).symbol.as_str(), " ");
    assert_eq!(grid.cell(right, y).symbol.as_str(), " ");
    (left, right)
}

/// The row's text between the card's padding cells, without the trailing
/// blanks.
fn content(grid: &Grid, y: u16, left: u16, right: u16) -> String {
    (left + 1..right)
        .map(|x| grid.cell(x, y).symbol.clone())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// Whether the cell is blank.
fn is_blank(grid: &Grid, x: u16, y: u16) -> bool {
    grid.cell(x, y).symbol.as_str() == " "
}

/// Every non-blank cell from `start` to `end` on row `y` is dim.
fn assert_dim(grid: &Grid, y: u16, start: u16, end: u16, what: &str) {
    for x in start..end {
        if !is_blank(grid, x, y) {
            assert!(grid.cell(x, y).dim, "{what} cell {x}");
        }
    }
}

/// A click at cell (`x`, `y`).
fn click(run: &mut Run, x: u16, y: u16) -> Mark {
    run.write(format!("\x1b[<0;{};{}M\x1b[<0;{};{}m", x + 1, y + 1, x + 1, y + 1).as_bytes())
}

/// The ledger row whose kind cell reads `kind` followed by `target`.
fn ledger_row(grid: &Grid, gutter: u16, kind: &str, target: &str) -> u16 {
    let padded = format!("{kind:<9}");
    (0..48)
        .find(|y| {
            let row = row_text(grid, *y);
            let chars: Vec<char> = row.chars().collect();
            chars.get(gutter as usize + 8..gutter as usize + 17)
                == Some(&padded.chars().collect::<Vec<char>>()[..])
                && chars
                    .get(gutter as usize + 17..)
                    .map(|tail| tail.iter().collect::<String>().starts_with(target))
                    .unwrap_or(false)
        })
        .unwrap_or_else(|| panic!("the {kind} {target} row"))
}

/// Every scripted step thinks "**Doing**", so its thought row marks
/// the open ledger.
const REASONING: &str = "**Doing**";

/// Whether the open ledger's thought row is on `grid`.
fn ledger_open(grid: &Grid) -> bool {
    grid.rows.iter().any(|row| row.contains("+ Thought: Doing"))
}

/// Whether the group's summary is drawn closed: the row names the thought
/// and carries the closed toggle. The two have to share a row, so a
/// working-line toggle does not count.
fn ledger_closed(grid: &Grid) -> bool {
    grid.rows
        .iter()
        .any(|row| row.contains("thought once") && row.contains('▸'))
}

/// Whether `bytes` draw the open ledger's thought row.
fn thought_drawn(bytes: &[u8]) -> bool {
    bytes
        .windows(b"+ Thought: Doing".len())
        .any(|window| window == b"+ Thought: Doing")
}

/// Opens the ledger and returns the grid with its gutter, derived from
/// the group row. The turn's close is on screen first. Ctrl+O sent while
/// the turn's last frame is still in flight does not draw the thought
/// row; the bytes after that key say whether it did. When they did not,
/// the next Ctrl+O opens the ledger and the thought row is read from the
/// frame after that key. A ledger the settled turn already shows stays
/// open: another Ctrl+O would close it.
fn open_ledger(run: &mut Run, from: Mark) -> (Grid, u16) {
    let grid = run.wait_screen(from, "the settled turn", |grid| {
        grid.contents.contains("completed") && (ledger_open(grid) || ledger_closed(grid))
    });
    let (grid, _mark) = if ledger_open(&grid) {
        (grid, from)
    } else {
        let write_mark = run.write(b"\x0f");
        let _frame_mark = run.wait_bytes(write_mark, FRAME_END, "the frame after Ctrl+O");
        let output = run.output();
        if thought_drawn(&output[write_mark.byte()..]) {
            (
                run.wait_screen(write_mark, "the open ledger", ledger_open),
                write_mark,
            )
        } else {
            let write_mark = run.write(b"\x0f");
            frame_after(run, write_mark, "the open ledger", ledger_open)
        }
    };
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, _right) = card_edges(&grid, y, 2);
    (grid, left + 1)
}

/// Clicks the ledger row (`kind`, `target`) and waits for `marker` on a
/// frame drawn after the click.
fn open_call(
    run: &mut Run,
    from: Mark,
    gutter: u16,
    kind: &str,
    target: &str,
    marker: &str,
) -> (Grid, Mark) {
    run.wait_screen(from, "the open ledger", ledger_open);
    let click_mark = run.click_where("the ledger row", |grid| {
        ledger_open(grid).then(|| (gutter + 10, ledger_row(grid, gutter, kind, target)))
    });
    frame_after(run, click_mark, "the opened call", |grid| {
        grid.rows.iter().any(|row| row.contains(marker))
    })
}

/// The first row below `after` containing `needle`.
fn find_row_below(rows: &[String], after: u16, needle: &str) -> Option<u16> {
    rows.iter()
        .enumerate()
        .skip(after as usize + 1)
        .find(|(_, row)| row.contains(needle))
        .map(|(y, _)| y as u16)
}

/// The first row below `after` that draws exactly the indented `path`
/// with every path cell bold: a grouped path row. A substring search
/// would also match the command line naming both files, so the
/// grouping assertion reads only these rows.
fn find_path_row_below(grid: &Grid, left: u16, right: u16, after: u16, path: &str) -> Option<u16> {
    let want = format!("        {path}");
    (after + 1..48).find(|y| {
        let row = content(grid, *y, left, right);
        if row != want {
            return false;
        }
        let Some(at) = row.find(path) else {
            return false;
        };
        path.chars().enumerate().all(|(i, _)| {
            let x = left + 1 + at as u16 + i as u16;
            grid.cell(x, *y).bold
        })
    })
}

#[test]
fn an_opened_edit_shows_a_numbered_diff_with_paired_words() {
    let setup = Setup::new();
    fs::write(setup.workspace().join("a.txt"), "call foo(a);\n").unwrap();
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "edit", "arguments": {"path": "a.txt", "edits": [
                    {"old_text": "call foo(a);\n", "new_text": "call bar(a);\n"},
                ]}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    let (_opened, call_mark) = open_call(&mut run, from, gutter, "edit", "a.txt", "@@ -1 +1 @@");
    // The opened diff under the edit's row.
    let grid = run.wait_screen(call_mark, "the opened diff", |grid| {
        grid.rows.iter().any(|row| row.contains("+call bar(a);"))
    });
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, right) = card_edges(&grid, y, 2);
    let gutter = left + 1;
    let at = |row: &str| -> u16 { find_row(&grid.rows, row).unwrap_or_else(|| panic!("{row}")) };
    // The hunk row is dim.
    let hunk = at("@@ -1 +1 @@");
    assert_dim(&grid, hunk, gutter + 8, right - 1, "the hunk row");
    // The removed line numbers the old file in removed, the added line
    // the new file in added, both gutters dim.
    for (needle, colour, word) in [
        ("-call foo(a);", REMOVED, "foo(a);"),
        ("+call bar(a);", ADDED, "bar(a);"),
    ] {
        let y = at(needle);
        let row = content(&grid, y, left, right);
        assert!(row.starts_with("        1 "), "{row:?} gutter and indent");
        assert_dim(&grid, y, gutter + 8, gutter + 10, "the gutter");
        // Exactly the differing word draws reversed.
        let inverse: String = (gutter + 8..right - 1)
            .filter(|x| grid.cell(*x, y).inverse)
            .map(|x| grid.cell(x, y).symbol.clone())
            .collect();
        assert_eq!(inverse, word, "{needle}");
        for x in gutter + 10..right - 1 {
            let cell = grid.cell(x, y);
            if is_blank(&grid, x, y) {
                continue;
            }
            assert_eq!(cell.fg, colour, "body ({x}, {y})");
        }
    }
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn an_opened_read_at_an_offset_numbers_from_the_offset() {
    let setup = Setup::new();
    let lines = (1..=10).map(|n| format!("N{n:04}\n")).collect::<String>();
    fs::write(setup.workspace().join("notes.txt"), &lines).unwrap();
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "read", "arguments": {"path": "notes.txt", "offset": 4}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    let (grid, _call_mark) = open_call(&mut run, from, gutter, "read", "notes.txt", "N0004");
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, right) = card_edges(&grid, y, 2);
    let gutter = left + 1;
    let row = find_row(&grid.rows, "N0004").expect("the first line read");
    let text = content(&grid, row, left, right);
    assert_eq!(text, "         4 N0004", "{text:?}");
    assert_dim(&grid, row, gutter + 8, gutter + 10, "the gutter");
    let row = find_row(&grid.rows, "N0007").expect("a later line");
    assert_eq!(content(&grid, row, left, right), "         7 N0007");
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn an_opened_write_shows_its_content_numbered_from_one() {
    let setup = Setup::new();
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "write", "arguments": {"path": "out.txt", "content": "w1\nw2\n"}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    let (grid, _call_mark) = open_call(&mut run, from, gutter, "write", "out.txt", "w1");
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, right) = card_edges(&grid, y, 2);
    let row = find_row(&grid.rows, "w1").expect("the written text");
    assert_eq!(content(&grid, row, left, right), "        1 w1");
    let row = find_row(&grid.rows, "w2").expect("the written text");
    assert_eq!(content(&grid, row, left, right), "        2 w2");
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn an_opened_shell_grep_shows_matches_grouped_by_path() {
    let setup = Setup::new();
    fs::write(setup.workspace().join("m1.txt"), "a\nneedle one\nb\n").unwrap();
    fs::write(setup.workspace().join("m2.txt"), "c\nneedle two\nd\n").unwrap();
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "shell", "arguments": {"command": "grep -n -C 1 needle m1.txt m2.txt"}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    allow_shell(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    let (grid, _call_mark) = open_call(&mut run, from, gutter, "search", "grep", "needle one");
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, right) = card_edges(&grid, y, 2);
    // The grouped path rows draw the path bold: holding the frame with
    // both bold rows never reads the command line naming both files.
    let grid = run.wait_screen(from, "the grouped paths", |grid| {
        ["m1.txt", "m2.txt"]
            .iter()
            .all(|path| find_path_row_below(grid, left, right, 0, path).is_some())
    });
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, right) = card_edges(&grid, y, 2);
    // One bold path row per file; docs/tui.md promises grouping under
    // each path, not an order between paths.
    let call = ledger_row(&grid, left + 1, "search", "grep");
    let below: Vec<String> = grid.rows.iter().skip(call as usize + 1).cloned().collect();
    for path in ["m1.txt", "m2.txt"] {
        find_path_row_below(&grid, left, right, call, path)
            .unwrap_or_else(|| panic!("the {path} path in {below:?}"));
    }
    // The matched text draws on the match tint; the context line does not.
    let hit = find_row(&grid.rows, "needle one").expect("the match");
    let row = row_text(&grid, hit);
    let at = row.find("needle").expect("the match");
    for (i, _) in "needle".chars().enumerate() {
        assert_eq!(grid.cell(at as u16 + i as u16, hit).bg, MATCH, "match cell");
    }
    let before: String = row.chars().take(at).collect();
    assert!(before.contains("2"), "{row:?} gutter");
    // The context lines around the match carry their line numbers.
    assert_eq!(
        content(&grid, hit.saturating_sub(1), left, right),
        "        1 a"
    );
    assert_eq!(content(&grid, hit + 1, left, right), "        3 b");
    // The context lines around the match carry no match tint.
    for y in [hit.saturating_sub(1), hit + 1] {
        for x in 0..160 {
            assert_ne!(grid.cell(x, y).bg, MATCH, "context cell ({x}, {y})");
        }
    }
    // One closing row.
    let exits: Vec<u16> = (0..48)
        .filter(|y| row_text(&grid, *y).contains("exit 0"))
        .collect();
    assert_eq!(exits.len(), 1, "one closing row");
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn a_shell_rg_opens_as_shell() {
    let setup = Setup::new();
    fs::write(setup.workspace().join("m1.txt"), "a\nneedle one\nb\n").unwrap();
    let command = if std::process::Command::new("rg")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        "rg -n needle m1.txt"
    } else {
        "command grep -n needle m1.txt"
    };
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "shell", "arguments": {"command": command}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    allow_shell(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    let kind = if command.starts_with("rg") {
        "search"
    } else {
        "shell"
    };
    let (grid, _call_mark) = open_call(&mut run, from, gutter, kind, command, "$ ");
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, right) = card_edges(&grid, y, 2);
    let row = find_row(&grid.rows, "$ ").expect("the command row");
    let text = content(&grid, row, left, right);
    assert!(text.starts_with("        $ "), "{text:?}");
    assert!(text.contains("needle"), "{text:?}");
    // Output, then one closing row: no grouped paths. The ledger
    // row above names the shell's own result, which reads exit 0 too.
    let call = ledger_row(&grid, left + 1, kind, command);
    let exits: Vec<u16> = (call + 1..48)
        .filter(|y| row_text(&grid, *y).contains("exit 0"))
        .collect();
    assert_eq!(exits.len(), 1, "one closing row");
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn a_failing_shell_shows_its_headline_then_exit_one_in_removed() {
    let setup = Setup::new();
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "shell", "arguments": {"command": "echo out; exit 1"}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    allow_shell(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    let (grid, _call_mark) = open_call(
        &mut run,
        from,
        gutter,
        "shell",
        "echo out",
        "$ echo out; exit 1",
    );
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, right) = card_edges(&grid, y, 2);
    let call = ledger_row(&grid, left + 1, "shell", "echo out");
    let head =
        find_row_below(&grid.rows, call, "nonzero_exit: Exit code 1.").expect("the headline");
    // The headline is the first opened row.
    assert_eq!(head, call + 1, "headline first");
    // The command, its output, then exactly one closing row in removed.
    let rows: Vec<String> = grid.rows.clone();
    assert!(rows.iter().any(|row| row.contains("$ echo out; exit 1")));
    assert!(rows.iter().any(|row| row.contains("        out")));
    // The tool's closing line draws once, as the headline's message:
    // no output row repeats it.
    let below: Vec<String> = grid.rows.iter().skip(call as usize + 1).cloned().collect();
    let closings: Vec<&String> = below
        .iter()
        .filter(|row| row.contains("Exit code 1."))
        .collect();
    assert_eq!(closings.len(), 1, "no repeated tool line");
    let exits: Vec<u16> = (call + 1..48)
        .filter(|y| {
            let row = row_text(&grid, *y);
            row.contains("exit 1") && !row.contains("$ ")
        })
        .collect();
    assert_eq!(exits.len(), 1, "one closing row");
    let cell = grid.cell(left + 1 + 8, exits[0]);
    assert_eq!(cell.fg, REMOVED, "exit 1 in removed");
    let _ = right;
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn a_killed_shell_shows_killed_by_a_signal() {
    let setup = Setup::new();
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "shell", "arguments": {"command": "kill -KILL $$"}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    allow_shell(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    let (grid, _call_mark) = open_call(&mut run, from, gutter, "shell", "kill -KILL", "killed by");
    let rows: Vec<String> = grid.rows.clone();
    assert!(rows.iter().any(|row| row.contains("$ kill -KILL $$")));
    let killed: Vec<u16> = (0..48)
        .filter(|y| row_text(&grid, *y).contains("killed by SIGKILL"))
        .collect();
    assert_eq!(killed.len(), 1, "one closing row");
    let y = killed[0];
    let row = row_text(&grid, y);
    let at = row.find("killed by SIGKILL").expect("the closing line");
    for (i, _) in "killed by SIGKILL".chars().enumerate() {
        assert_eq!(
            grid.cell(at as u16 + i as u16, y).fg,
            REMOVED,
            "closing cell"
        );
    }
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn an_extension_tool_with_json_content_shows_it_indented() {
    let setup = Setup::new();
    setup.lua(
        "json",
        "fiber.tool(\"json_data\", { description = \"The json_data tool.\", input_schema = { type = \"object\" }, timeout = 2000, effects = { effects = { \"reads\" }, reversible = true }, run = function() return '{\"b\":[1,2],\"a\":{\"c\":true}}' end })\n",
    );
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "json_data", "arguments": {}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    // The call's empty arguments name no target: its row is the
    // turn's only "other" one.
    let (grid, _call_mark) = open_call(&mut run, from, gutter, "other", "", "\"c\": true");
    let expected = [
        "{",
        "  \"a\": {",
        "    \"c\": true",
        "  },",
        "  \"b\": [",
        "    1,",
        "    2",
        "  ]",
        "}",
    ];
    for line in expected {
        assert!(
            grid.rows
                .iter()
                .any(|row| row.contains(&format!("        {line}"))),
            "{line} indented"
        );
    }
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// Runs `git` in `dir` directly, with no deadline and no process group,
/// panicking on failure.
fn git_without_deadline(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[test]
fn the_changed_files_view_draws_a_gutter_and_reverse_video_words() {
    let setup = Setup::new();
    let workspace = setup.workspace();
    git_without_deadline(&workspace, &["init"]);
    git_without_deadline(&workspace, &["config", "user.email", "test@fiber.dev"]);
    git_without_deadline(&workspace, &["config", "user.name", "fiber test"]);
    fs::write(workspace.join("f.txt"), "call foo(a);\n").unwrap();
    git_without_deadline(&workspace, &["add", "f.txt"]);
    git_without_deadline(&workspace, &["commit", "-m", "add f"]);
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "edit", "arguments": {"path": "f.txt", "edits": [
                    {"old_text": "call foo(a);\n", "new_text": "call bar(a);\n"},
                ]}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    // The click waits until the turn's close and the usage figures share
    // the grid with the file row: that is the last panel data.
    // `docs/tui.md`, "The panel" promises the changed-files +N and −N figures.
    let grid = run.wait_screen(from, "the changed files card", |grid| {
        grid.contents.contains("completed")
            && grid.contents.contains("tokens in / out")
            && grid.contents.contains("0 / 0")
            && grid.rows.iter().any(|row| row.contains("Changed files"))
            && grid
                .rows
                .iter()
                .any(|row| support::is_f_txt_changed_row(row))
    });
    let y = grid
        // settled: the wait above matched the whole file row.
        .rows
        .iter()
        .position(|row| support::is_f_txt_changed_row(row))
        .map(|y| y as u16)
        .expect("the file row");
    let row = row_text(&grid, y);
    let at = row.find("f.txt").expect("the file row");
    let click_mark = click(&mut run, at as u16 + 2, y);
    let (grid, _frame_mark) = frame_after(&mut run, click_mark, "the file diff", |grid| {
        grid.rows.iter().any(|row| row.contains("+call bar(a);"))
    });
    // No diff headers draw.
    assert!(
        !grid
            .rows
            .iter()
            .any(|row| row.contains("diff --git") || row.contains("+++ ")),
        "headers dropped"
    );
    // A dim gutter numbers the changed lines; the differing words draw
    // reversed.
    let removed = find_row(&grid.rows, "-call foo(a);").expect("the removed line");
    let added = find_row(&grid.rows, "+call bar(a);").expect("the added line");
    for (y, word, colour) in [(removed, "foo(a);", REMOVED), (added, "bar(a);", ADDED)] {
        let row = row_text(&grid, y);
        let at = row.find(word).expect("the marked word");
        let mut marked = String::new();
        for (i, _) in word.chars().enumerate() {
            let cell = grid.cell(at as u16 + i as u16, y);
            assert!(cell.inverse, "marked ({at}, {y})");
            assert_eq!(cell.fg, colour);
            marked.push_str(&cell.symbol);
        }
        assert_eq!(marked, word);
    }
    // The gutter before the removed line is dim.
    let row = row_text(&grid, removed);
    let at = row.find("-call foo(a);").expect("the removed line");
    let gutter: String = row.chars().take(at).collect();
    assert!(gutter.ends_with("1 "), "{gutter:?}");
    let start = u16::try_from(at).unwrap() - 2;
    assert_dim(&grid, removed, start, start + 2, "the gutter");
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn the_more_row_is_dim_and_clicking_it_opens_the_whole_call() {
    let setup = Setup::new();
    let lines = (1..=25).map(|n| format!("A{n:04}\n")).collect::<String>();
    fs::write(setup.workspace().join("a.txt"), &lines).unwrap();
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "read", "arguments": {"path": "a.txt"}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    let (mut run, from) = started(&setup);
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (_grid, gutter) = open_ledger(&mut run, from);
    let (grid, _call_mark) = open_call(&mut run, from, gutter, "read", "a.txt", "… 5 more lines");
    let y = find_row(&grid.rows, "thought ").expect("the group row");
    let (left, right) = card_edges(&grid, y, 2);
    let gutter = left + 1;
    let more = find_row(&grid.rows, "… 5 more lines (Enter to view)").expect("the more row");
    assert_dim(&grid, more, gutter + 8, right - 1, "the more row");
    // The more row opens the whole call, without the inline line cap.
    // The opened lines are read from a frame after the click.
    let click_mark = click(&mut run, gutter + 10, more);
    let (grid, _frame_mark) = frame_after(&mut run, click_mark, "the call view opens", |grid| {
        grid.rows.iter().any(|row| row.contains("A0025"))
    });
    assert!(grid.rows.iter().any(|row| row.contains("Read  a.txt")));
    assert!(!grid.rows.iter().any(|row| row.contains("… 5 more lines")));
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// The shell blocks on `hold` until `release` gets a line. The test keeps
/// the write end open so the open does not discard the line.
fn held_shell(setup: &Setup) -> (String, fs::File) {
    let hold = setup.workspace().join("hold");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&hold)
            .status()
            .unwrap()
            .success()
    );
    let release = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&hold)
        .unwrap();
    (
        format!("read line < '{}'; echo out; exit 1", hold.display()),
        release,
    )
}

/// The ledger is opened while the shell is held, so the completion frame
/// already shows the thought row. `open_ledger` leaves that row in place,
/// on the shell that was held.
#[test]
fn open_ledger_leaves_a_ledger_an_earlier_frame_already_showed() {
    let setup = Setup::new();
    let (command, mut release) = held_shell(&setup);
    script(
        &setup,
        json!([
            {"reasoning": REASONING, "tool_calls": [
                {"name": "shell", "arguments": {"command": command}},
            ]},
            {"text": ["Done."]},
        ]),
    );
    config(&setup);
    allow_shell(&setup);
    let (mut run, from) = started(&setup);
    // Asking draws the ledger with the open mark, so a closed toggle is
    // not what shows the group. One Ctrl+O then leaves `group.open` set.
    run.wait_screen(from, "the held shell's group", |grid| {
        grid.rows.iter().any(|row| row.contains("thought once"))
    });
    let toggled = run.write(b"\x0f");
    frame_after(
        &mut run,
        toggled,
        "the ledger opened while the shell is held",
        ledger_open,
    );
    std::io::Write::write_all(&mut release, b"go\n").unwrap();
    finish(&mut run, from, "Done.");
    run.turn_finished(from);
    let (grid, gutter) = open_ledger(&mut run, from);
    assert!(
        ledger_open(&grid),
        "the thought row is on the helper's grid"
    );
    let call = ledger_row(&grid, gutter, "shell", "read line");
    assert!(
        row_text(&grid, call).contains("Exit code 1."),
        "the open ledger is the held shell"
    );
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// The key meets the turn's close: a frame the TUI drew before it read
/// Ctrl+O reaches the reader after the key was written, and the key's own
/// frame follows. The test plays the TUI, so the order is fixed by what it
/// reads and writes. One Ctrl+O is all `open_ledger` may send.
#[test]
fn open_ledger_sends_ctrl_o_once_when_an_earlier_frame_arrives_after_the_key() {
    use std::io::{Read, Write};

    let terminal = support::pty::open(80, 24);
    let mut tui = terminal.terminal;
    let mut mode = rustix::termios::tcgetattr(&tui).unwrap();
    mode.make_raw();
    rustix::termios::tcsetattr(&tui, rustix::termios::OptionalActions::Now, &mode).unwrap();
    let mut run = Run::attach(
        fs::File::from(terminal.main),
        80,
        24,
        support::Deadline::start(),
    );

    let frame = |status: &str, toggle: char, thought: &str| {
        format!(
            "\x1b[?2026h\x1b[1;1H\x1b[48;2;16;16;23m    {toggle} thought once    \x1b[0m\
             \x1b[2;1H{thought}\x1b[3;1H{status}\x1b[?2026l"
        )
    };
    let settled = frame("completed", '▸', "");
    let earlier = frame("completed 1s", '▸', "");
    // A frame may move the cursor over a blank cell instead of writing
    // it, so the row is on the grid and not contiguous in the bytes.
    let open = frame("completed 1s", '▾', "    + Thought:\x1b[1CDoing");
    let closed = frame("completed 1s", '▸', "\x1b[2K");

    let from = run.write(b"");
    tui.write_all(settled.as_bytes()).unwrap();
    let played = std::thread::spawn(move || {
        let mut presses = 0;
        let mut key = [0u8];
        loop {
            tui.read_exact(&mut key).unwrap();
            match key[0] {
                0x0f if presses == 0 => {
                    presses = 1;
                    tui.write_all(format!("{earlier}{open}").as_bytes())
                        .unwrap();
                }
                // A second press closes the ledger. Dropping the
                // terminal side ends the helper's wait at once.
                0x0f => {
                    tui.write_all(closed.as_bytes()).unwrap();
                    return 2;
                }
                _ => return presses,
            }
        }
    });

    let (grid, _gutter) = open_ledger(&mut run, from);
    assert!(ledger_open(&grid), "the ledger is open");
    run.write(b"q");
    assert_eq!(played.join().unwrap(), 1, "Ctrl+O presses");
}
