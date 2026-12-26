//! `/delete` for the session on screen (`docs/tui.md`, "Slash
//! commands"): the attached session's dry run, the immutable question
//! it opens, and the confirmed stop/delete correlation.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

mod settlement;
use super::super::super::{App, Effect, Phase, Sent, Waiting, hub_line};
use super::super::{refusal, refusal_code};
use super::Prompt;
use crate::home::title;
use contract::ErrorCode;
use contract::commands::hub::{Delete, HubCommand};
use contract::{CommandId, SessionId};

/// `/delete`'s feature-owned lifecycle under home's questions: one
/// command at a time, each phase exclusive. The candidate set is
/// immutable once the hub answers the discovery dry run. The command's
/// hub asks live only as outbox tags carrying `generation`: an answer
/// folds when its tag's generation is this one and the state is the
/// tag's phase.
#[derive(Debug, Default)]
pub(super) struct DeleteCommand {
    generation: u64,
    state: State,
}

/// Where the delete was requested: the attached session's slash command
/// or an exited Home row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    AttachedSession,
    HomeRow,
}

/// The command's mutually exclusive phases: discovering the set,
/// asking with it, stopping what it holds, then deleting exactly it.
#[derive(Debug, Default)]
enum State {
    /// No command running.
    #[default]
    Idle,
    /// The cascading dry run is out; its answer opens the question.
    Discovering {
        target: SessionId,
        name: String,
        origin: Origin,
    },
    /// The hub named the confirmed set; the slash command stops held
    /// sessions, while the Home-row command deletes the set without stops.
    Asked {
        target: SessionId,
        sessions: Vec<SessionId>,
        held: Vec<SessionId>,
        name: String,
        question: String,
        origin: Origin,
    },
    /// Stops are out for each feed-backed held row that was live at
    /// confirmation; `session_left` with `how: exited` or `crashed`
    /// retires one. The delete goes out once none wait.
    Stopping {
        target: SessionId,
        sessions: Vec<SessionId>,
        name: String,
        waiting: Vec<SessionId>,
    },
    /// Every held id stopped; the exact-set delete waits for its answer.
    Deleting {
        target: SessionId,
        sessions: Vec<SessionId>,
        name: String,
    },
}

/// The asked command's confirmed sets and origin while its question is open.
struct AskedSets {
    target: SessionId,
    sessions: Vec<SessionId>,
    held: Vec<SessionId>,
    name: String,
    origin: Origin,
}

impl App {
    /// `/delete` for the session on screen, or Delete on an exited Home
    /// row: each starts with the hub's exact cascading dry run.
    pub(in crate::app) fn delete_on_screen(&mut self) -> Effect {
        if self.delete_active_notice() {
            return Effect::None;
        }
        let Some((session, _)) = self.command_session() else {
            if self.session().is_some() {
                self.delete_link_down_notice();
            }
            return Effect::None;
        };
        let name = self
            .home
            .sessions
            .row(&session)
            .map(title)
            .or_else(|| {
                self.name()
                    .filter(|name| !name.is_empty())
                    .map(crate::text::controls_to_space)
            })
            .unwrap_or_else(|| session.0.clone());
        self.delete_begin(session, name, Origin::AttachedSession)
    }

    /// Delete on an exited Home row, using the same validated cascade,
    /// confirmation and exact-set stop/delete sequence as `/delete`.
    pub(in crate::app) fn delete_home_row(&mut self, target: SessionId, name: String) -> Effect {
        self.delete_begin(target, name, Origin::HomeRow)
    }

    /// Shows why the delete could not start while the hub link is down.
    fn delete_link_down_notice(&mut self) {
        self.notices.push(
            ErrorCode::ConnectionFailed,
            "Not deleted: the hub link is down. Nothing was deleted.".to_owned(),
        );
    }

    /// Reports a repeated command without reaching `command_session`,
    /// which clears the draft when the command is no longer attached.
    fn delete_active_notice(&mut self) -> bool {
        if !self.delete_command_active() {
            return false;
        }
        if self.outbox.is_up() {
            self.notices.push(
                ErrorCode::StaleRequest,
                "`/delete` is already in progress.".to_owned(),
            );
        }
        true
    }

