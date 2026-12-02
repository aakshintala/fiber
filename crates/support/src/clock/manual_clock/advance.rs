//! Advance and park-wait machinery for the manual clock.

use super::{Manual, Mark, Miss, Observation, Parked, State, WALL_EPOCH, now_in};
#[cfg(test)]
use std::sync::MutexGuard;
use std::sync::{PoisonError, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Which parks an `advance_when_parked` wait watches: one named thread, or
/// an unnamed wait for exactly `Count` distinct threads.
#[derive(Clone, Copy)]
enum Select {
    Thread(ThreadId),
    Count(usize),
}

impl Manual {
    /// Moves clock time only after a waiter is parked at exactly `now + d`.
    /// The bounded wait is on the process clock (`docs/testing.md`,
    /// "Waits and timeouts").
    pub fn advance_when_parked_in(&self, d: Duration, within: Duration) -> Result<(), String> {
        // An unrepresentable target errors before waiting or moving: without
        // this, the move below would saturate while `now_in` and `wall`
        // fall back to the origin and the epoch, reporting a move that left
        // the clock where it was.
        let unrepresentable = {
            let state = crate::lock(&self.state);
            state.offset.checked_add(d).is_none_or(|moved| {
                self.origin.checked_add(moved).is_none() || wall_checked(moved).is_none()
            })
        };
        if unrepresentable {
            return Err(format!(
                "the advance overflows the clock: now + {d:?} is unrepresentable"
            ));
        }
        let state = crate::lock(&self.state);
        let (mut state, _) = self
            .parked_cv
            .wait_timeout_while(state, within, |state| {
                matching_deadline(state, self.origin, d).is_none()
            })
            .unwrap_or_else(PoisonError::into_inner);
        if matching_deadline(&state, self.origin, d).is_none() {
            let parked = state
                .parked
                .iter()
                .map(|parked| parked.until)
                .collect::<Vec<_>>();
            return Err(format!(
                "no waiter parked at now + {d:?} within {within:?}; parked deadlines: {parked:?}"
            ));
        }
        // Defensive: the pre-wait check accepted this advance, and the case
        // driver is the clock's only mover, so this cannot fail; a concurrent
        // move past the bound errors instead of misreporting.
        let Some(moved) = state.offset.checked_add(d) else {
            return Err(format!(
                "the advance overflows the clock: now + {d:?} is unrepresentable"
            ));
        };
        let wakers = state
            .wakers
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>();
        self.move_time(&mut state, moved);
        drop(state);
        for waker in wakers {
            waker.wake();
        }
        Ok(())
    }

    /// Moves `now()` and `wall()` forward by `d`, then wakes every live
    /// subscriber. The clock's lock is released before any [`Wake::wake`].
    pub fn advance(&self, d: Duration) {
        // The clock implementation itself moves time and wakes parked
        // waiters; exempt (`docs/testing.md`, "Waits and timeouts").
        #[allow(
            clippy::disallowed_methods,
            reason = "support::clock implementation moves time and wakes parked waiters; exempt (docs/testing.md, \"Waits and timeouts\")"
        )]
        self.advance_marked(d);
    }

    /// [`Manual::advance`], returning each thread's latest park at the
    /// instant `now()` moved. A thread that left its park before the
    /// advance still matches its next park in
    /// [`Manual::await_parked_since`]. The snapshot is taken under the
    /// lock that moves it.
    pub fn advance_marked(&self, d: Duration) -> Mark {
        let (mark, wakers) = {
            let mut state = crate::lock(&self.state);
            let moved = state.offset.saturating_add(d);
            self.move_time(&mut state, moved);
            let mark = Mark(state.latest.clone());
            let wakers = state
                .wakers
                .iter()
                .filter_map(Weak::upgrade)
                .collect::<Vec<_>>();
            (mark, wakers)
        };
        for waker in wakers {
            waker.wake();
        }
        mark
    }

    fn move_time(&self, state: &mut State, moved: Duration) {
        state.offset = moved;
        state.fresh_from = state.next_id;
        if state.watching {
            state.observed.push(Observation::Moved);
        }
        self.parked_cv.notify_all();
    }

    /// The only way a test outside `fakes` advances to a named park
    /// (`docs/testing.md`, "Fakes"): waits for `expected`, then advances by
    /// `advance`, returning each thread's latest park as in
    /// [`Manual::advance_marked`]. `None` expects an unbounded park. A
    /// finite advance stops at the named instant or short of it, never past it.
    ///
    /// Only fresh parks count: every move records the next park-id boundary
    /// under the moving lock, including zero-length moves, moves through
    /// [`Manual::advance_marked`], [`Manual::advance`] and [`crate::clock::Clock::sleep`],
    /// and this helper's own move. Parks made before the last move are stale:
    /// they neither match, mismatch nor count toward several threads. Before
    /// the first move every park is fresh. With `thread` named, only that
    /// thread's fresh parks are watched, and any at `expected` matches. Without
    /// a name, all fresh parks are watched and must belong to one distinct
    /// thread; nested parks on one thread count as one. Several fresh threads
    /// fail with "several threads hold a park and no thread was named".
    ///
    /// Lock order decides the failure. During the wait, arrivals and moves by
    /// other paths are logged in the order they take the clock's lock. Each
    /// look takes the first failing entry: a watched arrival at another instant
    /// is a mismatch (including a finite park where `None` was named), and a
    /// move fails with "time moved during the wait by another driver". The
    /// helper then moves no time of its own. After the log, held fresh watched
    /// parks at other instants are mismatches. Only then are several threads,
    /// a match, and the deadline considered. A later match never hides an
    /// earlier failure, even if the mismatching park has left.
    ///
    /// Failures panic at the caller's line, naming every parked thread and its
    /// instant. Validation rejects a finite instant at or before `now()`, an
    /// overshoot, an unrepresentable advance, or a second active wait (the
    /// first keeps its observations). Validation, mismatch and expiry move
    /// no time; each wait closes on failure. The other-driver failure closes
    /// the wait without moving time itself.
    ///
    /// `deadline` bounds waiting for a park, not acquiring the clock's mutex
    /// or calling [`Wake::wake`]. A match already present when examined is
    /// satisfied even after the deadline; without one, expiry fails at once.
    /// The lock that sees the park moves time before releasing the lock and
    /// waking subscribers. A waker panic propagates after time has moved and
    /// is not one of the failures above.
    ///
    /// There is no atomic end-and-advance protocol: a fresh retirement park
    /// made after the code under test reports its result is legitimate and
    /// may advance. Tests assert on that result, not on no advance after end.
    #[track_caller]
    pub fn advance_when_parked(
        &self,
        expected: Option<Instant>,
        thread: Option<ThreadId>,
        advance: Duration,
        deadline: &crate::deadline::Deadline,
    ) -> Mark {
        let select = match thread {
            Some(id) => Select::Thread(id),
            None => Select::Count(1),
        };
        self.advance_when_parked_strict(expected, select, advance, deadline, &mut || {})
    }

    /// Waits for exactly `count` threads to hold a fresh park at `expected`,
    /// then advances by `advance`, returning each thread's latest park as in
    /// [`Manual::advance_marked`]. `None` expects unbounded parks.
    ///
    /// Only fresh parks count: parks made before the last move are stale and
    /// count for nothing, and nested parks on one thread count once. A park
    /// at any other instant is the existing watched mismatch. More parked
    /// threads than `count` fail at once, naming every parked thread and
    /// instant; fewer wait to the deadline. A count of zero fails before
    /// waiting. Overshoot, other-driver move, second active wait and
    /// "deadline bounds only the wait for a park" are exactly as for
    /// [`Manual::advance_when_parked`].
    ///
    /// Failures panic at the caller's line, naming every parked thread and
    /// its instant, and move no time.
    #[track_caller]
    #[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
    pub fn advance_when_parked_threads(
        &self,
        expected: Option<Instant>,
        count: usize,
        advance: Duration,
        deadline: &crate::deadline::Deadline,
    ) -> Mark {
        if count == 0 {
            let state = crate::lock(&self.state);
            let report = report(
                &state,
                expected,
                Select::Count(count),
                advance,
                "the thread count must be at least 1",
                None,
            );
            drop(state);
            panic!("{report}");
        }
        self.advance_when_parked_strict(
            expected,
            Select::Count(count),
            advance,
            deadline,
            &mut || {},
        )
    }

    /// [`Manual::advance_when_parked`], running `hook` after the park is
    /// observed and before time moves.
    ///
    /// `hook` runs at most once: only after the park matched and the move
    /// validated, immediately before the move, while the clock's state lock
    /// is held. It therefore never runs for a validation failure, a
    /// mismatch, an other-driver move, a second active wait or an expiry.
    /// It must not call any [`Manual`] method, nor take a lock another
    /// thread holds while calling the clock: the mutex is not reentrant, and
    /// either deadlocks. Wakers run after the lock drops. Returns
    /// the same [`Mark`] the other waits return, taken under the move's
    /// lock.
    ///
    /// A hook panic unwinds to the caller with its payload and leaves time
    /// unmoved; no subscribed waker is called.
    #[track_caller]
    pub fn advance_when_parked_then(
        &self,
        expected: Option<Instant>,
        thread: Option<ThreadId>,
        advance: Duration,
        deadline: &crate::deadline::Deadline,
        hook: impl FnOnce(),
    ) -> Mark {
        let select = match thread {
            Some(id) => Select::Thread(id),
            None => Select::Count(1),
        };
        let mut hook = Some(hook);
        self.advance_when_parked_strict(expected, select, advance, deadline, &mut || {
            if let Some(hook) = hook.take() {
                hook();
            }
        })
    }

    /// The strict form of the loop behind every `advance_when_parked` wait:
    /// the soft path never returns `Err`, so the miss becomes the wait's
    /// panic at the caller's line.
    #[track_caller]
    #[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
    fn advance_when_parked_strict(
        &self,
        expected: Option<Instant>,
        select: Select,
        advance: Duration,
        deadline: &crate::deadline::Deadline,
        hook: &mut dyn FnMut(),
    ) -> Mark {
        match self.advance_when_parked_core(expected, select, advance, deadline, false, hook) {
            Ok(mark) => mark,
            Err(miss) => panic!("{miss}"),
        }
    }

    /// The soft form of [`Manual::advance_when_parked`] for a poll driver
    /// that is the clock's only mover: waits up to `pause` of real time for
    /// a fresh park at `expected`, then advances by `advance` exactly as the
    /// strict helper does, returning the same [`Mark`]. `None` expects an
    /// unbounded park; `thread` watches one thread, or all fresh parks
    /// without a name.
    ///
    /// Only two mild failures become values: no fresh selected park within
    /// `pause` returns `Miss::NoPark`, and a watched park at another instant
    /// returns `Miss::Mismatch`, holding the watched park and every parked
    /// thread at the look. A match present when examined wins over expiry.
    /// Every louder failure still panics at the caller's line, naming every
    /// parked thread and its instant: validation, an overshoot, a second
    /// active wait, another driver's move, several fresh threads with no
    /// thread named, and a zero `pause`. A `Miss` moves no time and closes
    /// the wait.
    ///
    /// `pause` bounds one wait for a fresh park, as the condvar's timeout,
    /// not a deadline: the driver's own loop holds one `Deadline` and fails
    /// at it. A very long `pause` never overflows: the bound is read through
    /// a saturating remaining-time computation.
    #[track_caller]
    #[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
    pub fn try_advance_when_parked(
        &self,
        expected: Option<Instant>,
        thread: Option<ThreadId>,
        advance: Duration,
        pause: Duration,
    ) -> Result<Mark, Miss> {
        let select = match thread {
            Some(id) => Select::Thread(id),
            None => Select::Count(1),
        };
        if pause.is_zero() {
            let state = crate::lock(&self.state);
            let report = report(
                &state,
                expected,
                select,
                advance,
                "the pause must be non-zero",
                None,
            );
            drop(state);
            panic!("{report}");
        }
        let deadline = crate::deadline::Deadline::after(pause);
        self.advance_when_parked_core(expected, select, advance, &deadline, true, &mut || {})
    }

    /// The loop behind every `advance_when_parked` wait: `select` says which
    /// parks are watched, and `hook` runs under the lock after the park
    /// matched and the move validated, immediately before the move. With
    /// `soft` set, the two mild failures become values: no fresh park by the
    /// deadline returns `Miss::NoPark`, and a watched park at another
    /// instant returns `Miss::Mismatch`; every louder failure still panics.
    #[track_caller]
    #[allow(clippy::panic, reason = "a test helper; a failure is the test's")]
    fn advance_when_parked_core(
        &self,
        expected: Option<Instant>,
        select: Select,
        advance: Duration,
        deadline: &crate::deadline::Deadline,
        soft: bool,
        hook: &mut dyn FnMut(),
    ) -> Result<Mark, Miss> {
        {
            let state = crate::lock(&self.state);
            if let Err(kind) = checked_move(&state, self.origin, expected, advance) {
                let report = report(&state, expected, select, advance, kind, None);
                drop(state);
                panic!("{report}");
            }
        }
        let mut state = crate::lock(&self.state);
        if state.watching {
            let report = report(
                &state,
                expected,
                select,
                advance,
                "another advance_when_parked wait is already active: overlapping waits share one observation log",
                None,
            );
            drop(state);
            panic!("{report}");
        }
        state.watching = true;
        state.observed.clear();
        loop {
            #[cfg(test)]
            {
                state = self.advance_pass_checked(state);
            }
            // A watched mismatch fails before any match is considered: a
            // convenient later park never hides the first wrong one.
            if let Some(found) = watched_mismatch(&state, expected, select) {
                if soft && let Observation::Park(id, until) = found {
                    let parked = state
                        .parked
                        .iter()
                        .map(|parked| (parked.thread, parked.until))
                        .collect();
                    leave_wait(&mut state);
                    drop(state);
                    return Err(Miss::Mismatch {
                        watched: (id, until),
                        parked,
                    });
                }
                let (kind, park) = match found {
                    Observation::Moved => ("time moved during the wait by another driver", None),
                    Observation::Park(id, until) => {
                        let kind = if expected.is_none() {
                            "a watched thread parked at a finite instant where None was named"
                        } else if until.is_none() {
                            "a watched park arrived without a deadline where a finite instant was named"
                        } else {
                            "a watched park arrived at a different instant first"
                        };
                        (kind, Some((id, until)))
                    }
                };
                let report = report(&state, expected, select, advance, kind, park);
                leave_wait(&mut state);
                drop(state);
                panic!("{report}");
            }
            if several_threads_parked(&state, select) {
                let kind = select_message(select, SelectOutcome::TooMany);
                let report = report(&state, expected, select, advance, &kind, None);
                leave_wait(&mut state);
                drop(state);
                panic!("{report}");
            }
            if matched(&state, expected, select) {
                match checked_move(&state, self.origin, expected, advance) {
                    Ok(moved) => {
                        hook();
                        let mark = Mark(state.latest.clone());
                        let wakers = state
                            .wakers
                            .iter()
                            .filter_map(Weak::upgrade)
                            .collect::<Vec<_>>();
                        self.move_time(&mut state, moved);
                        leave_wait(&mut state);
                        drop(state);
                        for waker in wakers {
                            waker.wake();
                        }
                        return Ok(mark);
                    }
                    Err(kind) => {
                        let report = report(&state, expected, select, advance, kind, None);
                        leave_wait(&mut state);
                        drop(state);
                        panic!("{report}");
                    }
                }
            }
            let wait_for = deadline.left();
            if wait_for.is_zero() {
                if soft {
                    leave_wait(&mut state);
                    drop(state);
                    return Err(Miss::NoPark);
                }
                let kind = select_message(select, SelectOutcome::Expired);
                let report = report(&state, expected, select, advance, &kind, None);
                leave_wait(&mut state);
                drop(state);
                panic!("{report}");
            }
            #[cfg(test)]
            self.advance_wait_checked(&state);
            let (guard, _) = self
                .parked_cv
                .wait_timeout(state, wait_for)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
        }
    }

    /// Installs a one-shot pause before an advance-wait decision.
    #[cfg(test)]
    pub(super) fn pause_next_advance_pass(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *crate::lock(&self.advance_pass_pause) = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    /// Pauses once before a decision, with the wait registered but no state
    /// lock held. No outside seam can hold the helper between two events
    /// that each wake it. The test owns the release sender: sending or
    /// dropping it releases the pause, including when the test panics.
    #[cfg(test)]
    fn advance_pass_checked<'a>(&'a self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let pause = crate::lock(&self.advance_pass_pause).take();
        if let Some((entered, release)) = pause {
            drop(state);
            let _sent = entered.send(());
            let _released = release.recv();
            crate::lock(&self.state)
        } else {
            state
        }
    }

    #[cfg(test)]
    pub(super) fn pause_next_advance_wait(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        self.arm_advance_wait(false)
    }

    /// [`Self::pause_next_advance_wait`], firing only on a look with a fresh
    /// park held. Arm it before a park that a test waits on: looks before
    /// that park pass it by, so it never holds the state lock while the
    /// parker needs that lock.
    #[cfg(test)]
    pub(super) fn pause_next_advance_wait_when_held(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        self.arm_advance_wait(true)
    }

    #[cfg(test)]
    fn arm_advance_wait(
        &self,
        when_held: bool,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (checked_tx, checked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *crate::lock(&self.advance_pause) = Some((checked_tx, release_rx, when_held));
        (checked_rx, release_tx)
    }

    /// The `advance_when_parked` wait point, called only while the wait
    /// predicate holds: no watched match and no watched mismatch yet, with
    /// the state lock held. Fires once per arming; the pause mutex is
    /// released before the test signal and release wait. A wrong park already
    /// held never reaches it, so a test that arms it proves the helper waited
    /// before the park arrived. A `when_held` arming also passes every look
    /// with no fresh park held.
    #[cfg(test)]
    pub(super) fn advance_wait_checked(&self, state: &State) {
        let held = state.parked.iter().any(|parked| fresh(state, parked));
        let pause =
            crate::lock(&self.advance_pause).take_if(|(_, _, when_held)| held || !*when_held);
        if let Some((checked, release, _)) = pause {
            let _sent = checked.send(());
            crate::deadline::Deadline::after(Duration::from_secs(5))
                .recv(&release)
                .expect("waited for the test to release the advance_when_parked wait");
        }
    }
}

