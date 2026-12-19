//! Binary-level tests of the model picker's keys (`docs/tui.md`, "Swapped
//! views"): the real binary on a 120x32 pseudo-terminal opens the picker,
//! filters as it types, and Ctrl+S chooses for this session only, saving
//! nothing to the global config (`docs/testing.md`, "Levels").
//!
//! The waits read the shared driver's grid, and every assertion reads the
//! run's grid after its wait returns: the grid's text and rows.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::collections::VecDeque;
use std::fs;
use std::sync::{Arc, Mutex};

use fakes::{ProviderServer, Request as ProviderRequest, Response as ProviderResponse};
use serde_json::{Value, json};
use support::Setup;
use support::pty::{Colour, Grid, Mark, Run};

type ProviderTranscript = Arc<Mutex<Vec<ProviderReadRecord>>>;

#[derive(Debug)]
struct ProviderReadRecord {
    request: ProviderRequest,
    response: ProviderResponse,
    completed: bool,
}

/// Starts a responder that records each credential-safe request and the
/// exact response it returns, without calling back into the server.
fn recorded_provider_server(
    responder: impl Fn(&ProviderRequest) -> ProviderResponse + Send + Sync + 'static,
) -> std::io::Result<(ProviderServer, ProviderTranscript)> {
    let transcript = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&transcript);
    let server = ProviderServer::start_responding(move |request| {
        let response = responder(request);
        if request.path.contains("models") || request.path.contains("entry") {
            recorded.lock().unwrap().push(ProviderReadRecord {
                request: request.clone(),
                response: response.clone(),
                completed: false,
            });
        }
        response
    })?;
    Ok((server, transcript))
}

/// Starts a one-response-per-request script and records its selected replies.
/// Requests after the script ends retain ProviderServer::start's 500 fallback.
fn scripted_provider_server(
    responses: impl IntoIterator<Item = ProviderResponse>,
) -> std::io::Result<(ProviderServer, ProviderTranscript)> {
    let responses = Arc::new(Mutex::new(VecDeque::from_iter(responses)));
    let scripted = Arc::clone(&responses);
    recorded_provider_server(move |_| {
        scripted.lock().unwrap().pop_front().unwrap_or_else(|| {
            ProviderResponse::status(
                500,
                r#"{"error":"fakes: no scripted response left for this request"}"#,
            )
        })
    })
}

/// Model-list request/reply records only; completion comes from models_read_done.
fn provider_server_diagnostics(transcript: &ProviderTranscript) -> String {
    let reads: Vec<_> = transcript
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
    format!("model-list requests and responses: {reads:#?}")
}

fn models_read_done_diagnostic(setup: &Setup) -> String {
    let report = super::model_picker_name::tui_stage_diagnostics(setup);
    let matching: Vec<_> = report
        .lines()
        .filter(|line| line.contains("\"code\":\"models_read_done\""))
        .collect();
    format!(
        "models_read_done records: {matching:?}; completed: {}",
        !matching.is_empty()
    )
}

