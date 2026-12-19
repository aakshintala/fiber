//! Binary-level tests for `/release-notes` (see #3447): the built fiber
//! shows its embedded title-stub view with the releases URL, and a
//! synthetic long-notes terminal wraps bullets on a narrow pty.
//!
//! The notes path sends nothing: the real-binary test routes the child's
//! every HTTP request through a recording CONNECT proxy and asserts no
//! new request across open, scroll, close and reopen. The synthetic test
//! runs `tui::run` in process, and that crate holds no HTTP client, so
//! its only wire is the hub socket, which the test drains and asserts
//! empty; the no-emission effect itself is proved by the `Effect::None`
//! assertions in `crates/tui/src/release_notes_tests.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs::File;
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, mpsc};

const FRAME_END: &[u8] = b"\x1b[?2026l";

/// Spawns the terminal at 120 by 32 on a fresh offline home, with the
/// child's every HTTP request tunnelled through `proxy`. No provider is
/// installed: home and the notes need none. The hub exits a second after
/// its last client leaves, so `wait` never outlasts the test's deadline.
fn terminal(setup: &support::Setup, proxy: &fakes::ConnectProxy) -> support::pty::Run {
    let url = proxy.url();
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({"model": "fake/m", "hub": {"idle_exit_ms": 1000}}),
    );
    support::pty::Run::spawn(
        setup,
        120,
        32,
        &[],
        &[
            ("ALL_PROXY", url.as_str()),
            ("all_proxy", url.as_str()),
            ("HTTPS_PROXY", url.as_str()),
            ("https_proxy", url.as_str()),
            ("HTTP_PROXY", url.as_str()),
            ("http_proxy", url.as_str()),
        ],
    )
}

/// Quits to a clean exit: the primary screen is back and the process
/// ends 0.
fn quit(mut run: support::pty::Run) {
    let __pty_mark_1 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_1, "the restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

/// The grid's rows holding `needle`.
fn rows_with(grid: &support::pty::Grid, needle: &str) -> Vec<String> {
    grid.rows
        .iter()
        .filter(|row| row.contains(needle))
        .cloned()
        .collect()
}

/// The running binary embeds its own version and changelog, so which
/// view `/release-notes` draws (the section, or the stub) follows the
/// stamped version. This test pins neither: it waits on the title both
/// views share and proves the notes path tunnels no request through the
/// proxy. The stub view itself is pinned in process by
/// `release_notes_show_the_stub_view_when_the_version_has_no_section`.
#[test]
fn release_notes_make_no_request_through_the_proxy() {
    let proxy = fakes::ConnectProxy::start().unwrap();
    let setup = support::Setup::new();
    let mut run = terminal(&setup, &proxy);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_2 = run.ready();
    let __pty_mark_3 = run.wait_bytes_any(support::pty::MOTION, "mouse motion enabled");
    let baseline = proxy.connects().len();
    let __pty_mark_4 = run.write(b"/release-notes\r");
    run.wait_screen(__pty_mark_4, "the notes view", |grid| {
        grid.contents.contains("Release notes")
    });
    // Esc returns to home; reopening shows the view again.
    let __pty_mark_5 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_5, "home again", |grid| {
        !grid.contents.contains("Release notes")
    });
    let __pty_mark_6 = run.write(b"/release-notes\r");
    run.wait_bytes(__pty_mark_6, FRAME_END, "the reopened frame");
    run.wait_screen(__pty_mark_6, "the reopened view", |grid| {
        grid.rows.first().is_some_and(|header| {
            header.contains("Release notes")
                && header.contains("/release-notes")
                && !header.contains("Esc")
        }) && grid.rows.iter().any(|row| row.contains("Esc close"))
    });
    // The `FRAME_END` close marker above is the click's readiness signal
    // (`docs/testing/screens.md`, "Screens"): it proves the reopened
    // frame drew after the input, and the wait checks its title and footer
    // before the pointer input.
    let close_mark = run.click_where("the release-notes Esc close footer", |grid| {
        let (y, row) = grid
            // settled: "the reopened view" checks this footer; click_where frame-locks the target.
            .rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains("Esc close"))?;
        let start = row.find("Esc close")?;
        let x = u16::try_from(row[..start].chars().count()).ok()?;
        Some((x, u16::try_from(y).ok()?))
    });
    run.wait_screen(close_mark, "the closed view", |grid| {
        !grid.contents.contains("Release notes")
    });
    // A child-backed resize keeps the view reachable.
    let __pty_mark_8 = run.write(b"/release-notes\r");
    run.wait_screen(__pty_mark_8, "the view before resize", |grid| {
        grid.contents.contains("Release notes")
    });
    run.resize(100, 28);
    run.wait_screen(__pty_mark_8, "the view after resize", |grid| {
        grid.contents.contains("Release notes")
    });
    quit(run);
    // Opening, closing, reopening and resizing the notes tunnelled no
    // request through the proxy: the view reads the embedded changelog
    // and asks nothing (`docs/tui.md`, "Swapped views", "The release
    // notes").
    let connects = proxy.connects();
    assert_eq!(
        connects.len(),
        baseline,
        "no request while the notes were open: {connects:?}"
    );
    assert!(
        connects.iter().all(|target| {
            !target.contains("release")
                && !target.contains("changelog")
                && !target.contains("notes")
        }),
        "no notes-path request: {connects:?}"
    );
}

