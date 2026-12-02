//! A Fiber delegate's process group, listed from its spawn while it may
//! still hold a process (`docs/delegates.md`, "Lifetime"). The list itself
//! is `support::group`'s; this module is the delegate's extension over it:
//! every signal to a delegate's group goes only to a listed group that
//! still holds a process, under the list's lock, and the reap retires the
//! group or kills a surviving member in the same critical section. An id
//! of 1 or less is never listed, so `kill(-1)` never reaches every process
//! the user owns.

use std::process::{Child, ExitStatus};
#[cfg(test)]
use std::sync::Mutex;

use rustix::process::Signal;
use support::group::Listing;

/// Every signal sent, in order. Tests read it to prove what went out and
/// what did not, without racing the kernel.
#[cfg(test)]
static SENT: Mutex<Vec<(u32, Signal)>> = Mutex::new(Vec::new());

/// Sends `signal` to `pgid` through the shared guard, which refuses an id
/// of 1 or less before any syscall: a group already gone reads as done.
fn send(pgid: u32, signal: Signal) {
    #[cfg(test)]
    {
        super::run::record_group_timeline(pgid, format!("signal_attempt signal={signal:?}"));
        support::lock(&SENT).push((pgid, signal));
    }
    match support::group::signal(pgid, signal) {
        Ok(()) | Err(_) => {}
    }
}

/// Whether `pgid` is still listed. Test-only.
#[cfg(test)]
pub(crate) fn listed(pgid: u32) -> bool {
    support::group::live().contains(pgid)
}

/// Sends `signal` to `pgid`: only to a listed group that still holds a
/// process, under the list's lock. True when it was sent.
pub(crate) fn signal(pgid: u32, signal: Signal) -> bool {
    let live = support::group::live();
    if !live.contains(pgid) || !support::group::alive(pgid) {
        return false;
    }
    send(pgid, signal);
    true
}

/// Reaps the leader with `try_wait`, only under the list's lock: the reap
/// cannot race a signal to a retired group. Called on every wake, so a
/// leader still running is left as it is and gives `None`.
/// An empty group retires through its own token in the same critical
/// section; a group with a surviving member gets SIGKILL and stays listed
/// until it is empty. Without a listing there is nothing to retire or
/// kill, and the status is returned as for an unlisted group.
/// Returns the leader's status, when it was reaped here.
pub(crate) fn reap_locked(child: &mut Child, listing: &mut Option<Listing>) -> Option<ExitStatus> {
    let mut live = support::group::live();
    // Non-blocking: `None` while the leader still runs.
    let status = child.try_wait().ok().flatten();
    #[cfg(test)]
    let after_reap = status
        .is_some()
        .then(super::run::take_after_child_reap)
        .flatten();
    #[cfg(test)]
    {
        drop(live);
        if let Some(hook) = after_reap {
            hook();
        }
        let mut live = support::group::live();
        return reap_group(status, listing, &mut live, child);
    }
    #[cfg(not(test))]
    reap_group(status, listing, &mut live, child)
}

fn reap_group(
    status: Option<ExitStatus>,
    listing: &mut Option<Listing>,
    live: &mut support::group::Live,
    child: &Child,
) -> Option<ExitStatus> {
    let pgid = match listing.as_ref() {
        Some(listing) => listing.pgid(),
        None => return status,
    };
    #[cfg(test)]
    if let Some(status) = &status {
        super::run::record_group_timeline(
            pgid,
            format!("leader_exit_reaped pid={} status={status:?}", child.id()),
        );
    }
    let alive = support::group::alive(pgid);
    if !alive {
        #[cfg(test)]
        super::run::record_group_timeline(pgid, "group_empty_after_reap");
        if let Some(listing) = listing.take() {
            live.unlist(listing);
        }
        #[cfg(test)]
        {
            super::run::record_group_timeline(pgid, "group_retired after_reap");
            super::run::forget_group_timeline(pgid);
        }
    } else if status.is_some() {
        #[cfg(test)]
        super::run::record_group_timeline(pgid, "group_nonempty_after_leader_reap");
        send(pgid, Signal::KILL);
    }
    status
}

/// Retires the listing once its group is empty. True when it retired it: a
/// group that still holds a process, or no listing at all, stays as it is.
pub(crate) fn retire_if_empty(listing: &mut Option<Listing>) -> bool {
    let mut live = support::group::live();
    let pgid = match listing.as_ref() {
        Some(listing) => listing.pgid(),
        None => return false,
    };
    if support::group::alive(pgid) {
        return false;
    }
    if let Some(listing) = listing.take() {
        live.unlist(listing);
    }
    #[cfg(test)]
    {
        super::run::record_group_timeline(pgid, "group_retired");
        super::run::forget_group_timeline(pgid);
    }
    true
}

/// Every signal sent so far, in order. Test-only: the kernel cannot say
/// what was sent to a group that is already gone.
#[cfg(test)]
pub(crate) fn sent_signals() -> Vec<(u32, Signal)> {
    support::lock(&SENT).clone()
}

#[cfg(test)]
#[path = "group_tests.rs"]
mod tests;
