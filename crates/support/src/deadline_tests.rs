//! Tests of [`Deadline`](super::Deadline) (`docs/testing.md`, "Waits and
//! timeouts"): the root deadline guards the test, and each wait gets its
//! own bound made when it starts. The arithmetic tests drive a fake clock
//! that the code under test reads and never waits on; the receives wait on
//! the wall clock with at most [`WAIT`](super::WAIT), and only at a zero or
//! short bound, so no test can hang on them.

use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::test_support::MUST_SUCCEED_WITHIN;

use crate::clock::{Clock, Manual as FakeClock};

#[cfg(target_os = "macos")]
use super::sample_macos;
use super::{
    BUDGET, CLEANUP, Deadline, SamplerState, WAIT, WAITS, bounded_sampler, clear_sampler_group,
    kill_and_reap, register_sampler_group, run_sampler_command, sampler_output,
    sampler_start_failure, stop_sampler, thread_backtrace, timeout_note,
};
#[cfg(target_os = "linux")]
use super::{grant_gdb_ptrace, sample_linux};

/// The span `after_ten_seconds_left_stays_within_its_span` asserts on: the
/// must-succeed floor, with the base's one-second slack kept below.
const SPAN: Duration = Duration::from_secs(10);

/// A fake clock that lives as long as the test process, as a deadline's
/// clock must.
fn fake_clock() -> &'static Arc<FakeClock> {
    Box::leak(Box::new(FakeClock::new()))
}

fn zero_deadline() -> Deadline {
    Deadline::on(&**fake_clock()).within(Duration::ZERO)
}

fn short_deadline() -> Deadline {
    Deadline::on(&**fake_clock()).within(MUST_SUCCEED_WITHIN)
}

fn panic_text(result: Result<(), Box<dyn std::any::Any + Send>>) -> String {
    result
        .unwrap_err()
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default()
}

#[test]
fn left_is_zero_from_the_waits_on_and_never_renews() {
    let clock = fake_clock();
    let deadline = Deadline::on(&**clock);
    // A fresh root offers the full per-wait bound, not the whole guard.
    assert_eq!(deadline.left(), WAIT);
    // The guard still holds more than one wait: the per-wait bound caps.
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(49));
    assert_eq!(deadline.left(), WAIT);
    // The guard holds exactly one wait: still the full bound.
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(1));
    assert_eq!(deadline.left(), WAIT);
    // The guard holds less than one wait: the guard caps from here on.
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(1));
    assert_eq!(deadline.left(), Duration::from_secs(39));
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(38) + Duration::from_millis(999));
    assert_eq!(deadline.left(), Duration::from_millis(1));
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_millis(1));
    assert_eq!(deadline.left(), Duration::ZERO);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(1));
    assert_eq!(deadline.left(), Duration::ZERO);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(u64::MAX / 4));
    assert_eq!(deadline.left(), Duration::ZERO);
}

#[test]
fn no_time_left_gives_zero_and_never_renews() {
    let clock = fake_clock();
    let deadline = Deadline::on(&**clock);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(WAITS);
    assert_eq!(deadline.left(), Duration::ZERO);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(1));
    assert_eq!(deadline.left(), Duration::ZERO);
    let (tx, rx) = mpsc::channel();
    tx.send(7).unwrap();
    assert_eq!(deadline.recv(&rx), Ok(7));
    assert_eq!(deadline.recv(&rx), Err(mpsc::RecvTimeoutError::Timeout));
}

#[test]
fn cleanup_keeps_its_reserve_after_the_waits_end() {
    let clock = fake_clock();
    let deadline = Deadline::on(&**clock);
    assert_eq!(deadline.cleanup(), Duration::from_secs(100));
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(WAITS);
    assert_eq!(deadline.cleanup(), Duration::from_secs(10));
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(10));
    assert_eq!(deadline.cleanup(), Duration::ZERO);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(20));
    assert_eq!(deadline.cleanup(), Duration::ZERO);
}