    /// Starts the one delete command for its target and origin.
    fn delete_begin(&mut self, target: SessionId, name: String, origin: Origin) -> Effect {
        if self.delete_active_notice() {
            return Effect::None;
        }
        if !self.outbox.is_up() {
            self.delete_link_down_notice();
            return Effect::None;
        }
        let command = CommandId(support::mint("c_"));
        let sent = Sent {
            line: hub_line(
                &command,
                HubCommand::Delete(Delete {
                    session: target.clone(),
                    cascade: Some(true),
                    expect: None,
                    dry_run: Some(true),
                }),
            ),
            id: command.clone(),
        };
        let generation = self
            .home
            .questions
            .delete_command
            .generation
            .wrapping_add(1);
        self.home.questions.delete_command = DeleteCommand {
            generation,
            state: State::Discovering {
                target,
                name,
                origin,
            },
        };
        self.outbox
            .wait(&command.0, Waiting::DeleteDiscovery(generation));
        // `/delete`'s draft is its own command; a Home row's draft is the
        // person's unfinished text and stays through the question.
        if origin == Origin::AttachedSession {
            self.draft.clear();
        }
        Effect::SendTracked(vec![sent])
    }

    /// Enter in the delete question: the command's confirmed stop/delete
    /// sequence when the question is `/delete`'s, else the existing
    /// delete.
    pub(super) fn delete_question_enter(&mut self) -> Effect {
        if self.command_owns_prompt() {
            return self.delete_command_confirm();
        }
        self.send_delete()
    }

    /// Whether any phase of the command owns the destructive sequence.
    fn delete_command_active(&self) -> bool {
        !matches!(self.home.questions.delete_command.state, State::Idle)
    }

    /// Whether the open prompt is `/delete`'s question: Esc and the ✕
    /// cancel it, Enter confirms its stops.
    pub(in crate::app) fn command_owns_prompt(&self) -> bool {
        let home = &self.home;
        match &home.questions.delete_command.state {
            State::Asked { target, .. } => {
                matches!(&home.questions.prompt, Some(Prompt::Delete { id, .. }) if id == target)
            }
            State::Discovering { .. }
            | State::Stopping { .. }
            | State::Deleting { .. }
            | State::Idle => false,
        }
    }

    /// Cancels the command's question: a discovery with no question yet
    /// or an open one. Stops already sent keep running; the delete never
    /// goes out after a cancel.
    pub(super) fn delete_command_cancel(&mut self) {
        if matches!(
            self.home.questions.delete_command.state,
            State::Discovering { .. } | State::Asked { .. }
        ) {
            self.home.questions.delete_command.state = State::Idle;
        }
    }

    /// The immutable command question shown on Home while it remains open.
    pub(crate) fn delete_command_home_question(&self) -> Option<(String, usize)> {
        if !self.on_home() || !self.command_owns_prompt() {
            return None;
        }
        let home = &self.home;
        let State::Asked { question, .. } = &home.questions.delete_command.state else {
            return None;
        };
        let scroll = match &home.questions.prompt {
            Some(Prompt::Delete { scroll, .. }) => *scroll,
            _ => return None,
        };
        Some((question.clone(), scroll))
    }

    /// The command's delete frame over the attached session: the stored
    /// question and its scroll. Nothing on home, where home draws it, or
    /// while no command question shows.
    pub(crate) fn delete_command_frame(&self) -> Option<(String, usize)> {
        if self.on_home() {
            return None;
        }
        let Phase::Attached { session, .. } = &self.phase else {
            return None;
        };
        let home = &self.home;
        match &home.questions.delete_command.state {
            State::Asked {
                target, question, ..
            } if session == target => match &home.questions.prompt {
                Some(Prompt::Delete { scroll, .. }) => Some((question.clone(), *scroll)),
                _ => None,
            },
            State::Idle
            | State::Discovering { .. }
            | State::Asked { .. }
            | State::Stopping { .. }
            | State::Deleting { .. } => None,
        }
    }

