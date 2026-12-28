//! A stdio server's process: started within its startup deadline, and killed
//! and reaped (`docs/mcp.md`, "Starting servers").

use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use contract::clock::{Clock, Wake};
use contract::tool::Cancel;
use rustix::process::Signal;
use support::group::Listing;

use crate::registry::{
    STOPPING, after_late_reap, after_spawn, before_lock, before_spawn, lock,
};
use crate::server::{StartError, shutting_down};
use crate::wait::{CancelBridge, Shared, park};

/// Who owns the child the spawn thread makes. One lock decides it, so the
/// child is reaped exactly once.
enum Slot {
    /// The spawn has not returned.
    Pending,
    /// The spawn returned, and the start has not taken the child yet.
    Ready(Result<(Child, Listing), support::group::Error>),
    /// The start ended first: the spawn thread reaps whatever it gets.
    GivenUp,
}

/// Starts `command` and lists its group, waiting no longer than `deadline`
/// on `clock`. The spawn runs on its own thread, so a spawn the system does
/// not return from, or one waiting behind it, ends the start all the same: a
/// child that appears after that is killed and reaped. `shared` must be
/// subscribed to `clock`.
///
/// # Errors
///
/// [`StartError::Deadline`] when `deadline` passes first, the shutdown
/// error when every start is stopped first, and [`StartError::StartFailed`]
/// when the program cannot start.
pub(crate) fn spawn_by(
    mut command: Command,
    shared: &Arc<Shared>,
    clock: &Arc<dyn Clock>,
    deadline: Instant,
) -> Result<(Child, Listing), StartError> {
    let slot = Arc::new(Mutex::new(Slot::Pending));
    let theirs = Arc::clone(&slot);
    let waking = Arc::clone(shared);
    thread::Builder::new()
        .name("mcp-spawn".to_owned())
        .spawn(move || {
            before_spawn();
            let spawned = support::group::spawn(&mut command);
            after_spawn();
            let mut slot = lock(&theirs);
            if matches!(*slot, Slot::GivenUp) {
                drop(slot);
                if let Ok((child, listing)) = spawned {
                    let pid = child.id();
                    kill_and_reap(child, listing, false);
                    after_late_reap(pid);
                }
            } else {
                *slot = Slot::Ready(spawned);
                drop(slot);
                waking.wake();
            }
        })
        .map_err(|error| not_started(&error))?;
    let bridge = CancelBridge::arm(shared);
    STOPPING.subscribe(Arc::downgrade(&(Arc::clone(&bridge) as Arc<dyn Wake>)));
    let ended = loop {
        let seq = lock(&shared.inner).seq;
        {
            let mut state = lock(&slot);
            match std::mem::replace(&mut *state, Slot::GivenUp) {
                Slot::Ready(spawned) => break spawned.map_err(|error| not_started(&error)),
                Slot::Pending if STOPPING.is_cancelled() => break Err(shutting_down()),
                Slot::Pending if clock.now() >= deadline => break Err(StartError::Deadline),
                other @ (Slot::Pending | Slot::GivenUp) => *state = other,
            }
        }
        park(clock.as_ref(), shared, &*STOPPING, deadline, seq);
    };
    drop(bridge);
    ended
}

fn not_started(error: &dyn std::fmt::Display) -> StartError {
    StartError::StartFailed(format!("The server could not be started: {error}."))
}

/// Kills the child's group unless `exited` says the wait already reaped the
/// leader, then unlists and reaps it.
pub(crate) fn kill_and_reap(mut child: Child, listing: Listing, exited: bool) {
    // The wait loop may have reaped the leader already while group members
    // still lived: the pid is then free for reuse, so a group signal could
    // reach another run's group and the reap sends none. A leader taken but
    // unreaped still reserves its pid — this is the only handle that can
    // reap it — so the reported `kill` below reaches this server's group.
    if !exited {
        before_lock("kill");
        match support::group::signal(child.id(), Signal::KILL) {
            Ok(()) | Err(_) => {}
        }
    }
    before_lock("live");
    // Unlisted under the shared list's lock, before the wait frees the pid:
    // a group the shutdown kill signals always has an unreaped leader.
    support::group::live().unlist(listing);
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
}
