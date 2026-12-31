//! The dropped connection (`docs/tui.md`, "A dropped connection"): the
//! backoff between attempts, the banner that counts them, which failure
//! says so in a notice, and what a new connection sends again.
//!
//! Session commands written with no answer are resent with the same id
//! (`docs/invocation.md`, "The command line"). Hub commands are not resent:
//! the hub keeps no ids, so a resent `start` could start a second session.
//! They settle as unanswered.

use std::collections::HashSet;
use std::time::Duration;

use contract::ErrorCode;
use contract::{CommandId, SessionId};
use serde_json::Value;

use super::{App, Link, Phase, Sent, Waiting, hub_line};
use crate::input::Draft;
use contract::commands::SubscribeLevel;
use contract::commands::hub::{HubCommand, SessionsArgs};

/// The delay after the first failure; each later one doubles it.
const FIRST: Duration = Duration::from_millis(500);

/// The longest delay between attempts.
const CAP: Duration = Duration::from_secs(30);

/// What a hub command with no answer when the connection dropped settles
/// with.
pub(super) const UNANSWERED: &str = "No answer before the connection was lost.";

/// The connection's history since the hub was last reached.
#[derive(Debug, Default)]
pub(crate) struct Reconnect {
    /// Failed connects and ended connections since the hub was last
    /// reached.
    failures: u32,
    /// The hub was reached once in this run.
    was_up: bool,
    /// `sessions` is due on the next outgoing after a reconnect.
    sessions_due: bool,
    /// Sessions with a `session_status` after `sessions` was sent: their
    /// rows stay even when the answer omits them.
    fresh: HashSet<SessionId>,
    /// The attached session's final process line arrived before disconnect.
    stopped: bool,
    /// One prompt already requested a connection attempt after the stop.
    prompt_requested: bool,
    /// The loop has not yet granted the prompt's immediate retry permit.
    prompt_resume_pending: bool,
    /// The session and draft Enter asked to send while stopped: the
    /// reconnect sends the draft if both still match.
    owed: Option<(SessionId, Draft)>,
}

impl App {
    /// Records the attached session's final process line before the hub
    /// disconnects.
    pub(super) fn note_stopped(&mut self) {
        self.reconnect.stopped = true;
        self.reconnect.owed = None;
        self.reconnect.prompt_requested = false;
        self.reconnect.prompt_resume_pending = false;
    }

    /// The attached session started a process again: its last exit no
    /// longer stops this terminal.
    pub(super) fn note_started(&mut self) {
        self.reconnect.stopped = false;
        self.reconnect.prompt_requested = false;
        self.reconnect.prompt_resume_pending = false;
    }

    /// Enter on a prompt after an explicit stop: the reconnect owes the
    /// draft a send, and the first such Enter grants an immediate
    /// connection attempt.
    pub(super) fn request_stopped_resume(&mut self) {
        if !self.reconnect.stopped {
            return;
        }
        self.reconnect.owed = self
            .session()
            .map(|session| (session.clone(), self.draft.clone()));
        if !self.reconnect.prompt_requested {
            self.reconnect.prompt_requested = true;
            self.reconnect.prompt_resume_pending = true;
        }
    }

    /// Takes the pending reconnect intent for the event loop to turn into
    /// one retry permit.
    pub(crate) fn take_stopped_resume_request(&mut self) -> bool {
        std::mem::take(&mut self.reconnect.prompt_resume_pending)
    }

    /// One more failure: the delay before the next attempt, doubling from
    /// half a second to at most thirty. A hub refused for its schema is
    /// never tried again.
    pub(crate) fn next_retry(&mut self) -> Option<Duration> {
        if self.outbox.link == Link::Refused {
            return None;
        }
        if self.reconnect.stopped {
            self.reconnect.owed = None;
            self.reconnect.prompt_requested = false;
            self.reconnect.prompt_resume_pending = false;
            return None;
        }
        // The retry count changes the connection banner's row content.
        self.chrome.invalidate_placement();
        self.reconnect.failures = self.reconnect.failures.saturating_add(1);
        let shift = self.reconnect.failures.saturating_sub(1);
        let factor = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
        Some(FIRST.saturating_mul(factor).min(CAP))
    }

