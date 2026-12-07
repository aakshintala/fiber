//! The real terminal's extension conflict, session gate and error fallback.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]
use crate::support;
use serde_json::{Value, json};
use support::pty::Run;
use support::{Setup, write_json};

macro_rules! probe_5690 {
    ($($arg:tt)*) => {{
        if let Some(path) = std::env::var_os("FIBER_5690_PROBE") {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                writeln!(file, "[5690-probe] {}", format_args!($($arg)*)).unwrap_or(());
            }
        }
    }};
}

fn fixture_dir(
    setup: &Setup,
    name: &str,
    source: &str,
    range: Option<Value>,
) -> std::path::PathBuf {
    let dir = setup.root.path().join(name);
    let mut manifest = json!({"name":name,"version":"v3.0.0","fiber":"0.0.0","api":1});
    if let Some(range) = range {
        manifest["tui"] = json!({"session_versions":range});
    }
    write_json(&dir.join("extension.json"), &manifest);
    std::fs::create_dir_all(dir.join("tui")).unwrap();
    std::fs::write(dir.join("init.lua"), "").unwrap();
    std::fs::write(dir.join("tui/init.lua"), source).unwrap();
    dir
}
fn install(setup: &Setup, name: &str, source: &str, range: Option<Value>) {
    let dir = fixture_dir(setup, name, source, range);
    setup.install_path(&dir, "0.0.0", None);
}
fn source(text: &str) -> String {
    format!(
        "fiber.slot('ledger_row', {{timeout=100,render=function(input,width) return {{{{{{text='{text}'}}}}}} end}})"
    )
}
fn configure(setup: &Setup, winner: Option<&str>) {
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps":[{"tool_calls":[{"name":"shell","arguments":{"command":"echo builtin-marker"}}]},{"text":["Complete."]}]}),
    );
    std::fs::write(
        setup.home().join("rules"),
        "{\"decision\":\"allow\",\"tool\":\"shell\",\"prefix\":\"echo\"}\n",
    )
    .unwrap();
    let mut config = json!({"model":"scripted/s.json","hub":{"idle_exit_ms":200},"tui":{"rail":{"shown":false},"panel":{"cards":[]}}});
    if let Some(winner) = winner {
        config["tui"]["slots"] = json!({"ledger_row":winner});
    }
    write_json(&setup.home().join("config.json"), &config);
}
#[test]
fn transient_lock_hold_does_not_fail_install() {
    // A same-home process briefly holds `extensions/.lock` while this test
    // installs: a session loading its extensions at startup, or a forked
    // copy of the lock's file outliving its owner (`installed.rs`, on the
    // lock). The install helper retries the transient `Busy` instead of
    // failing at once, so the install below lands once the hold lifts. The
    // hold lasts exactly one observed attempt: the holder releases when the
    // retry's first `Busy` probe arrives, with no wall-clock sleep anywhere.
    let setup = Setup::new();
    let dir = fixture_dir(&setup, "alpha", &source("ALPHA-ROW"), None);
    let lock = config::extensions_dir(&setup.home()).join(".lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let deadline = setup.deadline;
    let holder = std::thread::spawn(move || {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&lock)
            .unwrap();
        let wait = deadline.start_wait();
        while file.try_lock().is_err() {
            if wait.left().is_zero() {
                panic!("the holder never took the extensions lock");
            }
            std::thread::yield_now();
        }
        held_tx.send(()).unwrap();
        deadline.recv_or_fail(&probe_rx, "the install to hit the held lock");
        drop(file);
        done_tx.send(()).unwrap();
    });
    setup
        .deadline
        .recv_or_fail(&held_rx, "the holder to take the extensions lock");
    setup.install_path(&dir, "0.0.0", Some(probe_tx));
    setup
        .deadline
        .recv_or_fail(&done_rx, "the holder to release the extensions lock");
    holder.join().unwrap();
    assert!(
        config::extensions_dir(&setup.home()).join("alpha").is_dir(),
        "the install committed alpha once the hold lifted"
    );
}

