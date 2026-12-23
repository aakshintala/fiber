#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failure is the test's"
)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use contract::clock::Clock;
use fakes::{Deadline, clock::FakeClock};
use support::clock::Sleep;

use super::settle;
use super::{FIRST_FRAME_READY, IDLE_READY};

use crate::linux::Counts;
use crate::pty::{OFFER_NEEDLE, Terminal};
use crate::run::PROBE;
use crate::run::{Proc, System};

/// debt: keep this benchmark-local test driver below 100 lines; upgrade when
/// keeper test helpers move into shared test support without crossing the
/// ruling's fence.
enum RefreshEvent {
    Read,
    Slept,
    Done(Result<(), String>),
}

fn refresh_wait(
    within: Duration,
    mut reader: impl FnMut() -> Result<bool, String> + Send + 'static,
) -> (
    Arc<FakeClock>,
    thread::JoinHandle<()>,
    mpsc::Receiver<RefreshEvent>,
) {
    let clock = FakeClock::with_sleep(Sleep::Waits);
    let (tx, rx) = mpsc::channel();
    // The wait's clock: parks the worker for each poll pause; `step` proves
    // the named worker is parked before advancing the fake clock.
    let worker_clock = fakes::Overridden::wrap(&clock);
    let slept = tx.clone();
    *support::lock(&worker_clock.on_sleep) = Some(Box::new(move |duration, sleep| {
        // This signal proves the worker passed its expiry check and is
        // waiting on this clock before the test advances fake time.
        slept.send(RefreshEvent::Slept).unwrap_or(());
        sleep(duration);
    }));
    let worker = thread::spawn(move || {
        let result = crate::run::poll(
            &worker_clock,
            within,
            "models.dev refresh thread to exit",
            || {
                tx.send(RefreshEvent::Read).unwrap_or(());
                reader()
            },
        );
        tx.send(RefreshEvent::Done(result)).unwrap_or(());
    });
    (clock, worker, rx)
}

fn event(rx: &mpsc::Receiver<RefreshEvent>, expected: &'static str) -> RefreshEvent {
    Deadline::after(Duration::from_secs(30)).recv_or_fail(rx, expected)
}

fn step(clock: &FakeClock, worker: &thread::JoinHandle<()>, offset: Duration) {
    let deadline = Deadline::after(Duration::from_secs(30));
    clock.advance_when_parked(
        Some(clock.origin() + offset),
        Some(worker.thread().id()),
        PROBE,
        &deadline,
    );
}

#[test]
fn an_absent_models_dev_thread_skips_the_clock_wait() {
    let (clock, worker, rx) = refresh_wait(Duration::from_secs(30), || Ok(true));
    assert!(matches!(
        event(&rx, "the initial thread snapshot"),
        RefreshEvent::Read
    ));
    assert!(matches!(
        event(&rx, "the completed refresh wait"),
        RefreshEvent::Done(Ok(()))
    ));
    worker.join().unwrap();
    assert!(clock.parked().is_empty());
}

#[test]
fn a_present_models_dev_thread_waits_until_the_snapshot_is_absent() {
    // The next snapshot follows the wait completed under the injected clock.
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let (clock, worker, rx) = refresh_wait(Duration::from_secs(30), move || {
        let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(call == 1)
    });
    assert!(matches!(
        event(&rx, "the initial thread snapshot"),
        RefreshEvent::Read
    ));
    assert!(matches!(event(&rx, "the poll sleep"), RefreshEvent::Slept));
    step(&clock, &worker, PROBE);
    assert!(matches!(
        event(&rx, "the absent thread snapshot"),
        RefreshEvent::Read
    ));
    assert!(matches!(
        event(&rx, "the completed refresh wait"),
        RefreshEvent::Done(Ok(()))
    ));
    worker.join().unwrap();
}