    /// The banner in the working line's place while the terminal
    /// reconnects. Before the hub was first reached, the first connect was
    /// attempt 1, so the first retry is attempt 2.
    pub(crate) fn banner(&self) -> Option<String> {
        if self.outbox.link != Link::Down {
            return None;
        }
        if self.reconnect.stopped {
            return Some("Fiber was stopped · send a prompt to start it again".to_owned());
        }
        let failures = self.reconnect.failures;
        (failures >= 1).then(|| {
            let attempt = failures.saturating_add(u32::from(!self.reconnect.was_up));
            format!("Connection lost · reconnecting (attempt {attempt})…")
        })
    }

    /// Says a hub command the dropped connection left unanswered is not sent
    /// again. Its own code keeps the notice past the reconnect, which clears
    /// the connection's.
    pub(super) fn notice_unanswered(&mut self) {
        self.push_notice(
            ErrorCode::Other("unanswered".to_owned()),
            UNANSWERED.to_owned(),
        );
    }

    /// A session refused command `id`: a `duplicate_command` is a resent
    /// copy of one the session already holds, so the entry closes with no
    /// notice; a refusal for a choice from a dropped session stays
    /// silent with it; any other refusal returns its draft. `waiting` is
    /// the answer's captured owner: a model refusal routes by tag and
    /// settles in `rejected_session`; any other refusal reports through
    /// the generic path.
    pub(super) fn refused(
        &mut self,
        id: &str,
        code: &ErrorCode,
        message: String,
        waiting: Option<Waiting>,
    ) {
        if *code == ErrorCode::DuplicateCommand {
            self.outbox.answered(id);
            // A resent copy the session already holds drops the waits
            // its first answer waits on, but keeps the send's pending
            // notice: the held copy may still apply, so its claim
            // stands. `model_picker_rejected` would dismiss it.
            self.model_picker.awaiting.remove(id);
            self.model_picker.only_pending.remove(id);
            self.model_picker.sent.remove(id);
        } else if waiting == Some(Waiting::Model) {
            let session = self.session().cloned();
            self.rejected_session(id, code.clone(), message, session, waiting);
        } else {
            self.rejected(id, code.clone(), message);
        }
    }

    /// The hub answered `hub_hello`: the count starts again.
    pub(super) fn hub_reached(&mut self) {
        // Clearing reconnect failures removes the banner from the working line.
        self.chrome.invalidate_placement();
        self.reconnect.failures = 0;
        self.reconnect.stopped = false;
        self.reconnect.prompt_requested = false;
        self.reconnect.prompt_resume_pending = false;
    }

    /// A `hub_hello` this terminal reads. After a dropped connection, the
    /// lines a new connection needs: a `start` with no answer returns to
    /// the draft, home's state for the old connection resets, the attached
    /// session opens again with the draft kept, and each kept command goes
    /// out again in its order, after a `summary` subscribe for a session
    /// not on screen. A draft Enter sent after an explicit stop goes out
    /// last, unless it or the session on screen changed since. Home's
    /// feed and `recent` follow from `on_line`.
    /// The link is not up yet when this runs: a second `hub_hello` on a
    /// live connection reopens nothing.
    pub(super) fn reconnected(&mut self) -> Vec<String> {
        let again = self.reconnect.was_up && !self.outbox.is_up();
        let owed = self.reconnect.owed.take();
        self.hub_reached();
        self.reconnect.was_up = true;
        if !again {
            return Vec::new();
        }
        // The connection is back: both connection texts ended with it,
        // while a search the drop interrupted still waits on the bar or
        // a rescan.
        self.notices.clear_code_except(
            ErrorCode::ConnectionFailed,
            &super::find::search_incomplete_text(),
        );
        if let Phase::Pending { command_id } = &self.phase {
            let id = command_id.clone();
            self.rejected(&id, ErrorCode::ConnectionFailed, UNANSWERED.to_owned());
        }
        self.home_reset();
        let mut lines = Vec::new();
        let attached = self.session().cloned();
        if let Some(session) = &attached {
            let draft = std::mem::take(&mut self.draft);
            lines.extend(self.open_session(session.clone(), None, None, true));
            self.draft = draft;
        }
        let mut subscribed: Vec<SessionId> = Vec::new();
        for (session, line) in self.outbox.reconnect_lines() {
            if attached.as_ref() != Some(&session) && !subscribed.contains(&session) {
                lines.push(self.subscribe(&session, SubscribeLevel::Summary));
                subscribed.push(session);
            }
            lines.push(line);
        }
        if let Some((session, asked)) = owed
            && attached.as_ref() == Some(&session)
            && self.draft.same_content(&asked)
        {
            let draft = std::mem::take(&mut self.draft);
            lines.push(self.first_prompt(&session, draft));
        }
        self.reconnect.sessions_due = true;
        lines
    }

