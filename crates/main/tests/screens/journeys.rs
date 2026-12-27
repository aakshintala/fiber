//! Binary-level journeys 3 to 6 (`docs/testing/screens.md`, "Screens"): the
//! real binary in a pseudo-terminal across features, with the settled grid
//! snapshotted as text rows and cursor position at named moments. Colour
//! stays with the in-process snapshots and the look tests.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
#[cfg(target_os = "macos")]
use std::time::Duration;

use fakes::{ProviderServer, Request as ProviderRequest, RequestMark, Response, fingerprint};
use serde_json::{Value, json};
use support::journey::{
    ctx_size_drawn, dismiss_cache_rebuild, grid_text, install_picker_provider,
    install_vendor_picker_provider, only_session, provider_full, provider_heading, reply, shows,
    shows_row, stalled, stalled_with, tui_off, working_elapsed,
};
use support::pty::{
    Grid, KITTY_PUSH, MOTION, Mark, Run, WAITING_TITLE, drag_bytes, focus_notice_sending,
    reversed_cells, until_hub_exits,
};
use support::{PIXEL, PIXEL_BASE64, Setup, TRUECOLOUR, write_json};

/// `grid_text` over one row, without its cursor line.
#[cfg(test)]
fn one(row: &str, ids: &[&str]) -> String {
    let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    let text = grid_text(&[row.to_owned()], (0, 0), false, &ids);
    text.strip_suffix("\ncursor=(0,0)").unwrap().to_owned()
}

type ModelListReadRecords = Arc<Mutex<Vec<ModelListReadRecord>>>;

/// One model-list request and its response, plus whether the read finished.
#[derive(Debug)]
struct ModelListReadRecord {
    request: ProviderRequest,
    response: Response,
    completed: bool,
}

/// The provider requests and exact scripted replies, for catalogue-stall diagnostics.
fn recorded_provider(
    responses: impl IntoIterator<Item = Response>,
) -> std::io::Result<(ProviderServer, ModelListReadRecords)> {
    let responses = Arc::new(Mutex::new(VecDeque::from_iter(responses)));
    let transcript: ModelListReadRecords = Arc::new(Mutex::new(Vec::new()));
    let scripted = Arc::clone(&responses);
    let recorded = Arc::clone(&transcript);
    let server = ProviderServer::start_responding(move |request| {
        let response = scripted.lock().unwrap().pop_front().unwrap_or_else(|| {
            Response::status(500, "fakes: no scripted response left for this request")
        });
        if request.path.contains("models") || request.path.contains("entry") {
            recorded.lock().unwrap().push(ModelListReadRecord {
                request: request.clone(),
                response: response.clone(),
                completed: false,
            });
        }
        response
    })?;
    Ok((server, transcript))
}

/// An MCP fixture held before its handshake, until the test sends on its
/// existing FIFO control. The startup acknowledgment is a file, not a
/// delay, so the test owns the exact point its server parks.
struct HeldMcp {
    directory: PathBuf,
    command: PathBuf,
    hold: Option<fakes::Hold>,
}

impl HeldMcp {
    fn new(setup: &Setup, name: &str) -> Self {
        let directory = setup.root.path().join(format!("mcp-{name}"));
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("tools.json"), "[]").unwrap();
        let release = directory.join("release");
        fakes::fifo(&release);
        let path = directory.to_str().unwrap().to_owned();
        let hold = fakes::Hold::on(&release, &path);
        let launchers = setup.root.path().join("launchers");
        fs::create_dir_all(&launchers).unwrap();
        let command = fakes::script(
            &launchers,
            &format!("mcp-{name}"),
            "dir=\"$1\"\nprintf 'held\\n' > \"$dir/held\"\nread -r _ < \"$dir/release\"\nexec \"$2\" \"$dir\"\n",
        );
        Self {
            directory,
            command,
            hold: Some(hold),
        }
    }

    fn wait_held(&self, deadline: support::Deadline, name: &str) {
        let held = self.directory.join("held");
        fakes::wait_until(&format!("{name} to reach its hold"), deadline, move || {
            held.is_file()
        });
    }

    fn release(&mut self, deadline: support::Deadline, name: &str) {
        self.hold
            .as_mut()
            .expect("the server remains held")
            .release()
            .write_all(b"go\n")
            .unwrap();
        let pid = self.directory.join("pid.txt");
        fakes::wait_until(&format!("{name} to start"), deadline, move || pid.is_file());
        self.hold
            .take()
            .expect("the server remains held")
            .stand_down(deadline.cleanup_phase());
    }
}

/// The `"method"` value of one fixture `requests.log` line, when the client
/// sent it as a request or notification. An elicitation answer carries no
/// method, so it reads as answered rather than received.
fn method_of(line: &str) -> Option<String> {
    let key = "\"method\":\"";
    let at = line.find(key)? + key.len();
    let end = line[at..].find('"')? + at;
    Some(line[at..end].to_owned())
}

/// The one-line verdict for a held server's startup probe: whether the
/// server never started past its hold, never received the client's first
/// write, stalled mid-handshake, or received everything the startup asks,
/// in which case the stall is past its handshake.
fn mcp_server_verdict(name: &str, started: bool, methods: &[String]) -> String {
    if !started {
        return format!("{name} never started past its hold");
    }
    if !methods.iter().any(|method| method == "initialize") {
        return format!("{name} started but never received `initialize`");
    }
    if !methods.iter().any(|method| method == "tools/list") {
        return format!("{name} received `initialize` but no `tools/list`");
    }
    format!("{name} received the startup list: the stall is past its handshake")
}

/// What one held MCP fixture's server received, for a startup stall: the
/// verdict above with what it is grounded in. The fixture writes `pid.txt`
/// before reading anything and appends every line it reads to
/// `requests.log`, so a missing `initialize` means the client's first write
/// never arrived, not that the server never spawned. Never panics: every
/// unreadable file reads as itself missing, so the report survives whatever
/// state the stall left behind.
fn mcp_server_report(name: &str, directory: &Path) -> String {
    let started = directory.join("pid.txt").is_file();
    let log = match fs::read_to_string(directory.join("requests.log")) {
        Ok(log) => log,
        Err(error) => {
            if started {
                return format!(
                    "{name} started but logged nothing it read; requests.log unreadable: {error}"
                );
            }
            return format!(
                "{}; requests.log unreadable: {error}",
                mcp_server_verdict(name, false, &[])
            );
        }
    };
    let mut methods = Vec::new();
    let mut answers = 0;
    for line in log.lines() {
        match method_of(line) {
            Some(method) => methods.push(method),
            None => answers += 1,
        }
    }
    format!(
        "{}; started: {started}, received: [{}], answers: {answers}",
        mcp_server_verdict(name, started, &methods),
        methods.join(", ")
    )
}

/// The failure-only stall report for the two-held-server waits: each held
/// server's probe, whether the first model request reached the fake, and
/// the session log tail. Every read falls back to naming itself, so the
/// report survives whatever state the stall left behind; it runs only on
/// failure and borrows nothing the run's own grid holds.
fn mcp_stall_report(
    alpha_dir: &Path,
    beta_dir: &Path,
    model: &ProviderServer,
    model_mark: &RequestMark,
    setup: &Setup,
) -> String {
    let alpha = mcp_server_report("alpha", alpha_dir);
    let beta = mcp_server_report("beta", beta_dir);
    let model_requests = model.requests_since(model_mark).len();
    let tail = session_mcp_tail(setup);
    format!("{alpha}\n{beta}\nmodel requests received: {model_requests}\n{tail}")
}

/// The tail of the session log for a startup stall: the last lines' kinds,
/// and every line settling an MCP server, so the report names the stuck
/// read or start from the session's side. Never panics: no session, or an
/// unreadable log, reads as itself, so the report survives whatever state
/// the stall left behind.
fn session_mcp_tail(setup: &Setup) -> String {
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    let mut ids: Vec<String> = match fs::read_dir(&sessions) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(error) => return format!("no session listing: {error}"),
    };
    if ids.len() != 1 {
        return format!("{} sessions, not one", ids.len());
    }
    let id = ids.pop().unwrap_or_default();
    let text = match fs::read_to_string(support::session_dir(setup, &id).join("events.jsonl")) {
        Ok(text) => text,
        Err(error) => return format!("session {id} has no events.jsonl: {error}"),
    };
    let lines: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    if lines.is_empty() {
        return format!(
            "session {id} log holds no complete line yet ({} bytes)",
            text.len()
        );
    }
    let kinds: Vec<String> = lines
        .iter()
        .rev()
        .take(12)
        .rev()
        .map(|line| {
            line.get("kind")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_owned()
        })
        .collect();
    let settled: Vec<String> = lines
        .iter()
        .filter(|line| {
            line.get("kind")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.contains("mcp"))
        })
        .take(5)
        .map(|line| line.to_string().chars().take(240).collect())
        .collect();
    format!(
        "session {id} last kinds: [{}]; mcp lines: [{}]",
        kinds.join(", "),
        settled.join(" | ")
    )
}

#[test]
fn mcp_server_report_names_a_server_that_logged_nothing_it_read() {
    let dir = fakes::TempDir::under(&std::env::temp_dir(), "fiber-5337-probe");
    fs::write(dir.path().join("pid.txt"), "1234\n").unwrap();
    let report = mcp_server_report("beta", dir.path());
    assert!(
        report.contains("beta started but logged nothing it read"),
        "{report}"
    );
    assert!(report.contains("requests.log unreadable"), "{report}");
}

#[test]
fn mcp_server_report_names_a_server_that_never_started() {
    let report = mcp_server_report("beta", Path::new("/nonexistent-fiber-5337-probe-dir"));
    assert!(
        report.contains("beta never started past its hold"),
        "{report}"
    );
    assert!(report.contains("requests.log unreadable"), "{report}");
}

#[test]
fn method_of_reads_requests_and_notifications_but_not_answers() {
    assert_eq!(
        method_of("{\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"params\":{}}"),
        Some("initialize".to_owned())
    );
    assert_eq!(
        method_of("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}"),
        Some("notifications/initialized".to_owned())
    );
    assert_eq!(
        method_of("{\"jsonrpc\":\"2.0\",\"id\":\"el-1\",\"result\":{}}"),
        None
    );
    assert_eq!(method_of("not json"), None);
}

#[test]
fn mcp_server_verdict_names_which_side_the_stall_is_on() {
    assert_eq!(
        mcp_server_verdict("beta", false, &[]),
        "beta never started past its hold"
    );
    assert_eq!(
        mcp_server_verdict("beta", true, &[]),
        "beta started but never received `initialize`"
    );
    assert_eq!(
        mcp_server_verdict(
            "beta",
            true,
            &[
                "initialize".to_owned(),
                "notifications/initialized".to_owned()
            ]
        ),
        "beta received `initialize` but no `tools/list`"
    );
    assert_eq!(
        mcp_server_verdict(
            "beta",
            true,
            &[
                "initialize".to_owned(),
                "notifications/initialized".to_owned(),
                "tools/list".to_owned()
            ]
        ),
        "beta received the startup list: the stall is past its handshake"
    );
}

#[test]
fn a_session_id_reads_session() {
    assert_eq!(one("ab", &[""]), "ab");
    assert_eq!(
        one("  fiber resume 01jb2kabc", &["01jb2kabc"]),
        "  fiber resume [session]"
    );
    assert_eq!(
        one("  fiber resume other", &["01jb2kabc"]),
        "  fiber resume other"
    );
}

#[test]
fn an_image_line_name_reads_id() {
    assert_eq!(one("  ▣ i_3fz9.png · 1×1", &[]), "  ▣ i_[id].png · 1×1");
    assert_eq!(one("  ▣ i_[id].png · 1×1", &[]), "  ▣ i_[id].png · 1×1");
    assert_eq!(one("  i_.png", &[]), "  i_.png");
    // A width-capped caption shortens the name but keeps the shape:
    // the shortened hash prefix reads as one canonical name.
    assert_eq!(one("  ▣ i_1d43… · 1×1", &[]), "  ▣ i_[id]… · 1×1");
    assert_eq!(one("  ▣ i_f900abcd… · 1×1", &[]), "  ▣ i_[id]… · 1×1");
    assert_eq!(one("  ▣ i_1d43.png · 1×1", &[]), "  ▣ i_[id].png · 1×1");
    // Hex without the ellipsis, or an ellipsis without hex, is not a
    // shortened image name and stays as drawn.
    assert_eq!(one("  ▣ i_1d43 · 1×1", &[]), "  ▣ i_1d43 · 1×1");
    assert_eq!(one("  i_xyz…", &[]), "  i_xyz…");
    assert_eq!(one("  i_…", &[]), "  i_…");
}

#[test]
fn a_clock_time_reads_hh_mm_unless_a_digit_or_colon_touches_it() {
    assert_eq!(one("   you 14:12", &[]), "   you HH:MM");
    assert_eq!(one("   you 14:12 and 09:01", &[]), "   you HH:MM and HH:MM");
    assert_eq!(one("10:30:15", &[]), "10:30:15");
    assert_eq!(one("110:30", &[]), "110:30");
    assert_eq!(one("10:305", &[]), "10:305");
    assert_eq!(one("1:30", &[]), "1:30");
    assert_eq!(one("(14:12)", &[]), "(HH:MM)");
}

#[test]
fn a_closing_row_reads_the_same_with_a_duration_or_without() {
    let want = "  ▣ completed · [duration] · 13 tokens";
    assert_eq!(one("  ▣ completed · 13 tokens", &[]), want);
    assert_eq!(one("  ▣ completed · 1s · 13 tokens", &[]), want);
    let want = "  ▣ completed · [duration] · 2 calls";
    assert_eq!(one("  ▣ completed · 2 calls", &[]), want);
    assert_eq!(one("  ▣ completed · 1m 02s · 2 calls", &[]), want);
    assert_eq!(one("  ▣ completed · 1h 02m · 2 calls", &[]), want);
    assert_eq!(one("  ▣ completed", &[]), "  ▣ completed · [duration]");
    assert_eq!(one("  ▣ failed · 3s", &[]), "  ▣ failed · [duration]");
}

