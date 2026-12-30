//! Home's subscriptions and the open gate: this connection's level per
//! session, the session opening and the lowering lines reconciliation
//! queued.

use serde_json::Value;

use super::super::outbox::Outbox;
use super::super::{App, Effect, Phase, Waiting, session_line};
use super::{refusal, refusal_code};
use crate::home::Subs;
use crate::keyset::Context;
use contract::ErrorCode;
use contract::SessionId;
use contract::commands::{Command, SubscribeArgs, SubscribeLevel};

/// The refusal of a `subscribe` at the level the connection already holds
/// (`docs/invocation.md`, "What each command does").
const ALREADY_HELD: &str = "This connection is already subscribed at this level.";

/// This connection's subscriptions: the level per session, the session
/// opening and the lowering lines reconciliation queued.
#[derive(Default)]
pub(super) struct Subscriptions {
    /// This connection's accepted level per session. A subscribe waiting
    /// for its answer lives only as its outbox `Subscribe` tag.
    levels: Subs,
    /// The session being opened: lines for it fold into its row and are
    /// dropped until the last subscribe's acknowledgement, which is the
    /// first line at the new level.
    opening: Option<Opening>,
    /// The session attached read only with the hub's missing workspace
    /// path: the hub replays its log instead of resuming it
    /// (`docs/invocation.md`, "Lifecycle"). Set on the `full` accept
    /// carrying the path, cleared by leave, go-home and reset like the
    /// opening state.
    unwritable: Option<(SessionId, String)>,
    /// The session the hub subscribes this connection to at `full` by
    /// itself: one a rewind opened from a `full` attachment, or a closed
    /// one resumed that this connection held at `full`. The open's own
    /// `full` subscribe is then refused for holding it already
    /// (`docs/invocation.md`, "What each command does").
    /// Replaced by the next open, cleared by reset.
    held_full: Option<SessionId>,
    /// The ids of `/fork`'s `full` subscribes waiting for their answer:
    /// the hub may have moved `full` to the fork first, and then refuses
    /// one as already held. Cleared by reset.
    fork_full: Vec<String>,
    /// The closed session being resumed, whose `commands` go out once its
    /// `full` subscribe is accepted: its first stage was refused, so they
    /// never did. Replaced by the next open, cleared by reset.
    commands_owed: Option<SessionId>,
    /// Lowering lines reconciliation queued, sent from `on_line`'s tail.
    outbox: Vec<String>,
}

/// The last `Subscribe` tag out for `session`, in send order: its id and
/// level.
fn last_subscribe<'a>(
    outbox: &'a Outbox,
    session: &SessionId,
) -> Option<(&'a str, SubscribeLevel)> {
    outbox
        .tags()
        .filter_map(|(id, waiting)| {
            if let Waiting::Subscribe {
                session: asked,
                level,
            } = waiting
                && asked == session
            {
                Some((id, *level))
            } else {
                None
            }
        })
        .last()
}

impl Subscriptions {
    /// The level a new subscribe for `session` must differ from: the
    /// last subscribe out for it, else the accepted one.
    pub(super) fn expected(&self, outbox: &Outbox, session: &SessionId) -> Option<SubscribeLevel> {
        last_subscribe(outbox, session)
            .map(|(_, level)| level)
            .or_else(|| self.levels.accepted_level(session))
    }

    /// The accepted level for `session`, excluding any pending subscribe.
    pub(super) fn accepted_level(&self, session: &SessionId) -> Option<SubscribeLevel> {
        self.levels.accepted_level(session)
    }

    /// Records `level` as accepted for `session`.
    pub(super) fn accept(&mut self, session: SessionId, level: SubscribeLevel) {
        self.levels.accept(session, level);
    }

    /// Whether the accepted level for `session` is `full`.
    pub(super) fn full(&self, session: &SessionId) -> bool {
        self.levels.full(session)
    }

    /// Whether a subscribe for `session` waits for its answer.
    pub(super) fn pending(&self, outbox: &Outbox, session: &SessionId) -> bool {
        last_subscribe(outbox, session).is_some()
    }

    /// The id of the last subscribe out for `session` when it asks for
    /// `summary`.
    pub(super) fn pending_summary(&self, outbox: &Outbox, session: &SessionId) -> Option<String> {
        last_subscribe(outbox, session)
            .filter(|(_, level)| *level == SubscribeLevel::Summary)
            .map(|(id, _)| id.to_owned())
    }

