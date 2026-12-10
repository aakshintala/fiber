//! Binary-level test that the model picker matches on the display
//! name (`docs/tui.md`, "Swapped views"): the real binary on a 120x32
//! pseudo-terminal lists both installed models, then a query only the
//! name carries narrows the list to the named model
//! (`docs/testing.md`, "Levels").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use fakes::ProviderServer;
use serde_json::json;
use support::Setup;
use support::pty::{Grid, Mark, Run};

/// Reads `models_read_done`, `models_applied` and `models_ask_started` lines
/// from `logs/tui-*` files and reports absent codes and log I/O errors.
pub(super) fn tui_stage_diagnostics(setup: &Setup) -> String {
    const STAGE_CODES: [&str; 3] = ["models_read_done", "models_applied", "models_ask_started"];
    let logs = setup.home().join("logs");
    let mut found = Vec::new();
    let mut errors = Vec::new();
    match std::fs::read_dir(&logs) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        errors.push(format!("directory entry: {error}"));
                        continue;
                    }
                };
                let name = entry.file_name();
                if !name.to_string_lossy().starts_with("tui-") {
                    continue;
                }
                match std::fs::read_to_string(entry.path()) {
                    Ok(text) => {
                        for line in text.lines() {
                            if STAGE_CODES
                                .iter()
                                .any(|code| line.contains(&format!("\"code\":\"{code}\"")))
                            {
                                found.push(line.to_owned());
                            }
                        }
                    }
                    Err(error) => errors.push(format!("{}: {error}", entry.path().display())),
                }
            }
        }
        Err(error) => errors.push(format!("{}: {error}", logs.display())),
    }
    let absent: Vec<_> = STAGE_CODES
        .iter()
        .filter(|code| {
            !found
                .iter()
                .any(|line| line.contains(&format!("\"code\":\"{code}\"")))
        })
        .copied()
        .collect();
    format!(
        "TUI stage lines: {}; absent codes: {:?}; log read errors: {:?}",
        found.join("\n"),
        absent,
        errors
    )
}