    /// Folds the command's hub answers: the discovery dry run, then each
    /// confirmed stop and the delete, by the tag `id` carries. `None`
    /// when `id` is no line of the running command: an earlier command's
    /// tag, or one for a phase the command is not in.
    pub(in crate::app) fn delete_command_answer(
        &mut self,
        id: &str,
        accepted: bool,
        payload: &Map<String, Value>,
    ) -> Option<Vec<String>> {
        let tag = self.outbox.waiting(id)?;
        if let Waiting::DeleteFinal(generation) = tag {
            if !self.delete_deleting_command(generation) {
                return None;
            }
            self.take_ask(id);
            return self.delete_command_delete_answer(accepted, payload);
        }
        if let Waiting::DeleteStop {
            generation,
            session,
        } = &tag
        {
            // A command's stops register no ask, only their tag.
            return self
                .delete_command_close(*generation, session, id, accepted, payload)
                .then(Vec::new);
        }
        let Waiting::DeleteDiscovery(generation) = tag else {
            return None;
        };
        let (target, name, origin) = self.delete_discovery_parts(generation)?;
        self.outbox.settled(id);
        if !accepted {
            self.delete_command_finish(false);
            if matches!(origin, Origin::HomeRow) {
                self.note(&target, refusal(payload));
            }
            self.notices.push(
                refusal_code(payload),
                format!("Nothing was deleted: {}", refusal(payload)),
            );
            return Some(Vec::new());
        }
        let Some(result) = payload.get("result") else {
            self.delete_command_malformed();
            return Some(Vec::new());
        };
        let Some((sessions, held)) = validated_sets(result, &target) else {
            self.delete_command_malformed();
            return Some(Vec::new());
        };
        // The answer opens the question only while its target is still
        // available on its originating screen and no other question took the foot.
        let target_open = match origin {
            Origin::AttachedSession => self.session() == Some(&target),
            Origin::HomeRow => self.on_home() && self.home.sessions.row(&target).is_some(),
        };
        let free = self.home.questions.prompt.is_none();
        if !target_open || !free {
            self.delete_command_finish(false);
            self.notices.push(
                ErrorCode::StaleRequest,
                "Not deleted: session changed or a question was open. Nothing was deleted."
                    .to_owned(),
            );
            return Some(Vec::new());
        }
        let question = command_question(&name, &target, &sessions, origin);
        self.home.questions.prompt = Some(Prompt::Delete {
            id: target.clone(),
            expect: Some(sessions.clone()),
            scroll: 0,
        });
        self.home.questions.delete_command.state = State::Asked {
            target,
            sessions,
            held,
            name,
            question,
            origin,
        };
        Some(Vec::new())
    }

    /// The discovery's target and captured name, while its answer is
    /// still the one the command waits on: the running command's, in the
    /// discovery phase.
    fn delete_discovery_parts(&self, generation: u64) -> Option<(SessionId, String, Origin)> {
        let home = &self.home;
        if home.questions.delete_command.generation != generation {
            return None;
        }
        match &home.questions.delete_command.state {
            State::Discovering {
                target,
                name,
                origin,
            } => Some((target.clone(), name.clone(), *origin)),
            State::Idle | State::Asked { .. } | State::Stopping { .. } | State::Deleting { .. } => {
                None
            }
        }
    }

    /// Refuses an invalid discovery preview without exposing its data.
    fn delete_command_malformed(&mut self) {
        self.delete_command_finish(false);
        self.notices.push(
            ErrorCode::Malformed,
            "Not deleted: the hub's preview was invalid. Nothing was deleted.".to_owned(),
        );
    }

    /// Folds a confirmed stop's answer: an acceptance still waits on the
    /// feed's `session_left`; a refusal stops nothing further and names
    /// the session still running. True when the stop `id` of `session`
    /// belongs to the running command, which is stopping.
    fn delete_command_close(
        &mut self,
        generation: u64,
        session: &SessionId,
        id: &str,
        accepted: bool,
        payload: &Map<String, Value>,
    ) -> bool {
        let stopping = self.home.questions.delete_command.generation == generation
            && matches!(
                self.home.questions.delete_command.state,
                State::Stopping { .. }
            );
        if !stopping {
            return false;
        }
        self.outbox.settled(id);
        if accepted {
            return true;
        }
        let display = self.delete_display(session);
        let message = format!(
            "Stop refused for {display}: {}. Nothing was deleted.",
            refusal(payload)
        );
        self.delete_command_finish(false);
        self.notices.push(refusal_code(payload), message);
        true
    }

