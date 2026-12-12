use fakes::MUST_SUCCEED_WITHIN;
use std::path::Path;

#[allow(
    clippy::too_many_arguments,
    reason = "matches the shell execution inputs"
)]
fn execute(
    program: &Path,
    command: &str,
    workdir: &Path,
    timeout: Option<Duration>,
    clock: &dyn contract::clock::Clock,
    cancel: &dyn contract::tool::Cancel,
    emit: &dyn contract::emit::Emit,
    policy: super::MovePolicy,
    jobs: Option<&dyn super::Jobs>,
    spill: Option<super::SpillConfig>,
    matches: Option<&Path>,
    sandbox_settings: &super::super::sandbox::Settings,
    sandbox_workspace: &Path,
    protection: Option<&super::ProtectedPaths>,
) -> Result<super::Ran, std::io::Error> {
    super::execute_inner_with_session_env(
        program,
        command,
        workdir,
        timeout,
        clock,
        cancel,
        emit,
        policy,
        jobs,
        spill,
        matches,
        sandbox_settings,
        sandbox_workspace,
        protection,
        None,
        &[],
        support::group::alive,
        Path::new("ps"),
        super::super::sandbox::install,
    )
}

use std::io::{self, ErrorKind, Read};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::Command;
use std::sync::{Arc, TryLockError, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use contract::clock::{Clock, Wake};
use fakes::CancelToken;
use fakes::Deadline;
use fakes::Recorder;
use fakes::clock::FakeClock;

use super::super::background::{GroupMembers, PS_BOUND, Step, running_step, wait_deadline};
use super::super::drive::{LoopEnd, Phase, Run, exit_code_of, finish, park, pump, pump_inner};
use super::super::moved::Moved;
use super::super::output::{
    Inner, OUTPUT_CAP, Shared, bump, complete_prefix, lock, note_eof, read_output, stream_output,
};
use super::{MovePolicy, MoveReason, StopKind};
use fakes::children::{Ready, ignores_sigterm};
use support::deadline::WAIT;
use support::group::alive;

#[allow(
    clippy::duplicate_mod,
    reason = "each unit-test file includes the shared support itself"
)]
#[path = "../../tests/support/sandbox_home.rs"]
mod sandbox_home;

#[cfg(target_os = "macos")]
#[test]
fn confined_child_receives_its_explicit_session_id() {
    let dir = fakes::TempDir::new("fiber-confined-session-id");
    let session_id = contract::SessionId::parse("s_0123456789abcdef").expect("valid session ID");
    let ran = super::execute_confined_with_session(
        std::path::Path::new("/bin/sh"),
        "printf '%s\\n' \"$FIBER_SESSION_ID\"",
        dir.path(),
        Some(Duration::from_secs(10)),
        FakeClock::new().as_ref(),
        &CancelToken::new(),
        &Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        alive,
        std::path::Path::new("ps"),
        "(version 1)\n(allow default)",
        &[],
        Some(&session_id),
    )
    .unwrap();
    let super::Ran::Finished(finished, _) = ran else {
        panic!("confined echo should finish in the foreground");
    };
    let super::Kept::Whole(bytes) = finished.output else {
        panic!("short confined output should stay in memory");
    };
    assert_eq!(bytes, b"s_0123456789abcdef\n");
}

#[test]
fn session_id_pair_names_the_session_variable() {
    let id = contract::SessionId::parse("s_0123456789abcdef").expect("valid session ID");
    assert_eq!(
        super::session_id_pair(Some(&id)),
        Some((
            "FIBER_SESSION_ID".to_owned(),
            "s_0123456789abcdef".to_owned()
        ))
    );
    assert_eq!(super::session_id_pair(None), None);
}

#[test]
fn session_env_is_applied_before_session_id() {
    let dir = fakes::TempDir::new("fiber-shell-session-env");
    let session_id = contract::SessionId::parse("s_0123456789abcdef").expect("valid session ID");
    let session_env = vec![
        ("PATH".to_owned(), "/client/bin".to_owned()),
        ("FIBER_SESSION_ID".to_owned(), "client-value".to_owned()),
    ];
    let sandbox = super::super::sandbox::Settings {
        enabled: false,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: std::path::PathBuf::new(),
    };
    let clock = FakeClock::new();
    let ran = super::execute_inner_with_session_env(
        Path::new("/bin/sh"),
        "printf '%s\\n%s\\n' \"$PATH\" \"$FIBER_SESSION_ID\"",
        dir.path(),
        Some(Duration::from_secs(10)),
        clock.as_ref(),
        &CancelToken::new(),
        &Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        dir.path(),
        None,
        Some(&session_id),
        &session_env,
        alive,
        Path::new("ps"),
        super::super::sandbox::install,
    )
    .unwrap();
    let super::Ran::Finished(finished, _) = ran else {
        panic!("the environment command should finish in the foreground");
    };
    let super::Kept::Whole(output) = finished.output else {
        panic!("short environment output should stay in memory");
    };
    assert_eq!(output, b"/client/bin\ns_0123456789abcdef\n");
}

#[test]
fn bump_advances_the_sequence() {
    let mut inner = Inner::default();
    bump(&mut inner);
    assert_eq!(inner.seq, 1);
}

#[test]
fn an_open_pipe_is_discarded_once_the_run_returns() {
    let shared = Shared::default();
    finish(
        &shared,
        None,
        false,
        true,
        false,
        &Recorder::default(),
        &mut Vec::new(),
    );
    assert!(lock(&shared.inner).discard);
}

#[test]
fn a_job_with_a_spill_file_still_discards_what_a_held_pipe_delivers_after_finish() {
    let dir = fakes::TempDir::new("fiber-shell-job-file-discard");
    let path = dir.path().join("out.log");
    let shared = Arc::new(Shared::default());
    parked(Arc::clone(&shared)).attach_output(std::fs::File::create(&path).unwrap(), &path);
    assert!(lock(&shared.inner).file.is_some());
    finish(
        &shared,
        None,
        false,
        true,
        false,
        &Recorder::default(),
        &mut Vec::new(),
    );
    assert!(lock(&shared.inner).discard);
}

#[test]
fn finish_distinguishes_a_held_pipe_from_an_unfinished_stop() {
    let held = finish(
        &Shared::default(),
        None,
        false,
        true,
        false,
        &Recorder::default(),
        &mut Vec::new(),
    );
    assert!(held.held_open);
    assert!(!held.indeterminate);

    let closed = finish(
        &Shared::default(),
        None,
        false,
        true,
        true,
        &Recorder::default(),
        &mut Vec::new(),
    );
    assert!(!closed.held_open);
    assert!(!closed.indeterminate);

    let still_occupied = finish(
        &Shared::default(),
        None,
        false,
        false,
        false,
        &Recorder::default(),
        &mut Vec::new(),
    );
    assert!(!still_occupied.held_open);

    let stopped_open = finish(
        &Shared::default(),
        Some(StopKind::Cancel),
        true,
        true,
        false,
        &Recorder::default(),
        &mut Vec::new(),
    );
    assert!(stopped_open.indeterminate);
    assert!(!stopped_open.held_open);

    let stopped_occupied = finish(
        &Shared::default(),
        Some(StopKind::Timeout),
        true,
        false,
        true,
        &Recorder::default(),
        &mut Vec::new(),
    );
    assert!(stopped_occupied.indeterminate);
    assert!(!stopped_occupied.held_open);

    let stopped_clean = finish(
        &Shared::default(),
        Some(StopKind::Timeout),
        true,
        true,
        true,
        &Recorder::default(),
        &mut Vec::new(),
    );
    assert!(!stopped_clean.indeterminate);
    assert!(!stopped_clean.held_open);
}

#[test]
fn an_interrupted_read_is_retried() {
    let shared = Arc::new(Shared::default());
    let reader = Arc::clone(&shared);
    read_output(
        Scripted {
            steps: vec![
                Err(io::Error::new(ErrorKind::Interrupted, "again")),
                Ok(b"hi".to_vec()),
            ],
        },
        &reader,
    );
    let inner = lock(&shared.inner);
    assert_eq!(inner.output, b"hi");
    assert!(inner.eof);
}

#[test]
fn a_read_error_ends_the_output() {
    let shared = Shared::default();
    read_output(
        Scripted {
            steps: vec![Err(io::Error::other("broken")), Ok(b"later".to_vec())],
        },
        &shared,
    );
    let inner = lock(&shared.inner);
    assert!(
        inner.output.is_empty(),
        "bytes after a read error were kept"
    );
    assert!(inner.eof);
}

struct Scripted {
    steps: Vec<io::Result<Vec<u8>>>,
}

impl Read for Scripted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.steps.is_empty() {
            return Ok(0);
        }
        match self.steps.remove(0) {
            Ok(bytes) => {
                let n = bytes.len().min(buf.len());
                if let Some(slot) = buf.get_mut(..n) {
                    slot.copy_from_slice(bytes.get(..n).unwrap_or(&[]));
                }
                Ok(n)
            }
            Err(err) => Err(err),
        }
    }
}

/// Passes `None` to the closure, the bound a fake clock gives when `until`
/// was still ahead at registration. With `wake` set, it first asserts that
/// the caller holds the waiter lock across `wait_until`, so no wake can land
/// between this point and the condvar wait, then delivers a wake from
/// another thread. That thread blocks on the lock until the wait releases
/// it, whenever it runs.
struct BoundlessClock {
    origin: Instant,
    wake: Option<Arc<Shared>>,
}

impl Clock for BoundlessClock {
    fn now(&self) -> Instant {
        self.origin
    }

    fn wall(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    fn sleep(&self, _duration: Duration) {}

    fn wait_until(&self, _until: Option<Instant>, wait: &mut dyn FnMut(Option<Duration>)) {
        if let Some(shared) = &self.wake {
            assert!(
                matches!(shared.inner.try_lock(), Err(TryLockError::WouldBlock)),
                "park does not hold the waiter lock across wait_until"
            );
            let shared = Arc::clone(shared);
            thread::spawn(move || shared.wake());
        }
        wait(None);
    }

    fn subscribe(&self, _waker: Weak<dyn Wake>) {}
}

#[track_caller]
fn assert_park_returns(clock: BoundlessClock, shared: Arc<Shared>, seen: u64) {
    let cancel = CancelToken::new();
    let (done, finished) = mpsc::channel();
    let origin = clock.origin;
    thread::spawn(move || {
        park(
            &clock,
            &shared,
            &cancel,
            origin.checked_add(Duration::from_secs(2)),
            false,
            false,
            seen,
        );
        done.send(()).unwrap();
    });
    assert!(
        Deadline::after(MUST_SUCCEED_WITHIN).recv(&finished).is_ok(),
        "waited {MUST_SUCCEED_WITHIN:?} for park to return"
    );
}

#[test]
fn a_wake_that_landed_before_park_is_not_lost() {
    let shared = Arc::new(Shared::default());
    let origin = FakeClock::new().origin();
    shared.wake();
    assert_park_returns(
        BoundlessClock { origin, wake: None },
        Arc::clone(&shared),
        0,
    );
    assert_ne!(lock(&shared.inner).seq, 0);
}

#[test]
fn a_wake_inside_wait_until_is_not_lost() {
    let shared = Arc::new(Shared::default());
    let origin = FakeClock::new().origin();
    assert_park_returns(
        BoundlessClock {
            origin,
            wake: Some(Arc::clone(&shared)),
        },
        Arc::clone(&shared),
        0,
    );
}

/// Truth table for `park`'s `guard.seq != seen || (wake_on_cancel &&
/// cancel.is_cancelled())`: each row flips one operand, so flipping either
/// operator changes a row. The moved-sequence row kills the `||`-to-`&&`
/// mutant; the two mixed cancel rows kill the `&&`-to-`||` mutant.
#[test]
fn park_wakes_on_sequence_or_on_cancel_while_running() {
    const STILL_PARKED: Duration = Duration::from_millis(200);
    // (sequence moved, wake_on_cancel, cancelled, park returns).
    for (moved, wake_on_cancel, cancelled, returns) in [
        (true, false, false, true),
        (false, false, false, false),
        (false, true, true, true),
        (false, true, false, false),
        (false, false, true, false),
    ] {
        let shared = Arc::new(Shared::default());
        if moved {
            shared.wake();
        }
        let cancel = CancelToken::new();
        if cancelled {
            cancel.cancel();
        }
        let origin = FakeClock::new().origin();
        let until = origin.checked_add(Duration::from_secs(2));
        let (done, parked) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        thread::spawn(move || {
            park(
                &BoundlessClock { origin, wake: None },
                &thread_shared,
                &cancel,
                until,
                false,
                wake_on_cancel,
                0,
            );
            done.send(()).unwrap();
        });
        if returns {
            assert!(
                Deadline::after(MUST_SUCCEED_WITHIN).recv(&parked).is_ok(),
                "park returned (moved={moved} wake_on_cancel={wake_on_cancel} cancelled={cancelled})"
            );
        } else {
            assert!(
                Deadline::after(STILL_PARKED).recv(&parked).is_err(),
                "park stayed (moved={moved} wake_on_cancel={wake_on_cancel} cancelled={cancelled})"
            );
            shared.wake();
            assert!(
                Deadline::after(MUST_SUCCEED_WITHIN).recv(&parked).is_ok(),
                "the stayed park was released (moved={moved} wake_on_cancel={wake_on_cancel} cancelled={cancelled})"
            );
        }
    }
}

/// How long a listing test waits on a command before it fails.
const LIST_DEADLINE: Duration = Duration::from_secs(10);

/// Runs `command` in the foreground with no move, on its own thread, and
/// returns how it finished.
fn run(dir: &std::path::Path, command: String) -> mpsc::Receiver<super::Finished> {
    let dir = dir.to_path_buf();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let clock = FakeClock::new();
        let cancel = CancelToken::new();
        let sandbox = crate::shell::sandbox::Settings {
            enabled: false,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: std::path::PathBuf::new(),
        };
        let ran = execute(
            std::path::Path::new("/bin/sh"),
            &command,
            &dir,
            Some(Duration::from_secs(3600)),
            clock.as_ref(),
            &cancel,
            &Recorder::default(),
            MovePolicy::Stay,
            None,
            None,
            None,
            &sandbox,
            &dir,
            None,
        )
        .unwrap();
        let super::Ran::Finished(finished, _) = ran else {
            panic!("a command that may not move moved");
        };
        let _sent = tx.send(finished);
    });
    rx
}