#[test]
fn cleanup_phase_left_is_cleanup_at_three_instants() {
    let clock = fake_clock();
    let deadline = Deadline::on(&**clock);
    assert_eq!(deadline.cleanup_phase().left(), deadline.cleanup());
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(WAITS);
    assert_eq!(deadline.cleanup_phase().left(), deadline.cleanup());
    assert_eq!(deadline.cleanup(), Duration::from_secs(10));
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(10));
    assert_eq!(deadline.cleanup_phase().left(), Duration::ZERO);
    assert_eq!(deadline.cleanup(), Duration::ZERO);
}

#[test]
fn cleanup_phase_after_a_started_wait_keeps_the_cleanup_bound() {
    let clock = fake_clock();
    let deadline = Deadline::on(&**clock);
    let wait = deadline.start_wait();
    // Past one wait's fresh bound, inside the guard: the started wait is
    // spent, while cleanup still holds its reserve.
    let spent = WAIT + Duration::from_secs(10);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(spent);
    assert_eq!(wait.left(), Duration::ZERO);
    // The cleanup phase offers the cleanup bound remaining from the original
    // guard, not the started wait's leftover.
    let phase = wait.cleanup_phase();
    assert_eq!(phase.left(), deadline.cleanup());
    assert_eq!(phase.left(), CLEANUP.saturating_sub(spent));
}

#[test]
fn after_the_longest_duration_never_panics_and_leaves_years() {
    let wait = Deadline::after(Duration::MAX);
    let thousand_years = Duration::from_secs(1_000 * 365 * 24 * 3_600);
    assert!(wait.left() > thousand_years);
    assert!(wait.cleanup() > thousand_years);
}

#[test]
fn after_ten_seconds_left_stays_within_its_span() {
    let wait = Deadline::after(SPAN);
    let left = wait.left();
    assert!(left <= SPAN, "no more than it started with");
    assert!(left > Duration::from_secs(9), "all but an instant of it");
}

#[test]
fn recv_at_zero_takes_what_arrived_and_nothing_else() {
    let wait = Deadline::after(Duration::ZERO);
    let (tx, rx) = mpsc::channel();
    tx.send(7).unwrap();
    assert_eq!(wait.recv(&rx), Ok(7));
    assert_eq!(wait.recv(&rx), Err(mpsc::RecvTimeoutError::Timeout));
    drop(tx);
    assert_eq!(wait.recv(&rx), Err(mpsc::RecvTimeoutError::Disconnected));
}

#[test]
fn recv_or_fail_names_the_wait_at_the_callers_line() {
    // nextest runs one test per process, so the hook below sees only this
    // test's panic.
    let hook = std::panic::take_hook();
    let seen = Arc::new(Mutex::new(None));
    let seen_at = Arc::clone(&seen);
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|location| (location.file().to_owned(), location.line()));
        *seen_at.lock().unwrap() = Some((location, info.to_string()));
    }));
    let wait = Deadline::after(Duration::ZERO);
    let (_tx, rx) = mpsc::channel::<()>();
    let line = line!() + 2;
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait.recv_or_fail(&rx, "a late reply")
    }));
    std::panic::set_hook(hook);
    failed.unwrap_err();
    let (location, message) = seen.lock().unwrap().take().unwrap();
    assert_eq!(location, Some((file!().to_owned(), line)));
    assert!(message.contains("a late reply"), "{message}");
    assert!(
        message.contains("waited until the deadline for"),
        "{message}"
    );
}

#[test]
fn recv_or_fail_timeout_keeps_the_original_text_without_a_diagnostic() {
    let (_tx, rx) = mpsc::channel::<()>();
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        zero_deadline().recv_or_fail_with(&rx, "a late reply", || None)
    }));
    assert_eq!(
        panic_text(failed),
        "waited until the deadline for a late reply"
    );
}