#[test]
fn a_framed_closing_row_reads_the_same_whatever_the_duration_width() {
    // The three rows are drawn at the same frame width: a present
    // duration of n bytes leaves n + 3 fewer padding spaces.
    let absent = format!("⋮  ▣ completed · 13 tokens{}⋮", " ".repeat(60));
    let narrow = format!("⋮  ▣ completed · 5s · 13 tokens{}⋮", " ".repeat(55));
    let wide = format!("⋮  ▣ completed · 12s · 13 tokens{}⋮", " ".repeat(54));
    let want = one(&absent, &[]);
    assert_eq!(one(&narrow, &[]), want);
    assert_eq!(one(&wide, &[]), want);
    // The edge: a two-space run still takes the padding back.
    let absent_two = "⋮  ▣ completed · 13 tokens       ⋮";
    let narrow_two = "⋮  ▣ completed · 5s · 13 tokens  ⋮";
    assert_eq!(one(narrow_two, &[]), one(absent_two, &[]));
    // The frame-adjacent edge: one padding space takes five back.
    let absent_one = "⋮  ▣ completed · 13 tokens      ⋮";
    let narrow_one = "⋮  ▣ completed · 5s · 13 tokens ⋮";
    assert_eq!(one(narrow_one, &[]), one(absent_one, &[]));
}

#[test]
fn an_interrupted_row_reads_the_same_with_a_duration_or_without() {
    assert_eq!(
        one("  ▣ interrupted · 4s", &[]),
        "  ▣ interrupted · [duration]"
    );
    assert_eq!(one("  ▣ interrupted", &[]), "  ▣ interrupted · [duration]");
    assert_eq!(
        one("  ▣ interrupted · 2s · 5 tokens", &[]),
        "  ▣ interrupted · [duration] · 5 tokens"
    );
}

#[test]
fn a_closing_rule_leaves_other_rows_alone() {
    assert_eq!(one("  ▣ i_[id].png · 1×1", &[]), "  ▣ i_[id].png · 1×1");
    assert_eq!(one("  ▣ completedx", &[]), "  ▣ completedx");
    assert_eq!(
        one("  ▣ completed · 1sx · 3 calls", &[]),
        "  ▣ completed · [duration] · 1sx · 3 calls"
    );
    assert_eq!(
        one("  ▣ completed · 5m 02", &[]),
        "  ▣ completed · [duration] · 5m 02"
    );
    assert_eq!(one("  completed · 3s", &[]), "  completed · 3s");
}

#[test]
fn a_tool_group_summary_reads_its_duration_as_a_placeholder() {
    assert_eq!(
        one("  ● Asked 3 questions 4s ▸", &[]),
        "  ● Asked 3 questions [duration] ▸"
    );
    assert_eq!(
        one("  ● 1 failed model call 0s ▸", &[]),
        "  ● 1 failed model call [duration] ▸"
    );
    assert_eq!(
        one("  ● Ran 2 commands 1m 02s ▾", &[]),
        "  ● Ran 2 commands     [duration] ▾"
    );
    assert_eq!(
        one("  ● Asked 3 questions ▸", &[]),
        "  ● Asked 3 questions ▸"
    );
    assert_eq!(one("  ▸ 4s later", &[]), "  ▸ 4s later");
    assert_eq!(
        one("  ● 4s ran 3 questions ▸", &[]),
        "  ● 4s ran 3 questions ▸"
    );
}

#[test]
fn a_full_width_tool_group_reads_the_same_whatever_the_duration_width() {
    // Both rows fill the same width: the 3-char duration leaves one
    // fewer padding space than the 2-char one.
    let two = format!("  ● Asked 3 questions{}4s ▸", " ".repeat(10));
    let three = format!("  ● Asked 3 questions{}12s ▸", " ".repeat(9));
    assert_eq!(one(&three, &[]), one(&two, &[]));
}

#[test]
fn a_running_tool_group_reads_its_spinner_as_a_placeholder() {
    let want = "  * Asked 3 questions · ask_user 3 questions [duration] ▸";
    assert_eq!(
        one("  ⠇ Asked 3 questions · ask_user 3 questions 4s ▸", &[]),
        want
    );
    assert_eq!(
        one("  ⠙ Asked 3 questions · ask_user 3 questions 0s ▸", &[]),
        want
    );
    assert_eq!(
        one("  ● Asked 3 questions 4s ▸", &[]),
        "  ● Asked 3 questions [duration] ▸"
    );
    assert_eq!(
        one("  ⠇Asked 3 questions 4s ▸", &[]),
        "  ⠇Asked 3 questions [duration] ▸"
    );
    assert_eq!(one("  ⠇ Working on it", &[]), "  ⠇ Working on it");
}

#[test]
fn the_provider_heading_reads_the_same_in_every_freshness_state() {
    for row in [
        "  fake",
        "  fake ⟳ refreshing ⠙",
        "  fake · updated 3s ago",
        "  fake · updated 1m 05s ago",
    ] {
        assert_eq!(one(row, &[]), "  fake [freshness]", "{row}");
    }
    assert_eq!(one("  alpha-1", &[]), "  alpha-1");
    assert_eq!(one("  fake/alpha-1", &[]), "  fake/alpha-1");
    assert_eq!(one("  fake ⟳ refreshing ", &[]), "  fake ⟳ refreshing");
    assert_eq!(one("  fake · updated ago", &[]), "  fake · updated ago");
    assert_eq!(one("  fake · updated  ago", &[]), "  fake · updated  ago");
    // The row is trimmed before the rule runs, so the empty spinner is
    // reached directly.
    assert_eq!(
        provider_heading("  fake ⟳ refreshing "),
        "  fake ⟳ refreshing "
    );
}

#[test]
fn the_working_line_reads_its_spinner_and_elapsed_time_as_placeholders() {
    let want_bare = "* Working [elapsed] · Esc to interrupt";
    let want = "  * Working [elapsed] · Esc to interrupt";
    assert_eq!(one("  ⠙ Working 11m 14s · Esc to interrupt", &[]), want);
    assert_eq!(one("  ● Working 3s · Esc to interrupt", &[]), want);
    assert_eq!(one("  ⠏ Working 0s · Esc to interrupt", &[]), want);
    assert_eq!(one("⠙ Working 3s · Esc to interrupt", &[]), want_bare);
}

#[test]
fn a_reply_that_says_working_is_left_alone() {
    assert_eq!(one("  Working", &[]), "  Working");
    assert_eq!(one("  Working 3s", &[]), "  Working 3s");
    assert_eq!(
        one("  x Working 3s · Esc to interrupt", &[]),
        "  x Working 3s · Esc to interrupt"
    );
    assert_eq!(one("  ⠙ Working 3s", &[]), "  ⠙ Working 3s");
    assert_eq!(
        one("  ⠙Working 3s · Esc to interrupt", &[]),
        "  ⠙Working 3s · Esc to interrupt"
    );
}

#[test]
fn rows_are_trimmed_and_the_cursor_line_is_last() {
    let rows = ["a   ".to_owned(), String::new(), "  b ".to_owned()];
    assert_eq!(
        grid_text(&rows, (29, 4), false, &[]),
        "a\n\n  b\ncursor=(29,4)"
    );
}

#[test]
fn a_hidden_cursor_reads_hidden_wherever_it_is_parked() {
    let rows = ["a".to_owned()];
    assert_eq!(grid_text(&rows, (29, 4), true, &[]), "a\ncursor=hidden");
    assert_eq!(grid_text(&rows, (0, 7), true, &[]), "a\ncursor=hidden");
    assert_ne!(
        grid_text(&rows, (29, 4), false, &[]),
        grid_text(&rows, (0, 7), false, &[])
    );
}

/// The model picker mid-session: opened after a first answer, narrowed by
/// a display name only the name carries, switched to the other model,
/// answered on it, and quit from an open picker.
#[test]
fn journey_model_picker_by_name_switch_answer_quit_from_picker() {
    let setup = Setup::new();
    // The first reply carries no usage, so opening the picker draws no
    // cache-rebuild notice.
    let server = ProviderServer::start([reply("Hello."), reply("Beta here.")]).unwrap();
    install_picker_provider(&setup, &server);
    let mut run = Run::spawn(
        &setup,
        120,
        32,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ],
    );
    let ids: Vec<String> = Vec::new();
    // The end of the first frame proves the input reader runs before the
    // prompt goes out.
    let __pty_mark_1 = run.ready();
    let __pty_mark_2 = run.write(b"say hi\r");
    run.wait_screen(__pty_mark_2, "the reply", |screen| shows(screen, "Hel"));
    let __pty_mark_3 = run.turn_finished(__pty_mark_2);
    // Ctrl+L opens the picker: the open picker's catalogue proves the key
    // is taken. Both models list before any filter.
    let __pty_mark_4 = run.write(b"\x0c");
    let opened = run.wait_screen(
        __pty_mark_4,
        "the open picker with its catalogue",
        |screen| {
            shows(screen, "Type to search")
                && shows(screen, "alpha-1")
                && shows(screen, "beta-2")
                && !shows(screen, "refreshing…")
                && ctx_size_drawn(screen)
        },
    );
    assert!(
        shows(&opened, "Type to search"),
        "the picker shows its filter"
    );
    assert!(shows(&opened, "alpha-1"), "alpha-1 lists before the filter");
    assert!(shows(&opened, "beta-2"), "beta-2 lists before the filter");
    insta::assert_snapshot!(
        "model_picker_open",
        fold_fixture_tmp(&grid_text(
            &opened.rows,
            opened.cursor,
            opened.hide_cursor,
            &ids
        ))
    );
    // What only the display name carries narrows the list to `alpha-1`.
    let __pty_mark_5 = run.write(b"opus 5.5");
    let filtered = run.wait_screen(__pty_mark_5, "the name-filtered list", |screen| {
        shows(screen, "1 of 2 models")
            && shows(screen, "alpha-1")
            && !shows(screen, "beta-2")
            && ctx_size_drawn(screen)
    });
    assert!(
        shows(&filtered, "1 of 2 models"),
        "the count names one of two"
    );
    assert!(shows(&filtered, "alpha-1"), "the named model stays");
    assert!(!shows(&filtered, "beta-2"), "beta-2 dropped out");
    insta::assert_snapshot!(
        "model_picker_by_name",
        fold_fixture_tmp(&grid_text(
            &filtered.rows,
            filtered.cursor,
            filtered.hide_cursor,
            &ids
        ))
    );
    // Clear the query, find `beta-2` and choose it: the picker closes.
    let __pty_mark_6 = run.write(b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7fbeta");
    run.wait_screen(__pty_mark_6, "the beta-filtered list", |screen| {
        shows(screen, "1 of 2 models") && shows(screen, "beta-2") && !shows(screen, "opus 5.5")
    });
    let __pty_mark_7 = run.write(b"\r");
    run.wait_screen(__pty_mark_7, "the closed picker", |screen| {
        !shows(screen, "Type to search") && shows(screen, "›")
    });
    // The switch after a counted turn warns of a cache rebuild; click the
    // notice away before the next prompt so no snapshot holds it.
    let notice = run.wait_screen(__pty_mark_7, "the cache-rebuild notice", |screen| {
        shows(screen, "cache_rebuild") && shows(screen, "✕")
    });
    let dismissal_mark = dismiss_cache_rebuild(&mut run, &notice);
    run.wait_screen(dismissal_mark, "the dismissed notice", |screen| {
        !shows(screen, "cache_rebuild")
    });
    // The next prompt is answered on the chosen model.
    let __pty_mark_8 = run.write(b"again\r");
    run.wait_screen(__pty_mark_8, "the second reply", |screen| {
        shows(screen, "Beta here.")
    });
    let __pty_mark_9 = run.turn_finished(__pty_mark_8);
    let answered = run.wait_screen(__pty_mark_9, "the second closed turn", |screen| {
        shows(screen, "Beta here.")
            && screen
                .rows
                .iter()
                .filter(|row| row.contains("▣ completed"))
                .count()
                == 2
            && !shows(screen, "Esc to interrupt")
            && ctx_size_drawn(screen)
    });
    insta::assert_snapshot!(
        "model_picker_answered_on_beta",
        fold_fixture_tmp(&grid_text(
            &answered.rows,
            answered.cursor,
            answered.hide_cursor,
            &ids
        ))
    );
    let requests = server.requests();
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(second["model"], "beta-2", "the second turn ran on beta-2");
    // Quit from an open picker filtered by the name.
    let __pty_mark_10 = run.write(b"\x0c");
    run.wait_screen(__pty_mark_10, "the reopened picker", |screen| {
        shows(screen, "Type to search") && shows(screen, "alpha-1")
    });
    let __pty_mark_11 = run.write(b"opus 5.5");
    run.wait_screen(__pty_mark_11, "the name-filtered list again", |screen| {
        shows(screen, "1 of 2 models") && shows(screen, "alpha-1")
    });
    let __pty_mark_12 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_12, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// A scripted provider reply that calls the shell to create a second step
/// in the same turn.
fn shell_call_response() -> Response {
    let events = [
        json!({"type": "response.output_item.done", "item": {
            "type": "function_call", "id": "fc_call_1", "call_id": "call_1", "name": "shell",
            "arguments": json!({"command": "echo hi"}).to_string()
        }}),
        json!({"type": "response.completed", "response": {
            "id": "resp_1", "status": "completed",
            "usage": {"input_tokens": 10, "input_tokens_details": {"cached_tokens": 4}, "output_tokens": 3}
        }}),
    ];
    Response::stream(
        events
            .iter()
            .map(|event| {
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap()
                )
            })
            .collect::<String>(),
    )
}