    /// Opens the gate for `session`: the first stage's acknowledgement
    /// is `ack` when a first-stage subscribe went out, and `None` when
    /// the connection already holds accepted `summary`, when the raise
    /// is due at once; the caller passes an in-flight `summary`'s id
    /// then. `held` keeps the screen's rows: the tail read is skipped
    /// and the raise goes out after the first frame draws, once the
    /// preview is up. Until the raise's acknowledgement the gate holds.
    pub(super) fn gate(
        &mut self,
        session: SessionId,
        ack: Option<String>,
        held: bool,
        credential: Option<String>,
    ) {
        self.held_full = None;
        self.commands_owed = None;
        self.opening = Some(match ack {
            Some(ack) => Opening::Summary {
                session,
                ack,
                held,
                credential,
            },
            None => Opening::Due { session, held },
        });
    }

    /// Records the raise sent with `id`: the first stage is answered,
    /// so the open moves from due to raised; a read preview moves from
    /// reading to raised and stays gated until the raise is accepted.
    pub(super) fn raise(&mut self, id: String) {
        let session = match self.opening.take() {
            Some(Opening::Due { session, .. }) | Some(Opening::Reading { session }) => session,
            opening => {
                self.opening = opening;
                return;
            }
        };
        self.opening = Some(Opening::Raised { session, ack: id });
    }

    /// Marks the open just gated for `session` as one the hub subscribes
    /// at `full` by itself.
    pub(super) fn note_held_full(&mut self, session: SessionId) {
        self.held_full = Some(session);
    }

    /// Notes `id` as a `/fork`'s `full` subscribe.
    fn note_fork_full(&mut self, id: String) {
        self.fork_full.push(id);
    }

    /// Takes the answered subscribe `id`: whether it was a `/fork`'s.
    fn take_fork_full(&mut self, id: &str) -> bool {
        let found = self.fork_full.iter().position(|held| held == id);
        if let Some(index) = found {
            self.fork_full.remove(index);
        }
        found.is_some()
    }

    /// Whether the refusal answering `id`, sent for `session`, is the
    /// open's `full` subscribe after the hub already holds `full`. The
    /// caller also checks the refusal's exact code and message.
    fn raise_already_held(&self, session: &SessionId, id: &str) -> bool {
        self.held_full.as_ref() == Some(session)
            && matches!(
                &self.opening,
                Some(
                    Opening::Raised {
                        session: opening,
                        ack,
                    } | Opening::Retry {
                        session: opening,
                        ack,
                        ..
                    }
                ) if opening == session && ack == id
            )
    }

    /// The session opening, if any.
    pub(super) fn opening_session(&self) -> Option<SessionId> {
        self.opening
            .as_ref()
            .map(|opening| opening.session().clone())
    }

    /// Moves a due open to the tail read for the attached session: the
    /// read before the raise. A held open reads nothing and stays due;
    /// an open whose session is no longer attached drops. Some with the
    /// session to read when the move happened.
    pub(super) fn tail_due(&mut self, attached: Option<&SessionId>) -> Option<SessionId> {
        let (session, held) = match self.opening.as_ref() {
            Some(Opening::Due { session, held }) => (session.clone(), *held),
            _ => return None,
        };
        if Some(&session) != attached {
            self.opening = None;
            return None;
        }
        if held {
            return None;
        }
        self.opening = Some(Opening::Reading {
            session: session.clone(),
        });
        Some(session)
    }

    /// Clears the old connection's levels and open gate, keeping the
    /// queued lowering lines.
    pub(super) fn reset(&mut self) {
        self.levels = Subs::default();
        self.opening = None;
        self.unwritable = None;
        self.held_full = None;
        self.fork_full.clear();
        self.commands_owed = None;
    }

    /// Records `session` as read only with the hub's missing workspace
    /// path: the conversation shows its replayed log, and the terminal
    /// sends it nothing.
    pub(super) fn set_unwritable(&mut self, session: SessionId, path: String) {
        self.unwritable = Some((session, path));
    }

    /// Clears the read-only mark, as leaving and going home do with the
    /// open gate.
    pub(super) fn clear_unwritable(&mut self) {
        self.unwritable = None;
    }

    /// The missing workspace path when `session` is the read-only one,
    /// else `None`.
    pub(super) fn unwritable(&self, session: &SessionId) -> Option<&str> {
        self.unwritable
            .as_ref()
            .and_then(|(held, path)| (held == session).then_some(path.as_str()))
    }

