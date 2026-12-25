//! Real-hub reproduction of the delegate Session card through the Delegates card.
//!
//! Route comparison at the base:
//! - The Delegates card draws each row with `serial_of_job(job_id)` in
//!   `view/panel/delegates.rs`; `panel_click(Spot::Delegate(serial))` calls
//!   `open_serial(serial)`, which resolves `serial` through `items.by_serial`
//!   to its job and calls `open_item(job_id)` (`app/panel.rs`, `app/items.rs`).
//!   `open_item` takes the delegate session from that job record and calls
//!   `want_full` to arrange the delegate's full subscription.
//! - `/delegates` opens the session-view list. A row click reaches
//!   `open_serial` through `session_view_click(Spot::Item(serial))`; Enter
//!   resolves the selected list row to its frame's `Spot::Item(serial)` and
//!   reaches the same `open_serial` (`app/session_views.rs`).
//! - A conversation-transcript row does not provide a third delegate route:
//!   `app::Target` has no delegate/job variant. The row that can open a
//!   delegate is the item row in `/delegates`, not a conversation line.
//! - `want_full` sends `full` when there is no subscription or only `summary`;
//!   if `full` is already held, it lowers to `summary` and raises to `full`
//!   again (`app/items.rs`). `docs/invocation.md`, "What each command does",
//!   `subscribe`, promises that
//!   `full` folds the whole log first, then follows the live stream; a finished
//!   delegate's full subscribe replays its finished run. The card's separate
//!   `summary` subscription is started by the parent-session status path in
//!   `app/delegates.rs`. The delegate card follows its own status and retains
//!   a dimmed last status after completion (`docs/tui.md`, "The panel",
//!   "While a delegate's view is open").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    reason = "screen-journey failures are the test's"
)]

use crate::support;

use std::fs;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use fakes::{ProviderServer, Request};
use serde_json::{Value, json};
use support::pty::{Grid, Mark, Run};
use support::{Setup, function_call, stream, text_reply, write_json};

const DESCRIPTION: &str = "delegate-status-6270-marker";
const DESCRIPTION_TITLE_SUFFIX: &str = "tus-6270-marker";
const PARENT_MODEL: &str = "parent/m";
const REVIEW_MODEL: &str = "review/m";
const CHILD_MODEL: &str = "child/m";
const RESUME_MARKER: &str = "fiber-6270-resume-after-first-turn";
const CONTEXT_WINDOW: u64 = 32_000;

fn usage() -> Value {
    json!({
        "input_tokens": 12_000,
        "input_tokens_details": {"cached_tokens": 4_000},
        "output_tokens": 32
    })
}

/// A per-test copy of the journey's grids and both session logs. The unique
/// `fakes::TempDir` lives below the configured temporary directory and removes
/// the evidence when the test ends; failures include the captured text.
struct JourneyEvidence {
    _directory: fakes::TempDir,
    path: PathBuf,
    text: String,
}

impl JourneyEvidence {
    fn new() -> Self {
        let directory = fakes::TempDir::new("fiber-delegate-status-6270-evidence");
        let path = directory.path().join("journey.log");
        let text = String::from("Fiber delegate status journey evidence\n");
        fs::write(&path, &text).unwrap();
        Self {
            _directory: directory,
            path,
            text,
        }
    }

    fn record(
        &mut self,
        label: &str,
        setup: &Setup,
        parent_id: &str,
        child_id: &str,
        screen: Option<&str>,
    ) {
        use std::fmt::Write as _;
        writeln!(&mut self.text, "\n=== {label} ===").unwrap();
        if let Some(screen) = screen {
            writeln!(&mut self.text, "screen:\n{screen}").unwrap();
        }
        writeln!(
            &mut self.text,
            "parent session {parent_id} events:\n{}",
            event_log(setup, parent_id)
        )
        .unwrap();
        writeln!(
            &mut self.text,
            "delegate session {child_id} events:\n{}",
            event_log(setup, child_id)
        )
        .unwrap();
        fs::write(&self.path, &self.text).unwrap();
    }
}

