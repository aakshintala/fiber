use fakes::MUST_SUCCEED_WITHIN;
use std::ffi::OsStr;
use std::path::Path;

use serde_json::json;

use std::process::{Command, Stdio};
use std::time::Duration;

use contract::clock::Clock;
use fakes::children::{Ready, leaves_descendants};
use fakes::{Deadline, TempDir, Watchdog};

use super::{
    LIMITS, Limits, Proc, Startup, System, command, parse_line, run_to_end, run_to_end_limited,
};

/// The wall-clock bound on each test below that runs a child.
const WALL: Duration = Duration::from_secs(30);

/// A stop or output bound that is meant to run out: the process it waits
/// for ignores SIGTERM or holds the pipe until the test kills it.
const EXPIRES: Duration = Duration::from_millis(200);

const PROXIES: [&str; 8] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

#[test]
fn a_child_gets_a_cleared_environment_with_only_the_named_variables() {
    let command = command(
        Path::new("/r/fiber"),
        Path::new("/r"),
        Path::new("/r/h"),
        Some(OsStr::new("/usr/bin")),
    );
    let mut set: Vec<(String, String)> = command
        .get_envs()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.unwrap().to_string_lossy().into_owned(),
            )
        })
        .collect();
    set.sort();
    assert_eq!(
        set,
        [
            ("FIBER_HOME", "/r/h"),
            ("FIBER_TEST_FAKE_KEY", "sk-bench"),
            ("HOME", "/r"),
            ("PATH", "/usr/bin"),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
    );
    for proxy in PROXIES {
        assert!(
            set.iter().all(|(key, _)| key != proxy),
            "{proxy} reached the child"
        );
    }
    // The inherited environment is cleared, so a proxy variable the
    // harness runs under is not passed on either.
    assert!(
        format!("{command:?}").contains(" env -i "),
        "the environment is not cleared: {command:?}"
    );
}