/// A model, thinking level and credential sent during separate turns apply
/// before each turn ends, then shape the next request.
#[test]
fn during_turn_model_switch_applies() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        shell_call_response(),
        reply("First answer."),
        shell_call_response(),
        reply("Model answer."),
        shell_call_response(),
        reply("Thinking answer."),
        shell_call_response(),
        reply("Credential answer."),
    ])
    .unwrap();
    let source = setup.root.path().join("src");
    write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1,
            "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    write_json(
        &source.join("providers/fake.json"),
        &json!({"name": "fake", "credential": {"env": "FIBER_TEST_FAKE_KEY"},
        "models": [
            {"id": "alpha-1", "protocol": "openai-responses",
             "base_url": format!("{}/v1", server.url()), "context_window": 100000,
             "thinking_levels": ["low", "high"], "thinking_default": "high"},
            {"id": "beta-2", "protocol": "openai-responses",
             "base_url": format!("{}/v1", server.url()), "context_window": 100000,
             "thinking_levels": ["low", "high"], "thinking_default": "high"}
        ]}),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    for label in ["home", "work"] {
        config::store_credential(
            &setup.home(),
            "fake",
            label,
            &config::Secret::new(format!("{label}-key\n")),
        )
        .unwrap();
    }
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/alpha-1", "providers": {"fake": {"credential": "home"}},
            "model_lists": {"models_dev": false}, "hub": {"idle_exit_ms": 200},
            "tui": tui_off()}),
    );
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "echo hi"})
        ),
    )
    .unwrap();

    server.hold();
    let mut run = Run::spawn(
        &setup,
        120,
        32,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ],
    );
    let __pty_mark_13 = run.ready();
    let __pty_mark_14 = run.write(b"first\r");
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request is held"
    );
    run.wait_screen(__pty_mark_14, "the first turn running", |screen| {
        working_elapsed(&screen.contents)
    });

    let __pty_mark_15 = run.write(b"\x0c");
    run.wait_screen(__pty_mark_15, "the model picker", |screen| {
        shows(screen, "Type to search") && shows(screen, "alpha-1") && shows(screen, "beta-2")
    });
    let __pty_mark_16 = run.write(b"beta");
    run.wait_screen(__pty_mark_16, "the beta model", |screen| {
        shows(screen, "1 of 2 models") && shows(screen, "beta-2")
    });
    let __pty_mark_17 = run.write(b"\r");
    let pending_model = run.wait_screen(__pty_mark_17, "the pending model notice", |screen| {
        shows(screen, "switch_pending")
            && shows(screen, "fake/beta-2 · high applies when this turn ends")
    });
    let ids: Vec<String> = Vec::new();
    // settled: wait_screen checked the full frame containing the pending notice.
    insta::assert_snapshot!(
        "during_turn_model_switch_pending",
        fold_fixture_tmp(&grid_text(
            &pending_model.rows,
            pending_model.cursor,
            pending_model.hide_cursor,
            &ids
        ))
    );
    server.release_one();
    assert!(
        server.await_requests(2, setup.deadline),
        "the first turn's second request is held"
    );
    run.wait_screen(__pty_mark_17, "the first turn's second request", |screen| {
        working_elapsed(&screen.contents)
    });
    server.release_one();
    run.wait_screen(__pty_mark_17, "the first answer", |screen| {
        shows(screen, "First answer.")
    });
    let __pty_mark_18 = run.turn_finished(__pty_mark_17);
    let after_model = run.wait_screen(__pty_mark_18, "the closed first turn", |screen| {
        !shows(screen, "Esc to interrupt")
    });
    // settled: wait_screen checked the whole closed-turn frame before reading the footer.
    let model_flipped_at_turn_end =
        shows(&after_model, "beta-2") && !shows(&after_model, "switch_pending");
    let model_config = setup.home().join("config.json");
    fakes::wait_until(
        "the model choice to be saved after the first turn",
        setup.deadline,
        move || {
            fs::read(&model_config)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|config| config["model"] == "fake/beta-2")
        },
    );

    server.hold();
    let __pty_mark_19 = run.write(b"second\r");
    assert!(
        server.await_requests(3, setup.deadline),
        "the third request starts the model-switch turn"
    );
    run.wait_screen(__pty_mark_19, "the second turn running", |screen| {
        working_elapsed(&screen.contents)
    });
    let __pty_mark_20 = run.write(b"/thinking low\r");
    run.wait_screen(__pty_mark_20, "the pending thinking notice", |screen| {
        shows(screen, "switch_pending") && shows(screen, "thinking low applies when this turn ends")
    });
    server.release_one();
    assert!(
        server.await_requests(4, setup.deadline),
        "the second turn's second request is held"
    );
    run.wait_screen(
        __pty_mark_20,
        "the second turn's second request",
        |screen| working_elapsed(&screen.contents),
    );
    server.release_one();
    run.wait_screen(__pty_mark_20, "the model answer", |screen| {
        shows(screen, "Model answer.")
    });
    let __pty_mark_21 = run.turn_finished(__pty_mark_20);
    let after_thinking = run.wait_screen(__pty_mark_21, "the closed second turn", |screen| {
        !shows(screen, "Esc to interrupt")
    });
    // settled: wait_screen checked the whole closed-turn frame before reading the footer.
    let thinking_flipped_at_turn_end =
        shows(&after_thinking, "beta-2 low") && !shows(&after_thinking, "switch_pending");
    let thinking_config = setup.home().join("config.json");
    fakes::wait_until(
        "the thinking choice to be saved after the second turn",
        setup.deadline,
        move || {
            fs::read(&thinking_config)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|config| config["models"]["fake/beta-2"]["thinking"] == "low")
        },
    );

    server.hold();
    let __pty_mark_22 = run.write(b"third\r");
    assert!(
        server.await_requests(5, setup.deadline),
        "the fifth request starts the thinking-switch turn"
    );
    run.wait_screen(__pty_mark_22, "the third turn running", |screen| {
        working_elapsed(&screen.contents)
    });
    let __pty_mark_23 = run.write(b"/credential\r");
    run.wait_screen(
        __pty_mark_23,
        "the credential picker during the third turn",
        |screen| shows(screen, "Credentials") && shows(screen, "work"),
    );
    let __pty_mark_24 = run.write(b"\x1b[B");
    let __pty_mark_25 = run.write(b"\r");
    run.wait_screen(
        __pty_mark_25,
        "the credential cache rebuild notice",
        // The notice is already up behind the picker: the closed picker
        // is what shows the choice was taken.
        |screen| !shows(screen, "Credentials") && shows(screen, "cache_rebuild"),
    );
    server.release_one();
    assert!(
        server.await_requests(6, setup.deadline),
        "the third turn's second request is held"
    );
    run.wait_screen(__pty_mark_25, "the third turn's second request", |screen| {
        working_elapsed(&screen.contents)
    });
    server.release_one();
    run.wait_screen(__pty_mark_25, "the thinking answer", |screen| {
        shows(screen, "Thinking answer.")
    });
    let __pty_mark_26 = run.turn_finished(__pty_mark_25);
    run.wait_screen(__pty_mark_26, "the closed third turn", |screen| {
        !shows(screen, "Esc to interrupt")
    });
    let credential_config = setup.home().join("config.json");
    fakes::wait_until(
        "the credential choice to be saved after the third turn",
        setup.deadline,
        move || {
            fs::read(&credential_config)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|config| config["providers"]["fake"]["credential"] == "work")
        },
    );

    server.hold();
    let __pty_mark_25 = run.write(b"fourth\r");
    assert!(
        server.await_requests(7, setup.deadline),
        "the seventh request starts the credential-switch turn"
    );
    run.wait_screen(__pty_mark_25, "the fourth turn running", |screen| {
        working_elapsed(&screen.contents)
    });
    server.release_one();
    assert!(
        server.await_requests(8, setup.deadline),
        "the fourth turn's second request is held"
    );
    run.wait_screen(
        __pty_mark_25,
        "the fourth turn's second request",
        |screen| working_elapsed(&screen.contents),
    );
    server.release_one();
    run.wait_screen(__pty_mark_25, "the credential answer", |screen| {
        shows(screen, "Credential answer.")
    });
    let __pty_mark_26 = run.turn_finished(__pty_mark_25);
    run.wait_screen(__pty_mark_26, "the closed fourth turn", |screen| {
        !shows(screen, "Esc to interrupt")
    });

    let requests = server.requests();
    assert_eq!(requests.len(), 8);
    let model_request: Value = serde_json::from_slice(&requests[3].body).unwrap();
    assert_eq!(model_request["model"], "beta-2");
    let thinking_request: Value = serde_json::from_slice(&requests[5].body).unwrap();
    assert_eq!(thinking_request["model"], "beta-2");
    assert_eq!(thinking_request["reasoning"]["effort"], "low");
    let credential_request: Value = serde_json::from_slice(&requests[7].body).unwrap();
    assert_eq!(credential_request["model"], "beta-2");
    assert_eq!(credential_request["reasoning"]["effort"], "low");
    assert_eq!(
        requests[7].header("authorization"),
        Some(fingerprint("Bearer work-key").as_str())
    );
    assert!(
        model_flipped_at_turn_end,
        "the model footer changes as the first turn ends"
    );
    assert!(
        thinking_flipped_at_turn_end,
        "the thinking footer changes as the second turn ends"
    );
    let config: Value =
        serde_json::from_slice(&fs::read(setup.home().join("config.json")).unwrap()).unwrap();
    assert_eq!(config["model"], "fake/beta-2");
    assert_eq!(config["models"]["fake/beta-2"]["thinking"], "low");
    assert_eq!(config["providers"]["fake"]["credential"], "work");

    let id = only_session(&setup);
    let log = fs::read_to_string(support::session_dir(&setup, &id).join("events.jsonl")).unwrap();
    let events = support::complete_lines(&log);
    let changes: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "model_changed")
        .collect();
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[0]["payload"]["after"]["model"], "fake/beta-2");
    assert_eq!(changes[1]["payload"]["after"]["thinking"], "low");
    assert_eq!(changes[2]["payload"]["after"]["credential"], "work");
    let changed_positions: Vec<_> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| (event["kind"] == "model_changed").then_some(index))
        .collect();
    let completed_positions: Vec<_> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| (event["kind"] == "turn_completed").then_some(index))
        .collect();
    assert_eq!(completed_positions.len(), 4);
    assert!(
        changed_positions
            .iter()
            .zip(&completed_positions)
            .all(|(changed, completed)| changed < completed),
        "each switch applies before its turn_completed event"
    );

    let __pty_mark_27 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_27,
        "the primary screen with the resume line",
        |screen| !screen.alternate_screen && !screen.hide_cursor && shows(screen, "fiber resume"),
    );
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// A vendor-only model appears as new, can be chosen from the picker, and
/// receives the next turn at the fake provider endpoint.
fn model_list_read_diagnostics(setup: &Setup, records: &ModelListReadRecords) -> String {
    let logs = setup.home().join("logs");
    let mut completed = Vec::new();
    if let Ok(entries) = fs::read_dir(&logs) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("tui-")
                && let Ok(text) = fs::read_to_string(entry.path())
            {
                completed.extend(
                    text.lines()
                        .filter(|line| line.contains("models_read_done"))
                        .map(str::to_owned),
                );
            }
        }
    }
    let reads: Vec<_> = records
        .lock()
        .unwrap()
        .iter()
        .map(|record| {
            (
                record.request.clone(),
                record.response.clone(),
                record.completed,
            )
        })
        .collect();
    format!("model-list reads: {reads:#?}; models_read_done: {completed:?}")
}

fn catalogue_process_diagnostics(setup: &Setup, tui_pid: u32) -> String {
    #[cfg(target_os = "macos")]
    {
        let home = setup.home().to_string_lossy().into_owned();
        let hub_pids =
            support::pty::hub_pids(&support::pty::list_processes(Duration::from_secs(2)), &home);
        let hub = hub_pids.first().map_or_else(
            || "hub process not found".to_owned(),
            |pid| command_diagnostic("lsof", &["-p", &pid.to_string()]),
        );
        let tui = command_diagnostic("sample", &[&tui_pid.to_string(), "1"]);
        format!("failure-only process diagnostics: lsof: {hub}; sample: {tui}")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (setup, tui_pid);
        "failure-only process diagnostics unavailable outside macOS".to_owned()
    }
}