    /// Takes the lowering lines reconciliation queued.
    pub(super) fn take_outbox(&mut self) -> Vec<String> {
        std::mem::take(&mut self.outbox)
    }

    /// Queues one line for the next outgoing pass, which drains it.
    pub(super) fn queue(&mut self, line: String) {
        self.outbox.push(line);
    }
}

/// A session opening from home: its first `summary`, the raise due after
/// the first frame, the tail read, the `full` raise, the two retries for a
/// level already held, or the `full` retry for a refused first stage. A
/// refusal of any retry fails the open; only the retrying `full`
/// acceptance ends its gate.
enum Opening {
    /// The first-stage `summary` subscribe in flight.
    Summary {
        session: SessionId,
        ack: String,
        held: bool,
        /// The `--credential` label, which a resuming retry carries on.
        credential: Option<String>,
    },
    /// The first stage answered: the `full` raise goes out after the
    /// first frame draws, once the tail read installs the preview.
    Due { session: SessionId, held: bool },
    /// The tail read in flight: the raise goes once it installs.
    Reading { session: SessionId },
    /// The `full` raise in flight.
    Raised { session: SessionId, ack: String },
    /// The `summary` retry in flight after the hub refused the full
    /// subscribe as already held. Its acceptance sends the next full retry.
    HeldRetrySummary { session: SessionId, ack: String },
    /// The `full` retry in flight after the summary retry was accepted.
    HeldRetryFull { session: SessionId, ack: String },
    /// The `full` retry in flight after the first stage was refused
    /// `closing` or with the exact missing-workspace shape. A live
    /// session's accept resumes it; a hub accept must carry the missing
    /// path, or the stored refusal fails the open verbatim.
    Retry {
        session: SessionId,
        ack: String,
        code: ErrorCode,
        message: String,
        held: bool,
    },
}

impl Opening {
    /// The session opening.
    fn session(&self) -> &SessionId {
        match self {
            Self::Summary { session, .. }
            | Self::Due { session, .. }
            | Self::Reading { session }
            | Self::Raised { session, .. }
            | Self::HeldRetrySummary { session, .. }
            | Self::HeldRetryFull { session, .. }
            | Self::Retry { session, .. } => session,
        }
    }
}

/// A `subscribe` line for `session` at `level`, with its id. With
/// `credential`, the label rides on this subscribe only, never as
/// `null`: an absent label leaves the key out.
pub(super) fn subscribe_line(
    session: &SessionId,
    level: SubscribeLevel,
    credential: Option<&str>,
) -> (String, String) {
    let id = support::mint("c_");
    let line = session_line(
        &contract::CommandId(id.clone()),
        session,
        Command::Subscribe(SubscribeArgs {
            level,
            credential: credential.map(str::to_owned),
        }),
    );
    (id, line)
}

impl App {
    /// A `subscribe` line for `session` at `level`, tagged as sent: the
    /// expected level is the last one tagged, so no path sends a
    /// subscribe at the level already held or asked for.
    pub(in crate::app) fn subscribe(
        &mut self,
        session: &SessionId,
        level: SubscribeLevel,
    ) -> String {
        self.subscribe_sent(session, level).line
    }

    /// A `subscribe` line for `session` at `level` with its command id
    /// carried alongside, tagged as sent.
    pub(in crate::app) fn subscribe_sent(
        &mut self,
        session: &SessionId,
        level: SubscribeLevel,
    ) -> super::super::Sent {
        self.subscribe_labelled(session, level, None)
    }

    /// `subscribe_sent` with the `--credential` label the subscribe starts
    /// the session on.
    fn subscribe_labelled(
        &mut self,
        session: &SessionId,
        level: SubscribeLevel,
        credential: Option<&str>,
    ) -> super::super::Sent {
        let (id, line) = subscribe_line(session, level, credential);
        self.outbox.wait(
            &id,
            Waiting::Subscribe {
                session: session.clone(),
                level,
            },
        );
        super::super::Sent {
            id: contract::CommandId(id),
            line,
        }
    }

    /// The level this connection holds or asks for `session` at, if any:
    /// a delegate is subscribed once per attachment (`docs/invocation.md`,
    /// `subscribe`).
    pub(in crate::app) fn subscribed_level(&self, session: &SessionId) -> Option<SubscribeLevel> {
        self.home.subs.expected(&self.outbox, session)
    }

