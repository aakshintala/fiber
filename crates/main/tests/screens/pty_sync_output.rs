//! Binary-level tests of synchronized output (`docs/tui.md`,
//! "Performance"): every frame the terminal writes sits inside a matched
//! mode-2026 pair, and the harness snapshots only whole frames.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::io::Write;
use std::sync::mpsc;
use std::thread;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use fakes::ProviderServer;
use serde_json::{Value, json};
use support::pty::{KITTY_PUSH, TITLE};
use support::{
    Deadline, function_call, hello as hello_text, hello_inline_completed as hello, stream,
};

/// Installs a provider `fake` with model `m` on `openai-responses` at the
/// fake server, makes `fake/m` the configured model, and idles the hub
/// out a second after its last client leaves, so no hub lingers.
fn provider(setup: &support::Setup, server: &ProviderServer) {
    let source = setup.root.path().join("src");
    write(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    write(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [{"id": "m", "protocol": "openai-responses",
                "base_url": format!("{}/v1", server.url()), "context_window": 100000}]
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
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "hub": {"idle_exit_ms": 1000}}),
    );
}

/// Spawns `fiber` with `args` on a `cols` by `rows` terminal through the
/// shared driver, with `env` after the fake key in the child's
/// environment, so every run keeps today's key.
fn terminal(
    setup: &support::Setup,
    cols: u16,
    rows: u16,
    args: &[&str],
    env: &[(&str, &str)],
) -> support::pty::Run {
    let mut full = vec![("FIBER_TEST_FAKE_KEY", "sk-test")];
    full.extend(env.iter().copied());
    support::pty::Run::spawn(setup, cols, rows, args, &full)
}

/// Waits under the test's [`Deadline`] until `socket` exists or not, as
/// `present` says, naming `what` on expiry.
#[track_caller]
fn until_socket(deadline: Deadline, socket: &std::path::Path, present: bool, what: &str) {
    let socket = socket.to_owned();
    let (done, reached) = mpsc::channel();
    thread::spawn(move || {
        while socket.exists() != present {
            thread::yield_now();
        }
        done.send(()).unwrap_or(());
    });
    assert!(
        deadline.recv(&reached).is_ok(),
        "waited until the deadline for {what}"
    );
}

fn write(file: &std::path::Path, value: &Value) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, value.to_string()).unwrap();
}

/// Synchronized output's begin and end markers (DEC mode 2026).
const BEGIN: &[u8] = b"\x1b[?2026h";
const END: &[u8] = b"\x1b[?2026l";
/// The end of the setup writes: the graphics probe, the last sequence
/// `term::setup` sends.
const SETUP_END: &[u8] = b"\x1b_Gi=31,a=q,s=1,v=1,f=24,m=0;AAAA\x1b\\";
/// The start of the restore writes: popping kitty's keyboard flags, the
/// first sequence the quit path sends.
const RESTORE_START: &[u8] = b"\x1b[<u";
/// Kitty's keyboard-flags push: written once the loop sees the harness's
/// reply, wherever the frames are.
const PUSH: &[u8] = KITTY_PUSH;

