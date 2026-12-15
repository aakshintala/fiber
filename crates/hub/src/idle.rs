//! Idle exit and signal shutdown: the accept loop, the wait while no
//! client is connected, and stopping on the first SIGTERM, SIGINT or SIGHUP.
//!
//! The lock holder alone enters this loop. An on-demand contender exits
//! successfully in `serve` before it can touch the owner's listener or idle
//! timer.
//!
//! The hub counts open client connections. When the count reaches 0, at
//! start or on a departure, it records the instant; while the count stays 0
//! it waits on the injected clock until that instant plus `idle_exit`, and
//! while a client is open it waits with no deadline. At expiry with 0
//! clients it writes `resources` at the debug level, then `hub_stopped`,
//! removes `run/hub` while still holding the lock when the path is still
//! its own socket (see `Held::stop`), and returns 0. On the
//! first SIGTERM, SIGINT or SIGHUP it shuts down every client connection and
//! exits, unless a `stop` with `sessions` is answering: then it aborts the
//! sessions stop first and waits only for the answer's flush, bounded by
//! `SESSIONS_ABORT_FLUSH`.
//! relay stream, writes `resources` at the debug level, then
//! `hub_stopped`, removes `run/hub` on the same condition, and returns 128
//! plus the signal. Each websocket gets a close message saying the hub is
//! stopping before its stream shuts down.
//! Sessions are untouched either way. A hub that cannot start accepting
//! writes an `error` line and returns 1: it never served, so it did not
//! exit for idleness.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread;
use std::time::Duration;

use crate::connection::{Accept, Hub, Idle, serve_counted};
use crate::listen::Held;
use contract::clock::Wake;
use log::diag::Severity;

/// How long the Signal arm waits for a sessions stop's answer flush
/// after aborting it: `STOP_CLOSE_WAIT` plus 500 ms (1.5 s) for the
/// websocket drain barrier, itself bounded by `STOP_CLOSE_WAIT`, plus
/// the serving thread's wake and write. The only wait the signal path
/// adds beyond the base's.
const SESSIONS_ABORT_FLUSH: Duration = Duration::from_millis(1500);

/// How the hub stopped.
pub(crate) enum Exit {
    /// No client connected for the whole `idle_exit`.
    Idle,
    /// A signal arrived: its number.
    Signal(i32),
    /// The hub could not accept connections at all.
    Failed,
}

impl Exit {
    /// The process exit code: 0 for idleness, 128 plus the signal, 1 for
    /// a hub that could not accept.
    pub(crate) fn code(self) -> i32 {
        match self {
            Self::Idle => 0,
            Self::Signal(signal) => 128 + signal,
            Self::Failed => 1,
        }
    }
}

