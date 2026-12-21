//! The signal that cancels a running turn (`docs/architecture.md`,
//! "Cancellation"): shared across threads, armed while a turn runs.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use contract::clock::Wake;
use contract::diag::Op;
use contract::events::{CallStatus, ToolCallCompleted, TurnCompleted, TurnOutcome};
use contract::provider::{CallError, Delta, ModelCall, Reply};
use contract::tool::Cancel as _;
use support::lock;

/// Why a process is shutting down, together with the exit code that must be
/// preserved in its `fiber_exited` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownCause {
    /// An ordinary signal or close request.
    Signal {
        /// The exit code to preserve in `fiber_exited`.
        code: i32,
    },
    /// EOF on the process's delegate lifeline.
    LifelineClosed {
        /// The exit code to preserve in `fiber_exited`.
        code: i32,
    },
}

/// The cancel signal for one session's running turn. The loop arms it
/// before it writes `turn_started` and disarms it just before it writes
/// `turn_completed`; a driver cancels through [`TurnCancel::cancel`] from
/// any thread. Clones share one signal.
#[derive(Debug)]
pub struct TurnCancel {
    inner: Mutex<Inner>,
    /// The shutdown cause, mirrored from the lock for lock-free reads:
    /// appends run under this signal's lock (`commit`), so a log subscriber
    /// calling `shutdown_cause` from an append would deadlock on it. Set once,
    /// under the lock, with the field below; never cleared.
    shutdown_state: AtomicU64,
}

/// No shutdown started: `TurnCancel::shutdown_state`'s sentinel. Shutdown
/// codes are non-negative exit codes.
const NO_SHUTDOWN: u64 = u64::MAX;

fn encode_shutdown(cause: ShutdownCause) -> u64 {
    // One atomic word holds both the cause tag and the exact exit-code bytes.
    let (tag, code) = match cause {
        ShutdownCause::Signal { code } => (0, code),
        ShutdownCause::LifelineClosed { code } => (1, code),
    };
    let mut encoded = [0; 8];
    encoded[0] = tag;
    encoded[4..].copy_from_slice(&code.to_ne_bytes());
    u64::from_ne_bytes(encoded)
}

fn decode_shutdown(encoded: u64) -> Option<ShutdownCause> {
    if encoded == NO_SHUTDOWN {
        return None;
    }
    let bytes = encoded.to_ne_bytes();
    let code = i32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    match bytes[0] {
        0 => Some(ShutdownCause::Signal { code }),
        1 => Some(ShutdownCause::LifelineClosed { code }),
        _ => None,
    }
}