fn matching_deadline(state: &State, origin: Instant, d: Duration) -> Option<Instant> {
    let until = now_in(state, origin).checked_add(d)?;
    state
        .parked
        .iter()
        .any(|parked| parked.until == Some(until))
        .then_some(until)
}

/// The offset after `advance`, or why [`Manual::advance_when_parked`] must
/// fail without moving time. Checked before waiting and again under the lock
/// that would move time, so neither a named park already passed nor an
/// unrepresentable advance ever mutates the clock.
fn checked_move(
    state: &State,
    origin: Instant,
    expected: Option<Instant>,
    advance: Duration,
) -> Result<Duration, &'static str> {
    let now = now_in(state, origin);
    if let Some(until) = expected {
        // The named park already passed: waiting could only expire.
        if until <= now {
            return Err("the named park already passed: it is at or before now");
        }
        // A finite park stops at its instant or short of it, never past it.
        if now
            .checked_add(advance)
            .is_some_and(|target| target > until)
        {
            return Err("the advance would pass the named instant");
        }
    }
    let Some(moved) = state.offset.checked_add(advance) else {
        return Err("the advance overflows the clock");
    };
    // removed: a combined check has no portable single-overflow case because
    // Instant and SystemTime have platform-specific ceilings.
    if origin.checked_add(moved).is_none() {
        return Err("the advance overflows the clock's monotonic instant");
    }
    if wall_checked(moved).is_none() {
        return Err("the advance overflows the clock's wall time");
    }
    Ok(moved)
}