/// Installs one local provider definition backed by a test-owned server.
fn install_provider(setup: &Setup, name: &str, server: &ProviderServer, cost: Option<Value>) {
    let source = setup.root.path().join(format!("provider-{name}"));
    let url = format!("{}/v1", server.url());
    let mut model = json!({
        "id": "m",
        "protocol": "openai-responses",
        "base_url": url,
        "context_window": CONTEXT_WINDOW
    });
    if let Some(cost) = cost {
        model["cost"] = cost;
    }
    write_json(
        &source.join("extension.json"),
        &json!({
            "name": name,
            "version": "v0.0.0",
            "fiber": "0.0.0",
            "api": 1,
            "providers": {(name): [url]}
        }),
    );
    write_json(
        &source.join(format!("providers/{name}.json")),
        &json!({
            "name": name,
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [model]
        }),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
}

/// The parent starts one delegate, then resumes that same delegate after its
/// first run. A separate reviewer provider keeps review answers out of this
/// model-response sequence.
fn parent_server(job: Arc<Mutex<Option<String>>>) -> std::io::Result<ProviderServer> {
    let spawned = Arc::new(AtomicBool::new(false));
    let resumed = Arc::new(AtomicBool::new(false));
    let spawned_once = Arc::clone(&spawned);
    let resumed_once = Arc::clone(&resumed);
    ProviderServer::start_responding(move |request: &Request| {
        let body = String::from_utf8_lossy(&request.body);
        if body.contains(RESUME_MARKER) {
            if resumed_once.swap(true, Ordering::SeqCst) {
                return text_reply("The delegate has resumed.");
            }
            let job_id = job
                .lock()
                .unwrap()
                .clone()
                .expect("the test recorded the delegate job before its resume prompt");
            return stream(&[function_call(
                "resume_status_child",
                "delegate_message",
                &json!({
                    "id": job_id,
                    "message": "Continue after your first result."
                }),
            )]);
        }
        if spawned_once.swap(true, Ordering::SeqCst) {
            return text_reply("The delegate has started.");
        }
        stream(&[function_call(
            "spawn_status_child",
            "delegate_spawn",
            &json!({
                "description": DESCRIPTION,
                "prompt": "Report that the first delegated run completed.",
                "model": format!("fiber:{CHILD_MODEL}")
            }),
        )])
    })
}

/// The first call records measured usage and completes the first delegate
/// turn. The second call is the resumed run and stays held until the test
/// opens its view.
fn child_server() -> std::io::Result<ProviderServer> {
    let request_number = Arc::new(AtomicUsize::new(0));
    let number = Arc::clone(&request_number);
    ProviderServer::start_responding(move |_| {
        if number.fetch_add(1, Ordering::SeqCst) == 0 {
            fakes::wire::stream_with_usage(
                &[json!({
                    "type": "response.output_text.delta",
                    "delta": "The first delegate run completed."
                })],
                usage(),
            )
        } else {
            text_reply("The resumed delegate run completed.")
        }
    })
}

fn event_lines(text: &str) -> Vec<Value> {
    support::complete_lines(text)
}

fn event_log(setup: &Setup, session_id: &str) -> String {
    fs::read_to_string(support::session_dir(setup, session_id).join("events.jsonl"))
        .unwrap_or_else(|error| format!("<cannot read session {session_id} event log: {error}>\n"))
}

/// `preamble_built` follows each process start or resume before its next
/// request (`docs/events.md`, "Preamble", "`preamble_built`").
fn has_preamble(text: &str, expected: usize) -> bool {
    event_lines(text)
        .iter()
        .filter(|line| line["kind"] == "preamble_built" && line["payload"]["model"] == CHILD_MODEL)
        .count()
        >= expected
}

/// A completed response is durable `usage_recorded`; `session_status` is
/// intentionally absent here because it is ephemeral and is not a log signal.
fn has_child_usage(text: &str) -> bool {
    event_lines(text)
        .iter()
        .any(|line| line["kind"] == "usage_recorded" && line["payload"]["model"] == CHILD_MODEL)
}

/// Each completed turn writes `turn_completed` (`docs/loop.md`, "Ending a
/// turn"), and each process ends with `fiber_exited` (`docs/events.md`,
/// "`fiber_exited`").
fn child_runs_finished(text: &str, expected: usize) -> bool {
    let lines = event_lines(text);
    ["turn_completed", "fiber_exited"]
        .into_iter()
        .all(|kind| lines.iter().filter(|line| line["kind"] == kind).count() >= expected)
}

/// A parent turn writes `turn_completed` when it ends
/// (`docs/loop.md`, "Ending a turn").
fn parent_turns_finished(text: &str, expected: usize) -> bool {
    event_lines(text)
        .iter()
        .filter(|line| line["kind"] == "turn_completed")
        .count()
        >= expected
}

/// Each delegate run writes one `job_completed` under its job id
/// (`docs/delegates.md`, "Identity and resume"). Each run here starts in one
/// parent turn and ends after that turn, so its result starts another
/// (`docs/delegates.md`, "Results"): two `turn_completed` for each run
/// (`docs/loop.md`, "Ending a turn").
fn parent_run_finished(text: &str, job_id: &str, expected: usize) -> bool {
    let lines = event_lines(text);
    let completed_jobs = lines
        .iter()
        .filter(|line| line["kind"] == "job_completed" && line["payload"]["job_id"] == job_id)
        .count();
    completed_jobs >= expected
        && lines
            .iter()
            .filter(|line| line["kind"] == "turn_completed")
            .count()
            >= expected.saturating_mul(2)
}

/// The prompt to resume the delegate reached the parent: a `turn_started`
/// carries its text (`docs/events.md`, "`turn_started`").
fn has_resume_prompt(text: &str) -> bool {
    event_lines(text).iter().any(|line| {
        line["kind"] == "turn_started"
            && line["payload"]["input"].to_string().contains(RESUME_MARKER)
    })
}

/// A delegate run writes `delegate_started` after `job_started`
/// (`docs/delegates.md`, "Events").
fn delegate_starts(text: &str, job_id: &str) -> usize {
    event_lines(text)
        .iter()
        .filter(|line| line["kind"] == "delegate_started" && line["payload"]["job_id"] == job_id)
        .count()
}

/// The initial delegate is identified by `delegate_started`
/// (`docs/delegates.md`, "Events").
fn has_delegate_started(text: &str) -> bool {
    event_lines(text)
        .iter()
        .any(|line| line["kind"] == "delegate_started")
}

/// Locate the first `delegate_started`, which names the delegate session
/// and job (`docs/delegates.md`, "Events").
fn first_delegate(text: &str) -> (String, String) {
    event_lines(text)
        .into_iter()
        .find(|line| line["kind"] == "delegate_started")
        .map(|line| {
            let job_id = line["payload"]["job_id"]
                .as_str()
                .expect("delegate_started names its job")
                .to_owned();
            let session_id = line["payload"]["delegate_session_id"]
                .as_str()
                .expect("delegate_started names its session")
                .to_owned();
            (job_id, session_id)
        })
        .expect("the parent started its real Fiber delegate")
}

/// Locate visible text in the right-side panel, not similarly worded text in
/// the delegate transcript. This journey pins a 160-column terminal, so the
/// panel occupies the right half of the grid.
fn panel_text_at(grid: &Grid, text: &str) -> Option<(u16, u16)> {
    if text.is_empty() {
        return None;
    }
    let (columns, rows) = grid.size();
    let start = columns / 2;
    let width = u16::try_from(text.chars().count()).unwrap();
    // settled: `rows` is the screen-wait grid's fixed height.
    (0..rows).find_map(|y| {
        (start..columns.saturating_sub(width).saturating_add(1)).find_map(|x| {
            text.chars()
                .enumerate()
                .all(|(offset, character)| {
                    // settled: callers pass a screen-wait grid or its returned frame.
                    grid.cell(x + u16::try_from(offset).unwrap(), y).symbol == character.to_string()
                })
                .then_some((x, y))
        })
    })
}

/// Find text within the delegate's Session card, whose visible title is the
/// delegate description rather than "Session status" (`docs/tui.md`, "The panel",
/// "While a delegate's view is open").
fn delegate_card_text_at(grid: &Grid, text: &str) -> Option<(u16, u16)> {
    // settled: callers pass a grid from a screen wait or its returned frame.
    let (_, title_y) = panel_text_at(grid, DESCRIPTION_TITLE_SUFFIX)?;
    let position = panel_text_at(grid, text)?;
    (position.1 >= title_y && position.1 < title_y.saturating_add(16)).then_some(position)
}

/// Read a value from the cells to the right of a card label. Figure labels
/// and right-aligned values are separate spans with padding between them, so
/// they are deliberately not matched as one `Grid.rows` substring.
fn card_value_has(grid: &Grid, label: &str, expected: &[&str]) -> bool {
    let Some((label_x, y)) = delegate_card_text_at(grid, label) else {
        return false;
    };
    let start = label_x
        .saturating_add(u16::try_from(label.chars().count()).unwrap())
        .saturating_add(1);
    let (columns, _) = grid.size();
    (start..columns).any(|x| {
        // settled: callers pass a screen-wait grid or its returned frame.
        let symbol = grid.cell(x, y).symbol;
        expected.iter().any(|value| symbol == *value)
    })
}

fn card_value_has_digit(grid: &Grid, label: &str) -> bool {
    let Some((label_x, y)) = delegate_card_text_at(grid, label) else {
        return false;
    };
    let start = label_x
        .saturating_add(u16::try_from(label.chars().count()).unwrap())
        .saturating_add(1);
    let (columns, _) = grid.size();
    (start..columns).any(|x| {
        // settled: callers pass a screen-wait grid or its returned frame.
        grid.cell(x, y)
            .symbol
            .chars()
            .any(|character| character.is_ascii_digit())
    })
}

/// The Session card is populated only when its delegate row contains the
/// model, a filled context bar, and the usage and cost figures.
fn populated_card(grid: &Grid) -> bool {
    // settled: this predicate receives a grid from a screen wait.
    missing_card_fields(grid).is_empty()
}

fn missing_card_fields(grid: &Grid) -> Vec<&'static str> {
    // settled: this predicate receives a grid from a screen wait.
    let Some((_, title_y)) = panel_text_at(grid, DESCRIPTION_TITLE_SUFFIX) else {
        return vec!["delegate description title"];
    };
    let (columns, rows) = grid.size();
    let card_start = columns / 2;
    let card_end = title_y.saturating_add(16).min(rows);
    let has_context_bar = (title_y..card_end).any(|y| {
        (card_start..columns).any(|x| {
            // settled: this predicate receives a grid from a screen wait.
            grid.cell(x, y).symbol.contains('▆')
        })
    });
    let mut missing = Vec::new();
    if delegate_card_text_at(grid, CHILD_MODEL).is_none() {
        missing.push("model");
    }
    if !has_context_bar {
        missing.push("context bar");
    }
    if !(card_value_has(grid, "compacts at", &["%"]) && card_value_has_digit(grid, "compacts at")) {
        missing.push("context figure");
    }
    if !card_value_has_digit(grid, "tokens in / out") {
        missing.push("token figure");
    }
    if !(card_value_has(grid, "cache hits", &["%"]) && card_value_has_digit(grid, "cache hits")) {
        missing.push("cache figure");
    }
    if !(card_value_has(grid, "cost", &["$"]) && card_value_has_digit(grid, "cost")) {
        missing.push("cost figure");
    }
    missing
}

