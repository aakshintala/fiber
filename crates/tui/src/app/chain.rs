//! The history lines read back along a session's `forked_from` chain, one
//! page at a time (`docs/tui.md`, "History and paging"). The open's
//! preview and the rewind view each hold one.

use contract::commands::HistoryArgs;
use contract::events::EventKind;
use contract::shapes::Point;
use contract::{Envelope, Seq, SessionId};

use super::history_args;

/// The lines read so far and where the walk stands.
#[derive(Debug, Default)]
pub(super) struct ChainRun {
    /// The lines read so far, oldest first and contiguous within each
    /// segment, ancestors before the session.
    pub(super) lines: Vec<Envelope>,
    /// Whether an answer held no line, or the held run reached its
    /// segment's first line: the current segment ended.
    pub(super) start: bool,
    /// Whether the read ended: refused, failed, abandoned, or lost.
    pub(super) ended: bool,
    /// Whether the held run already followed its oldest segment's
    /// parent and the answer came back empty: the parent is unknown,
    /// so the walk stops instead of asking again.
    pub(super) crossed: bool,
    /// Whether an answer with a gap inside its own lines is refused.
    gapless: bool,
}

impl ChainRun {
    /// An empty run that also refuses an answer whose own lines leave a
    /// gap or run out of order.
    pub(super) fn gapless() -> Self {
        Self {
            gapless: true,
            ..Self::default()
        }
    }

    /// Puts `older` before the held lines. Refuses a line carrying no
    /// seq, an answer that leaves a gap within the segment (its last
    /// seq is not one below the first held line), or a new segment
    /// across the seam that the held run does not name, that names
    /// another session, or that reaches above the named point. Cut-off
    /// turns past each successor's point never fold, because the walk
    /// never asks past them and refuses them here. A gapless run also
    /// refuses an answer whose own lines are not consecutive.
    pub(super) fn prepend(&mut self, older: Vec<Envelope>) -> Result<(), ()> {
        if older.is_empty() {
            self.start = true;
            if self.forked_from().is_some() {
                self.crossed = true;
            }
            return Ok(());
        }
        if older.iter().any(|line| line.seq.is_none()) {
            return Err(());
        }
        // An answer's own lines run oldest first with no gap: a
        // descending, duplicate or gapped pair inside one window is as
        // out of order as a gap across windows.
        let consecutive = || {
            older.windows(2).all(|pair| match pair {
                [previous, next] => match (previous.seq, next.seq) {
                    (Some(previous), Some(next)) => previous.0.checked_add(1) == Some(next.0),
                    _ => false,
                },
                _ => false,
            })
        };
        if self.gapless && !consecutive() {
            return Err(());
        }
        let crossed_seam = match (self.lines.first(), older.last()) {
            (Some(first), Some(newest)) => first.session_id != newest.session_id,
            _ => false,
        };
        if crossed_seam {
            let Some(forked) = self.forked_from() else {
                return Err(());
            };
            let newest = older.last().and_then(|line| line.seq);
            if newest.is_some_and(|seq| seq > forked.seq)
                || older
                    .iter()
                    .any(|line| line.session_id != forked.session_id)
            {
                return Err(());
            }
            self.start = false;
            self.crossed = false;
        } else if let (Some(first), Some(last)) = (
            self.lines.first().and_then(|line| line.seq),
            older.last().and_then(|line| line.seq),
        ) && last.0.checked_add(1) != Some(first.0)
        {
            return Err(());
        }
        self.lines.splice(..0, older);
        if self.lines.first().and_then(|line| line.seq) == Some(Seq(0)) {
            self.start = true;
        }
        Ok(())
    }

    /// The parent the held run continues from, when it reached its
    /// segment's first line: the `forked_from` of the held
    /// `session_started`; `None` at the chain root or without one.
    /// Only the point parses, so a fuller line still crosses.
    pub(super) fn forked_from(&self) -> Option<Point> {
        let first = self.lines.first()?;
        if first.kind() != EventKind::SessionStarted || first.seq != Some(Seq(0)) {
            return None;
        }
        first
            .payload
            .get("forked_from")
            .and_then(|forked| serde_json::from_value(forked.clone()).ok())
    }

    /// Whether the walk reached the chain root: the read ended, or a
    /// segment ended with no onward parent.
    pub(super) fn chain_done(&self) -> bool {
        self.ended || (self.start && (self.crossed || self.forked_from().is_none()))
    }

    /// The args of the next read from `serving`: `to_seq` just below the
    /// first held line, or the parent the held run continues from when
    /// it reached its segment's first line. Past the seam every window
    /// names its segment. `None` with nothing held.
    pub(super) fn next_args(&self, serving: &SessionId) -> Option<HistoryArgs> {
        let first = self.lines.first()?;
        let first_seq = first.seq?.0;
        if first_seq == 0
            && let Some(forked) = self.forked_from().filter(|_| !self.crossed)
        {
            return Some(history_args(
                serving,
                &forked.session_id,
                None,
                Some(forked.seq),
            ));
        }
        Some(history_args(
            serving,
            &first.session_id,
            None,
            Some(Seq(first_seq.saturating_sub(1))),
        ))
    }

    /// Ends the read: refused, failed, abandoned, or lost.
    pub(super) fn end(&mut self) {
        self.ended = true;
    }

    /// Whether the read ended. The install skips an ended preview's swap
    /// and the count finish drops an ended count's fold, so the previous
    /// transcript stays.
    pub(super) fn ended(&self) -> bool {
        self.ended
    }
}
