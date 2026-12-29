//! Starting child processes, and making the descriptors a child must not
//! inherit, one at a time. On macOS a pipe, a socket pair or a terminal is made
//! and marked close-on-exec in two steps, so a process forked between them by
//! another thread inherits it. The reader of an inherited pipe end then sees no
//! end of file while that process lives, and when the end is the exec-status
//! pipe `Command::spawn` reads until it closes, the spawn does not return.
//! Holding one lock across every spawn and every such creation closes the gap.
//! The lock covers those calls alone: waiting on a child happens after it is
//! released. On Linux a child copies every descriptor its parent has open at
//! fork and shares any file lock held on it, so a lock is released with an
//! explicit unlock, and a descriptor no other child may copy is opened and
//! closed under the lock; see [`hold`] and [`spawn_last`].

use std::io::{self, PipeReader, PipeWriter};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard};

use rustix::io::{FdFlags, fcntl_setfd};
use rustix::pty::{OpenptFlags, openpt as open_primary};

static SPAWNING: Mutex<()> = Mutex::new(());

/// Starts `command`. Every child process Fiber starts goes through here.
///
/// # Errors
///
/// When the program cannot start.
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    let _one_at_a_time = hold();
    start(command)
}

/// Starts `command` under the spawn lock the caller already holds, then drops
/// `command` before releasing it. A descriptor opened under `held` and owned by
/// `command` is so closed in this process before another child can be forked.
///
/// # Errors
///
/// When the program cannot start.
pub fn spawn_last(held: MutexGuard<'static, ()>, mut command: Command) -> io::Result<Child> {
    let child = start(&mut command);
    drop(command);
    drop(held);
    child
}

fn start(command: &mut Command) -> io::Result<Child> {
    // Linux's posix_spawn fast path can return when exec releases the
    // vfork parent, before close-on-exec descriptors have left the child's
    // table. Use fork and Rust's exec-status pipe instead. Its EOF shows that
    // the child's descriptor of the pipe was closed, after the lower-numbered
    // ones. It does not show that their files have been released: the kernel
    // defers that, and can release the pipe first. A file lock is therefore
    // never left to a child's exec to release.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt as _;
        #[allow(
            unsafe_code,
            reason = "an empty child hook selects the exec-status pipe path"
        )]
        // SAFETY: the child hook does nothing and uses no process state.
        unsafe {
            command.pre_exec(|| Ok(()))
        };
    }
    command.spawn()
}

/// Holds the spawn lock: while the guard lives, this process forks no child
/// through this module and opens no pipe, socket pair or terminal through it.
/// A descriptor opened and closed under one guard is therefore copied by no
/// child. A child forked earlier may still share a file lock for a moment after
/// its spawn returned, so a probe cannot rely on this guard to see only real
/// holders: release a lock with an explicit unlock, which covers every copy.
pub fn hold() -> MutexGuard<'static, ()> {
    crate::lock(&SPAWNING)
}

/// Whether the spawn lock is held, by this thread or another: for a test that
/// checks a step runs under it.
pub fn is_held() -> bool {
    matches!(
        SPAWNING.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    )
}

/// Makes a pipe, close-on-exec. Every pipe Fiber opens goes through here.
///
/// # Errors
///
/// When the pipe cannot be made.
pub fn pipe() -> io::Result<(PipeReader, PipeWriter)> {
    let _one_at_a_time = crate::lock(&SPAWNING);
    io::pipe()
}

/// Makes a Unix socket pair, close-on-exec. Every socket pair Fiber opens goes
/// through here.
///
/// # Errors
///
/// When the pair cannot be made.
pub fn socket_pair() -> io::Result<(UnixStream, UnixStream)> {
    let _one_at_a_time = crate::lock(&SPAWNING);
    UnixStream::pair()
}

/// Opens a pseudo-terminal's primary side, close-on-exec and not this
/// process's controlling terminal. Every terminal Fiber opens goes through
/// here.
///
/// # Errors
///
/// When no terminal can be opened.
pub fn openpt() -> io::Result<OwnedFd> {
    let _one_at_a_time = crate::lock(&SPAWNING);
    let primary = open_primary(OpenptFlags::RDWR.union(OpenptFlags::NOCTTY))?;
    // `openpt` has no close-on-exec flag on macOS, so it is set after, on
    // every platform.
    fcntl_setfd(&primary, FdFlags::CLOEXEC)?;
    Ok(primary)
}

#[cfg(test)]
#[path = "spawn_tests.rs"]
mod tests;