#[cfg(target_os = "macos")]
fn command_diagnostic(program: &str, args: &[&str]) -> String {
    use std::process::Command;

    match Command::new(program).args(args).output() {
        Ok(output) => format!(
            "status {}; stdout: {}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) => format!("could not run {program}: {error}"),
    }
}

#[test]
fn journey_vendor_only_model_runs_a_turn() {
    let setup = Setup::new();
    let (server, transcript) =
        recorded_provider([reply("Initial."), reply("Vendor answer.")]).unwrap();
    install_vendor_picker_provider(&setup, &server);
    let mut config: Value =
        serde_json::from_slice(&fs::read(setup.home().join("config.json")).unwrap()).unwrap();
    config["diagnostics"] = json!({"level": "debug"});
    write_json(&setup.home().join("config.json"), &config);
    let mut run = Run::spawn(
        &setup,
        120,
        32,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ],
    );
    let ids = vec!["known".to_owned(), "vendor-only".to_owned()];

    let __pty_mark_13 = run.ready();
    let __pty_mark_14 = run.write(b"first turn\r");
    run.wait_screen(__pty_mark_14, "the initial provider answer", |screen| {
        shows(screen, "Initial.")
    });
    let __pty_mark_15 = run.turn_finished(__pty_mark_14);

    let __pty_mark_16 = run.write(b"\x0c");
    let tui_pid = run.id();
    let opened = run.wait_screen_reporting(
        __pty_mark_16,
        "the picker with the vendor-only model",
        |screen| {
            shows(screen, "Type to search")
                && shows(screen, "known")
                && shows(screen, "vendor-only")
                && shows(screen, "· new")
                && !shows(screen, "refreshing…")
                && ctx_size_drawn(screen)
        },
        || {
            format!(
                "{}; {}",
                model_list_read_diagnostics(&setup, &transcript),
                catalogue_process_diagnostics(&setup, tui_pid)
            )
        },
    );
    for record in transcript.lock().unwrap().iter_mut() {
        record.completed = true;
    }
    assert!(shows(&opened, "vendor-only"), "{opened:?}");
    assert!(shows(&opened, "· new"), "{opened:?}");
    insta::assert_snapshot!(
        "vendor_model_turn",
        fold_fixture_tmp(&grid_text(
            &opened.rows,
            opened.cursor,
            opened.hide_cursor,
            &ids
        ))
    );

    let __pty_mark_17 = run.write(b"vendor-only");
    run.wait_screen(__pty_mark_17, "the filtered vendor-only model", |screen| {
        shows(screen, "1 of 2 models") && shows(screen, "vendor-only") && shows(screen, "· new")
    });
    let __pty_mark_18 = run.write(b"\r");
    run.wait_screen(__pty_mark_18, "the closed model picker", |screen| {
        !shows(screen, "Type to search")
    });

    let __pty_mark_19 = run.write(b"second turn\r");
    run.wait_screen(__pty_mark_19, "the vendor-only model answer", |screen| {
        shows(screen, "Vendor answer.")
    });
    let __pty_mark_20 = run.turn_finished(__pty_mark_19);
    let answered = run.wait_screen(__pty_mark_20, "the completed vendor-only turn", |screen| {
        shows(screen, "Vendor answer.")
            && screen
                .rows
                .iter()
                .filter(|row| row.contains("▣ completed"))
                .count()
                == 2
            && !shows(screen, "Esc to interrupt")
    });
    assert!(shows(&answered, "Vendor answer."), "{answered:?}");

    // `docs/testing/fakes.md`, “Model calls”: the fake serves one response
    // per request in order and records every request it receives.
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "the two turns reach the fake endpoint");
    assert_eq!(requests[0].path, "/v1/responses");
    assert_eq!(requests[1].path, "/v1/responses");
    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(first["model"], "known");
    assert_eq!(second["model"], "vendor-only");
    let __pty_mark_21 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_21, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// The scripted `ask_user` step: one call with three questions.
fn form_step() -> Value {
    json!({"tool_calls": [{"name": "ask_user", "arguments": {"questions": [
        {"header": "Scope", "question": "Which crates should the change touch?",
         "multiSelect": true, "options": [
            {"label": "hub", "description": "the session host"},
            {"label": "tui", "description": "the terminal"}]},
        {"header": "Tests", "question": "Which tests cover it?",
         "options": [{"label": "unit"}, {"label": "pty"}]},
        {"header": "Docs", "question": "Which docs change?"},
    ]}}]})
}

/// Whether the grid draws the three-question form's title and first
/// question.
fn form_drawn(screen: &Grid) -> bool {
    shows(
        screen,
        "Question from run it · 3 questions, any can be skipped",
    ) && shows(screen, "Which crates should the change touch?")
}

/// A question form answered through its tabs, then the session's second
/// form declined with Esc.
#[test]
fn journey_question_form_answered_then_declined() {
    let setup = Setup::new();
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [
            form_step(),
            {"text": ["Thanks."]},
            form_step(),
            {"text": ["Thanks after decline."]},
        ]}),
    );
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "scripted/s.json", "hub": {"idle_exit_ms": 200}, "tui": tui_off()}),
    );
    let mut run = Run::spawn(&setup, 160, 48, &[], &TRUECOLOUR);
    let ids: Vec<String> = Vec::new();
    let __pty_mark_22 = run.ready();
    let __pty_mark_23 = run.write(b"run it\r");
    run.wait_screen(__pty_mark_23, "the question form", form_drawn);
    // The waiting title orders the session's Waiting state before the
    // grid with no working line.
    let __pty_mark_24 = run.wait_bytes(__pty_mark_23, WAITING_TITLE, "the question turn waiting");
    let open = run.wait_screen(
        __pty_mark_24,
        "the open form without a working line",
        |screen| form_drawn(screen) && !shows(screen, "Esc to interrupt"),
    );
    insta::assert_snapshot!(
        "question_form_open",
        grid_text(&open.rows, open.cursor, open.hide_cursor, &ids)
    );
    // Answer the first form: a digit chooses an option, → and Tab move
    // between questions, Enter on Submit answers.
    let __pty_mark_25 = run.write(b"2");
    run.wait_screen(__pty_mark_25, "the toggled option", |screen| {
        shows(screen, "2 [x] tui")
    });
    let __pty_mark_26 = run.write(b"\x1b[C");
    run.wait_screen(__pty_mark_26, "the Tests tab", |screen| {
        shows(screen, "Which tests cover it?")
    });
    let __pty_mark_27 = run.write(b"\t");
    run.wait_screen(__pty_mark_27, "the Docs words row", |screen| {
        shows(screen, "Which docs change?") && shows(screen, "Type an answer")
    });
    let __pty_mark_28 = run.write(b"2");
    run.wait_screen(__pty_mark_28, "the typed answer", |screen| {
        shows(screen, "✎ 2")
    });
    let __pty_mark_29 = run.write(b"\t");
    run.wait_screen(__pty_mark_29, "the Submit tab", |screen| {
        shows(screen, "Review")
    });
    let __pty_mark_30 = run.write(b"\r");
    let card = run.wait_screen(__pty_mark_30, "the answered card", |screen| {
        shows(screen, "you answered") && shows(screen, "Thanks.")
    });
    assert!(shows(&card, "you answered"), "the answers land in the card");
    assert!(shows(&card, "Thanks."), "the turn goes on to its text");
    let __pty_mark_31 = run.turn_finished(__pty_mark_30);
    let answered = run.wait_screen(__pty_mark_30, "the closed turn", |screen| {
        shows(screen, "Thanks.")
            && shows(screen, "▣ completed")
            && !shows(screen, "Esc to interrupt")
    });
    insta::assert_snapshot!(
        "question_form_answered",
        fold_fixture_tmp(&grid_text(
            &answered.rows,
            answered.cursor,
            answered.hide_cursor,
            &ids
        ))
    );
    // The session's second form, snapshotted open before Esc declines it.
    let __pty_mark_32 = run.write(b"again\r");
    run.wait_screen(__pty_mark_32, "the second form", |screen| {
        form_drawn(screen) && shows(screen, "Thanks.")
    });
    run.wait_bytes(
        __pty_mark_32,
        WAITING_TITLE,
        "the second question turn waiting",
    );
    let second = run.wait_screen(
        __pty_mark_32,
        "the second form without a working line",
        |screen| form_drawn(screen) && !shows(screen, "Esc to interrupt"),
    );
    insta::assert_snapshot!(
        "question_form_second_open",
        grid_text(&second.rows, second.cursor, second.hide_cursor, &ids)
    );
    // The declined answer starts a free-text model call; quitting right
    // after the decline leaves that call's reply unwaited and unsnapshotted.
    let __pty_mark_33 = run.write(b"\x1b[27u");
    let declined = run.wait_screen(__pty_mark_33, "the declined form", |screen| {
        shows(screen, "declined") && !shows(screen, "Question from")
    });
    assert!(
        declined.contents.contains("declined"),
        "{}",
        declined.contents
    );
    let __pty_mark_34 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_34,
        "the primary screen with the resume line",
        |screen| !screen.alternate_screen && !screen.hide_cursor && shows(screen, "fiber resume"),
    );
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// The home logo's build version folded to one stable placeholder.
fn fold_home_banner_version(text: &str, version: &str) -> String {
    text.replace(version, "[version]")
}

#[test]
fn fold_home_banner_version_canon_is_build_version_stable() {
    for version in ["0.0.0", "0.0.1-nightly.20990101"] {
        assert_eq!(
            fold_home_banner_version(&format!("▀▄ █▄▄▄▀   {version}"), version),
            "▀▄ █▄▄▄▀   [version]"
        );
    }
}

/// Whether the grid's text holds the answer to the pasted image, drawn
/// with its image line.
fn pixel_answered(screen: &Grid) -> bool {
    shows(screen, "A pixel.") && shows(screen, "· 1×1")
}

/// The box row with the fixture's temporary directory folded out: the
/// directory's length varies by runner and sets the row's pad, so the
/// fold covers the path and its pad up to the mode in one canonical
/// form, leaving the row's other cells untouched. Rows without the
/// fixture path pass through unchanged.
fn fold_fixture_tmp(text: &str) -> String {
    const CANON: &str = "[workspace]/w │ auto ";
    // A path cell stops the walk: the box stripe and a cut marker stay.
    fn is_path_cell(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '~')
    }
    text.lines()
        .map(|row| {
            let Some(fh) = row.find("/fh-") else {
                return row.to_owned();
            };
            let mut start = fh;
            while let Some(c) = row[..start].chars().next_back() {
                if !is_path_cell(c) {
                    break;
                }
                start -= c.len_utf8();
            }
            // The cut marker is runner-varying too (a short fixture path
            // renders whole): drop it with the path so cut and uncut rows
            // canonicalize to the same form.
            let prefix = row[..start].strip_suffix('…').unwrap_or(&row[..start]);
            let hex = row[fh + 4..]
                .bytes()
                .take_while(u8::is_ascii_hexdigit)
                .count();
            let end = fh + 4 + hex;
            if !row[end..].starts_with("/w") {
                return row.to_owned();
            }
            let rest = row[end + 2..].trim_start_matches(' ');
            let Some(rest) = rest.strip_prefix('│') else {
                return row.to_owned();
            };
            let rest = rest.trim_start_matches(' ');
            let Some(rest) = rest.strip_prefix("auto") else {
                return row.to_owned();
            };
            let rest = rest.trim_start_matches(' ');
            format!("{prefix}{CANON}{rest}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn fold_fixture_tmp_canon_is_runner_stable() {
    let cut = "  …e/aakshintala/.cache/tmp/fh-60e61f8a/w  │  auto  fake/alpha-1  │  ctx rest";
    let whole = "  /tmp/fh-60e61f8a/w  │  auto  fake/alpha-1  │  ctx rest";
    let striped = "  ▌/home/u/.cache/tmp/fh-60e61f8a/w  │  auto     fake/m  │  ctx rest";
    let plain = "  ▌/tmp/fh-60e61f8a/w  │  auto     fake/m  │  ctx rest";
    assert_eq!(
        fold_fixture_tmp(cut),
        "  [workspace]/w │ auto fake/alpha-1  │  ctx rest"
    );
    assert_eq!(
        fold_fixture_tmp(whole),
        "  [workspace]/w │ auto fake/alpha-1  │  ctx rest"
    );
    assert_eq!(
        fold_fixture_tmp(striped),
        "  ▌[workspace]/w │ auto fake/m  │  ctx rest"
    );
    assert_eq!(
        fold_fixture_tmp(plain),
        "  ▌[workspace]/w │ auto fake/m  │  ctx rest"
    );
    let other = "  ordinary row without the fixture";
    assert_eq!(fold_fixture_tmp(other), other);
}

/// An image pasted from the clipboard, answered, the session closed and
/// resumed from the list: the image line and the answer draw again from
/// the log.
#[test]
fn journey_image_paste_answer_close_resume() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("A pixel.")]).unwrap();
    provider_full(
        &setup,
        &json!({"input": ["text", "image"]}),
        &server,
        &json!({}),
    );
    // A fake clipboard program first on the child's PATH, printing the
    // pixel in its real program's form.
    let bin = setup.root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let (name, body) = if cfg!(target_os = "macos") {
        let hex: String = PIXEL.iter().map(|byte| format!("{byte:02X}")).collect();
        (
            "osascript",
            format!("printf '\\302\\253data PNGf{hex}\\302\\273\\n'"),
        )
    } else {
        let octal: String = PIXEL.iter().map(|byte| format!("\\{byte:03o}")).collect();
        ("wl-paste", format!("printf '{octal}'"))
    };
    fakes::script(&bin, name, &body);
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let mut env: Vec<(&str, &str)> = vec![
        ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ("PATH", path.to_str().unwrap()),
    ];
    if !cfg!(target_os = "macos") {
        env.push(("WAYLAND_DISPLAY", "fiber-test"));
    }
    let mut run = Run::spawn(&setup, 120, 32, &[], &env);
    let mut ids: Vec<String> = Vec::new();
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    let __pty_mark_35 = run.ready();
    let __pty_mark_36 = run.write(&[0x16]);
    run.wait_screen(__pty_mark_36, "the pasted image", |screen| {
        shows(screen, "[Image #1]")
    });
    let __pty_mark_37 = run.write(b" what is this");
    let pasted = run.wait_screen(__pty_mark_37, "the image beside its text", |screen| {
        shows(screen, "[Image #1] what is this")
    });
    insta::assert_snapshot!(
        "image_paste_pasted",
        fold_home_banner_version(
            &grid_text(&pasted.rows, pasted.cursor, pasted.hide_cursor, &ids),
            env!("CARGO_PKG_VERSION")
        )
    );
    let __pty_mark_38 = run.write(b"\r");
    run.wait_screen(
        __pty_mark_38,
        "the answer with its image line",
        pixel_answered,
    );
    let __pty_mark_39 = run.turn_finished(__pty_mark_38);
    let answered = run.wait_screen(__pty_mark_38, "the closed turn", |screen| {
        pixel_answered(screen)
            && shows(screen, "▣ completed")
            && !shows(screen, "Esc to interrupt")
            && ctx_size_drawn(screen)
    });
    // The box row carries the fixture's temporary directory, whose length
    // varies by runner and sets the row's pad: fold the path and its pad to
    // one canonical form (the path only, never the row's other cells), so
    // the snapshot holds on every runner.
    insta::assert_snapshot!(
        "image_paste_answered",
        fold_fixture_tmp(&grid_text(
            &answered.rows,
            answered.cursor,
            answered.hide_cursor,
            &ids
        ))
    );
    // The request carries the pasted image as an image part.
    let requests = server.requests();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let image = json!({"type": "input_image", "image_url": format!("data:image/png;base64,{PIXEL_BASE64}")});
    assert!(
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["content"].as_array())
            .flatten()
            .any(|part| *part == image),
        "the request carries the pasted image: {body}"
    );
    // `/close` stops the session; nothing live remains to print a resume
    // line, so the restored primary screen is the quit.
    let id = only_session(&setup);
    ids.push(id.clone());
    let __pty_mark_40 = run.write(b"/close\r");
    until_hub_exits(
        setup.deadline,
        &setup.session_socket(&id),
        Path::new(""),
        "the closed session to exit",
    );
    let __pty_mark_41 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_41, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    // Resume lists the closed session by its first prompt; Enter opens it,
    // and the image line, the answer and the close draw from the log.
    let mut run = Run::spawn(&setup, 120, 32, &["resume"], &env);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    let __pty_mark_42 = run.ready();
    run.wait_screen(__pty_mark_42, "the session list", |screen| {
        shows(screen, "what is this")
    });
    let __pty_mark_43 = run.write(b"\r");
    let attached = run.wait_bytes(
        __pty_mark_43,
        support::pty::TITLE,
        "the attached session's title",
    );
    let drawn = |screen: &Grid| {
        screen.alternate_screen
            && pixel_answered(screen)
            && shows(screen, "▣ completed")
            && ctx_size_drawn(screen)
            && shows(screen, "fake/m")
    };
    let resumed = run.wait_screen(attached, "the resumed conversation, attached", drawn);
    insta::assert_snapshot!(
        "image_paste_resumed",
        fold_fixture_tmp(&grid_text(
            &resumed.rows,
            resumed.cursor,
            resumed.hide_cursor,
            &ids
        ))
    );
    let __pty_mark_44 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_44,
        "the primary screen with the resume line",
        |screen| !screen.alternate_screen && !screen.hide_cursor && shows(screen, "fiber resume"),
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn working_elapsed_needs_the_count() {
    assert!(working_elapsed("Working 0s · Esc to interrupt"));
    assert!(working_elapsed("Working 39s · Esc to interrupt"));
    assert!(working_elapsed("Working 1m 2s · Esc to interrupt"));
    assert!(!working_elapsed("Working · Esc to interrupt"));
    assert!(!working_elapsed("Working"));
    assert!(!working_elapsed("idle"));
}

