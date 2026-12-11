//! A manually driven clock for deterministic time control.

use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{Clock, Wake};

mod advance;
mod queries;

/// `wall()` at construction: 2023-11-14T22:13:20Z, so a log line's `ts` is
/// `1700000000000`.
const WALL_EPOCH: Duration = Duration::from_secs(1_700_000_000);

struct Parked {
    id: u64,
    thread: ThreadId,
    until: Option<Instant>,
}

#[derive(Clone, Copy)]
enum Observation {
    Park(ThreadId, Option<Instant>),
    Moved,
}

/// A test-only pause: the signal that the wait point was reached, the
/// release the test sends, and whether it waits for a look with a held park.
#[cfg(test)]
type AdvancePause = (
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
    bool,
);

struct State {
    offset: Duration,
    parked: Vec<Parked>,
    /// The latest park id of each thread that ever parked on this clock.
    /// Written in `wait_until` under the lock that pushes the park; a
    /// `Manual` lives for one test, so this holds at most one entry
    /// per test thread. `Leave` never touches it.
    latest: Vec<(ThreadId, u64)>,
    /// Park ids are one per park; wrapping needs 2^64 parks, which a test
    /// process cannot reach, so a later park's id compares greater with `>`.
    next_id: u64,
    /// `next_id` at the last move, including a zero-length move.
    fresh_from: u64,
    wakers: Vec<Weak<dyn Wake>>,
    /// Parks and moves during an [`Manual::advance_when_parked`] wait,
    /// in the order they take the state lock. The first failing entry wins,
    /// even if a park leaves before the helper looks. Cleared on wait exit.
    observed: Vec<Observation>,
    /// Whether an [`Manual::advance_when_parked`] wait is recording into
    /// `observed`: a second wait while one is active fails rather than
    /// share the log.
    watching: bool,
}

/// Which thread last parked at the instant of an advance, from
/// [`Manual::advance_marked`]: each thread's latest park id, whether
/// it is still parked or has left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark(Vec<(ThreadId, u64)>);

impl Mark {
    /// The threads in this mark, one entry per thread it holds.
    pub fn threads(&self) -> Vec<ThreadId> {
        self.0.iter().map(|(thread, _)| *thread).collect()
    }
}

/// What a soft [`Manual::try_advance_when_parked`] wait found instead of
/// its named park: no fresh park arrived within the pause, or a watched
/// park sits at another instant. A driver that is the clock's only mover
/// acts on either; every louder failure still panics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Miss {
    /// No fresh selected park arrived within the pause.
    NoPark,
    /// A watched fresh selected park sits at another instant.
    Mismatch {
        /// The park that failed the wait, even when it has since left.
        watched: (ThreadId, Option<Instant>),
        /// Every parked thread with its instant at the look, in park order,
        /// possibly empty when the mismatching park already left.
        parked: Vec<(ThreadId, Option<Instant>)>,
    },
}

impl std::fmt::Display for Miss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Miss::NoPark => write!(f, "no fresh park arrived within the pause"),
            Miss::Mismatch { watched, parked } => {
                write!(f, "watched park {:?} at {:?}", watched.0, watched.1)?;
                write!(f, "; parked threads: [")?;
                for (index, (thread, until)) in parked.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{thread:?} at {until:?}")?;
                }
                write!(f, "]")
            }
        }
    }
}

/// How [`Manual::sleep`] moves time, chosen when the clock is built.
#[derive(Clone, Copy)]
pub enum Sleep {
    /// [`Manual::sleep`] advances the clock at once, like a test helper.
    Advances,
    /// [`Manual::sleep`] parks until an advance moves the clock past it.
    Waits,
}

/// A clock a test drives. `Arc<Manual>` coerces to `Arc<dyn Clock>`.
/// [`Manual::new`] reads the process clock once, as an arbitrary origin
/// it never reads again. [`Manual::advance`], [`Manual::advance_marked`],
/// [`Manual::advance_when_parked`],
/// [`Manual::advance_when_parked_threads`],
/// [`Manual::advance_when_parked_then`],
/// [`Manual::try_advance_when_parked`] and [`Clock::sleep`] are the only
/// things that move it.
pub struct Manual {
    origin: Instant,
    state: Mutex<State>,
    parked_cv: Condvar,
    sleep: Sleep,
    #[cfg(test)]
    await_any_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    #[cfg(test)]
    mark_parked_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    #[cfg(test)]
    advance_pause: Mutex<Option<AdvancePause>>,
    #[cfg(test)]
    advance_pass_pause: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Test-only pause: the signal [`Manual::sleep`] fires after it parks in
    /// [`Sleep::Waits`] mode (`docs/testing.md`, "Waits and timeouts").
    /// One-shot: the predicate takes and sends it once.
    #[cfg(test)]
    sleep_pause: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl Manual {
    /// Builds a clock at an arbitrary monotonic origin and a fixed wall
    /// epoch, whose [`Manual::sleep`] advances time at once.
    #[expect(
        clippy::disallowed_methods,
        reason = "the manual clock reads one origin; later time moves only through its advance methods"
    )]
    pub fn new() -> Arc<Self> {
        // The origin is an arbitrary Instant. Nothing compares it to a later
        // reading of the process clock.
        let origin = Instant::now();
        Self::build(origin, Sleep::Advances)
    }

    /// Builds a clock at an arbitrary monotonic origin and a fixed wall
    /// epoch, whose [`Manual::sleep`] parks until an advance moves past it.
    #[expect(
        clippy::disallowed_methods,
        reason = "the manual clock reads one origin; later time moves only through its advance methods"
    )]
    pub fn with_sleep(sleep: Sleep) -> Arc<Self> {
        // The origin is an arbitrary Instant. Nothing compares it to a later
        // reading of the process clock.
        let origin = Instant::now();
        Self::build(origin, sleep)
    }

    fn build(origin: Instant, sleep: Sleep) -> Arc<Self> {
        Arc::new(Self {
            origin,
            state: Mutex::new(State {
                offset: Duration::ZERO,
                parked: Vec::new(),
                latest: Vec::new(),
                next_id: 0,
                fresh_from: 0,
                wakers: Vec::new(),
                observed: Vec::new(),
                watching: false,
            }),
            parked_cv: Condvar::new(),
            sleep,
            #[cfg(test)]
            await_any_pause: Mutex::new(None),
            #[cfg(test)]
            mark_parked_pause: Mutex::new(None),
            #[cfg(test)]
            advance_pause: Mutex::new(None),
            #[cfg(test)]
            advance_pass_pause: Mutex::new(None),
            #[cfg(test)]
            sleep_pause: Mutex::new(None),
        })
    }

    /// The monotonic instant `now()` returned at construction.
    pub fn origin(&self) -> Instant {
        self.origin
    }

    /// Installs the [`Manual::sleep`] pause seam and returns its fire
    /// signal. The test calls this before spawning the sleeper.
    #[cfg(test)]
    pub(crate) fn install_sleep_pause(&self) -> std::sync::mpsc::Receiver<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        *crate::lock(&self.sleep_pause) = Some(tx);
        rx
    }
}

