//! Every spawn forks while it holds the spawn lock. The child reports its pid
//! between fork and exec and waits there, so the parent looks at the lock
//! while the spawn is still running. Nothing can stop a descriptor's creation
//! midway, so each creating function is called while the test holds the lock,
//! and must not return until it is released.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "test code"
)]

use std::io::{Read, Write};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command};
use std::sync::TryLockError;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};

use crate::deadline::Deadline;
use crate::test_support::Watchdog;

use super::SPAWNING;

/// How long a test waits on a child before it fails.
const DEADLINE: Duration = Duration::from_secs(10);

/// How long the child waits at the fork for the parent's release, in seconds:
/// a parent that died lets the child go on and exit.
const HELD_SECONDS: i64 = 10;

/// Runs `start` on a thread with a command whose child stops between fork and
/// exec, and reads whether the spawn lock is held while it is stopped. Returns
/// the reaped child's `start` value and that reading.
#[allow(
    unsafe_code,
    reason = "a pre_exec is the only way to stop the child between fork and exec"
)]
fn forks_under_the_lock<T: Send + 'static>(
    start: impl FnOnce(&mut Command) -> (Child, T) + Send + 'static,
) -> (T, bool) {
    let (mut pid_read, pid_write) = std::io::pipe().expect("the pid pipe");
    let (go_read, mut go_write) = std::io::pipe().expect("the release pipe");
    let mut command = Command::new("true");
    command.process_group(0);
    // SAFETY: the closure runs in the child between fork and exec, where only
    // async-signal-safe calls are sound. It calls only getpid, write and poll,
    // on descriptors it owns; it takes no lock and allocates nothing, and an
    // `io::Error` from a raw errno does not allocate either.
    unsafe {
        command.pre_exec(move || {
            let pid = rustix::process::getpid().as_raw_nonzero().get();
            rustix::io::write(&pid_write, &pid.to_ne_bytes())
                .map_err(|errno| std::io::Error::from_raw_os_error(errno.raw_os_error()))?;
            let mut released = [PollFd::new(&go_read, PollFlags::IN)];
            let timeout = Timespec {
                tv_sec: HELD_SECONDS,
                tv_nsec: 0,
            };
            poll(&mut released, Some(&timeout))
                .map_err(|errno| std::io::Error::from_raw_os_error(errno.raw_os_error()))?;
            Ok(())
        });
    }
    let (done, spawned) = mpsc::channel();
    thread::spawn(move || {
        let _sent = done.send(start(&mut command));
    });

    let (reported, pid) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = [0; 4];
        let _sent = reported.send(pid_read.read_exact(&mut bytes).map(|()| bytes));
    });
    let pid = Deadline::after(DEADLINE)
        .recv(&pid)
        .expect("the child reported before the deadline")
        .expect("the child wrote its pid");
    let pid = u32::try_from(i32::from_ne_bytes(pid)).expect("a pid is positive");
    // The child is its own group leader by the time `pre_exec` runs.
    let watchdog = Watchdog::group(pid);
    let held = matches!(SPAWNING.try_lock(), Err(TryLockError::WouldBlock));
    go_write.write_all(b"\n").expect("the child is released");

    let (mut child, value) = Deadline::after(DEADLINE)
        .recv(&spawned)
        .expect("the spawn returned before the deadline");
    let (waited, status) = mpsc::channel();
    thread::spawn(move || {
        let _sent = waited.send(child.wait());
    });
    let status = Deadline::after(DEADLINE)
        .recv(&status)
        .expect("the child exited before the deadline")
        .expect("the wait succeeded");
    assert!(status.success(), "the child exited with {status}");
    watchdog.stand_down(Deadline::after(DEADLINE));
    (value, held)
}

#[test]
fn a_spawn_forks_while_holding_the_spawn_lock() {
    let ((), held) =
        forks_under_the_lock(|command| (super::spawn(command).expect("the program starts"), ()));
    assert!(held, "the spawn lock was free while the spawn forked");
}

#[test]
fn a_grouped_spawn_forks_while_holding_the_spawn_lock() {
    let (listing, held) =
        forks_under_the_lock(|command| crate::group::spawn(command).expect("the program starts"));
    crate::group::live().unlist(listing);
    assert!(held, "the spawn lock was free while the spawn forked");
}

/// Calls `make` on a thread while this one holds the spawn lock, and reads
/// that it returns only after the lock is released.
fn waits_for_the_lock<T: 'static>(make: fn() -> std::io::Result<T>) {
    let held = crate::lock(&SPAWNING);
    let (calling, called) = mpsc::channel();
    let (done, made) = mpsc::channel();
    thread::spawn(move || {
        let _sent = calling.send(());
        let _sent = done.send(make().map(drop));
    });
    Deadline::after(DEADLINE)
        .recv(&called)
        .expect("the thread started before the deadline");
    // A creation that takes no lock returns within microseconds.
    let early = Deadline::after(Duration::from_millis(200)).recv(&made);
    drop(held);
    assert!(
        matches!(early, Err(RecvTimeoutError::Timeout)),
        "it returned while the spawn lock was held"
    );
    Deadline::after(DEADLINE)
        .recv(&made)
        .expect("it returned once the lock was free")
        .expect("the descriptors were made");
}

#[test]
fn a_pipe_is_made_under_the_spawn_lock() {
    waits_for_the_lock(super::pipe);
}

#[test]
fn a_socket_pair_is_made_under_the_spawn_lock() {
    waits_for_the_lock(super::socket_pair);
}

#[test]
fn a_terminal_is_opened_under_the_spawn_lock() {
    waits_for_the_lock(super::openpt);
}

/// What a command owns, such as a hold for its child alone, is closed before
/// another spawn can fork a copy of it.
#[test]
#[allow(
    unsafe_code,
    reason = "a pre_exec closure is how a command owns a descriptor"
)]
fn a_last_spawn_drops_its_command_before_releasing_the_lock() {
    struct Owned(mpsc::Sender<bool>);
    impl Drop for Owned {
        fn drop(&mut self) {
            let held = matches!(SPAWNING.try_lock(), Err(TryLockError::WouldBlock));
            let _sent = self.0.send(held);
        }
    }

    let (dropped, was_held) = mpsc::channel();
    let owned = Owned(dropped);
    let mut command = Command::new("true");
    // SAFETY: the closure does nothing in the child; it only owns `owned`.
    unsafe {
        command.pre_exec(move || {
            let _keep = &owned;
            Ok(())
        });
    }
    let mut child = super::spawn_last(super::hold(), command).expect("the program starts");

    assert_eq!(was_held.try_recv(), Ok(true));
    assert!(child.wait().expect("the child is waited on").success());
}

#[test]
fn is_held_is_true_only_while_the_spawn_lock_is_held() {
    assert!(!super::is_held());
    let held = super::hold();
    assert!(super::is_held());
    drop(held);
    assert!(!super::is_held());
}