/// Whether the value after a rendered label has one or more cells of
/// space and is the exact first token, not just a matching digit prefix.
fn padded_row_value(row_tail: &str, expected: &str) -> bool {
    let padding = row_tail
        .len()
        .saturating_sub(row_tail.trim_start_matches(' ').len());
    padding > 0 && row_tail[padding..].split_whitespace().next() == Some(expected)
}

/// Match a value in the card's rendered row, starting at the actual label
/// cell so conversation text elsewhere on that row cannot satisfy it.
fn card_row_has_value(grid: &Grid, label: &str, expected: &str) -> bool {
    let Some((label_x, y)) = delegate_card_text_at(grid, label) else {
        return false;
    };
    let (columns, _) = grid.size();
    let after_label = label_x.saturating_add(u16::try_from(label.chars().count()).unwrap());
    let tail = (after_label..columns)
        .map(|x| grid.cell(x, y).symbol) // settled: caller uses the screen-wait frame.
        .collect::<String>();
    padded_row_value(&tail, expected)
}

fn child_turn_count_visible(grid: &Grid) -> bool {
    // settled: this predicate is passed only to `wait_screen`.
    ["1", "2"]
        .into_iter()
        .any(|turns| card_row_has_value(grid, "turns", turns))
}

fn assert_padded_row_value_boundaries() {
    let cases = [
        ("", "1", false),
        ("1", "1", false),
        (" 1", "1", true),
        ("  1", "1", true),
        (" 0", "1", false),
        (" 2", "1", false),
        (" 1", "2", false),
        (" 2", "2", true),
        (" 3", "2", false),
        (" 10", "1", false),
    ];
    for (tail, expected, matches) in cases {
        assert_eq!(
            padded_row_value(tail, expected),
            matches,
            "row tail {tail:?} should match {expected:?}: {matches}"
        );
    }
}

