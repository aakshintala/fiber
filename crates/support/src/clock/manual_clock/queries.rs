//! Parked-thread queries for the manual clock.

use super::{Manual, Mark, State, now_in};
use std::sync::PoisonError;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

impl Manual {
    /// The deadlines currently parked in [`crate::clock::Clock::wait_until`], as
    /// millisecond offsets from the clock's current now, with the now
    /// offset from the clock origin. Past deadlines saturate to zero.
    pub fn parked_offsets(&self) -> (Duration, Vec<Option<Duration>>) {
        let state = crate::lock(&self.state);
        let now = now_in(&state, self.origin);
        let offset = state.offset;
        let parked = state
            .parked
            .iter()
            .map(|parked| {
                parked
                    .until
                    .map(|until| until.saturating_duration_since(now))
            })
            .collect();
        (offset, parked)
    }

    /// The `until` of each thread now inside [`crate::clock::Clock::wait_until`].
    pub fn parked(&self) -> Vec<Option<Instant>> {
        crate::lock(&self.state)
            .parked
            .iter()
            .map(|parked| parked.until)
            .collect()
    }

    /// Waits, at most what remains of `deadline`, until a thread is parked in
    /// [`crate::clock::Clock::wait_until`] with this `until`. True once it is; false at
    /// the deadline. The bound is the condvar's timeout, so this reads no
    /// process clock.
    pub fn await_parked(&self, until: Instant, deadline: crate::deadline::Deadline) -> bool {
        self.await_parked_count(until, 1, deadline)
    }

    /// Waits, at most what remains of `deadline`, until at least `count` threads
    /// are parked in [`crate::clock::Clock::wait_until`] with this `until`. True once they
    /// are; false at the deadline. The bound is the condvar's timeout, so
    /// this reads no process clock.
    pub fn await_parked_count(
        &self,
        until: Instant,
        count: usize,
        deadline: crate::deadline::Deadline,
    ) -> bool {
        let within = deadline.left();
        let state = crate::lock(&self.state);
        let (guard, _) = self
            .parked_cv
            .wait_timeout_while(state, within, |state| parked_count(state, until) < count)
            .unwrap_or_else(PoisonError::into_inner);
        parked_count(&guard, until) >= count
    }

    /// Waits, at most what remains of `deadline`, until a thread in `mark` is
    /// parked again, in a later park, with this `until` (`None`: no
    /// deadline). True once it is; false at the deadline. A thread that
    /// left its park before the advance matches its next park.
    pub fn await_parked_since(
        &self,
        mark: &Mark,
        until: Option<Instant>,
        deadline: crate::deadline::Deadline,
    ) -> bool {
        let within = deadline.left();
        let state = crate::lock(&self.state);
        let (guard, _) = self
            .parked_cv
            .wait_timeout_while(state, within, |state| !parked_since(state, mark, until))
            .unwrap_or_else(PoisonError::into_inner);
        parked_since(&guard, mark, until)
    }

