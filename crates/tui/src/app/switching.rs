//! The one message held while a command moves the terminal off the session
//! on screen: `/fork`, `/clear` or `/cd` waiting for its answer
//! (`docs/tui.md`, "Rewind").

use contract::{ErrorCode, SessionId};

use super::App;
use crate::input::Draft;

/// Why a held message was not sent when the connection ended.
pub(super) const LINK_LOST: &str = "The connection was lost before your message was sent.";

/// The command moving the terminal to another session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Switch {
    Fork,
    Clear,
    Move,
}

impl Switch {
    /// What the notices call the wait.
    fn opening(self) -> &'static str {
        match self {
            Self::Fork => "the fork is still opening",
            Self::Clear => "the new session is still opening",
            Self::Move => "the session is still moving",
        }
    }
}

/// One command sent and not yet answered.
#[derive(Debug)]
struct Pending {
    /// The command's id.
    id: String,
    /// The session the terminal moves off.
    source: SessionId,
    switch: Switch,
    /// The message entered for the new session, if any.
    held: Option<Draft>,
    /// The resent command was refused `duplicate_command`: the first copy's
    /// answer may never come, so nothing more is held, and the wait ends
    /// when `source` leaves.
    unanswered: bool,
}

/// The switches waiting for their answers, oldest first.
#[derive(Debug, Default)]
pub(super) struct Switching {
    pending: Vec<Pending>,
    /// The session the latest fork was made from, until the person leaves
    /// it: opening it again does not bring this back. One fork waits at a
    /// time, and the hub's `fork` holds no message, so it has no
    /// [`Pending`].
    fork_source: Option<SessionId>,
}

impl Switching {
    /// Notes that a fork of `source` went out.
    pub(super) fn fork_from(&mut self, source: &SessionId) {
        self.fork_source = Some(source.clone());
    }

    /// Notes that the terminal shows `to`, or home with `None`.
    pub(super) fn moved_to(&mut self, to: Option<&SessionId>) {
        if self.fork_source.as_ref() != to {
            self.fork_source = None;
        }
    }

    /// Whether the person left the session the fork was made from.
    pub(super) fn fork_left(&self) -> bool {
        self.fork_source.is_none()
    }

    fn take(&mut self, id: &str) -> Option<Pending> {
        let at = self.pending.iter().position(|pending| pending.id == id)?;
        Some(self.pending.remove(at))
    }
}

impl App {
    /// Notes that `id` was sent to move the terminal off `source`.
    pub(super) fn switch_sent(&mut self, id: &str, source: SessionId, switch: Switch) {
        self.switching.pending.push(Pending {
            id: id.to_owned(),
            source,
            switch,
            held: None,
            unanswered: false,
        });
    }

    /// The command `old` went out again as `new`: the wait goes on.
    pub(super) fn switch_retried(&mut self, old: &str, new: &str) {
        for pending in &mut self.switching.pending {
            if pending.id == old {
                new.clone_into(&mut pending.id);
            }
        }
    }

    /// The switch waiting to move the terminal off the session on screen.
    pub(super) fn switch_pending(&self) -> Option<Switch> {
        let session = self.session()?;
        self.switching
            .pending
            .iter()
            .find(|pending| pending.source == *session)
            .map(|pending| pending.switch)
    }

    /// Whether a switch is pending or the launch's session is still
    /// opening, saying so in a notice: the caller then sends nothing and
    /// leaves the draft as it is.
    pub(super) fn refuse_while_switching(&mut self) -> bool {
        let Some(switch) = self.switch_pending() else {
            return self.refuse_while_launching();
        };
        self.notice_not_sent(switch.opening());
        true
    }

    /// Says a message or command stayed in the box because of `wait`.
    pub(super) fn notice_not_sent(&mut self, wait: &str) {
        self.push_notice(
            ErrorCode::Other("still_opening".to_owned()),
            format!("Not sent: {wait}."),
        );
    }