/// A turn's first model call waits for two session-starting MCP servers:
/// each held handshake is released separately, and the line counts the
/// servers that have not finished starting yet.
#[test]
fn the_working_line_shows_mcp_startup_progress() {
    let setup = Setup::new_with_mcp_fixture();
    let model = ProviderServer::start([stalled()]).unwrap();
    provider_full(&setup, &json!({}), &model, &json!({}));
    let mut alpha = HeldMcp::new(&setup, "alpha");
    let mut beta = HeldMcp::new(&setup, "beta");
    let fixture = fakes::mcp_fixture();
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 1000},
            "tui": tui_off(),
            "mcp": {"servers": {
                "alpha": {"command": alpha.command.clone(), "args": [alpha.directory.clone(), fixture.clone()], "startup_timeout_ms": 60000},
                "beta": {"command": beta.command.clone(), "args": [beta.directory.clone(), fixture], "startup_timeout_ms": 60000},
            }},
        }),
    );
    let mut run = Run::spawn(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    let __pty_mark_45 = run.ready();
    let model_mark = model.mark();
    let __pty_mark_46 = run.write(b"say hi\r");
    // The report rides only a failure: the owned fixture directories and
    // shared reads of the model fake and the session home go in per wait,
    // never the run's own grid.
    let alpha_dir = alpha.directory.clone();
    let beta_dir = beta.directory.clone();
    alpha.wait_held(setup.deadline, "alpha");
    beta.wait_held(setup.deadline, "beta");
    run.wait_screen_reporting(
        __pty_mark_46,
        "both MCP servers connecting",
        |screen| shows(screen, "Connecting 2 MCP servers…"),
        || mcp_stall_report(&alpha_dir, &beta_dir, &model, &model_mark, &setup),
    );

    alpha.release(setup.deadline, "alpha");
    run.wait_screen_reporting(
        __pty_mark_46,
        "one MCP server connecting",
        |screen| shows(screen, "Connecting 1 MCP server…"),
        || mcp_stall_report(&alpha_dir, &beta_dir, &model, &model_mark, &setup),
    );
    beta.release(setup.deadline, "beta");
    run.wait_screen_reporting(
        __pty_mark_46,
        "the model request running",
        |screen| working_elapsed(&screen.contents),
        || mcp_stall_report(&alpha_dir, &beta_dir, &model, &model_mark, &setup),
    );
    assert!(
        model.await_partial(1, setup.deadline),
        "the first model request started"
    );
    let __pty_mark_47 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_47,
        "the primary screen with the resume line",
        |screen| !screen.alternate_screen && !screen.hide_cursor && shows(screen, "fiber resume"),
    );
    assert_eq!(run.wait().status.code(), Some(0));
}

/// One skill in two discovered places, so the session's opening stacks a
/// `skill_shadowed` notice.
fn shadowed_skill(setup: &Setup) {
    let body = "---\nname: dup\ndescription: dup skill.\n---\ndup does things.\n";
    for root in [setup.workspace(), setup.root.path().to_path_buf()] {
        let skill = root.join(".agents/skills/dup");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), body).unwrap();
    }
}