#[test]
fn a_refresh_still_present_at_the_deadline_fails_the_wait() {
    // Snapshot/wait order is controlled by the injected clock.
    let (clock, worker, rx) = refresh_wait(2 * PROBE, || Ok(false));
    for offset in [Duration::ZERO, PROBE] {
        assert!(matches!(
            event(&rx, "the thread snapshot"),
            RefreshEvent::Read
        ));
        assert!(matches!(event(&rx, "the poll sleep"), RefreshEvent::Slept));
        step(&clock, &worker, offset + PROBE);
    }
    assert!(matches!(
        event(&rx, "the deadline thread snapshot"),
        RefreshEvent::Read
    ));
    match event(&rx, "refresh wait deadline") {
        RefreshEvent::Done(Err(error)) => assert!(
            error.contains("timed out waiting for models.dev refresh thread to exit"),
            "{error}"
        ),
        RefreshEvent::Read | RefreshEvent::Slept | RefreshEvent::Done(Ok(())) => {
            panic!("the refresh did not fail at its deadline")
        }
    }
    worker.join().unwrap();
}

#[test]
fn a_thread_snapshot_read_error_fails_without_retry() {
    let (clock, worker, rx) = refresh_wait(Duration::from_secs(30), || {
        Err("procfs read failed".to_owned())
    });
    assert!(matches!(
        event(&rx, "the initial thread snapshot"),
        RefreshEvent::Read
    ));
    match event(&rx, "refresh thread snapshot error") {
        RefreshEvent::Done(Err(error)) => assert_eq!(error, "procfs read failed"),
        RefreshEvent::Read | RefreshEvent::Slept | RefreshEvent::Done(Ok(())) => {
            panic!("the refresh read error was not returned")
        }
    }
    worker.join().unwrap();
    assert!(clock.parked().is_empty());
}

enum StatusGitEvent {
    Snapshot,
    Slept,
    WindowOpened,
    Done(Result<(), String>),
}

fn status_git_event(rx: &mpsc::Receiver<StatusGitEvent>, expected: &'static str) -> StatusGitEvent {
    Deadline::after(Duration::from_secs(30)).recv_or_fail(rx, expected)
}

fn scripted_status_git_window(
    snapshots: Vec<BTreeMap<u32, Counts>>,
) -> (
    Arc<FakeClock>,
    thread::JoinHandle<()>,
    mpsc::Receiver<StatusGitEvent>,
) {
    let clock = FakeClock::with_sleep(Sleep::Waits);
    let (tx, rx) = mpsc::channel();
    let worker_clock = fakes::Overridden::wrap(&clock);
    let parked = tx.clone();
    *support::lock(&worker_clock.on_sleep) = Some(Box::new(move |duration, sleep| {
        parked.send(StatusGitEvent::Slept).unwrap_or(());
        sleep(duration);
    }));
    let worker = thread::spawn(move || {
        let mut snapshots = snapshots.into_iter();
        let mut notes = Vec::new();
        let result = super::after_status_git_exit(
            &worker_clock,
            || {
                tx.send(StatusGitEvent::Snapshot).unwrap_or(());
                snapshots
                    .next()
                    .ok_or_else(|| "past the scripted status-git snapshots".to_owned())
            },
            &mut notes,
            |_| {
                tx.send(StatusGitEvent::WindowOpened).unwrap_or(());
                Ok(())
            },
        );
        tx.send(StatusGitEvent::Done(result)).unwrap_or(());
    });
    (clock, worker, rx)
}

#[test]
fn the_idle_window_opens_only_after_status_git_is_absent() {
    let sleeping = BTreeMap::from([(
        4122,
        Counts {
            voluntary: 7,
            involuntary: 2,
            name: Some("status-git".to_owned()),
            state: 'S',
        },
    )]);
    let (clock, worker, rx) =
        scripted_status_git_window(vec![sleeping.clone(), sleeping, BTreeMap::new()]);

    assert!(matches!(
        status_git_event(&rx, "the first status-git snapshot"),
        StatusGitEvent::Snapshot
    ));
    assert!(matches!(
        status_git_event(&rx, "the status-git poll park"),
        StatusGitEvent::Slept
    ));
    // The status-git wait thread signals this park only after reading the
    // still-sleeping snapshot; the event proves it is waiting on fake time.
    step(&clock, &worker, PROBE);
    assert!(matches!(
        status_git_event(&rx, "the second status-git snapshot"),
        StatusGitEvent::Snapshot
    ));
    assert!(matches!(
        status_git_event(&rx, "the next status-git poll park"),
        StatusGitEvent::Slept
    ));
    step(&clock, &worker, 2 * PROBE);
    assert!(matches!(
        status_git_event(&rx, "the absent status-git snapshot"),
        StatusGitEvent::Snapshot
    ));
    assert!(matches!(
        status_git_event(&rx, "the idle-window marker"),
        StatusGitEvent::WindowOpened
    ));
    assert!(matches!(
        status_git_event(&rx, "the completed status-git wait"),
        StatusGitEvent::Done(Ok(()))
    ));
    worker.join().unwrap();
}