#[test]
fn every_frame_is_wrapped_in_synchronized_output() {
    let setup = support::Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    provider(&setup, &server);
    let mut run = terminal(&setup, 120, 32, &[], &[]);
    run.wait_screen_any("the first frame and footer", |grid| {
        grid.contents.contains("›") && grid.contents.contains("Enter open")
    });
    let __pty_mark_1 = run.ready();
    let pre_resize = run.output().len();
    run.resize(40, 10);
    // The redrawn home at 40 by 10: the box moves to the bottom, with
    // the input line on row 5 and the footer hint on row 9. Only a redraw
    // at the new size lays the frame out this way.
    let grid = run.wait_screen(__pty_mark_1, "the redrawn grid at the new size", |grid| {
        grid.rows.len() == 10
            && grid
                .rows
                .get(5)
                .is_some_and(|row| row.trim() == "› /? for shortcuts")
            && grid.cell(4, 5).symbol == "/"
            && grid.cell(4, 5).inverse
            && grid
                .rows
                .get(9)
                .is_some_and(|row| row.contains("Enter open"))
    });
    assert_eq!(grid.cursor, (5, 4));
    // The hub `fiber` started is up before the quit, so `wait` sees it
    // idle out rather than start after the home is gone.
    until_socket(
        setup.deadline,
        &setup.hub_socket(),
        true,
        "the hub to start",
    );
    let __pty_mark_2 = run.write(b"\x03\x03");
    // No session runs, so no resume line follows: the restored primary
    // screen is the assertion.
    run.wait_screen(__pty_mark_2, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    assert_frames_wrapped(&output.terminal, pre_resize);
}

/// Asserts every frame write in `terminal` sits inside a matched
/// `?2026h`/`?2026l` pair: pairs never nest, the first frame owns the
/// first pair, and a pair completes after `pre_resize`, the output length
/// when the resize went out. A frame write is any byte between the end of
/// the setup sequences and the start of the restore writes other than an
/// OSC sequence (the title, the pointer shape), a bell, or kitty's
/// keyboard-flags push.
fn assert_frames_wrapped(terminal: &[u8], pre_resize: usize) {
    let setup_end = terminal
        .windows(SETUP_END.len())
        .position(|window| window == SETUP_END)
        .map(|at| at + SETUP_END.len())
        .expect("the setup writes end with the graphics probe");
    assert!(
        terminal[..setup_end]
            .windows(b"\x1b[?1049h".len())
            .any(|window| window == b"\x1b[?1049h"),
        "the setup writes start on the alternate screen"
    );
    let restore_start = terminal[setup_end..]
        .windows(RESTORE_START.len())
        .position(|window| window == RESTORE_START)
        .map(|at| setup_end + at)
        .expect("the quit path leaves the alternate screen");
    let frame = &terminal[setup_end..restore_start];
    let mut depth = 0;
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut begin_at: Option<usize> = None;
    let mut first_title = None;
    let mut at = 0;
    while at < frame.len() {
        let rest = &frame[at..];
        if rest.starts_with(BEGIN) {
            assert_eq!(depth, 0, "synchronized-output pairs never nest");
            depth = 1;
            begin_at = Some(setup_end + at);
            at += BEGIN.len();
        } else if rest.starts_with(END) {
            assert_eq!(depth, 1, "every end marker closes a block");
            depth = 0;
            pairs.push((begin_at.take().unwrap_or(setup_end + at), setup_end + at));
            at += END.len();
        } else if rest.starts_with(b"\x1b]") {
            let end = osc_end(rest).expect("every OSC sequence is terminated");
            if rest.starts_with(TITLE) && first_title.is_none() {
                first_title = Some(setup_end + at);
            }
            at += end;
        } else if rest.starts_with(b"\x07") {
            at += 1;
        } else if rest.starts_with(PUSH) {
            at += PUSH.len();
        } else {
            assert_eq!(
                depth, 1,
                "every frame write sits inside a synchronized-output pair"
            );
            at += 1;
        }
    }
    assert_eq!(depth, 0, "no synchronized-output block is left open");
    assert!(
        pairs.len() >= 2,
        "the first frame and the redraw each take a pair"
    );
    let first_title = first_title.expect("the first frame writes its title");
    assert_eq!(
        pairs.iter().filter(|(_, end)| *end <= first_title).count(),
        1,
        "the first frame owns the first pair"
    );
    assert!(
        pairs.first().is_some_and(|(begin, _)| *begin >= setup_end),
        "the first pair starts after the setup writes"
    );
    assert!(
        pairs.iter().any(|(_, end)| *end > pre_resize),
        "a pair completes after the resize went out"
    );
}

/// The length of the OSC sequence `bytes` starts with, through its
/// terminator: BEL, or ESC backslash.
fn osc_end(bytes: &[u8]) -> Option<usize> {
    let mut at = 2;
    while at < bytes.len() {
        if bytes[at] == 0x07 {
            return Some(at + 1);
        }
        if bytes[at] == 0x5c && bytes.get(at.wrapping_sub(1)) == Some(&0x1b) {
            return Some(at + 1);
        }
        at += 1;
    }
    None
}

/// A stream split inside a synchronized block yields no snapshot until
/// the block closes: the grid still shows the pre-block screen after the
/// begin marker and more text, and shows the whole block once it ends.
#[test]
fn the_harness_snapshots_only_whole_frames() {
    let mut shared = support::pty::Shared::new(20, 5);
    let blank = shared.grid().contents.clone();
    shared.publish(b"\x1b[?2026hold");
    assert_eq!(
        shared.grid().contents,
        blank,
        "no snapshot lands while the block is open"
    );
    shared.publish(b"more");
    assert_eq!(
        shared.grid().contents,
        blank,
        "no snapshot lands while the block is open"
    );
    shared.publish(b"\x1b[?2026l");
    assert!(
        shared.grid().contents.contains("oldmore"),
        "the closed block snapshots at once: {:?}",
        shared.grid().contents,
    );
}

/// A begin marker split across two reads still opens the block: at every
/// split offset the grid waits for the end marker.
#[test]
fn the_harness_joins_a_marker_split_across_reads() {
    for split in 1..BEGIN.len() {
        let mut shared = support::pty::Shared::new(20, 5);
        let blank = shared.grid().contents.clone();
        shared.publish(&BEGIN[..split]);
        shared.publish(&[&BEGIN[split..], b"x"].concat());
        assert_eq!(
            shared.grid().contents,
            blank,
            "no snapshot lands with the block open at split {split}"
        );
        shared.publish(END);
        assert!(
            shared.grid().contents.contains('x'),
            "the closed block snapshots at split {split}"
        );
    }
}

/// A stream marker already present before input cannot satisfy a wait
/// starting at that input's mark. The second occurrence is split across
/// reader chunks after a complete prefix has proved the first chunk landed.
#[test]
fn byte_marks_start_at_the_write_and_match_across_reads() {
    let (_setup, mut run, mut terminal) = attached_run();
    terminal.write_all(b"marker").unwrap();
    let first = run.wait_bytes_any(b"marker", "the earlier marker");
    assert_eq!(first.byte(), b"marker".len());

    let from = run.write(b"input");
    assert_eq!(from.byte(), first.byte());
    run.wait_bytes(from, b"input", "the input echo");
    terminal.write_all(b"markerab").unwrap();
    let __pty_mark_3 = run.wait_bytes(from, b"markerab", "the split marker prefix");
    terminal.write_all(b"c").unwrap();
    let matched = run.wait_bytes(from, b"markerabc", "the marker split across reads");
    assert_eq!(
        matched.byte(),
        from.byte() + b"input".len() + b"markerabc".len()
    );
    assert!(matched.byte() > from.byte());
}

/// Two markers both search from the same pre-marker mark, regardless of
/// which one arrives first.
#[test]
fn byte_marks_preserve_either_marker_order() {
    for (first_marker, second_marker) in [
        (b"second".as_slice(), b"first".as_slice()),
        (b"first".as_slice(), b"second".as_slice()),
    ] {
        let (_setup, mut run, mut terminal) = attached_run();
        terminal.write_all(b"baseline").unwrap();
        let from = run.wait_bytes_any(b"baseline", "the baseline marker");
        terminal.write_all(first_marker).unwrap();
        terminal.write_all(second_marker).unwrap();
        let first = run.wait_bytes(from, first_marker, "the first marker");
        let second = run.wait_bytes(from, second_marker, "the second marker");
        assert_eq!(first.byte(), from.byte() + first_marker.len());
        assert_eq!(
            second.byte(),
            from.byte() + first_marker.len() + second_marker.len()
        );
    }
}

/// The finished-title match carries the last frame completed before its
/// bytes, even when frame and title share a reader chunk.
#[test]
fn a_finished_title_mark_pairs_with_its_complete_frame() {
    let (_setup, mut run, mut terminal) = attached_run();
    terminal.write_all(b"before").unwrap();
    let from = run.wait_bytes_any(b"before", "the preceding output");
    let output = [frame("▣ completed"), support::pty::FINISHED_TITLE.to_vec()].concat();
    terminal.write_all(&output).unwrap();

    let finished = run.wait_bytes(from, support::pty::FINISHED_TITLE, "the finished title");
    assert_eq!(finished.byte(), b"before".len() + output.len());
    assert_eq!(finished.frame(), from.frame() + 1);
    let paired = run.turn_finished(from);
    assert_eq!(paired.byte(), finished.byte());
    assert_eq!(paired.frame(), finished.frame());
    run.wait_screen(
        paired,
        "the completed frame paired with its title",
        |grid| grid.contents.contains("▣ completed"),
    );
}

/// The first screen wait after `ready()` accepts the complete frame already
/// paired with the title, though no frame follows it.
#[test]
fn the_first_screen_wait_after_ready_accepts_the_frame_at_the_mark() {
    let (_setup, mut run, mut terminal) = attached_run();
    terminal
        .write_all(&[frame("home chip"), TITLE.to_vec()].concat())
        .unwrap();

    let ready = run.ready();
    assert!(ready.frame() > 0, "a frame precedes the title");
    run.wait_screen(ready, "the frame paired with the title", |grid| {
        grid.contents.contains("home chip")
    });
}

/// A write mark stays strict: a screen wait from it does not answer on the
/// frame at its boundary, only on a frame after it. The wait runs with that
/// frame the latest published and the predicate accepting it, so it answers
/// only if the floor lets the frame at the mark through. The later frame is
/// written once the wait reports it has inspected the frame at the mark and
/// is about to block, never on a guess of how long that takes.
#[test]
fn a_write_mark_still_needs_a_frame_after_it() {
    enum Event {
        Pending,
        Answered(Box<support::pty::Grid>),
    }

    let (setup, mut run, mut terminal) = attached_run();
    terminal.write_all(&frame("stale")).unwrap();
    let mark = run.wait_bytes_any(END, "the stale frame's end");
    assert!(mark.frame() > 0, "a frame precedes the mark");

    let (events, seen) = mpsc::channel();
    let grid = thread::scope(|scope| {
        let pending = events.clone();
        let run = &mut run;
        scope.spawn(move || {
            let grid = run.wait_screen_pending(
                mark,
                "a frame after the mark",
                |grid| grid.contents.contains("stale") || grid.contents.contains("fresh"),
                || pending.send(Event::Pending).unwrap_or(()),
            );
            events.send(Event::Answered(Box::new(grid))).unwrap_or(());
        });
        match setup
            .deadline
            .recv_or_fail(&seen, "the wait to inspect the frame at the mark")
        {
            Event::Pending => {}
            Event::Answered(grid) => panic!(
                "the wait answered on the frame at the mark: {:?}",
                // settled: the "a frame after the mark" wait returned this grid, with no input since.
                grid.contents
            ),
        }
        terminal.write_all(&frame("fresh")).unwrap();
        loop {
            if let Event::Answered(grid) = setup.deadline.recv_or_fail(&seen, "the wait to answer")
            {
                break grid;
            }
        }
    });
    assert!(
        // settled: asserts which frame the wait returned; the grid is the wait's own result
        grid.contents.contains("fresh"),
        "the wait answered on {:?}",
        // settled: asserts which frame the wait returned; the grid is the wait's own result
        grid.contents
    );
}

/// The ready mark's floor admits its paired frame and nothing earlier is
/// invented: the frame before it stays below the floor.
#[test]
fn the_ready_mark_admits_its_paired_frame_only() {
    let (_setup, mut run, mut terminal) = attached_run();
    terminal
        .write_all(&[frame("first"), frame("home chip"), TITLE.to_vec()].concat())
        .unwrap();

    let ready = run.ready();
    assert!(ready.frame() > 1, "two frames precede the title");
    assert!(ready.admits(ready.frame()));
    assert!(!ready.admits(ready.frame() - 1));
}

/// The lowered floor does not lower the predicate: a screen without the
/// chip at the ready mark is inspected and rejected, and the wait returns
/// only the later frame that shows it. The chip frame is written from the
/// predicate's first call, so it exists only after the chipless frame was
/// rejected, in every run.
#[test]
fn the_first_screen_wait_after_ready_still_rejects_a_chipless_screen() {
    let (_setup, mut run, mut terminal) = attached_run();
    terminal
        .write_all(&[frame("empty"), TITLE.to_vec()].concat())
        .unwrap();
    let ready = run.ready();

    let mut seen = Vec::new();
    let grid = run.wait_screen(ready, "the home chip", |grid| {
        seen.push(grid.contents.clone());
        if seen.len() == 1 {
            terminal.write_all(&frame("home chip")).unwrap();
        }
        grid.contents.contains("home chip")
    });
    assert!(
        seen[0].contains("empty") && !seen[0].contains("home chip"),
        "the first inspection was not the chipless frame: {seen:?}"
    );
    assert!(
        // settled: the "the home chip" wait returned this grid, with no input since.
        grid.contents.contains("home chip"),
        "the chipless frame was accepted: {:?}",
        // settled: the "the home chip" wait returned this grid, with no input since.
        grid.contents
    );
}

/// A title mark inside one reader chunk pairs with the last frame completed
/// before its bytes, not a later frame completed in that same chunk.
#[test]
fn a_finished_title_mark_pairs_with_its_preceding_frame_in_one_chunk() {
    let mut shared = support::pty::Shared::new(20, 5);
    shared.publish(b"before");
    let from = shared
        .match_mark_any(b"before")
        .expect("the preceding output has a mark");
    let output = [
        frame("completed"),
        support::pty::FINISHED_TITLE.to_vec(),
        frame("later"),
    ]
    .concat();
    shared.publish(&output);

    let finished = shared
        .match_mark(from, support::pty::FINISHED_TITLE)
        .expect("the finished title follows the completed frame");
    assert_eq!(finished.frame(), from.frame() + 1);
    assert_eq!(shared.frame(), finished.frame() + 1);
    // settled: the same-chunk title-frame pairing puts `later` after the title's paired frame.
    assert!(shared.grid().contents.contains("later"));
}

/// A finished title may precede the completed paint; the helper waits for
/// the first complete frame at or after the title under its single bound.
#[test]
fn turn_finished_pairs_with_the_first_frame_after_its_title() {
    let (_setup, mut run, mut terminal) = attached_run();
    terminal.write_all(b"before").unwrap();
    let from = run.wait_bytes_any(b"before", "the preceding output");
    let still_working = frame("⠋ Working");
    let completed = frame("▣ completed");
    let output = [
        still_working.clone(),
        support::pty::FINISHED_TITLE.to_vec(),
        completed,
    ]
    .concat();
    terminal.write_all(&output).unwrap();

    let finished = run.turn_finished(from);
    assert_eq!(
        finished.byte(),
        b"before".len() + still_working.len() + support::pty::FINISHED_TITLE.len()
    );
    assert_eq!(finished.frame(), from.frame() + 1);
    // settled: turn_finished returned only after the first post-title frame showed completion.
    assert!(run.screen().contents.contains("▣ completed"));
}

/// A title match's Mark keeps the last frame completed before its bytes,
/// while a later frame in the same reader chunk is still published.
#[test]
fn a_title_mark_retains_the_preceding_frame_generation_in_one_chunk() {
    let mut shared = support::pty::Shared::new(20, 5);
    shared.publish(b"before");
    let from = shared
        .match_mark_any(b"before")
        .expect("the preceding output has a mark");
    let output = [
        frame("completed"),
        support::pty::FINISHED_TITLE.to_vec(),
        frame("later"),
    ]
    .concat();
    shared.publish(&output);

    let finished = shared
        .match_mark(from, support::pty::FINISHED_TITLE)
        .expect("the finished title follows the completed frame");
    assert_eq!(finished.frame(), from.frame() + 1);
    assert_eq!(shared.frame(), finished.frame() + 1);
    // settled: the same-chunk title-frame pairing puts `later` after the title's paired frame.
    assert!(shared.grid().contents.contains("later"));
}

/// The first frame after a finished title is authoritative: an incomplete
/// paint fails immediately rather than waiting for a later completed frame.
#[test]
fn turn_finished_fails_immediately_when_its_first_post_title_frame_is_incomplete() {
    let (_setup, mut run, mut terminal) = attached_run();
    let from = run.write(b"request");
    terminal
        .write_all(
            &[
                frame("⠋ Working"),
                support::pty::FINISHED_TITLE.to_vec(),
                frame("⠋ Working"),
                frame("▣ completed"),
            ]
            .concat(),
        )
        .unwrap();

    let failure =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run.turn_finished(from)))
            .expect_err("the first frame after the title does not show a completed turn");
    let message = failure
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| failure.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(
        message
            .contains("first decisive frame after the finished title shows the turn still running"),
        "failure names the incomplete post-title frame: {message}"
    );
}

