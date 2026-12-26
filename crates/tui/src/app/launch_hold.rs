//! The one message held while the session `fiber resume <id>` or
//! `fiber continue` names is still opening (`docs/tui.md`, "Rewind"): from
//! the first frame until the open is accepted and the session's log is
//! read, or the open ends without that.

use contract::SessionId;

use super::outbox::Link;
use super::{App, Effect};
use crate::OpenAt;
use crate::input::Draft;
use crate::shell;

/// What the notices call the wait.
const OPENING: &str = "the session is still opening";

/// The launch's open and the message held for its session.
#[derive(Debug, Default)]
pub(super) struct LaunchHold {
    /// The named session once its open went out. Until then the launch's
    /// `open_at` names it.
    session: Option<SessionId>,
    /// The message entered for it, if any.
    held: Option<Draft>,
}

impl LaunchHold {
    /// The launch's open of `session` goes out.
    pub(super) fn sent(&mut self, session: SessionId) {
        self.session = Some(session);
    }

    /// Whether the launch's open of `session` is out and not yet ended.
    pub(super) fn opens(&self, session: &SessionId) -> bool {
        self.session.as_ref() == Some(session)
    }

    /// Whether a message is held.
    pub(super) fn holding(&self) -> bool {
        self.held.is_some()
    }

    /// Ends the wait, taking the held message.
    fn end(&mut self) -> Option<Draft> {
        self.session = None;
        self.held.take()
    }
}

impl App {
    /// Whether the session the launch names is still opening.
    fn launch_opening(&self) -> bool {
        self.launch_hold.session.is_some()
            || matches!(self.home.launch.open_at, OpenAt::Session(_, _))
    }

    /// Whether the launch's session is still opening, saying so in a
    /// notice: the caller then sends nothing and leaves the draft as it is.
    pub(super) fn refuse_while_launching(&mut self) -> bool {
        let opening = self.launch_opening();
        if opening {
            self.notice_not_sent(OPENING);
        }
        opening
    }

    /// Enter while the launch's session is opening: the draft is held for
    /// that session, one message at a time. A `!` run, an amended queued
    /// message and a second message stay in the box, with a notice. `None`
    /// once the session is open, or with the link down, when Enter does what
    /// it does on any lost connection.
    pub(super) fn launch_enter(&mut self) -> Option<Effect> {
        if !self.launch_opening() || matches!(self.outbox.link, Link::Down | Link::Refused) {
            return None;
        }
        let has_image = self.draft.has_image();
        let text = self.draft.expand();
        if !has_image && text.trim().is_empty() {
            return Some(Effect::None);
        }
        let shell = !has_image && shell::parse(&text).is_some();
        if shell || self.steering.is_selected() || self.launch_hold.holding() {
            self.refuse_while_launching();
        } else {
            self.launch_hold.held = Some(std::mem::take(&mut self.draft));
        }
        Some(Effect::None)
    }

    /// Ends the wait once the launch's open is accepted and the session's
    /// log is read through, so whether a turn runs is known: the line sending
    /// the held message as Enter would now, if one is held.
    pub(super) fn launch_settled(&mut self) -> Option<String> {
        let session = self.launch_hold.session.clone()?;
        if self.session() != Some(&session) {
            self.launch_unsent("You left the session before your message was sent.");
            return None;
        }
        if self.opening_session().is_some() || self.until_waited(&session) {
            return None;
        }
        let held = self.launch_hold.end()?;
        self.message_line(&session, held)
    }

    /// The launch's open was refused: home, with the held message back in
    /// the box and any text typed since kept.
    pub(super) fn launch_refused(&mut self) {
        let held = self.launch_hold.end();
        self.home_keeping_box();
        if let Some(held) = held {
            self.give_back(held);
        }
    }

    /// The person left the launch's session for home or another session:
    /// a held message goes back in home's box. False with none held. An open
    /// not yet sent is dropped, so no later message goes to its session.
    pub(super) fn launch_left(&mut self) -> bool {
        if matches!(self.home.launch.open_at, OpenAt::Session(_, _)) {
            self.home.launch.open_at = OpenAt::Home;
        }
        let Some(held) = self.launch_hold.end() else {
            return false;
        };
        self.home_keeping_box();
        self.return_unsent(held, "You left the session before your message was sent.");
        true
    }

    /// The connection ended. The launch's session opens again on
    /// reconnect, so the wait stays; the held message goes back in the box,
    /// to be sent only by a new Enter.
    pub(super) fn launch_link_lost(&mut self) {
        if let Some(held) = self.launch_hold.held.take() {
            self.return_unsent(held, super::switching::LINK_LOST);
        }
    }

    /// `session` opened read only: it takes no message.
    pub(super) fn launch_read_only(&mut self, session: &SessionId) {
        if self.launch_hold.opens(session) {
            self.launch_unsent("The session is read only, so your message was not sent.");
        }
    }

    /// `session`'s stream ended. Once its open is accepted nothing more
    /// arrives to say whether a turn runs, so the wait ends; before that,
    /// the open's own answer ends it.
    pub(super) fn launch_stream_ended(&mut self, session: &SessionId) {
        if self.launch_hold.opens(session) && self.opening_session().is_none() {
            self.launch_unsent("The session closed before your message was sent.");
        }
    }

    /// Ends the wait, giving a held message back with `why`.
    fn launch_unsent(&mut self, why: &str) {
        if let Some(held) = self.launch_hold.end() {
            self.return_unsent(held, why);
        }
    }

    /// Goes home as [`App::go_home`] does, keeping the text in the box.
    pub(super) fn home_keeping_box(&mut self) {
        self.steering.clear(&mut self.draft);
        let draft = std::mem::take(&mut self.draft);
        self.clear_to_home();
        self.draft = draft;
    }
}

#[cfg(test)]
#[path = "launch_hold_tests.rs"]
mod tests;
