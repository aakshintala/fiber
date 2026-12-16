//! Real-hub reproduction of the delegate Session card through the Delegates card.
//!
//! Route comparison at the base:
//! - The Delegates card draws each row with `serial_of_job(job_id)` in
//!   `view/panel/delegates.rs`; `panel_click(Spot::Delegate(serial))` calls
//!   `open_serial(serial)`, which looks up the job record and calls
//!   `open_item(job_id)` (`app/panel.rs`, `app/items.rs`).
//! - `/delegates` builds its rows from the same job records and serials;
//!   clicking a row or pressing Enter reaches `open_serial` through
//!   `session_view_click` / `session_view_open_selected`
//!   (`app/session_views.rs`). The so-called transcript-row route is this
//!   row in the swapped `/delegates` transcript view; it has the same lookup.
//!   Conversation-line targets (`app::Target`) have no delegate/job variant,
//!   so a normal conversation line does not provide another delegate-open
//!   route.
//! - `open_item` obtains the delegate session from that job record and asks
//!   for `full` through `want_full`: no level or `summary` goes directly to
//!   `full`; an already-held `full` is lowered to `summary` and raised again
//!   so the full log is replayed. `docs/invocation.md`, `subscribe`, promises
//!   that `full` folds the whole log first, then follows the live stream; a
//!   finished delegate's full subscribe replays its finished run. The card's
//!   separate `summary` subscription is started by the parent-session status
//!   path in `app/delegates.rs`.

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
use support::pty::{Grid, Run};
use support::{Setup, function_call, stream, text_reply, write_json};

const DESCRIPTION: &str = "delegate-status-6270-marker";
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

/// A persistent copy of the journey's grids and both session logs. The test
/// runner sets `TMPDIR` to a fresh directory, so this file survives the
/// temporary Fiber home being cleaned up on both success and failure.
struct JourneyEvidence {
    path: PathBuf,
    text: String,
}

impl JourneyEvidence {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "fiber-delegate-status-6270-{}.log",
            std::process::id()
        ));
        let text = String::from("Fiber delegate status journey evidence\n");
        fs::write(&path, &text).unwrap();
        Self { path, text }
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

fn child_runs_finished(text: &str, expected: usize) -> bool {
    let lines = event_lines(text);
    ["turn_completed", "fiber_exited"]
        .into_iter()
        .all(|kind| lines.iter().filter(|line| line["kind"] == kind).count() >= expected)
}

fn parent_turns_finished(text: &str, expected: usize) -> bool {
    event_lines(text)
        .iter()
        .filter(|line| line["kind"] == "turn_completed")
        .count()
        >= expected
}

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
            >= expected
}

fn delegate_starts(text: &str, job_id: &str) -> usize {
    event_lines(text)
        .iter()
        .filter(|line| line["kind"] == "delegate_started" && line["payload"]["job_id"] == job_id)
        .count()
}

fn has_delegate_started(text: &str) -> bool {
    event_lines(text)
        .iter()
        .any(|line| line["kind"] == "delegate_started")
}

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

/// The Session card is populated only when its delegate row contains the
/// model, a filled context bar, and the usage and cost figures.
fn populated_card(grid: &Grid) -> bool {
    // settled: this predicate receives a grid from a screen wait.
    let Some(session_row) = grid.rows.iter().position(|row| row.contains(DESCRIPTION)) else {
        return false;
    };
    // settled: this predicate receives a grid from a screen wait.
    let card_rows = grid.rows.iter().skip(session_row).take(16);
    // settled: this predicate receives a grid from a screen wait.
    let has_context_bar = card_rows.clone().any(|row| row.contains('▆'));
    // settled: this predicate receives a grid from a screen wait.
    let has_context_figure = card_rows.clone().any(|row| {
        row.contains("compacts at")
            && row.contains('%')
            && row.chars().any(|character| character.is_ascii_digit())
    });
    // settled: this predicate receives a grid from a screen wait.
    let has_model = card_rows.clone().any(|row| row.contains(CHILD_MODEL));
    // settled: this predicate receives a grid from a screen wait.
    let has_tokens = grid.rows.iter().any(|row| {
        row.contains("tokens in / out") && row.chars().any(|character| character.is_ascii_digit())
    });
    // settled: this predicate receives a grid from a screen wait.
    let has_cache = grid.rows.iter().any(|row| {
        row.contains("cache hits")
            && row.contains('%')
            && row.chars().any(|character| character.is_ascii_digit())
    });
    // settled: this predicate receives a grid from a screen wait.
    let has_cost = grid.rows.iter().any(|row| {
        row.contains("cost")
            && row.contains('$')
            && row.chars().any(|character| character.is_ascii_digit())
    });
    has_context_bar && has_context_figure && has_model && has_tokens && has_cache && has_cost
}

