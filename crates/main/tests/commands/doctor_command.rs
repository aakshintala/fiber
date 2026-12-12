//! Binary-level test of `/doctor` (`docs/tui.md`, "Swapped views"): the
//! real binary on a pty shows the report `fiber doctor` prints for the
//! same home, from the same capture, and both Esc and the footer click
//! return to the prior screen. Every run carries a wall-clock deadline,
//! and every child runs in its own process group under a watchdog.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::sync::{Arc, Mutex};

use fakes::ProviderServer;
use support::pty::Run;
use support::{Setup, connect_hub, run_to_exit};

/// Spawns bare `fiber` at home with the fake key the headless door also
/// reads, and waits for the first frame, so typed input is never too
/// early for its receiver. The screen is wide enough to hold the
/// report's longest line whole: a cut row would differ from the
/// headless text without the report differing.
fn home_run(setup: &Setup) -> Run {
    let mut run = Run::spawn(setup, 1000, 48, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    let __pty_mark_1 = run.ready();
    run
}

/// Whether any row holds `needle`.
fn shows(grid: &support::pty::Grid, needle: &str) -> bool {
    grid.rows.iter().any(|row| row.contains(needle))
}

/// The Doctor view's top row: its title and command, drawn once the
/// swapped view takes the screen.
fn doctor_open(grid: &support::pty::Grid) -> bool {
    shows(grid, "  /doctor")
}

/// Esc as the kitty keyboard protocol encodes it.
const ESC: &[u8] = b"\x1b[27u";

/// Quits the run's terminal and waits for it.
fn quit(mut run: Run) {
    let __pty_mark_2 = run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn doctor_view_matches_headless_doctor_output() {
    let setup = Setup::new();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}}),
    );
    // The hub both captures read: started before the terminal so the
    // pty and the headless run agree it is running. It idles out once
    // the terminal quits, so the exit wait ends.
    let hub = Arc::new(Mutex::new(None));
    let (watch, _) = connect_hub(&setup, &hub);
    let mut run = home_run(&setup);
    // Home, not the model picker: the seeded model is configured.
    run.wait_screen_any("home with its chips", |grid| shows(grid, "[fake/m]"));
    // Type `/doctor`: the view opens holding the capture.
    let __pty_mark_3 = run.write(b"/doctor\r");
    let view = run.wait_screen(__pty_mark_3, "the doctor view", doctor_open);
    // Every visible body line below the top row, trailing blanks cut:
    // the report rows and footer the frame drew, in order.
    let top = view
        .rows
        .iter()
        .position(|row| row.contains("  /doctor"))
        .expect("the doctor top row");
    let mut body: Vec<String> = view.rows[top + 1..]
        .iter()
        .map(|row| row.trim_end().to_owned())
        .collect();
    let footer = body.pop().expect("the doctor footer row");
    assert_eq!(footer, "↑↓/PgUp/PgDn move · Enter open · Esc close");
    while body.last().is_some_and(|row| row.is_empty()) {
        body.pop();
    }
    assert_eq!(body.first().map(String::as_str), Some(""));
    body.remove(0);
    body = body
        .into_iter()
        .map(|row| {
            if row.is_empty() {
                row
            } else {
                row.strip_prefix("  ")
                    .expect("the body has a two-column inset")
                    .to_owned()
            }
        })
        .collect();
    assert!(!body.is_empty(), "the view shows the report lines");
    // The same home's headless report reads the same hub, key and files.
    // The view groups and formats those facts for its screen, so compare
    // shared values and the documented group order rather than row text.
    let mut doctor = setup.fiber(&["doctor"]);
    doctor.current_dir(setup.workspace());
    let output = run_to_exit(setup.deadline, "headless doctor", doctor);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let headless: Vec<String> = String::from_utf8(output.stdout)
        .expect("doctor prints UTF-8")
        .lines()
        .map(str::to_owned)
        .collect();
    let version = format!("fiber {}", env!("CARGO_PKG_VERSION"));
    let facts = [
        "✓ A session can start.",
        "No key is checked against its server.",
        version.as_str(),
        "permissions: auto",
        "MCP servers: 0",
        "model: fake/m (provider fake)",
        "credential default: environment variable FIBER_TEST_FAKE_KEY (key found)",
        "fake: key found",
        "hub: running",
        "PATH:",
        "newest error: none",
        "newest crash: none",
    ];
    let groups = ["Fiber", "Model", "Providers", "Hub", "Logs"];
    for (consumer, rows) in [("view", &body), ("CLI", &headless)] {
        for fact in facts {
            assert!(
                rows.iter().any(|line| line.contains(fact)),
                "{consumer} is missing {fact:?}: {rows:#?}"
            );
        }
        let positions = groups.map(|group| {
            rows.iter()
                .position(|line| line == group)
                .unwrap_or_else(|| panic!("{consumer} is missing {group:?}: {rows:#?}"))
        });
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{consumer} group order: {positions:?}"
        );
    }
    assert!(
        server.requests().is_empty(),
        "neither capture runs a provider request"
    );
    // The footer's drawn close label returns to the prior screen. The
    // click finder resolves it in the frame the click acts on.
    let click_mark = run.click_where("the doctor's Esc close footer", |grid| {
        grid.text_at("Esc close")
    });
    run.wait_screen(click_mark, "home again after the click", |grid| {
        !doctor_open(grid) && shows(grid, "[fake/m]")
    });
    // Re-open, and Esc returns to the prior screen too.
    let __pty_mark_4 = run.write(b"/doctor\r");
    run.wait_screen(__pty_mark_4, "the doctor view again", doctor_open);
    let __pty_mark_5 = run.write(ESC);
    run.wait_screen(__pty_mark_5, "home again after Esc", |grid| {
        !doctor_open(grid) && shows(grid, "[fake/m]")
    });
    drop(watch);
    quit(run);
    let hub = hub.lock().unwrap().take().expect("the starter ran");
    hub.wait();
}
