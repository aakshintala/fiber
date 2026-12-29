//! `/clear`'s pending start and close lifecycle (`docs/tui.md`, "Clearing").

use contract::ErrorCode;
use contract::commands::hub::{HubCommand, Start};
use contract::{CommandId, SessionId};

use super::switching::Switch;
use super::{App, Effect, Kind, Sent, hub_line, session_line};
use crate::input::Draft;
use contract::commands::{CloseArgs, Command, SubscribeLevel};

/// A `/clear` start waiting for its answer: the cleared session, the
/// credential its args named, and whether its close goes with `now`.
/// The outbox `ClearStart` tag is the sole record of the start's id.
#[derive(Debug, Clone)]
struct ClearPending {
    /// The session to close after the start is accepted.
    old: SessionId,
    /// The credential state the start carries.
    credential: Option<Option<String>>,
    /// Whether the close drops a wait.
    now: bool,
}

/// The `/clear` start and close correlations. The outbox tags are the
/// sole record of the waiting ids: `ClearStart` for the start,
/// `ClearClose` for the close.
#[derive(Debug, Default)]
pub(super) struct Clear {
    /// The start awaiting its answer.
    pending: Option<ClearPending>,
    /// What a `start` lost with the connection was built from: a `/clear`
    /// before the reopened session replays it again.
    lost: Option<Lost>,
}

/// The session a lost clear `start` left on screen, with its status and
/// credential state.
#[derive(Debug)]
struct Lost {
    old: SessionId,
    status: contract::events::SessionStatus,
    credential: Option<Option<String>>,
}

impl App {
    /// `/clear`: starts a fresh session in the attached session's
    /// workspace, in place. The `start` carries the old session's model,
    /// its thinking level when it has one, its credential label, and the
    /// terminal's effective reviewer mode explicitly; the screen switches
    /// only once the hub answers with a `session_id`, and the old session
    /// is sent `close` only then. The phase stays attached to the old
    /// session until that answer.
    pub(super) fn clear(&mut self) -> Effect {
        if self.clear.pending.is_some() {
            self.draft.clear();
            return Effect::None;
        }
        let Some((session, _)) = self.command_session() else {
            return Effect::None;
        };
        // With no status folded yet the terminal names nothing: keep
        // the draft for the retry once the first status lands.
        let lost = self.clear.lost.as_ref().filter(|lost| lost.old == session);
        let folded = self.panel_state.status();
        let Some(status) = folded.or(lost.map(|lost| &lost.status)).cloned() else {
            return Effect::None;
        };
        // A wait holds the polite close: ask first, in the overlay, and
        // send nothing yet.
        if let Some((name, waiting)) = self.clear_wait(&session) {
            return self.open_clear(session, name, waiting);
        }
        self.clear_send(status, session, false)
    }

    /// The wait holding `session`, if it waits on one: its title and
    /// kind.
    fn clear_wait(&self, session: &SessionId) -> Option<(String, String)> {
        let row = self.home.sessions.row(session)?;
        let waiting = row.waiting.as_ref()?;
        let kind = waiting.split(':').next()?.to_owned();
        Some((crate::home::title(row), kind))
    }

    /// Sends the clear `start` for `old` from `status`: `now` stages
    /// whether its `close` drops the wait. The pending draft is empty,
    /// so no first prompt goes out.
    pub(super) fn clear_send(
        &mut self,
        status: contract::events::SessionStatus,
        old: SessionId,
        now: bool,
    ) -> Effect {
        if self.clear.pending.is_some() {
            return Effect::None;
        }
        // A message waiting on the account switch is for this session: it
        // goes first.
        if self.credential_holds_message() {
            self.notice_not_sent("the account switch is still pending");
            return Effect::None;
        }
        let switch = self.flush_credential_ask(&old);
        let mut overrides = Vec::new();
        if let Some(thinking) = status.thinking.as_deref() {
            overrides.push(format!(
                "{}={thinking}",
                super::model_picker::canonical_thinking_key(&status.model)
            ));
        }
        let credential = self
            .panel_state
            .clear_credential()
            .map(|credential| credential.map(str::to_owned))
            .or_else(|| {
                let lost = self.clear.lost.take().filter(|lost| lost.old == old);
                lost.and_then(|lost| lost.credential)
            });
        if let Some(Some(label)) = credential.as_ref() {
            let provider = status.model.split('/').next().unwrap_or(&status.model);
            overrides.push(format!("providers.\"{provider}\".credential={label}"));
        }
        overrides.push(format!(
            "reviewer.enabled={}",
            self.home.launch.reviewer_enabled
        ));
        let start = Start {
            model: Some(status.model),
            overrides: (!overrides.is_empty()).then_some(overrides),
            worktree: Some(false),
            continues: self.panel_state.worktree().then(|| old.clone()),
            ..Start::new(status.workspace)
        };
        let id = support::mint("c_");
        self.panel_state
            .note_start(&serde_json::to_value(&start).unwrap_or(serde_json::Value::Null));
        let sent = Sent {
            line: hub_line(&CommandId(id.clone()), HubCommand::Start(start)),
            id: CommandId(id.clone()),
        };
        self.draft.clear();
        let effect = match self.outbox.send(
            id.clone(),
            Kind::Start,
            crate::input::Draft::default(),
            sent.line.clone(),
        ) {
            Some(_) => Effect::SendTracked(switch.into_iter().chain([sent]).collect()),
            None => switch.map_or(Effect::None, |switch| Effect::SendTracked(vec![switch])),
        };
        self.outbox.wait(&id, super::outbox::Waiting::ClearStart);
        self.switch_sent(&id, old.clone(), Switch::Clear);
        self.clear.pending = Some(ClearPending {
            old,
            credential,
            now,
        });
        effect
    }