    /// A `/fork`'s `full` subscribe for its new session, noted so its
    /// refusal as already held records the level.
    pub(in crate::app) fn subscribe_fork(&mut self, session: &SessionId) -> String {
        let sent = self.subscribe_sent(session, SubscribeLevel::Full);
        self.home.subs.note_fork_full(sent.id.0);
        sent.line
    }

    /// The accepted level this connection holds for `session`, if any;
    /// unlike `subscribed_level`, a request still waiting in the outbox
    /// does not count as accepted.
    pub(in crate::app) fn accepted_subscribed_level(
        &self,
        session: &SessionId,
    ) -> Option<SubscribeLevel> {
        self.home.subs.accepted_level(session)
    }

    /// Records `session` as read only with the hub's missing workspace
    /// path: the conversation shows its replayed log, and the terminal
    /// sends it nothing. Any open completion panel closes, so a panel
    /// open before the attach cannot linger to take Esc first.
    pub(crate) fn set_unwritable(&mut self, session: SessionId, path: String) {
        self.launch_read_only(&session);
        self.home.subs.set_unwritable(session, path);
        self.close_completion_panels();
    }

    /// Clears the read-only mark, as leaving, going home and the reset do
    /// with the open gate.
    pub(in crate::app) fn clear_unwritable(&mut self) {
        self.home.subs.clear_unwritable();
    }

    /// The missing workspace path when `session` is the read-only one,
    /// else `None`.
    pub(in crate::app) fn unwritable_session(&self, session: &SessionId) -> Option<&str> {
        self.home.subs.unwritable(session)
    }

    /// Whether a subscribe for `session` waits for its answer.
    pub(in crate::app) fn subscribe_pending(&self, session: &SessionId) -> bool {
        self.home.subs.pending(&self.outbox, session)
    }

    /// Leaves the session on screen for home: the conversation cleared
    /// with the session left running, then lowered to `summary` when this
    /// connection holds it at `full` and its row is live. `/close` keeps
    /// `go_home` and lowers nothing: a command for an exited session
    /// would resume it. The session left is remembered as the one home
    /// came from, so the back key and its hint stay live; with none
    /// attached, home keeps the session it came from.
    pub(in crate::app) fn leave(&mut self) -> Effect {
        let attached = self.session().cloned();
        // `go_home` resets before the session clears, so the value is
        // saved first and put back when nothing was attached.
        let came_from = self.home.came_from.clone();
        self.go_home();
        // Home's list focus is requested per entry: a plain leave
        // lands on the entry bar, and the callers that focus a row ask
        // for it after. Without this a leave re-pins the last row focus
        // requested, so `/new` would land back on the left row.
        self.home.focus_list = None;
        let Some(session) = attached else {
            self.home.came_from = came_from;
            return Effect::None;
        };
        self.home.came_from = Some(session.clone());
        let lowers = self.outbox.is_up()
            && self.home.subs.expected(&self.outbox, &session) == Some(SubscribeLevel::Full)
            && self
                .home
                .sessions
                .row(&session)
                .is_some_and(|row| row.left.is_none());
        if lowers {
            Effect::Send(vec![self.subscribe(&session, SubscribeLevel::Summary)])
        } else {
            Effect::None
        }
    }

    /// Whether home's back key goes somewhere: home came from a session
    /// whose row is still live. A session that exited or closed, or a
    /// row that vanished, hides the hint and leaves the key untaken.
    pub(in crate::app) fn came_from_live(&self) -> bool {
        self.home.came_from.as_ref().is_some_and(|came_from| {
            self.home
                .sessions
                .row(came_from)
                .is_some_and(|row| row.left.is_none())
        })
    }

    /// `go_home` with home already on screen: the draft stays. An open
    /// the launch still waits on is dropped, as leaving it does.
    pub(in crate::app) fn stay_home(&mut self) -> Effect {
        self.launch_left();
        self.home.focus_list = None;
        Effect::None
    }

    /// Goes home on the attached session's row: `leave`, then focus
    /// that row once home draws, expanding its project when the row is
    /// an exited one hidden behind more. With no row for the session,
    /// or no session on screen, home keeps its focus.
    pub(in crate::app) fn leave_on_row(&mut self) -> Effect {
        let key = self
            .session()
            .and_then(|session| self.home.sessions.row(session))
            .map(|row| row.key);
        let effect = self.leave();
        if let Some(key) = key
            && self.on_home()
        {
            self.focus_row(key);
        }
        effect
    }