/// The row below the description reflects `delegate_started`'s model,
/// or the later `session_status` progress (`docs/delegates.md`, "Events";
/// `docs/tui.md`, "The panel"). Requiring that event effect, not just the
/// description row, makes the pointer target ready (`docs/testing/screens.md`, "Screens").
fn delegate_summary_visible(grid: &Grid) -> bool {
    let Some((_, description_y)) = panel_text_at(grid, DESCRIPTION) else {
        return false;
    };
    let summary_y = description_y.saturating_add(1);
    let has_started_summary = panel_text_at(grid, CHILD_MODEL).is_some_and(|(_, y)| y == summary_y);
    let has_status_summary = panel_text_at(grid, "call").is_some_and(|(_, y)| y == summary_y)
        && panel_text_at(grid, "·").is_some_and(|(_, y)| y == summary_y);
    has_started_summary || has_status_summary
}

/// The panel card row is visible before clicking; `click_where` re-finds it
/// in the frame it will act on and writes only if that frame is still current.
fn delegate_card_point(grid: &Grid) -> Option<(u16, u16)> {
    // settled: `Run::click_where` calls this against its published frame.
    grid.text_at(DESCRIPTION)
}

fn delegate_model_visible(grid: &Grid) -> bool {
    // settled: called only from wait predicates and on parser-built test grids.
    grid.rows
        .iter()
        .any(|row| row.contains("model ") && row.contains(CHILD_MODEL))
}

#[test]
fn delegate_model_visibility_requires_a_labeled_expected_model() {
    let mut matching = vt100::Parser::new(24, 80, 0);
    matching.process(b"model fiber:child/m");
    assert!(delegate_model_visible(&Grid::of(&matching)));

    let mut unlabeled = vt100::Parser::new(24, 80, 0);
    unlabeled.process(b"fiber:child/m");
    assert!(!delegate_model_visible(&Grid::of(&unlabeled)));

    let mut other_model = vt100::Parser::new(24, 80, 0);
    other_model.process(b"model fiber:parent/m");
    assert!(!delegate_model_visible(&Grid::of(&other_model)));
}

fn delegate_view_open(grid: &Grid) -> bool {
    // settled: this predicate is passed only to `wait_screen`.
    delegate_model_visible(grid)
        // settled: this predicate is passed only to `wait_screen`.
        && grid.contents.contains("Delegate")
        && grid.text_at(DESCRIPTION).is_some()
}

fn panel_text_is_dimmed(grid: &Grid, text: &str) -> bool {
    let Some((x, y)) = delegate_card_text_at(grid, text) else {
        return false;
    };
    (0..text.chars().count()).all(|offset| {
        // settled: this cell belongs to the finished-card grid returned by the wait.
        grid.cell(x + u16::try_from(offset).unwrap(), y).dim
    })
}

fn record_screen(evidence: &mut JourneyEvidence, label: &str, grid: &Grid) {
    // settled: each caller passes a grid returned by a screen wait.
    let contents = grid.contents.clone();
    evidence
        .text
        .push_str(&format!("\n--- {label} ---\n{contents}\n"));
}

#[derive(Clone, Copy)]
enum CloseViewProbe {
    AfterEscape,
    AfterFirstWait,
}