#[test]
fn recv_or_fail_timeout_appends_the_captured_diagnostic() {
    let (_tx, rx) = mpsc::channel::<()>();
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        zero_deadline().recv_or_fail_with(&rx, "a late reply", || {
            timeout_note(Some(OsStr::new("1")), || "captured stack".to_owned())
        })
    }));
    assert_eq!(
        panic_text(failed),
        "waited until the deadline for a late reply\ncaptured stack"
    );
}

#[test]
fn recv_or_fail_timeout_appends_an_explicit_unavailable_note() {
    let (_tx, rx) = mpsc::channel::<()>();
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        zero_deadline().recv_or_fail_with(&rx, "a late reply", || {
            timeout_note(Some(OsStr::new("1")), || {
                "thread backtrace unavailable (gdb not found)".to_owned()
            })
        })
    }));
    assert_eq!(
        panic_text(failed),
        "waited until the deadline for a late reply\nthread backtrace unavailable (gdb not found)"
    );
}

#[test]
fn recv_or_fail_backtrace_switch_requires_the_exact_value_one() {
    let sampled = AtomicBool::new(false);
    assert_eq!(
        timeout_note(None, || {
            sampled.store(true, Ordering::SeqCst);
            "captured stack".to_owned()
        }),
        None
    );
    assert_eq!(
        timeout_note(Some(OsStr::new("0")), || {
            sampled.store(true, Ordering::SeqCst);
            "captured stack".to_owned()
        }),
        None
    );
    assert!(!sampled.load(Ordering::SeqCst));
    assert_eq!(
        timeout_note(Some(OsStr::new("1")), || {
            sampled.store(true, Ordering::SeqCst);
            "captured stack".to_owned()
        }),
        Some("captured stack".to_owned())
    );
    assert!(sampled.load(Ordering::SeqCst));
    sampled.store(false, Ordering::SeqCst);
    assert_eq!(
        timeout_note(Some(OsStr::new("2")), || {
            sampled.store(true, Ordering::SeqCst);
            "captured stack".to_owned()
        }),
        None
    );
    assert!(!sampled.load(Ordering::SeqCst));
}

#[test]
fn recv_or_fail_sampler_timeout_cleans_up_and_joins_its_worker() {
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let state = Arc::new(Mutex::new(SamplerState::default()));
    let worker_state = Arc::clone(&state);
    let cleanup_state = Arc::clone(&state);
    let signaled_group = Arc::new(AtomicU32::new(0));
    let signal_observed = Arc::clone(&signaled_group);
    let timeout_note = bounded_sampler(
        zero_deadline(),
        move |result_tx| {
            assert!(register_sampler_group(&worker_state, 42));
            let worker_state = Arc::clone(&worker_state);
            let worker = thread::Builder::new().spawn(move || {
                ready_tx.send(()).unwrap();
                let released = Deadline::after(MUST_SUCCEED_WITHIN).recv(&release_rx);
                if released.is_ok() {
                    result_tx
                        .send(Ok("late sampler result".to_owned()))
                        .unwrap();
                }
                clear_sampler_group(&worker_state);
            })?;
            Deadline::after(MUST_SUCCEED_WITHIN)
                .recv(&ready_rx)
                .expect("sampler worker announced readiness");
            Ok(worker)
        },
        move || {
            stop_sampler(&cleanup_state, |group| {
                signal_observed.store(group, Ordering::SeqCst);
                release_tx.send(()).map_err(|error| error.to_string())
            })
        },
    );
    assert_eq!(signaled_group.load(Ordering::SeqCst), 42);
    assert!(crate::lock(&state).group.is_none());
    assert!(timeout_note.contains("sampler timed out"), "{timeout_note}");
}

#[test]
fn recv_or_fail_thread_backtrace_returns_the_injected_sampler_result() {
    let state = Arc::new(Mutex::new(SamplerState::default()));
    let result = thread_backtrace(
        state,
        short_deadline(),
        |_| Ok("captured stack".to_owned()),
        |_| panic!("cleanup is not needed for a completed sampler"),
    );
    assert_eq!(result, "captured stack");
}