    /// Folds the feed's `session_left` for confirmed stops: both exited
    /// and crashed retire a waiting session. Once none wait, the one
    /// existing delete goes out with the confirmed set. Never a second
    /// delete.
    pub(in crate::app) fn delete_command_session_left(&mut self, id: &SessionId) -> Vec<Sent> {
        let home = &mut self.home;
        let complete = match &mut home.questions.delete_command.state {
            State::Stopping { waiting, .. } => {
                waiting.retain(|waiting_id| waiting_id != id);
                if waiting.is_empty() {
                    // The borrow ends here; the send below reborrows.
                    true
                } else {
                    // A stopped session needs no resume line.
                    home.questions.closing.retain(|(session, _)| session != id);
                    false
                }
            }
            State::Idle
            | State::Discovering { .. }
            | State::Asked { .. }
            | State::Deleting { .. } => false,
        };
        if !complete {
            return Vec::new();
        }
        let (target, sessions, name) = match self.delete_stopping_sets() {
            Some(sets) => sets,
            None => return Vec::new(),
        };
        // The delete cruises the fold with the session batch: the
        // mixer pairs its id, so a failed write settles by it.
        self.delete_command_send(target, sessions, name)
            .map(|sent| vec![sent])
            .unwrap_or_default()
    }

    /// The stopping command's confirmed sets, while every held id has
    /// stopped.
    fn delete_stopping_sets(&self) -> Option<(SessionId, Vec<SessionId>, String)> {
        let home = &self.home;
        match &home.questions.delete_command.state {
            State::Stopping {
                target,
                sessions,
                name,
                ..
            } => Some((target.clone(), sessions.clone(), name.clone())),
            State::Idle
            | State::Discovering { .. }
            | State::Asked { .. }
            | State::Deleting { .. } => None,
        }
    }

    /// Enter in the command's question: stop held sessions first for
    /// `/delete`, or send the Home row's exact-set delete directly.
    fn delete_command_confirm(&mut self) -> Effect {
        if !self.command_owns_prompt() {
            return Effect::None;
        }
        if !self.outbox.is_up() {
            return Effect::None;
        }
        let AskedSets {
            target,
            sessions,
            held,
            name,
            origin,
        } = match self.delete_asked_sets() {
            Some(sets) => sets,
            None => return Effect::None,
        };
        if origin == Origin::HomeRow {
            let effect = self.send_delete();
            self.delete_command_finish(false);
            return effect;
        }
        let feed_held: Vec<SessionId> = held
            .iter()
            .filter(|id| {
                self.home
                    .sessions
                    .feed_row(id)
                    .is_some_and(|row| row.left.is_none())
            })
            .cloned()
            .collect();
        let waiting = feed_held.clone();
        // The answered question closes; the continuation owns the wait.
        self.home.questions.prompt = None;
        if feed_held.is_empty() {
            self.go_home();
            let sent = self.delete_command_send(target, sessions, name);
            return match sent {
                Some(sent) => Effect::SendTracked(vec![sent]),
                None => Effect::None,
            };
        }
        let (lines, pairs) = self.close_lines(&feed_held);
        for (session, close) in &pairs {
            self.home
                .questions
                .closing
                .push((session.clone(), close.0.clone()));
            self.outbox.wait(
                &close.0,
                Waiting::DeleteStop {
                    generation: self.home.questions.delete_command.generation,
                    session: session.clone(),
                },
            );
        }
        self.home.questions.delete_command.state = State::Stopping {
            target,
            sessions,
            name,
            waiting,
        };
        self.go_home();
        Effect::SendTracked(lines)
    }

    /// Whether the running command is `generation`'s and is deleting:
    /// the phase that owns the exact-set delete's answer.
    fn delete_deleting_command(&self, generation: u64) -> bool {
        self.home.questions.delete_command.generation == generation
            && matches!(
                self.home.questions.delete_command.state,
                State::Deleting { .. }
            )
    }

    /// The asked command's confirmed sets, while its question is open.
    fn delete_asked_sets(&self) -> Option<AskedSets> {
        let home = &self.home;
        match &home.questions.delete_command.state {
            State::Asked {
                target,
                sessions,
                held,
                name,
                origin,
                ..
            } => Some(AskedSets {
                target: target.clone(),
                sessions: sessions.clone(),
                held: held.clone(),
                name: name.clone(),
                origin: *origin,
            }),
            State::Idle
            | State::Discovering { .. }
            | State::Stopping { .. }
            | State::Deleting { .. } => None,
        }
    }