fn child_turn_count_visible(grid: &Grid) -> bool {
    // settled: this predicate is passed only to `wait_screen`.
    let Some((_, panel_y)) = grid.text_at("Session status") else {
        return false;
    };
    // settled: this predicate is passed only to `wait_screen`.
    grid.rows
        .iter()
        .skip(usize::from(panel_y))
        .take(16)
        .any(|row| row.contains("turns 1") || row.contains("turns 2"))
}

/// The panel card row is visible before clicking; `click_where` re-finds it
/// in the frame it will act on and writes only if that frame is still current.
fn delegate_card_point(grid: &Grid) -> Option<(u16, u16)> {
    // settled: `Run::click_where` calls this against its published frame.
    grid.text_at(DESCRIPTION)
}

fn delegate_view_open(grid: &Grid) -> bool {
    // settled: this predicate is passed only to `wait_screen`.
    grid.contents.contains("harness fiber") && grid.contents.contains("Delegate")
}

fn panel_text_at(grid: &Grid, text: &str) -> Option<(u16, u16)> {
    // settled: called only from `assert_panel_text_dimmed` on its finished-card grid.
    let (panel_x, panel_y) = grid.text_at("Session status")?;
    // settled: this finished-card grid has not changed since the wait returned.
    grid.rows
        .iter()
        .enumerate()
        .skip(usize::from(panel_y))
        .find_map(|(row_number, row)| {
            let panel_row: String = row.chars().skip(usize::from(panel_x)).collect();
            let offset = panel_row.find(text)?;
            Some((
                panel_x.saturating_add(u16::try_from(panel_row[..offset].chars().count()).unwrap()),
                u16::try_from(row_number).unwrap(),
            ))
        })
}