/// Whether `pgid` is listed within [`LIST_DEADLINE`]. The poll runs on its
/// own thread, so a stuck listing fails the test instead of hanging it.
fn wait_listed(pgid: u32) -> bool {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        while !support::group::live().contains(pgid) {
            thread::yield_now();
        }
        let _sent = tx.send(());
    });
    Deadline::after(LIST_DEADLINE).recv(&rx).is_ok()
}

#[test]
fn a_command_is_listed_while_it_runs_and_not_once_it_ends() {
    let dir = fakes::TempDir::new("fiber-groups-listed");
    let ready = Ready::new(dir.path());
    let done = run(dir.path(), ignores_sigterm(ready.path()));
    let pgid = ready.wait(fakes::Deadline::after(LIST_DEADLINE))[0];
    let watchdog = fakes::Watchdog::group(pgid);
    let _own = ready.wait(fakes::Deadline::after(LIST_DEADLINE));
    // The child's ready files do not prove the listing: `spawn` lists the
    // group only after `Command::spawn` returns.
    assert!(wait_listed(pgid), "the running group is listed");

    support::group::kill_every_group();
    // The run ends on its own pass: no cancel, no clock move.
    let finished = Deadline::after(LIST_DEADLINE)
        .recv(&done)
        .expect("the run ended");
    assert_eq!(finished.status.and_then(|status| status.signal()), Some(9));
    assert_eq!(finished.stop, None);
    assert!(!fakes::kill_group(pgid, "0").unwrap(), "the group is gone");
    assert!(
        !support::group::live().contains(pgid),
        "an empty group leaves the list"
    );
    watchdog.stand_down(fakes::Deadline::after(LIST_DEADLINE));
}

#[test]
fn a_finished_command_is_not_listed() {
    let dir = fakes::TempDir::new("fiber-groups-done");
    let ready = Ready::new(dir.path());
    let done = run(
        dir.path(),
        format!("echo $$ > '{}'", ready.path().display()),
    );
    let pgid = ready.wait(fakes::Deadline::after(LIST_DEADLINE))[0];
    let finished = Deadline::after(LIST_DEADLINE)
        .recv(&done)
        .expect("the run ended");
    assert_eq!(finished.status.and_then(|status| status.code()), Some(0));
    assert!(!support::group::live().contains(pgid));
}

/// The drain polls the group while it may still be occupied: with the
/// shell reaped and the pipe closed but the group alive, the drive notices
/// the group emptying with no further wake, long before the drain bound.
/// Without the poll (removed, or inverted to poll only once empty) the
/// drive sleeps until the bound instead.
#[test]
fn the_drain_polls_while_the_group_may_be_occupied() {
    let mut cmd = Command::new("sleep");
    cmd.arg("60").process_group(0);
    let mut child = cmd.spawn().expect("sleep spawned");
    let pgid = child.id();
    let watchdog = fakes::Watchdog::group(pgid);
    assert!(alive(pgid), "the running group probes live");

    // The shell is reaped and the pipe closed, but the group still holds
    // the sleeper: the drain below starts occupied.
    let shared = Arc::new(Shared::default());
    note_eof(&shared);
    lock(&shared.inner).reaped = true;

    let clock = FakeClock::new();
    let until = clock
        .origin()
        .checked_add(support::group::DRAIN)
        .expect("the drain bound fits");
    let (done, finished) = mpsc::channel();
    let drive_shared = Arc::clone(&shared);
    let drive_clock = Arc::clone(&clock);
    thread::spawn(move || {
        let mut progress = Run {
            phase: Phase::Draining { until },
            stop: None,
            sent_signal: false,
            seen_empty: false,
            stream_carry: Vec::new(),
            timeout_at: None,
            move_at: None,
            members: None,
            identity: None,
            pgid,
            hosted: None,
            listing: None,
            shared: drive_shared,
            ask: None,
            job: None,
            paced: None,
            feed: None,
        };
        let cancel = CancelToken::new();
        let end = pump(
            &mut progress,
            MovePolicy::Stay,
            drive_clock.as_ref(),
            &cancel,
            &Recorder::default(),
        );
        let _sent = done.send((progress.seen_empty, end));
    });

    // The sleeper dies with no output and no wake: only the drain's poll
    // can notice it is gone.
    fakes::kill_group(pgid, "KILL").expect("the kill sent");
    let (reaped, waited) = mpsc::channel();
    thread::spawn(move || {
        let _sent = reaped.send(child.wait());
    });
    let status = Deadline::after(LIST_DEADLINE)
        .recv(&waited)
        .expect("the killed child was reaped")
        .unwrap();
    assert_eq!(status.signal(), Some(9));
    let (saw_empty, end) = Deadline::after(LIST_DEADLINE)
        .recv(&finished)
        .expect("the drain noticed the emptied group within the deadline");
    assert!(saw_empty, "the drain saw the emptied group");
    let super::super::drive::LoopEnd::Finished(_) = end else {
        panic!("an occupied drain that empties finishes");
    };
    watchdog.stand_down(fakes::Deadline::after(LIST_DEADLINE));
}

/// `send_term` signals a group only when it was neither signalled nor seen
/// empty: each of the four pairs against a live group. A suppressed send
/// leaves the group running; the one real send ends it with SIGTERM. The
/// two mixed pairs kill the `||`-to-`&&` mutant, which would signal them.
#[test]
fn send_term_signals_only_a_group_neither_signalled_nor_empty() {
    use super::super::process_group::send_term;

    fn reap(mut child: std::process::Child) -> std::process::ExitStatus {
        let (done, waited) = mpsc::channel();
        thread::spawn(move || {
            let _sent = done.send(child.wait());
        });
        Deadline::after(LIST_DEADLINE)
            .recv(&waited)
            .expect("the child answered")
            .unwrap()
    }

    // (already sent, seen empty, the send signals, what it returns).
    for (sent, seen_empty, signalled, want) in [
        (false, false, true, true),
        (true, false, false, true),
        (false, true, false, false),
        (true, true, false, true),
    ] {
        let mut cmd = Command::new("sleep");
        cmd.arg("60").process_group(0);
        let child = cmd.spawn().expect("sleep spawned");
        let pgid = child.id();
        let watchdog = fakes::Watchdog::group(pgid);
        assert!(alive(pgid), "the running group probes live");

        assert_eq!(
            send_term(
                super::super::process_group::Stop::Group(pgid),
                sent,
                seen_empty
            ),
            want,
            "sent={sent} seen_empty={seen_empty}"
        );
        if signalled {
            assert_eq!(
                reap(child).signal(),
                Some(15),
                "SIGTERM ended the signalled group"
            );
        } else {
            assert!(
                alive(pgid),
                "a suppressed send leaves the group running \
                 (sent={sent} seen_empty={seen_empty})"
            );
            fakes::kill_group(pgid, "KILL").expect("the cleanup kill sent");
            assert_eq!(reap(child).signal(), Some(9));
        }
        watchdog.stand_down(fakes::Deadline::after(LIST_DEADLINE));
    }
}

#[test]
fn kill_every_group_kills_a_listed_group_and_then_drops_it() {
    let mut cmd = Command::new("sleep");
    cmd.arg("60");
    support::group::detach(&mut cmd, false);
    let (mut child, listing) = support::group::spawn(&mut cmd).expect("sleep spawned");
    let pgid = child.id();
    let watchdog = fakes::Watchdog::group(pgid);
    assert!(support::group::live().contains(pgid));

    support::group::kill_every_group();
    let (done, waited) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()).unwrap());
    let status = Deadline::after(LIST_DEADLINE)
        .recv(&waited)
        .expect("the killed child was reaped")
        .unwrap();
    assert_eq!(status.signal(), Some(9));
    // Reaped, the group is empty: the next kill drops it unsignalled.
    assert!(support::group::live().contains(pgid));
    // The probe can lag the reap (see `support::group::alive`'s doc): poll it until the kill prunes.
    fakes::within(
        &format!("group {pgid} to read not alive"),
        Deadline::after(LIST_DEADLINE),
        move || {
            let (_tick, ticked) = mpsc::channel::<()>();
            while alive(pgid) {
                let _waited = Deadline::after(support::group::GROUP_POLL).recv(&ticked);
            }
        },
    );
    support::group::kill_every_group();
    assert!(!support::group::live().contains(pgid));
    support::group::live().unlist(listing);
    watchdog.stand_down(fakes::Deadline::after(LIST_DEADLINE));
}

#[test]
fn note_eof_is_idempotent() {
    let shared = Shared::default();
    note_eof(&shared);
    let seq = lock(&shared.inner).seq;
    note_eof(&shared);
    assert_eq!(lock(&shared.inner).seq, seq);
    assert!(lock(&shared.inner).eof);
}

#[test]
fn a_complete_prefix_ends_on_a_character_boundary() {
    assert_eq!(complete_prefix(b""), 0);
    assert_eq!(complete_prefix(b"hi"), 2);
    // U+00E9, two bytes: a split lead waits.
    assert_eq!(complete_prefix(b"a\xC3"), 1);
    assert_eq!(complete_prefix(b"\xC3\xA9"), 2);
    // U+20AC, three bytes: one and two leads wait.
    assert_eq!(complete_prefix(b"\xE2"), 0);
    assert_eq!(complete_prefix(b"\xE2\x82"), 0);
    assert_eq!(complete_prefix(b"\xE2\x82\xAC"), 3);
    // U+1F600, four bytes: one, two and three leads wait.
    assert_eq!(complete_prefix(b"a\xF0"), 1);
    assert_eq!(complete_prefix(b"a\xF0\x9F"), 1);
    assert_eq!(complete_prefix(b"a\xF0\x9F\x98"), 1);
    assert_eq!(complete_prefix(b"a\xF0\x9F\x98\x80"), 5);
    // An invalid byte is consumed as U+FFFD at once, not held.
    assert_eq!(complete_prefix(b"\xFF"), 1);
    assert_eq!(complete_prefix(b"\xFFx"), 2);
    // An invalid byte in the middle is consumed; the length counts it.
    assert_eq!(complete_prefix(b"a\xFFb"), 3);
    // An invalid byte followed by an incomplete tail holds only the tail.
    assert_eq!(complete_prefix(b"\xFF\xE2"), 1);
}

#[test]
fn an_incomplete_tail_waits_for_the_next_chunk_and_streams_once_whole() {
    let shared = Shared::default();
    let recorder = Recorder::default();
    let mut carry = Vec::new();
    read_output(
        Scripted {
            steps: vec![Ok(b"a\xC3".to_vec())],
        },
        &shared,
    );
    stream_output(&shared, &recorder, &mut carry);
    assert_eq!(recorder.text(), "a");
    assert_eq!(carry, b"\xC3");
    read_output(
        Scripted {
            steps: vec![Ok(b"\xA9b".to_vec())],
        },
        &shared,
    );
    stream_output(&shared, &recorder, &mut carry);
    assert_eq!(recorder.text(), "a\u{e9}b");
    assert!(carry.is_empty());
}

#[test]
fn an_invalid_byte_streams_as_the_replacement_character() {
    let shared = Shared::default();
    let recorder = Recorder::default();
    read_output(
        Scripted {
            steps: vec![Ok(b"\xFFx".to_vec())],
        },
        &shared,
    );
    stream_output(&shared, &recorder, &mut Vec::new());
    assert_eq!(recorder.text(), "�x");
}

#[test]
fn finish_streams_the_queued_tail_lossily() {
    let shared = Shared::default();
    let recorder = Recorder::default();
    let mut carry = Vec::new();
    read_output(
        Scripted {
            steps: vec![Ok(b"a\xE2\x82".to_vec())],
        },
        &shared,
    );
    stream_output(&shared, &recorder, &mut carry);
    let finished = finish(&shared, None, false, true, true, &recorder, &mut carry);
    assert!(
        matches!(finished.output, super::Kept::Whole(bytes) if bytes == b"a\xE2\x82"),
        "the result keeps the whole output"
    );
    // The tail streams once: "a" is not repeated, and the concatenated
    // texts equal the lossy whole output.
    assert_eq!(
        recorder.text(),
        String::from_utf8_lossy(b"a\xE2\x82").into_owned()
    );
}

fn at(seconds: u64) -> Instant {
    FakeClock::new()
        .origin()
        .checked_add(Duration::from_secs(seconds))
        .unwrap()
}

