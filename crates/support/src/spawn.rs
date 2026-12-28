//! Starting a child process, and making the descriptors a child must not
//! inherit, one at a time. On macOS a pipe, a socket pair or a terminal is made
//! and marked close-on-exec in two steps, so a process forked between them by
//! another thread inherits it. The reader of an inherited pipe end then sees no
//! end of file while that process lives, and when the end is the exec-status
//! pipe `Command::spawn` reads until it closes, the spawn does not return.
//! Holding one lock across every spawn and every such creation closes the gap.
//! The lock covers those calls alone: waiting on a child happens after it is
//! released. It applies on every platform, though Linux does not need it.

use std::io::{self, PipeReader, PipeWriter};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::sync::Mutex;

use rustix::io::{FdFlags, fcntl_setfd};
use rustix::pty::{OpenptFlags, openpt as open_primary};

static SPAWNING: Mutex<()> = Mutex::new(());

/// Starts `command`. Every child process Fiber starts goes through here.
///
/// # Errors
///
/// When the program cannot start.
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    let _one_at_a_time = crate::lock(&SPAWNING);
    command.spawn()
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