#[test]
fn recv_or_fail_sampler_command_captures_output_and_clears_its_group() {
    let state = Arc::new(Mutex::new(SamplerState::default()));
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "printf 'captured stack'"]);
    let result = run_sampler_command(&state, &mut command, "fake", |_, _| Ok(()));
    assert_eq!(result, Ok("captured stack".to_owned()));
    assert!(crate::lock(&state).group.is_none());
}

#[test]
fn recv_or_fail_sampler_kill_and_reap_stops_the_process_group() {
    use std::os::unix::process::CommandExt;

    let mut command = std::process::Command::new("/bin/sh");
    command
        .args(["-c", "read line"])
        .stdin(std::process::Stdio::piped())
        .process_group(0);
    let mut child = command.spawn().unwrap();
    let group = child.id();
    let cleanup = kill_and_reap(&mut child, group);
    let exited = child.try_wait().unwrap();
    if exited.is_none() {
        let _signal = crate::group::signal(group, rustix::process::Signal::KILL);
        let _reaped = child.wait();
    }
    assert!(cleanup.is_ok(), "{cleanup:?}");
    assert!(exited.is_some(), "the sampler child was not reaped");
}

#[test]
fn recv_or_fail_sampler_group_is_not_registered_after_cancellation() {
    let state = Arc::new(Mutex::new(SamplerState::default()));
    stop_sampler(&state, |_| panic!("no sampler group was registered")).unwrap();
    assert!(!register_sampler_group(&state, 42));
}

#[test]
fn recv_or_fail_sampler_tool_failures_are_distinct_from_a_captured_stack() {
    use std::os::unix::process::ExitStatusExt;

    assert_eq!(
        sampler_start_failure("gdb", &std::io::Error::from(std::io::ErrorKind::NotFound)),
        "thread backtrace unavailable (gdb not found)"
    );
    let captured = sampler_output(
        "gdb",
        std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: b"thread 1 backtrace".to_vec(),
            stderr: Vec::new(),
        },
    );
    assert_eq!(captured, Ok("thread 1 backtrace".to_owned()));
    let failed = sampler_output(
        "gdb",
        std::process::Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: b"attach refused".to_vec(),
        },
    )
    .unwrap_err();
    assert!(
        failed.contains("gdb exited with exit status: 1"),
        "{failed}"
    );
    assert!(failed.contains("attach refused"), "{failed}");
}

