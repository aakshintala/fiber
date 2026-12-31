//! Binary-level tests of the Session card's cache countdown
//! (`docs/tui.md`, "The panel"): the real binary on a 160x48 pty in
//! truecolour. A model with a prompt cache, a fake provider answering one
//! turn with input usage, draws the "cache resets in" row figured once the
//! turn's usage pins the expiry. A scripted model has no prompt cache
//! (`docs/model-routing.md`, "The scripted provider"), so its panel draws no
//! such row. The figured test asserts presence only — a row that is neither
//! the pre-request dash nor "expired" — while the T2/T4 unit tests pin the
//! values and the format.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use fakes::ProviderServer;
use serde_json::json;
use support::pty::{Grid, Run};
use support::{Setup, TRUECOLOUR, write_json};

/// A setup whose scripted model answers one turn reporting input usage. A
/// scripted model has no prompt cache, so the fold pins nothing and the
/// panel draws no countdown row.
fn setup() -> Setup {
    let setup = Setup::new();
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps": [
            {"text": ["Done."], "usage": {"input": 1200}},
        ]}),
    );
    let config = json!({"model": "scripted/s.json", "hub": {"idle_exit_ms": 1000}});
    write_json(&setup.home().join("config.json"), &config);
    setup
}

/// A setup whose model has a prompt cache: a fake `openai-responses`
/// provider answers one turn reporting input usage, so the fold pins the
/// cache expiry on the turn's first fold. The server is returned so the
/// caller keeps it alive for the run.
fn cached_setup() -> (Setup, ProviderServer) {
    let setup = Setup::without_provider();
    let server = ProviderServer::start([fakes::wire::stream_with_usage(
        &[json!({"type": "response.output_text.delta", "delta": "Done."})],
        json!({"input_tokens": 1200, "output_tokens": 3}),
    )])
    .unwrap();
    setup.provider(&server);
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "model_lists": {"models_dev": false},
            "hub": {"idle_exit_ms": 1000},
        }),
    );
    (setup, server)
}

/// The countdown row reads figured: present, and neither the
/// pre-request dash nor "expired" (the real clock runs, so presence,
/// not the minute value, is what the binary proves).
fn countdown_drawn(grid: &Grid) -> bool {
    grid.rows.iter().any(|row| {
        row.contains("cache resets in") && !row.contains('—') && !row.contains("expired")
    })
}

#[test]
fn the_session_card_counts_the_cache_reset_down() {
    let (setup, _server) = cached_setup();
    let mut env = vec![("FIBER_TEST_FAKE_KEY", "sk-test")];
    env.extend(TRUECOLOUR.iter().copied());
    let mut run = Run::spawn(&setup, 160, 48, &[], &env);
    run.ready();
    let turn_mark = run.write(b"go\r");
    let finished_mark = run.turn_finished(turn_mark);
    let grid = run.wait_screen(
        finished_mark,
        "the figured cache countdown",
        countdown_drawn,
    );
    assert!(
        countdown_drawn(&grid),
        "a figured countdown in\n{}",
        grid.contents
    );
}

/// A scripted model has no prompt cache (`docs/model-routing.md`, "The
/// scripted provider"), so its panel counts no reset down.
#[test]
fn a_scripted_sessions_panel_has_no_cache_countdown() {
    let setup = setup();
    let mut run = Run::spawn(&setup, 160, 48, &[], &TRUECOLOUR);
    run.ready();
    let turn_mark = run.write(b"go\r");
    let finished_mark = run.turn_finished(turn_mark);
    // The wait returns only on a frame showing the turn's usage with no
    // countdown, so its predicate carries the absence check; a deadline
    // expiry panics with the grid it last saw.
    run.wait_screen(
        finished_mark,
        "the turn's usage in the panel with no cache countdown",
        |grid| {
            grid.rows
                .iter()
                .any(|row| row.contains("cache hits") && row.contains('%'))
                && !grid.rows.iter().any(|row| row.contains("cache resets in"))
        },
    );
}