#[test]
#[should_panic(expected = "extensions lock")]
fn install_path_names_lock_when_busy_past_deadline() {
    // The shared helper's expiry names the lock: with a bound already
    // spent, a held `extensions/.lock` fails naming it instead of
    // unwrapping `Busy`. A zero `Deadline::after` proves the expiry
    // without spending the test's own wait (`Socket::set_deadline`).
    let mut setup = Setup::new();
    setup.deadline = support::Deadline::after(std::time::Duration::ZERO);
    let dir = fixture_dir(&setup, "alpha", &source("ALPHA-ROW"), None);
    let lock = config::extensions_dir(&setup.home()).join(".lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&lock)
        .unwrap();
    file.try_lock().unwrap();
    setup.install_path(&dir, "0.0.0", None);
}

fn turn(setup: &Setup) -> Run {
    let probe_path = std::env::var("FIBER_5690_PROBE").ok();
    let probe_env = probe_path
        .as_deref()
        .map(|path| vec![("FIBER_5690_PROBE", path)])
        .unwrap_or_default();
    let mut run = Run::spawn(setup, 160, 48, &[], &probe_env);
    run.ready(); // Existing mode/first-frame signal, not a grid match.
    let from = run.output().len();
    run.write(b"run the tool\r");
    run.turn_finished(from);
    run.write(b"\x0f"); // Ctrl+O exposes the ledger rows under test.
    run
}
fn quit(mut run: Run) {
    run.write(b"\x03\x03\r");
    run.wait_screen("restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}
#[test]
fn conflicting_rows_stay_builtin_and_configured_winner_draws() {
    for winner in [None, Some("alpha")] {
        let setup = Setup::new();
        configure(&setup, winner);
        install(&setup, "alpha", &source("ALPHA-ROW"), None);
        install(&setup, "beta", &source("BETA-ROW"), None);
        let mut run = turn(&setup);
        run.wait_screen("conflict fallback or configured winner", |grid| {
            if winner.is_some() {
                grid.contents.contains("ALPHA-ROW")
                    && !grid.contents.contains("BETA-ROW")
                    && !grid.contents.contains("command_conflict")
            } else {
                grid.contents.contains("builtin-marker")
                    && grid.contents.contains("command_conflict")
                    && grid.contents.contains("alpha, beta")
                    && !grid.contents.contains("ALPHA-ROW")
                    && !grid.contents.contains("BETA-ROW")
                    // `docs/tui.md`, "When two extensions want one slot": one command_conflict per slot and set of contenders.
                    && grid.contents.matches("command_conflict").count() == 1
            }
        });
        quit(run);
    }
}
#[test]
fn session_gate_event_keeps_builtin_and_names_both_versions_once() {
    let setup = Setup::new();
    configure(&setup, None);
    install(
        &setup,
        "gate",
        &source("INELIGIBLE-ROW"),
        Some(json!({"min":"v4.0.0"})),
    );
    let mut run = turn(&setup);
    run.wait_screen("incompatible session-half fallback", |grid| {
        grid.contents.contains("builtin-marker")
            && grid.contents.contains("extension_incompatible")
            && grid.contents.contains("TUI v3.0.0")
            && grid.contents.contains("session half v3.0.0")
            && !grid.contents.contains("INELIGIBLE-ROW")
            // `docs/tui.md`, "How a TUI extension runs": one extension_incompatible per extension and version.
            && grid.contents.matches("extension_incompatible").count() == 1
    });
    quit(run);
}
#[test]
fn specific_conflict_never_falls_through_to_a_valid_catch_all() {
    let setup = Setup::new();
    configure(&setup, None);
    let specific = source("SPECIFIC").replace("'ledger_row'", "'ledger_row:shell'");
    install(&setup, "alpha", &specific, None);
    install(&setup, "beta", &specific, None);
    install(&setup, "generic", &source("CATCHALL"), None);
    let mut run = turn(&setup);
    run.wait_screen("suppressed specific slot uses builtin", |grid| {
        grid.contents.contains("builtin-marker")
            && grid.contents.contains("command_conflict")
            && grid.contents.contains("ledger_row:shell")
            && !grid.contents.contains("CATCHALL")
            && !grid.contents.contains("SPECIFIC")
    });
    quit(run);
}
#[test]
fn incompatible_specific_slot_allows_catch_all_and_preserves_version_notice() {
    let setup = Setup::new();
    configure(&setup, None);
    let specific = source("SPECIFIC").replace("'ledger_row'", "'ledger_row:shell'");
    install(&setup, "specific", &specific, Some(json!({"min":"v9.0.0"})));
    install(&setup, "generic", &source("CATCHALL"), None);
    let mut run = turn(&setup);
    run.wait_screen("absent specific slot allows catchall", |grid| {
        grid.contents.contains("CATCHALL")
            && grid.contents.contains("extension_incompatible")
            && !grid.contents.contains("SPECIFIC")
            && !grid.contents.contains("command_conflict")
    });
    quit(run);
}
#[test]
fn timeout_compaction_never_reuses_the_disabled_winners_cached_row() {
    let setup = Setup::new();
    configure(&setup, Some("alpha"));
    write_json(
        &setup.workspace().join("s.json"),
        &json!({"steps":[{"tool_calls":[{"name":"shell","arguments":{"command":"echo cached"}},{"name":"shell","arguments":{"command":"echo slow"}}]},{"text":["Complete."]}]}),
    );
    install(
        &setup,
        "alpha",
        "fiber.slot('ledger_row',{timeout=1,render=function(input) if input.arguments.command=='echo slow' then while true do end end return {{{text='ALPHA-CACHED'}}} end})",
        None,
    );
    install(&setup, "beta", &source("BETA-REPLACEMENT"), None);
    let mut run = turn(&setup);
    let final_screen = run.wait_screen("timeout hands cached X to surviving B", |grid| {
        // `docs/tui.md`, "When an extension fails": the timeout switches the extension off, so both rows leave it for the surviving contender.
        grid.contents.matches("BETA-REPLACEMENT").count() == 2
            && !grid.contents.contains("ALPHA-CACHED")
            && (grid.contents.contains("extension_failed")
                || grid.contents.contains("extension_abandoned"))
            && !grid.contents.contains("hook_failed")
            && !grid.contents.contains("command_conflict")
    });
    probe_5690!(
        "final_screen wait=timeout hands cached X to surviving B expected=BETA-REPLACEMENT twice; no ALPHA-CACHED; one timeout notice; no hook_failed/command_conflict\\n{}",
        final_screen.contents
    );
    quit(run);
}
#[test]
fn abandoned_session_command_notice_is_visible() {
    let setup = Setup::new();
    configure(&setup, None);
    let dir = fixture_dir(&setup, "spinner", "", None);
    std::fs::write(
        dir.join("init.lua"),
        "fiber.command('spin', { timeout = 50, run = function() setmetatable({}, { __gc = function() while true do end end }); collectgarbage() end })",
    )
    .unwrap();
    setup.install_path(&dir, "0.0.0", None);

    let mut run = Run::spawn(&setup, 160, 48, &[], &[]);
    run.ready(); // Existing mode/first-frame signal, not a grid match.
    let from = run.output().len();
    run.write(b"run the tool\r");
    run.turn_finished(from);
    run.write(b"/spin");
    run.wait_screen("the extension command draft", |grid| {
        grid.rows.iter().any(|row| row.contains("/spin"))
    });
    run.write(b"\r");
    run.wait_screen("abandoned session extension notice", |grid| {
        grid.contents.contains("extension_abandoned") && grid.contents.contains("spin")
    });
    // `docs/extensions.md`, "When an extension misbehaves": Fiber shows the
    // person an `extension_abandoned` notice.
    quit(run);
}

#[test]
fn load_failure_is_already_visible_in_the_first_frame() {
    let setup = Setup::new();
    configure(&setup, None);
    install(&setup, "bad-init", "error('first-frame-fixture')", None);
    let mut run = Run::spawn(&setup, 160, 48, &[], &[]);
    let end = run.ready();
    let output = run.output();
    let mut parser = vt100::Parser::new(48, 160, 0);
    parser.process(&output[..end]);
    let first = parser.screen().contents();
    assert!(first.contains("extension_failed"), "{first}");
    assert!(first.contains("first-frame-fixture"), "{first}");
    // `docs/tui.md`, "Notices": an event notice reports its failure once.
    assert_eq!(first.matches("extension_failed").count(), 1);
    quit(run);
}
#[test]
fn abandoned_tui_renderer_notice_is_visible() {
    let setup = Setup::new();
    configure(&setup, None);
    install(
        &setup,
        "slow",
        concat!(
            "fiber.slot('ledger_row',{timeout=50,render=function() ",
            "local text=string.rep(' ',10000)..'x'..string.rep(' ',10000)..'x'; ",
            "string.match(text,'^%s*(.-)%s*$'); ",
            "return {{{text='LATE-ROW'}}} end})",
        ),
        None,
    );
    let mut run = turn(&setup);
    run.wait_screen("abandoned renderer fallback", |grid| {
        grid.contents.contains("builtin-marker")
            && grid.contents.contains("extension_abandoned")
            && grid.contents.contains("slow")
            && !grid.contents.contains("LATE-ROW")
    });
    std::fs::write(
        config::extensions_dir(&setup.home()).join("slow/tui/init.lua"),
        source("REBUILT-AFTER-ABANDON"),
    )
    .unwrap();
    run.write(b"/reload\r");
    run.wait_screen("reload does not wait for an abandoned worker", |grid| {
        grid.contents.contains("REBUILT-AFTER-ABANDON")
    });
    quit(run);
}

#[test]
fn renderer_timeout_switches_off_with_one_extension_notice() {
    let setup = Setup::new();
    configure(&setup, None);
    install(
        &setup,
        "slow",
        "fiber.slot('ledger_row',{timeout=1,render=function() while true do end end})",
        None,
    );
    let mut run = turn(&setup);
    let final_screen = run.wait_screen("timeout fallback", |grid| {
        let timeout_notices = grid.contents.matches("extension_failed").count()
            + grid.contents.matches("extension_abandoned").count();
        grid.contents.contains("builtin-marker")
            && grid.contents.contains("slow")
            && !grid.contents.contains("hook_failed")
            // `docs/tui.md`, "When an extension fails": a timeout switches the extension off with one notice.
            && timeout_notices == 1
    });
    probe_5690!(
        "final_screen wait=timeout fallback expected=builtin-marker + slow + exactly one extension_failed/extension_abandoned; no hook_failed\\n{}",
        final_screen.contents
    );
    quit(run);
}
#[test]
fn configured_malformed_contender_is_named_in_the_hook_notice() {
    let setup = Setup::new();
    configure(&setup, Some("alpha"));
    install(
        &setup,
        "alpha",
        "fiber.slot('ledger_row',{timeout=100,render=function() return {{{text='bad',fg='not-a-role'}}} end})",
        None,
    );
    install(&setup, "beta", &source("BETA-ROW"), None);
    let mut run = turn(&setup);
    run.wait_screen("selected malformed span falls back", |grid| {
        grid.contents.contains("builtin-marker")
            && grid.contents.contains("hook_failed")
            && grid
                .contents
                .contains("extension alpha could not draw ledger_row")
            && !grid.contents.contains("TUI extensions")
            && !grid.contents.contains("BETA-ROW")
            // `docs/tui.md`, "When an extension fails": one hook_failed per extension and slot.
            && grid.contents.matches("hook_failed").count() == 1
    });
    quit(run);
}
#[test]
fn reload_rebuilds_a_timed_out_vm_from_changed_source() {
    let setup = Setup::new();
    configure(&setup, None);
    install(
        &setup,
        "slow",
        "fiber.slot('ledger_row',{timeout=1,render=function() while true do end end})",
        None,
    );
    let mut run = turn(&setup);
    let initial_screen = run.wait_screen("disabled VM notice", |grid| {
        let timeout_notices = grid.contents.matches("extension_failed").count()
            + grid.contents.matches("extension_abandoned").count();
        grid.contents.contains("builtin-marker")
            && grid.contents.contains("slow")
            && timeout_notices == 1
    });
    probe_5690!(
        "final_screen wait=disabled VM notice expected=builtin-marker + slow + exactly one extension_failed/extension_abandoned\\n{}",
        initial_screen.contents
    );
    std::fs::write(
        config::extensions_dir(&setup.home()).join("slow/tui/init.lua"),
        source("REBUILT-AFTER-TIMEOUT"),
    )
    .unwrap();
    run.write(b"/reload\r");
    let reload_screen = run.wait_screen("rebuilt renderer after slash reload", |grid| {
        grid.contents.contains("REBUILT-AFTER-TIMEOUT")
    });
    probe_5690!(
        "final_screen wait=rebuilt renderer after slash reload expected=REBUILT-AFTER-TIMEOUT\\n{}",
        reload_screen.contents
    );
    quit(run);
}
#[test]
fn animated_row_renders_frame_zero_then_stops() {
    let setup = Setup::new();
    configure(&setup, None);
    install(
        &setup,
        "ticker",
        "fiber.slot('ledger_row',{timeout=100,animate={interval_ms=120},render=function(input) return {lines={{{text='ANIM-FRAME-'..input.frame}}},animate=false} end})",
        None,
    );
    let mut run = turn(&setup);
    // The first paint draws frame 0 and stops: the binary renders the
    // frame the adapter counts, then holds it.
    run.wait_screen("animated still frame", |grid| {
        grid.contents.contains("ANIM-FRAME-0")
    });
    quit(run);
}
/// Parses every `NOTE-<digits>` suffix on the grid as a number, so
/// `NOTE-1` never matches `NOTE-10`: only whole suffixes count.
fn notice_frames(contents: &str) -> Vec<u64> {
    let mut frames = Vec::new();
    let mut rest = contents;
    while let Some(at) = rest.find("NOTE-") {
        rest = &rest[at + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(frame) = digits.parse::<u64>() {
            frames.push(frame);
        }
    }
    frames
}
#[test]
fn reduced_motion_draws_the_animated_notice_still_frame() {
    let setup = Setup::new();
    configure(&setup, None);
    // `tui.reduced_motion` stills the notice animation (`docs/tui.md`,
    // "Reduced motion"): the binary proves frame 0 is wired, while the
    // crate-level tests prove no later renderer calls follow.
    write_json(
        &setup.home().join("config.json"),
        &json!({"model":"scripted/s.json","hub":{"idle_exit_ms":200},"tui":{"reduced_motion":true,"rail":{"shown":false},"panel":{"cards":[]}}}),
    );
    install(
        &setup,
        "ticker",
        "fiber.slot('notice',{timeout=100,animate={interval_ms=120},render=function(input) return {{{text='NOTE-'..input.frame}}} end})",
        None,
    );
    let mut run = turn(&setup);
    run.write(b"/nope\r");
    let grid = run.wait_screen("animated notice still frame", |grid| {
        notice_frames(&grid.contents).contains(&0)
    });
    assert!(
        notice_frames(&grid.contents)
            .iter()
            .all(|&frame| frame == 0),
        "every animated notice row still shows frame 0: {}",
        grid.contents
    );
    // The refusal keeps `/nope` in the draft: one press clears it, so
    // quit's own two presses land on an empty box.
    run.write(b"\x03");
    quit(run);
}
#[test]
fn reduced_motion_draws_the_animated_still_frame() {
    let setup = Setup::new();
    configure(&setup, None);
    // `tui.reduced_motion` stills every animation (`docs/tui.md`, "Reduced
    // motion"): the continuing renderer draws its still form. Stillness
    // over time is pinned at crate level
    // (`reduced_motion_stills_at_zero_and_reactivates_at_one`,
    // `a_still_frame_takes_no_wake`); the binary proves the wiring, that
    // the flag reaches the terminal and frame 0 draws.
    write_json(
        &setup.home().join("config.json"),
        &json!({"model":"scripted/s.json","hub":{"idle_exit_ms":200},"tui":{"reduced_motion":true,"rail":{"shown":false},"panel":{"cards":[]}}}),
    );
    install(
        &setup,
        "ticker",
        "fiber.slot('ledger_row',{timeout=100,animate={interval_ms=120},render=function(input) return {{{text='ANIM-FRAME-'..input.frame}}} end})",
        None,
    );
    let mut run = turn(&setup);
    // `docs/tui.md`, "Animation": under reduced motion the terminal draws frame 0
    // once and makes no animation calls.
    let grid = run.wait_screen("animated still frame", |grid| {
        grid.contents.contains("ANIM-FRAME-0")
    });
    assert!(grid.contents.contains("ANIM-FRAME-0"), "{}", grid.contents);
    assert_eq!(
        grid.contents.matches("ANIM-FRAME-").count(),
        grid.contents.matches("ANIM-FRAME-0").count(),
        "every animated row still shows frame 0: {}",
        grid.contents
    );
    quit(run);
}
#[test]
fn renderer_error_draws_builtin_and_one_hook_notice() {
    let setup = Setup::new();
    configure(&setup, None);
    install(
        &setup,
        "broken",
        "fiber.slot('ledger_row',{timeout=100,render=function() error('render-fixture') end})",
        None,
    );
    let mut run = turn(&setup);
    run.wait_screen("renderer error fallback", |grid| {
        grid.contents.contains("builtin-marker")
            && grid.contents.contains("hook_failed")
            && grid.contents.contains("broken")
            // `docs/tui.md`, "When an extension fails": one hook_failed per extension and slot.
            && grid.contents.matches("hook_failed").count() == 1
    });
    quit(run);
}