impl Default for TurnCancel {
    fn default() -> Self {
        Self {
            inner: Mutex::default(),
            shutdown_state: AtomicU64::new(NO_SHUTDOWN),
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// A turn is running.
    armed: bool,
    /// A cancel landed since `arm`.
    cancelled: bool,
    /// The exit code of the signal that started a shutdown
    /// (`docs/invocation.md`, "Shutdown"). Set once; never cleared.
    shutdown: Option<ShutdownCause>,
    /// Woken once on the cancel, outside the lock.
    subscribers: Vec<Weak<dyn Wake>>,
}

impl TurnCancel {
    /// Cancels the running turn from any thread. True when a turn was
    /// running, even one already cancelled; false when none is.
    pub fn cancel(&self) -> bool {
        let wakers = {
            let mut inner = lock(&self.inner);
            if !inner.armed {
                return false;
            }
            inner.cancelled = true;
            std::mem::take(&mut inner.subscribers)
        };
        for waker in wakers.into_iter().filter_map(|waker| waker.upgrade()) {
            waker.wake();
        }
        true
    }

    /// Starts a shutdown with exit code `code` (`docs/invocation.md`,
    /// "Shutdown"): the running turn is cancelled as [`Self::cancel`]
    /// cancels it, and no later turn arms. The first code stays.
    pub fn shutdown(&self, code: i32) {
        self.shutdown_with_cause(ShutdownCause::Signal { code });
    }

    /// Starts the shutdown caused by this process's delegate lifeline
    /// closing. Its cause is set only when this is the first shutdown.
    pub fn shutdown_from_lifeline(&self, code: i32) {
        self.shutdown_with_cause(ShutdownCause::LifelineClosed { code });
    }

    fn shutdown_with_cause(&self, cause: ShutdownCause) {
        let wakers = {
            let mut inner = lock(&self.inner);
            if inner.shutdown.is_none() {
                inner.shutdown = Some(cause);
                self.shutdown_state
                    .store(encode_shutdown(cause), Ordering::SeqCst);
            }
            if inner.armed {
                inner.cancelled = true;
            }
            std::mem::take(&mut inner.subscribers)
        };
        for waker in wakers.into_iter().filter_map(|waker| waker.upgrade()) {
            waker.wake();
        }
    }

    /// The exit code of the shutdown, once one started. Lock-free: safe
    /// from a log subscriber, which runs under this signal's lock.
    pub fn shutdown_code(&self) -> Option<i32> {
        self.shutdown_cause().map(|cause| match cause {
            ShutdownCause::Signal { code } | ShutdownCause::LifelineClosed { code } => code,
        })
    }

    /// The cause of the shutdown, once one started. Lock-free: safe from a
    /// log subscriber, which runs under this signal's lock.
    pub fn shutdown_cause(&self) -> Option<ShutdownCause> {
        decode_shutdown(self.shutdown_state.load(Ordering::SeqCst))
    }

    /// Whether lifeline EOF was the cause of the first shutdown.
    pub fn lifeline_closed(&self) -> bool {
        matches!(
            self.shutdown_cause(),
            Some(ShutdownCause::LifelineClosed { .. })
        )
    }

    /// The signal's state, read once under its lock. A shutdown wins over
    /// a cancel: it sets `cancelled` too.
    pub(crate) fn state(&self) -> SignalState {
        let inner = lock(&self.inner);
        if inner.shutdown.is_some() {
            SignalState::Shutdown
        } else if inner.cancelled {
            SignalState::Cancelled
        } else {
            SignalState::Live
        }
    }

    /// Arms the signal for a turn that is about to start: running, not
    /// cancelled, subscribers cleared. False, arming nothing, once a
    /// shutdown started.
    #[cfg(test)]
    pub(crate) fn arm(&self) -> bool {
        self.commit(Commit::Arm, || ()).is_some()
    }

    /// Runs `f` under the signal's lock when `mode` allows it, so a
    /// shutdown lands either before the write `f` makes (`None`, nothing
    /// written) or after it. `f` must call no method of this signal: the
    /// lock is not reentrant.
    pub(crate) fn commit<R>(&self, mode: Commit, f: impl FnOnce() -> R) -> Option<R> {
        let mut inner = lock(&self.inner);
        match mode {
            Commit::Arm => {
                if inner.shutdown.is_some() {
                    return None;
                }
                inner.armed = true;
                inner.cancelled = false;
                inner.subscribers.clear();
            }
            Commit::Step => {
                if inner.cancelled || inner.shutdown.is_some() {
                    return None;
                }
            }
        }
        Some(f())
    }

    /// Disarms the signal in one locked step, just before `turn_completed`
    /// is written. Returns true when a cancel landed since `arm`.
    pub(crate) fn disarm(&self) -> bool {
        let mut inner = lock(&self.inner);
        inner.armed = false;
        let cancelled = inner.cancelled;
        inner.cancelled = false;
        inner.subscribers.clear();
        cancelled
    }
}

/// What one read of the signal found ([`TurnCancel::state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignalState {
    /// No cancel and no shutdown since `arm`.
    Live,
    /// A cancel landed since `arm`; no shutdown started.
    Cancelled,
    /// A shutdown started.
    Shutdown,
}

/// What [`TurnCancel::commit`] checks before it runs its write.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Commit {
    /// Arms the turn; refused once a shutdown started.
    Arm,
    /// A step's start; refused once the turn is cancelled.
    Step,
}

impl contract::tool::Cancel for TurnCancel {
    /// True once a cancel landed since `arm`, and for the rest of the
    /// process once a shutdown started.
    fn is_cancelled(&self) -> bool {
        let inner = lock(&self.inner);
        inner.cancelled || inner.shutdown.is_some()
    }

    fn subscribe(&self, waker: Weak<dyn Wake>) {
        lock(&self.inner).subscribers.push(waker);
    }
}

impl crate::Loop {
    /// Disarms the signal in one locked step, immediately before
    /// `turn_completed` is written. A cancel that landed turns an outcome
    /// of `completed` into `interrupted`; `failed` stays `failed`. A
    /// cancel after the disarm finds the signal disarmed and is
    /// `stale_request`.
    pub(crate) fn disarm_cancel(&self, completed: &mut TurnCompleted) {
        if self.cancel.disarm() {
            interrupted(completed);
        }
    }