#[test]
fn a_timeout_wins_over_every_move() {
    for policy in [
        MovePolicy::Stay,
        MovePolicy::Foreground,
        MovePolicy::Background,
    ] {
        assert_eq!(
            running_step(policy, true, true, true, Some(3), true, false),
            Step::Stop(StopKind::Timeout),
            "{policy:?}"
        );
    }
}

#[test]
fn a_reaped_foreground_shell_with_members_moves_before_a_due_timeout() {
    // RULING-4238-1: a timeout that falls due while the group is listed
    // cannot stop leftovers the shell's exit already ended the call over.
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            true,
            false,
            false,
            Some(3),
            false,
            false
        ),
        Step::Move(MoveReason::ShellExited { code: 3 })
    );
    // An empty group, a cancel, and every other policy keep their order.
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            true,
            false,
            true,
            Some(3),
            false,
            false
        ),
        Step::Stop(StopKind::Timeout)
    );
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            true,
            true,
            false,
            Some(3),
            false,
            false
        ),
        Step::Stop(StopKind::Timeout)
    );
    assert_eq!(
        running_step(MovePolicy::Stay, true, false, false, Some(3), false, false),
        Step::Stop(StopKind::Timeout)
    );
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            true,
            false,
            false,
            None,
            false,
            false
        ),
        Step::Stop(StopKind::Timeout)
    );
}

#[test]
fn a_cancel_wins_over_a_move_and_an_empty_group() {
    assert_eq!(
        running_step(
            MovePolicy::Background,
            false,
            true,
            true,
            Some(3),
            true,
            false
        ),
        Step::Stop(StopKind::Cancel)
    );
}

#[test]
fn an_empty_group_finishes_in_the_foreground() {
    // RULING-4430-3: a Background, Terminal or Monitor start on an empty
    // group moves with the started-in-background receipt instead of
    // draining; the job's end goes through the normal job path. Foreground
    // keeps the drain.
    for policy in [
        MovePolicy::Background,
        MovePolicy::Terminal,
        MovePolicy::Monitor,
    ] {
        assert_eq!(
            running_step(policy, false, false, true, Some(3), true, false),
            Step::Move(MoveReason::StartedInBackground),
            "{policy:?}"
        );
    }
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            false,
            true,
            None,
            true,
            false
        ),
        Step::Drain
    );
}

#[test]
fn a_reaped_shell_with_members_moves_before_the_other_triggers() {
    assert_eq!(
        running_step(
            MovePolicy::Background,
            false,
            false,
            false,
            Some(3),
            true,
            false
        ),
        Step::Move(MoveReason::ShellExited { code: 3 })
    );
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            false,
            false,
            Some(3),
            false,
            false
        ),
        Step::Move(MoveReason::ShellExited { code: 3 })
    );
}

#[test]
fn run_in_background_moves_on_the_first_pass() {
    assert_eq!(
        running_step(
            MovePolicy::Background,
            false,
            false,
            false,
            None,
            false,
            false
        ),
        Step::Move(MoveReason::StartedInBackground)
    );
    assert_eq!(
        running_step(
            MovePolicy::Background,
            false,
            false,
            false,
            None,
            true,
            false
        ),
        Step::Move(MoveReason::StartedInBackground)
    );
}

#[test]
fn thirty_seconds_moves_a_foreground_command_that_is_still_running() {
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            false,
            false,
            None,
            true,
            false
        ),
        Step::Move(MoveReason::AfterThirtySeconds)
    );
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            false,
            false,
            None,
            false,
            false
        ),
        Step::Park
    );
}

#[test]
fn the_background_command_moves_a_foreground_command_before_thirty_seconds() {
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            false,
            false,
            None,
            false,
            true
        ),
        Step::Move(MoveReason::BackgroundCommand)
    );
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            false,
            false,
            None,
            true,
            true
        ),
        Step::Move(MoveReason::BackgroundCommand)
    );
}

#[test]
fn the_background_command_yields_to_a_stop_a_drain_and_a_shell_exit() {
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            true,
            false,
            false,
            None,
            false,
            true
        ),
        Step::Stop(StopKind::Timeout)
    );
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            true,
            false,
            None,
            false,
            true
        ),
        Step::Stop(StopKind::Cancel)
    );
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            false,
            true,
            None,
            false,
            true
        ),
        Step::Drain
    );
    assert_eq!(
        running_step(
            MovePolicy::Foreground,
            false,
            false,
            false,
            Some(3),
            false,
            true
        ),
        Step::Move(MoveReason::ShellExited { code: 3 })
    );
}

#[test]
fn the_background_command_does_not_move_a_command_that_never_moves() {
    assert_eq!(
        running_step(MovePolicy::Stay, false, false, false, None, false, true),
        Step::Park
    );
    assert_eq!(
        running_step(
            MovePolicy::Background,
            false,
            false,
            false,
            None,
            false,
            true
        ),
        Step::Move(MoveReason::StartedInBackground)
    );
}

#[test]
fn a_shell_without_jobs_never_moves() {
    assert_eq!(
        running_step(MovePolicy::Stay, false, false, false, Some(3), true, false),
        Step::Park
    );
    assert_eq!(
        running_step(MovePolicy::Stay, false, false, false, None, true, false),
        Step::Park
    );
}

#[test]
fn the_park_deadline_is_the_earlier_of_the_timeout_and_thirty_seconds() {
    let thirty = at(30);
    let ten_minutes = at(600);
    assert_eq!(
        wait_deadline(MovePolicy::Foreground, Some(ten_minutes), Some(thirty)),
        Some(thirty)
    );
    assert_eq!(
        wait_deadline(MovePolicy::Foreground, Some(thirty), Some(ten_minutes)),
        Some(thirty)
    );
    assert_eq!(
        wait_deadline(MovePolicy::Foreground, Some(thirty), Some(thirty)),
        Some(thirty)
    );
    assert_eq!(
        wait_deadline(MovePolicy::Stay, Some(ten_minutes), Some(thirty)),
        Some(ten_minutes)
    );
    assert_eq!(
        wait_deadline(MovePolicy::Background, Some(ten_minutes), Some(thirty)),
        Some(ten_minutes)
    );
    assert_eq!(
        wait_deadline(MovePolicy::Foreground, None, Some(thirty)),
        Some(thirty)
    );
    assert_eq!(
        wait_deadline(MovePolicy::Foreground, Some(thirty), None),
        Some(thirty)
    );
    assert_eq!(wait_deadline(MovePolicy::Foreground, None, None), None);
}

#[test]
fn a_missing_exit_code_is_reported_as_zero() {
    assert_eq!(exit_code_of(None), 0);
    let killed = Command::new("sh")
        .args(["-c", "kill -USR1 $$"])
        .status()
        .unwrap();
    assert!(killed.code().is_none());
    assert_eq!(exit_code_of(Some(killed)), 0);
    let exited = Command::new("sh").args(["-c", "exit 3"]).status().unwrap();
    assert_eq!(exit_code_of(Some(exited)), 3);
}

#[test]
fn attaching_a_file_keeps_each_byte_once_in_order() {
    let dir = fakes::TempDir::new("fiber-shell-attach");
    let path = dir.path().join("out.log");
    let shared = Arc::new(Shared::default());
    lock(&shared.inner).output.extend_from_slice(b"ab");
    let moved = parked(Arc::clone(&shared));
    moved.attach_output(std::fs::File::create(&path).unwrap(), &path);
    assert!(lock(&shared.inner).output.is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), b"ab");
    read_output(
        Scripted {
            steps: vec![Ok(b"cd".to_vec())],
        },
        &shared,
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"abcd");
    assert!(lock(&shared.inner).output.is_empty());
}

#[test]
fn bytes_after_discard_are_not_written_to_the_file() {
    let dir = fakes::TempDir::new("fiber-shell-discard");
    let path = dir.path().join("out.log");
    let shared = Arc::new(Shared::default());
    lock(&shared.inner).output.extend_from_slice(b"ab");
    parked(Arc::clone(&shared)).attach_output(std::fs::File::create(&path).unwrap(), &path);
    lock(&shared.inner).discard = true;
    read_output(
        Scripted {
            steps: vec![Ok(b"no".to_vec())],
        },
        &shared,
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"ab");
}

fn parked(shared: Arc<Shared>) -> Moved {
    Moved {
        reason: MoveReason::StartedInBackground,
        bridge: None,
        progress: Run {
            phase: Phase::Running,
            stop: None,
            sent_signal: false,
            seen_empty: false,
            stream_carry: Vec::new(),
            timeout_at: None,
            move_at: None,
            members: None,
            identity: None,
            pgid: 2,
            hosted: None,
            listing: None,
            shared,
            ask: None,
            job: None,
            paced: None,
            feed: None,
        },
        cap: OUTPUT_CAP,
        spill: None,
        protection: None,
    }
}

#[test]
fn the_cap_stops_a_running_job_like_a_cancel() {
    let shared = Shared::default();
    let cancel = CancelToken::new();
    assert!(!super::super::drive::view(&shared, &cancel).cancelled);
    lock(&shared.inner).cap_fired = true;
    assert!(super::super::drive::view(&shared, &cancel).cancelled);
}

#[test]
fn finish_reports_a_fired_cap() {
    let shared = Shared::default();
    let open = |shared: &Shared| {
        finish(
            shared,
            None,
            false,
            true,
            true,
            &Recorder::default(),
            &mut Vec::new(),
        )
    };
    assert!(!open(&shared).capped);
    lock(&shared.inner).cap_fired = true;
    assert!(open(&shared).capped);
}

const JOB_DEADLINE: Duration = Duration::from_secs(10);

/// A command moved to a job and driven on its own thread. The command
/// writes its group id, then holds `block` open read-write on fd 3, and each
/// `go` lets it past its next `read -r _ <&3`. The one descriptor, held by
/// both sides, never rendezvouses on an open and never reads end-of-file.
struct Job {
    dir: fakes::TempDir,
    clock: Arc<FakeClock>,
    deltas: Arc<fakes::jobs::JobDeltas>,
    block: std::fs::File,
    done: mpsc::Receiver<super::Finished>,
    out: std::path::PathBuf,
    pgid: u32,
    watchdog: fakes::Watchdog,
    _ready: fakes::children::Ready,
}

impl Job {
    fn start(name: &str, cap: u64, script: &str) -> Self {
        let dir = fakes::TempDir::new(name);
        let ready = fakes::children::Ready::new(dir.path());
        let block = dir.path().join("block");
        let command = format!(
            "echo $$ > '{ready}'\nmkfifo '{block}'\nexec 3<>'{block}'\necho $$ >> '{ready}'\n{script}",
            ready = ready.path().display(),
            block = block.display(),
        );
        let clock = FakeClock::new();
        let cancel = CancelToken::new();
        let sandbox = crate::shell::sandbox::Settings {
            enabled: false,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: std::path::PathBuf::new(),
        };
        let workspace = dir.path().to_path_buf();
        let ran = execute(
            std::path::Path::new("/bin/sh"),
            &command,
            dir.path(),
            Some(Duration::from_secs(3600)),
            clock.as_ref(),
            &cancel,
            &Recorder::default(),
            MovePolicy::Background,
            None,
            None,
            None,
            &sandbox,
            &workspace,
            None,
        )
        .unwrap();
        let super::Ran::Moved(mut moved) = ran else {
            panic!("the command did not move");
        };
        let pgid = moved.pgid();
        let watchdog = fakes::Watchdog::group(pgid);
        moved.cap = cap;
        let out = dir.path().join("job.log");
        moved.attach_output(std::fs::File::create(&out).unwrap(), &out);
        moved.arm(&cancel);
        moved.detach_call_cancel();
        let deltas = Arc::new(fakes::jobs::JobDeltas::default());
        let stream = super::super::output::PacedStream::job(
            contract::JobId("j_t".to_owned()),
            Arc::clone(&deltas) as Arc<dyn contract::emit::Emit>,
        );
        let job_clock = Arc::clone(&clock);
        let (tx, done) = mpsc::channel();
        thread::spawn(move || {
            let (finished, _) = moved.drive_job(job_clock.as_ref(), &cancel, stream, None);
            let _sent = tx.send(finished);
        });
        // Both lines: the fifo exists and fd 3 is open once the second arrives.
        assert_eq!(ready.wait(fakes::Deadline::after(JOB_DEADLINE))[0], pgid);
        let _own = ready.wait(fakes::Deadline::after(JOB_DEADLINE));
        // Read-write, so the open never waits for the shell.
        let block = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&block)
            .unwrap();
        Self {
            dir,
            clock,
            deltas,
            block,
            done,
            out,
            pgid,
            watchdog,
            _ready: ready,
        }
    }

    /// Lets the command past its next read.
    fn go(&self) {
        std::io::Write::write_all(&mut &self.block, b"go\n").unwrap();
    }

    /// The job's end, waited for at most [`JOB_DEADLINE`].
    #[track_caller]
    fn end(self) -> (super::Finished, fakes::TempDir, Arc<fakes::jobs::JobDeltas>) {
        let finished = Deadline::after(JOB_DEADLINE)
            .recv(&self.done)
            .expect("the job's drive did not return within the deadline");
        assert!(!alive(self.pgid), "the group was left running");
        self.watchdog
            .stand_down(fakes::Deadline::after(JOB_DEADLINE));
        (finished, self.dir, self.deltas)
    }
}