fn close_delegate_view(
    run: &mut Run,
    setup: &Setup,
    parent_id: &str,
    child_id: &str,
    evidence: &mut JourneyEvidence,
) {
    close_delegate_view_with_probe(run, setup, parent_id, child_id, evidence, |_, _, _, _| {});
}

fn close_delegate_view_with_probe(
    run: &mut Run,
    setup: &Setup,
    parent_id: &str,
    child_id: &str,
    evidence: &mut JourneyEvidence,
    mut probe: impl FnMut(CloseViewProbe, &mut Run, Mark, Option<&Grid>),
) {
    // A visible tool-definition notice can consume the first Escape; wait for
    // a whole frame, then close the delegate view only if it is still open.
    let escape = run.write(b"\x1b[27u");
    probe(CloseViewProbe::AfterEscape, run, escape, None);
    let after_escape = run.wait_screen_reporting(
        escape,
        "the delegate view or parent card after Escape",
        |grid| grid.contents.contains("Session status") || delegate_view_open(grid),
        || session_evidence(setup, parent_id, child_id),
    );
    probe(
        CloseViewProbe::AfterFirstWait,
        run,
        escape,
        Some(&after_escape),
    );
    if delegate_view_open(&after_escape) {
        let _ = run.write(b"\x1b[27u");
        // The parent card may have been drawn after the first Escape while
        // this wait still returned an older delegate-view frame.
        let parent = run.wait_screen_reporting(
            escape,
            "the parent Session card after closing the delegate view",
            |grid| grid.contents.contains("Session status"),
            || session_evidence(setup, parent_id, child_id),
        );
        record_screen(
            evidence,
            "parent Session card after closing delegate view",
            &parent,
        );
    } else {
        record_screen(
            evidence,
            "parent Session card after closing delegate view",
            &after_escape,
        );
    }
}

fn close_parent_session(
    run: &mut Run,
    setup: &Setup,
    parent_id: &str,
    child_id: &str,
    parent_log: &support::HubLogWatch,
    prior_parent_exits: usize,
    evidence: &mut JourneyEvidence,
) {
    let close = run.write(b"/close\r");
    // The parent's final process marker is `fiber_exited`
    // (`docs/events.md`, "`fiber_exited`").
    support::wait_for_watched_line(
        parent_log,
        setup.deadline,
        "the parent session to exit",
        |text| {
            event_lines(text)
                .iter()
                .filter(|line| line["kind"] == "fiber_exited")
                .count()
                > prior_parent_exits
        },
    );
    let home = run.wait_screen_reporting(
        close,
        "the terminal home screen after closing the parent session",
        |grid| !grid.contents.contains("Session status") && !delegate_model_visible(grid),
        || session_evidence(setup, parent_id, child_id),
    );
    record_screen(evidence, "home after closing the parent session", &home);
    let quit = run.write(b"\x03\x03\r");
    let restored = run.wait_screen_reporting(
        quit,
        "the terminal restored after closing the parent session",
        |grid| !grid.alternate_screen && !grid.hide_cursor,
        || session_evidence(setup, parent_id, child_id),
    );
    record_screen(
        evidence,
        "terminal restored after closing the parent session",
        &restored,
    );
}

fn leave_terminal(
    run: &mut Run,
    leave_sessions_running: bool,
    setup: &Setup,
    parent_id: &str,
    child_id: &str,
    evidence: &mut JourneyEvidence,
) {
    let quit = run.write(b"/quit\r");
    let exit = run.wait_screen_reporting(
        quit,
        "the quit choice or restored terminal",
        |grid| {
            (!grid.alternate_screen && !grid.hide_cursor)
                || (grid.contents.contains("Quit") && grid.contents.contains("keep running"))
        },
        || session_evidence(setup, parent_id, child_id),
    );
    let has_quit_choice = exit.alternate_screen || exit.hide_cursor;
    record_screen(evidence, "quit choice or terminal restoration", &exit);
    if has_quit_choice {
        let choice = if leave_sessions_running {
            run.write(b"\r")
        } else {
            run.write(b"c")
        };
        let restored = run.wait_screen_reporting(
            choice,
            if leave_sessions_running {
                "the terminal restored after leaving sessions running"
            } else {
                "the terminal restored after closing all sessions"
            },
            |grid| !grid.alternate_screen && !grid.hide_cursor,
            || session_evidence(setup, parent_id, child_id),
        );
        record_screen(
            evidence,
            "terminal restored after the quit choice",
            &restored,
        );
    }
}

fn session_evidence(setup: &Setup, parent_id: &str, child_id: &str) -> String {
    format!(
        "parent session {parent_id} events:\n{}\ndelegate session {child_id} events:\n{}",
        event_log(setup, parent_id),
        event_log(setup, child_id)
    )
}

fn open_card_view(
    run: &mut Run,
    setup: &Setup,
    parent_id: &str,
    child_id: &str,
    evidence: &mut JourneyEvidence,
    label: &str,
) -> (Grid, support::pty::Mark) {
    // The calls-and-duration row below the description is the grid effect of
    // the delegate's `session_status`; a drawn row alone is not readiness
    // (`docs/testing/screens.md`, "Screens"; `docs/tui.md`, "The panel").
    let row = run.wait_screen_any(
        "the delegate row with its status summary in the Delegates card",
        |grid| delegate_card_point(grid).is_some() && delegate_summary_visible(grid),
    );
    record_screen(evidence, &format!("{label}: card row before click"), &row);
    let click = run.click_where(
        "the delegate row in the Delegates card",
        delegate_card_point,
    );
    let view = run.wait_screen_reporting(
        click,
        "the delegate view opened from the Delegates card",
        delegate_view_open,
        || session_evidence(setup, parent_id, child_id),
    );
    record_screen(
        evidence,
        &format!("{label}: card click opened delegate view"),
        &view,
    );
    (view, click)
}

