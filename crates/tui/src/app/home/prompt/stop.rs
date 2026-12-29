//! The stop phase `/delete` and `/archive` share: which held sessions to
//! stop, the closes that go out tagged for the running command, and the
//! set still waited on. Each command keeps its own questions, notices
//! and final command.

use std::collections::BTreeSet;

use contract::SessionId;

use super::super::super::{App, Sent, Waiting};

impl App {
    /// The held sessions the feed still shows live: the ones to stop.
    pub(super) fn live_held(&self, held: &[SessionId]) -> Vec<SessionId> {
        held.iter()
            .filter(|id| {
                self.home
                    .sessions
                    .feed_row(id)
                    .is_some_and(|row| row.left.is_none())
            })
            .cloned()
            .collect()
    }

    /// Closes `sessions`: each close is marked closing and waits under
    /// the tag `tag` gives its session.
    pub(super) fn send_stops(
        &mut self,
        sessions: &[SessionId],
        tag: impl Fn(SessionId) -> Waiting,
    ) -> Vec<Sent> {
        let (lines, pairs) = self.close_lines(sessions);
        for (session, close) in &pairs {
            self.home
                .questions
                .closing
                .push((session.clone(), close.0.clone()));
            self.outbox.wait(&close.0, tag(session.clone()));
        }
        lines
    }

    /// The closing sessions whose stop already took effect: not among
    /// `waiting`, and left on the feed.
    pub(super) fn stopped_closing(&self, waiting: Vec<SessionId>) -> BTreeSet<SessionId> {
        let outstanding: BTreeSet<SessionId> = waiting.into_iter().collect();
        self.home
            .questions
            .closing
            .iter()
            .filter_map(|(session, _)| {
                (!outstanding.contains(session)
                    && self
                        .home
                        .sessions
                        .feed_row(session)
                        .is_some_and(|row| row.left.is_some()))
                .then_some(session.clone())
            })
            .collect()
    }
}

/// Retires `id` from `waiting`. True once none wait; until then the
/// stopped session leaves `closing`, since it needs no resume line.
pub(super) fn retire_stop(
    waiting: &mut Vec<SessionId>,
    closing: &mut Vec<(SessionId, String)>,
    id: &SessionId,
) -> bool {
    waiting.retain(|waiting_id| waiting_id != id);
    if waiting.is_empty() {
        return true;
    }
    closing.retain(|(session, _)| session != id);
    false
}
