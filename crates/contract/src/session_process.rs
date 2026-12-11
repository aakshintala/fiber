//! Which kernel argument vectors host a session in their process
//! (`docs/permissions.md`, "Sessions on the sockets"). A session process is
//! a Fiber process running a command that hosts a session in that process:
//! the internal session command, `fiber ask`, the case runner's child, or
//! that session's standalone keeper binary. Which session it is, Fiber reads
//! from the process tree, never from the arguments, so this predicate takes
//! argv only and returns whether it matches, with no session id.

/// Whether `argv` is a session-hosting command: `fiber` with
/// `session`, `ask` or `extension-case` as its first argument, or the
/// `fiber-keeper` executable. Executables match by basename, and the `fiber`
/// subcommand matches exactly; a fake with the same words only adds
/// ancestors, never removes a refusal.
pub fn is_session_process(argv: &[Vec<u8>]) -> bool {
    is_keeper_process(argv) || is_session_command(argv)
}

/// Whether `argv` names the keeper process, distinct from other session
/// commands that do not own the session-control connection.
pub fn is_keeper_process(argv: &[Vec<u8>]) -> bool {
    let [exe, ..] = argv else {
        return false;
    };
    let basename = exe.rsplit(|byte| *byte == b'/').next().unwrap_or(exe);
    basename == b"fiber-keeper"
}

fn is_session_command(argv: &[Vec<u8>]) -> bool {
    let [exe, sub, ..] = argv else {
        return false;
    };
    let basename = exe.rsplit(|byte| *byte == b'/').next().unwrap_or(exe);
    basename == b"fiber" && (sub == b"session" || sub == b"ask" || sub == b"extension-case")
}

#[cfg(test)]
#[path = "session_process_tests.rs"]
mod tests;
