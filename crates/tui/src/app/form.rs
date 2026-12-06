//! Answering and declining the request the panel shows (`docs/tui.md`,
//! "Approvals and questions", "A question form").

use contract::Envelope;
use contract::events::{CommandAccepted, CommandRejected};

use super::{App, Effect, Kind, read, session_line};
use crate::approvals::form::Spot;
use crate::approvals::{PanelKey, Queue};
use crate::input::Draft;
use contract::commands::Command;

impl App {
    /// Sends the shown request's answer. With the link down nothing goes
    /// out and the request stays.
    pub(super) fn answer(&mut self) -> Effect {
        self.reply(Queue::answer)
    }

    /// Declines the shown form with `reply` `declined` (`docs/tui.md`, "A
    /// question form"). With the link down nothing goes out and the form
    /// stays.
    pub(super) fn decline(&mut self) -> Effect {
        self.reply(Queue::decline)
    }

    /// A click on the shown form's `spot` (`docs/tui.md`, "A question
    /// form"): it answers or declines as the key it stands for does.
    pub(super) fn form_click(&mut self, spot: Spot) -> Effect {
        match self.queue.click(spot) {
            Some(PanelKey::Answer) => self.answer(),
            Some(PanelKey::Decline) => self.decline(),
            Some(PanelKey::Handled) | None => Effect::None,
        }
    }

    /// Sends the `reply` line `make` builds for the shown request under a
    /// new command id, pending until the hub answers it.
    fn reply(&mut self, make: fn(&mut Queue, &str) -> Option<String>) -> Effect {
        if !self.outbox.is_up() {
            return Effect::None;
        }
        let id = support::mint("c_");
        let Some(line) = make(&mut self.queue, &id) else {
            return Effect::None;
        };
        self.outbox.wait(&id, super::Waiting::Reply);
        self.outbox
            .pending
            .insert(id, (Kind::Reply, Draft::default()));
        Effect::Send(vec![line])
    }

    /// A `reply`'s acknowledgement, from any session, whether or not it is
    /// on screen: a rejection puts its request back with a notice; an
    /// accepted decline returns the `cancel` that ends its session's turn
    /// (`docs/tui.md`, "A question form"). Nothing for any other line.
    pub(super) fn reply_ack(&mut self, envelope: &Envelope) -> Vec<String> {
        let (id, rejection) = match envelope.kind().section() {
            contract::events::Section::ProcessBoundary(_) => return Vec::new(),
            contract::events::Section::SessionAndTurn(_) => return Vec::new(),
            contract::events::Section::Actions(_) => return Vec::new(),
            contract::events::Section::Approval(_) => return Vec::new(),
            contract::events::Section::Interactions(_) => return Vec::new(),
            contract::events::Section::RepositoryCode(_) => return Vec::new(),
            contract::events::Section::UsageAndNotices(_) => return Vec::new(),
            contract::events::Section::Preamble(_) => return Vec::new(),
            contract::events::Section::OpeningMessage(_) => return Vec::new(),
            contract::events::Section::Compaction(_) => return Vec::new(),
            contract::events::Section::McpServers(_) => return Vec::new(),
            contract::events::Section::Extensions(_) => return Vec::new(),
            contract::events::Section::Jobs(_) => return Vec::new(),
            contract::events::Section::CommandAcknowledgements(kind) => match kind {
                contract::events::CommandAcknowledgement::CommandAccepted => {
                    let Some(accepted) = read!(envelope, CommandAccepted) else {
                        return Vec::new();
                    };
                    (accepted.command_id.0, None)
                }
                contract::events::CommandAcknowledgement::CommandRejected => {
                    let Some((Some(id), code, message)) = read!(envelope, CommandRejected)
                        .map(|rejected| (rejected.command_id, rejected.code, rejected.message))
                    else {
                        return Vec::new();
                    };
                    (id.0, Some((code, message)))
                }
            },
            contract::events::Section::Unknown => return Vec::new(),
        };
        if !matches!(self.outbox.pending.get(&id), Some((Kind::Reply, _))) {
            return Vec::new();
        }
        if let Some((code, message)) = rejection {
            self.rejected(&id, code, message);
            self.outbox.settled(&id);
            return Vec::new();
        }
        self.outbox.pending.remove(&id);
        self.outbox.settled(&id);
        let Some(session) = self.queue.declined(&id) else {
            return Vec::new();
        };
        let cancel = support::mint("c_");
        let line = session_line(
            &contract::CommandId(cancel.clone()),
            &session,
            Command::Cancel,
        );
        self.outbox
            .pending
            .insert(cancel, (Kind::Cancel, Draft::default()));
        vec![line]
    }
}

#[cfg(test)]
#[path = "form_tests.rs"]
mod tests;