    /// Accepts the matching clear start and sends its follow-up commands.
    /// Another start's answer leaves the clear pending untouched.
    pub(super) fn clear_start_accepted(
        &mut self,
        id: &str,
        session: SessionId,
    ) -> Option<Vec<String>> {
        let waiting = self.outbox.waiting(id);
        let pending = self
            .clear
            .pending
            .take_if(|_| waiting == Some(super::outbox::Waiting::ClearStart))?;
        self.outbox.settled(id);
        let mut lines = self.clear_started(pending, session.clone());
        lines.extend(self.switch_done(id, &session));
        Some(lines)
    }

    /// A clear `start` was accepted: the old session's rail number moves
    /// to the new id before any later row folds, the screen clears to an
    /// empty conversation, and the old session is sent `close` only now.
    /// The pending draft is empty, so no first prompt goes out.
    fn clear_started(&mut self, pending: ClearPending, session: SessionId) -> Vec<String> {
        self.model_picker.start_model = None;
        self.rail_state
            .replace(pending.old.clone(), session.clone());
        self.panel_state.reset();
        self.panel_state.carry_clear_credential(pending.credential);
        self.attached_screen_mut().clear();
        self.attach(session.clone());
        let id = support::mint("c_");
        let close = session_line(
            &contract::CommandId(id.clone()),
            &pending.old,
            Command::Close(CloseArgs { now: pending.now }),
        );
        self.outbox
            .insert(id.clone(), Kind::Command, Draft::default());
        self.outbox.wait(&id, super::outbox::Waiting::ClearClose);
        vec![
            self.subscribe(&session, SubscribeLevel::Full),
            self.ask_commands(&session),
            close,
        ]
    }

    /// Forgets a clear `close` once the hub answers it, whatever the
    /// answer says: the notice already names a refusal, and an accept
    /// needs no mark.
    pub(super) fn clear_close_settled(&mut self, id: &str) {
        if self.outbox.waiting(id) == Some(super::outbox::Waiting::ClearClose) {
            self.outbox.settled(id);
        }
    }

    /// A refused clear `start`: one notice with its code and message,
    /// the phase staying attached to the old session, its draft
    /// untouched, and no `close` sent. True when `id` was the clear
    /// `start`.
    pub(super) fn clear_rejected(&mut self, id: &str, code: ErrorCode, message: &str) -> bool {
        if !self.settle_clear_start(id) {
            return false;
        }
        self.notices.push(code, message.to_owned());
        true
    }

    /// A clear line lost before it was written. A lost `start` drops
    /// its intent, the phase staying attached to the old session for
    /// the retry; a lost `close` keeps the old session running, named
    /// by one notice. True when `id` was either.
    pub(super) fn clear_lost(&mut self, id: &str) -> bool {
        if self.settle_clear_start(id) {
            return true;
        }
        if self.outbox.waiting(id) == Some(super::outbox::Waiting::ClearClose) {
            self.outbox.settled(id);
            self.notices.push(
                ErrorCode::ConnectionFailed,
                "The link to the old session was lost before its `close` went out.".to_owned(),
            );
            return true;
        }
        false
    }

    /// The connection ended: a written clear `start` is a hub command, not
    /// resent, so it settles as unanswered. One never written settles with
    /// its failed write instead.
    pub(super) fn clear_link_lost(&mut self) {
        let written = self
            .outbox
            .tags()
            .find(|(id, owner)| {
                **owner == super::outbox::Waiting::ClearStart && self.outbox.start_written(id)
            })
            .map(|(id, _)| id.to_owned());
        let Some(id) = written else {
            return;
        };
        self.clear.lost = self.clear.pending.as_ref().and_then(|pending| {
            Some(Lost {
                old: pending.old.clone(),
                status: self.panel_state.status()?.clone(),
                credential: pending.credential.clone(),
            })
        });
        if self.settle_clear_start(&id) {
            self.notice_unanswered();
        }
    }

    /// Settles the clear-staged start without its refusal notice when
    /// the hooks offer takes ownership of that refusal.
    pub(super) fn settle_clear_hooks_start(&mut self, id: &str) -> bool {
        self.settle_clear_start(id)
    }

    /// Removes the matching pending clear start and its outbox entry.
    fn settle_clear_start(&mut self, id: &str) -> bool {
        let waiting = self.outbox.waiting(id);
        let Some(_) = self
            .clear
            .pending
            .take_if(|_| waiting == Some(super::outbox::Waiting::ClearStart))
        else {
            return false;
        };
        self.outbox.answered(id);
        self.outbox.settled(id);
        self.switch_failed(id);
        true
    }

    /// Resends the pending clear start under `retry_id` once the hooks
    /// offer takes ownership of the refusal: the refused tag settles and
    /// the retry tag waits. True when `refused_id` was the pending clear.
    pub(super) fn retry_clear_start(&mut self, refused_id: &str, retry_id: String) -> bool {
        if self.outbox.waiting(refused_id) != Some(super::outbox::Waiting::ClearStart) {
            return false;
        }
        if self.clear.pending.is_none() {
            return false;
        }
        self.outbox.settled(refused_id);
        self.outbox
            .wait(&retry_id, super::outbox::Waiting::ClearStart);
        self.switch_retried(refused_id, &retry_id);
        true
    }
}

#[cfg(test)]
#[path = "clear_tests.rs"]
mod tests;