/// If output ends after the title but before a following complete frame,
/// the helper reports that it cannot prove completion.
#[test]
fn turn_finished_fails_when_the_terminal_ends_before_its_post_title_frame() {
    let (_setup, mut run, mut terminal) = attached_run();
    let from = run.write(b"request");
    terminal
        .write_all(&[BEGIN, support::pty::FINISHED_TITLE].concat())
        .unwrap();
    drop(terminal);

    let failure =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run.turn_finished(from)))
            .expect_err("the terminal ended before publishing a frame after its title");
    let message = failure
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| failure.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(
        message.contains("terminal ended while waiting for the finished title and its completed frame; last frame:"),
        "failure names the incomplete terminal stream: {message}"
    );
}

/// A synchronized frame advances the published generation only at its
/// complete end marker, including when either marker is split across reads.
#[test]
fn the_frame_generation_advances_only_after_a_complete_synchronized_snapshot() {
    for begin_split in 1..BEGIN.len() {
        for end_split in 1..END.len() {
            let mut shared = support::pty::Shared::new(20, 5);
            let initial = shared.frame();
            shared.publish(&BEGIN[..begin_split]);
            assert_eq!(shared.frame(), initial + 1, "partial begin {begin_split}");
            shared.publish(&[&BEGIN[begin_split..], b"completed"].concat());
            assert_eq!(
                shared.frame(),
                initial + 1,
                "open frame after begin {begin_split}"
            );
            shared.publish(&END[..end_split]);
            assert_eq!(shared.frame(), initial + 1, "partial end {end_split}");
            shared.publish(&END[end_split..]);
            assert_eq!(
                shared.frame(),
                initial + 2,
                "closed frame {begin_split}/{end_split}"
            );
        }
    }
}