/// Past this many reads a reader errs, so a loop that never ends fails
/// fast.
const GUARD: usize = 10_000;

fn reading(state: char, voluntary: u64) -> Result<BTreeMap<u32, Counts>, String> {
    Ok(BTreeMap::from([(
        4121,
        Counts {
            voluntary,
            involuntary: 0,
            name: Some("fiber".to_owned()),
            state,
        },
    )]))
}

/// Runs `settle` over `within` with a reader that returns `script(n)` on
/// its `n`th call (from 0). Returns the result, the reads made and how far
/// the clock moved.
fn run(
    within: Duration,
    script: impl Fn(usize) -> Result<BTreeMap<u32, Counts>, String>,
) -> (Result<BTreeMap<u32, Counts>, String>, usize, Duration) {
    let clock = FakeClock::new();
    let start = clock.now();
    let calls = Cell::new(0);
    let got = settle(&*clock, within, || {
        let n = calls.get();
        calls.set(n + 1);
        if n >= GUARD {
            return Err("progress guard".to_owned());
        }
        script(n)
    });
    if let Err(err) = &got {
        assert_ne!(err, "progress guard");
    }
    (got, calls.get(), clock.now() - start)
}

fn from(
    script: Vec<Result<BTreeMap<u32, Counts>, String>>,
) -> impl Fn(usize) -> Result<BTreeMap<u32, Counts>, String> {
    move |n| {
        script
            .get(n)
            .cloned()
            .unwrap_or(Err("past the script".to_owned()))
    }
}

#[test]
fn two_equal_sleeping_readings_settle_on_the_second() {
    let (got, reads, moved) = run(3 * PROBE, from(vec![reading('S', 1), reading('S', 1)]));
    assert_eq!(got, reading('S', 1));
    assert_eq!(reads, 2);
    assert_eq!(moved, PROBE);
}

#[test]
fn a_count_that_moves_waits_for_the_next_reading() {
    let script = vec![reading('S', 1), reading('S', 2), reading('S', 2)];
    let (got, reads, moved) = run(3 * PROBE, from(script));
    assert_eq!(got, reading('S', 2));
    assert_eq!(reads, 3);
    assert_eq!(moved, 2 * PROBE);
}

#[test]
fn an_awake_thread_waits_until_it_sleeps() {
    let script = vec![reading('R', 1), reading('S', 1), reading('S', 1)];
    let (got, reads, _) = run(3 * PROBE, from(script));
    assert_eq!(got, reading('S', 1));
    assert_eq!(reads, 3);
}

#[test]
fn a_reading_that_settles_at_the_deadline_is_taken() {
    let script = vec![
        reading('S', 1),
        reading('S', 2),
        reading('S', 3),
        reading('S', 3),
    ];
    let (got, reads, moved) = run(3 * PROBE, from(script));
    assert_eq!(got, reading('S', 3));
    assert_eq!(reads, 4);
    assert_eq!(moved, 3 * PROBE);
}

#[test]
fn threads_that_never_settle_err_naming_them() {
    let (got, reads, moved) = run(3 * PROBE, |_| reading('R', 1));
    assert_eq!(
        got,
        Err("the threads did not settle within 15 ms: 4121 (fiber) is R".to_owned())
    );
    assert_eq!(reads, 4);
    assert_eq!(moved, 3 * PROBE);
}

#[test]
fn within_zero_errs_after_one_reading() {
    let (got, reads, _) = run(Duration::ZERO, from(vec![reading('S', 1), reading('S', 1)]));
    assert!(got.is_err());
    assert_eq!(reads, 1);
}

