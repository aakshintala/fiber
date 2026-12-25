//! Starting a child process, one at a time. On macOS a pipe is made and marked
//! close-on-exec in two steps, so a process forked between them by another
//! thread inherits the pipe's end. When that end is the exec-status pipe
//! `Command::spawn` reads until it closes, the spawn does not return while the
//! other process lives. Holding one lock across every spawn closes the gap.
//! The lock covers `Command::spawn` alone: waiting on the child happens after
//! it is released. It applies on every platform, though Linux does not need it.

use std::io;
use std::process::{Child, Command};
use std::sync::Mutex;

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

#[cfg(test)]
#[path = "spawn_tests.rs"]
mod tests;