/// An unmarked stream publishes one complete grid for every read.
#[test]
fn an_unmarked_read_advances_one_complete_frame() {
    let mut shared = support::pty::Shared::new(20, 5);
    let initial = shared.frame();
    shared.publish(b"a");
    assert_eq!(shared.frame(), initial + 1);
    shared.publish(b"b");
    assert_eq!(shared.frame(), initial + 2);
}

fn attached_run() -> (support::Setup, support::pty::Run, std::fs::File) {
    let setup = support::Setup::new();
    let terminal = support::pty::open(20, 5);
    let run = support::pty::Run::attach(terminal.main.into(), 20, 5, setup.deadline);
    (setup, run, terminal.terminal)
}

/// The live grid's text.
fn live(shared: &support::pty::Shared) -> String {
    // settled: the caller's publish returned, so no reader thread races
    shared.grid().contents
}

/// The retained frame's text, if one is kept.
fn kept(shared: &support::pty::Shared) -> Option<String> {
    // settled: the caller's publish returned, so no reader thread races
    shared.retained().map(|grid| grid.contents)
}

/// One synchronized frame drawing `text` at the home position.
fn frame(text: &str) -> Vec<u8> {
    [BEGIN, b"\x1b[H", text.as_bytes(), END].concat()
}

/// One synchronized frame that clears the screen.
fn clearing_frame() -> Vec<u8> {
    [BEGIN, b"\x1b[2J\x1b[H", END].concat()
}