#[cfg(target_os = "linux")]
#[test]
fn recv_or_fail_ptrace_refusal_is_reported_without_calling_the_kernel() {
    let refusal = grant_gdb_ptrace(Err(rustix::io::Errno::PERM));
    let message = refusal.unwrap_err();
    assert!(
        message.starts_with("gdb attach permission was refused:"),
        "{message}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn recv_or_fail_linux_sampler_writes_attach_commands_and_clears_permission() {
    let state = Arc::new(Mutex::new(SamplerState::default()));
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "read line; printf '%s\\n' \"$@\"", "sampler"]);
    let granted = Arc::new(AtomicBool::new(false));
    let granted_by_sampler = Arc::clone(&granted);
    let cleared = Arc::new(AtomicBool::new(false));
    let cleared_by_sampler = Arc::clone(&cleared);
    let result = sample_linux(
        &state,
        command,
        1234,
        move |_| {
            granted_by_sampler.store(true, Ordering::SeqCst);
            Ok(())
        },
        move || {
            cleared_by_sampler.store(true, Ordering::SeqCst);
            Ok(())
        },
    );
    assert_eq!(
        result,
        Ok("--batch\n--quiet\n--nx\n-ex\nshell read _\n-ex\nattach 1234\n-ex\nthread apply all bt\n-ex\ndetach\n".to_owned())
    );
    assert!(granted.load(Ordering::SeqCst));
    assert!(cleared.load(Ordering::SeqCst));
    assert!(crate::lock(&state).group.is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_sampler_captures_real_held_child_stack() {
    use crate::test_support::Watchdog;
    use std::io::{BufRead, Write};
    use std::os::unix::process::CommandExt;

    let stage = std::env::var("FIBER_STACK_TEST_STAGE").unwrap_or_default();
    if stage == "held" {
        let granted = rustix::process::set_ptracer(rustix::process::PTracer::ProcessID(
            rustix::process::getppid().unwrap(),
        ));
        // A kernel without Yama has no ptracer to name and needs no grant.
        assert!(matches!(granted, Ok(()) | Err(rustix::io::Errno::INVAL)));
        writeln!(std::io::stdout(), "STACK_CHILD_READY").unwrap();
        std::io::stdout().flush().unwrap();
        let mut release = String::new();
        std::io::stdin().read_line(&mut release).unwrap();
        return;
    }
    if stage == "disabled" {
        assert_eq!(super::child_backtrace(std::process::id()), None);
        return;
    }
    let spawn = |stage: &str| {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "deadline::tests::linux_sampler_captures_real_held_child_stack",
                "--nocapture",
            ])
            .env("FIBER_STACK_TEST_STAGE", stage)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .process_group(0);
        if stage == "disabled" {
            command.env_remove("FIBER_DEADLINE_BACKTRACE");
        } else {
            command.env("FIBER_DEADLINE_BACKTRACE", "1");
        }
        let child = command.spawn().unwrap();
        let watchdog = Watchdog::group(child.id());
        (child, watchdog)
    };
    let reap = |mut child: std::process::Child, watchdog: Watchdog| {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _sent = tx.send(child.wait());
        });
        let status = Deadline::after(Duration::from_secs(30))
            .recv(&rx)
            .unwrap()
            .unwrap();
        watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
        status
    };
    if stage.is_empty() {
        for stage in ["disabled", "runner"] {
            let (child, watchdog) = spawn(stage);
            assert!(reap(child, watchdog).success());
        }
        return;
    }
    let (mut child, watchdog) = spawn("held");
    let group = child.id();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            if line.unwrap().contains("STACK_CHILD_READY") {
                let _sent = tx.send(());
                break;
            }
        }
    });
    Deadline::after(MUST_SUCCEED_WITHIN).recv(&rx).unwrap();
    let trace = super::child_backtrace(group).expect("enabled sampling returns a note");
    crate::group::signal(group, rustix::process::Signal::KILL).unwrap();
    reap(child, watchdog);
    if trace != "thread backtrace unavailable (gdb not found)" {
        assert!(trace.contains("#0"), "{trace}");
        assert!(!trace.contains("thread backtrace unavailable"), "{trace}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn recv_or_fail_macos_sampler_uses_the_target_and_duration() {
    let state = Arc::new(Mutex::new(SamplerState::default()));
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "printf '%s %s' \"$0\" \"$1\""]);
    assert_eq!(sample_macos(&state, command, 1234), Ok("1234 1".to_owned()));
}

/// gdb stops the process it samples, so nothing there can read a pipe while
/// gdb writes. The sampler here does the same to its parent and writes far
/// more than a pipe holds.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_long_report_from_a_sampler_that_stops_its_reader_arrives() {
    use std::os::unix::process::CommandExt;

    const NAME: &str =
        "deadline::tests::a_long_report_from_a_sampler_that_stops_its_reader_arrives";
    if std::env::var_os("FIBER_STOPPED_READER_TEST").is_some() {
        let state = Arc::new(Mutex::new(SamplerState::default()));
        let mut command = std::process::Command::new("/bin/sh");
        command.args([
            "-c",
            "kill -STOP \"$1\"; head -c 1000000 /dev/zero | tr '\\0' x; kill -CONT \"$1\"",
            "sampler",
            &std::process::id().to_string(),
        ]);
        let report = run_sampler_command(&state, &mut command, "gdb", |_, _| Ok(())).unwrap();
        assert_eq!(report, "x".repeat(32_768));
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env("FIBER_STOPPED_READER_TEST", "1")
        .process_group(0)
        .spawn()
        .unwrap();
    let watchdog = crate::test_support::Watchdog::group(child.id());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(child.wait());
    });
    let status = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the stopped reader's report finished")
        .unwrap();
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
    assert!(status.success());
}