#[test]
fn a_stdout_line_that_is_not_json_is_an_error() {
    assert!(
        parse_line("panicked at main.rs")
            .unwrap_err()
            .contains("not JSON")
    );
    assert_eq!(
        parse_line(r#"{"kind":"session_started"}"#).unwrap()["kind"],
        "session_started"
    );
}

#[test]
fn startup_finishes_at_the_first_session_status_after_extensions_loaded() {
    let mut startup = Startup::default();
    let lines = [
        ("session_started", false),
        // A status before the extensions are loaded is not the end.
        ("session_status", false),
        ("fiber_started", false),
        ("extensions_loaded", false),
        ("notice", false),
        ("session_status", true),
    ];
    for (kind, done) in lines {
        assert_eq!(startup.line(&json!({"kind": kind})), done, "{kind}");
    }
    assert!(!Startup::default().line(&json!({"no_kind": 1})));
}

#[test]
fn a_startup_timing_starts_at_the_clock_read_just_before_the_spawn() {
    let clock = fakes::clock::FakeClock::new();
    let before = clock.now();
    // No code under test waits on the clock here; it stamps elapsed time (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_millis(7));
    let proc = Proc::spawn(&mut Command::new("true"), &*clock).unwrap();
    assert_eq!(proc.spawned, before + Duration::from_millis(7));
    proc.stop(&super::System).unwrap();
}

#[test]
fn a_command_run_to_its_end_returns_its_status_and_output() {
    let finished = fakes::within("a short command", Deadline::after(WALL), || {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo out; echo err >&2; exit 3"]);
        run_to_end(&mut command, &System, WALL, "the short command")
    })
    .unwrap();
    assert_eq!(finished.status.code(), Some(3));
    assert_eq!(finished.stdout, "out\n");
    assert_eq!(finished.stderr, "err\n");
}

/// A `perl` that sleeps for an hour with `marker` on its command line; the
/// second form first leaves the process group, keeping stdout open.
fn sleeper(marker: &Path, escapes: bool) -> String {
    let leave = if escapes { "POSIX::setsid(); " } else { "" };
    format!("perl -MPOSIX -e '{leave}sleep 3600' '{}'", marker.display())
}

#[test]
fn a_command_past_its_deadline_errs_and_leaves_nothing_in_its_group() {
    let dir = TempDir::new("fiber-bench-deadline");
    let marker = dir.path().to_string_lossy().into_owned();
    let watchdog = Watchdog::matching(&marker);
    let script = format!(
        "{} & {}",
        sleeper(dir.path(), false),
        sleeper(dir.path(), false)
    );
    let clock = fakes::clock::FakeClock::new();
    let err = fakes::within(
        "a command past its deadline",
        Deadline::after(WALL),
        move || {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", &script]);
            run_to_end(
                &mut command,
                &*clock,
                Duration::from_millis(200),
                "the sleeper",
            )
        },
    )
    .unwrap_err();
    // A slow group cleanup under load adds its own sentence after this one.
    assert!(
        err.starts_with("timed out waiting for the sleeper"),
        "{err}"
    );
    assert_eq!(
        fakes::matching(&marker, MUST_SUCCEED_WITHIN / 2).unwrap(),
        Vec::<u32>::new()
    );
    watchdog.stand_down(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
}

/// Waits for the child's two ready lines under one shared deadline.
#[track_caller]
fn wait_for_both_lines(ready: &std::sync::Mutex<Option<Ready>>) {
    let ready = ready
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(ready) = ready {
        // One deadline for both lines: a scoped thread reads them.
        let (tx, rx) = std::sync::mpsc::channel();
        let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
        std::thread::scope(|scope| {
            let deadline = &deadline;
            scope.spawn(move || {
                ready.wait(*deadline);
                ready.wait(*deadline);
                match tx.send(()) {
                    Ok(()) | Err(_) => {}
                }
            });
        });
        // Outside the scope closure, which `#[track_caller]` does not cross.
        assert!(deadline.recv(&rx).is_ok(), "the child's two ready lines");
    }
}
/// A clock whose first sleep, the poll for the deadline, waits for the
/// child's two ready lines: the deadline cannot fire before the child has
/// set up.
fn after_ready_clock(ready: Ready) -> fakes::Overridden {
    let inner = fakes::clock::FakeClock::new();
    let clock = fakes::Overridden::wrap(&inner);
    let ready = std::sync::Mutex::new(Some(ready));
    *support::lock(&clock.on_sleep) = Some(Box::new(move |duration, sleep| {
        wait_for_both_lines(&ready);
        sleep(duration);
    }));
    clock
}

#[test]
fn a_deadline_error_wins_over_a_group_cleanup_error() {
    let dir = TempDir::new("fiber-bench-deadline-cleanup");
    let ready = Ready::new(dir.path());
    // The leader outlives the deadline; its child ignores SIGTERM, so the
    // group needs SIGKILL and the stop reports a cleanup error too.
    let script = leaves_descendants(ready.path());
    let clock = after_ready_clock(ready);
    let err = fakes::within(
        "a deadline with a stubborn child",
        Deadline::after(WALL),
        move || {
            let mut command = Command::new("/bin/bash");
            command.args(["-c", &script]);
            run_to_end_limited(
                &mut command,
                &clock,
                Duration::from_millis(200),
                "the sleeper",
                Limits {
                    grace: EXPIRES,
                    ..LIMITS
                },
            )
        },
    )
    .unwrap_err();
    assert!(
        err.starts_with("timed out waiting for the sleeper"),
        "{err}"
    );
    assert!(
        err.contains("left a process in its group behind"),
        "the cleanup failure is still reported: {err}"
    );
}

#[test]
fn output_held_open_by_a_process_outside_the_group_errs_instead_of_hanging() {
    let dir = TempDir::new("fiber-bench-held");
    let marker = dir.path().to_string_lossy().into_owned();
    let watchdog = Watchdog::matching(&marker);
    let escaped = dir.path().join("escaped");
    // The leader waits for the descendant's marker before exiting, so
    // `Proc::stop` cannot catch the holder while it is still in the group.
    // The wait has no timeout of its own: the wall-clock limit below fails
    // the test naming "output held open" if the descendant never escapes.
    let script = format!(
        "perl -MPOSIX -e 'POSIX::setsid(); open my $f, \">>\", $ARGV[1] or die $!; print $f \"x\\n\"; close $f; sleep 3600' '{}' '{}' & while [ ! -e '{}' ]; do sleep 0.05; done",
        dir.path().display(),
        escaped.display(),
        escaped.display(),
    );
    let err = fakes::within("output held open", Deadline::after(WALL), move || {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &script]);
        let limits = Limits {
            output: EXPIRES,
            ..LIMITS
        };
        run_to_end_limited(&mut command, &System, WALL, "the holder", limits)
    })
    .unwrap_err();
    assert_eq!(err, "the output of the holder stayed open");
    fakes::kill_matching(&marker, MUST_SUCCEED_WITHIN / 2).unwrap();
    assert!(fakes::matching_exits(
        &marker,
        fakes::Deadline::after(MUST_SUCCEED_WITHIN)
    ));
    watchdog.stand_down(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
}

/// A clock whose second `now` read, the deadline read in `eof_once`, waits
/// for the child's two ready lines: the deadline cannot fire before the
/// holder has left the group.
fn after_escape_clock(
    ready: Ready,
    passed: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> fakes::Overridden {
    let ready = std::sync::Mutex::new(Some(ready));
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inner = fakes::clock::FakeClock::new();
    let clock = fakes::Overridden::wrap(&inner);
    *support::lock(&clock.on_now) = Some(Box::new(move |now| {
        if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            wait_for_both_lines(&ready);
            passed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        now()
    }));
    clock
}

#[test]
fn timed_output_held_open_by_a_process_outside_the_group_errs_instead_of_hanging() {
    let dir = TempDir::new("fiber-bench-timed-held");
    let marker = dir.path().to_string_lossy().into_owned();
    let watchdog = Watchdog::matching(&marker);
    let ready = Ready::new(dir.path());
    // The holder leaves the group before the deadline starts: the second
    // clock read waits for both ready lines, so the short bound below
    // cannot fire before the escape is proven. The wall-clock limit fails
    // the test naming "timed output held open" if the call joins a reader
    // blocked on the open pipe instead of returning at its deadline.
    let script = fakes::children::escapes_group(ready.path());
    let passed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let clock = std::sync::Arc::new(after_escape_clock(ready, std::sync::Arc::clone(&passed)));
    let ran = std::sync::Arc::clone(&clock);
    let err = fakes::within("timed output held open", Deadline::after(WALL), move || {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &script]);
        super::timed_to_end(
            &mut command,
            ran.as_ref(),
            Duration::from_millis(50),
            "the holder",
        )
    })
    .unwrap_err();
    assert!(err.starts_with("timed out waiting for the holder"), "{err}");
    fakes::kill_matching(&marker, MUST_SUCCEED_WITHIN / 2).unwrap();
    assert!(fakes::matching_exits(
        &marker,
        fakes::Deadline::after(MUST_SUCCEED_WITHIN)
    ));
    watchdog.stand_down(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
    assert!(
        passed.load(std::sync::atomic::Ordering::SeqCst),
        "the deadline was read before the holder left the group"
    );
}

#[test]
fn a_stop_that_needs_a_second_sigkill_errs_after_the_group_empties() {
    let dir = TempDir::new("fiber-bench-stop");
    let ready = Ready::new(dir.path());
    let mut command = Command::new("/bin/bash");
    command
        .arg("-c")
        .arg(leaves_descendants(ready.path()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let proc = Proc::spawn(&mut command, &System).unwrap();
    let group = ready.wait(fakes::Deadline::after(MUST_SUCCEED_WITHIN))[0];
    assert_eq!(group, proc.pid());
    // The descendant ignores SIGTERM and holds the group after its leader
    // exits; it is up once its pid is written.
    ready.wait(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
    let err = fakes::within("the stop", Deadline::after(WALL), move || {
        proc.stop_after(&System, EXPIRES)
    })
    .unwrap_err();
    assert!(err.contains("left a process in its group behind"), "{err}");
    assert!(err.contains("SIGKILL emptied it"), "{err}");
    assert!(
        !fakes::kill_group(group, "0").unwrap(),
        "group {group} still has a process"
    );
}

/// A clock whose first sleep removes `marker`, waits for the child's exit
/// line, then advances: the exit poll only runs after the test's child
/// closed its stdout, so the run's timing ends before the clock first
/// moves, and the wait that follows is a signal, never a sleep.
fn after_eof_clock(marker: std::path::PathBuf, ready: Ready) -> fakes::Overridden {
    let marker = std::sync::Mutex::new(Some(marker));
    let ready = std::sync::Mutex::new(ready);
    let inner = fakes::clock::FakeClock::new();
    let clock = fakes::Overridden::wrap(&inner);
    *support::lock(&clock.on_sleep) = Some(Box::new(move |duration, sleep| {
        if let Some(marker) = support::lock(&marker).take() {
            std::fs::remove_file(marker).unwrap();
            // The child writes its exit line once its loop ends; the poll
            // that follows reaps it from there.
            support::lock(&ready).wait(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
        }
        sleep(duration);
    }));
    clock
}

/// The child closes its stdout at once, spins until `marker` is gone, then
/// writes its exit line: the timing ends at the close, the run at the exit.
/// The spin pauses for nothing, so the line follows the marker at once.
fn eof_then_exit(marker: &Path, ready: &Path) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        &format!(
            "printf x; exec 1>&-; while [ -e '{}' ]; do :; done; echo $$ > '{}'",
            marker.display(),
            ready.display()
        ),
    ]);
    command
}

#[test]
fn a_timed_run_ends_when_stdout_closes_not_when_the_process_exits() {
    let dir = TempDir::new("fiber-bench-timed");
    let one = dir.path().join("one");
    std::fs::create_dir(&one).unwrap();
    let marker = one.join("marker");
    std::fs::write(&marker, "").unwrap();
    let ready = Ready::new(&one);
    let ready_path = ready.path().to_path_buf();
    let clock = std::sync::Arc::new(after_eof_clock(marker.clone(), ready));
    let start = clock.now();
    let ran = std::sync::Arc::clone(&clock);
    let (finished, took) = fakes::within("a timed run", Deadline::after(WALL), move || {
        super::timed_to_end(
            &mut eof_then_exit(&marker, &ready_path),
            ran.as_ref(),
            WALL,
            "the child",
        )
    })
    .unwrap();
    assert_eq!(took, Duration::ZERO);
    assert!(clock.now() - start >= super::PROBE);
    assert_eq!(finished.status.code(), Some(0));
    assert_eq!(finished.stdout, "x");

    let two = dir.path().join("two");
    std::fs::create_dir(&two).unwrap();
    let marker = two.join("marker");
    std::fs::write(&marker, "").unwrap();
    let ready = Ready::new(&two);
    let ready_path = ready.path().to_path_buf();
    let clock = after_eof_clock(marker.clone(), ready);
    let finished = fakes::within(
        "the same child under run_to_end",
        Deadline::after(WALL),
        move || {
            run_to_end(
                &mut eof_then_exit(&marker, &ready_path),
                &clock,
                WALL,
                "the child",
            )
        },
    )
    .unwrap();
    assert_eq!(finished.status.code(), Some(0));
    assert_eq!(finished.stdout, "x");
}

#[test]
fn a_timed_run_past_its_deadline_errs_and_leaves_nothing_behind() {
    let dir = TempDir::new("fiber-bench-timed-deadline");
    let marker = dir.path().to_string_lossy().into_owned();
    let watchdog = Watchdog::matching(&marker);
    let clock = fakes::clock::FakeClock::new();
    let script = format!("while [ -e '{}' ]; do sleep 30; done", dir.path().display());
    let err = fakes::within(
        "a timed run past its deadline",
        Deadline::after(WALL),
        move || {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", &script]);
            super::timed_to_end(
                &mut command,
                &*clock,
                Duration::from_millis(50),
                "the sleeper",
            )
        },
    )
    .unwrap_err();
    assert_eq!(err, "timed out waiting for the sleeper");
    assert_eq!(
        fakes::matching(&marker, MUST_SUCCEED_WITHIN / 2).unwrap(),
        Vec::<u32>::new()
    );
    watchdog.stand_down(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
}

/// A fake clock that removes `hold` on the sleep after the old exit bound
/// of fake time has passed: the child is released only once a wait on the
/// fake clock would have given up.
///
/// A clock for a child that writes its ready file, then holds until the
/// clock's sleeps have passed [`WALL`] of fake time.
fn held_child(dir: &Path) -> (Command, fakes::Overridden, Ready) {
    let hold = dir.join("hold");
    std::fs::write(&hold, "").unwrap();
    let ready = Ready::new(dir);
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        &format!(
            "echo $$ > '{}'; while [ -e '{}' ]; do :; done",
            ready.path().display(),
            hold.display()
        ),
    ]);
    let inner = fakes::clock::FakeClock::new();
    let clock = fakes::Overridden::wrap(&inner);
    let sleeps = std::sync::atomic::AtomicU64::new(0);
    *support::lock(&clock.on_sleep) = Some(Box::new(move |duration, sleep| {
        sleep(duration);
        let slept = sleeps.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let bound = WALL.as_millis() / super::PROBE.as_millis();
        if u128::from(slept) == bound + 1 {
            std::fs::remove_file(&hold).unwrap();
        }
    }));
    (command, clock, ready)
}

#[test]
fn waiting_for_a_process_to_exit_outlasts_fake_time_that_runs_ahead_of_it() {
    let dir = TempDir::new("fiber-bench-hold-exit");
    let (mut command, clock, ready) = held_child(dir.path());
    command.stdin(Stdio::null()).stdout(Stdio::null());
    let exited = fakes::within("the exit wait", Deadline::after(WALL), move || {
        let mut proc = Proc::spawn(&mut command, &clock).unwrap();
        ready.wait(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
        let exited = proc.exits(&clock, WALL).unwrap();
        proc.stop(&System).unwrap();
        exited
    });
    assert!(exited, "the wait gave up while the child was held");
}

#[test]
fn a_run_to_its_end_outlasts_fake_time_that_runs_ahead_of_the_child() {
    let dir = TempDir::new("fiber-bench-hold-run");
    let (mut command, clock, _ready) = held_child(dir.path());
    let finished = fakes::within("the held run", Deadline::after(WALL), move || {
        run_to_end(&mut command, &clock, WALL, "the holder")
    })
    .unwrap();
    assert_eq!(finished.status.code(), Some(0));
}