    /// Installs a one-shot pause inside the await-any wait predicate.
    #[cfg(test)]
    pub(super) fn pause_next_await_any_predicate(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (checked_tx, checked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *crate::lock(&self.await_any_pause) = Some((checked_tx, release_rx));
        (checked_rx, release_tx)
    }

    #[cfg(test)]
    #[track_caller]
    fn await_any_predicate_checked(&self) {
        let pause = crate::lock(&self.await_any_pause).take();
        if let Some((checked, release)) = pause {
            let _sent = checked.send(());
            crate::deadline::Deadline::after(Duration::from_secs(5))
                .recv(&release)
                .expect("waited for the test to release the await_any predicate");
        }
    }

    /// Installs a one-shot pause inside the mark-parked wait predicate.
    #[cfg(test)]
    pub(super) fn pause_next_mark_parked_predicate(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (checked_tx, checked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *crate::lock(&self.mark_parked_pause) = Some((checked_tx, release_rx));
        (checked_rx, release_tx)
    }

    /// The `mark_parked` pause point, called only while its wait predicate is
    /// true. Fires once per arming; the pause mutex is released before the
    /// test signal and release wait.
    #[cfg(test)]
    #[track_caller]
    fn mark_parked_predicate_checked(&self) {
        let pause = crate::lock(&self.mark_parked_pause).take();
        if let Some((checked, release)) = pause {
            let _sent = checked.send(());
            crate::deadline::Deadline::after(Duration::from_secs(5))
                .recv(&release)
                .expect("waited for the test to release the mark_parked predicate");
        }
    }

    /// Waits, at most what remains of `deadline`, until a thread is parked in
    /// [`crate::clock::Clock::wait_until`] with this `until`, and returns a [`Mark`] of the
    /// threads parked at `until`, taken under the lock that saw the park.
    /// `None` at the deadline. A later park by one of them matches
    /// [`Manual::await_parked_since`], whatever woke it.
    pub fn mark_parked(&self, until: Instant, deadline: crate::deadline::Deadline) -> Option<Mark> {
        let within = deadline.left();
        let state = crate::lock(&self.state);
        let (guard, _) = self
            .parked_cv
            .wait_timeout_while(state, within, |state| {
                let waiting = parked_count(state, until) == 0;
                #[cfg(test)]
                if waiting {
                    self.mark_parked_predicate_checked();
                }
                waiting
            })
            .unwrap_or_else(PoisonError::into_inner);
        (parked_count(&guard, until) > 0).then(|| {
            Mark(
                guard
                    .parked
                    .iter()
                    .filter(|parked| parked.until == Some(until))
                    .map(|parked| (parked.thread, parked.id))
                    .collect(),
            )
        })
    }

    /// Waits, at most what remains of `deadline`, until a thread in `mark` is
    /// parked again, in a later park, with any deadline.
    pub fn await_any_parked_since(&self, mark: &Mark, deadline: crate::deadline::Deadline) -> bool {
        let within = deadline.left();
        let state = crate::lock(&self.state);
        let (guard, _) = self
            .parked_cv
            .wait_timeout_while(state, within, |state| {
                let waiting = !parked_after(state, mark);
                #[cfg(test)]
                self.await_any_predicate_checked();
                waiting
            })
            .unwrap_or_else(PoisonError::into_inner);
        parked_after(&guard, mark)
    }

    /// Waits, at most what remains of `deadline`, until `thread` is parked in
    /// [`crate::clock::Clock::wait_until`] with this `until`. True once it is; false at
    /// the deadline. The bound is the condvar's timeout, so this reads no
    /// process clock.
    pub fn await_thread_parked(
        &self,
        thread: ThreadId,
        until: Option<Instant>,
        deadline: crate::deadline::Deadline,
    ) -> bool {
        let within = deadline.left();
        let state = crate::lock(&self.state);
        let (guard, _) = self
            .parked_cv
            .wait_timeout_while(state, within, |state| !parked_thread(state, thread, until))
            .unwrap_or_else(PoisonError::into_inner);
        parked_thread(&guard, thread, until)
    }

    /// [`Manual::await_parked`] for a park with no deadline.
    pub fn await_parked_unbounded(&self, deadline: crate::deadline::Deadline) -> bool {
        let within = deadline.left();
        let state = crate::lock(&self.state);
        let (guard, _) = self
            .parked_cv
            .wait_timeout_while(state, within, |state| !parked_unbounded(state))
            .unwrap_or_else(PoisonError::into_inner);
        parked_unbounded(&guard)
    }
}

fn parked_count(state: &State, until: Instant) -> usize {
    state
        .parked
        .iter()
        .filter(|parked| parked.until == Some(until))
        .count()
}

fn parked_since(state: &State, mark: &Mark, until: Option<Instant>) -> bool {
    state.parked.iter().any(|parked| {
        parked.until == until
            && mark
                .0
                .iter()
                .any(|(thread, id0)| *thread == parked.thread && parked.id > *id0)
    })
}

fn parked_after(state: &State, mark: &Mark) -> bool {
    state.parked.iter().any(|parked| {
        mark.0
            .iter()
            .any(|(thread, id0)| *thread == parked.thread && parked.id > *id0)
    })
}

fn parked_thread(state: &State, thread: ThreadId, until: Option<Instant>) -> bool {
    state
        .parked
        .iter()
        .any(|parked| parked.thread == thread && parked.until == until)
}

fn parked_unbounded(state: &State) -> bool {
    state.parked.iter().any(|parked| parked.until.is_none())
}