#[test]
fn recv_or_fail_sampler_thread_spawn_error_is_reported() {
    let timeout_note = bounded_sampler(
        zero_deadline(),
        |_result_tx| Err(std::io::Error::other("injected thread spawn failure")),
        || Ok(()),
    );
    assert!(
        timeout_note.contains("injected thread spawn failure"),
        "{timeout_note}"
    );
    assert!(
        !timeout_note.contains("sampler timed out"),
        "{timeout_note}"
    );
}

#[test]
fn the_bounds_keep_their_order_and_fit_nextests_kill() {
    // Owner-ruled B relations for this ticket (see #3662): the per-wait
    // bound, the guard, cleanup and the total fit under nextest's kill.
    assert!(WAIT <= WAITS && WAITS < CLEANUP && CLEANUP < BUDGET);
    assert!(BUDGET < Duration::from_secs(120));
    // Existing nextest timeout rule (`docs/testing.md`, "Waits and timeouts"): the per-test
    // timeout is at least twice the longest single deadline. Per
    // RULING-3662-C this pins only the twice-deadline part, not normal run
    // time, so the clause is unchanged and no run-time constant is added.
    assert!(WAIT * 2 <= Duration::from_secs(120));
    // Owner-ruled reserve for this ticket (see #3662).
    assert!(BUDGET.saturating_sub(CLEANUP) >= Duration::from_secs(10));
}

#[test]
fn a_slow_first_wait_leaves_the_next_wait_its_full_bound() {
    let clock = fake_clock();
    let guard = Deadline::on(&**clock);
    let first = guard.start_wait();
    thread::scope(|scope| {
        let (parked_tx, parked_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<Instant>();
        scope.spawn(move || {
            let until = clock
                .now()
                .checked_add(WAIT)
                .expect("one wait fits the clock");
            clock.wait_until(Some(until), &mut |_bound| {
                let _sent = parked_tx.send(());
                // Hang guard only: the test releases this after advancing.
                let _arrived = Deadline::after(MUST_SUCCEED_WITHIN).recv(&release_rx);
            });
            let _sent = done_tx.send(clock.now());
        });
        // Hang guard only: the first wait parks before time may move.
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&parked_rx)
            .expect("waited for the first wait to park");
        // The first wait sits parked a full WAIT; only now may time move.
        clock
            .advance_when_parked_in(WAIT, MUST_SUCCEED_WITHIN)
            .expect("waited for the park at now + WAIT");
        let _sent = release_tx.send(());
        let answered = Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&done_rx)
            .expect("waited for the waiter to leave its park");
        let origin = clock.origin().checked_add(WAIT).expect("one wait fits");
        assert_eq!(answered, origin);
        // The first wait spent its whole bound.
        assert_eq!(first.left(), Duration::ZERO);
        // The next wait still gets its full fresh bound, not the remainder
        // (`docs/testing.md`, "Waits and timeouts": one slow step does not use up a later
        // step's time).
        assert_eq!(guard.left(), WAIT);
        assert_eq!(guard.start_wait().left(), WAIT);
    });
}