/// A read holding a frame that draws the armed needle and the frame that
/// clears it keeps the first: the live grid shows only the last frame.
#[test]
fn a_retained_frame_survives_a_later_frame_in_the_same_read() {
    let mut shared = support::pty::Shared::new(20, 5);
    shared.retain("notice");
    shared.publish(&[frame("notice"), clearing_frame()].concat());
    let live = live(&shared);
    assert!(
        !live.contains("notice"),
        "the live grid shows the clearing frame: {live:?}",
    );
    let kept = kept(&shared).expect("the notice frame is retained");
    assert!(
        kept.contains("notice"),
        "the retained grid is the notice frame: {kept:?}",
    );
}

/// Closing one frame and opening the next publishes the closed frame at
/// once; the open tail holds only what follows.
#[test]
fn a_retained_frame_survives_the_next_frame_opening_in_the_same_read() {
    let mut shared = support::pty::Shared::new(20, 5);
    shared.retain("notice");
    shared.publish(&[frame("notice"), BEGIN.to_vec(), b"\x1b[2Jpart".to_vec()].concat());
    let live_grid = live(&shared);
    assert!(
        live_grid.contains("notice") && !live_grid.contains("part"),
        "the live grid shows the closed frame, not the open tail: {live_grid:?}",
    );
    let kept_grid = kept(&shared).expect("the notice frame is retained");
    assert!(
        kept_grid.contains("notice") && !kept_grid.contains("part"),
        "the retained grid is the closed frame alone: {kept_grid:?}",
    );

    let mut split = support::pty::Shared::new(20, 5);
    split.retain("notice");
    split.publish(&[frame("notice"), BEGIN.to_vec()].concat());
    split.publish(b"\x1b[2Jpart");
    assert_eq!(
        live(&split),
        live_grid,
        "splitting the read leaves the same live grid",
    );
    assert_eq!(
        kept(&split),
        Some(kept_grid),
        "splitting the read leaves the same retained grid",
    );
}