/// A long-notes source at the exact running version, with a tail
/// sentinel per entry: bullets, a paragraph and an unbroken url.
static SYNTHETIC: &str = "# Changelog\n\n## 0.0.1\n\n### New features\n\n- First synthetic bullet, long enough to wrap several times across the narrow screen, ending with the sentinel synthetic-bullet-one-tail.\n- Second synthetic bullet, also long enough to wrap several times across the narrow screen, ending with the sentinel synthetic-bullet-two-tail.\n\nA synthetic paragraph running long enough to wrap across several rows at this width, ending with the sentinel synthetic-para-tail.\n\nhttps://example.com/synthetic/long/path/with/no/spaces/that/the/wrapper/must/split/ending-with-synthetic-url-tail\n";

/// Reads hub lines until `feed` and `recent` both arrived: home's
/// one-shot startup burst, sent once the link is up. Bounded by the
/// deadline, so a missing burst fails instead of hanging.
fn wait_home_burst(hub: &mut UnixStream, deadline: support::Deadline) {
    hub.set_read_timeout(Some(deadline.left())).unwrap();
    let mut seen = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match hub.read(&mut chunk) {
            Ok(0) => panic!("the hub closed before its feed and recent"),
            Ok(n) => {
                seen.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&seen);
                if text.contains("\"command\":\"feed\"") && text.contains("\"command\":\"recent\"")
                {
                    break;
                }
            }
            Err(error) => panic!("hub read: {error}"),
        }
    }
    hub.set_read_timeout(None).unwrap();
    hub.set_nonblocking(true).unwrap();
    let _ = drain(hub);
}

/// Drains every byte waiting on `stream`: the hub socket's writes, if
/// the terminal sent any driver line.
fn drain(stream: &UnixStream) -> Vec<u8> {
    let stream = &mut stream.try_clone().expect("the hub side clones");
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("hub read: {error}"),
        }
    }
    out
}

/// An in-process terminal running `tui::run` at `cols` by `rows` with
/// the given launch version and changelog source, behind a hub socket
/// the test holds.
struct InProcess {
    run: support::pty::Run,
    hub: UnixStream,
    deadline: support::Deadline,
    finished: mpsc::Receiver<i32>,
    _workspace: fakes::TempDir,
    _diag_home: fakes::TempDir,
}

fn in_process(cols: u16, rows: u16, version: &str, notes: &'static str) -> InProcess {
    let deadline = support::Deadline::start();
    let term = support::pty::open(cols, rows);
    let master = File::from(term.main);
    let slave = term.terminal;
    let run = support::pty::Run::attach(master, cols, rows, deadline);
    let (client, hub) = UnixStream::pair().unwrap();
    let hello = contract::HubLine {
        kind: contract::HubEventKind::HubHello,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: Default::default(),
    };
    let mut held = Some((client, hello));
    let connect: tui::Connect = Box::new(move || {
        held.take()
            .ok_or_else(|| io::Error::other("the test's one connection is used"))
    });
    let clock = fakes::clock::FakeClock::new();
    // A real workspace, or home waits in its workspace picker and the
    // typed command never reaches the slash dispatch.
    let workspace = fakes::TempDir::new("fiber-notes-ws");
    let diag_home = fakes::TempDir::new("fiber-notes-diag");
    let diag = Arc::new(log::diag::Diag::new(
        diag_home.path(),
        log::diag::Process::Tui,
        log::diag::Level::Info,
        clock.clone(),
    ));
    let launch = tui::Launch {
        location: tui::LaunchLocation::Local {
            workspace: workspace.path().to_path_buf(),
            project: "notes-ws".to_owned(),
            git: false,
        },
        version: version.to_owned(),
        release_notes: notes,
        model: Some("test/model".to_owned()),
        logo_glyph: "⌇".to_owned(),
        rail_share: 15.0,
        panel_share: 21.0,
        panel_cards: vec!["session".to_owned()],
        ..Default::default()
    };
    let (done, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("notes-run".to_owned())
        .spawn(move || {
            let code = tui::run(slave, launch, connect, Box::new(|_| {}), clock, diag, None)
                .unwrap_or_else(|error| panic!("run: {error}"));
            done.send(code).unwrap_or(());
        })
        .unwrap();
    InProcess {
        run,
        hub,
        deadline,
        finished,
        _workspace: workspace,
        _diag_home: diag_home,
    }
}

/// A changelog with sections for other versions only: no `## 0.0.1`.
static NO_SECTION: &str = "# Changelog\n\n## 9.9.9\n\n- A section for another version.\n";

#[test]
fn release_notes_show_the_stub_view_when_the_version_has_no_section() {
    let InProcess {
        mut run,
        mut hub,
        deadline,
        finished,
        _workspace,
        _diag_home,
    } = in_process(120, 32, "0.0.1", NO_SECTION);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_1 = run.ready();
    wait_home_burst(&mut hub, deadline);
    let __pty_mark_2 = run.write(b"/release-notes\r");
    let no_notes = run.wait_screen(__pty_mark_2, "the no-notes view", |grid| {
        grid.contents.contains("No notes for this version")
            && !rows_with(grid, contract::releases::RELEASES).is_empty()
    });
    // The stub shows the releases page (`docs/tui.md`, "Swapped views",
    // "The release notes"): presence, not a count.
    assert!(
        !rows_with(&no_notes, contract::releases::RELEASES).is_empty(),
        "the releases url draws"
    );
    assert!(
        !no_notes.contents.contains("A section for another version"),
        "another version's section is not the stub"
    );
    // Esc returns to home; reopening shows the view again.
    let __pty_mark_3 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_3, "home again", |grid| {
        !grid.contents.contains("Release notes")
    });
    let __pty_mark_4 = run.write(b"/release-notes\r");
    run.wait_bytes(__pty_mark_4, FRAME_END, "the reopened frame");
    run.wait_screen(__pty_mark_4, "the reopened view", |grid| {
        grid.contents.contains("No notes for this version")
            && grid.rows.first().is_some_and(|header| {
                header.contains("Release notes")
                    && header.contains("/release-notes")
                    && !header.contains("Esc")
            })
            && grid.rows.iter().any(|row| row.contains("Esc close"))
    });
    // Open, close and reopen wrote no driver line to the hub.
    let hub_bytes = drain(&hub);
    assert!(
        hub_bytes.is_empty(),
        "the notes sent nothing to the hub: {:?}",
        String::from_utf8_lossy(&hub_bytes)
    );
    let __pty_mark_5 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_5, "the restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let code = deadline
        .recv(&finished)
        .expect("run returns under the deadline");
    assert_eq!(code, 0);
}

