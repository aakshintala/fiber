//! Stopping every MCP server still starting (`docs/mcp.md`, "Starting
//! servers"). Live servers are listed in `support::group`'s process-wide
//! list instead, signalled as groups;
//! [`stop_every_start`] is what stays here.

use std::sync::LazyLock;

use support::cancel::Token;

/// Stops every server still starting, and every start after it: the flag is
/// sticky for the life of the process. It sets the flag and wakes the parked
/// handshakes; the stop and reap run on each start's own thread. Idempotent.
pub fn stop_every_start() {
    STOPPING.cancel();
}

/// The handshake's cancel, fired by [`stop_every_start`]: sticky for the
/// life of the process, so a start after the stop sees it cancelled.
pub(crate) static STOPPING: LazyLock<Token> = LazyLock::new(Token::new);

/// Runs while a signaller holds the child that keeps its group unreaped,
/// just before the SIGTERM: the test pauses there to force a reap against
/// it. No outside seam can pause a signaller holding that child, so the
/// pause point stays as this race's only way to hold the SIGTERM back.
#[cfg(test)]
pub(crate) fn before_signal() {
    crate::server::tests::before_signal();
}

#[cfg(not(test))]
pub(crate) fn before_signal() {}

/// Runs as a reap is about to take `which` lock (`child` or `live`): the
/// test waits there to know the reap contends. A reap parked on either
/// lock is invisible from outside, so the pause point stays as this race's
/// only way to see the reap wait.
#[cfg(test)]
pub(crate) fn before_lock(which: &'static str) {
    crate::server::tests::before_lock(which);
}

#[cfg(not(test))]
pub(crate) fn before_lock(_which: &'static str) {}

/// Runs as a stdio server's process is about to be started, on the thread
/// that starts it: the test holds the start there. A spawn the system has
/// not returned from cannot be forced from outside, so the pause point stays
/// as this stall's only way to happen on demand.
#[cfg(test)]
pub(crate) fn before_spawn() {
    crate::server::tests::before_spawn();
}

#[cfg(not(test))]
pub(crate) fn before_spawn() {}

/// Runs once a stdio server's process is running, before the thread that
/// started it hands it to the start: the test holds the hand-over there.
/// Nothing outside can widen that window, so the pause point stays as the
/// only way to stop a start inside it on demand.
#[cfg(test)]
pub(crate) fn after_spawn() {
    crate::server::tests::after_spawn();
}

#[cfg(not(test))]
pub(crate) fn after_spawn() {}

/// Runs once the spawn thread has handed its process to the waiting start:
/// the test waits here to know the hand-over is done, which nothing outside
/// can see.
#[cfg(test)]
pub(crate) fn after_hand_over() {
    crate::server::tests::after_hand_over();
}

#[cfg(not(test))]
pub(crate) fn after_hand_over() {}

/// Runs as the waiting start is about to look for its process: the test
/// holds it there, so a process can arrive after the grace while the start
/// has not looked. Nothing outside can deschedule that thread on demand.
#[cfg(test)]
pub(crate) fn before_claim() {
    crate::server::tests::before_claim();
}

#[cfg(not(test))]
pub(crate) fn before_claim() {}

/// Runs after a process that started too late has been killed and reaped,
/// with its pid: nothing outside can tell when that is done, so the test
/// hears it here.
#[cfg(test)]
pub(crate) fn after_late_reap(pid: u32) {
    crate::server::tests::after_late_reap(pid);
}

#[cfg(not(test))]
pub(crate) fn after_late_reap(_pid: u32) {}

pub(crate) use support::lock;
