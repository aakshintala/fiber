//! Starting a child process, one at a time. On macOS a pipe is made and marked
//! close-on-exec in two steps, so a process forked between them by another
//! thread inherits the pipe's end. When that end is the exec-status pipe
//! `Command::spawn` reads until it closes, the spawn does not return while the
//! other process lives. Holding one lock across every spawn closes the gap.
//! The lock covers `Command::spawn` alone: waiting on the child happens after
//! it is released. It applies on every platform, though Linux does not need it
//! for the pipe. On Linux a child copies every descriptor its parent has open
//! at its fork and keeps the copy until it execs, so a probe of a file lock
//! another thread holds must not run while a spawn is between fork and exec:
//! see [`hold`].

use std::io;
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard};

static SPAWNING: Mutex<()> = Mutex::new(());

/// Starts `command`. Every child process Fiber starts goes through here.
///
/// # Errors
///
/// When the program cannot start.
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    let _one_at_a_time = hold();
    // Linux's posix_spawn fast path can return when exec releases the
    // vfork parent, before close-on-exec descriptors have all closed. Use
    // fork and Rust's exec-status pipe instead: its EOF certifies that the
    // child has closed the descriptors before we release the spawn lock.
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

/// Holds the spawn lock: while the guard lives, no child this process starts
/// is between fork and exec. A child forked earlier has already exec'd, since
/// `spawn` returns only after the exec, so every close-on-exec descriptor it
/// copied is closed. Hold it across a probe of a file lock that a child could
/// have inherited, so the probe sees only real holders.
pub fn hold() -> MutexGuard<'static, ()> {
    crate::lock(&SPAWNING)
}

#[cfg(test)]
#[path = "spawn_tests.rs"]
mod tests;