/// The closing marker split across two reads still closes the frame at the
/// offset of its last byte, so the retained grid holds the frame and none
/// of what follows.
#[test]
fn a_retained_frame_survives_a_closing_marker_split_across_reads() {
    for split in 1..END.len() {
        let mut shared = support::pty::Shared::new(20, 5);
        shared.retain("notice");
        let first = [BEGIN, b"\x1b[Hnotice", &END[..split]].concat();
        let second = [&END[split..], &clearing_frame()].concat();
        shared.publish(&first);
        assert!(
            kept(&shared).is_none(),
            "the frame is still open at split {split}"
        );
        shared.publish(&second);
        let kept = kept(&shared)
            .unwrap_or_else(|| panic!("the notice frame is retained at split {split}"));
        assert!(
            kept.contains("notice"),
            "the retained grid is the notice frame at split {split}: {kept:?}",
        );
        assert!(
            !live(&shared).contains("notice"),
            "the live grid shows the clearing frame at split {split}"
        );
    }
}

/// A stream without mode 2026 snapshots after every read, as before.
#[test]
fn the_harness_snapshots_a_stream_without_markers_after_each_read() {
    let mut shared = support::pty::Shared::new(20, 5);
    shared.publish(b"a");
    assert!(
        shared.grid().contents.contains('a'),
        "the first read snapshots: {:?}",
        shared.grid().contents,
    );
    shared.publish(b"b");
    assert!(
        shared.grid().contents.contains("ab"),
        "the second read snapshots: {:?}",
        shared.grid().contents,
    );
}

