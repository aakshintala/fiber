//! The frame clock's home in the app (`docs/tui.md`, "The working line"):
/// the one time every input sets, what the frame asked to wake for, and
/// whether motion stays still.
use std::time::Instant;

use crate::home::State;
use crate::motion::Motion;
use crate::tick::TICK;
use crate::working::Working;

use super::{App, Phase};

impl App {
    /// Sets the frame's time and the rail's wall time together, so
    /// elapsed times and animation agree. The loop calls it once per
    /// input, and once before the first frame.
    pub(crate) fn set_now(&mut self, now: Instant, wall_ms: u64) {
        // A changed animated line count requests one corrective frame;
        // recount after the previous frame has closed, before laying out.
        self.screen.pages_mut().recount_animated();
        self.screen.pages_mut().ext.wall_ms = Some(wall_ms);
        self.motion.set_now(now, wall_ms);
        self.queue.set_now(now);
        self.set_wall(wall_ms);
    }

    /// What moves on screen, and when it next moves.
    pub(crate) fn motion(&self) -> &Motion {
        &self.motion
    }

    /// The earliest wake the frame asked for, leaving none behind: what
    /// the loop arms the tick with after the draw. The earliest of the
    /// motion wake, a one-shot layout correction, the reconciler's retry
    /// wake and the notices wake. Animation dues fold into motion first,
    /// as does a painted countdown's one-shot text-boundary ask.
    pub(crate) fn take_wake(&self) -> Option<Instant> {
        self.anim_asks();
        [
            self.motion.take_wake(),
            self.outbox
                .startup_mcp
                .as_ref()
                .and_then(|progress| progress.next_poll),
            self.login_poll_at(),
            self.pages()
                .ext
                .cache
                .has_changed_pages()
                .then(|| self.motion.now_instant())
                .flatten(),
            self.items_wake(),
            self.rewind_wake(),
            self.notices.notices_wake(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Folds the painted animations' dues into the motion wake: each
    /// animated item on screen asks its next frame at its last tick plus
    /// its interval, and the loop arms the earliest ask after the frame.
    fn anim_asks(&self) {
        for (last, interval) in self.pages().ext.cache.anim_dues() {
            self.motion.ask_animate(last, interval);
        }
        for wall in self.pages().ext.cache.take_wall_dues() {
            self.motion.ask_wall(wall);
        }
    }

    /// Whether spinners, the glimmer and the pulse stay still. Home sets
    /// it from the launch description; the flat mode in Part 3 is the
    /// second source.
    pub(crate) fn set_reduced_motion(&mut self, on: bool) {
        self.motion.set_reduced(on);
    }

    /// What the working line says, while a turn runs on the conversation
    /// on screen. In a delegate's view that is the delegate's own running
    /// turn, read from the shown pages; elsewhere the attached session's:
    /// home is set, the turn is busy, the reconnect banner is not showing,
    /// the session has not left since the attach, and the feed row is not
    /// a live wait.
    pub(crate) fn working_line(&self) -> Option<Working> {
        if self.banner().is_some() {
            return None;
        }
        if self.item_transcript() {
            self.item_turn_session()?;
            let pages = self.pages();
            return Some(Working {
                started_ms: pages.running_started(),
                retry: pages.open_turn()?.pending_retry().cloned(),
                connecting: None,
            });
        }
        let home = &self.home;
        let Phase::Attached { session, busy } = &self.phase else {
            return None;
        };
        // A dead process writes no `turn_completed`, so the phase stays busy.
        if home.left_after_attach.as_ref() == Some(session) {
            return None;
        }
        let startup = self
            .outbox
            .startup_mcp
            .as_ref()
            .filter(|progress| progress.session == *session && progress.starting.is_some());
        if !busy && startup.is_none() {
            return None;
        }
        let pages = self.attached_screen().pages();
        // A newly opened session has no status row until its first turn
        // starts, but the startup progress itself makes the line visible.
        if let Some(progress) = startup {
            return Some(Working {
                started_ms: pages.running_started(),
                retry: None,
                connecting: progress.starting.filter(|count| *count > 0),
            });
        }
        let row = home.sessions.row(session)?;
        if row.left.is_none() && row.state == State::Waiting {
            return None;
        }
        Some(Working {
            started_ms: pages.running_started(),
            retry: pages.open_turn()?.pending_retry().cloned(),
            connecting: None,
        })
    }

    /// Whether the working line's row shows: the banner's, or the
    /// working line's. The conversation keeps one row for either.
    pub(crate) fn working_row_shown(&self) -> bool {
        self.banner().is_some() || self.working_line().is_some()
    }

    /// Home's row with `key`, live or exited; what the drawn home rows
    /// ask their spin for.
    pub(crate) fn row_by_key(&self, key: u64) -> Option<&crate::home::Row> {
        self.home.sessions.by_key(key)
    }

    /// Starts polling a newly opened session while its first prompt waits
    /// for MCP startup. The first query goes out immediately; later ones
    /// use the existing acknowledged ticker.
    pub(super) fn start_mcp_progress(&mut self, session: &contract::SessionId) -> Vec<String> {
        let Some(now) = self.motion.now_instant() else {
            return Vec::new();
        };
        self.outbox.startup_mcp = Some(super::outbox::StartupMcp {
            session: session.clone(),
            starting: None,
            request: None,
            next_poll: Some(now),
        });
        self.poll_mcp_progress()
    }

    /// Sends one due progress query, keeping its tag paired with its
    /// answer and never allowing two status queries in flight.
    pub(super) fn poll_mcp_progress(&mut self) -> Vec<String> {
        let Some(now) = self.motion.now_instant() else {
            return Vec::new();
        };
        let Some(progress) = self.outbox.startup_mcp.as_ref() else {
            return Vec::new();
        };
        // An in-flight request clears next_poll, so its absence alone
        // prevents overlapping status queries.
        if !progress.next_poll.is_some_and(|at| now >= at) {
            return Vec::new();
        }
        let session = progress.session.clone();
        let id = support::mint("c_");
        let line = super::session_line(
            &contract::CommandId(id.clone()),
            &session,
            contract::commands::Command::McpServers,
        );
        self.outbox.wait(&id, super::Waiting::ConfigAsk);
        let outgoing = self.outbox.send(
            id.clone(),
            super::Kind::Command,
            crate::input::Draft::default(),
            line,
        );
        if let Some(progress) = &mut self.outbox.startup_mcp {
            progress.request = Some(id);
            progress.next_poll = None;
        }
        outgoing.into_iter().collect()
    }

    /// Folds a startup query's answer and schedules at most one new query
    /// for the next ticker interval. A rejection ends this poller.
    pub(super) fn mcp_progress_answer(
        &mut self,
        id: &str,
        result: Option<&contract::events::CommandResult>,
    ) {
        let Some(session) = self
            .outbox
            .startup_mcp
            .as_ref()
            .filter(|progress| progress.request.as_deref() == Some(id))
            .map(|progress| progress.session.clone())
        else {
            return;
        };
        let Some(contract::events::CommandResult::McpServers { servers }) = result else {
            self.end_mcp_progress(&session);
            return;
        };
        self.outbox.settled(id);
        let Some(progress) = &mut self.outbox.startup_mcp else {
            return;
        };
        progress.starting = Some(
            servers
                .iter()
                .filter(|server| server.state == contract::events::McpServerState::Starting)
                .count(),
        );
        progress.request = None;
        progress.next_poll = self
            .motion
            .now_instant()
            .and_then(|now| now.checked_add(TICK));
    }

    /// Stops startup polling on the first turn or when its session ends.
    pub(super) fn end_mcp_progress(&mut self, session: &contract::SessionId) {
        let matching = self
            .outbox
            .startup_mcp
            .as_ref()
            .filter(|progress| &progress.session == session)
            .and_then(|progress| progress.request.clone());
        if self
            .outbox
            .startup_mcp
            .as_ref()
            .is_some_and(|progress| &progress.session == session)
        {
            self.outbox.startup_mcp = None;
            if let Some(id) = matching {
                self.outbox.settled(&id);
                self.outbox.answered(&id);
            }
        }
    }
}

#[cfg(test)]
#[path = "moving_tests.rs"]
mod tests;