/// Starts `fiber resume` on the parent and returns once its first frame is
/// drawn, which may be before the session opens: a prompt typed then is held
/// for the parent (`docs/tui.md`, "Rewind").
fn start_resumed_terminal(setup: &Setup, parent_id: &str, evidence: &mut JourneyEvidence) -> Run {
    let mut run = Run::spawn(setup, 160, 48, &["resume", parent_id], &[]);
    let first = run.ready();
    let drawn = run.wait_screen_reporting(
        first,
        "the Session status card drawn by `fiber resume`",
        |grid| grid.contents.contains("Session status"),
        || {
            format!(
                "parent session {parent_id} events:\n{}",
                event_log(setup, parent_id)
            )
        },
    );
    record_screen(evidence, "first screen of `fiber resume`", &drawn);
    run
}

/// Runs one of the four combinations required by the ticket. When
/// `after_first_turn` is true, the first delegate run finishes, then the
/// parent resumes the same delegate and the view opens while that new run is
/// held at its first provider request.
fn run_card_case(
    resume_parent_terminal: bool,
    after_first_turn: bool,
    exercise_finished_view: bool,
    evidence: &mut JourneyEvidence,
) {
    let setup = Setup::without_provider();
    let mut failures = Vec::new();
    let job = Arc::new(Mutex::new(None));
    let parent = parent_server(Arc::clone(&job)).unwrap();
    let child = child_server().unwrap();
    let reviewer = ProviderServer::start_responding(|_| text_reply("allow")).unwrap();
    parent.hold();
    child.hold();
    install_provider(&setup, "parent", &parent, None);
    install_provider(
        &setup,
        "child",
        &child,
        Some(json!({"input": 1000.0, "output": 1000.0})),
    );
    install_provider(&setup, "review", &reviewer, None);
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": PARENT_MODEL,
            "reviewer": {"model": REVIEW_MODEL},
            "session": {"idle_exit_ms": 3_600_000},
            "hub": {"idle_exit_ms": 200},
            "tui": {"rail": {"shown": false}, "panel": {"cards": ["session", "delegates"]}}
        }),
    );

    let mut initial = Run::spawn(&setup, 160, 48, &[], &[]);
    initial.ready();
    let prompt = initial.write(b"Start a delegate for the status-card journey.\r");
    assert!(
        parent.await_requests(1, setup.deadline),
        "the parent model request reached its held provider"
    );
    let parent_id = support::journey::only_session(&setup);
    let parent_log = support::watch_log(
        &support::session_dir(&setup, &parent_id).join("events.jsonl"),
        setup.deadline,
        "the parent event log",
    );
    // Register the event watch before releasing the fake provider, so a
    // fast delegate start cannot pass the watcher's initial read.
    parent.release();
    support::wait_for_watched_line(&parent_log, setup.deadline, "delegate_started", |text| {
        has_delegate_started(text)
    });
    let parent_events = event_log(&setup, &parent_id);
    let (job_id, child_id) = first_delegate(&parent_events);
    *job.lock().unwrap() = Some(job_id.clone());
    let child_log = support::watch_log(
        &support::session_dir(&setup, &child_id).join("events.jsonl"),
        setup.deadline,
        "the delegate event log",
    );
    assert!(
        child.await_requests(1, setup.deadline),
        "the first delegate provider response is held"
    );
    support::wait_for_watched_line(
        &child_log,
        setup.deadline,
        "the delegate preamble",
        |text| has_preamble(text, 1),
    );
    evidence.record(
        &format!(
            "started case: resume_parent={resume_parent_terminal}, after_first_turn={after_first_turn}"
        ),
        &setup,
        &parent_id,
        &child_id,
        None,
    );

    if after_first_turn {
        // The delegate's result starts a second parent turn only when it
        // arrives after the first one ended.
        support::wait_for_watched_line(
            &parent_log,
            setup.deadline,
            "the parent turn that started the delegate",
            |text| parent_turns_finished(text, 1),
        );
        child.release_one();
        support::wait_for_watched_line(
            &child_log,
            setup.deadline,
            "the first delegate turn",
            |text| child_runs_finished(text, 1) && has_child_usage(text),
        );
        support::wait_for_watched_line(
            &parent_log,
            setup.deadline,
            "the parent turn the first delegate result started",
            |text| parent_run_finished(text, &job_id, 1),
        );
        evidence.record(
            "first delegate and both parent turns completed before the resume",
            &setup,
            &parent_id,
            &child_id,
            None,
        );
    }

    let mut resumed = None;
    if resume_parent_terminal {
        leave_terminal(&mut initial, true, &setup, &parent_id, &child_id, evidence);
        resumed = Some(start_resumed_terminal(&setup, &parent_id, evidence));
    }
    let active = resumed.as_mut().unwrap_or(&mut initial);

    if after_first_turn {
        let resume_prompt = format!("{RESUME_MARKER} {job_id}\r");
        active.write(resume_prompt.as_bytes());
        support::wait_for_watched_line(
            &parent_log,
            setup.deadline,
            "the prompt to resume the delegate",
            has_resume_prompt,
        );
        support::wait_for_watched_line(
            &parent_log,
            setup.deadline,
            "the resumed delegate run",
            |text| delegate_starts(text, &job_id) >= 2,
        );
        assert!(
            child.await_requests(2, setup.deadline),
            "the resumed delegate's first provider response is held"
        );
        support::wait_for_watched_line(
            &child_log,
            setup.deadline,
            "the resumed delegate preamble",
            |text| has_preamble(text, 2),
        );
    } else {
        // The first request remains held, so the view opens before the
        // delegate has received its first model response.
        assert!(
            child.await_requests(1, setup.deadline),
            "the delegate remains at its held first provider response"
        );
    }
    // The parent turn's completion leaves the panel's attached-session
    // figures settled while the held delegate remains running.
    let expected_parent_turns = if after_first_turn { 3 } else { 1 };
    support::wait_for_watched_line(
        &parent_log,
        setup.deadline,
        "the parent turn before the delegate view opens",
        |text| parent_turns_finished(text, expected_parent_turns),
    );

    let (opened, click) = open_card_view(
        active,
        &setup,
        &parent_id,
        &child_id,
        evidence,
        if after_first_turn {
            "after first turn"
        } else {
            "before first turn"
        },
    );
    if !after_first_turn {
        // The view is already open; release the held response and wait for its
        // durable usage event before using the visible status row as readiness.
        child.release_one();
        support::wait_for_watched_line(
            &child_log,
            setup.deadline,
            "first delegate usage",
            has_child_usage,
        );
    }
    // The turn row can already be drawn from `turn_started` before its usage
    // event is folded. Wait for the rendered figures themselves, so this
    // returned frame proves the card has caught up with durable usage.
    let status = active.wait_screen_reporting(
        click,
        "the delegate Session status after its first usage",
        |grid| child_turn_count_visible(grid) && populated_card(grid),
        || session_evidence(&setup, &parent_id, &child_id),
    );
    record_screen(
        evidence,
        "delegate Session status after first usage",
        &status,
    );
    let status_populated = populated_card(&status);
    if !status_populated {
        let missing = missing_card_fields(&status);
        failures.push(format!(
            "running Session card missing {missing:?}:\n{}",
            status.contents, // settled: `status` is the frame returned by the populated-card wait.
        ));
    }
    if !after_first_turn {
        support::wait_for_watched_line(
            &child_log,
            setup.deadline,
            "the first delegate turn",
            |text| child_runs_finished(text, 1),
        );
    }
    record_screen(
        evidence,
        "view opened while the delegate was running",
        &opened,
    );

    if after_first_turn {
        // The second provider response is held. The card above was observed
        // while the resumed delegate was still running.
        child.release_one();
        support::wait_for_watched_line(
            &child_log,
            setup.deadline,
            "the resumed delegate turn",
            |text| child_runs_finished(text, 2),
        );
        support::wait_for_watched_line(
            &parent_log,
            setup.deadline,
            "the resumed parent turn",
            |text| parent_run_finished(text, &job_id, 2),
        );
        if exercise_finished_view {
            close_delegate_view(active, &setup, &parent_id, &child_id, evidence);
            let fold = active.click_where("the finished-delegates card row", |grid| {
                grid.text_at("1 finished")
            });
            let expanded = active.wait_screen_reporting(
                fold,
                "the finished delegate row in the Delegates card",
                |grid| grid.text_at(DESCRIPTION).is_some(),
                || session_evidence(&setup, &parent_id, &child_id),
            );
            record_screen(evidence, "finished delegate row expanded", &expanded);
            let finished_click = active.click_where(
                "the finished delegate row in the Delegates card",
                delegate_card_point,
            );
            let finished = active.wait_screen_reporting(
                finished_click,
                "the finished delegate Session card with its last status",
                |grid| delegate_card_text_at(grid, "completed").is_some(),
                || session_evidence(&setup, &parent_id, &child_id),
            );
            record_screen(evidence, "finished delegate Session card", &finished);
            // The completed outcome must remain visible, and the retained last
            // status fields read dimmed (the while-a-delegate-view-is-open
            // contract in `docs/tui.md`, "The panel").
            if delegate_card_text_at(&finished, "completed").is_none() {
                failures.push("finished delegate outcome is not completed".to_owned());
            }
            if !populated_card(&finished) {
                let missing = missing_card_fields(&finished);
                failures.push(format!(
                    "finished Session card missing {missing:?}:\n{}",
                    finished.contents, // settled: `finished` is the frame returned by the finished-card wait.
                ));
            }
            for text in [
                CHILD_MODEL,
                "compacts at",
                "tokens in / out",
                "cache hits",
                "cost",
            ] {
                if !panel_text_is_dimmed(&finished, text) {
                    failures.push(format!(
                        "finished Session card text {text:?} is not present and dimmed"
                    ));
                }
            }
        }
    } else {
        support::wait_for_watched_line(
            &parent_log,
            setup.deadline,
            "the first parent turn",
            |text| parent_run_finished(text, &job_id, 1),
        );
    }

    evidence.record("completed case", &setup, &parent_id, &child_id, None);
    close_delegate_view(active, &setup, &parent_id, &child_id, evidence);
    // `fiber_exited` is the final durable line for each process
    // (`docs/events.md`, "`fiber_exited`").
    let parent_exits_before_close = event_lines(&event_log(&setup, &parent_id))
        .iter()
        .filter(|line| line["kind"] == "fiber_exited")
        .count();
    close_parent_session(
        active,
        &setup,
        &parent_id,
        &child_id,
        &parent_log,
        parent_exits_before_close,
        evidence,
    );

    let initial_exit = initial.wait();
    assert_eq!(
        initial_exit.status.code(),
        Some(0),
        "the original Fiber terminal exited"
    );
    if let Some(resumed) = resumed {
        let resumed_exit = resumed.wait();
        assert_eq!(
            resumed_exit.status.code(),
            Some(0),
            "the resumed Fiber terminal exited"
        );
    }
    assert!(
        failures.is_empty(),
        "delegate status card assertions failed: {failures:#?}; journey evidence:\n{}",
        evidence.text
    );
    let _ = prompt;
}

