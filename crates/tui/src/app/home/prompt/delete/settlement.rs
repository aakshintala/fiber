//! Settlement of the confirmed `/delete` answer: remove confirmed rows,
//! preserve the Hub's refusal context, and keep stop outcomes truthful.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::app::App;
use contract::ErrorCode;
use contract::SessionId;

use super::{
    State, discovery_generation, final_generation, refusal, refusal_code, stop_generation,
};

impl App {
    /// Settles the command's exact-set delete: accepted removes every
    /// confirmed row; a refusal is formatted by its stable code and never
    /// retries. `None` when the answer is not this command's exact ask.
    pub(super) fn delete_command_delete_answer(
        &mut self,
        accepted: bool,
        payload: &Map<String, Value>,
    ) -> Option<Vec<String>> {
        let (target, sessions, captured_name) = self.delete_deleting_sets()?;
        if accepted {
            let project = self.delete_target_project(&target);
            for session in &sessions {
                self.home.sessions.remove(session);
            }
            // The refill cruises the fold: each id rides paired, so a
            // failed write settles by the carried id.
            let lines = self
                .ask_recent_first(project.as_deref())
                .into_iter()
                .map(|sent| self.outbox.fold_line(sent))
                .collect();
            self.delete_command_finish(false);
            self.go_home();
            return Some(lines);
        }

        let code = refusal_code(payload);
        let message = refusal(payload);
        if code == ErrorCode::SessionHeld {
            // An invalid or missing `held` array names nothing new: the
            // notice keeps the name captured when the question opened, so
            // a rename in between never changes it.
            let display = match held_refusal_parts(payload, &sessions) {
                Some((first, more)) => {
                    let name = self
                        .home
                        .sessions
                        .row(&first)
                        .map(crate::home::title)
                        .unwrap_or(captured_name);
                    (name, more)
                }
                None => (captured_name, 0),
            };
            let (display, more) = display;
            let notice = if more == 0 {
                format!("Not deleted: {display} is running again. Nothing was deleted.")
            } else {
                format!(
                    "Not deleted: {display} is running again and {more} more. Nothing was deleted."
                )
            };
            self.delete_command_finish(false);
            self.notices.push(ErrorCode::SessionHeld, notice);
            return Some(Vec::new());
        }
        if code == ErrorCode::StaleRequest {
            let project = self.delete_target_project(&target);
            let lines = self
                .ask_recent_first(project.as_deref())
                .into_iter()
                .map(|sent| self.outbox.fold_line(sent))
                .collect();
            self.delete_command_finish(false);
            self.notices
                .push(code, format!("{message} The sessions remain stopped."));
            self.go_home();
            return Some(lines);
        }

        let project = self.delete_target_project(&target);
        let lines = self
            .ask_recent_first(project.as_deref())
            .into_iter()
            .map(|sent| self.outbox.fold_line(sent))
            .collect();
        self.delete_command_finish(true);
        self.notices.push(code, format!("Delete failed: {message}"));
        self.go_home();
        Some(lines)
    }

    /// Settles a sent slash delete on reconnect. The exact ask is
    /// removed before generic row-delete settlement can see it.
    pub(in crate::app::home::prompt) fn delete_command_disconnected(&mut self) {
        let deleting = matches!(
            self.home.questions.delete_command.state,
            State::Deleting { .. }
        );
        if deleting {
            for command in self.delete_tag_ids(final_generation) {
                self.take_ask(&command);
            }
            self.delete_command_delete_unknown();
            return;
        }
        self.delete_command_discovery_lost();
    }

    /// Settles a discovery whose link ended before the preview arrived.
    fn delete_command_discovery_lost(&mut self) {
        if !matches!(
            self.home.questions.delete_command.state,
            State::Discovering { .. }
        ) {
            return;
        }
        let commands = self.delete_tag_ids(discovery_generation);
        self.home.questions.delete_command.state = State::Idle;
        for command in commands {
            self.outbox.settled(&command);
        }
        self.notices.push(
            ErrorCode::IoFailed,
            "Not deleted: the hub link dropped during the preview. Nothing was deleted.".to_owned(),
        );
    }