/// Why `focus_notice` needs still stops: turn rows that land between a key
/// and its redraw change the reversed cells, so the walk takes that frame
/// for the key's effect and sends the same key again. It then returns on
/// the box with a key still to come, which moves focus to the dismiss
/// cross, where Enter dismisses.
#[test]
fn rows_landing_before_a_keys_redraw_make_the_notice_walk_send_one_too_many() {
    const TAB: &[u8] = b"\x1b[Z";
    const DOWN: &[u8] = b"\x1b[B";
    let setup = Setup::new();
    let model = ProviderServer::start([support::hello()]).unwrap();
    model.hold();
    provider_full(&setup, &json!({}), &model, &json!({}));
    shadowed_skill(&setup);
    let mut run = Run::spawn(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    let prompt_mark = run.write(b"say hi\r");
    run.wait_screen(prompt_mark, "the held turn", |screen| {
        shows(screen, "is shadowed") && shows(screen, "you ") && shows(screen, "Esc to interrupt")
    });
    // Each key the walk sends, and whether the turn (not the notice) had
    // the focus on the screen it chose that key from.
    let mut sent: Vec<(Vec<u8>, bool)> = Vec::new();
    let mut late: Option<Vec<u8>> = None;
    let mut unsent: Option<Vec<u8>> = None;
    focus_notice_sending(&mut run, "is shadowed", |run, seen, key| {
        let turn = reversed_row(seen, "say hi") && !reversed_row(seen, "is shadowed");
        sent.push((key.to_vec(), turn));
        match sent.len() {
            // The first Down is held back until the reply's rows are read.
            2 => {
                late = Some(key.to_vec());
                let release_mark = run.write(b"");
                model.release();
                run.wait_screen(release_mark, "the finished turn", |screen| {
                    shows(screen, "completed") && reversed_cells(screen) != reversed_cells(seen)
                });
                release_mark
            }
            // Only now does it arrive; the walk's own next key is behind it.
            3 => {
                unsent = Some(key.to_vec());
                run.write(&late.take().unwrap())
            }
            _ => run.write(key),
        }
    });
    assert_eq!(
        sent,
        [
            (TAB.to_vec(), false),
            (DOWN.to_vec(), true),
            (DOWN.to_vec(), true)
        ]
    );
    let on_box = run.wait_screen_any("the walk's last screen", |_| true);
    let extra_mark = run.write(&unsent.unwrap());
    let after = run.wait_screen(extra_mark, "the extra key's redraw", |screen| {
        reversed_cells(screen) != reversed_cells(&on_box)
    });
    assert_cross_focused(&after);
    let quit_mark = run.write(b"\x03\x03\r");
    run.wait_screen(quit_mark, "the primary screen", |screen| {
        !screen.alternate_screen && shows(screen, "fiber resume")
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

/// The notice row has the focus, but not on its box: on its dismiss cross.
#[track_caller]
fn assert_cross_focused(grid: &Grid) {
    // settled: every caller passes a grid a wait returned.
    let dump = &grid.contents;
    let (_, y) = grid.text_at("is shadowed").expect("the notice row");
    assert!(reversed_row(grid, "is shadowed"), "{dump}");
    // settled: the same grid.
    assert!(!grid.cell(1, y).inverse, "{dump}");
}

/// Whether the row showing `needle` has any reversed cell.
fn reversed_row(grid: &Grid, needle: &str) -> bool {
    grid.text_at(needle)
        .is_some_and(|(_, y)| reversed_cells(grid).iter().any(|&(_, row)| row == y))
}

/// The notice walk starting below the notice: between the opening's
/// notices and `turn_started` no turn item is drawn, so Shift+Tab lands on
/// the footer's context gauge, the last stop. A held `session_start` hook
/// keeps the session there; releasing it between the first arrow key and
/// its redraw runs the turn, which resizes the focused gauge. The walk
/// takes that frame for its key's effect and sends the key again, so the
/// key must be one that leaves the last stop.
#[test]
fn the_notice_walk_climbs_from_the_footer_as_the_turn_lands() {
    const TAB: &[u8] = b"\x1b[Z";
    const UP: &[u8] = b"\x1b[A";
    let setup = Setup::new();
    let model = ProviderServer::start([support::hello()]).unwrap();
    provider_full(&setup, &json!({}), &model, &json!({}));
    shadowed_skill(&setup);
    let release = setup.root.path().join("release");
    fakes::fifo(&release);
    let mut hold = fakes::Hold::on(&release, release.to_str().unwrap());
    let source = setup.root.path().join("holdstart");
    fs::create_dir_all(&source).unwrap();
    write_json(
        &source.join("extension.json"),
        &json!({"name": "holdstart", "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
    );
    fs::write(
        source.join("init.lua"),
        format!(
            "fiber.hook('session_start', {{ timeout = 60000, on_failure = 'non-blocking', \
             run = function() host.exec('/bin/sh', {{ '-c', 'read -r _ < \"$1\"', 'sh', '{}' }}) end }})\n",
            release.display()
        ),
    )
    .unwrap();
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &extensions::Request::Path(source),
        "0.0.0",
        None,
    );
    let mut run = Run::spawn(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    let prompt_mark = run.write(b"say hi\r");
    run.wait_screen(prompt_mark, "the notice above the held start", |screen| {
        shows(screen, "is shadowed") && shows(screen, "Esc to interrupt")
    });
    // Each key the walk sends, and whether the gauge had the focus on the
    // screen it chose that key from. Every key reaches Fiber one step late,
    // so the walk reads the turn's frame before its first arrow arrives.
    let mut sent: Vec<(Vec<u8>, bool)> = Vec::new();
    let mut late: Option<Vec<u8>> = None;
    focus_notice_sending(&mut run, "is shadowed", |run, seen, key| {
        sent.push((key.to_vec(), reversed_row(seen, "ctx ")));
        match (sent.len(), late.replace(key.to_vec())) {
            (1, _) => {
                late = None;
                run.write(key)
            }
            (2, _) => {
                let release_mark = run.write(b"");
                hold.release().write_all(b"go\n").unwrap();
                run.wait_screen(release_mark, "the finished turn", |screen| {
                    shows(screen, "completed") && reversed_cells(screen) != reversed_cells(seen)
                });
                release_mark
            }
            (_, due) => run.write(&due.unwrap()),
        }
    });
    assert_eq!(
        sent[..3],
        [
            (TAB.to_vec(), false),
            (UP.to_vec(), true),
            (UP.to_vec(), true)
        ]
    );
    hold.stand_down(setup.deadline.cleanup_phase());
    let quit_mark = run.write(b"\x03\x03\r");
    run.wait_screen(quit_mark, "the primary screen", |screen| {
        !screen.alternate_screen && shows(screen, "fiber resume")
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

/// A required MCP server that never answers its startup handshake; the TUI
/// should show the streamed startup error instead of only the session ending.
#[test]
fn required_mcp_start_failure() {
    const FAILURE: &str = "The required MCP server `required-stdio` did not answer before its startup deadline of 5000 ms. Raise `startup_timeout_ms` under `mcp.servers.required-stdio` if it needs longer.";
    const ROW_PREFIX: &str = "The required MCP server";

    let setup = Setup::new_with_mcp_fixture();
    let model = ProviderServer::start(Vec::<Response>::new()).unwrap();
    provider_full(&setup, &json!({}), &model, &json!({}));
    let required = HeldMcp::new(&setup, "required");
    let fixture = fakes::mcp_fixture();
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 1000},
            "tui": tui_off(),
            "mcp": {"servers": {
                "required-stdio": {
                    "command": required.command.clone(),
                    "args": [required.directory.clone(), fixture],
                    "required": true,
                    "startup_timeout_ms": 5000,
                },
            }},
        }),
    );

    let mut run = Run::spawn(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    let prompt = run.write(b"Reply ok.\r");
    required.wait_held(setup.deadline, "required-stdio");
    // The hub records the pre-session exit when it receives the final startup
    // failure; the screen wait below confirms that the TUI drew its effect.
    let hub_log = setup.home().join("logs/hub.log");
    support::HubLogWatch::register(&hub_log)
        .unwrap()
        .wait_until(
            setup.deadline,
            "the required MCP startup failure signal",
            |text| {
                text.lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .any(|line| line["code"] == "mcp_required_server_failed")
            },
        )
        .unwrap();
    let required_dir = required.directory.clone();
    let settled = run.wait_screen_reporting(
        prompt,
        "the required MCP startup result",
        |screen| {
            let visible = screen.rows.join(" ");
            visible.contains("mcp_required_server_failed") && visible.contains(ROW_PREFIX)
        },
        || {
            format!(
                "{}\n{}",
                mcp_server_report("required-stdio", &required_dir),
                session_mcp_tail(&setup)
            )
        },
    );
    // settled: the required MCP startup result wait.
    let visible = settled.rows.join(" ");
    assert!(
        visible.contains("mcp_required_server_failed") && visible.contains(ROW_PREFIX),
        "the settled TUI row must show the required-server error code and message prefix; got:\n{visible}"
    );

    // ready: hub.log recorded the required startup failure before this wait.
    let notice = run.click_where("the required MCP startup notice", |screen| {
        // settled: the required MCP startup result wait.
        let row = screen.rows.iter().position(|row| {
            row.contains("mcp_required_server_failed") && row.contains(ROW_PREFIX)
        })?;
        Some((
            2,
            u16::try_from(row).expect("the startup notice row fits in u16"),
        ))
    });
    run.wait_screen(
        notice,
        "the complete required MCP startup notice",
        |screen| {
            let visible = screen.contents.replace('│', " ");
            let visible = visible.split_whitespace().collect::<Vec<_>>().join(" ");
            visible.contains(FAILURE)
        },
    );

    let closed = run.write(b"\x1b[27u");
    run.wait_screen(
        closed,
        "the primary screen after closing the required MCP notice",
        |screen| {
            shows(screen, "›")
                && shows(screen, "mcp_required_server_failed")
                && !shows(screen, "startup_timeout_ms")
        },
    );

    let clear = run.write(b"\x03");
    run.wait_screen(clear, "the cleared startup-failure draft", |screen| {
        shows(screen, "›") && !shows(screen, "Reply ok.")
    });

    let quit = run.write(b"\x03\x03");
    run.wait_screen(quit, "the primary screen after startup failure", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

/// An interrupted turn, then a turn whose first model call fails with a
/// 500 that Fiber retries to an answer.
#[test]
fn journey_interrupt_then_retried_answer() {
    let setup = Setup::new();
    let server =
        ProviderServer::start([stalled(), Response::status(500, "{}"), reply("Recovered.")])
            .unwrap();
    provider_full(
        &setup,
        &json!({}),
        &server,
        &json!({"retry": {"attempts": 3, "initial_delay_ms": 0, "max_delay_ms": 0}}),
    );
    let mut run = Run::spawn(&setup, 120, 32, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    let ids: Vec<String> = Vec::new();
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    let __pty_mark_48 = run.ready();
    // The loop pushes kitty's flags only after it processes the harness's
    // reply, so this also keeps the responder's pty write ahead of input.
    let __pty_mark_49 = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    let __pty_mark_50 = run.write(b"say hi\r");
    // The elapsed count proves `turn_started` folded, which opens the
    // turn: Esc goes out as `cancel` only while the turn is busy.
    run.wait_screen(__pty_mark_50, "the running turn", |screen| {
        working_elapsed(&screen.contents)
    });
    // The stalled response has reached the fake server before it is
    // cancelled.
    assert!(
        server.await_partial(1, setup.deadline),
        "the stalled response reached the server"
    );
    // The partial send above proves the server wrote the delta, not that
    // the terminal drew it: Esc races that path, so wait for the reply
    // row itself before interrupting. The match is a whole trimmed row,
    // so the working status line never satisfies it.
    run.wait_screen(__pty_mark_50, "the partial reply Working", |screen| {
        shows_row(screen, "Working")
    });
    let __pty_mark_51 = run.write(b"\x1b[27u");
    let interrupted = run.wait_screen(__pty_mark_51, "the interrupted turn", |screen| {
        screen.alternate_screen
            && shows(screen, "▣ interrupted")
            && !shows(screen, "Esc to interrupt")
    });
    insta::assert_snapshot!(
        "interrupt_retry_interrupted",
        fold_fixture_tmp(&grid_text(
            &interrupted.rows,
            interrupted.cursor,
            interrupted.hide_cursor,
            &ids
        ))
    );
    // The cancelled response has closed, and the close folded, so the
    // terminal is idle and Enter sends a prompt.
    assert!(
        server.await_closed(1, setup.deadline),
        "the cancelled response closed"
    );
    let __pty_mark_52 = run.write(b"again\r");
    // No `turn_finished` here: the interrupted turn's finished title can
    // land after `again` is written, and the first frame at or after it
    // then still shows the second turn running. The answer with the
    // completed row and the idle status line is the signal for this turn.
    // The context figure folds in after the completed attention, so the
    // snapshot waits for the drawn size: until it lands the status row
    // shows the unset segment where the snapshot pins the figure.
    let answered = run.wait_screen(
        __pty_mark_52,
        "the closed turn with its folded context figure",
        |screen| {
            shows(screen, "Recovered.")
                && shows(screen, "▣ completed")
                && !shows(screen, "Esc to interrupt")
                && ctx_size_drawn(screen)
        },
    );
    insta::assert_snapshot!(
        "interrupt_retry_answered",
        fold_fixture_tmp(&grid_text(
            &answered.rows,
            answered.cursor,
            answered.hide_cursor,
            &ids
        ))
    );
    // The stalled call, the 500 and its retry make three requests, and
    // the log holds the one failed call: the retry, not the turn, took the
    // 500.
    assert_eq!(server.requests().len(), 3);
    let id = only_session(&setup);
    let log = fs::read_to_string(support::session_dir(&setup, &id).join("events.jsonl")).unwrap();
    let lines = support::complete_lines(&log);
    let failed: Vec<&Value> = lines
        .iter()
        .filter(|line| {
            line["kind"] == "assistant_message_completed" && line["payload"]["outcome"] == "failed"
        })
        .collect();
    assert_eq!(
        failed.len(),
        1,
        "one failed model call in the log: {lines:#?}"
    );
    assert_eq!(
        failed[0]["payload"]["error"]["code"],
        "provider_unavailable"
    );
    let __pty_mark_54 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_54,
        "the primary screen with the resume line",
        |screen| !screen.alternate_screen && !screen.hide_cursor && shows(screen, "fiber resume"),
    );
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// A reply the terminal drew before Esc is still there when the person
/// scrolls back to it after the next prompt, next to the `▣ interrupted`
/// row. The screen is short and the second answer long, so the page that
/// holds the interrupted turn leaves the window and loads again from the
/// log, which keeps no deltas.
#[test]
fn journey_interrupted_turn_keeps_streamed_text_after_next_prompt() {
    let setup = Setup::new();
    // Closed turns of seven durable lines each, so the page holds 56 lines
    // when the interrupted turn starts and passes 64 by its end: the next
    // prompt then cuts the page, and the interrupted turn ends it.
    let filler = 8;
    let mut responses: Vec<Response> = (0..filler)
        .map(|i| reply(&format!("Filler {i}.")))
        .collect();
    // Three paragraphs in one delta, then a stall until cancelled.
    responses.push(stalled_with(
        "Its source\\n\\nrises in the hills\\n\\nand runs to the sea\\n\\n",
    ));
    let second: String = (1..=12)
        .map(|n| format!("Second answer {n}.\n\n"))
        .collect();
    responses.push(reply(&second));
    let server = ProviderServer::start(responses).unwrap();
    provider_full(&setup, &json!({}), &server, &json!({}));
    let mut run = Run::spawn(&setup, 120, 14, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    let __pty_mark_a = run.ready();
    let __pty_mark_b = run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    for i in 0..filler {
        let sent = run.write(format!("filler {i}\r").as_bytes());
        run.wait_screen(sent, "the filler answer", |screen| {
            shows(screen, &format!("Filler {i}."))
        });
        run.turn_finished(sent);
    }
    let __pty_mark_c = run.write(b"write about rivers\r");
    run.wait_screen(__pty_mark_c, "the running turn", |screen| {
        working_elapsed(&screen.contents)
    });
    assert!(
        server.await_partial(1, setup.deadline),
        "the stalled response reached the server"
    );
    // The three paragraphs arrive in one delta, so the last row on screen
    // means the fold holds them all; Esc would race its draw.
    run.wait_screen(__pty_mark_c, "the streamed paragraphs", |screen| {
        shows(screen, "and runs to the sea")
    });
    let __pty_mark_d = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_d, "the interrupted turn", |screen| {
        shows(screen, "▣ interrupted") && !shows(screen, "Esc to interrupt")
    });
    assert!(
        server.await_closed(1, setup.deadline),
        "the cancelled response closed"
    );
    let __pty_mark_e = run.write(b"again\r");
    run.wait_screen(__pty_mark_e, "the second answer", |screen| {
        shows(screen, "Second answer 12.")
    });
    let __pty_mark_f = run.turn_finished(__pty_mark_e);
    // The figure folds after the turn closes, so the wait for it settles the
    // tail before the first PageUp.
    let mut screen = run.wait_screen(__pty_mark_f, "the second turn closed", |screen| {
        shows(screen, "Second answer 12.")
            && shows(screen, "▣ completed")
            && !shows(screen, "Esc to interrupt")
            && ctx_size_drawn(screen)
    });
    // PageUp from the tail up to the prompt that started the interrupted
    // turn, keeping every transcript row on the way: the streamed rows sit
    // between that prompt and the interrupted row. Scrolling up only ever
    // shows older rows, so a page took effect when it shows a transcript row
    // no earlier screen did; a redraw of the status row shows none.
    let mut seen: HashSet<String> = transcript_rows(&screen).into_iter().collect();
    for _ in 0..40 {
        if seen.iter().any(|row| row.contains("write about rivers")) {
            break;
        }
        let paged = run.write(b"\x1b[5~");
        screen = run.wait_screen(paged, "an older transcript row", |next| {
            transcript_rows(next).iter().any(|row| !seen.contains(row))
        });
        seen.extend(transcript_rows(&screen));
    }
    let shown = |needle: &str| seen.iter().any(|row| row.contains(needle));
    assert!(
        shown("write about rivers"),
        "the prompt of the interrupted turn is reachable in {} rows seen",
        seen.len()
    );
    assert!(
        shown("▣ interrupted"),
        "the interrupted row stays in {} rows seen",
        seen.len()
    );
    for row in ["Its source", "rises in the hills", "and runs to the sea"] {
        assert!(
            shown(row),
            "the streamed row {row:?} stays after the next prompt, in {} rows seen",
            seen.len()
        );
    }
    let __pty_mark_g = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_g,
        "the primary screen with the resume line",
        |screen| !screen.alternate_screen && !screen.hide_cursor && shows(screen, "fiber resume"),
    );
    assert_eq!(run.wait().status.code(), Some(0));
}

/// The rows of a grid a wait returned that hold transcript text from the
/// interrupted-turn journey: the status row and the prompt box are left out.
fn transcript_rows(screen: &Grid) -> Vec<String> {
    const TEXT: [&str; 8] = [
        "filler",
        "Filler",
        "write about rivers",
        "Its source",
        "rises in the hills",
        "and runs to the sea",
        "▣ interrupted",
        "Second answer",
    ];
    // settled: callers pass the grid a wait returned.
    let rows = &screen.rows;
    rows.iter()
        .filter(|row| TEXT.iter().any(|text| row.contains(text)))
        .cloned()
        .collect()
}

/// The first cell holding `needle`, 0-based, matching cell by cell so
/// a wide cell before it changes nothing.
fn find_cell(screen: &Grid, needle: &str) -> (u16, u16) {
    let want: Vec<char> = needle.chars().collect();
    let (cols, rows) = screen.size();
    for y in 0..rows {
        for x in 0..cols {
            let mut ok = !want.is_empty();
            for (dx, want) in want.iter().enumerate() {
                let xi = x.saturating_add(u16::try_from(dx).unwrap_or(u16::MAX));
                if xi >= cols || screen.cell(xi, y).symbol != want.to_string() {
                    ok = false;
                    break;
                }
            }
            if ok {
                return (x, y);
            }
        }
    }
    panic!("{needle:?} in\n{}", screen.contents);
}

/// Standard-base64 decode for OSC 52 payloads, which the clipboard
/// always pads to a multiple of four (`docs/dependencies.md`: the
/// `base64` crate covers the terminal's copy through OSC 52).
fn decode_base64(bytes: &[u8]) -> String {
    use base64::Engine;
    assert!(bytes.len().is_multiple_of(4), "padded base64");
    String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(bytes)
            .expect("base64 payload"),
    )
    .expect("utf-8 copy")
}

#[test]
fn osc_52_example_payload_decodes() {
    assert_eq!(decode_base64(b"aGVsbG8="), "hello");
}

/// The OSC 52 copy the release emitted after `from`: the `\x1b]52;c;`
/// bytes the test's capture holds, base64-decoded to the unwrapped
/// text.
fn osc52_copy(run: &mut Run, from: Mark) -> String {
    let start = run.wait_bytes(from, b"\x1b]52;c;", "the OSC 52 copy");
    // The terminator may arrive in a later read than the prefix.
    let end = run.wait_bytes(start, b"\x07", "the BEL terminator").byte() - 1;
    decode_base64(&run.output()[start.byte()..end])
}

/// A drag across the input box's draft copies the draft's text: type,
/// drag the word, and the capture holds it unwrapped.
#[test]
fn journey_drag_input_box_copies_its_text() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Hello.")]).unwrap();
    install_picker_provider(&setup, &server);
    let mut run = Run::spawn(
        &setup,
        120,
        32,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ],
    );
    let __pty_mark_55 = run.ready();
    let __pty_mark_56 = run.wait_bytes_any(MOTION, "mouse motion enabled");
    let __pty_mark_57 = run.write(b"hello");
    // The frame drawing the typed draft settles the input box's rows
    // before the pointer goes out (`docs/testing/screens.md`,
    // "Screens").
    run.wait_screen(__pty_mark_57, "the typed draft", |screen| {
        shows(screen, "hello")
    });
    let from = run.mouse_where(
        "the input draft",
        |grid| grid.text_at("hello"),
        |from| drag_bytes(from, (from.0 + 5, from.1)),
    );
    assert_eq!(osc52_copy(&mut run, from), "hello");
}

/// A drag across a notice row copies its code: hold the provider reply
/// while switching models, then resize and copy the condition notice
/// before releasing the reply.
#[test]
fn journey_drag_notice_copies_its_text() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Hello.")]).unwrap();
    server.hold();
    install_picker_provider(&setup, &server);
    let mut run = Run::spawn(
        &setup,
        120,
        32,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ],
    );
    let __pty_mark_59 = run.ready();
    let __pty_mark_60 = run.wait_bytes_any(MOTION, "mouse motion enabled");
    let __pty_mark_61 = run.write(b"say hi\r");
    // One step is one round-trip that sends a request (`docs/loop.md`,
    // "One step"), so one held request proves the turn started.
    assert!(
        server.await_requests(1, setup.deadline),
        "the first request to reach the held provider"
    );
    run.wait_screen(__pty_mark_61, "the running turn", |screen| {
        working_elapsed(&screen.contents)
    });

    let __pty_mark_62 = run.write(b"\x0c");
    run.wait_screen(__pty_mark_62, "the open picker", |screen| {
        shows(screen, "Type to search") && shows(screen, "alpha-1")
    });
    let __pty_mark_63 = run.write(b"beta");
    run.wait_screen(__pty_mark_63, "the beta-filtered list", |screen| {
        shows(screen, "1 of 2 models") && shows(screen, "beta-2")
    });
    let __pty_mark_64 = run.write(b"\r");
    let __pty_mark_65 = run.wait_bytes(__pty_mark_64, b"\x1b[?2026l", "the switch_pending frame");
    let before_resize = run.wait_screen(
        __pty_mark_65,
        "the switch_pending notice before resize",
        |screen| {
            shows(screen, "switch_pending") && shows(screen, "beta-2 applies when this turn ends")
        },
    );
    let (before_x, before_y) = find_cell(&before_resize, "switch_pending");
    let before_row = usize::from(before_y);

    run.resize(120, 38);
    let __pty_mark_66 = run.wait_bytes(__pty_mark_65, b"\x1b[?2026l", "the resized frame");
    let resized = run.wait_screen(
        __pty_mark_66,
        "the switch_pending notice after resize",
        |screen| {
            screen.size() == (120, 38)
                && shows(screen, "switch_pending")
                && shows(screen, "beta-2 applies when this turn ends")
                && screen
                    .rows
                    .iter()
                    .position(|row| row.contains("switch_pending"))
                    .is_some_and(|row| row != before_row)
        },
    );
    let (x, y) = find_cell(&resized, "switch_pending");
    assert_ne!(
        (x, y),
        (before_x, before_y),
        "the resize moved the notice cell"
    );

    let copy_from = run.mouse_where(
        "the resized notice",
        |grid| grid.text_at("switch_pending"),
        |from| drag_bytes(from, (from.0 + 14, from.1)),
    );
    assert_eq!(osc52_copy(&mut run, copy_from), "switch_pending");
    run.wait_screen(
        __pty_mark_66,
        "the switch_pending notice after copy",
        |screen| {
            shows(screen, "switch_pending")
                && shows(screen, "beta-2 applies when this turn ends")
                && screen.size() == (120, 38)
                && screen
                    .rows
                    .iter()
                    .position(|row| row.contains("switch_pending"))
                    == Some(usize::from(y))
        },
    );

    server.release_one();
    run.wait_screen(__pty_mark_66, "the released reply", |screen| {
        shows(screen, "Hello.")
    });
    let __pty_mark_67 = run.turn_finished(__pty_mark_66);
    let __pty_mark_68 = run.write(b"\x03\x03\r");
    run.wait_screen(
        __pty_mark_68,
        "the primary screen with the resume line",
        |screen| !screen.alternate_screen && !screen.hide_cursor && shows(screen, "fiber resume"),
    );
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// A drag across a session card's name copies the name: the card
/// titles the session by its first prompt, so no turn output decides
/// the text.
#[test]
fn journey_drag_panel_card_copies_its_text() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Hello.")]).unwrap();
    install_picker_provider(&setup, &server);
    let mut run = Run::spawn(
        &setup,
        160,
        48,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ],
    );
    let __pty_mark_69 = run.ready();
    let __pty_mark_70 = run.wait_bytes_any(MOTION, "mouse motion enabled");
    let __pty_mark_71 = run.write(b"say hi\r");
    let __pty_mark_72 = run.turn_finished(__pty_mark_71);
    // Coordinates come from a grid settled after the turn: the turn's
    // end moves rows, so an earlier grid points at the wrong cells.
    run.wait_screen(__pty_mark_72, "the session card name", |screen| {
        screen
            .rows
            .iter()
            .any(|row| row.get(100..).is_some_and(|side| side.contains("say hi")))
    });
    let from = run.mouse_where(
        "the session card name",
        |grid| {
            let point = grid.text_at("say hi")?;
            assert!(point.0 >= 100, "the card name sits on the session card");
            Some(point)
        },
        |from| drag_bytes(from, (from.0 + 6, from.1)),
    );
    assert_eq!(osc52_copy(&mut run, from), "say hi");
}

/// A drag across a picker row copies the row's text: open the model
/// picker and drag its first model name.
#[test]
fn journey_drag_overlay_copies_its_text() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Hello.")]).unwrap();
    install_picker_provider(&setup, &server);
    let mut run = Run::spawn(
        &setup,
        120,
        32,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ],
    );
    let __pty_mark_73 = run.ready();
    let __pty_mark_74 = run.wait_bytes_any(MOTION, "mouse motion enabled");
    let __pty_mark_75 = run.write(b"say hi\r");
    run.wait_screen(__pty_mark_75, "the reply", |screen| shows(screen, "Hel"));
    let __pty_mark_76 = run.turn_finished(__pty_mark_75);
    let __pty_mark_77 = run.write(b"\x0c");
    // The frame drawing the picker settles its rows before the pointer
    // goes out (`docs/testing/screens.md`, "Screens"): the finished
    // turn sends nothing more, so nothing moves them after this frame.
    run.wait_screen(__pty_mark_77, "the open picker", |screen| {
        shows(screen, "Type to search") && shows(screen, "alpha-1")
    });
    let from = run.mouse_where(
        "the picker row",
        |grid| grid.text_at("alpha-1"),
        |from| drag_bytes(from, (from.0 + 7, from.1)),
    );
    assert_eq!(osc52_copy(&mut run, from), "alpha-1");
}