#[test]
fn output_past_the_cap_stops_the_job_and_the_file_keeps_the_cap() {
    let job = Job::start(
        "fiber-job-cap",
        1000,
        "read -r _ <&3\nhead -c 2000 /dev/zero | tr '\\0' x\nread -r _ <&3\n",
    );
    job.go();
    let out = job.out.clone();
    let (finished, _dir, _deltas) = job.end();
    assert!(finished.capped);
    assert_eq!(finished.stop, Some(StopKind::Cancel));
    assert_eq!(std::fs::read(out).unwrap().len(), 1000);
}

#[test]
fn a_command_that_passes_the_cap_and_exits_at_once_still_ends_capped() {
    let job = Job::start(
        "fiber-job-cap-exit",
        1000,
        "read -r _ <&3\nhead -c 2000 /dev/zero | tr '\\0' x\n",
    );
    job.go();
    let out = job.out.clone();
    let (finished, _dir, _deltas) = job.end();
    assert!(finished.capped);
    assert_eq!(std::fs::read(out).unwrap().len(), 1000);
}

#[test]
fn a_command_under_the_cap_is_unaffected() {
    let job = Job::start(
        "fiber-job-under-cap",
        1000,
        "read -r _ <&3\nhead -c 500 /dev/zero | tr '\\0' x\n",
    );
    job.go();
    let out = job.out.clone();
    let (finished, _dir, _deltas) = job.end();
    assert!(!finished.capped);
    assert_eq!(finished.stop, None);
    assert_eq!(exit_code_of(finished.status), 0);
    assert_eq!(std::fs::read(out).unwrap().len(), 500);
}

#[test]
fn a_job_streams_paced_deltas_and_flushes_the_rest_at_its_end() {
    let job = Job::start(
        "fiber-job-delta",
        super::OUTPUT_CAP,
        "read -r _ <&3\nprintf one\nread -r _ <&3\nprintf two\nread -r _ <&3\nprintf three\n",
    );
    let due = job.clock.origin() + Duration::from_millis(100);
    job.go();
    assert!(
        job.deltas
            .wait_for_text("one", fakes::Deadline::after(JOB_DEADLINE)),
        "waited {JOB_DEADLINE:?} for the first delta"
    );
    job.go();
    // Parked at the interval: the second write is held, not emitted.
    assert!(
        job.clock
            .await_parked(due, fakes::Deadline::after(JOB_DEADLINE)),
        "waited {JOB_DEADLINE:?} for the job to park for the held delta"
    );
    assert_eq!(job.deltas.text(), "one");
    job.clock.advance_when_parked(
        Some(due),
        None,
        Duration::from_millis(100),
        &Deadline::after(JOB_DEADLINE),
    );
    assert!(
        job.deltas
            .wait_for_text("onetwo", fakes::Deadline::after(JOB_DEADLINE)),
        "waited {JOB_DEADLINE:?} for the held delta after the interval"
    );
    job.go();
    let (finished, _dir, deltas) = job.end();
    assert!(!finished.capped);
    let texts: Vec<_> = deltas.deltas().into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, ["one", "two", "three"]);
}

/// A monitor moves as `run_in_background` does: a timeout (its deadline)
/// comes first, then it moves on the first pass — an empty group included
/// (RULING-4430-3).
#[test]
fn a_monitor_moves_on_the_first_pass_after_its_deadline_and_an_empty_group() {
    let step = |timed_out, empty| {
        running_step(
            MovePolicy::Monitor,
            timed_out,
            false,
            empty,
            None,
            false,
            false,
        )
    };
    assert_eq!(step(true, true), Step::Stop(StopKind::Timeout));
    assert_eq!(
        step(false, true),
        Step::Move(MoveReason::StartedInBackground)
    );
    assert_eq!(
        step(false, false),
        Step::Move(MoveReason::StartedInBackground)
    );
    let clock = FakeClock::new();
    let deadline = clock.now() + Duration::from_secs(300);
    assert_eq!(
        wait_deadline(
            MovePolicy::Monitor,
            Some(deadline),
            Some(clock.now() + Duration::from_secs(30))
        ),
        Some(deadline)
    );
}

use super::super::spill::Config as SpillConfig;

fn spill_config(dir: &std::path::Path) -> SpillConfig {
    SpillConfig {
        dir: dir.to_path_buf(),
        bound: contract::tool::Bound {
            start: 8192,
            end: 8192,
        },
        wrap: None,
        name: None,
    }
}

#[test]
fn a_foreground_command_past_a_mebibyte_spills() {
    let dir = fakes::TempDir::new("fiber-shell-foreground-spill");
    let artifacts = dir.path().join("artifacts");
    std::fs::create_dir(&artifacts).unwrap();
    // The blocking call runs on its own thread: a stalled child fails
    // the test at the deadline instead of hanging it (`docs/testing.md`,
    // "Waits and timeouts"). The command ends on its own; the fake clock
    // is never advanced.
    let work = dir.path().to_path_buf();
    let ran = fakes::within(
        "a foreground command past a mebibyte",
        Deadline::after(JOB_DEADLINE),
        move || {
            let sandbox = crate::shell::sandbox::Settings {
                enabled: false,
                allow_write: Vec::new(),
                deny_read: Vec::new(),
                fiber_home: std::path::PathBuf::new(),
            };
            let workspace = work.clone();
            execute(
                std::path::Path::new("/bin/sh"),
                "head -c 1048577 /dev/zero | tr '\\0' a",
                &work,
                Some(Duration::from_secs(60)),
                FakeClock::new().as_ref(),
                &CancelToken::new(),
                &Recorder::default(),
                MovePolicy::Foreground,
                None,
                Some(spill_config(&artifacts)),
                None,
                &sandbox,
                &workspace,
                None,
            )
            .unwrap()
        },
    );
    let super::Ran::Finished(finished, _) = ran else {
        panic!("a quick command moved");
    };
    let super::Kept::Spilled(spill) = finished.output else {
        panic!("a command past a mebibyte spills");
    };
    let spilled = spill.close(None, "Exit code 0.");
    assert!(spilled.file.is_ok());
    assert_eq!(spilled.removed, 1048577 + 14 - 16_384);
}

#[test]
fn a_command_moved_at_once_never_spills() {
    let dir = fakes::TempDir::new("fiber-shell-background-no-spill");
    let artifacts = dir.path().join("artifacts");
    std::fs::create_dir(&artifacts).unwrap();
    let release = dir.path().join("release");
    // The command holds until the test observes the move, so the move
    // always wins the race with the command's end. The loop is bounded,
    // so a failure before the release still ends the child.
    let held = format!(
        "i=0\nwhile test \"$i\" -lt 600; do\ntest -e '{}' && exit 0\ni=$((i + 1))\nsleep 0.1\ndone\n",
        release.display()
    );
    let clock = FakeClock::new();
    let cancel = CancelToken::new();
    let work = dir.path().to_path_buf();
    // `execute` and `resume` both block: each runs on its own thread
    // under the deadline (`docs/testing.md`, "Waits and timeouts").
    let moved = fakes::within(
        "a background command moves",
        Deadline::after(JOB_DEADLINE),
        {
            let clock = Arc::clone(&clock);
            let cancel = cancel.clone();
            let artifacts = artifacts.clone();
            move || {
                let sandbox = crate::shell::sandbox::Settings {
                    enabled: false,
                    allow_write: Vec::new(),
                    deny_read: Vec::new(),
                    fiber_home: std::path::PathBuf::new(),
                };
                let workspace = work.clone();
                let ran = execute(
                    std::path::Path::new("/bin/sh"),
                    &held,
                    &work,
                    Some(Duration::from_secs(60)),
                    clock.as_ref(),
                    &cancel,
                    &Recorder::default(),
                    MovePolicy::Background,
                    None,
                    Some(spill_config(&artifacts)),
                    None,
                    &sandbox,
                    &workspace,
                    None,
                )
                .unwrap();
                let super::Ran::Moved(moved) = ran else {
                    panic!("a background command did not move");
                };
                moved
            }
        },
    );
    // The move is observed: releasing the command lets it end.
    std::fs::write(&release, b"go\n").unwrap();
    {
        let inner = super::super::output::lock(&moved.progress.shared.inner);
        assert!(inner.spill_config.is_none());
        assert!(inner.spill.is_none());
    }
    // The move's command ends cleanly back in the foreground.
    let finished = fakes::within("a moved command resumes", Deadline::after(JOB_DEADLINE), {
        let clock = Arc::clone(&clock);
        let cancel = cancel.clone();
        move || {
            moved
                .resume(clock.as_ref(), &cancel, &Recorder::default())
                .0
        }
    });
    assert!(matches!(finished.output, super::Kept::Whole(_)));
    assert!(std::fs::read_dir(&artifacts).unwrap().next().is_none());
}

#[test]
fn a_resumed_command_with_a_file_does_not_arm_the_spill() {
    let dir = fakes::TempDir::new("fiber-shell-resume-filed");
    let artifacts = dir.path().join("artifacts");
    std::fs::create_dir(&artifacts).unwrap();
    let release = dir.path().join("release");
    // The command holds until the test observes the move, so the move
    // always wins the race with the command's end. The loop is bounded,
    // so a failure before the release still ends the child.
    let held = format!(
        "i=0\nwhile test \"$i\" -lt 600; do\ntest -e '{}' && exit 0\ni=$((i + 1))\nsleep 0.1\ndone\n",
        release.display()
    );
    let clock = FakeClock::new();
    let cancel = CancelToken::new();
    let work = dir.path().to_path_buf();
    // `execute` and `resume` both block: each runs on its own thread
    // under the deadline (`docs/testing.md`, "Waits and timeouts").
    let moved = fakes::within(
        "a background command moves",
        Deadline::after(JOB_DEADLINE),
        {
            let clock = Arc::clone(&clock);
            let cancel = cancel.clone();
            move || {
                let sandbox = crate::shell::sandbox::Settings {
                    enabled: false,
                    allow_write: Vec::new(),
                    deny_read: Vec::new(),
                    fiber_home: std::path::PathBuf::new(),
                };
                let workspace = work.clone();
                let ran = execute(
                    std::path::Path::new("/bin/sh"),
                    &held,
                    &work,
                    Some(Duration::from_secs(60)),
                    clock.as_ref(),
                    &cancel,
                    &Recorder::default(),
                    MovePolicy::Background,
                    None,
                    Some(spill_config(&artifacts)),
                    None,
                    &sandbox,
                    &workspace,
                    None,
                )
                .unwrap();
                let super::Ran::Moved(moved) = ran else {
                    panic!("a background command did not move");
                };
                moved
            }
        },
    );
    // The job's file arrived first: the resume must not arm the spill
    // over it, so the buffered output stays whole. Injected while the
    // command is still held, so its end cannot land before this state.
    {
        let mut inner = super::super::output::lock(&moved.progress.shared.inner);
        inner.output = vec![b'y'; super::super::spill::SPILL_AT + 1];
        inner.file = Some(std::fs::File::create(dir.path().join("j_1.log")).unwrap());
    }
    // The move is observed: releasing the command lets it end.
    std::fs::write(&release, b"go\n").unwrap();
    let finished = fakes::within("a filed command resumes", Deadline::after(JOB_DEADLINE), {
        let clock = Arc::clone(&clock);
        let cancel = cancel.clone();
        move || {
            moved
                .resume(clock.as_ref(), &cancel, &Recorder::default())
                .0
        }
    });
    assert!(
        matches!(finished.output, super::Kept::Whole(_)),
        "a resumed command with a file stays whole"
    );
}

#[test]
fn a_resumed_command_arms_the_spill() {
    let dir = fakes::TempDir::new("fiber-shell-resume-spill");
    let artifacts = dir.path().join("artifacts");
    std::fs::create_dir(&artifacts).unwrap();
    let release = dir.path().join("release");
    // The command holds until the test observes the move, so the move
    // always wins the race with the command's end. The loop is bounded,
    // so a failure before the release still ends the child.
    let held = format!(
        "i=0\nwhile test \"$i\" -lt 600; do\ntest -e '{}' && break\ni=$((i + 1))\nsleep 0.1\ndone\nhead -c 2097152 /dev/zero | tr '\\0' a\n",
        release.display()
    );
    let clock = FakeClock::new();
    let cancel = CancelToken::new();
    let work = dir.path().to_path_buf();
    // `execute` and `resume` both block: each runs on its own thread
    // under the deadline (`docs/testing.md`, "Waits and timeouts").
    let moved = fakes::within(
        "a background command moves",
        Deadline::after(JOB_DEADLINE),
        {
            let clock = Arc::clone(&clock);
            let cancel = cancel.clone();
            move || {
                let sandbox = crate::shell::sandbox::Settings {
                    enabled: false,
                    allow_write: Vec::new(),
                    deny_read: Vec::new(),
                    fiber_home: std::path::PathBuf::new(),
                };
                let workspace = work.clone();
                let ran = execute(
                    std::path::Path::new("/bin/sh"),
                    &held,
                    &work,
                    Some(Duration::from_secs(60)),
                    clock.as_ref(),
                    &cancel,
                    &Recorder::default(),
                    MovePolicy::Background,
                    None,
                    Some(spill_config(&artifacts)),
                    None,
                    &sandbox,
                    &workspace,
                    None,
                )
                .unwrap();
                let super::Ran::Moved(moved) = ran else {
                    panic!("a background command did not move");
                };
                moved
            }
        },
    );
    // The move is observed: releasing the command lets it run its payload.
    std::fs::write(&release, b"go\n").unwrap();
    // A move on the first pass never spills; the resume arms it, and the
    // command's output past 1 MiB spills from there.
    let finished = fakes::within("a moved command resumes", Deadline::after(JOB_DEADLINE), {
        let clock = Arc::clone(&clock);
        let cancel = cancel.clone();
        move || {
            moved
                .resume(clock.as_ref(), &cancel, &Recorder::default())
                .0
        }
    });
    let super::Kept::Spilled(spill) = finished.output else {
        panic!("a resumed command past a mebibyte spills");
    };
    let spilled = spill.close(None, "Exit code 0.");
    assert!(spilled.file.is_ok());
}