#[test]
fn tui_stage_diagnostics_reports_present_missing_and_unreadable_logs() {
    let setup = Setup::without_provider();
    let logs = setup.home().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("tui-one"),
        ["models_read_done", "models_applied", "models_ask_started"]
            .map(|code| format!(r#"{{"code":"{code}"}}"#))
            .join("\n"),
    )
    .unwrap();
    let report = tui_stage_diagnostics(&setup);
    for code in ["models_read_done", "models_applied", "models_ask_started"] {
        assert!(report.contains(code), "{report}");
    }
    assert!(report.contains("absent codes: []"), "{report}");

    std::fs::write(logs.join("tui-one"), r#"{"code":"models_read_done"}"#).unwrap();
    let partial = tui_stage_diagnostics(&setup);
    assert!(partial.contains("models_read_done"), "{partial}");
    let absent_report = partial.split("; absent codes: ").nth(1).unwrap();
    for code in ["models_applied", "models_ask_started"] {
        assert!(absent_report.contains(code), "{partial}");
    }

    std::fs::remove_dir_all(&logs).unwrap();
    let missing = tui_stage_diagnostics(&setup);
    assert!(
        missing.contains("logs") && missing.contains("log read errors"),
        "{missing}"
    );

    std::fs::write(&logs, "not a directory").unwrap();
    let not_directory = tui_stage_diagnostics(&setup);
    assert!(
        not_directory.contains("logs") && not_directory.contains("log read errors"),
        "{not_directory}"
    );

    std::fs::remove_file(&logs).unwrap();
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::create_dir(logs.join("tui-unreadable")).unwrap();
    let unreadable = tui_stage_diagnostics(&setup);
    assert!(unreadable.contains("tui-unreadable"), "{unreadable}");
    assert!(unreadable.contains("log read errors"), "{unreadable}");
}

fn catalogue_on_disk(setup: &Setup) -> String {
    let home = setup.home();
    let provider = config::extensions_dir(&home)
        .join(config::dir_name("fake"))
        .join("providers")
        .join("fake.json");
    let installed = match std::fs::read_to_string(&provider) {
        Ok(text) => {
            let ids: Vec<&str> = ["alpha-1", "beta-2"]
                .into_iter()
                .filter(|id| text.contains(id))
                .collect();
            if ids.is_empty() {
                "installed provider file lists neither model".to_owned()
            } else {
                format!("installed provider file lists {}", ids.join(", "))
            }
        }
        Err(err) => format!("installed provider file unreadable ({err})"),
    };
    let cached = match config::read_model_cache(&home, "fake") {
        Ok(Some(models)) => {
            let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
            format!("cached list: {ids:?}")
        }
        Ok(None) => "no cached list".to_owned(),
        Err(err) => format!("cached list unreadable: {err}"),
    };
    format!("{installed}; {cached}")
}

/// Waits for one catalogue frame and, on expiry, names `what` with the
/// grid and the on-disk lists. The picker draws its shell while the
/// catalogue read is still out, so the wait's predicate is the answered
/// list, and the report distinguishes a shell that is still reading from
/// an install the read cannot see.
#[track_caller]
fn wait_catalogue(
    run: &mut Run,
    after: Mark,
    setup: &Setup,
    what: &str,
    done: impl FnMut(&Grid) -> bool,
) -> Grid {
    run.wait_screen_reporting(after, what, done, || {
        format!(
            "{}; {}",
            catalogue_on_disk(setup),
            tui_stage_diagnostics(setup)
        )
    })
}

/// Installs a provider `fake` with models `alpha-1` (named
/// "Claude Opus 5.5") and `beta-2` (no name) on `openai-responses` at
/// the fake server, reading its key from `FIBER_TEST_FAKE_KEY`, and
/// makes `fake/alpha-1` the configured model. Neither the provider
/// nor either id contains "opus": only the display name can carry the
/// picker's "opus 5.5" query.
fn install_picker_provider(setup: &Setup, server: &ProviderServer) {
    let source = setup.root.path().join("src");
    support::write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    support::write_json(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [
                {"id": "alpha-1", "protocol": "openai-responses",
                 "base_url": format!("{}/v1", server.url()),
                 "context_window": 100000, "name": "Claude Opus 5.5"},
                {"id": "beta-2", "protocol": "openai-responses",
                 "base_url": format!("{}/v1", server.url()),
                 "context_window": 100000},
            ],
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
        &json!({"model": "fake/alpha-1", "hub": {"idle_exit_ms": 200}, "diagnostics": {"level": "debug"}}),
    );
}

/// Whether any grid row holds `needle`.
fn shows(screen: &Grid, needle: &str) -> bool {
    screen.rows.iter().any(|row| row.contains(needle))
}

#[test]
fn the_picker_matches_a_model_through_its_display_name() {
    let setup = Setup::new();
    let server = ProviderServer::start([support::hello()]).unwrap();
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
    // The end of the first frame proves the input reader runs before
    // the prompt goes out; the reply stays drawn, so the grid check
    // before the finished title is order-free.
    run.ready();
    let reply_mark = run.write(b"say hi\r");
    run.wait_screen(reply_mark, "the reply", |screen| shows(screen, "Hel"));
    run.turn_finished(reply_mark);
    // Ctrl+L opens the picker. The open wait names the picker frame and
    // the catalogue wait names its answered models, so a stall says
    // whether the picker never opened or the catalogue never answered.
    // The answered list proves the key is taken. Both models list before
    // any filter: the negative control. `beta-2` is the catalogue's own
    // row: the panel already names `fake/alpha-1`.
    let picker_mark = run.write(b"\x0c");
    run.wait_screen_reporting(
        picker_mark,
        "the open picker",
        |screen| shows(screen, "Type to search"),
        || catalogue_on_disk(&setup),
    );
    let opened_grid = wait_catalogue(
        &mut run,
        picker_mark,
        &setup,
        "the answered catalogue",
        |screen| {
            shows(screen, "Type to search")
                && shows(screen, "beta-2")
                && !shows(screen, "Reading the model lists")
        },
    );
    let opened = opened_grid.rows.clone();
    assert!(
        opened.iter().any(|row| row.contains("Type to search")),
        "the picker shows its filter: {opened:?}"
    );
    assert!(
        opened.iter().any(|row| row.contains("alpha-1")),
        "alpha-1 lists before the filter: {opened:?}"
    );
    assert!(
        opened.iter().any(|row| row.contains("beta-2")),
        "beta-2 lists before the filter: {opened:?}"
    );
    // Typing what only the display name carries narrows the list to
    // `alpha-1`: the count names one row of the two installed models,
    // and `beta-2` drops out. The open picker's catalogue above proves
    // the filter is taken.
    let filter_mark = run.write(b"opus 5.5");
    let filtered_grid = wait_catalogue(
        &mut run,
        filter_mark,
        &setup,
        "the name-filtered list",
        |screen| {
            shows(screen, "1 of 2 models")
                && shows(screen, "alpha-1")
                && !shows(screen, "beta-2")
                && !shows(screen, "Reading the model lists")
        },
    );
    let filtered = filtered_grid.rows.clone();
    assert!(
        filtered.iter().any(|row| row.contains("1 of 2 models")),
        "the count names one of two: {filtered:?}"
    );
    assert!(
        filtered.iter().any(|row| row.contains("alpha-1")),
        "the named model stays: {filtered:?}"
    );
    assert!(
        filtered.iter().all(|row| !row.contains("beta-2")),
        "beta-2 dropped out: {filtered:?}"
    );
    // Quitting is taken in any state; the filtered grid above proves
    // the terminal drew before the quit goes out.
    let quit_mark = run.write(b"\x03\x03\r");
    run.wait_screen(quit_mark, "the restored terminal", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}