/// A scripted shell call behind a standing ask, like the approval
/// look's fixture: the approval panel asks, and a drag across the
/// request copies it.
fn shell_setup(command: &str) -> Setup {
    let setup = Setup::new();
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [{"tool_calls": [{"name": "shell", "arguments": {"command": command}}]}]}),
    );
    setup
}

/// The config naming the workspace script, with `extra` beside the model.
fn configure_approval(setup: &Setup, extra: serde_json::Value) {
    let mut config = json!({"model": "scripted/s.json", "hub": {"idle_exit_ms": 200}});
    if let Some(into) = config.as_object_mut()
        && let Some(from) = extra.as_object()
    {
        for (key, value) in from {
            into.insert(key.clone(), value.clone());
        }
    }
    write_json(&setup.home().join("config.json"), &config);
}

/// A standing project ask for `prefix`.
fn ask_rule(setup: &Setup, prefix: &str) {
    let key = log::project_key(&worktree::project(&setup.workspace()));
    let rule = setup.home().join("projects").join(key).join("rules");
    fs::create_dir_all(rule.parent().unwrap()).unwrap();
    fs::write(
        rule,
        format!(
            "{}\n",
            json!({"decision": "ask", "tool": "shell", "prefix": prefix})
        ),
    )
    .unwrap();
}

/// A drag across the approval panel's request copies the request: the
/// standing ask opens the panel, and the capture holds the request
/// text unwrapped.
#[test]
fn journey_drag_approval_copies_its_text() {
    let setup = shell_setup("cargo mutants -p hub");
    configure_approval(&setup, json!({}));
    ask_rule(&setup, "cargo");
    let mut run = Run::spawn(&setup, 160, 48, &[], &TRUECOLOUR);
    let __pty_mark_79 = run.ready();
    let __pty_mark_80 = run.wait_bytes_any(MOTION, "mouse motion enabled");
    let __pty_mark_81 = run.write(b"run it\r");
    // The waiting title proves the turn waits on a person before the
    // pointer goes out (`docs/testing/screens.md`, "Screens"): nothing
    // streams while it waits, so the panel's rows hold still.
    let __pty_mark_82 = run.wait_bytes(__pty_mark_81, WAITING_TITLE, "the waiting turn");
    run.wait_screen(__pty_mark_82, "the approval panel", |grid| {
        grid.contents.contains("Approval 1 of 1 · run it")
    });
    let from = run.mouse_where(
        "the approval row",
        |grid| grid.text_at("run it"),
        |from| drag_bytes(from, (from.0 + 6, from.1)),
    );
    assert_eq!(osc52_copy(&mut run, from), "run it");
}

/// What the summary run's model answers, and so what the new session's
/// `rewind.summary` carries.
const REWIND_SUMMARY: &str = "Tried the cache fix and reverted it.";

/// The Rewind view's title and button begin with the same label; the
/// Session card may share the button's row and add text after it.
fn last_row_cell(screen: &Grid, text: &str) -> Option<(u16, u16)> {
    // settled: the click helper runs this on the frame its report acts on.
    let (y, row) = screen
        .rows
        .iter()
        .enumerate()
        .rfind(|(_, row)| row.trim_start().starts_with(text))?;
    let x = row.find(text)?;
    Some((
        u16::try_from(row[..x].chars().count()).ok()?,
        u16::try_from(y).ok()?,
    ))
}

/// Runs a turn, then rewinds to its start in the Rewind view, with the summary
/// box ticked when `summarise`. `args` are the terminal's launch flags. The
/// model answers the turn and, with the box ticked, the summary. Returns the
/// rewound session's id, the running terminal and the mark of the click that
/// sent the rewind.
fn rewound_session(
    setup: &Setup,
    env: &[(&str, &str)],
    summarise: bool,
    args: &[&str],
) -> (String, Run, Mark) {
    let mut run = Run::spawn(setup, 120, 32, args, env);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    run.wait_bytes_any(KITTY_PUSH, "kitty keyboard flags pushed");
    // Mouse reporting is on once the terminal has written its enable
    // sequence: the pointer goes out only after it
    // (`docs/testing/screens.md`, "Screens").
    run.wait_bytes_any(MOTION, "mouse motion enabled");
    let prompt = run.write(b"say hi\r");
    run.wait_screen(prompt, "the answer", |screen| shows(screen, "Hi there."));
    run.turn_finished(prompt);
    let old = only_session(setup);
    let open = run.write(b"/rewind\r");
    // The view's rows come from the `history` answer, which holds this
    // one session's whole log: no older segment follows it, since the
    // session has no `forked_from` (`docs/invocation.md`, `history`). The
    // turn row is that answer's effect, so the rows stay put under the
    // pointer once the frame drawing it is out. The answer is ephemeral, so
    // no log line carries it: the signal is the frame drawing the row
    // (`docs/testing/screens.md`, "Screens").
    run.wait_screen(open, "the Rewind view with its turn", |screen| {
        shows(screen, "before: say hi") && shows(screen, "[ ] Summarise the path after the point")
    });
    if summarise {
        let ticked = run.click_where("the summary box", |grid| {
            grid.text_at("[ ] Summarise the path after the point")
        });
        run.wait_screen(ticked, "the ticked summary box", |screen| {
            shows(screen, "[x] Summarise the path after the point")
        });
    }
    let sent = run.click_where("the Rewind button", |grid| last_row_cell(grid, "Rewind"));
    // The new session's first line is drawn once the terminal switches to
    // it; the ⟲ line names it.
    run.wait_screen(sent, "the rewound session's ⟲ line", |screen| {
        shows(screen, "⟲") && shows(screen, "nothing restored")
    });
    let dir = support::session_dir(setup, &old);
    let sessions = dir.parent().unwrap();
    let mut others: Vec<String> = fs::read_dir(sessions)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|id| *id != old)
        .collect();
    // One session per rewind: it "starts a new session" (`docs/events.md`,
    // "Rewind").
    assert_eq!(others.len(), 1, "the rewind made one session: {others:?}");
    (others.pop().unwrap(), run, sent)
}