/// The reap window: the group probe can lag the reap while the group is
/// already empty. A successful listing that finds no members finishes the
/// call in the foreground with the shell's output and exit code, however
/// the probe lags.
#[test]
fn a_successful_empty_listing_finishes_foreground_when_alive_probe_lags() {
    fn always_alive(_pgid: u32) -> bool {
        true
    }
    let dir = fakes::TempDir::new("fiber-shell-empty-listing");
    // A `ps` that lists nothing and succeeds: the group has no members.
    let ps = fakes::script(dir.path(), "ps", "exit 0");
    let work = dir.path().to_path_buf();
    let (tx, rx) = mpsc::channel();
    // The blocking call runs on its own thread: a stuck drive fails the
    // test at the deadline instead of hanging it.
    thread::spawn(move || {
        let clock = FakeClock::new();
        let cancel = CancelToken::new();
        let sandbox = crate::shell::sandbox::Settings {
            enabled: false,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: std::path::PathBuf::new(),
        };
        let ran = super::execute_inner_with_session(
            std::path::Path::new("/bin/sh"),
            "true",
            &work,
            Some(Duration::from_secs(60)),
            clock.as_ref(),
            &cancel,
            &Recorder::default(),
            MovePolicy::Foreground,
            None,
            None,
            None,
            &sandbox,
            &work,
            None,
            None,
            always_alive,
            &ps,
            super::super::sandbox::install,
        )
        .unwrap();
        let _sent = tx.send(ran);
    });
    let ran = Deadline::after(JOB_DEADLINE)
        .recv(&rx)
        .expect("the foreground call ended within the deadline");
    let super::Ran::Finished(finished, _) = ran else {
        panic!("a shell with no members left finishes in the foreground");
    };
    assert_eq!(exit_code_of(finished.status), 0);
}

/// Drives one reaped shell with the probe answering alive, so only the
/// member listing can move it. The shell exited with code 3; `ps` is the
/// member-query program under test.
fn drive_shell_exit(ps: &std::path::Path) -> (LoopEnd, Run) {
    fn always_alive(_pgid: u32) -> bool {
        true
    }
    let shared = Arc::new(Shared::default());
    note_eof(&shared);
    {
        let mut inner = lock(&shared.inner);
        inner.reaped = true;
        inner.status = Some(
            Command::new("sh")
                .args(["-c", "exit 3"])
                .status()
                .expect("the exit status"),
        );
    }
    let clock = FakeClock::new();
    let mut progress = Run {
        phase: Phase::Running,
        stop: None,
        sent_signal: false,
        seen_empty: false,
        stream_carry: Vec::new(),
        timeout_at: None,
        move_at: None,
        members: None,
        identity: None,
        pgid: 99,
        hosted: None,
        listing: None,
        shared,
        ask: None,
        job: None,
        paced: None,
        feed: None,
    };
    let cancel = CancelToken::new();
    let end = pump_inner(
        &mut progress,
        MovePolicy::Foreground,
        clock.as_ref(),
        &cancel,
        &Recorder::default(),
        always_alive,
        ps,
    );
    (end, progress)
}

/// A listing that names members moves the command at once and saves the
/// names on the run for the receipt, even when the alive probe lags.
#[test]
fn a_members_listing_moves_at_once_and_is_saved_for_the_receipt() {
    let dir = fakes::TempDir::new("fiber-shell-members-save");
    let ps = fakes::script(
        dir.path(),
        "ps",
        "printf '  12  99 sleep\\n  34  99 my cmd\\n'",
    );
    let (end, progress) = drive_shell_exit(&ps);
    let LoopEnd::Move(MoveReason::ShellExited { code }) = end else {
        panic!("a shell that left members moves");
    };
    assert_eq!(code, 3);
    // `docs/tools.md` promises the names, not their order: `ps` prints in
    // its own order, so the test compares the listing as a set.
    let Some(GroupMembers::Members(names)) = &progress.members else {
        panic!(
            "a shell that left members saves them, got {:?}",
            progress.members
        );
    };
    let mut got: Vec<&str> = names.iter().map(String::as_str).collect();
    got.sort_unstable();
    assert_eq!(got, ["my cmd (34)", "sleep (12)"]);
}

/// A listing that never answers moves the command and saves the failure
/// on the run, so no real child is left untracked.
#[test]
fn an_unavailable_listing_moves_and_is_saved_for_the_receipt() {
    let dir = fakes::TempDir::new("fiber-shell-unavailable-save");
    let (end, progress) = drive_shell_exit(&dir.path().join("missing"));
    let LoopEnd::Move(MoveReason::ShellExited { code }) = end else {
        panic!("an unreadable listing still moves");
    };
    assert_eq!(code, 3);
    assert_eq!(progress.members, Some(GroupMembers::Unavailable));
}

/// A monitor-started command that already exited with an empty group still
/// moves at once with a job receipt. `docs/tools.md`, "Moving to the
/// background", moves a command started with `monitor` at once, and the
/// receipt names the `job_id`. The probe answers dead and the shell is
/// already reaped: the "command ended before the start reply" order behind
/// #4430's 2026-12-04 sighting (run 47345980103), where the start answered
/// with a jobless foreground result and the script's receipt match failed.
#[test]
fn a_monitor_start_on_an_already_finished_command_still_moves_at_once() {
    fn always_dead(_pgid: u32) -> bool {
        false
    }
    let shared = Arc::new(Shared::default());
    note_eof(&shared);
    {
        let mut inner = lock(&shared.inner);
        inner.reaped = true;
        inner.status = Some(
            Command::new("sh")
                .args(["-c", "exit 0"])
                .status()
                .expect("the exit status"),
        );
    }
    let clock = FakeClock::new();
    let mut progress = Run {
        phase: Phase::Running,
        stop: None,
        sent_signal: false,
        seen_empty: false,
        stream_carry: Vec::new(),
        timeout_at: None,
        move_at: None,
        members: None,
        identity: None,
        pgid: 99,
        hosted: None,
        listing: None,
        shared,
        ask: None,
        job: None,
        paced: None,
        feed: None,
    };
    let cancel = CancelToken::new();
    let end = pump_inner(
        &mut progress,
        MovePolicy::Monitor,
        clock.as_ref(),
        &cancel,
        &Recorder::default(),
        always_dead,
        Path::new("ps"),
    );
    let LoopEnd::Move(MoveReason::StartedInBackground) = end else {
        panic!("a monitor start on a finished command still moves at once");
    };
}

/// RULING-4430-3: a Background start whose command already exited still
/// opens a job, and that job ends promptly keeping the command's output.
/// `printf hello` finishes before the first pass; the move carries it, and
/// the job's drive ends through the normal job path with the bytes kept.
#[test]
fn a_job_opened_on_an_empty_group_ends_promptly_and_keeps_its_output() {
    let dir = fakes::TempDir::new("fiber-shell-empty-group-job");
    let clock = FakeClock::new();
    let cancel = CancelToken::new();
    let sandbox = crate::shell::sandbox::Settings {
        enabled: false,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: std::path::PathBuf::new(),
    };
    let ran = execute(
        std::path::Path::new("/bin/sh"),
        "printf hello",
        dir.path(),
        Some(Duration::from_secs(60)),
        clock.as_ref(),
        &cancel,
        &Recorder::default(),
        MovePolicy::Background,
        None,
        None,
        None,
        &sandbox,
        dir.path(),
        None,
    )
    .unwrap();
    let super::Ran::Moved(mut moved) = ran else {
        panic!("a background start on a finished command still moves");
    };
    let pgid = moved.pgid();
    let watchdog = fakes::Watchdog::group(pgid);
    let out = dir.path().join("job.log");
    moved.attach_output(std::fs::File::create(&out).unwrap(), &out);
    moved.arm(&cancel);
    moved.detach_call_cancel();
    let deltas = Arc::new(fakes::jobs::JobDeltas::default());
    let (tx, done) = mpsc::channel();
    thread::spawn({
        let clock = Arc::clone(&clock);
        let cancel = cancel.clone();
        move || {
            let stream = super::super::output::PacedStream::job(
                contract::JobId("j_t".to_owned()),
                Arc::clone(&deltas) as Arc<dyn contract::emit::Emit>,
            );
            let (finished, _) = moved.drive_job(clock.as_ref(), &cancel, stream, None);
            let _sent = tx.send(finished);
        }
    });
    let finished = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("a job opened on an empty group ends promptly");
    assert!(!alive(pgid), "the group was left running");
    watchdog.stand_down(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(exit_code_of(finished.status), 0);
    // The move copies the foreground bytes to the job's file (`Inner::attach`),
    // so the finished in-memory output is empty and the file keeps them.
    assert!(matches!(finished.output, super::Kept::Whole(_)));
    assert_eq!(std::fs::read(&out).unwrap(), b"hello");
}

/// Only a shell exit lists the group: any other move returns at once
/// without running the member query.
#[test]
fn only_a_shell_exit_lists_the_group_before_moving() {
    let dir = fakes::TempDir::new("fiber-shell-no-list");
    let probe = dir.path().join("probe");
    let ps = fakes::script(
        dir.path(),
        "ps",
        &format!("echo started > '{}'; exit 0", probe.display()),
    );
    let shared = Arc::new(Shared::default());
    let clock = FakeClock::new();
    let mut progress = Run {
        phase: Phase::Running,
        stop: None,
        sent_signal: false,
        seen_empty: false,
        stream_carry: Vec::new(),
        timeout_at: None,
        move_at: Some(clock.origin()),
        members: None,
        identity: None,
        pgid: 99,
        hosted: None,
        listing: None,
        shared,
        ask: None,
        job: None,
        paced: None,
        feed: None,
    };
    let cancel = CancelToken::new();
    let end = pump_inner(
        &mut progress,
        MovePolicy::Foreground,
        clock.as_ref(),
        &cancel,
        &Recorder::default(),
        |_pgid| true,
        &ps,
    );
    let LoopEnd::Move(MoveReason::AfterThirtySeconds) = end else {
        panic!("thirty seconds still moves without listing the group");
    };
    assert!(
        !probe.exists(),
        "a move for any other reason runs no listing"
    );
}

/// A stop that becomes due while the member listing is parked wins before
/// any transfer: the listing's answer cannot move a command its timeout or
/// cancellation already claimed. The fixture `ps` reports its start, then
/// holds until the test releases it; the stop lands while it is parked.
#[test]
fn cancel_or_timeout_during_member_listing_wins_before_transfer() {
    fn always_alive(_pgid: u32) -> bool {
        true
    }
    // `true` cancels the call while the listing waits; `false` lets its
    // timeout lapse while the listing waits.
    for cancelled in [true, false] {
        let dir = fakes::TempDir::new("fiber-shell-listing-stop");
        let ready = Ready::new(dir.path());
        let release_path = dir.path().join("release");
        fakes::fifo(&release_path);
        // Open read-write so releasing never waits for the fixture to open it.
        let mut release = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&release_path)
            .unwrap();
        let ps = fakes::script(
            dir.path(),
            "ps",
            &format!(
                "echo $$ > '{}'\nread -r _ < '{}'\nexit 0",
                ready.path().display(),
                release_path.display(),
            ),
        );
        let work = dir.path().to_path_buf();
        let clock = FakeClock::new();
        let bound = clock.origin() + PS_BOUND;
        let cancel = CancelToken::new();
        let (tx, rx) = mpsc::channel();
        // The blocking call runs on its own thread: a stuck drive fails
        // the test at the deadline instead of hanging it.
        thread::spawn({
            let clock = Arc::clone(&clock);
            let cancel = cancel.clone();
            // The timeout lapses mid-listing but before the listing's own
            // bound, so the listing still answers successfully.
            let timeout = match cancelled {
                true => Some(Duration::from_secs(3600)),
                false => Some(Duration::from_secs(1)),
            };
            move || {
                let sandbox = crate::shell::sandbox::Settings {
                    enabled: false,
                    allow_write: Vec::new(),
                    deny_read: Vec::new(),
                    fiber_home: std::path::PathBuf::new(),
                };
                let ran = super::execute_inner_with_session(
                    std::path::Path::new("/bin/sh"),
                    "true",
                    &work,
                    timeout,
                    clock.as_ref(),
                    &cancel,
                    &Recorder::default(),
                    MovePolicy::Foreground,
                    None,
                    None,
                    None,
                    &sandbox,
                    &work,
                    None,
                    None,
                    always_alive,
                    &ps,
                    super::super::sandbox::install,
                )
                .unwrap();
                let _sent = tx.send(ran);
            }
        });
        // The fixture `ps` started: the drive selected the shell-exit move
        // and is inside the listing.
        ready.wait(fakes::Deadline::after(JOB_DEADLINE));
        assert!(
            clock.await_parked(bound, fakes::Deadline::after(JOB_DEADLINE)),
            "the listing did not park at its bound (cancelled={cancelled})"
        );
        // The stop becomes due before the listing is released.
        if cancelled {
            cancel.cancel();
        } else {
            clock.advance_when_parked(
                Some(bound),
                None,
                Duration::from_millis(1500),
                &fakes::Deadline::after(JOB_DEADLINE),
            );
        }
        std::io::Write::write_all(&mut release, b"go\n").unwrap();
        let ran = Deadline::after(JOB_DEADLINE)
            .recv(&rx)
            .expect("the foreground call ended within the deadline");
        let super::Ran::Finished(finished, _) = ran else {
            panic!(
                "a stop during the listing still finishes in the foreground (cancelled={cancelled})"
            );
        };
        assert_eq!(
            finished.stop,
            Some(if cancelled {
                StopKind::Cancel
            } else {
                StopKind::Timeout
            }),
            "the stop wins over the listing (cancelled={cancelled})"
        );
    }
}