    /// Goes back to the session home came from: `None` unless home
    /// draws with an empty box, the key context is the input box or the
    /// conversation, no completion panel or steering selection is open,
    /// no notice overlay is up, and the came-from session is live. No
    /// chip test: the `→` caller checks focus, and Esc goes back with
    /// a chip focused. Otherwise the came-from row opens as one from
    /// home does; with the link down or a `start` in flight that open
    /// is a no-op, and the key stays taken.
    pub(in crate::app) fn go_back(&mut self) -> Option<Effect> {
        if !self.on_home()
            || !self.draft.is_empty()
            || self.completions().is_some()
            || !matches!(self.key_context(), Context::Input | Context::Conversation)
            || self.notice_overlay().is_some()
            || !self.came_from_live()
        {
            return None;
        }
        let key = self
            .home
            .came_from
            .clone()
            .and_then(|came_from| self.home.sessions.row(&came_from))
            .map(|row| row.key)?;
        Some(self.open_entry(key))
    }

    /// Opens the row with `key` while home draws.
    pub(super) fn open_row(&mut self, key: u64) -> Effect {
        if !self.on_home() {
            return Effect::None;
        }
        self.open_entry(key)
    }

    /// Opens the row with `key`: the subscribes its level needs, then the
    /// session's commands. The conversation clears as going home does,
    /// and the gate holds until the last subscribe is answered.
    pub(in crate::app) fn open_entry(&mut self, key: u64) -> Effect {
        if !self.outbox.is_up() || matches!(self.phase, Phase::Pending { .. }) {
            return Effect::None;
        }
        let Some(row) = self.home.sessions.by_key(key) else {
            return Effect::None;
        };
        if row.state == crate::home::State::Unreadable {
            let text = format!("{}.", self.unreadable_reason());
            self.notices.push(ErrorCode::SessionHeld, text);
            return Effect::None;
        }
        let session = row.id.clone();
        let expected = self.subscribed_level(&session);
        Effect::Send(self.open_session(session, expected, None, false))
    }

    /// Retrying an already-held full subscribe starts with one summary
    /// subscribe. Only that exact refusal is recoverable; every
    /// other refusal follows the open's ordinary failure path.
    pub(super) fn retry_held_full(
        &mut self,
        session: &SessionId,
        id: &str,
        payload: &serde_json::Map<String, Value>,
    ) -> Option<Vec<String>> {
        if !self.home.subs.raise_already_held(session, id)
            || refusal_code(payload) != ErrorCode::InvalidArguments
            || refusal(payload) != ALREADY_HELD
        {
            return None;
        }
        self.outbox.settled(id);
        self.home.subs.held_full = None;
        let sent = self.subscribe_sent(session, SubscribeLevel::Summary);
        self.home.subs.opening = Some(Opening::HeldRetrySummary {
            session: session.clone(),
            ack: sent.id.0.clone(),
        });
        Some(vec![sent.line])
    }

    /// Whether the open's first-stage summary subscribe is in flight:
    /// the attach summary span runs while this holds, through the
    /// acceptance that queues the session's commands line.
    pub(crate) fn summary_in_flight(&self) -> bool {
        matches!(self.home.subs.opening, Some(Opening::Summary { .. }))
    }

    /// Whether `id` is the opening's acknowledgement: the first-stage
    /// summary, full raise, held summary/full retry, or `full` retry.
    /// Either retry refusal fails the open; only a full acceptance ends it.
    fn is_ack(&self, id: &str) -> bool {
        self.home
            .subs
            .opening
            .as_ref()
            .is_some_and(|opening| match opening {
                Opening::Summary { ack, .. }
                | Opening::Raised { ack, .. }
                | Opening::HeldRetrySummary { ack, .. }
                | Opening::HeldRetryFull { ack, .. }
                | Opening::Retry { ack, .. } => ack == id,
                Opening::Due { .. } | Opening::Reading { .. } => false,
            })
    }

    /// Lowers `session` to `summary` when this connection holds it at
    /// `full` without showing it: not the attached one, nothing in
    /// flight, and its row live. Untouched live sessions get no
    /// subscribe: their rows come from the hub's feed, which the hub
    /// reads over its own connections, and subscribing each one would
    /// send a command to every live session.
    pub(super) fn reconcile(&mut self, session: &SessionId) {
        let lowers = self.outbox.is_up()
            && self.session() != Some(session)
            && self.home.subs.full(session)
            && !self.home.subs.pending(&self.outbox, session)
            && self
                .home
                .sessions
                .row(session)
                .is_some_and(|row| row.left.is_none());
        if lowers {
            let line = self.subscribe(session, SubscribeLevel::Summary);
            self.home.subs.outbox.push(line);
        }
    }