    /// Sends the confirmed delete through the existing delete path with
    /// the immutable set, on the current connection: `expect` carries the
    /// exact sessions the question named, even for one session. A line
    /// that cannot go out ends in the delete uncertainty instead.
    fn delete_command_send(
        &mut self,
        target: SessionId,
        sessions: Vec<SessionId>,
        name: String,
    ) -> Option<Sent> {
        if !self.outbox.is_up() {
            self.delete_command_delete_unknown();
            return None;
        }
        let sent = super::delete_line(&target, Some(&sessions));
        self.home.questions.asks.insert(
            sent.id.0.clone(),
            super::Ask::Delete {
                id: target.clone(),
                sessions: sessions.clone(),
            },
        );
        self.outbox.wait(
            &sent.id.0,
            Waiting::DeleteFinal(self.home.questions.delete_command.generation),
        );
        self.home.questions.delete_command.state = State::Deleting {
            target,
            sessions: sessions.clone(),
            name,
        };
        // Stopped sessions need no resume line; unrelated close markers
        // remain available to the ordinary quit path.
        self.home
            .questions
            .closing
            .retain(|(session, _)| !sessions.contains(session));
        Some(sent)
    }

    /// The deleting command's confirmed sets, while its delete waits.
    /// The only caller settles the exact delete answer the
    /// [`delete_deleting_command`](App::delete_deleting_command) gate
    /// already matched by id, so no second id check belongs here.
    fn delete_deleting_sets(&self) -> Option<(SessionId, Vec<SessionId>, String)> {
        let home = &self.home;
        match &home.questions.delete_command.state {
            State::Deleting {
                target,
                sessions,
                name,
                ..
            } => Some((target.clone(), sessions.clone(), name.clone())),
            State::Idle
            | State::Discovering { .. }
            | State::Asked { .. }
            | State::Stopping { .. } => None,
        }
    }

    /// Drops the command's continuation: with `keep_closing` its sent
    /// stops still exclude their sessions from the exit lines, without
    /// it a later quit resumes the live ones.
    fn delete_command_finish(&mut self, keep_closing: bool) {
        let home = &mut self.home;
        let taken = std::mem::take(&mut home.questions.delete_command);
        if keep_closing {
            let stopped: BTreeSet<SessionId> = match taken.state {
                State::Stopping { waiting, .. } => {
                    let outstanding: BTreeSet<SessionId> = waiting.into_iter().collect();
                    home.questions
                        .closing
                        .iter()
                        .filter_map(|(session, _)| {
                            (!outstanding.contains(session)
                                && home
                                    .sessions
                                    .feed_row(session)
                                    .is_some_and(|row| row.left.is_some()))
                            .then_some(session.clone())
                        })
                        .collect()
                }
                State::Deleting { sessions, .. } => sessions.into_iter().collect(),
                State::Idle | State::Discovering { .. } | State::Asked { .. } => BTreeSet::new(),
            };
            home.questions
                .closing
                .retain(|(session, _)| stopped.contains(session));
            home.questions.delete_command.generation = taken.generation;
            return;
        }
        let sessions = match taken.state {
            State::Stopping { sessions, .. } | State::Deleting { sessions, .. } => sessions,
            State::Asked {
                target, sessions, ..
            } => std::iter::once(target).chain(sessions).collect(),
            State::Idle | State::Discovering { .. } => Vec::new(),
        };
        home.questions.delete_command.generation = taken.generation;
        home.questions
            .closing
            .retain(|(session, _)| !sessions.contains(session));
    }

    /// The ids of `generation`'s tags of one kind, in send order:
    /// `generation_of` reads the generation off a tag of that kind.
    /// Both `/delete` and `/archive` fold through this one helper so
    /// their tag collectors cannot drift apart.
    pub(super) fn command_tag_ids(
        &self,
        generation: u64,
        generation_of: impl Fn(&Waiting) -> Option<u64>,
    ) -> Vec<String> {
        self.outbox
            .tags()
            .filter(|(_, tag)| generation_of(tag) == Some(generation))
            .map(|(id, _)| id.to_owned())
            .collect()
    }

    /// The ids of the running command's tags of one kind, in send order:
    /// `generation_of` reads the generation off a tag of that kind, and
    /// only the running command's generation counts.
    fn delete_tag_ids(&self, generation_of: impl Fn(&Waiting) -> Option<u64>) -> Vec<String> {
        let running = self.home.questions.delete_command.generation;
        self.command_tag_ids(running, generation_of)
    }