#[test]
fn nl_numbered_file_piped_through_print_only_sed_reads() {
    // #3597 acceptance: `nl -ba` over a file, piped through a
    // print-only `sed`, declares `reads`. `docs/tools.md`, "Shell",
    // "Effects" promises the paths each stage names, not their order,
    // so the two paths are asserted as a set (`docs/testing.md`,
    // "Event streams").
    let effects = super::super::classify::classify(
        "nl -ba crates/main/src/switch.rs | sed -n '1,5p'",
        std::path::Path::new("/work"),
        std::path::Path::new("/work"),
        &[],
    );
    assert_eq!(
        effects.declared.effects,
        vec![contract::shapes::Effect::Reads],
        "nl -ba crates/main/src/switch.rs | sed -n '1,5p'"
    );
    assert!(
        effects.declared.reversible,
        "nl -ba crates/main/src/switch.rs | sed -n '1,5p'"
    );
    let declared = effects.declared.paths.unwrap_or_default();
    let actual: std::collections::BTreeSet<&str> = declared.iter().map(String::as_str).collect();
    assert_eq!(
        actual,
        std::collections::BTreeSet::from(["/work/crates/main/src/switch.rs", "/work"]),
        "nl -ba crates/main/src/switch.rs | sed -n '1,5p'"
    );
}

#[test]
fn cat_with_discard_redirect_or_true_reads() {
    // #3597 acceptance: a read-only `cat` beside `true` declares
    // `reads` with only the earlier part's path.
    let effects = super::super::classify::classify(
        "cat a 2>/dev/null || true",
        std::path::Path::new("/work"),
        std::path::Path::new("/work"),
        &[],
    );
    assert_eq!(
        effects.declared.effects,
        vec![contract::shapes::Effect::Reads],
        "cat a 2>/dev/null || true"
    );
    assert!(effects.declared.reversible, "cat a 2>/dev/null || true");
    assert_eq!(
        effects.declared.paths,
        Some(vec!["/work/a".to_owned()]),
        "cat a 2>/dev/null || true"
    );
}

#[test]
fn sandbox_home_is_owned_and_removed_on_drop() {
    let (home, settings) = sandbox_settings_for_test();
    drop(settings);
    let root = home.root().to_path_buf();
    let fiber_home = home.fiber_home().to_path_buf();
    assert_eq!(fiber_home, root.join("fiber-home"));
    assert!(fiber_home.starts_with(&root));
    ::support::private_fs::create_private_dir(&fiber_home).expect("the test builds the home");
    std::fs::write(fiber_home.join("marker"), "x").expect("the test marks the home");
    drop(home);
    assert!(!root.exists(), "dropping the home removes the tree");
}

fn sandbox_settings_for_test() -> (sandbox_home::SandboxHome, crate::shell::sandbox::Settings) {
    let home = sandbox_home::SandboxHome::protected();
    let settings = crate::shell::sandbox::Settings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: home.fiber_home().to_path_buf(),
    };
    (home, settings)
}

#[test]
fn sandbox_enabled_runs_a_confined_echo() {
    let dir = fakes::TempDir::new("fiber-sandbox-cmd-echo");
    let work = dir.path().to_path_buf();
    let (_home, sandbox) = sandbox_settings_for_test();
    let ran = fakes::within(
        "a confined echo",
        Deadline::after(JOB_DEADLINE),
        move || {
            execute(
                std::path::Path::new("/bin/sh"),
                "echo hi",
                &work,
                Some(Duration::from_secs(60)),
                FakeClock::new().as_ref(),
                &CancelToken::new(),
                &Recorder::default(),
                MovePolicy::Stay,
                None,
                None,
                None,
                &sandbox,
                &work,
                None,
            )
            .unwrap()
        },
    );
    let super::Ran::Finished(finished, _) = ran else {
        panic!("a confined echo finishes");
    };
    assert_eq!(exit_code_of(finished.status), 0);
}

/// An enabled sandbox whose policy cannot apply fails the call instead of
/// running it unconfined: the deny sits inside the granted workspace, so
/// the check reports overlap and spawn never happens.
#[cfg(target_os = "linux")]
#[test]
fn sandbox_unavailable_fails_closed_without_running() {
    let dir = fakes::TempDir::new("fiber-sandbox-cmd-unavailable");
    let work = dir.path().to_path_buf();
    let home = sandbox_home::SandboxHome::protected();
    let fiber_home = home.fiber_home().to_path_buf();
    let sandbox = crate::shell::sandbox::Settings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: vec![work.join("secret")],
        fiber_home,
    };
    let marker = work.join("marker");
    let command = format!("touch {} && echo hi", marker.display());
    let result = execute(
        std::path::Path::new("/bin/sh"),
        &command,
        &work,
        Some(Duration::from_secs(60)),
        FakeClock::new().as_ref(),
        &CancelToken::new(),
        &Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        &work,
        None,
    );
    let Err(error) = result else {
        panic!("an unavailable sandbox fails the call");
    };
    let apply = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<super::SandboxApply>())
        .expect("an apply failure, not a spawn failure");
    assert!(
        apply.cause.contains("secret"),
        "the cause names the deny: {}",
        apply.cause
    );
    assert!(!marker.is_file(), "no command runs after an apply failure");
}

#[cfg(target_os = "linux")]
#[test]
fn sandbox_setup_failure_aborts_spawn_without_running() {
    let dir = fakes::TempDir::new("fiber-sandbox-cmd-fail");
    let work = dir.path().to_path_buf();
    let marker = work.join("marker");
    let home_root = fakes::TempDir::new("fiber-tools-shell-sandbox-protected");
    let fiber_home = home_root.path().join("fiber-home");
    assert!(fiber_home.starts_with(std::env::temp_dir()));
    assert!(fiber_home.starts_with(home_root.path()));
    let sandbox = crate::shell::sandbox::Settings {
        enabled: true,
        allow_write: vec![std::path::PathBuf::from("/nonexistent-fiber-sandbox-allow")],
        deny_read: Vec::new(),
        fiber_home,
    };
    let command = format!("touch {} && echo hi", marker.display());
    let result = execute(
        std::path::Path::new("/bin/sh"),
        &command,
        &work,
        Some(Duration::from_secs(60)),
        FakeClock::new().as_ref(),
        &CancelToken::new(),
        &Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        &work,
        None,
    );
    let Err(error) = result else {
        panic!("a setup failure aborts spawn");
    };
    let apply = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<super::SandboxApply>())
        .expect("an apply failure, not a spawn failure");
    assert!(
        apply.cause.contains("nonexistent-fiber-sandbox-allow"),
        "the cause names the unresolvable root: {}",
        apply.cause
    );
    assert!(!marker.is_file(), "no command runs after an apply failure");
}

#[cfg(target_os = "linux")]
#[test]
fn set_cloexec_sets_the_close_on_exec_flag() {
    use std::os::fd::AsFd as _;
    use std::os::unix::net::UnixStream;

    let (stream, _peer) = UnixStream::pair().expect("create a socket pair");
    let fd = stream.as_fd();
    rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::empty()).expect("clear descriptor flags");
    assert!(
        !rustix::io::fcntl_getfd(fd)
            .expect("read descriptor flags")
            .contains(rustix::io::FdFlags::CLOEXEC)
    );

    super::set_cloexec(&stream).expect("set close-on-exec");

    assert!(
        rustix::io::fcntl_getfd(fd)
            .expect("read descriptor flags")
            .contains(rustix::io::FdFlags::CLOEXEC)
    );
}

/// An install failure in the child aborts spawn through the sentinel: the
/// parent reads the raw errno the child wrote and maps it to the sandbox
/// cause, and the command never runs.
#[cfg(target_os = "linux")]
#[test]
fn sandbox_install_failure_aborts_spawn_without_running() {
    fn always_alive(_pgid: u32) -> bool {
        true
    }
    let dir = fakes::TempDir::new("fiber-sandbox-cmd-install-fail");
    let work = dir.path().to_path_buf();
    let ps = fakes::script(dir.path(), "ps", "exit 0");
    let marker = work.join("marker");
    let (_home, sandbox) = sandbox_settings_for_test();
    let command = format!("touch {} && echo hi", marker.display());
    let result = super::execute_inner_with_session(
        std::path::Path::new("/bin/sh"),
        &command,
        &work,
        Some(Duration::from_secs(60)),
        FakeClock::new().as_ref(),
        &CancelToken::new(),
        &Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        &work,
        None,
        None,
        always_alive,
        &ps,
        |_| Err(libc::EPERM),
    );
    let Err(error) = result else {
        panic!("an install failure aborts spawn");
    };
    let apply = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<super::SandboxApply>())
        .expect("an apply failure, not a spawn failure");
    assert!(
        apply.cause.contains("Operation not permitted"),
        "the cause names the errno: {}",
        apply.cause
    );
    assert!(!marker.is_file(), "no command runs after an apply failure");
}

/// Entry point for the confined socket probe: the sandbox test re-executes
/// this binary under confinement, where real `AF_INET` and Unix socket
/// calls must fail with the sandbox's `EPERM`.
#[test]
#[ignore = "started only by the confined socket probe"]
#[allow(clippy::print_stdout, reason = "the probe parent reads these lines")]
fn confined_socket_probe() {
    let tcp = std::net::TcpStream::connect("127.0.0.1:9").map(|_| ());
    println!("tcp={:?}", tcp.map_err(|error| error.kind()));
    let unix =
        std::os::unix::net::UnixStream::connect("/nonexistent-fiber-sandbox.sock").map(|_| ());
    println!("unix={:?}", unix.map_err(|error| error.kind()));
}

/// Real socket calls under confinement fail with the sandbox's `EPERM`,
/// not with a refused port or a shell syntax the shell never supports: the
/// re-executed helper attempts `connect` over TCP and over a Unix socket
/// through safe standard-library calls, with no `unsafe`.
#[cfg(target_os = "linux")]
#[test]
fn sandbox_denies_sockets_with_abi2_rules_on_this_host() {
    let dir = fakes::TempDir::new("fiber-sandbox-cmd-socket");
    let work = dir.path().to_path_buf();
    let (_home, sandbox) = sandbox_settings_for_test();
    let executable = std::env::current_exe().expect("the test executable");
    let quoted = executable.display().to_string().replace('\'', "'\\''");
    let command = format!(
        "'{quoted}' --ignored --exact shell::command::tests::confined_socket_probe --nocapture"
    );
    let ran = fakes::within(
        "a confined socket attempt",
        Deadline::after(JOB_DEADLINE),
        move || {
            execute(
                std::path::Path::new("/bin/sh"),
                &command,
                &work,
                Some(Duration::from_secs(60)),
                FakeClock::new().as_ref(),
                &CancelToken::new(),
                &Recorder::default(),
                MovePolicy::Stay,
                None,
                None,
                None,
                &sandbox,
                &work,
                None,
            )
            .unwrap()
        },
    );
    let super::Ran::Finished(finished, _) = ran else {
        panic!("a denied socket still finishes the call");
    };
    assert_eq!(
        exit_code_of(finished.status),
        0,
        "the probe itself finishes"
    );
    let super::Kept::Whole(bytes) = finished.output else {
        panic!("a small probe output stays whole");
    };
    let text = String::from_utf8(bytes).expect("the probe output is text");
    assert!(
        text.contains("tcp=Err(PermissionDenied)"),
        "the sandbox denies the TCP connect: {text}"
    );
    assert!(
        text.contains("unix=Err(PermissionDenied)"),
        "the sandbox denies the Unix connect: {text}"
    );
}

// The protected-path transaction across confined execution: the guard is
// taken before spawn, owned exactly once through adoption, and reported
// with the call's end.

use super::super::sandbox::protected::ProtectedPaths;

/// The real home: the sandbox refuses a Fiber home inside a writable
/// workspace or temp dir, so the home fixture lives here.
fn real_home() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
}

