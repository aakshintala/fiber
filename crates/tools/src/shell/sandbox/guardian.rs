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

use std::os::fd::RawFd;

/// The signals a stop or a terminal sends the group. The relay ignores them,
/// so it lives to report how the shell took them.
const IGNORED: [libc::c_int; 8] = [
    libc::SIGTERM,
    libc::SIGINT,
    libc::SIGHUP,
    libc::SIGQUIT,
    libc::SIGPIPE,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGALRM,
];

/// Splits the pre-exec child into relay, guardian and shell. Returns only in
/// the shell, which goes on to install the policy and exec, or with the errno
/// that must abort the spawn. `hold` is the shared take of the active lock.
///
/// Every step is a system call: nothing here allocates or takes a lock.
#[allow(
    unsafe_code,
    reason = "forks the guardian between fork and exec, with system calls only"
)]
pub(crate) fn stand_guard(hold: RawFd) -> Result<(), i32> {
    let mut ends: [RawFd; 2] = [-1; 2];
    // SAFETY: `ends` is a two-descriptor buffer the kernel fills.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(errno());
    }
    let [read, write] = ends;
    match fork()? {
        0 => {}
        _guardian => relay(read),
    }
    // SAFETY: `prctl` with integer arguments; it reads no memory.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) } != 0 {
        return Err(errno());
    }
    // The shell forks before `setsid`, so it stays in the caller's group.
    match fork()? {
        0 => Ok(()),
        shell => watch(shell, hold, write),
    }
}

/// A fork that runs no `atfork` handler, so it takes no lock.
#[allow(unsafe_code, reason = "the raw fork between fork and exec")]
fn fork() -> Result<libc::pid_t, i32> {
    // SAFETY: `clone` with only an exit signal and no new stack is `fork`;
    // each side goes on to make system calls only, until exec or `_exit`.
    let pid = unsafe { libc::syscall(libc::SYS_clone, libc::SIGCHLD, 0, 0, 0, 0) };
    libc::pid_t::try_from(pid)
        .ok()
        .filter(|pid| *pid >= 0)
        .ok_or_else(errno)
}

fn errno() -> i32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// Ends as the shell ends, reading its wait status from the guardian. A
/// guardian that dies first leaves nothing to report, so the relay ends as
/// killed.
#[allow(unsafe_code, reason = "system calls in the unexec'd child")]
fn relay(read: RawFd) -> ! {
    for signal in IGNORED {
        // SAFETY: setting a disposition to ignore installs no handler.
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
    close_all_but(read, read);
    let mut bytes = [0u8; 4];
    let got = loop {
        // SAFETY: `bytes` is a four-byte buffer. The write is one atomic pipe
        // write of the same size.
        let got = unsafe { libc::read(read, bytes.as_mut_ptr().cast(), bytes.len()) };
        // A handler this copy inherited, for a signal such as a terminal
        // resize, must not end the wait.
        if got >= 0 || errno() != libc::EINTR {
            break got;
        }
    };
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
    // SAFETY: a new session and dispositions that install no handler. The
    // guardian leaves the caller's group, so a group stop does not end it.
    unsafe {
        libc::setsid();
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
    close_all_but(hold, write);
    let mut status = 0;
    while reap(&mut status, 0) != shell {}
    let mut other = 0;
    let left = loop {
        match reap(&mut other, libc::WNOHANG) {
            0 => break true,
            pid if pid < 0 => break false,
            _ => {}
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
        loop {
            if reap(&mut other, 0) < 0 && errno() != libc::EINTR {
                break;
            }
        }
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