#[test]
fn close_delegate_view_accepts_a_parent_card_drawn_after_the_first_escape() {
    use std::io::Write as _;

    let setup = Setup::without_provider();
    let terminal = support::pty::open(160, 48);
    let mut attributes = rustix::termios::tcgetattr(&terminal.terminal).unwrap();
    attributes.make_raw();
    rustix::termios::tcsetattr(
        &terminal.terminal,
        rustix::termios::OptionalActions::Now,
        &attributes,
    )
    .unwrap();
    let mut run = Run::attach(terminal.main.into(), 160, 48, setup.deadline);
    let output = Arc::new(Mutex::new(terminal.terminal));
    let mut evidence = JourneyEvidence::new();
    let mut parent_was_drawn_after_first_escape = false;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        close_delegate_view_with_probe(
            &mut run,
            &setup,
            "parent",
            "child",
            &mut evidence,
            |point, run, escape, grid| match point {
                CloseViewProbe::AfterEscape => {
                    output
                        .lock()
                        .unwrap()
                        .write_all(
                            b"\x1b[2J\x1b[HDelegate\nmodel fiber:child/m\ndelegate-status-6270-marker",
                        )
                        .unwrap();
                }
                CloseViewProbe::AfterFirstWait => {
                    let stale = grid.expect("the first wait returned a screen");
                    assert!(
                        delegate_view_open(stale),
                        "the first post-Escape frame is still the delegate view:\n{}",
                        // settled: the first post-Escape wait returned this grid.
                        stale.contents
                    );
                    output
                        .lock()
                        .unwrap()
                        .write_all(b"\x1b[2J\x1b[HSession status")
                        .unwrap();
                    let parent = run.wait_screen_reporting(
                        escape,
                        "the parent Session card drawn after the first Escape",
                        |grid| grid.contents.contains("Session status"),
                        || {
                            "the fake terminal draws the parent card after the first Escape"
                                .to_owned()
                        },
                    );
                    // settled: the parent Session card wait returned this grid.
                    assert!(parent.contents.contains("Session status"));
                    parent_was_drawn_after_first_escape = true;
                }
            },
        );
    }));
    assert!(
        parent_was_drawn_after_first_escape,
        "the forced ordering draws the parent card after the first Escape"
    );
    assert!(
        result.is_ok(),
        "closing failed even though the parent card was drawn after the first Escape and before the second: {}",
        result
            .err()
            .map(|payload| panic_text(payload.as_ref()))
            .unwrap_or_default()
    );
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_else(|| "journey panicked with a non-string payload".to_owned())
}

