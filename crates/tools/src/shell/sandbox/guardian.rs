//! The guardian of a confined command's leftovers (`docs/sandbox.md`,
//! "Protected paths"). It holds the active lock from outside the command's
//! confinement, as a child subreaper above the shell: every process the
//! command leaves behind is reparented to it, whatever that process does with
//! its process group or descriptors, and the hold ends only when none is left.
//!
//! The process `Command` started stays behind as a relay: it keeps the pid and
//! the process group the caller signals, and ends as the shell ends.
//!
//! ```text
//! relay (the caller's child, group leader)
//! └─ guardian (own session, subreaper, holds active.lock)
//!    └─ shell (the relay's group, then confined)
//! ```

use std::cmp::Ordering;
use std::io;
use std::os::fd::RawFd;

/// Splits the pre-exec child into relay, guardian and shell. Returns only in
/// the shell, which goes on to install the policy and exec, or with the error
/// that must abort the spawn. `hold` is the shared take of the active lock.
///
/// Every step is a system call: nothing here allocates or takes a lock.
#[allow(
    unsafe_code,
    reason = "forks the guardian between fork and exec, with system calls only"
)]
pub(crate) fn stand_guard(hold: RawFd) -> io::Result<()> {
    let mut ends: [RawFd; 2] = [0; 2];
    // SAFETY: `ends` is a two-descriptor buffer the kernel fills.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let [read, write] = ends;
    match fork()? {
        0 => {}
        _guardian => relay(read),
    }
    // SAFETY: `prctl` with integer arguments; it reads no memory.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // An ignored SIGCHLD would reap the shell before the guardian reads how it
    // ended.
    // SAFETY: a disposition that installs no handler.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
    // The shell forks before `setsid`, so it stays in the caller's group.
    match fork()? {
        0 => Ok(()),
        shell => watch(shell, hold, write),
    }
}

/// A fork that runs no `atfork` handler, so it takes no lock.
#[allow(unsafe_code, reason = "the raw fork between fork and exec")]
fn fork() -> io::Result<libc::pid_t> {
    // SAFETY: `clone` with only an exit signal and no new stack is `fork`;
    // each side goes on to make system calls only, until exec or `_exit`.
    let pid = unsafe { libc::syscall(libc::SYS_clone, libc::SIGCHLD, 0, 0, 0, 0) };
    libc::pid_t::try_from(pid)
        .ok()
        .filter(|pid| *pid >= 0)
        .ok_or_else(io::Error::last_os_error)
}

/// Blocks every signal that can be blocked, so a stop, a terminal or a handler
/// this copy inherited neither ends the process nor interrupts its waits.
#[allow(unsafe_code, reason = "sets the mask in the unexec'd child")]
fn block_signals() {
    // SAFETY: the set is built here before it is read, and no handler is
    // installed.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&raw mut set);
        libc::sigprocmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut());
    }
}

/// Ends as the shell ends, reading its wait status from the guardian. A
/// guardian that dies first leaves nothing to report, so the relay ends as
/// killed.
#[allow(unsafe_code, reason = "system calls in the unexec'd child")]
fn relay(read: RawFd) -> ! {
    // The relay lives to report how the shell took a signal to the group.
    block_signals();
    close_all_but(read, read);
    let mut bytes = [0u8; 4];
    // SAFETY: `bytes` is a four-byte buffer. The write is one atomic pipe
    // write of the same size.
    let got = unsafe { libc::read(read, bytes.as_mut_ptr().cast(), bytes.len()) };
    let status = if got == 4 {
        libc::c_int::from_ne_bytes(bytes)
    } else {
        libc::SIGKILL
    };
    if libc::WIFSIGNALED(status) {
        let signal = libc::WTERMSIG(status);
        let none: libc::c_ulong = 0;
        // SAFETY: each call takes integers or a set built here. Not dumpable:
        // this image is a copy of the parent's, so it must leave no core.
        unsafe {
            libc::prctl(libc::PR_SET_DUMPABLE, none);
            libc::signal(signal, libc::SIG_DFL);
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            libc::sigaddset(&raw mut set, signal);
            libc::sigprocmask(libc::SIG_UNBLOCK, &raw const set, std::ptr::null_mut());
        }
        // Not `raise`: the raw fork leaves libc's cached thread id stale.
        // A real-time signal has no named value and ends as `128 + signal`.
        if let Some(named) = rustix::process::Signal::from_named_raw(signal) {
            // A failure leaves the exit below; nothing here may report it.
            let _sent = support::group::signal_process(std::process::id(), named);
        }
        // SAFETY: `_exit` runs no handler.
        unsafe { libc::_exit(128 + signal) }
    }
    // SAFETY: `_exit` runs no handler.
    unsafe { libc::_exit(libc::WEXITSTATUS(status)) }
}

/// Reaps until no descendant is left, reporting the shell's status on the way.
/// With no leftover the hold ends before the report, so the call that reads
/// it finds the lock free.
#[allow(unsafe_code, reason = "system calls in the unexec'd child")]
fn watch(shell: libc::pid_t, hold: RawFd, write: RawFd) -> ! {
    block_signals();
    // SAFETY: a new session, with no arguments. The guardian leaves the
    // caller's group, so a group stop does not end it.
    unsafe { libc::setsid() };
    close_all_but(hold, write);
    // Every signal is blocked, so no wait is interrupted: an error is final,
    // and the shell then reads as killed.
    let status = std::iter::from_fn(|| {
        let mut status = 0;
        let pid = reap(&mut status, 0);
        pid.is_positive().then_some((pid, status))
    })
    .find(|(pid, _)| *pid == shell)
    .map_or(libc::SIGKILL, |(_, status)| status);
    let mut other = 0;
    let left = loop {
        match reap(&mut other, libc::WNOHANG).cmp(&0) {
            Ordering::Greater => {}
            Ordering::Equal => break true,
            Ordering::Less => break false,
        }
    };
    let bytes = status.to_ne_bytes();
    // SAFETY: closing descriptors this process owns, and writing four bytes
    // from a four-byte buffer.
    unsafe {
        if !left {
            libc::close(hold);
        }
        libc::write(write, bytes.as_ptr().cast(), bytes.len());
        libc::close(write);
    }
    if left {
        while reap(&mut other, 0).is_positive() {}
    }
    // SAFETY: `_exit` runs no handler.
    unsafe { libc::_exit(0) }
}

#[allow(unsafe_code, reason = "waits in the unexec'd child")]
fn reap(status: &mut libc::c_int, flags: libc::c_int) -> libc::pid_t {
    // SAFETY: `status` is a live integer the kernel writes.
    unsafe { libc::waitpid(-1, status, flags) }
}

/// Closes every descriptor but the two kept, so the relay and the guardian
/// hold none of the command's pipes, terminal or the parent's files open.
#[allow(unsafe_code, reason = "close_range in the unexec'd child")]
fn close_all_but(first: RawFd, second: RawFd) {
    let low = first.min(second).unsigned_abs();
    let high = first.max(second).unsigned_abs();
    let ranges = [
        (0, low.checked_sub(1)),
        (low + 1, high.checked_sub(1)),
        (high + 1, Some(libc::c_uint::MAX)),
    ];
    for (from, to) in ranges {
        if let Some(to) = to.filter(|to| *to >= from) {
            // SAFETY: integer arguments; the kernel ignores unopened numbers.
            unsafe { libc::syscall(libc::SYS_close_range, from, to, 0) };
        }
    }
}