/// A park made at or after the last move's boundary is fresh.
fn fresh(state: &State, parked: &Parked) -> bool {
    parked.id >= state.fresh_from
}

/// First failure in lock order, then a held fresh watched mismatch. A move
/// fails regardless of the selected thread; arrivals watch only that thread
/// when named. Logged arrivals need no freshness filter: any later move is
/// itself a failure, so neither it nor a later match hides an earlier mismatch.
fn watched_mismatch(
    state: &State,
    expected: Option<Instant>,
    select: Select,
) -> Option<Observation> {
    let selected = |id: ThreadId| match select {
        Select::Thread(named) => named == id,
        Select::Count(_) => true,
    };
    state
        .observed
        .iter()
        .copied()
        .chain(
            state
                .parked
                .iter()
                .filter(|parked| fresh(state, parked))
                .map(|parked| Observation::Park(parked.thread, parked.until)),
        )
        .find(|entry| match entry {
            Observation::Moved => true,
            Observation::Park(id, until) => selected(*id) && *until != expected,
        })
}

/// A selected fresh park matches; a counted wait matches exactly `n`
/// distinct fresh threads at the expected instant, even when one of those
/// threads holds nested parks. An unnamed wait is a count of one.
fn matched(state: &State, expected: Option<Instant>, select: Select) -> bool {
    let mut held = state.parked.iter().filter(|parked| fresh(state, parked));
    match select {
        Select::Thread(selected) => {
            held.any(|parked| parked.thread == selected && parked.until == expected)
        }
        Select::Count(n) => distinct_fresh_threads(state, Some(expected)).len() == n,
    }
}