#[test]
fn a_started_wait_does_not_refresh_per_receive() {
    let clock = fake_clock();
    let guard = Deadline::on(&**clock);
    let drained = Duration::from_secs(10);
    let (tx, rx) = mpsc::channel();
    tx.send(1).unwrap();
    tx.send(2).unwrap();
    let wait = guard.start_wait();
    assert_eq!(wait.recv(&rx), Ok(1));
    thread::scope(|scope| {
        let (parked_tx, parked_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        scope.spawn(move || {
            let until = clock
                .now()
                .checked_add(drained)
                .expect("the drain fits the clock");
            clock.wait_until(Some(until), &mut |_bound| {
                let _sent = parked_tx.send(());
                // Hang guard only: the test releases this after advancing.
                let _arrived = Deadline::after(MUST_SUCCEED_WITHIN).recv(&release_rx);
            });
            let _sent = done_tx.send(());
        });
        // Hang guard only: the waiter parks before time may move.
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&parked_rx)
            .expect("waited for the waiter to park");
        // Mid-drain time moves; only now may the bound shrink.
        clock
            .advance_when_parked_in(drained, MUST_SUCCEED_WITHIN)
            .expect("waited for the park at now + the drain");
        let _sent = release_tx.send(());
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&done_rx)
            .expect("waited for the waiter to leave its park");
    });
    // The started wait's bound fell by the advanced span: no receive
    // renewed it (`docs/testing.md`, "Waits and timeouts": the parts of one wait take that one
    // deadline, never a fresh one per receive). The root still offers a
    // fresh bound.
    assert_eq!(
        wait.left(),
        WAIT.checked_sub(drained)
            .expect("the drain is shorter than a wait")
    );
    assert_eq!(guard.left(), WAIT);
    assert_eq!(wait.recv(&rx), Ok(2));
}

#[test]
fn recv_or_fail_says_the_sender_hung_up() {
    let wait = Deadline::after(Duration::ZERO);
    let (tx, rx) = mpsc::channel::<()>();
    drop(tx);
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait.recv_or_fail(&rx, "a late reply")
    }));
    let message = failed
        .unwrap_err()
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(
        message.contains("the sender for a late reply hung up before sending"),
        "{message}"
    );
}

#[test]
fn within_keeps_the_fake_clock_and_never_waits_on_the_wall_clock() {
    let clock = fake_clock();
    let root = Deadline::on(&**clock);
    let child = root.within(SPAN);
    assert_eq!(child.left(), SPAN);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(SPAN);
    assert_eq!(child.left(), Duration::ZERO);
    // The sender stays alive, so the receive below can only time out, never
    // disconnect.
    let (_tx, rx) = mpsc::channel::<()>();
    assert_eq!(child.recv(&rx), Err(mpsc::RecvTimeoutError::Timeout));
}

#[test]
fn within_is_capped_by_what_the_parent_has_left() {
    let clock = fake_clock();
    let root = Deadline::on(&**clock);
    // Past the guard's whole-wait mark: 5 s of the guard remain.
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(85));
    assert_eq!(root.left(), Duration::from_secs(5));
    let child = root.within(SPAN);
    assert_eq!(child.left(), Duration::from_secs(5));
    assert_eq!(child.cleanup(), Duration::from_secs(5));
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(5));
    assert_eq!(child.left(), Duration::ZERO);
    // The longest bound still fits: nothing panics, and the child offers no
    // more than the spent root has left.
    assert_eq!(root.within(Duration::MAX).left(), root.left());
}

#[test]
fn within_starts_fresh_and_forgets_a_started_wait() {
    let clock = fake_clock();
    let root = Deadline::on(&**clock);
    let parent = root.start_wait();
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(20));
    assert_eq!(parent.left(), Duration::from_secs(20));
    let child = parent.within(SPAN);
    assert_eq!(child.left(), SPAN);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(SPAN);
    assert_eq!(child.left(), Duration::ZERO);
}

#[test]
fn within_a_spent_root_is_a_zero_bound() {
    let clock = fake_clock();
    let root = Deadline::on(&**clock);
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_secs(91));
    let child = root.within(SPAN);
    assert_eq!(child.left(), Duration::ZERO);
    assert_eq!(child.cleanup(), Duration::ZERO);
    assert_eq!(root.cleanup(), Duration::from_secs(9));
    // A zero bound on a fresh root is zero too.
    assert_eq!(
        Deadline::on(&**fake_clock()).within(Duration::ZERO).left(),
        Duration::ZERO
    );
}
