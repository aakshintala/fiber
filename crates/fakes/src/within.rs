//! One deadline for a blocking call (`docs/testing.md`, "Waits and timeouts").

use std::time::Duration;

use crate::deadline::Deadline;

/// The deadline for a wait that must succeed. It only catches a hang, so it
/// is far above what a thread start, a socket or a TLS handshake takes under
/// full parallelism (`docs/testing.md`, "Waits and timeouts"). A "nothing
/// arrives" check keeps its own short bound. A wait that bounds a whole
/// subsystem operation, or that contains another floor-bound wait, reads
/// `WHOLE_SUBSYSTEM_WITHIN` instead, so the inner wait expires first.
pub const MUST_SUCCEED_WITHIN: Duration = Duration::from_secs(10);

/// The deadline for a wait that bounds a whole subsystem operation: exactly
/// twice the floor, so a nested floor-bound wait expires first and the
/// failure names the stalled step (`docs/testing.md`, "Waits and timeouts").
pub const WHOLE_SUBSYSTEM_WITHIN: Duration = Duration::from_secs(2 * MUST_SUCCEED_WITHIN.as_secs());

/// Runs `work` on its own thread and returns its value. Fails the test
/// naming `what` when `work` panics, and when it has not returned within
/// `deadline`. Never joins the thread.
#[track_caller]
pub fn within<T: Send + 'static>(
    what: &str,
    deadline: Deadline,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    within_inner(what, deadline, work, None)
}

/// As [`within`], adding `diagnostics` to the failure message when `work`
/// has not returned within `deadline`. The snapshot runs on the waiting
/// thread, only after the deadline expires, and a panic in it cannot hide the
/// original timeout.
#[track_caller]
pub fn within_with_diagnostics<T: Send + 'static>(
    what: &str,
    deadline: Deadline,
    work: impl FnOnce() -> T + Send + 'static,
    diagnostics: impl FnOnce() -> String,
) -> T {
    within_inner(what, deadline, work, Some(Box::new(diagnostics)))
}

#[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
#[track_caller]
fn within_inner<T: Send + 'static>(
    what: &str,
    deadline: Deadline,
    work: impl FnOnce() -> T + Send + 'static,
    diagnostics: Option<Box<dyn FnOnce() -> String + '_>>,
) -> T {
    let (done, finished) = std::sync::mpsc::channel();
    match std::thread::Builder::new()
        .name("fakes-within".to_owned())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            done.send(outcome).unwrap_or(());
        }) {
        Ok(_) => {}
        Err(err) => panic!("could not start a thread for {what}: {err}"),
    }
    let within = deadline.left();
    match deadline.recv(&finished) {
        Ok(Ok(value)) => value,
        Ok(Err(payload)) => panic!("the wait for {what} panicked: {}", describe(&payload)),
        Err(_) => {
            let message = match diagnostics {
                Some(diagnostics) => {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(diagnostics)) {
                        Ok(details) => {
                            format!("waited {within:?} for {what}; diagnostics: {details}")
                        }
                        Err(_) => format!(
                            "waited {within:?} for {what}; timeout diagnostics unavailable (snapshot panicked)"
                        ),
                    }
                }
                None => format!("waited {within:?} for {what}"),
            };
            panic!("{message}");
        }
    }
}

/// The payload's text, or a fixed line when it is not a string.
fn describe(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a non-string panic".to_owned()
    }
}

#[cfg(test)]
#[path = "within_tests.rs"]
mod tests;