    /// The workspace path a missing-workspace resume refusal names, when
    /// `code` and `message` have exactly the hub's unrecoverable-workspace
    /// shape (`docs/invocation.md`, "Lifecycle"): `io_failed` with
    /// `Session <id> could not resume: <path> no longer exists`, with no
    /// trailing period. That shape opens read only through one `full`
    /// retry; a refusal carrying the starter-error wrapper's trailing
    /// period is the race the ruling leaves alone, which renders like
    /// any other refusal. Else `None`.
    fn missing_workspace<'message>(code: &str, message: &'message str) -> Option<&'message str> {
        if code != "io_failed" {
            return None;
        }
        let rest = message
            .strip_prefix("Session ")?
            .strip_suffix(" no longer exists")?;
        let (id, path) = rest.split_once(" could not resume: ")?;
        if id.is_empty() || path.is_empty() {
            return None;
        }
        Some(path)
    }

    /// A rejection of the open's subscribe in flight fails the open.
    /// The row note and notice show the message verbatim. A rejection of
    /// an earlier step changes nothing by itself.
    fn fail_open(&mut self, code: ErrorCode, message: String) -> Vec<String> {
        let session = self
            .home
            .subs
            .opening
            .take()
            .map(|opening| opening.session().clone());
        let Some(session) = session else {
            return Vec::new();
        };
        self.home.sessions.note(&session, message.clone());
        let attached = self.session() == Some(&session);
        self.notices.push(code, message);
        if attached && self.launch_hold.opens(&session) {
            self.launch_refused();
        } else if attached {
            self.go_home();
        }
        Vec::new()
    }

    /// The missing path a hub `command_accepted` result carries for a
    /// gone-workspace replay, if any: the read-only mark the terminal
    /// opens with (`docs/invocation.md`, "Lifecycle").
    fn accepted_gone(payload: &serde_json::Map<String, Value>) -> Option<&str> {
        payload
            .get("result")
            .and_then(Value::as_object)
            .and_then(|result| result.get("workspace_gone"))
            .and_then(Value::as_str)
    }

    /// The `full` retry for a refused first stage: one `full` subscribe
    /// with a fresh id, for the exact missing-workspace refusal, which
    /// opens read only, and for `closing`, which the hub answers to a
    /// closed session's `summary` subscribe and resumes for a `full` one
    /// (`docs/invocation.md`, "Lifecycle"). A reconnect's reopen never
    /// resumes a closed session: nobody asked. Only the first stage
    /// retries, so a refused retry fails the open instead of looping.
    /// Some with the line to send when the retry goes out, else `None`.
    fn retry_at_full(
        &mut self,
        session: &SessionId,
        id: &str,
        code: ErrorCode,
        message: &str,
    ) -> Option<Vec<String>> {
        let Some(Opening::Summary {
            ack,
            held,
            credential,
            ..
        }) = &self.home.subs.opening
        else {
            return None;
        };
        let resumes = code == ErrorCode::Closing && !*held;
        if ack != id || !(resumes || Self::missing_workspace(code.name(), message).is_some()) {
            return None;
        }
        let held = *held;
        let credential = if resumes { credential.clone() } else { None };
        let sent = self.subscribe_labelled(session, SubscribeLevel::Full, credential.as_deref());
        if let Some((opening_id, _, _, _)) = self.home.opening_retry.as_mut()
            && opening_id == id
        {
            *opening_id = sent.id.0.clone();
        }
        if resumes {
            self.home.subs.commands_owed = Some(session.clone());
            // The hub kept this connection's `full` through the exit, and
            // subscribes the resumed session at it.
            if self.home.subs.full(session) {
                self.home.subs.note_held_full(session.clone());
            }
        }
        self.home.subs.opening = Some(Opening::Retry {
            session: session.clone(),
            ack: sent.id.0.clone(),
            code,
            message: message.to_owned(),
            held,
        });
        Some(vec![sent.line])
    }

    /// Folds one hub subscribe acknowledgement into the levels: an
    /// acceptance makes the tagged level the accepted one, a refusal
    /// becomes the row's note, and a refusal of the open's last
    /// subscribe fails the open. Some with the lines to send when `id`
    /// carried a `Subscribe` tag, else `None`. A session answer names
    /// its source session, which must be the session the tag names: an
    /// answer for another session changes nothing and leaves the tag, as
    /// an unknown id does. A hub subscribe answer has no source session
    /// and matches by tag.
    pub(super) fn subscribe_answer(
        &mut self,
        id: &str,
        accepted: bool,
        payload: &serde_json::Map<String, Value>,
        source: Option<&SessionId>,
    ) -> Option<Vec<String>> {
        let Some(Waiting::Subscribe { session, level }) = self.outbox.waiting(id) else {
            return None;
        };
        if source.is_some_and(|source| *source != session) {
            return None;
        }
        self.outbox.settled(id);
        // A `/fork` subscribe refused as already held says the level is held.
        if self.home.subs.take_fork_full(id)
            && !accepted
            && refusal_code(payload) == ErrorCode::InvalidArguments
            && refusal(payload) == ALREADY_HELD
        {
            self.home.subs.accept(session.clone(), level);
        }
        if !accepted {
            let code = payload
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.subscribe_refused(session.clone(), code, &refusal(payload));
        }
        if !accepted
            && self.is_ack(id)
            && let Some(lines) =
                self.retry_at_full(&session, id, refusal_code(payload), &refusal(payload))
        {
            return Some(lines);
        }
        if self
            .home
            .opening_retry
            .as_ref()
            .is_some_and(|(opening_id, _, _, _)| opening_id == id)
        {
            self.home.opening_retry = None;
        }
        if accepted {
            self.home.subs.accept(session.clone(), level);
            // A hub-line accept answers the `full` retry read only: live
            // sessions answer on their own lines. It ends the open only
            // with the missing path; without it the stored refusal fails
            // the open verbatim, taking the gate itself.
            if source.is_none()
                && self.is_ack(id)
                && matches!(self.home.subs.opening, Some(Opening::Retry { .. }))
            {
                match Self::accepted_gone(payload) {
                    Some(path) => {
                        let session = match self.home.subs.opening.take() {
                            Some(Opening::Retry { session, .. }) => session,
                            _ => return Some(Vec::new()),
                        };
                        self.set_unwritable(session.clone(), path.to_owned());
                        self.notices.clear_code(ErrorCode::StreamClosed, &session.0);
                    }
                    None => {
                        let (code, message) = match &self.home.subs.opening {
                            Some(Opening::Retry { code, message, .. }) => {
                                (code.clone(), message.clone())
                            }
                            _ => return Some(Vec::new()),
                        };
                        return Some(self.fail_open(code, message));
                    }
                }
            }
        }
        if !accepted && self.is_ack(id) {
            let code = refusal_code(payload);
            return Some(self.fail_open(code, refusal(payload)));
        }
        Some(Vec::new())
    }

    /// Folds an accepted subscribe on `session`'s stream past the gate:
    /// a session held at `full` reconciles first, then the first stage's
    /// subscribe keeps the gate and makes the raise due, sending the
    /// `commands` line once the subscribe is accepted and never after a
    /// refusal, and the raise's subscribe ends the gate and its line
    /// goes on to `on_line`. Some with the lines to send, or `None`
    /// when the gate ended.
    pub(super) fn subscribe_accepted(
        &mut self,
        session: &SessionId,
        id: &str,
    ) -> Option<Vec<String>> {
        if self.home.subs.full(session) {
            self.reconcile(session);
        }
        if self.is_ack(id) {
            let due = self
                .home
                .subs
                .opening
                .as_ref()
                .is_some_and(|opening| matches!(opening, Opening::Summary { .. }));
            if due {
                if let Some(Opening::Summary { session, held, .. }) = self.home.subs.opening.take()
                {
                    let line = self.ask_commands(&session);
                    self.home.subs.opening = Some(Opening::Due { session, held });
                    return Some(vec![line]);
                }
                return Some(Vec::new());
            }
            let retry_summary = self.home.subs.opening.as_ref().and_then(|opening| {
                if let Opening::HeldRetrySummary {
                    session: opening_session,
                    ack,
                } = opening
                    && opening_session == session
                    && ack == id
                {
                    Some(opening_session.clone())
                } else {
                    None
                }
            });
            if let Some(session) = retry_summary {
                let sent = self.subscribe_sent(&session, SubscribeLevel::Full);
                self.home.subs.opening = Some(Opening::HeldRetryFull {
                    session,
                    ack: sent.id.0.clone(),
                });
                return Some(vec![sent.line]);
            }
            if let Some(Opening::Retry { session, held, .. }) = self.home.subs.opening.take() {
                self.notices.clear_code(ErrorCode::StreamClosed, &session.0);
                self.home.subs.note_held_full(session.clone());
                self.home.subs.opening = Some(Opening::Due {
                    session: session.clone(),
                    held,
                });
                if self.home.subs.commands_owed.take().as_ref() == Some(&session) {
                    return Some(vec![self.ask_commands(&session)]);
                }
                return Some(Vec::new());
            }
            // The full acceptance ends the gate: the replay now fills
            // the preview and conversation from the session log. A stale
            // close notice for this session ends with it; a log still cut
            // past here re-pushes `stream_closed` when its replay reaches
            // the cut.
            self.notices.clear_code(ErrorCode::StreamClosed, &session.0);
            self.home.subs.opening = None;
            if self.home.subs.commands_owed.take().as_ref() == Some(session) {
                let line = self.ask_commands(session);
                self.home.subs.queue(line);
            }
            return None;
        }
        Some(Vec::new())
    }

    /// The `full` raise due after the first frame drew: one `full`
    /// subscribe for the opening session, written after `draw` returns
    /// so no `full` line goes out before the first frame. The raise goes
    /// when the open is due with no read started, due for a held screen,
    /// or reading with the tail installed; a read open raises over the
    /// installed preview. When the attached session is not the opening
    /// one the open was left, so it drops and nothing goes out. Else
    /// `None`: no raise is due.
    pub(crate) fn take_raise(&mut self) -> Option<String> {
        let opening = self.home.subs.opening.as_ref();
        let due = opening.as_ref().and_then(|opening| match opening {
            Opening::Due { held, .. } => Some(*held),
            Opening::Summary { .. }
            | Opening::Reading { .. }
            | Opening::Raised { .. }
            | Opening::HeldRetrySummary { .. }
            | Opening::HeldRetryFull { .. }
            | Opening::Retry { .. } => None,
        });
        let reading_done = opening.is_some_and(|opening| {
            matches!(opening, Opening::Reading { .. })
                && matches!(&self.overlay, crate::app::overlay::Overlay::Shown { session: shown, .. } if shown == opening.session())
        });
        let held = due.or(if reading_done { Some(false) } else { None })?;
        let session = self
            .home
            .subs
            .opening
            .as_ref()
            .map(|opening| opening.session().clone());
        let session = session?;
        if self.session() != Some(&session) {
            self.home.subs.opening = None;
            return None;
        }
        let (id, line) = subscribe_line(&session, SubscribeLevel::Full, None);
        self.home.subs.raise(id.clone());
        self.outbox.wait(
            &id,
            Waiting::Subscribe {
                session: session.clone(),
                level: SubscribeLevel::Full,
            },
        );
        if due.is_some() {
            let busy = matches!(&self.phase, Phase::Attached { busy: true, .. });
            self.overlay = crate::app::overlay::Overlay::Shown {
                session,
                busy: Some(busy),
                held,
            };
            self.attached_screen_mut().set_frozen(true);
        }
        Some(line)
    }

    /// Whether `id` answers the open's raise for `session`: the ack
    /// `pass_line` reads while the overlay is shown.
    pub(in crate::app) fn raise_ack(&self, session: &SessionId, id: &str) -> bool {
        self.home.subs.opening.as_ref().is_some_and(|opening| {
            matches!(
                opening,
                Opening::Raised { ack: open_ack, .. }
                    | Opening::HeldRetryFull { ack: open_ack, .. }
                    if open_ack == id
            ) && opening.session() == session
        })
    }

    /// Moves a due open to the tail read and starts it: the loop reads
    /// the session's last lines before the raise. Some with the session
    /// to read when the move happened.
    pub(crate) fn tail_due(&mut self) -> Option<SessionId> {
        let attached = self.session().cloned();
        let session = self.home.subs.tail_due(attached.as_ref())?;
        self.overlay =
            crate::app::overlay::Overlay::Reading(crate::app::chain::ChainRun::gapless());
        Some(session)
    }

    /// The session opening, if any.
    pub(crate) fn opening_session(&self) -> Option<SessionId> {
        self.home.subs.opening_session()
    }

    /// Whether `session` is opening: its lines fold into its row and are
    /// dropped until the raise's acknowledgement.
    pub(super) fn gated(&self, session: &SessionId) -> bool {
        self.home
            .subs
            .opening
            .as_ref()
            .is_some_and(|opening| opening.session() == session)
    }
}
