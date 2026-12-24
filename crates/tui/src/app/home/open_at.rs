//! The terminal's launch open (`docs/invocation.md`, "Commands and flags"):
//! the session `fiber resume <id>` and `fiber continue` name, or the
//! session list `fiber resume` with no id names. Both run through the
//! same open path as a row, so a refusal shows on home the same way.

use contract::SessionId;

use super::super::App;
use super::open::subscribe_line;
use crate::OpenAt;
use crate::home::opening;
use contract::commands::SubscribeLevel;

impl App {
    /// Opens `session` the way a row opens (`docs/tui.md`, "Home"):
    /// through the hub, so an exited session is resumed by it and a
    /// refusal shows on home. The first stage, one `summary` unless the
    /// connection already holds `summary`, goes out now; the `commands`
    /// line follows once that subscribe is accepted, so a refused open
    /// sends nothing else and starts no second process. An existing
    /// in-flight `summary` gates the line too; only an already accepted
    /// `summary` lets it ride in the batch. The `full`
    /// raise follows the first frame. The raise's acknowledgement ends
    /// the gate. With `held` the screen keeps its rows for a reconnect:
    /// home is reset without clearing them, nothing is read, and the
    /// raise goes as the first frame sends it.
    pub(in crate::app) fn open_session(
        &mut self,
        session: SessionId,
        expected: Option<SubscribeLevel>,
        credential: Option<String>,
        held: bool,
    ) -> Vec<String> {
        if held {
            self.reset_session();
        } else {
            self.go_home();
        }
        self.attach(session.clone());
        let levels = opening(expected);
        let mut ack: Option<String> = None;
        let mut lines = Vec::new();
        // The label applies to the first subscribe only: it may be the
        // one that starts the process, and no later subscribe, reconnect
        // or reconciled subscription reasserts it.
        let mut credential = credential.as_deref();
        for level in levels {
            let (id, line) = subscribe_line(&session, *level, credential.take());
            self.outbox.wait(
                &id,
                super::super::outbox::Waiting::Subscribe {
                    session: session.clone(),
                    level: *level,
                },
            );
            ack = Some(id);
            lines.push(line);
        }
        // No new subscribe is needed when summary is already expected,
        // but an in-flight summary must still be accepted first.
        if ack.is_none() && !self.subscribe_pending(&session) {
            lines.push(self.ask_commands(&session));
        }
        let ack = ack.or_else(|| self.home.subs.pending_summary(&self.outbox, &session));
        self.home.subs.gate(session, ack, held);
        lines
    }

    /// Opens a rewound session with the level the hub transferred from the
    /// old attachment. Capture accepted state before the ordinary open
    /// resets home, then install it for the child before any answer folds.
    pub(in crate::app) fn open_rewound_session(&mut self, session: SessionId) -> Vec<String> {
        let inherited = self
            .session()
            .and_then(|old| self.accepted_subscribed_level(old));
        let lines = self.open_session(session.clone(), inherited, None, false);
        self.home.subs.note_rewound_opening(session.clone());
        if let Some(level) = inherited {
            self.home.subs.accept(session.clone(), level);
        }
        if inherited == Some(SubscribeLevel::Full) {
            self.home.subs.note_rewound_full(session);
        }
        lines
    }

    /// Folds opening state into the panel while the rewind's live session
    /// lines are held behind the tail and full-raise gate.
    pub(super) fn fold_rewound_opening_line(&mut self, envelope: &contract::Envelope) {
        if !self.home.subs.rewound_opening(&envelope.session_id) {
            return;
        }
        if matches!(
            envelope.kind(),
            contract::events::EventKind::SessionStarted
                | contract::events::EventKind::SessionStatus
                | contract::events::EventKind::ReviewerDisabled
                | contract::events::EventKind::PreambleBuilt
                | contract::events::EventKind::ModelChanged
        ) {
            self.panel_state.fold(envelope);
        }
    }

    /// The launch's session open, going out with home's first `feed` and
    /// `recent` once the link is up: one `summary` subscribe for the
    /// session, its `commands` following the subscribe's acceptance,
    /// through the same path as a row.
    /// Anything else, and a second call, sends nothing: the launch opens
    /// at most once. A list launch stays armed until the first `recent`
    /// answer spends it.
    pub(super) fn launch_lines(&mut self) -> Vec<String> {
        let (session, credential) = match &mut self.home.launch.open_at {
            open_at @ OpenAt::Session(_, _) => {
                let OpenAt::Session(session, credential) = std::mem::replace(open_at, OpenAt::Home)
                else {
                    return Vec::new();
                };
                (session, credential)
            }
            OpenAt::Home | OpenAt::List => return Vec::new(),
        };
        self.open_session(session, None, credential, false)
    }

    /// Folds the launch's list request into the first `recent` answer:
    /// an accepted one asks the next frame to focus the first list stop,
    /// leaving the box focused when the displayed list is empty, and a
    /// rejected one leaves the box focused. Either way the request is spent.
    pub(super) fn list_answered(&mut self, first: bool, accepted: bool) {
        let home = &mut self.home;
        if home.launch.open_at != OpenAt::List || !first {
            return;
        }
        home.launch.open_at = OpenAt::Home;
        if accepted {
            home.focus_list = Some(super::ListFocus::FirstStop);
        }
    }
}

#[cfg(test)]
#[path = "open_at_tests.rs"]
mod tests;