    /// [`App::refuse_while_switching`] for the slash command `name`. A
    /// repeated `/clear` or `/cd` passes to its own handling of a repeat.
    pub(super) fn refuse_command_while_switching(&mut self, name: &str) -> bool {
        match (self.switch_pending(), name) {
            (Some(Switch::Clear), "clear") | (Some(Switch::Move), "cd") => false,
            (Some(Switch::Fork | Switch::Clear | Switch::Move) | None, _) => {
                self.refuse_while_switching()
            }
        }
    }

    /// Takes the draft as the message for the new session. One is held at
    /// a time: a second stays in the box, with a notice.
    pub(super) fn hold_message(&mut self) {
        let Some(session) = self.session().cloned() else {
            return;
        };
        let oldest = self
            .switching
            .pending
            .iter_mut()
            .find(|pending| pending.source == session);
        match oldest {
            Some(pending) if pending.held.is_none() && !pending.unanswered => {
                pending.held = Some(std::mem::take(&mut self.draft));
            }
            Some(_) | None => {
                self.refuse_while_switching();
            }
        }
    }

    /// The command `id` made the session `new`: the line sending its held
    /// message there as the first prompt, if it held one.
    pub(super) fn switch_done(&mut self, id: &str, new: &SessionId) -> Option<String> {
        let held = self.switching.take(id)?.held?;
        Some(self.first_prompt(new, held))
    }

    /// The command `id` ended with no switch: its held message goes back
    /// in the box.
    pub(super) fn switch_failed(&mut self, id: &str) {
        if let Some(held) = self.switching.take(id).and_then(|pending| pending.held) {
            self.give_back(held);
        }
    }

    /// The resent command `id` was refused `duplicate_command`. The terminal
    /// may still switch, so the wait stays; a held message goes back in the
    /// box, as the answer that would send it may never come.
    pub(super) fn switch_unanswered(&mut self, id: &str) {
        let Some(pending) = self
            .switching
            .pending
            .iter_mut()
            .find(|pending| pending.id == id)
        else {
            return;
        };
        pending.unanswered = true;
        if let Some(held) = pending.held.take() {
            self.return_unsent(
                held,
                "The move may not answer, so your message was not sent.",
            );
        }
    }

    /// `session` left: a wait whose answer may never come ends.
    pub(super) fn switch_source_left(&mut self, session: &SessionId) {
        let mut forks = Vec::new();
        self.switching.pending.retain(|pending| {
            let ends = pending.unanswered && pending.source == *session;
            if ends && pending.switch == Switch::Fork {
                forks.push(pending.id.clone());
            }
            !ends
        });
        // Its tag would keep every later `/fork` from going out.
        for id in forks {
            self.outbox.settled(&id);
            self.outbox.answered(&id);
        }
    }

    /// The command `id` answered after the person left its session, so the
    /// terminal does not follow it: its held message goes back in the box.
    pub(super) fn switch_abandoned(&mut self, id: &str) {
        let Some(held) = self.switching.take(id).and_then(|pending| pending.held) else {
            return;
        };
        self.return_unsent(held, "You left the session before your message was sent.");
    }

    /// The connection ended: every held message goes back in the box, to
    /// be sent only by a new Enter. A fork or a move is resent on
    /// reconnect, so its wait stays; `/clear`'s `start` is not resent, so
    /// its wait ends.
    pub(super) fn switch_link_lost(&mut self) {
        let held: Vec<Draft> = self
            .switching
            .pending
            .iter_mut()
            .filter_map(|pending| pending.held.take())
            .collect();
        self.switching
            .pending
            .retain(|pending| pending.switch != Switch::Clear);
        for draft in held {
            self.return_unsent(draft, LINK_LOST);
        }
    }

    /// Gives a held message back, saying `why` it was not sent.
    pub(super) fn return_unsent(&mut self, held: Draft, why: &str) {
        self.give_back(held);
        self.push_notice(
            ErrorCode::Other("message_not_sent".to_owned()),
            format!("{why} It is back in the input box."),
        );
    }

    /// Puts a held message back ahead of anything typed since. A selected
    /// queued steering row gives the box back to the person's text first.
    pub(super) fn give_back(&mut self, held: Draft) {
        self.steering.clear(&mut self.draft);
        self.draft.put_ahead(held);
    }
}

#[cfg(test)]
#[path = "switching_tests.rs"]
mod tests;