    /// The `sessions` snapshot due after a reconnect, once per reconnect
    /// and after `feed`: `home_outgoing` already sent `feed` and `recent`
    /// on this `on_line` tail, so this runs after it. Nothing on the first
    /// connection.
    pub(super) fn sessions_outgoing(&mut self) -> Vec<Sent> {
        if !self.reconnect.sessions_due {
            return Vec::new();
        }
        self.reconnect.sessions_due = false;
        let id = CommandId(support::mint("c_"));
        self.outbox.wait(&id.0, super::outbox::Waiting::Sessions);
        self.reconnect.fresh.clear();
        vec![Sent {
            line: hub_line(
                &id,
                HubCommand::Sessions(SessionsArgs {
                    project: None,
                    active: None,
                    archived: None,
                }),
            ),
            id,
        }]
    }

    /// A `session_status` folded into the rows: after `sessions` was sent,
    /// its session stays even when the answer omits it.
    pub(super) fn note_feed(&mut self, session: &SessionId) {
        if self.outbox.waiting_any(&super::outbox::Waiting::Sessions) {
            self.reconnect.fresh.insert(session.clone());
        }
    }

    /// The link dropped: the waiting `sessions` answer, if any, is gone,
    /// so one arriving before the next `hub_hello` matches nothing and
    /// drops no rows.
    pub(super) fn sessions_dropped(&mut self) {
        self.outbox.forget(&super::outbox::Waiting::Sessions);
        self.reconnect.fresh.clear();
    }

    /// The `sessions` answer for the waiting id: drop every live row
    /// its running set omits, except one with a feed line after
    /// `sessions` was sent, and take the wait off. The router matches
    /// `Waiting::Sessions` before calling, so a stale id never reaches
    /// here.
    pub(super) fn sessions_accepted(&mut self, id: &str, result: &Value) {
        self.outbox.settled(id);
        let running: HashSet<SessionId> = result
            .get("live")
            .and_then(Value::as_array)
            .map(|live| {
                live.iter()
                    .filter_map(|entry| entry.get("session_id").and_then(Value::as_str))
                    .map(|entry| SessionId(entry.to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        let stale: Vec<SessionId> = self
            .home
            .sessions
            .live()
            .iter()
            .map(|row| row.id.clone())
            .filter(|session| !running.contains(session))
            .filter(|session| !self.reconnect.fresh.contains(session))
            .collect();
        for session in stale {
            self.home.sessions.remove(&session);
        }
        self.reconnect.fresh.clear();
    }

    /// A rejected `sessions` for the waiting id: take the wait off and
    /// keep the rows. The router matches `Waiting::Sessions` before
    /// calling.
    pub(super) fn sessions_rejected(&mut self, id: &str) {
        self.outbox.settled(id);
        self.reconnect.fresh.clear();
    }

    /// Whether a failed connect says so in a notice: only the first of a
    /// run of failures does, and the banner counts the rest.
    pub(super) fn notice_due(&self) -> bool {
        self.reconnect.failures == 0
    }
}

#[cfg(test)]
#[path = "reconnect_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "reconcile_tests.rs"]
mod reconcile_tests;