/// Distinct threads holding a fresh park: at `until` when one filters,
/// at any instant otherwise. Nested parks on one thread count once;
/// diagnostics still list every held park.
fn distinct_fresh_threads(state: &State, until: Option<Option<Instant>>) -> Vec<ThreadId> {
    let mut seen: Vec<ThreadId> = Vec::new();
    for parked in state
        .parked
        .iter()
        .filter(|parked| fresh(state, parked) && until.is_none_or(|until| parked.until == until))
    {
        if !seen.contains(&parked.thread) {
            seen.push(parked.thread);
        }
    }
    seen
}

/// Whether fresh parks belong to more distinct threads than the wait allows:
/// more than one for a named or unnamed wait, more than `n` for a counted
/// one. Nested parks on one thread count as one; diagnostics still list
/// every held park.
fn several_threads_parked(state: &State, select: Select) -> bool {
    let n = match select {
        Select::Thread(_) => return false,
        Select::Count(n) => n,
    };
    distinct_fresh_threads(state, None).len() > n
}

/// Which message a `Select` contributes to an `advance_when_parked` failure.
enum SelectOutcome {
    /// More parked threads than the wait allows.
    TooMany,
    /// The deadline passed before the awaited parks arrived.
    Expired,
    /// The report's thread-count suffix (empty for a single awaited park).
    CountSuffix,
}