#[test]
fn synthetic_long_notes_wrap_and_page_on_a_narrow_pty() {
    let InProcess {
        mut run,
        mut hub,
        deadline,
        finished,
        _workspace,
        _diag_home,
    } = in_process(48, 14, "0.0.1", SYNTHETIC);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_9 = run.ready();
    // Home's one-shot `feed` and `recent` burst: only the test's own
    // actions may write after it.
    wait_home_burst(&mut hub, deadline);
    let __pty_mark_10 = run.write(b"/release-notes\r");
    run.wait_screen(__pty_mark_10, "the notes view", |grid| {
        grid.contents.contains("Release notes")
    });
    // The bullet draws its accent marker with hanging continuations.
    let mut prev = run.wait_screen(__pty_mark_10, "the wrapped bullet", |grid| {
        grid.rows.iter().any(|row| row.contains("• "))
            && grid.rows.iter().any(|row| row.starts_with("  "))
    });
    // Rows without actions take no focus, so the first PageDown changes
    // only the hidden selection. A second PageDown moves the body window;
    // changed rows prove the page advanced, while a tail proves it arrived.
    for tail in [
        "synthetic-bullet-one-tail",
        "synthetic-bullet-two-tail",
        "synthetic-para-tail",
        "synthetic-url-tail",
    ] {
        for _ in 0..10 {
            // The unbroken url splits across physical rows: join them to
            // read the tail whole.
            if prev.rows.join("").contains(tail) {
                break;
            }
            let __pty_mark_11 = run.write(b"\x1b[6~");
            let __pty_mark_12 = run.write(b"\x1b[6~");
            prev = run.wait_screen(__pty_mark_12, "the page frame", |next| {
                next.rows != prev.rows || next.rows.join("").contains(tail)
            });
        }
        assert!(prev.rows.join("").contains(tail), "paging reaches {tail}");
    }
    // Esc returns home; reopening shows the view again.
    let __pty_mark_13 = run.write(b"\x1b[27u");
    run.wait_screen(__pty_mark_13, "home again", |grid| {
        !grid.contents.contains("Release notes")
    });
    let __pty_mark_14 = run.write(b"/release-notes\r");
    run.wait_screen(__pty_mark_14, "the reopened view", |grid| {
        // Reopening starts at the top: the first bullet's tail shows
        // with no paging.
        grid.contents.contains("synthetic-bullet-one-tail")
    });
    // Open, scroll, close and reopen wrote no driver line to the hub:
    // the view is local, and this crate holds no HTTP client.
    let hub_bytes = drain(&hub);
    assert!(
        hub_bytes.is_empty(),
        "the notes sent nothing to the hub: {:?}",
        String::from_utf8_lossy(&hub_bytes)
    );
    let __pty_mark_15 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_15, "the restored terminal", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let code = deadline
        .recv(&finished)
        .expect("run returns under the deadline");
    assert_eq!(code, 0);
}