/// Quits the terminal and waits for it to exit.
fn quit_terminal(mut run: Run) {
    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the primary screen with the resume line", |screen| {
        !screen.alternate_screen && !screen.hide_cursor && shows(screen, "fiber resume")
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

/// Through the real terminal: a rewind that asked for a summary draws
/// `▸ summary` on its ⟲ line, closed. A click or Enter on the focused line
/// opens the text under it and the same action closes it; reopening the
/// session from its log draws the same closed block.
#[test]
fn rewind_summary_opens_and_closes_under_the_rewind_line() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Hi there."), reply(REWIND_SUMMARY)]).unwrap();
    provider_full(&setup, &json!({}), &server, &json!({}));
    let env = [("FIBER_TEST_FAKE_KEY", "sk-test")];
    let (new, mut run, sent) = rewound_session(&setup, &env, true, &[]);
    // The summary is part of the new session's one ⟲ line, so the frame that
    // draws the control holds its final row; the pointer goes out after it.
    let drawn = run.wait_screen(
        sent,
        "the closed summary control on the ⟲ line",
        |screen| shows(screen, "▸ summary"),
    );
    assert!(
        !shows(&drawn, REWIND_SUMMARY),
        "closed by default:\n{}",
        // settled: wait_screen returned the frame it matched.
        drawn.contents
    );
    // The ⟲ line is the new session's last transcript line until a prompt:
    // "It never starts a turn" (`docs/events.md`, "Rewind"), so the drawn
    // control stays put under the pointer, which mouse reporting (waited
    // for in `rewound_session`) has been on for since before the rewind
    // (`docs/testing/screens.md`, "Screens").
    // A click opens it and a second click closes it.
    let clicked = run.click_where("the summary control", |grid| grid.text_at("▸ summary"));
    run.wait_screen(clicked, "the opened summary", |screen| {
        shows(screen, REWIND_SUMMARY) && shows(screen, "▾ summary")
    });
    let clicked = run.click_where("the summary control", |grid| grid.text_at("▾ summary"));
    run.wait_screen(clicked, "the closed summary", |screen| {
        !shows(screen, REWIND_SUMMARY) && shows(screen, "▸ summary")
    });
    // Shift+Tab focuses the newest item, the ⟲ line; Enter opens, Enter
    // closes.
    run.write(b"\x1b[Z");
    let entered = run.write(b"\r");
    run.wait_screen(entered, "the summary opened by Enter", |screen| {
        shows(screen, REWIND_SUMMARY) && shows(screen, "▾ summary")
    });
    let entered = run.write(b"\r");
    run.wait_screen(entered, "the summary closed by Enter", |screen| {
        !shows(screen, REWIND_SUMMARY) && shows(screen, "▸ summary")
    });
    quit_terminal(run);
    // Reopened from the log: closed, and a click opens it.
    let mut run = Run::spawn(&setup, 120, 32, &["resume", &new], &env);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    // The log's last line is the ⟲ line: its frame is the replay's last. The
    // ⟲ line may draw in the first frame, so the wait takes no mark.
    let reopened = run.wait_screen_any("the reopened ⟲ line", |screen| {
        shows(screen, "⟲") && shows(screen, "▸ summary")
    });
    assert!(
        !shows(&reopened, REWIND_SUMMARY),
        "closed on reopen:\n{}",
        // settled: wait_screen returned the frame it matched.
        reopened.contents
    );
    // The resumed session only replays its log and runs nothing, so the
    // ⟲ line's row is final once drawn; the new process enables mouse
    // reporting before the click goes out.
    run.wait_bytes_any(MOTION, "mouse motion enabled");
    let clicked = run.click_where("the summary control", |grid| grid.text_at("▸ summary"));
    run.wait_screen(clicked, "the reopened summary opened", |screen| {
        shows(screen, REWIND_SUMMARY) && shows(screen, "▾ summary")
    });
    quit_terminal(run);
    // Display only: the model was asked twice. The turn's reply has no tool
    // call, so it ends the turn after one step (`docs/loop.md`, "One step"),
    // and the summary is a turn of its own with one step (`docs/events.md`,
    // "Rewind"). Opening and closing the summary asks it nothing more.
    assert_eq!(server.requests().len(), 2);
}

/// Through the real terminal: a rewind with no summary draws no
/// `▸ summary`, live and after reopening the session from its log.
#[test]
fn rewind_summary_is_absent_when_the_rewind_asked_for_none() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Hi there.")]).unwrap();
    provider_full(&setup, &json!({}), &server, &json!({}));
    let env = [("FIBER_TEST_FAKE_KEY", "sk-test")];
    let (new, mut run, _) = rewound_session(&setup, &env, false, &[]);
    // The rewound session stays on screen awaiting its prompt: a typed key
    // lands in its box after the session's first frames have settled, with
    // the ⟲ line still drawn, and Home has not taken over.
    let typed = run.write(b"z");
    let live = run.wait_screen(typed, "the key in the rewound session's box", |screen| {
        shows(screen, "⟲") && shows(screen, "› z")
    });
    assert!(
        !shows(&live, "▸ summary"),
        "no summary control:\n{}",
        // settled: wait_screen returned the frame it matched.
        live.contents
    );
    // Backspace empties the box, so the quit's first Ctrl+C is not spent
    // clearing the draft.
    let erased = run.write(b"\x7f");
    run.wait_screen(erased, "the emptied box", |screen| {
        shows(screen, "⟲") && !shows(screen, "› z")
    });
    quit_terminal(run);
    let mut run = Run::spawn(&setup, 120, 32, &["resume", &new], &env);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    let ready = run.ready();
    let reopened = run.wait_screen(ready, "the reopened ⟲ line", |screen| {
        shows(screen, "⟲") && shows(screen, "nothing restored")
    });
    assert!(
        !shows(&reopened, "▸ summary"),
        "no summary control:\n{}",
        // settled: wait_screen returned the frame it matched.
        reopened.contents
    );
    quit_terminal(run);
}

fn parent_session_id(setup: &Setup, child: &str) -> String {
    let path = support::session_dir(setup, child).join("events.jsonl");
    support::complete_lines(&fs::read_to_string(path).unwrap())
        .iter()
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line["payload"]["forked_from"]["session_id"].as_str())
        .unwrap()
        .to_owned()
}

const REAL_YOLO_CHILD_ORDER_DOC: &str = r#"`docs/events.md`, "`reviewer_disabled`": A new session writes it after `session_started` and before its first `preamble_built`."#;

fn permission_mode_drawn(screen: &Grid, mode: &str) -> bool {
    shows(screen, "Session status")
        // settled: every caller is a wait_screen predicate
        && screen.rows.iter().filter(|row| row.contains(mode)).count() == 2
}

/// Whether the status row and Session status card show the same model and
/// thinking (`docs/tui.md`, "The input box"; `docs/tui.md`, "The panel").
fn model_thinking_drawn(screen: &Grid, model: &str, thinking: &str) -> bool {
    // settled: callers pass a frame returned by or matched in wait_screen.
    let rows = &screen.rows;
    rows.iter()
        .filter(|row| row.contains(model) && row.contains(thinking))
        .count()
        == 2
}

/// The attached session's own token figures, in its panel
/// (`docs/tui.md`, "The panel").
fn token_figures_drawn(screen: &Grid, figures: &str) -> bool {
    // settled: every caller is a wait_screen predicate
    screen.rows.iter().any(|row| {
        row.trim_end()
            .strip_suffix(figures)
            .is_some_and(|label| label.trim_end().ends_with("tokens in / out"))
    })
}

fn show_session_panel(setup: &Setup) {
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["tui"] = json!({"rail": {"shown": false}, "panel": {"cards": ["session"]}});
    write_json(&path, &config);
}

fn has_real_yolo_child_start(lines: &[Value], parent: &str) -> bool {
    lines.iter().any(|line| {
        line["kind"] == "session_started" && line["payload"]["forked_from"]["session_id"] == parent
    }) && lines.iter().any(|line| line["kind"] == "reviewer_disabled")
        && lines.iter().any(|line| line["kind"] == "preamble_built")
        && lines
            .iter()
            .any(|line| line["kind"] == "fiber_started" && line["payload"]["resumed"] == false)
}

fn wait_for_real_yolo_child_start(setup: &Setup, id: &str, parent: &str) -> Vec<Value> {
    let path = support::session_dir(setup, id).join("events.jsonl");
    let parent = parent.to_owned();
    let what = format!("{id}'s forked-child startup events");
    fakes::wait_until(&what, setup.deadline.start_wait(), {
        let path = path.clone();
        let parent = parent.clone();
        move || {
            fs::read_to_string(&path).ok().is_some_and(|text| {
                has_real_yolo_child_start(&support::complete_lines(&text), &parent)
            })
        }
    });
    let lines = support::complete_lines(&fs::read_to_string(path).unwrap());
    assert!(has_real_yolo_child_start(&lines, &parent), "{lines:#?}");
    fakes::event_kinds::assert_order(
        &lines,
        ("session_started", "reviewer_disabled"),
        fakes::event_kinds::Relation::After,
        REAL_YOLO_CHILD_ORDER_DOC,
    );
    fakes::event_kinds::assert_order(
        &lines,
        ("reviewer_disabled", "preamble_built"),
        fakes::event_kinds::Relation::After,
        REAL_YOLO_CHILD_ORDER_DOC,
    );
    lines
}

fn fork_child_id(setup: &Setup, parent: &str) -> String {
    let path = support::session_dir(setup, parent).join("events.jsonl");
    let what = format!("{parent}'s rewound line");
    fakes::wait_until(&what, setup.deadline.start_wait(), {
        let path = path.clone();
        move || {
            fs::read_to_string(&path).ok().is_some_and(|text| {
                support::complete_lines(&text).iter().any(|line| {
                    line["kind"] == "rewound"
                        && line["payload"]["new_session_id"].as_str().is_some()
                })
            })
        }
    });
    let lines = support::complete_lines(&fs::read_to_string(path).unwrap());
    lines
        .iter()
        .find(|line| line["kind"] == "rewound")
        .and_then(|line| line["payload"]["new_session_id"].as_str())
        .expect("the parent's rewound line names the forked child")
        .to_owned()
}

#[test]
fn journey_yolo_rewind_child_keeps_mode_model_and_thinking_in_both_locations() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Hi there."), reply("After rewind.")]).unwrap();
    provider_full(
        &setup,
        &json!({"thinking_levels": ["low", "medium", "high"], "thinking_default": "high"}),
        &server,
        &json!({}),
    );
    show_session_panel(&setup);
    let env = [("FIBER_TEST_FAKE_KEY", "sk-test")];
    let (child, mut run, sent) = rewound_session(&setup, &env, false, &["--yolo"]);
    let parent = parent_session_id(&setup, &child);
    wait_for_real_yolo_child_start(&setup, &child, &parent);
    let opened = run.wait_screen(sent, "the yolo rewind child on screen", |screen| {
        shows(screen, "⟲")
            && permission_mode_drawn(screen, "yolo")
            && model_thinking_drawn(screen, "fake/m", "high")
            && token_figures_drawn(screen, "0 / 0")
    });
    assert!(
        permission_mode_drawn(&opened, "yolo"),
        "status bar and Session card must show yolo:\n{}",
        // settled: wait_screen returned the frame it matched.
        opened.contents
    );
    assert!(
        model_thinking_drawn(&opened, "fake/m", "high"),
        "status bar and Session card must show fake/m with high thinking:\n{}",
        // settled: wait_screen returned the frame it matched.
        opened.contents
    );

    let prompt = run.write(b"after rewind\r");
    let answer = run.wait_screen(
        prompt,
        "the first rewind-child answer in yolo mode",
        |screen| {
            shows(screen, "After rewind.")
                && permission_mode_drawn(screen, "yolo")
                && model_thinking_drawn(screen, "fake/m", "high")
        },
    );
    assert!(
        model_thinking_drawn(&answer, "fake/m", "high"),
        "the answered child still shows fake/m with high thinking:\n{}",
        // settled: wait_screen returned the frame it matched.
        answer.contents
    );
    run.turn_finished(prompt);
    quit_terminal(run);
    assert_eq!(
        server.requests().len(),
        2,
        "the parent and rewind child each ran one turn (`docs/loop.md`, \"One step\"; `docs/events.md`, \"Rewind\")"
    );
}

#[test]
fn journey_yolo_fork_child_keeps_mode_after_command_and_resume() {
    let setup = Setup::new();
    let server = ProviderServer::start([reply("Parent answer."), reply("Child answer.")]).unwrap();
    provider_full(
        &setup,
        &json!({"thinking_levels": ["low", "medium", "high"], "thinking_default": "high"}),
        &server,
        &json!({}),
    );
    show_session_panel(&setup);
    let env = [("FIBER_TEST_FAKE_KEY", "sk-test")];
    let mut run = Run::spawn(&setup, 120, 32, &["--yolo"], &env);
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();

    let parent_prompt = run.write(b"parent prompt\r");
    run.wait_screen(parent_prompt, "the yolo parent answer", |screen| {
        shows(screen, "Parent answer.")
            && permission_mode_drawn(screen, "yolo")
            && model_thinking_drawn(screen, "fake/m", "high")
            && token_figures_drawn(screen, "10 / 3")
    });
    run.turn_finished(parent_prompt);
    let parent = only_session(&setup);

    let fork = run.write(b"/fork\r");
    let child = fork_child_id(&setup, &parent);
    wait_for_real_yolo_child_start(&setup, &child, &parent);
    // The parent draws the ⟲ line and "yolo" too. Only the child shows zero
    // tokens: the wait above saw the parent's finished turn at 10 / 3.
    // debt: typing waits until the child is on screen, because a prompt sent
    // sooner runs in the parent; #6450 removes the need for the wait.
    run.wait_screen(fork, "the forked child's yolo mode", |screen| {
        shows(screen, "⟲")
            && permission_mode_drawn(screen, "yolo")
            && model_thinking_drawn(screen, "fake/m", "high")
            && token_figures_drawn(screen, "0 / 0")
    });

    let child_prompt = run.write(b"child command\r");
    run.wait_screen(
        child_prompt,
        "the first child answer in yolo mode",
        |screen| {
            shows(screen, "Child answer.")
                && permission_mode_drawn(screen, "yolo")
                && model_thinking_drawn(screen, "fake/m", "high")
        },
    );
    run.turn_finished(child_prompt);

    run.write(b"/close\r");
    until_hub_exits(
        setup.deadline,
        &setup.session_socket(&child),
        Path::new(""),
        "the forked child to end",
    );
    let ended = run.write(b"\x03\x03\r");
    run.wait_screen(ended, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));

    let mut resumed = Run::spawn(&setup, 120, 32, &["resume", &child], &env);
    resumed.wait_screen_any("the resumed session's first frame", |screen| {
        shows(screen, "›")
    });
    let resumed_mark = resumed.ready();
    resumed.wait_screen(
        resumed_mark,
        "the resumed fork child's yolo mode",
        |screen| {
            permission_mode_drawn(screen, "yolo")
                && model_thinking_drawn(screen, "fake/m", "high")
                && shows(screen, "Child answer.")
        },
    );
    quit_terminal(resumed);
    assert_eq!(
        server.requests().len(),
        2,
        "the parent and child each ran one turn"
    );
}