/// The message for a `Select` that failed with `outcome`: a counted wait
/// names its count, any other wait names the single awaited park.
fn select_message(select: Select, outcome: SelectOutcome) -> String {
    match select {
        Select::Count(n) if n != 1 => match outcome {
            SelectOutcome::TooMany => format!("more than {n} threads hold a park"),
            SelectOutcome::Expired => {
                format!("the deadline passed before {n} threads parked at the named instant")
            }
            SelectOutcome::CountSuffix => format!(", threads {n}"),
        },
        Select::Thread(_) | Select::Count(_) => match outcome {
            SelectOutcome::TooMany => {
                "several threads hold a park and no thread was named: name the thread".to_string()
            }
            SelectOutcome::Expired => {
                "the deadline passed before the named park arrived".to_string()
            }
            SelectOutcome::CountSuffix => String::new(),
        },
    }
}

/// Closes an [`Manual::advance_when_parked`] wait: the observation log
/// never outlives the last wait it belongs to.
fn leave_wait(state: &mut State) {
    state.watching = false;
    state.observed.clear();
}

/// The caller diagnostic for an [`Manual::advance_when_parked`] failure:
/// the failure kind, the expected instant, the named thread when one was
/// named, the requested advance, the watched park that failed the wait when
/// one did, and every thread parked now with its instant (`None` for an
/// unbounded park, `[]` when nobody is parked).
fn report(
    state: &State,
    expected: Option<Instant>,
    select: Select,
    advance: Duration,
    kind: &str,
    found: Option<(ThreadId, Option<Instant>)>,
) -> String {
    let thread = match select {
        Select::Thread(id) => Some(id),
        Select::Count(_) => None,
    };
    let mut message = format!(
        "advance_when_parked failed: {kind}; expected park {expected:?}, thread {thread:?}"
    );
    message.push_str(&select_message(select, SelectOutcome::CountSuffix));
    message.push_str(&format!(", advance {advance:?}"));
    if let Some((id, until)) = found {
        message.push_str(&format!("; watched park {id:?} at {until:?}"));
    }
    message.push_str("; parked threads: [");
    let mut first = true;
    for parked in &state.parked {
        if !first {
            message.push_str(", ");
        }
        first = false;
        message.push_str(&format!("{:?} at {:?}", parked.thread, parked.until));
    }
    message.push(']');
    message
}

/// `wall()` without the saturating fallback, so an unrepresentable advance is
/// rejected instead of clamped.
fn wall_checked(offset: Duration) -> Option<SystemTime> {
    UNIX_EPOCH
        .checked_add(WALL_EPOCH)
        .and_then(|epoch| epoch.checked_add(offset))
}