    /// Whether a cancel landed since the turn was armed.
    pub(crate) fn turn_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Whether a shutdown started (`docs/invocation.md`, "Shutdown").
    pub(crate) fn shutting_down(&self) -> bool {
        self.cancel.shutdown_code().is_some()
    }
}

/// A cancel landed before the disarm: `completed` becomes `interrupted` and
/// carries no questions, which only a turn that ended on them carries;
/// `failed` and `interrupted` are unchanged.
pub(crate) fn interrupted(completed: &mut TurnCompleted) {
    if completed.outcome == TurnOutcome::Completed {
        completed.outcome = TurnOutcome::Interrupted;
        completed.questions = None;
    }
}

/// The completion of a call the cancel reached before it ran: `cancelled`,
/// telling the model it never started. A `permission_resolved` line already
/// written stays as decided.
pub(crate) fn never_ran() -> Box<ToolCallCompleted> {
    Box::new(ToolCallCompleted {
        status: CallStatus::Cancelled,
        ..crate::completion::completed("Cancelled before it ran.".to_owned(), None)
    })
}

impl crate::Loop {
    /// The completion of a call the cancel reached before it ran. Under a
    /// shutdown no `after_tool` hook runs to redact output, so the
    /// completion carries no content and no artifact
    /// (`docs/invocation.md`, "Shutdown"); an ordinary cancel tells the
    /// model it never started.
    pub(crate) fn cancelled_before_ran(&self) -> Box<ToolCallCompleted> {
        if self.shutting_down() {
            Box::new(ToolCallCompleted {
                status: CallStatus::Cancelled,
                ..crate::completion::completed(String::new(), None)
            })
        } else {
            never_ran()
        }
    }
}

/// Wakes `call`'s `cancel` when the turn is cancelled.
struct CallWaker {
    call: Arc<dyn ModelCall>,
}

impl Wake for CallWaker {
    fn wake(&self) {
        self.call.cancel();
    }
}

/// Runs `call` cancellably: subscribes a waker that ends the model call on
/// cancel, then checks the signal after subscribing, so a cancel that
/// landed before the subscription still ends a call that has not yet run.
/// A waker may run after `disarm` or the next `arm`; it then holds a
/// `ModelCall` whose `run` has returned, so the wake upgrades to a call
/// that has ended.
#[allow(
    clippy::result_large_err,
    reason = "the error is the model call's, returned unchanged"
)]
pub(crate) fn run_cancellable(
    cancel: &TurnCancel,
    call: Box<dyn ModelCall>,
    sink: &mut dyn FnMut(Delta),
) -> Result<Reply, CallError> {
    run_cancellable_timed(cancel, call, sink, None)
}

/// [`run_cancellable`] with the admitted attempt's `turn.model_call` scope:
/// the timer starts only on the live branch, after the post-subscription
/// check, and drops once `run` returns, outside any signal lock. A cancel
/// observed by that check runs through the same path with no timer: an
/// entered attempt is timed, a prevented admission never is.
#[allow(
    clippy::result_large_err,
    reason = "the error is the model call's, returned unchanged"
)]
pub(crate) fn run_cancellable_timed(
    cancel: &TurnCancel,
    call: Box<dyn ModelCall>,
    sink: &mut dyn FnMut(Delta),
    diag: Option<&log::diag::Diag>,
) -> Result<Reply, CallError> {
    let call: Arc<dyn ModelCall> = call.into();
    let waker: Arc<dyn Wake> = Arc::new(CallWaker {
        call: Arc::clone(&call),
    });
    cancel.subscribe(Arc::downgrade(&waker));
    #[cfg(test)]
    if crate::timing_tests::take_cancel_after_subscribe() {
        cancel.cancel();
    }
    if cancel.is_cancelled() {
        call.cancel();
        // Held while `run` blocks: the subscription keeps only a `Weak`, so
        // the waker must stay alive for the wake to reach the call.
        let _keep = waker;
        return call.run(sink);
    }
    let _timer = diag.and_then(|diag| log::diag::timed(diag, Op::TurnModelCall, None, None));
    // Held while `run` blocks: the subscription keeps only a `Weak`, so
    // the waker must stay alive for the wake to reach the call.
    let _keep = waker;
    call.run(sink)
}

#[cfg(test)]
#[path = "cancel_tests.rs"]
mod tests;