/// Serves `held` until idleness or a signal. `got` carries the signal's
/// number once one arrives, then [`Hub::waker`] wakes the wait; tests do the
/// same to simulate one.
pub(crate) fn run(hub: &Arc<Hub>, held: &Held, idle_exit: Duration, got: &AtomicI32) -> Exit {
    let accept = match held.listener.try_clone() {
        Ok(accept) => accept,
        Err(error) => return failed(hub, &format!("cloning run/hub's listener: {error}")),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let acceptor = thread::Builder::new().name("hub-accept".to_owned()).spawn({
        let hub = Arc::clone(hub);
        let stop = Arc::clone(&stop);
        move || {
            loop {
                match accept.accept() {
                    Ok((stream, _)) => {
                        // Counted before its thread starts, under the same
                        // lock the exit claim takes: a connection racing the
                        // exit is either counted, and the claim fails, or
                        // dropped here unanswered, EOF with no `hub_hello`,
                        // and the client retries.
                        match hub.poll_accept(&stream, &stop) {
                            Accept::Counted(n) => {
                                let for_thread = Arc::clone(&hub);
                                // The closure owns `stream`: on spawn failure
                                // it is dropped with the closure, after the
                                // registration is rolled back below.
                                match thread::Builder::new()
                                    .name("hub-conn".to_owned())
                                    .spawn(move || serve_counted(stream, for_thread, n))
                                {
                                    Ok(_) => {}
                                    Err(_) => hub.rollback(n),
                                }
                            }
                            Accept::Dropped => {}
                            Accept::Exiting => return,
                        }
                    }
                    Err(_) => {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                }
            }
        }
    });
    // The acceptor is detached, never joined and never woken: waking it
    // through the socket path would take a blocking `UnixStream::connect`,
    // which on Linux blocks forever when a replacement listener's backlog
    // is full, and when the path is gone, or reaches another listener
    // after `run/` was removed and recreated, nothing can wake it, so a
    // join would block forever. Process exit ends the thread. A late
    // connection is never counted: [`Hub::poll_accept`] checks `stop`
    // under the same connection lock the exit claim takes and answers
    // [`Accept::Exiting`], so the stream is dropped unanswered, EOF with no
    // `hub_hello`, and the client retries.
    match acceptor {
        Ok(_) => {}
        Err(error) => return failed(hub, &format!("starting the accept thread: {error}")),
    };
    if let Some(port) = held.port.as_ref() {
        // The port acceptor shares `stop`: a spawn failure ends the hub
        // through the existing failure, before any wait.
        let tcp = match port.tcp.try_clone() {
            Ok(tcp) => tcp,
            Err(error) => return failed(hub, &format!("cloning the port listener: {error}")),
        };
        let listener = crate::port::Listener {
            tcp,
            origins: Arc::clone(&port.origins),
        };
        if let Err(error) = crate::port::spawn_acceptor(listener, hub, &stop) {
            return failed(hub, &format!("starting the port accept thread: {error}"));
        }
    }
    loop {
        match hub.idle_wait(idle_exit, &stop, got) {
            Idle::Signal(signal) => {
                // The loop's `Arc` stays owned past the abort; the borrow derefs to `&Hub`.
                #[allow(
                    clippy::needless_borrow,
                    reason = "the loop keeps owning its Arc past the abort"
                )]
                abort_sessions_stop(&hub);
                stop.store(true, Ordering::SeqCst);
                hub.shutdown_clients();
                // Before `hub_stopped`: every `environment_built` line
                // precedes it, no capture outlives `serve`, and nothing is
                // logged after it.
                hub.environments.close();
                hub.diag
                    .resources_then_info("hub_stopped", "The hub stopped: signal.");
                return Exit::Signal(signal);
            }
            Idle::Expired => {
                hub.environments.close();
                hub.diag
                    .resources_then_info("hub_stopped", "The hub stopped: idle.");
                return Exit::Idle;
            }
            Idle::Woken => {}
        }
    }
}

/// Aborts a sessions stop the Signal arm interrupted: wakes the serving
/// thread out of its loop, then waits only for the answer's flush,
/// bounded by `SESSIONS_ABORT_FLUSH`. With none answering the arm is
/// unchanged: no store, no wait.
fn abort_sessions_stop(hub: &Hub) {
    if hub.sessions_answering.load(Ordering::SeqCst) == 0 {
        return;
    }
    hub.request_stop();
    hub.tick.wake();
    let end = hub.clock.now() + SESSIONS_ABORT_FLUSH;
    hub.tick.wait_for(&*hub.clock, &mut |now| {
        if hub.sessions_answering.load(Ordering::SeqCst) == 0 {
            return crate::tick::Wait::Done;
        }
        if now >= end {
            return crate::tick::Wait::Done;
        }
        #[cfg(test)]
        if let Some(hook) = crate::connection::lock(&hub.on_abort_flush).take() {
            hook();
        }
        crate::tick::Wait::Until(Some(end))
    });
}

/// Writes an `error` line naming what kept the hub from accepting.
fn failed(hub: &Hub, what: &str) -> Exit {
    hub.diag.line(
        Severity::Error,
        None,
        "io_failed",
        &format!("The hub cannot accept connections: {what}"),
    );
    Exit::Failed
}

#[cfg(test)]
#[path = "idle_tests.rs"]
mod tests;