    /// The row's sanitized title, or its id without one, for notices.
    /// Shared with `/archive`, whose stop-refused notice names the same
    /// row text.
    pub(super) fn delete_display(&self, id: &SessionId) -> String {
        self.home
            .sessions
            .row(id)
            .map(title)
            .unwrap_or_else(|| id.0.clone())
    }
}

/// The generation a `DeleteDiscovery` tag carries.
fn discovery_generation(tag: &Waiting) -> Option<u64> {
    if let Waiting::DeleteDiscovery(generation) = tag {
        Some(*generation)
    } else {
        None
    }
}

/// The generation a `DeleteFinal` tag carries.
fn final_generation(tag: &Waiting) -> Option<u64> {
    if let Waiting::DeleteFinal(generation) = tag {
        Some(*generation)
    } else {
        None
    }
}

/// The generation a `DeleteStop` tag carries.
fn stop_generation(tag: &Waiting) -> Option<u64> {
    if let Waiting::DeleteStop { generation, .. } = tag {
        Some(*generation)
    } else {
        None
    }
}

/// Checks the discovery answer before it opens a question: `sessions`
/// is a nonempty unique set containing the attached session, and `held`
/// is a unique subset of it in the preview's relative order. Anything
/// else is malformed: the caller shows the invalid-preview notice, and
/// the invalid detail never reaches a person.
pub(super) fn validated_sets(
    result: &Value,
    target: &SessionId,
) -> Option<(Vec<SessionId>, Vec<SessionId>)> {
    let sessions = result.get("sessions").and_then(Value::as_array)?;
    if sessions.is_empty() {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut set = Vec::with_capacity(sessions.len());
    for id in sessions {
        let id = id.as_str().unwrap_or("");
        let Ok(parsed) = SessionId::parse(id) else {
            return None;
        };
        if !seen.insert(id) {
            return None;
        }
        set.push(parsed);
    }
    if !seen.contains(target.0.as_str()) {
        return None;
    }
    let held = result.get("held").and_then(Value::as_array)?;
    let mut held_seen = BTreeSet::new();
    let mut held_order = Vec::with_capacity(held.len());
    for id in held {
        let id = id.as_str().unwrap_or("");
        if SessionId::parse(id).is_err() {
            return None;
        }
        if !held_seen.insert(id) {
            return None;
        }
        if !seen.contains(id) {
            return None;
        }
        held_order.push(id);
    }
    let held_set: Vec<SessionId> = set
        .iter()
        .filter(|id| held_seen.contains(id.0.as_str()))
        .cloned()
        .collect();
    // The hub names `held` in the preview's order; a `held` array that
    // disagrees with it relatively is not the preview the hub checked.
    if held_set
        .iter()
        .map(|id| id.0.as_str())
        .ne(held_order.iter().copied())
    {
        return None;
    }
    Some((set, held_set))
}

/// The command question: `/delete` explains that it stops live sessions;
/// a Home-row question does not, because the hub refuses held cascades.
/// The legend keeps the home-row footer words, so the frame draws the
/// same footer for the same set shape.
fn command_question(
    name: &str,
    target: &SessionId,
    sessions: &[SessionId],
    origin: Origin,
) -> String {
    let others: Vec<&str> = sessions
        .iter()
        .filter(|id| *id != target)
        .map(|id| id.0.as_str())
        .collect();
    if others.is_empty() {
        return match origin {
            Origin::AttachedSession => format!(
                "Delete {name} ({})? It will be stopped and permanently deleted. It cannot be undone · Enter delete · Esc keep",
                target.0
            ),
            Origin::HomeRow => format!(
                "Delete {name} ({})? It cannot be undone · Enter delete · Esc keep",
                target.0
            ),
        };
    }
    let continued = if others.len() == 1 {
        format!("and 1 session that continues it: {}", others.join(", "))
    } else {
        format!(
            "and {} sessions that continue it: {}",
            others.len(),
            others.join(", ")
        )
    };
    let consequence = match origin {
        Origin::AttachedSession => {
            "They will be stopped and permanently deleted. It cannot be undone"
        }
        Origin::HomeRow => "It cannot be undone",
    };
    format!(
        "Delete {name} ({}) {continued}? {consequence} · Enter delete all · Esc keep",
        target.0
    )
}

#[cfg(test)]
#[path = "delete_tests.rs"]
mod tests;