#[test]
fn a_failed_read_ends_the_wait_with_its_error() {
    let script = vec![
        reading('S', 1),
        Err("reading /proc/1/task: gone".to_owned()),
    ];
    let (got, reads, _) = run(3 * PROBE, from(script));
    assert_eq!(got, Err("reading /proc/1/task: gone".to_owned()));
    assert_eq!(reads, 2);
}

/// A terminal around `sleep` on a fresh pty, mirroring the scenario
/// prelude: the child ignores its input, keystrokes echo back through
/// canonical echo, and whatever the test draws on `drawer` reaches the
/// screen like a child drawing. The slave keeps echo but not `ECHOCTL`,
/// so Esc echoes literally instead of as `^[`.
fn loopback() -> (Terminal, std::fs::File) {
    let (main, name) = fakes::pty::open().expect("opening a pty for the test");
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&name)
        .expect("opening the pty slave for the test");
    let mut modes = rustix::termios::tcgetattr(&slave).expect("reading the pty flags");
    modes
        .local_modes
        .remove(rustix::termios::LocalModes::ECHOCTL);
    rustix::termios::tcsetattr(&slave, rustix::termios::OptionalActions::Now, &modes)
        .expect("clearing ECHOCTL on the pty");
    let drawer = std::fs::OpenOptions::new()
        .write(true)
        .open(&name)
        .expect("opening the pty drawer for the test");
    let side = || {
        slave
            .try_clone()
            .map(Stdio::from)
            .expect("cloning the pty slave for the test")
    };
    let mut command = std::process::Command::new("sleep");
    command
        .arg("30")
        .stdin(side())
        .stdout(side())
        .stderr(side());
    let proc = Proc::spawn(&mut command, &System).expect("spawning sleep for the test");
    (
        Terminal::watch(proc, main, 60, 12).expect("watching the pty for the test"),
        drawer,
    )
}

/// How long the preludes may take: the bytes round-trip through the pty
/// in milliseconds, so seconds are generous.
const PRELUDE_WITHIN: Duration = Duration::from_secs(10);

/// Draws `marker` the way the child would after the offer is gone: the
/// echoed Esc opens an escape sequence swallowing one byte, while a real
/// child consumes the keystroke and redraws, so the prelude pads one
/// blank first.
fn draw_after_dismiss(drawer: &mut std::fs::File, marker: &str) {
    use std::io::Write;

    drawer
        .write_all(format!(" {marker}").as_bytes())
        .expect("drawing past the echoed Esc");
}

#[test]
fn the_first_frame_prelude_dismisses_the_offer_before_waiting_for_the_prompt() {
    use std::io::Write;

    let (mut terminal, mut drawer) = loopback();
    drawer
        .write_all(OFFER_NEEDLE.as_bytes())
        .expect("showing the offer");
    terminal
        .wait_for(&System, System.now() + PRELUDE_WITHIN, OFFER_NEEDLE)
        .expect("the offer draws");
    terminal
        .dismiss_first_run_offer(&System, System.now() + PRELUDE_WITHIN)
        .expect("dismissing the offer");
    draw_after_dismiss(&mut drawer, FIRST_FRAME_READY);
    terminal
        .wait_for(&System, System.now() + PRELUDE_WITHIN, FIRST_FRAME_READY)
        .expect("the prompt waits after the dismissal");
}

#[test]
fn the_idle_prelude_dismisses_the_offer_before_waiting_for_the_session_line() {
    use std::io::Write;

    let (mut terminal, mut drawer) = loopback();
    drawer
        .write_all(OFFER_NEEDLE.as_bytes())
        .expect("showing the offer");
    terminal
        .wait_for(&System, System.now() + PRELUDE_WITHIN, OFFER_NEEDLE)
        .expect("the offer draws");
    terminal
        .dismiss_first_run_offer(&System, System.now() + PRELUDE_WITHIN)
        .expect("dismissing the offer");
    draw_after_dismiss(&mut drawer, IDLE_READY);
    terminal
        .wait_for(&System, System.now() + PRELUDE_WITHIN, IDLE_READY)
        .expect("the session line waits after the dismissal");
}
