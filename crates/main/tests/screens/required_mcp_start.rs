//! A required MCP server's missed startup deadline, on a moved clock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::time::Duration;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::journey::{provider_full, shows, tui_off};
use support::moved_clock::MovedClock;
use support::pty::Run;
use support::{Setup, write_json};

use super::journeys::{HeldMcp, mcp_server_report, session_mcp_tail};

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

    let clock = MovedClock::new(setup.root.path());
    let mut run = Run::spawn_debug_build(
        &setup,
        120,
        32,
        &[],
        &[("FIBER_TEST_FAKE_KEY", "sk-test"), clock.env()],
    );
    run.wait_screen_any("the first frame", |screen| shows(screen, "›"));
    run.ready();
    let starting = clock.mark("mcp.startup");
    let prompt = run.write(b"Reply ok.\r");
    required.wait_held(setup.deadline, "required-stdio");
    run.wait_screen(prompt, "the new session's view", |screen| {
        !shows(screen, "Enter starts a session")
    });
    // The session waits for the handshake: move the clock past its deadline.
    let parked = clock.wait_parked(starting, setup.deadline);
    clock.advance(&[&parked], Duration::from_secs(5));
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