#[test]
fn delegate_status_journey() {
    assert_padded_row_value_boundaries();
    let mut evidence = JourneyEvidence::new();
    let cases = [(false, false), (false, true), (true, false), (true, true)];
    let mut failures = Vec::new();
    for (resume_parent_terminal, after_first_turn) in cases {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_card_case(
                resume_parent_terminal,
                after_first_turn,
                false,
                &mut evidence,
            )
        }));
        if let Err(payload) = result {
            let failure = panic_text(payload.as_ref());
            evidence
                .text
                .push_str(&format!("\nCASE FAILED: {failure}\n"));
            fs::write(&evidence.path, &evidence.text).unwrap();
            failures.push(failure);
        }
    }
    assert!(
        failures.is_empty(),
        "delegate status variants failed: {failures:#?}; full journey evidence:\n{}",
        evidence.text
    );
}

#[test]
fn delegate_status_finished_view_shows_completed_outcome_and_dimmed_last_status() {
    let mut evidence = JourneyEvidence::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_card_case(false, true, true, &mut evidence);
    }));
    let failures = result
        .err()
        .map(|payload| panic_text(payload.as_ref()))
        .into_iter()
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "finished delegate screen assertions failed: {failures:#?}; full journey evidence:\n{}",
        evidence.text
    );
}