/// Kitty's graphics-probe reply the test writes once the probe is on the
/// wire: the harness answers the keyboard, attributes and theme queries,
/// but nothing kitty-specific, so the test speaks for the terminal
/// (`docs/tui.md`, "Images").
const PROBE_REPLY: &[u8] = b"\x1b_Gi=31;OK\x07";

/// The logo's bytes, compiled in: the read tool passes a PNG through at
/// its own bytes, so the display transmit chunks them over the wire.
const LOGO: &[u8] = include_bytes!("../../../../research/site-prototype/fiber-logo.png");

/// The provider answering a `read` of `pic.png`, then closing the turn.
fn image_read_script() -> [fakes::Response; 2] {
    [
        stream(&[function_call(
            "call_read",
            "read",
            &json!({"path": "pic.png"}),
        )]),
        hello_text(),
    ]
}

/// The transmit payloads on `wire` in order, asserting the chunk flags:
/// the first chunk's control data carries the PNG format, every chunk
/// but the last says more follow, and the last says none.
fn transmit_payloads(wire: &str) -> Vec<&str> {
    // The logo's own transmit (`f=32`, id 30) shares the wire: select the
    // inline PNG transmit (`f=100`) by format, so the chunk walk and the
    // payload comparison below cover the image's bytes.
    let first = wire.find("Ga=t,f=100,").expect("the transmit went out");
    assert!(
        wire[first..].starts_with("Ga=t,f=100,"),
        "the transmit carries the PNG format: {wire:?}"
    );
    let mut at = first + wire[first..].find(';').expect("the control data ends") + 1;
    assert!(
        wire[first..at].ends_with("m=1;"),
        "the first chunk says more: {wire:?}"
    );
    let mut payloads = Vec::new();
    loop {
        let tail = &wire[at..];
        let end = at
            + tail.find("\x1b\\").unwrap_or_else(|| {
                panic!("each chunk ends: {at} in {} bytes: {tail:?}", wire.len())
            });
        payloads.push(&wire[at..end]);
        at = end + "\x1b\\".len();
        if wire[at..].starts_with("\x1b_Gm=0;") {
            at += "\x1b_Gm=0;".len();
            let end = at + wire[at..].find("\x1b\\").expect("the last chunk ends");
            payloads.push(&wire[at..end]);
            break;
        }
        assert!(
            wire[at..].starts_with("\x1b_Gm=1;"),
            "a middle chunk says more: {wire:?}"
        );
        at += "\x1b_Gm=1;".len();
    }
    payloads
}