/// A confined sandbox with a fresh protection handle for `work`. The Fiber
/// home lives in its own directory under the real home: the sandbox
/// refuses a home inside a writable workspace or temp dir.
fn protected_pair(
    home: &std::path::Path,
    work: &std::path::Path,
    enabled: bool,
) -> (
    crate::shell::sandbox::Settings,
    std::sync::Arc<ProtectedPaths>,
) {
    let fiber_home = home.to_path_buf();
    let settings = crate::shell::sandbox::Settings {
        enabled,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: fiber_home.clone(),
    };
    let (handle, startup) = ProtectedPaths::open(
        &fiber_home,
        work,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("protection opens");
    assert!(startup.is_none(), "a fresh home recovers nothing");
    (settings, handle)
}

/// The baseline file of the one project under `home`.
#[cfg(target_os = "linux")]
fn baseline_of(home: &std::path::Path) -> std::path::PathBuf {
    let mut found = Vec::new();
    for project in std::fs::read_dir(home.join("projects")).expect("projects lists") {
        let project = project.expect("project entry reads");
        let candidate = project.path().join("protected-paths").join("baseline.json");
        if candidate.is_file() {
            found.push(candidate);
        }
    }
    assert_eq!(found.len(), 1, "one project holds one baseline");
    found.pop().expect("one baseline")
}

#[cfg(target_os = "linux")]
#[test]
fn an_unchanged_command_reports_a_transaction_only_with_enabled_protection() {
    for (enabled, installed, expected) in [
        (
            true,
            true,
            Some(contract::shapes::ProtectedPaths {
                restored: Vec::new(),
                failed: Vec::new(),
            }),
        ),
        (false, true, None),
        (true, false, None),
    ] {
        let dir = fakes::TempDir::new("fiber-command-empty-protection");
        let home = fakes::TempDir::under(&real_home(), "fiber-tools-shell-sandbox-protected");
        let work = dir.path().to_path_buf();
        let (sandbox, handle) = protected_pair(home.path(), &work, enabled);
        let ran = fakes::within(
            "the unchanged command finishes",
            Deadline::after(Duration::from_secs(10)),
            move || {
                execute(
                    std::path::Path::new("/bin/sh"),
                    "printf unchanged",
                    &work,
                    Some(Duration::from_secs(60)),
                    FakeClock::new().as_ref(),
                    &CancelToken::new(),
                    &Recorder::default(),
                    MovePolicy::Stay,
                    None,
                    None,
                    None,
                    &sandbox,
                    &work,
                    installed.then_some(handle.as_ref()),
                )
                .expect("the command starts")
            },
        );
        let super::Ran::Finished(finished, report) = ran else {
            panic!("a Stay call finishes in the foreground");
        };
        assert_eq!(exit_code_of(finished.status), 0);
        let super::Kept::Whole(bytes) = finished.output else {
            panic!("short output stays whole");
        };
        assert_eq!(bytes, b"unchanged");
        assert_eq!(report, expected, "enabled={enabled}, installed={installed}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_confined_call_restores_its_protected_paths_and_reports() {
    let dir = fakes::TempDir::new("fiber-protected-exec");
    let home_dir = fakes::TempDir::under(&real_home(), "fiber-tools-shell-sandbox-protected");
    let work = dir.path().to_path_buf();
    let fiber = work.join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("note.txt"), b"original").expect("note written");
    let (sandbox, handle) = protected_pair(home_dir.path(), &work, true);
    let clock = FakeClock::new();
    let cancel = CancelToken::new();
    let ran = execute(
        std::path::Path::new("/bin/sh"),
        "echo changed > .fiber/note.txt",
        &work,
        Some(Duration::from_secs(60)),
        clock.as_ref(),
        &cancel,
        &Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        &work,
        Some(&handle),
    )
    .expect("a confined spawn succeeds");
    let super::Ran::Finished(finished, report) = ran else {
        panic!("a Stay call finishes in the foreground");
    };
    assert_eq!(exit_code_of(finished.status), 0, "the call succeeds");
    let report = report.expect("a confined call reports its end");
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert!(
        report.failed.is_empty(),
        "nothing fails, got {:?}",
        report.failed
    );
    assert_eq!(
        std::fs::read(fiber.join("note.txt")).expect("note reads"),
        b"original",
        "the damage is restored"
    );
    assert_eq!(report.warning_lines().len(), 1);
}

#[test]
fn an_unconfined_call_takes_no_guard() {
    let dir = fakes::TempDir::new("fiber-protected-unconfined");
    let home_dir = fakes::TempDir::under(&real_home(), "fiber-tools-shell-sandbox-protected");
    let work = dir.path().to_path_buf();
    let (sandbox, handle) = protected_pair(home_dir.path(), &work, false);
    let clock = FakeClock::new();
    let cancel = CancelToken::new();
    let ran = execute(
        std::path::Path::new("/bin/sh"),
        "echo hi",
        &work,
        Some(Duration::from_secs(60)),
        clock.as_ref(),
        &cancel,
        &Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        &work,
        Some(&handle),
    )
    .expect("an unconfined spawn succeeds");
    let super::Ran::Finished(_, report) = ran else {
        panic!("a Stay call finishes in the foreground");
    };
    assert!(report.is_none(), "no transaction runs unconfined");
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_baseline_fails_the_confined_call_closed() {
    let dir = fakes::TempDir::new("fiber-protected-setup-fail");
    let home_dir = fakes::TempDir::under(&real_home(), "fiber-tools-shell-sandbox-protected");
    let work = dir.path().to_path_buf();
    let fiber = work.join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    let fiber_home = home_dir.path().join("fiber-home");
    let sandbox = crate::shell::sandbox::Settings {
        enabled: true,
        allow_write: Vec::new(),
        deny_read: Vec::new(),
        fiber_home: fiber_home.clone(),
    };
    let (handle, _) = ProtectedPaths::open(
        &fiber_home,
        &work,
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("protection opens");
    // A baseline is taken, abandoned, then corrupted: the next confined
    // call must fail before spawn.
    let begin = handle
        .begin(
            &work,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    drop(begin.guard);
    std::fs::write(baseline_of(&fiber_home), b"not json").expect("baseline corrupted");
    let marker = work.join("marker");
    let command = format!("touch {} && echo hi", marker.display());
    let clock = FakeClock::new();
    let cancel = CancelToken::new();
    let result = execute(
        std::path::Path::new("/bin/sh"),
        &command,
        &work,
        Some(Duration::from_secs(60)),
        clock.as_ref(),
        &cancel,
        &Recorder::default(),
        MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        &work,
        Some(&handle),
    );
    let Err(error) = result else {
        panic!("an unrecordable baseline stops the call");
    };
    error
        .get_ref()
        .and_then(|error| error.downcast_ref::<super::SandboxApply>())
        .expect("a setup failure, not a spawn failure");
    assert!(!marker.exists(), "no command runs unprotected");
}

/// The marks that say a call began on the project under `home` and has not
/// ended.
#[cfg(target_os = "linux")]
fn open_marks(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(home.join("projects"))
        .expect("projects lists")
        .map(|project| {
            project
                .expect("project entry reads")
                .path()
                .join("protected-paths/call-open")
        })
        .filter(|mark| mark.exists())
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn a_declined_confined_start_leaves_no_open_mark() {
    let dir = fakes::TempDir::new("fiber-protected-declined");
    let home = fakes::TempDir::under(&real_home(), "fiber-tools-shell-sandbox-protected");
    let work = dir.path().to_path_buf();
    let fiber_home = home.path().join("fiber-home");
    let (sandbox, handle) = protected_pair(&fiber_home, &work, true);
    let probed = fiber_home.clone();
    let hook = Hook::new(false, false, move || !open_marks(&probed).is_empty());

    let ran = execute(
        std::path::Path::new("/bin/sh"),
        "true",
        &work,
        Some(Duration::from_secs(60)),
        FakeClock::new().as_ref(),
        &CancelToken::new(),
        &hook,
        MovePolicy::Stay,
        None,
        None,
        None,
        &sandbox,
        &work,
        Some(&handle),
    );

    assert!(matches!(ran, Ok(super::Ran::Declined)));
    assert_eq!(
        hook.probes(),
        [true],
        "the call was open when asked to start"
    );
    assert!(
        open_marks(&fiber_home).is_empty(),
        "the decline released it"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn an_adopted_call_ends_its_guard_exactly_once() {
    let dir = fakes::TempDir::new("fiber-protected-adopted");
    let home_dir = fakes::TempDir::under(&real_home(), "fiber-tools-shell-sandbox-protected");
    let work = dir.path().to_path_buf();
    let fiber = work.join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("note.txt"), b"original").expect("note written");
    let release = dir.path().join("release");
    let (sandbox, handle) = protected_pair(home_dir.path(), &work, true);
    std::process::Command::new("mkfifo")
        .arg(&release)
        .status()
        .expect("the release FIFO is created");
    // The command damages a protected path, then blocks reading the FIFO
    // until the test releases it, so the move always wins the race with
    // the end. `timeout` bounds the hold, so a failure before the release
    // still ends the child (`docs/testing.md`, "Waits and timeouts").
    let held = format!(
        "echo changed > .fiber/note.txt\ntimeout 60 sh -c 'read line < '{}''\n",
        release.display()
    );
    let clock = FakeClock::new();
    let cancel = CancelToken::new();
    let moved = fakes::within(
        "a background command moves",
        Deadline::after(Duration::from_secs(10)),
        {
            let clock = Arc::clone(&clock);
            let cancel = cancel.clone();
            let work = work.clone();
            let held = held.clone();
            let sandbox = sandbox.clone();
            let handle = Arc::clone(&handle);
            move || {
                let ran = execute(
                    std::path::Path::new("/bin/sh"),
                    &held,
                    &work,
                    Some(Duration::from_secs(60)),
                    clock.as_ref(),
                    &cancel,
                    &Recorder::default(),
                    MovePolicy::Background,
                    None,
                    None,
                    None,
                    &sandbox,
                    &work,
                    Some(&handle),
                )
                .expect("a confined spawn succeeds");
                let super::Ran::Moved(moved) = ran else {
                    panic!("a background command moves");
                };
                moved
            }
        },
    );
    // Opened read-write, the FIFO never blocks on open; the write releases
    // the command's blocked read. Held until the end, the writer keeps the
    // release from being discarded before the child opens it.
    let mut releaser = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release)
        .expect("the release FIFO opens");
    {
        use std::io::Write as _;
        releaser.write_all(b"go\n").expect("release the command");
        releaser.flush().expect("release flushes");
    }
    // The job's common finish consumes the guard: the adopted end restores
    // and reports exactly once.
    let deltas = Arc::new(fakes::jobs::JobDeltas::default());
    let stream = super::super::output::PacedStream::job(
        contract::JobId("j_t".to_owned()),
        Arc::clone(&deltas) as Arc<dyn contract::emit::Emit>,
    );
    let (finished, report) = fakes::within(
        "the adopted command ends",
        Deadline::after(Duration::from_secs(10)),
        {
            let clock = Arc::clone(&clock);
            let cancel = cancel.clone();
            move || moved.drive_job(clock.as_ref(), &cancel, stream, None)
        },
    );
    assert_eq!(
        exit_code_of(finished.status),
        0,
        "the adopted call succeeds"
    );
    let report = report.expect("the adopted end reports");
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(fiber.join("note.txt")).expect("note reads"),
        b"original",
        "the adopted end restores"
    );
    // The guard is consumed: a new call takes a fresh baseline.
    let begin = handle
        .begin(
            &work,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("the lock is released");
    assert!(begin.guard.recovered.is_empty());
    let empty = begin.guard.finish();
    assert!(empty.is_empty(), "nothing further changed");
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_job_open_preserves_the_guard_on_resume() {
    let dir = fakes::TempDir::new("fiber-protected-resume");
    let home_dir = fakes::TempDir::under(&real_home(), "fiber-tools-shell-sandbox-protected");
    let work = dir.path().to_path_buf();
    let fiber = work.join(".fiber");
    std::fs::create_dir_all(&fiber).expect("fiber dir created");
    std::fs::write(fiber.join("note.txt"), b"original").expect("note written");
    let release = dir.path().join("release");
    let (sandbox, handle) = protected_pair(home_dir.path(), &work, true);
    std::process::Command::new("mkfifo")
        .arg(&release)
        .status()
        .expect("the release FIFO is created");
    // The command damages a protected path, then blocks reading the FIFO
    // until the test releases it. `timeout` bounds the hold, so a failure
    // before the release still ends the child (`docs/testing.md`, "Waits
    // and timeouts").
    let held = format!(
        "echo changed > .fiber/note.txt\ntimeout 60 sh -c 'read line < '{}''\n",
        release.display()
    );
    let clock: Arc<dyn Clock> = FakeClock::new();
    let cancel = CancelToken::new();
    let moved = fakes::within(
        "a background command moves",
        Deadline::after(Duration::from_secs(10)),
        {
            let clock = Arc::clone(&clock);
            let cancel = cancel.clone();
            let work = work.clone();
            let held = held.clone();
            let sandbox = sandbox.clone();
            let handle = Arc::clone(&handle);
            move || {
                let ran = execute(
                    std::path::Path::new("/bin/sh"),
                    &held,
                    &work,
                    Some(Duration::from_secs(60)),
                    clock.as_ref(),
                    &cancel,
                    &Recorder::default(),
                    MovePolicy::Background,
                    None,
                    None,
                    None,
                    &sandbox,
                    &work,
                    Some(&handle),
                )
                .expect("a confined spawn succeeds");
                let super::Ran::Moved(moved) = ran else {
                    panic!("a background command moves");
                };
                moved
            }
        },
    );
    // Opened read-write, the FIFO never blocks on open; the write releases
    // the command's blocked read and stays held until the end.
    let mut releaser = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release)
        .expect("the release FIFO opens");
    {
        use std::io::Write as _;
        releaser.write_all(b"go\n").expect("release the command");
        releaser.flush().expect("release flushes");
    }
    // The job cannot open: the resumed foreground path still ends the guard.
    let jobs: Arc<dyn contract::jobs::Jobs> = fakes::jobs::FakeJobs::failing();
    let output = super::super::background::take(
        *moved,
        jobs,
        Arc::clone(&clock),
        &held,
        Some(super::super::Limit {
            ms: 60_000,
            monitor: false,
            // The test command holds no `|`.
            has_pipe: false,
        }),
        false,
        &cancel,
        &Recorder::default(),
        None,
        None,
    );
    let text = fakes::text_of(&output);
    assert!(
        text.contains("Protected path .fiber changed while a confined call ran;"),
        "the receipt carries the notice: {text}"
    );
    let details = output.details.expect("the receipt carries details");
    assert!(
        details
            .get("protected_paths")
            .and_then(|paths| paths.get("restored"))
            == Some(&serde_json::json!([".fiber"])),
        "the receipt carries the report: {details}"
    );
    assert_eq!(
        std::fs::read(fiber.join("note.txt")).expect("note reads"),
        b"original",
        "the resumed end restores"
    );
}

/// An emitter that answers the start hook and records what it saw: each
/// `starting` call with the probe's answer at that moment, in order with
/// the deltas.
struct Hook {
    answer: bool,
    paced: bool,
    /// Read at each `starting`, before it answers.
    probe: Box<dyn Fn() -> bool + Send + Sync>,
    seen: std::sync::Mutex<Vec<bool>>,
    recorder: Recorder,
}

impl Hook {
    fn new(answer: bool, paced: bool, probe: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self {
            answer,
            paced,
            probe: Box::new(probe),
            seen: std::sync::Mutex::new(Vec::new()),
            recorder: Recorder::default(),
        }
    }

    /// The probe's answer at each `starting`, in call order.
    fn probes(&self) -> Vec<bool> {
        lock(&self.seen).clone()
    }
}

impl contract::emit::Emit for Hook {
    fn emit(&self, event: &contract::events::Event) {
        self.recorder.emit(event);
    }

    fn starting(&self) -> bool {
        let probed = (self.probe)();
        lock(&self.seen).push(probed);
        self.answer
    }

    fn paced(&self) -> bool {
        self.paced
    }
}

/// Runs `command` under `program` in `work` on its own thread with `hook`
/// as its emitter, on the process clock: a stuck drive fails the test at
/// the deadline instead of hanging it.
fn execute_hooked(
    program: std::path::PathBuf,
    command: &str,
    work: &std::path::Path,
    hook: &Arc<Hook>,
) -> mpsc::Receiver<io::Result<super::Ran>> {
    let command = command.to_owned();
    let work = work.to_path_buf();
    let hook = Arc::clone(hook);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let cancel = CancelToken::new();
        let sandbox = crate::shell::sandbox::Settings {
            enabled: false,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: std::path::PathBuf::new(),
        };
        let ran = execute(
            &program,
            &command,
            &work,
            Some(Duration::from_secs(3600)),
            &fakes::clock::SystemClock,
            &cancel,
            &*hook,
            MovePolicy::Stay,
            None,
            None,
            None,
            &sandbox,
            &work,
            None,
        );
        let _sent = tx.send(ran);
    });
    rx
}

/// Runs `command` as `execute_hooked` does, on the test-controlled `clock`:
/// time moves only when the test advances it (`docs/testing.md`, "Values
/// that change every run", "Waits and timeouts").
fn execute_hooked_on(
    program: std::path::PathBuf,
    command: &str,
    work: &std::path::Path,
    hook: &Arc<Hook>,
    clock: Arc<FakeClock>,
) -> mpsc::Receiver<io::Result<super::Ran>> {
    let command = command.to_owned();
    let work = work.to_path_buf();
    let hook = Arc::clone(hook);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let cancel = CancelToken::new();
        let sandbox = crate::shell::sandbox::Settings {
            enabled: false,
            allow_write: Vec::new(),
            deny_read: Vec::new(),
            fiber_home: std::path::PathBuf::new(),
        };
        let ran = execute(
            &program,
            &command,
            &work,
            Some(Duration::from_secs(3600)),
            clock.as_ref(),
            &cancel,
            &*hook,
            MovePolicy::Stay,
            None,
            None,
            None,
            &sandbox,
            &work,
            None,
        );
        let _sent = tx.send(ran);
    });
    rx
}

fn finished_of(ran: io::Result<super::Ran>) -> super::Finished {
    match ran {
        Ok(super::Ran::Finished(finished, _)) => finished,
        Ok(_) => panic!("a command that may not move finished or was declined"),
        Err(error) => panic!("the command started: {error}"),
    }
}

#[test]
fn the_start_hook_is_asked_once_before_the_process_exists() {
    let dir = fakes::TempDir::new("fiber-shell-starting");
    let work = dir.path().to_path_buf();
    let marker = work.join("ran");
    let probe = marker.clone();
    // The probe sees whether the command's own file exists yet.
    let hook = Arc::new(Hook::new(true, false, move || probe.exists()));
    let rx = execute_hooked("/bin/sh".into(), "touch ran", &work, &hook);
    let finished = finished_of(Deadline::after(WAIT).recv(&rx).expect("the command ended"));
    assert_eq!(exit_code_of(finished.status), 0);
    assert_eq!(
        hook.probes(),
        [false],
        "asked exactly once, before the command wrote its file"
    );
    assert!(marker.is_file(), "the command ran after the hook said yes");
}

#[test]
fn a_declined_start_runs_nothing_and_returns_the_declined_shape() {
    let dir = fakes::TempDir::new("fiber-shell-declined");
    let work = dir.path().to_path_buf();
    let marker = work.join("ran");
    let hook = Arc::new(Hook::new(false, false, || false));
    let rx = execute_hooked("/bin/sh".into(), "touch ran", &work, &hook);
    let ran = Deadline::after(WAIT).recv(&rx).expect("the call returned");
    assert!(
        matches!(ran, Ok(super::Ran::Declined)),
        "a declined start is neither a run nor an error"
    );
    assert_eq!(hook.probes().len(), 1, "asked once");
    assert!(!marker.exists(), "the declined command never ran");
    assert!(
        hook.recorder.events().is_empty(),
        "a declined start streams nothing"
    );
}

#[test]
fn the_start_hook_is_not_asked_for_a_workdir_that_is_not_a_directory() {
    use contract::tool::Tool as _;
    let dir = fakes::TempDir::new("fiber-shell-no-workdir");
    let hook = Arc::new(Hook::new(true, false, || false));
    let shell = crate::Shell::new(
        dir.path().to_path_buf(),
        Arc::new(fakes::clock::SystemClock),
    );
    let missing = dir.path().join("no-such-dir");
    let args = serde_json::json!({"command": "touch ran", "workdir": missing});
    let output = shell.run(
        args.as_object().expect("object"),
        &CancelToken::default(),
        &*hook,
    );
    assert!(output.error.is_some(), "the missing directory is refused");
    assert!(output.process.is_none(), "nothing ran");
    assert!(
        hook.probes().is_empty(),
        "a refused call never asks to start"
    );
}

#[test]
fn a_spawn_failure_after_starting_reports_the_error() {
    let dir = fakes::TempDir::new("fiber-shell-no-program");
    let work = dir.path().to_path_buf();
    let hook = Arc::new(Hook::new(true, false, || false));
    let rx = execute_hooked(work.join("no-such-shell-4177"), "true", &work, &hook);
    let ran = Deadline::after(WAIT).recv(&rx).expect("the call returned");
    let Err(error) = ran else {
        panic!("a program that does not exist does not start");
    };
    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert!(
        error.to_string().contains("os error 2"),
        "the message names the cause: {error}"
    );
    assert_eq!(hook.probes().len(), 1, "asked once, then the spawn failed");
    assert!(
        hook.recorder.events().is_empty(),
        "a spawn that failed streamed nothing"
    );
}

/// A foreground command whose emitter asks for pacing: a held change goes
/// out on the park deadline, though no later chunk arrives to carry it.
#[test]
fn a_paced_call_flushes_a_held_change_on_the_park_deadline() {
    let dir = fakes::TempDir::new("fiber-shell-paced");
    let work = dir.path().to_path_buf();
    let first = work.join("first");
    let second = work.join("second");
    fakes::fifo(&first);
    fakes::fifo(&second);
    let mut first_hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&first)
        .unwrap();
    let mut second_hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&second)
        .unwrap();
    let hook = Arc::new(Hook::new(true, true, || false));
    // Time moves only when the test advances it (`docs/testing.md`, "Values
    // that change every run"): the held change goes out on the park the test
    // drives, not on the process clock.
    let clock = FakeClock::new();
    let due = clock.origin() + Duration::from_millis(100);
    let rx = execute_hooked_on(
        "/bin/sh".into(),
        "printf a; read -r _ < first; printf b; read -r _ < second",
        &work,
        &hook,
        Arc::clone(&clock),
    );
    let wait = Deadline::after(WAIT);
    // The first change after idle goes out at once.
    assert!(hook.recorder.wait_for_text("a", wait), "a goes out at once");
    {
        use std::io::Write as _;
        writeln!(first_hold, "go").unwrap();
    }
    // `b` arrives within the 100 ms the first delta holds back, so it is
    // held; with the command quiet, only the park deadline can send it.
    assert!(
        clock.await_parked(due, Deadline::after(WAIT)),
        "the drive parks for the held delta"
    );
    assert_eq!(hook.recorder.text(), "a", "held inside the interval");
    clock.advance_when_parked(
        Some(due),
        None,
        Duration::from_millis(100),
        &Deadline::after(WAIT),
    );
    assert!(
        hook.recorder.wait_for_text("ab", wait),
        "the held b goes out on the park deadline: {:?}",
        hook.recorder.text()
    );
    {
        use std::io::Write as _;
        writeln!(second_hold, "go").unwrap();
    }
    let finished = finished_of(wait.recv(&rx).expect("the command ended"));
    assert_eq!(exit_code_of(finished.status), 0);
    assert_eq!(hook.recorder.text(), "ab");
}