    /// Settles a pending discovery or stopping sequence immediately
    /// when the live hub link drops. Waiting rows are not evidence of
    /// exit; already-left rows remain excluded from resume lines.
    pub(in crate::app) fn delete_command_link_lost(&mut self) {
        if matches!(
            self.home.questions.delete_command.state,
            State::Discovering { .. }
        ) {
            self.delete_command_discovery_lost();
            return;
        }
        let waiting = match &self.home.questions.delete_command.state {
            State::Stopping { waiting, name, .. } => Some((waiting.clone(), name.clone())),
            State::Idle | State::Asked { .. } | State::Deleting { .. } => None,
            State::Discovering { .. } => None,
        };
        let Some((waiting, fallback)) = waiting else {
            return;
        };
        self.outbox
            .settle_where(|waiting| matches!(waiting, crate::app::Waiting::DeleteStop { .. }));
        let display = waiting
            .first()
            .and_then(|id| self.home.sessions.row(id).map(crate::home::title))
            .unwrap_or(fallback);
        let more = waiting.len().saturating_sub(1);
        let notice = if more == 0 {
            format!(
                "Not deleted: the hub link dropped before {display} stopped. Nothing was deleted."
            )
        } else {
            format!(
                "Not deleted: the hub link dropped before {display} and {more} more stopped. Nothing was deleted."
            )
        };
        self.delete_command_finish(true);
        self.notices.push(ErrorCode::IoFailed, notice);
    }

    /// Settles only this command's exact unsent delete ask, or an unsent
    /// close among `stops`, the command's stop ids read before the unsent
    /// closes' tags settled. An ambiguous delete write is never retried.
    pub(in crate::app::home::prompt) fn delete_command_unsent(
        &mut self,
        unsent: &[String],
        stops: &[String],
    ) {
        let deleting = matches!(
            self.home.questions.delete_command.state,
            State::Deleting { .. }
        );
        let deletes = self.delete_tag_ids(final_generation);
        if deleting && let Some(command) = deletes.iter().find(|command| unsent.contains(command)) {
            self.take_ask(command);
            self.delete_command_delete_unknown();
            return;
        }
        if stops.iter().any(|close| unsent.contains(close)) {
            self.delete_command_link_lost();
        }
    }

    /// The stopping command's close command ids, while stops are out.
    pub(in crate::app::home::prompt) fn delete_waiting_close_ids(&self) -> Option<Vec<String>> {
        let home = &self.home;
        match &home.questions.delete_command.state {
            State::Stopping { .. } => Some(self.delete_tag_ids(stop_generation)),
            State::Idle
            | State::Discovering { .. }
            | State::Asked { .. }
            | State::Deleting { .. } => None,
        }
    }

    /// The target's project, for the `recent` refresh after its rows go.
    fn delete_target_project(&self, target: &SessionId) -> Option<String> {
        self.home
            .sessions
            .row(target)
            .map(|row| row.project.clone())
    }

    /// The delete's answer never arrived after its stops completed: the
    /// stop evidence stands but nothing confirms the removal.
    pub(super) fn delete_command_delete_unknown(&mut self) {
        self.delete_command_finish(false);
        self.notices
            .push(ErrorCode::Indeterminate, "Delete status unknown".to_owned());
    }
}

/// The refused delete's first busy id and how many more follow. The
/// structured `held` field is trusted only as a complete, valid unique
/// subset of the confirmed set; otherwise `None`, and the caller falls
/// back to the name captured when the question opened.
fn held_refusal_parts(
    payload: &Map<String, Value>,
    sessions: &[SessionId],
) -> Option<(SessionId, usize)> {
    let held = payload.get("held").and_then(Value::as_array)?;
    let allowed: BTreeSet<&str> = sessions.iter().map(|session| session.0.as_str()).collect();
    if held.is_empty() {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut ids = Vec::with_capacity(held.len());
    for value in held {
        let id = value.as_str().filter(|id| SessionId::parse(id).is_ok())?;
        if !seen.insert(id) || !allowed.contains(id) {
            return None;
        }
        ids.push(id);
    }
    ids.first()
        .map(|first| (SessionId((*first).to_owned()), ids.len() - 1))
}