impl Clock for Manual {
    fn now(&self) -> Instant {
        now_in(&crate::lock(&self.state), self.origin)
    }

    fn wall(&self) -> SystemTime {
        let offset = crate::lock(&self.state).offset;
        UNIX_EPOCH
            .checked_add(WALL_EPOCH)
            .and_then(|epoch| epoch.checked_add(offset))
            .unwrap_or(UNIX_EPOCH)
    }

    fn sleep(&self, d: Duration) {
        match self.sleep {
            // The clock implementation itself moves time for a sleeping
            // thread; exempt (`docs/testing.md`, "Waits and timeouts").
            #[allow(
                clippy::disallowed_methods,
                reason = "support::clock implementation moves time for a sleeping thread; exempt (docs/testing.md, \"Waits and timeouts\")"
            )]
            Sleep::Advances => self.advance(d),
            Sleep::Waits => {
                let now = self.now();
                let Some(until) = now.checked_add(d) else {
                    return;
                };
                let mut wait = |_| {
                    let state = crate::lock(&self.state);
                    let _state = self
                        .parked_cv
                        .wait_while(state, |state| {
                            let pending = now_in(state, self.origin) < until;
                            #[cfg(test)]
                            if pending && let Some(tx) = crate::lock(&self.sleep_pause).take() {
                                let _sent = tx.send(());
                            }
                            pending
                        })
                        .unwrap_or_else(PoisonError::into_inner);
                };
                self.wait_until(Some(until), &mut wait);
            }
        }
    }

    fn wait_until(&self, until: Option<Instant>, wait: &mut dyn FnMut(Option<Duration>)) {
        let id = {
            let mut state = crate::lock(&self.state);
            let now = now_in(&state, self.origin);
            if until.is_some_and(|until| until <= now) {
                None
            } else {
                let id = state.next_id;
                state.next_id = state.next_id.wrapping_add(1);
                let thread = std::thread::current().id();
                state.parked.push(Parked { id, thread, until });
                record_latest(&mut state, thread, id);
                // An active advance_when_parked wait sees every arrival, even
                // one that leaves before the helper diagnoses it.
                if state.watching {
                    state.observed.push(Observation::Park(thread, until));
                }
                self.parked_cv.notify_all();
                Some(id)
            }
        };
        let bound = if id.is_some() {
            None
        } else {
            Some(Duration::ZERO)
        };
        let _leave = id.map(|id| Leave { clock: self, id });
        wait(bound);
    }

    /// Registers `waker` to wake on every move of this clock. One entry
    /// per allocation: a waker already listed keeps its place and wakes
    /// once per move, and dead entries are dropped first.
    fn subscribe(&self, waker: Weak<dyn Wake>) {
        let mut state = crate::lock(&self.state);
        state.wakers.retain(|listed| listed.strong_count() > 0);
        if !state
            .wakers
            .iter()
            .any(|listed| Weak::ptr_eq(listed, &waker))
        {
            state.wakers.push(waker);
        }
    }
}

/// Drops a thread's parked entry when [`Clock::wait_until`] returns, a panic
/// in `wait` included.
struct Leave<'a> {
    clock: &'a Manual,
    id: u64,
}

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        crate::lock(&self.clock.state)
            .parked
            .retain(|parked| parked.id != self.id);
    }
}

fn now_in(state: &State, origin: Instant) -> Instant {
    origin.checked_add(state.offset).unwrap_or(origin)
}

/// Records `id` as `thread`'s latest park, replacing its earlier entry.
fn record_latest(state: &mut State, thread: ThreadId, id: u64) {
    if let Some(entry) = state.latest.iter_mut().find(|(t, _)| *t == thread) {
        entry.1 = id;
    } else {
        state.latest.push((thread, id));
    }
}

#[cfg(test)]
#[path = "../manual_clock_tests.rs"]
mod tests;