fn panel_text_is_dimmed(grid: &Grid, text: &str) -> bool {
    let Some((x, y)) = panel_text_at(grid, text) else {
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

fn leave_terminal(
    run: &mut Run,
    work_is_running: bool,
    setup: &Setup,
    parent_id: &str,
    child_id: &str,
    evidence: &mut JourneyEvidence,
) {
    let quit = run.write(b"/quit\r");
    if work_is_running {
        let prompt = run.wait_screen_reporting(
            quit,
            "the quit choice while the delegate is running",
            |grid| grid.contents.contains("Quit") && grid.contents.contains("keep running"),
            || format!("{}", session_evidence(setup, parent_id, child_id)),
        );
        record_screen(evidence, "quit while the delegate runs", &prompt);
        let leave = run.write(b"\r");
        let restored = run.wait_screen_reporting(
            leave,
            "the terminal restored after leaving the delegate running",
            |grid| !grid.alternate_screen && !grid.hide_cursor,
            || session_evidence(setup, parent_id, child_id),
        );
        record_screen(evidence, "terminal left the running parent", &restored);
    } else {
        let restored = run.wait_screen_reporting(
            quit,
            "the idle parent terminal restored",
            |grid| !grid.alternate_screen && !grid.hide_cursor,
            || session_evidence(setup, parent_id, child_id),
        );
        record_screen(evidence, "idle parent terminal closed", &restored);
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
    let row = run.wait_screen_any("the delegate row in the Delegates card", |grid| {
        delegate_card_point(grid).is_some()
    });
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

fn start_resumed_terminal(setup: &Setup, parent_id: &str, evidence: &mut JourneyEvidence) -> Run {
    let mut run = Run::spawn(setup, 160, 48, &["resume", parent_id], &[]);
    let first = run.ready();
    let attached = run.wait_screen_reporting(
        first,
        "the parent session attached through `fiber resume`",
        |grid| grid.contents.contains("Session status"),
        || {
            format!(
                "parent session {parent_id} events:\n{}",
                event_log(setup, parent_id)
            )
        },
    );
    record_screen(
        evidence,
        "parent attached through `fiber resume`",
        &attached,
    );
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
            "the first parent turn",
            |text| parent_run_finished(text, &job_id, 1),
        );
        evidence.record(
            "first delegate and parent turns completed before the resume",
            &setup,
            &parent_id,
            &child_id,
            None,
        );
    }

    let mut resumed = None;
    if resume_parent_terminal {
        leave_terminal(
            &mut initial,
            !after_first_turn,
            &setup,
            &parent_id,
            &child_id,
            evidence,
        );
        resumed = Some(start_resumed_terminal(&setup, &parent_id, evidence));
    }
    let active = resumed.as_mut().unwrap_or(&mut initial);

    if after_first_turn {
        let resume_prompt = format!("{RESUME_MARKER} {job_id}\r");
        active.write(resume_prompt.as_bytes());
        assert!(
            parent.await_requests(3, setup.deadline),
            "the parent model received the prompt to resume its delegate"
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
    let expected_parent_turns = if after_first_turn { 2 } else { 1 };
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
            |text| has_child_usage(text),
        );
    }
    let status = active.wait_screen_reporting(
        click,
        "the delegate Session status after its first usage",
        child_turn_count_visible,
        || session_evidence(&setup, &parent_id, &child_id),
    );
    record_screen(
        evidence,
        "delegate Session status after first usage",
        &status,
    );
    let status_populated = populated_card(&status);
    if !status_populated {
        failures.push(format!(
            "running Session card lacks model, context figures or usage figures:\n{}",
            status.contents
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
            let close = active.write(b"\x1b");
            let parent_screen = active.wait_screen_reporting(
                close,
                "the parent Session card after closing the running delegate view",
                |grid| grid.contents.contains("Session status"),
                || session_evidence(&setup, &parent_id, &child_id),
            );
            record_screen(
                evidence,
                "parent screen before opening the finished delegate",
                &parent_screen,
            );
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
                |grid| grid.contents.contains("✓ completed"),
                || session_evidence(&setup, &parent_id, &child_id),
            );
            record_screen(evidence, "finished delegate Session card", &finished);
            if !populated_card(&finished) {
                failures.push(format!(
                    "finished Session card lacks model, context figures or usage figures:\n{}",
                    finished.contents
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
    if let Some(resumed) = resumed.as_mut() {
        leave_terminal(resumed, false, &setup, &parent_id, &child_id, evidence);
    } else {
        leave_terminal(&mut initial, false, &setup, &parent_id, &child_id, evidence);
    }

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
        "delegate status card assertions failed: {failures:#?}; journey evidence: {}",
        evidence.path.display()
    );
    let _ = prompt;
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
    let mut evidence = JourneyEvidence::new();
    let cases = [
        (false, false, false),
        (false, true, true),
        (true, false, false),
        (true, true, false),
    ];
    let mut failures = Vec::new();
    for (resume_parent_terminal, after_first_turn, exercise_finished_view) in cases {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_card_case(
                resume_parent_terminal,
                after_first_turn,
                exercise_finished_view,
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
    eprintln!("delegate status evidence: {}", evidence.path.display());
    assert!(
        failures.is_empty(),
        "delegate status variants failed: {failures:#?}; full journey evidence: {}",
        evidence.path.display()
    );
}