/// An emitter that does not ask for pacing keeps the tool's own unpaced
/// deltas: one per chunk, each text-only and as soon as it is read.
#[test]
fn an_unpaced_call_emits_each_chunk_as_it_is_read() {
    let dir = fakes::TempDir::new("fiber-shell-unpaced");
    let work = dir.path().to_path_buf();
    let first = work.join("first");
    let second = work.join("second");
    fakes::fifo(&first);
    fakes::fifo(&second);
    let mut first_hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&first)
        .unwrap();
    let mut second_hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&second)
        .unwrap();
    let hook = Arc::new(Hook::new(true, false, || false));
    let rx = execute_hooked(
        "/bin/sh".into(),
        "printf a; read -r _ < first; printf b; read -r _ < second; printf c",
        &work,
        &hook,
    );
    let wait = Deadline::after(WAIT);
    assert!(hook.recorder.wait_for_text("a", wait));
    {
        use std::io::Write as _;
        writeln!(first_hold, "go").unwrap();
    }
    assert!(hook.recorder.wait_for_text("ab", wait));
    {
        use std::io::Write as _;
        writeln!(second_hold, "go").unwrap();
    }
    let finished = finished_of(wait.recv(&rx).expect("the command ended"));
    assert_eq!(exit_code_of(finished.status), 0);
    let texts: Vec<String> = hook
        .recorder
        .events()
        .into_iter()
        .map(|event| {
            let contract::events::Event::ToolCallDelta(progress) = event else {
                panic!("only deltas stream: {event:?}");
            };
            assert_eq!(progress.details, None, "a text-only delta");
            progress.text.expect("a delta carries text")
        })
        .collect();
    assert_eq!(texts, ["a", "b", "c"]);
}

/// A paced foreground call that moves to a job writes what its stream
/// holds before it moves and drops the stream: the job's own stream
/// carries the output from there.
#[test]
fn a_paced_call_that_moves_flushes_its_held_text_and_drops_its_stream() {
    fn always_alive(_pgid: u32) -> bool {
        true
    }
    let shared = Arc::new(Shared::default());
    let clock = FakeClock::new();
    let recorder = Recorder::default();
    let mut paced = super::super::output::PacedStream::call();
    // "a" goes out at once and starts the interval: "b" is then held.
    lock(&shared.inner).stream.push(b"a");
    paced.pass(&shared, clock.as_ref(), &recorder);
    assert_eq!(recorder.text(), "a");
    lock(&shared.inner).stream.push(b"b");
    let mut progress = Run {
        phase: Phase::Running,
        stop: None,
        sent_signal: false,
        seen_empty: false,
        stream_carry: Vec::new(),
        timeout_at: None,
        move_at: None,
        members: None,
        identity: None,
        pgid: 99,
        hosted: None,
        listing: None,
        shared,
        ask: None,
        job: None,
        paced: Some(paced),
        feed: None,
    };
    let cancel = CancelToken::new();
    let end = pump_inner(
        &mut progress,
        MovePolicy::Background,
        clock.as_ref(),
        &cancel,
        &recorder,
        always_alive,
        std::path::Path::new("ps"),
    );
    assert!(matches!(
        end,
        LoopEnd::Move(MoveReason::StartedInBackground)
    ));
    assert_eq!(
        recorder.text(),
        "ab",
        "the held text went out before the move"
    );
    assert!(progress.paced.is_none(), "the call's stream is dropped");
}