/// An inline image's journey to the wire: with `tui.inline_images` on, a
/// tool result carrying a PNG draws its placeholder grid, and the
/// answered display fetch transmits the PNG in chunks and places it,
/// with the placeholder cells in the frame (`docs/tui.md`, "Images").
#[test]
fn an_inline_image_transmits_places_and_draws_placeholders() {
    let setup = support::Setup::new();
    // Big enough to chunk: its thousands of bytes span more than one
    // 4096-byte kitty chunk once stored.
    let logo = LOGO.to_vec();
    assert!(
        logo.len() > 3 * 1024,
        "the logo spans chunks: {} bytes",
        logo.len()
    );
    std::fs::write(setup.workspace().join("pic.png"), &logo).unwrap();
    let server = ProviderServer::start(image_read_script()).unwrap();
    provider(&setup, &server);
    std::fs::write(
        setup.home().join("config.json"),
        json!({
            "model": "fake/m",
            "hub": {"idle_exit_ms": 1000},
            "tui": {"inline_images": true},
        })
        .to_string(),
    )
    .unwrap();
    let mut run = terminal(&setup, 60, 24, &[], &[]);
    run.wait_screen_any("the first frame", |grid| grid.contents.contains("›"));
    let __pty_mark_5 = run.ready();
    // The probe went out with setup: answer it, and the images size to
    // the placeholder grid.
    let __pty_mark_6 = run.wait_bytes_any(SETUP_END, "the graphics probe");
    let __pty_mark_7 = run.write(PROBE_REPLY);
    // The turn's tool result carries the PNG: its grid draws inline.
    let __pty_mark_8 = run.write(b"look at the logo\r");
    let __pty_mark_9 = run.turn_finished(__pty_mark_8);
    // The call's group opens, and the image draws its grid under the
    // ledger row: only a drawn grid queues its display fetch. The grid,
    // not the raw wire, carries the caption: the wire splits short
    // mixed-style rows into positioned runs.
    let __pty_mark_10 = run.write(b"\x0f");
    let grid = run.wait_screen(__pty_mark_10, "the inline grid", |grid| {
        grid.contents.contains("· 640×160")
    });
    assert!(
        grid.contents.contains("· 640×160"),
        "the caption names the logged size"
    );
    // The place follows the whole transmit out of the post-draw drain, so
    // waiting for the image's place sees every chunk: the logo's earlier
    // place (id 30) would end the wait before the image transmits.
    let __pty_mark_11 = run.wait_bytes(__pty_mark_10, b"Ga=p,U=1,i=1,", "the display place");
    let wire = String::from_utf8_lossy(&run.output()).into_owned();
    // The transmit payload is the stored artifact's bytes in base64,
    // chunked at 4096: reassemble the wire chunks and compare.
    let id = support::journey::only_session(&setup);
    let stored: Vec<std::path::PathBuf> =
        std::fs::read_dir(support::session_dir(&setup, &id).join("artifacts"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
    assert_eq!(stored.len(), 1, "one stored image: {stored:?}");
    let expected = STANDARD.encode(std::fs::read(&stored[0]).unwrap());
    let payloads = transmit_payloads(&wire);
    assert!(payloads.len() >= 2, "the payload chunks: {wire:?}");
    assert_eq!(
        payloads.concat(),
        expected,
        "the wire carries the artifact's bytes"
    );
    // The transmit and the place go out, the place bound to the
    // placeholders under the image's id: a 56-column conversation at a
    // 10 by 20 cell grids 640 by 160 at 22 by 2.
    wire.find("Ga=t,f=100,").expect("the transmit went out");
    let placed = wire.find("Ga=p,U=1,i=1,").expect("the place went out");
    assert!(
        wire[placed..].starts_with("Ga=p,U=1,i=1,c=22,r=2"),
        "the place binds the placeholders: {wire:?}"
    );
    // The frame's placeholder cells drew: the image moves with the text
    // through Unicode placeholders.
    assert!(wire.contains("\u{10EEEE}"), "placeholder cells drew");
    // Closing the session quits cleanly off the alternate screen.
    let __pty_mark_12 = run.write(b"/close\r");
    support::pty::until_hub_exits(
        setup.deadline,
        &setup.session_socket(&id),
        std::path::Path::new(""),
        "the closed session to exit",
    );
    let __pty_mark_13 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_13, "the restored primary screen", |screen| {
        !screen.alternate_screen && !screen.hide_cursor
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}