/// Installs a provider `fake` with the models `alpha`, `beta` and `gamma`
/// on `openai-responses` at the fake server, reading its key from
/// `FIBER_TEST_FAKE_KEY`, and makes `fake/alpha` the configured model.
/// `alpha` declares the thinking levels `low` and `high`, so the
/// thinking chip opens the picker on its level chips (`docs/tui.md`,
/// "Home").
fn install_picker_provider(setup: &Setup, server: &ProviderServer, debug_diagnostics: bool) {
    let source = setup.root.path().join("src");
    support::write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    let models: Vec<Value> = ["alpha", "beta", "gamma"]
        .iter()
        .map(|id| {
            let mut model = json!({"id": id, "protocol": "openai-responses",
                   "base_url": format!("{}/v1", server.url()),
                   "context_window": 100000});
            if *id == "alpha" {
                model["thinking_levels"] = json!(["low", "high"]);
                model["thinking_default"] = json!("low");
            }
            model
        })
        .collect();
    support::write_json(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": models,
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
    let mut config = json!({"model": "fake/alpha", "hub": {"idle_exit_ms": 200}});
    if debug_diagnostics {
        config["diagnostics"] = json!({"level": "debug"});
    }
    support::write_json(&setup.home().join("config.json"), &config);
}

/// Whether any grid row holds `needle`.
fn shows(screen: &Grid, needle: &str) -> bool {
    screen.rows.iter().any(|row| row.contains(needle))
}

/// Waits for the open picker to show its answered catalogue with
/// `gamma`: the filter row drawn, `gamma` present and the `Reading
/// the model lists` stall text gone. It reports through the shared
/// `wait_screen_reporting` helper: on expiry the panic names the
/// catalogue stage and carries the grid plus the session log, so the
/// next sighting of the stall says whether the picker opened and
/// whether a switch already landed. Returns the matched grid, so a
/// caller asserts on the frame the wait settled.
#[track_caller]
fn wait_picker_catalogue(
    run: &mut Run,
    after: Mark,
    setup: &Setup,
    transcript: &ProviderTranscript,
) -> Grid {
    run.wait_screen_reporting(
        after,
        "the picker catalogue with gamma",
        |screen| {
            shows(screen, "Type to search")
                && shows(screen, "gamma")
                && !shows(screen, "Reading the model lists")
        },
        || {
            format!(
                "{}; {}",
                models_read_done_diagnostic(setup),
                provider_server_diagnostics(transcript)
            )
        },
    )
}

#[test]
fn ctrl_s_chooses_the_filtered_model_for_this_session_only() {
    let setup = Setup::new();
    let (server, transcript) = scripted_provider_server([support::hello()]).unwrap();
    install_picker_provider(&setup, &server, true);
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
    // The end of the first frame proves the input reader runs before
    // the prompt goes out; the reply stays drawn, so the grid check
    // before the finished title is order-free.
    run.ready();
    let reply_mark = run.write(b"say hi\r");
    run.wait_screen_reporting(
        reply_mark,
        "the reply",
        |screen| shows(screen, "Hel"),
        || {
            format!(
                "{}; {}",
                models_read_done_diagnostic(&setup),
                provider_server_diagnostics(&transcript)
            )
        },
    );
    run.turn_finished(reply_mark);
    let saved = fs::read(setup.home().join("config.json")).unwrap();
    // Ctrl+L opens the picker: the open wait names the picker frame
    // and the catalogue wait names its answered models, so a stall
    // says whether the picker never opened or the catalogue never
    // answered. The open picker draws from the terminal's own view
    // once the turn closed, so the finished turn above proves the key
    // is taken.
    let picker_mark = run.write(b"\x0c");
    run.wait_screen_reporting(
        picker_mark,
        "the open picker",
        |screen| shows(screen, "Type to search"),
        || models_read_done_diagnostic(&setup),
    );
    let opened_grid = wait_picker_catalogue(&mut run, picker_mark, &setup, &transcript);
    for record in transcript.lock().unwrap().iter_mut() {
        record.completed = true;
    }
    let opened = opened_grid.rows.clone();
    assert!(
        opened.iter().any(|row| row.contains("Type to search")),
        "the picker shows its filter: {opened:?}"
    );
    // Typing narrows the list to `beta`: the count names one row of the
    // three installed models, and `gamma` drops out. The open picker's
    // catalogue above proves the filter is taken.
    let filtered_mark = run.write(b"bet");
    let filtered_grid = run.wait_screen(filtered_mark, "the filtered list", |screen| {
        shows(screen, "1 of 3 models") && !shows(screen, "gamma")
    });
    let filtered = filtered_grid.rows.clone();
    assert!(
        filtered.iter().any(|row| row.contains("1 of 3 models")),
        "the count names one of three: {filtered:?}"
    );
    assert!(
        filtered.iter().all(|row| !row.contains("gamma")),
        "gamma dropped out: {filtered:?}"
    );
    // Ctrl+S chooses at once for this session only: the picker closes and
    // the panel names the session's new model. The filtered list above
    // proves the choice is taken.
    let switched_mark = run.write(b"\x13");
    let switched_grid = run.wait_screen(switched_mark, "the session on fake/beta", |screen| {
        shows(screen, "fake/beta") && !shows(screen, "Type to search")
    });
    let switched = switched_grid.rows.clone();
    assert!(
        switched.iter().any(|row| row.contains("fake/beta")),
        "the panel names the session model: {switched:?}"
    );
    // The session's log holds the switch, from the driver.
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
    let dirs: Vec<_> = fs::read_dir(&sessions)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(dirs.len(), 1, "one session ran: {dirs:?}");
    let log = fs::read_to_string(dirs[0].join("events.jsonl")).unwrap();
    let changed: Vec<Value> = support::complete_lines(&log)
        .into_iter()
        .filter(|line| line["kind"] == "model_changed")
        .collect();
    assert_eq!(changed.len(), 1, "one switch: {changed:?}");
    assert_eq!(changed[0]["payload"]["after"]["model"], "fake/beta");
    assert_eq!(changed[0]["payload"]["source"], "driver");
    // Nothing reached the global config: byte for byte, and no `models`.
    assert_eq!(fs::read(setup.home().join("config.json")).unwrap(), saved);
    let config: Value =
        serde_json::from_slice(&fs::read(setup.home().join("config.json")).unwrap()).unwrap();
    assert!(config.get("models").is_none(), "no level saved: {config}");
    // Quitting is taken in any state; the session-on-beta grid above
    // proves the terminal drew before the quit goes out.
    let quit_mark = run.write(b"\x03\x03\r");
    run.wait_screen(quit_mark, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// Spawns home at 120x32 with the picker provider installed and `env`
/// in the child's environment: the fake server answers no turn, since
/// no prompt goes out. Returns the run once the first frame drew and
/// the chip row names the configured model and the default level, so
/// a click never lands before its target draws. The exact strings are
/// final at launch (`home.launch` in `crates/tui/src/app/home.rs`):
/// a local home owes no hub chip read, so nothing in the background
/// moves the row after the first frame.
#[track_caller]
fn home_run(setup: &Setup, env: &[(&str, &str)]) -> Run {
    let mut full = vec![("FIBER_TEST_FAKE_KEY", "sk-test")];
    full.extend(env.iter().copied());
    let mut run = Run::spawn(setup, 120, 32, &[], &full);
    let _ready_mark = run.ready();
    run.wait_screen_any("home with its chips", |screen| {
        shows(screen, "[fake/alpha]") && shows(screen, "[thinking: default]")
    });
    run
}

/// The chip's origin on `screen`: the cell just inside `needle`'s
/// opening bracket, or `None` while the needle is absent or past the
/// row's end. The coordinates come from the drawn grid, never from a
/// hard-coded column, so the centred box may sit anywhere.
fn chip_origin(screen: &Grid, needle: &str) -> Option<(u16, u16)> {
    let y = u16::try_from(screen.rows.iter().position(|row| row.contains(needle))?).ok()?;
    let symbols: Vec<String> = needle.chars().map(|ch| ch.to_string()).collect();
    let len = u16::try_from(symbols.len()).ok()?;
    let (cols, _) = screen.size();
    let x = (0..=cols.saturating_sub(len)).find(|x| {
        symbols.iter().enumerate().all(|(dx, symbol)| {
            let Ok(dx) = u16::try_from(dx) else {
                return false;
            };
            screen.cell(x.saturating_add(dx), y).symbol == *symbol
        })
    })?;
    Some((x + 1, y))
}

/// The chip row's cell just inside `needle`'s opening bracket on
/// `screen`.
#[track_caller]
fn chip_cell(screen: &Grid, needle: &str) -> (u16, u16) {
    chip_origin(screen, needle).unwrap_or_else(|| panic!("no chip {needle} in {:?}", screen.rows))
}

/// Clicks the cell at `(x, y)`: an SGR press then its release on the
/// same cell, the pair the rail's click test sends.
fn click(run: &mut Run, x: u16, y: u16) -> Mark {
    run.write(format!("\x1b[<0;{};{}M\x1b[<0;{};{}m", x + 1, y + 1, x + 1, y + 1).as_bytes())
}

/// Parks the pointer on the cell at `(x, y)`: an SGR motion report
/// with no button, as the look hover test sends.
fn hover(run: &mut Run, x: u16, y: u16) -> Mark {
    run.write(format!("\x1b[<35;{};{}M", x + 1, y + 1).as_bytes())
}

/// Whether the picker draws its open catalogue: the filter row and a
/// model row from the installed list.
fn picker_open(screen: &Grid) -> bool {
    shows(screen, "Type to search") && shows(screen, "gamma")
}

/// Whether the picker's focused row is the current model's level
/// chips: the `alpha` row carries the focus gutter and the current
/// mark, and the row under it names the `thinking` levels only a
/// level row draws.
fn thinking_focused(screen: &Grid) -> bool {
    let Some(y) = screen.rows.iter().position(|row| {
        row.contains("alpha") && row.contains("\u{203a}") && row.contains("current")
    }) else {
        return false;
    };
    screen
        .rows
        .get(y + 1)
        .is_some_and(|row| row.contains("thinking") && row.contains("low") && row.contains("high"))
}

/// Closes the open picker with Esc and quits home: the Esc wait proves
/// the picker closed before the quit goes out, and the primary screen
/// proves the quit.
#[track_caller]
fn close_and_quit(mut run: Run) {
    let escape_mark = run.write(b"\x1b[27u");
    run.wait_screen(escape_mark, "home again", |screen| {
        !shows(screen, "Type to search") && shows(screen, "[fake/alpha]")
    });
    let quit_mark = run.write(b"\x03\x03");
    run.wait_screen(quit_mark, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn clicking_the_model_chip_opens_the_model_picker() {
    let setup = Setup::new();
    let server = ProviderServer::start([support::hello()]).unwrap();
    install_picker_provider(&setup, &server, false);
    let mut run = home_run(&setup, &[("TERM", "xterm-256color")]);
    // The home grid above proves the chip drew before the click.
    let (x, y) = chip_cell(&run.screen(), "[fake/alpha]"); // settled: case 1 run.ready() + home with its chips
    let click_mark = click(&mut run, x, y);
    run.wait_screen(
        click_mark,
        "the open picker with its catalogue",
        picker_open,
    );
    close_and_quit(run);
}

#[test]
fn choosing_a_thinking_level_survives_a_terminal_restart() {
    let setup = Setup::new();
    let (server, transcript) = scripted_provider_server([support::hello()]).unwrap();
    install_picker_provider(&setup, &server, false);
    let mut run = home_run(&setup, &[("TERM", "xterm-256color")]);
    // The home grid above proves the chip drew before the click.
    // A thinking click falls back to an ordinary choose while the
    // cached model lists have not answered (`open_thinking`), and the
    // fallback draws exactly like the thinking open, so the first
    // open warms the lists: it waits for the catalogue, then closes.
    // Esc closes at once with no query typed.
    let (x0, y0) = chip_cell(&run.screen(), "[fake/alpha]"); // settled: case 1 run.ready() + home with its chips
    let click_mark = click(&mut run, x0, y0);
    run.wait_screen_reporting(
        click_mark,
        "the open picker with its catalogue",
        picker_open,
        || {
            format!(
                "{}; {}",
                models_read_done_diagnostic(&setup),
                provider_server_diagnostics(&transcript)
            )
        },
    );
    let escape_mark = run.write(b"\x1b[27u");
    let home = run.wait_screen(escape_mark, "home again", |screen| {
        !shows(screen, "Type to search") && shows(screen, "[fake/alpha]")
    });
    // The lists now name alpha, so this click opens on its level
    // chips in Thinking mode, not the fallback choose. The focused
    // row alone cannot tell the two apart: both land on the current
    // model with its level chips drawn, so Enter chooses at once
    // with no chip move. A thinking open starts the current row
    // touched (`model_picker::open`), saving only the default
    // level; an ordinary choose would save only the model and write
    // no level, failing the config read below.
    let (x, y) = chip_cell(&home, "[thinking:"); // settled: case 1 run.ready() + home again (exact text per home with its chips)
    let click_mark = click(&mut run, x, y);
    run.wait_screen(click_mark, "the picker on alpha's level chips", |screen| {
        picker_open(screen) && thinking_focused(screen)
    });
    let enter_mark = run.write(b"\r");
    run.wait_screen(enter_mark, "home with the saved level", |screen| {
        !shows(screen, "Type to search")
            && shows(screen, "[fake/alpha]")
            && shows(screen, "[thinking: low]")
    });
    let config: Value =
        serde_json::from_slice(&fs::read(setup.home().join("config.json")).unwrap()).unwrap();
    assert_eq!(
        config["model"], "fake/alpha",
        "the model is untouched: {config}"
    );
    assert_eq!(
        config["models"]["fake/alpha"]["thinking"], "low",
        "only the level saved: {config}"
    );
    // The picker already closed on Enter, so the quit goes out at once.
    let quit_mark = run.write(b"\x03\x03");
    run.wait_screen(quit_mark, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));

    let mut restarted = Run::spawn(
        &setup,
        120,
        32,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_FAKE_KEY", "sk-test"),
        ],
    );
    let ready_mark = restarted.ready();
    let home = restarted.wait_screen(ready_mark, "home after restart", |screen| {
        shows(screen, "[fake/alpha]") && shows(screen, "[thinking: low]")
    });
    assert!(
        shows(&home, "[thinking: low]"),
        "the saved model thinking level appears after restart: {:?}",
        home.rows // settled: home wait checked both chips; no input since
    );
    let quit_mark = restarted.write(b"\x03\x03");
    restarted.wait_screen(quit_mark, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = restarted.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn an_unset_host_notice_shows_model_unconfigured_not_model_invalid() {
    let setup = Setup::new();
    // A provider whose model's `base_url` names the `workspace`
    // placeholder, which declares no environment variable and whose
    // setting value is not a host, so the terminal's own read leaves
    // the model out with a per-model `model_unconfigured` notice
    // naming the model and the setting: the positive control for the
    // valueless placeholder's launch silence.
    let source = setup.root.path().join("src");
    support::write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": ["https://{workspace}/v1"]}}),
    );
    support::write_json(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "placeholders": {"workspace": {}},
            "models": [{"id": "alpha", "protocol": "openai-responses",
                        "base_url": "https://{workspace}/v1", "context_window": 100000}],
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
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/alpha", "hub": {"idle_exit_ms": 200}}),
    );
    // The setting value is not a host, so the fill leaves the model
    // out per model rather than grouping it.
    support::write_json(
        &setup.home().join("config/fake.json"),
        &json!({"workspace": "x/y"}),
    );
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
    // The end of the first frame proves the input reader runs before
    // the background catalogue read answers.
    let ready_mark = run.ready();
    // The band shows the notice's code beside its message. The wait
    // names the code and the model, which survive the 120-column
    // truncation that cuts the message's tail; notices fade after 10
    // seconds, so the wait catches the row rather than sleeping past
    // it.
    let screen = run.wait_screen(ready_mark, "the model_unconfigured notice", |screen| {
        shows(screen, "model_unconfigured") && shows(screen, "fake/alpha")
    });
    assert!(
        shows(&screen, "model_unconfigured · The model `fake/alpha`"),
        "the band shows the code with the message: {}",
        screen.contents
    );
    assert!(
        screen
            .rows
            .iter()
            .all(|row| !(row.contains("model_invalid") && row.contains("fake/alpha"))),
        "no model_invalid row carries it: {:?}",
        screen.rows
    );
    // Ctrl+L opens the picker: the open wait names the picker frame,
    // so a stall says whether the picker never opened.
    let picker_mark = run.write(b"\x0c");
    run.wait_screen(picker_mark, "the open picker", |screen| {
        shows(screen, "Type to search")
    });
    // The empty catalogue proves the read answered with nothing
    // listed and nothing grouped: the value stayed per-model instead
    // of becoming a count row.
    let counted_grid = run.wait_screen(picker_mark, "the answered empty catalogue", |screen| {
        shows(screen, "No models. Install")
            && !shows(screen, "models need")
            && screen
                .rows
                .iter()
                .all(|row| !(row.contains("model_invalid") && row.contains("fake/alpha")))
    });
    let counted = counted_grid.rows.clone();
    assert!(
        counted.iter().all(|row| !row.contains("models need")),
        "no count row groups the not-a-host model: {counted:?}"
    );
    // Esc closes the picker at once with no query typed, and the quit
    // goes out at home.
    let escape_mark = run.write(b"\x1b[27u");
    run.wait_screen(escape_mark, "home again", |screen| {
        !shows(screen, "Type to search")
    });
    let quit_mark = run.write(b"\x03\x03");
    run.wait_screen(quit_mark, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// The dark theme's surface tint in truecolour: the background of an
/// unfocused, unhovered chip (DARK `surface` in `crates/tui/src/theme.rs`,
/// the same value `hover_look.rs` pins as `SURFACE`).
const CHIP_SURFACE: Colour = Colour::Rgb(0x1a, 0x1a, 0x22);

/// Whether `screen` draws the needle chip fully unhovered on exactly
/// the `len`-cell slice `chip_cells` compares: the needle's characters
/// after `[` plus one trailing space (whose spacer
/// `crates/tui/src/view/home.rs` paints with `BOX_TINT`), each cell
/// with the default pen on the surface tint and no modifiers. A
/// text-painted but tint-stale partial redraw cannot satisfy it.
/// False while the needle is absent, never panicking, so a wait on it
/// only matches the settled frame.
fn chip_unhovered(screen: &Grid, needle: &str) -> bool {
    let Some((x, y)) = chip_origin(screen, needle) else {
        return false;
    };
    let symbols: Vec<String> = needle.chars().map(|ch| ch.to_string()).collect();
    let Ok(len) = u16::try_from(symbols.len()) else {
        return false;
    };
    let mut wanted: Vec<String> = symbols.iter().skip(1).cloned().collect();
    wanted.push(" ".to_owned());
    chip_cells(screen, x, y, len)
        .iter()
        .zip(wanted.iter())
        .all(|(cell, symbol)| {
            cell.symbol == *symbol
                && cell.fg == Colour::Default
                && cell.bg == CHIP_SURFACE
                && !cell.dim
                && !cell.bold
                && !cell.inverse
        })
}

/// The chip's cells on `screen`: `len` cells from `x` on row `y`.
fn chip_cells(screen: &Grid, x: u16, y: u16, len: u16) -> Vec<support::pty::Cell> {
    (0..len).map(|dx| screen.cell(x + dx, y)).collect()
}

#[test]
fn hovering_a_home_chip_tints_it_and_moving_off_restores_it() {
    let setup = Setup::new();
    let server = ProviderServer::start([support::hello()]).unwrap();
    install_picker_provider(&setup, &server, false);
    // Truecolour, as the link hover test runs: at 256 colours the
    // hover tint and the chips' surface tint share one palette entry,
    // so a hovered chip reads back unchanged there.
    let mut run = home_run(&setup, &support::TRUECOLOUR);
    // The motion enable proves the terminal takes pointer reports
    // before the first hover goes out.
    let motion_mark = run.wait_bytes_any(support::pty::MOTION, "mouse motion enabled");
    // Both chips unfocused: nothing sent a key, so focus sits on the
    // entry bar and no focused chip keeps its highlight by spec.
    for needle in ["[fake/alpha]", "[thinking:"] {
        let before = run.wait_screen(
            motion_mark,
            &format!("the unhovered chip {needle}"),
            |screen| chip_unhovered(screen, needle),
        );
        let (x, y) = chip_cell(&before, needle); // settled: case 1 run.ready() + the unhovered chip wait
        let len = u16::try_from(needle.len()).expect("the chip fits its row");
        let plain = chip_cells(&before, x, y, len);
        let hover_mark = hover(&mut run, x, y);
        run.wait_screen(
            hover_mark,
            &format!("the hovered chip {needle}"),
            |screen| chip_cells(screen, x, y, len) != plain,
        );
        // The top-left corner holds no target, so parking there
        // leaves every chip.
        let restore_mark = hover(&mut run, 0, 0);
        run.wait_screen(
            restore_mark,
            &format!("the restored chip {needle}"),
            |screen| chip_cells(screen, x, y, len) == plain,
        );
    }
    let quit_mark = run.write(b"\x03\x03");
    run.wait_screen(quit_mark, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// Installs a Lua provider `cat` whose entry script and model list each
/// come over one `host.http` fetch, with a credential-presence env key,
/// a Lua credential callback and a silent signer, and makes `cat/m1` the configured model: the picker
/// catalogue answers from the fake server, so a catalogue load is the
/// entry's fetch plus the models fetch.
fn install_lua_catalogue_provider(setup: &Setup, server_url: &str, debug: bool) {
    let source = setup.root.path().join("luasrc");
    support::write_json(
        &source.join("extension.json"),
        &json!({"name": "cat", "version": "0.1.0", "fiber": "0.1.0", "api": 1,
                "providers": {"cat": [format!("{server_url}/v1")]}}),
    );
    fs::create_dir_all(source.join("providers")).unwrap();
    fs::write(
        source.join("init.lua"),
        format!("local r = host.http({{ url = \"{server_url}/lua-entry\" }})\n"),
    )
    .unwrap();
    fs::write(
        source.join("providers/cat.lua"),
        format!(
            "fiber.provider(\"cat\", {{\n\
               models = {{ timeout = 60000, run = function()\n\
                 local r = host.http({{ url = \"{server_url}/lua-models\" }})\n\
                 return {{{{ id = \"m1\", protocol = \"openai-responses\", base_url = \"{server_url}/v1\", context_window = 100000 }}}}\n\
               end }},\n\
               credential = {{ timeout = 60000, run = function()\n\
                 return {{ token = \"tok\", expires_at = 1893456000 }}\n\
               end }},\n\
               sign = {{ timeout = 60000, run = function(request) return {{}} end }},\n\
             }})\n"
        ),
    )
    .unwrap();
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.1.0",
        None,
    );
    let mut config = json!({
        "model": "cat/m1",
        "hub": {"idle_exit_ms": 200},
        "providers": {"cat": {"credentials": {"default": {"env": "FIBER_TEST_CAT_KEY"}}}}
    });
    if debug {
        config["diagnostics"] = json!({"level": "debug"});
    }
    support::write_json(&setup.home().join("config.json"), &config);
}

/// Every diagnostic line under the home's `logs/`, parsed.
fn all_log_lines(setup: &Setup) -> Vec<Value> {
    let mut lines = Vec::new();
    let logs = setup.home().join("logs");
    if !logs.exists() {
        return lines;
    }
    let mut files: Vec<_> = fs::read_dir(&logs)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    for path in files {
        let text = fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            lines.push(serde_json::from_str(line).unwrap());
        }
    }
    lines
}

/// Opens the picker on a Lua catalogue and quits: the picker shows the
/// fetched `m1`, and the closed run exits cleanly.
fn open_catalogue_and_quit(
    setup: &Setup,
    debug_diagnostics: bool,
    _server: &ProviderServer,
    transcript: &ProviderTranscript,
) {
    let mut run = Run::spawn(
        setup,
        120,
        32,
        &[],
        &[
            ("TERM", "xterm-256color"),
            ("FIBER_TEST_CAT_KEY", "sk-test"),
        ],
    );
    let ready_mark = run.ready();
    let pid = run.id();
    run.wait_screen_leading(
        ready_mark,
        "home with its chip",
        |screen| shows(screen, "[cat/m1]"),
        || support::first_frame::first_frame_lead(setup, pid),
    );
    let picker_mark = run.write(b"\x0c");
    run.wait_screen(picker_mark, "the open picker", |screen| {
        shows(screen, "Type to search")
    });
    let answered = |screen: &Grid| shows(screen, "m1") && !shows(screen, "Reading the model lists");
    run.wait_screen_reporting(picker_mark, "the answered catalogue", answered, || {
        if debug_diagnostics {
            format!(
                "{}; {}",
                models_read_done_diagnostic(setup),
                provider_server_diagnostics(transcript)
            )
        } else {
            provider_server_diagnostics(transcript)
        }
    });
    let escape_mark = run.write(b"\x1b[27u");
    run.wait_screen(escape_mark, "home again", |screen| {
        !shows(screen, "Type to search") && shows(screen, "[cat/m1]")
    });
    let quit_mark = run.write(b"\x03\x03");
    run.wait_screen(quit_mark, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// A TUI catalogue refresh at debug records the models fetch: the
/// production `Process::Tui` sink reaches the provider's `models()`
/// function, writing one `model_list` line with the provider's name and
/// no `extension`, `model`, `host` or `path`.
#[test]
fn tui_catalogue_records_the_entry_fetch_at_debug() {
    let setup = Setup::new();
    let (server, transcript) = recorded_provider_server(|request| match request.path.as_str() {
        "/lua-models" | "/lua-entry" => fakes::Response::status(200, "{}"),
        _ => fakes::Response::status(500, "unrouted"),
    })
    .unwrap();
    install_lua_catalogue_provider(&setup, &server.url(), true);
    open_catalogue_and_quit(&setup, true, &server, &transcript);
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.path.as_str() == "/lua-models"),
        "the catalogue fetched the models"
    );
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.path.as_str() == "/lua-entry"),
        "the catalogue load ran the entry"
    );
    let lines = all_log_lines(&setup);
    let fetched: Vec<&Value> = lines
        .iter()
        .filter(|line| line["code"] == "http_request" && line["data"]["purpose"] == "model_list")
        .collect();
    // `docs/state.md`, "What each part holds": one line when the request ends, with the provider's purpose.
    assert_eq!(fetched.len(), 1, "one models fetch: {fetched:?}");
    let line = fetched[0];
    assert_eq!(line["data"]["provider"], "cat");
    assert_eq!(line["data"]["status"], 200);
    assert!(
        line["data"].get("extension").is_none(),
        "no extension: {line}"
    );
    assert!(line["data"].get("model").is_none(), "no model: {line}");
    assert!(line["data"].get("host").is_none(), "no host: {line}");
    assert!(line["data"].get("path").is_none(), "no path: {line}");
    let entered: Vec<&Value> = lines
        .iter()
        .filter(|line| line["code"] == "http_request" && line["data"]["purpose"] == "extension")
        .collect();
    // `docs/state.md`, "What each part holds": any other host.http call records one line with purpose extension.
    assert_eq!(entered.len(), 1, "one entry fetch: {entered:?}");
    let line = entered[0];
    assert_eq!(line["data"]["extension"], "cat");
    assert_eq!(line["data"]["status"], 200);
    assert!(
        line["data"].get("provider").is_none(),
        "no provider: {line}"
    );
    assert!(line["data"].get("model").is_none(), "no model: {line}");
    assert!(line["data"].get("host").is_none(), "no host: {line}");
    assert!(line["data"].get("path").is_none(), "no path: {line}");
}

/// A TUI catalogue refresh at info records nothing: the picker still
/// answers from the same fetch, but no writer observes it.
#[test]
fn tui_catalogue_stays_silent_at_info() {
    let setup = Setup::new();
    let (server, transcript) = recorded_provider_server(|request| match request.path.as_str() {
        "/lua-models" | "/lua-entry" => fakes::Response::status(200, "{}"),
        _ => fakes::Response::status(500, "unrouted"),
    })
    .unwrap();
    install_lua_catalogue_provider(&setup, &server.url(), false);
    open_catalogue_and_quit(&setup, false, &server, &transcript);
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.path.as_str() == "/lua-models"),
        "the catalogue fetched the models"
    );
    let lines = all_log_lines(&setup);
    let requests: Vec<&Value> = lines
        .iter()
        .filter(|line| line["code"] == "http_request")
        .collect();
    assert!(
        requests.is_empty(),
        "no request records at info: {requests:?}"
    );
}
