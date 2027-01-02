//! One turn's card: the prompt bubble, replies, steering, tool groups with
//! their ledger, thinking, and the ▣ line (`docs/tui.md`, "Turns", "Tool
//! groups and the ledger", "Thinking").
//!
//! Live, a reply's deltas stream before its durable lines are written, so
//! the fold places an item when it first sees it: reasoning by its own
//! action, a reply by its first text, a call by the raw arguments that
//! announced it. A replayed log has no deltas and lands in the same places.

use contract::events::EventKind;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use contract::events::{
    Anchor, AssistantMessageCompleted, InputItem, MessageOutcome, PermissionResolved,
    ReasoningCompleted, RetryScheduled, SessionStarted, SteeringApplied, TextCompleted, TextDelta,
    ToolCallArgumentsDelta, ToolCallCompleted, ToolCallRequested, ToolCallStarted, TurnCompleted,
    TurnStarted, UsageRecorded,
};
use contract::shapes::{Origin, Sender};
use contract::{Envelope, JobId, SessionId};
use ratatui::text::Line;
use serde_json::Value;

use crate::app::{Target, read, text_of};
use crate::format;
use crate::markdown;
use crate::window::Delegates;

mod answers;
mod card;
mod compaction;
pub(crate) mod crash;
mod group;
pub(crate) mod images;
mod live;
pub(crate) mod opened;
mod steer;

#[cfg(test)]
mod blocked_before_message;
#[cfg(test)]
mod startup_failure_tests;

pub(crate) use card::DrawSummary;
#[cfg(test)]
use group::Section;
use group::{Call, Streaming};
pub(crate) use group::{Group, Thought};
pub(crate) use live::PendingRetry;

/// One drawn line and what clicking it opens.
pub(crate) type Row = (Line<'static>, Option<Target>);

/// The same action names the same target in a live turn and a page replay.
pub(crate) fn target_id(action: &str) -> usize {
    let mut hasher = DefaultHasher::new();
    action.hash(&mut hasher);
    usize::try_from(hasher.finish()).unwrap_or(usize::MAX)
}

/// What the fold keeps across turns.
#[derive(Debug, Clone, Default)]
pub(crate) struct Fold {
    /// The next target id.
    next: usize,
    /// Whether a new group starts with its ledger open: the last Ctrl+O.
    pub(crate) ledgers: bool,
    /// Lines outside any turn, each after the turns there were when it
    /// came.
    pub(crate) asides: Vec<(usize, crash::Aside)>,
    /// The context size an automatic compaction runs at, from the latest
    /// `preamble_built`.
    trigger_at: Option<u64>,
    /// What the fold knows of the process and its jobs.
    crash: crash::Crash,
}

impl Fold {
    pub(crate) fn id(&mut self) -> usize {
        let id = self.next;
        self.next = self.next.saturating_add(1);
        id
    }
}

/// One item inside a card.
#[derive(Debug, Clone)]
pub(crate) enum Entry {
    /// One text part of a reply, updated as deltas arrive.
    Reply {
        action: String,
        reply: markdown::Reply,
    },
    /// A steering message.
    Steer(steer::Steered),
    /// A tool group, by its index in the turn's groups.
    Group(usize),
    /// A line that came while the turn ran.
    Aside(crash::Aside),
    /// A compaction's band: what follows is the second card.
    Band(compaction::Band),
    /// The person's answers to a question form.
    Answers(answers::Answered),
    /// A turn-input message from Fiber, a session or an extension.
    Message(Message),
}

/// The source of an in-card message: a session source carries its sender,
/// so a session without an id, or Fiber or an extension with one, cannot
/// be built.
#[derive(Debug, Clone)]
pub(crate) enum MessageSource {
    Fiber,
    Session(contract::SessionId),
    Extension(String),
}

/// A non-driver message, retaining sender identity for current-name lookup.
#[derive(Debug, Clone)]
pub(crate) struct Message {
    pub(crate) source: MessageSource,
    pub(crate) text: String,
    pub(crate) images: Vec<crate::image::Part>,
    pub(crate) ts: u64,
}

fn message_of(
    session: &contract::SessionId,
    sender: &Sender,
    content: &[contract::shapes::ContentPart],
    ts: u64,
) -> Option<Message> {
    let source = match &sender.origin {
        Origin::Driver => return None,
        Origin::Fiber => MessageSource::Fiber,
        Origin::Session { from_session_id } => MessageSource::Session(from_session_id.clone()),
        Origin::Extension { extension } => MessageSource::Extension(extension.clone()),
    };
    Some(Message {
        source,
        text: text_of(content),
        images: crate::image::parts(session, content),
        ts,
    })
}

/// One turn's card.
#[derive(Debug, Clone, Default)]
pub(crate) struct Turn {
    prompts: Vec<images::Prompt>,
    pub(crate) entries: Vec<Entry>,
    groups: Vec<Group>,
    /// The group new non-text items join, until the next reply.
    open_group: Option<usize>,
    started: u64,
    /// The latest time of any line folded into it.
    last: u64,
    /// The time of the last line folded into it, earlier than `last` when
    /// the system clock moved backward.
    written: u64,
    ended: Option<(Ending, u64)>,
    calls: u64,
    step: u64,
    /// The message whose raw arguments arrived last.
    message: Option<String>,
    /// How many non-empty `text_completed` each message has had.
    parts: HashMap<String, usize>,
    /// The turn's usage, delegates' copies included.
    pub(crate) spend: format::Spend,
    /// A failed model call waiting to retry, with the number of the attempt
    /// about to be made.
    retry: Option<PendingRetry>,
    /// The `assistant_message_started` lines of the model request in flight:
    /// a start after a failed call continues the count, any other restarts it.
    attempts: u32,
    /// The `seq` of the first line folded into the card: the source of
    /// its bubble's rows.
    first_seq: Option<contract::Seq>,
    /// One per entry: the `seq` of the line that added it.
    entry_seqs: Vec<Option<contract::Seq>>,
    /// The `seq` of the line that closed the card.
    end_seq: Option<contract::Seq>,
    /// Checked call notes that arrived while no note was being written, held
    /// until the `compaction_completed` that names them.
    held_call_notes: Vec<compaction::Part>,
}

/// How a turn ended.
#[derive(Debug, Clone)]
enum Ending {
    /// Its `turn_completed`.
    Done(TurnCompleted),
    /// Fiber stopped before it completed.
    CutShort,
}

impl Turn {
    /// A turn started at `ts` by `prompts`.
    pub(crate) fn new(prompts: Vec<images::Prompt>, ts: u64) -> Self {
        Self {
            prompts,
            started: ts,
            last: ts,
            written: ts,
            ..Self::default()
        }
    }

    /// The part of a running turn on a page that begins at its step `step`:
    /// no prompt bubble, and the step count it has reached.
    pub(crate) fn part(step: u64) -> Self {
        Self {
            step,
            ..Self::default()
        }
    }

    /// Ends the open group at a page cut.
    pub(crate) fn end_group(&mut self) {
        self.open_group = None;
    }

    /// Whether the turn is still running.
    pub(crate) fn is_open(&self) -> bool {
        self.ended.is_none()
    }

    /// Whether the turn ended with a `turn_completed` line, which draws
    /// its completed outcome rather than the cut-short line.
    pub(crate) fn is_done(&self) -> bool {
        matches!(self.ended.as_ref(), Some((Ending::Done(_), _)))
    }

    /// Closes the card.
    pub(crate) fn complete(&mut self, done: TurnCompleted, ts: u64) {
        self.ended = Some((Ending::Done(done), ts));
    }

    /// Pushes a labelled rule (a steering message, the person's answers or
    /// a non-driver message), ending the open group above it; the next call
    /// or thought opens a new group (`docs/tui.md`, "Tool groups and the
    /// ledger").
    fn push_rule(&mut self, rule: Entry) {
        self.open_group = None;
        self.entries.push(rule);
    }

    /// A steering message, in place; it ends the group above it.
    pub(crate) fn steer(&mut self, text: String, images: Vec<crate::image::Part>, ts: u64) {
        self.push_rule(Entry::Steer(steer::Steered::with_images(text, images, ts)));
    }

    /// `step_started`.
    pub(crate) fn step_started(&mut self) {
        self.step = self.step.saturating_add(1);
        self.attempts = 0;
    }

    /// `assistant_message_completed`: whatever it was still emitting is no
    /// longer in flight; false when nothing was.
    pub(crate) fn message_completed(&mut self, action: &str) -> bool {
        let mut dropped = false;
        for group in self.groups_mut() {
            let before = group.streaming.len();
            group.streaming.retain(|call| call.message != action);
            dropped |= group.streaming.len() != before;
        }
        dropped
    }

    /// `assistant_message_delta`: appends to the message's reply, or starts
    /// a new one once a group has opened after it; false when empty.
    pub(crate) fn text_delta(&mut self, action: &str, text: &str, fold: &mut Fold) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.note_text(action, text, false) {
            return true;
        }
        let mut found = None;
        for entry in self.entries.iter_mut().rev() {
            match entry {
                Entry::Reply { action: has, reply } if has == action => {
                    found = Some(reply);
                    break;
                }
                Entry::Group(_) | Entry::Band(_) => break,
                Entry::Reply { .. }
                | Entry::Steer(_)
                | Entry::Aside(_)
                | Entry::Answers(_)
                | Entry::Message(_) => {}
            }
        }
        match found {
            Some(reply) => reply.push(text),
            None => self.reply(action, text.to_owned(), fold),
        }
        true
    }

    /// The replies whose text only streamed, as `(action, text)`: no
    /// `text_completed` has replaced them, and the log, which keeps no
    /// deltas, cannot give them back.
    pub(crate) fn streamed_only(&self) -> Vec<(String, String)> {
        self.entries
            .iter()
            .filter_map(|entry| {
                if let Entry::Reply { action, reply } = entry
                    && !self.parts.contains_key(action)
                {
                    Some((action.clone(), reply.text().to_owned()))
                } else {
                    None
                }
            })
            .collect()
    }

    /// `text_completed`: the message's next text part replaces the reply
    /// streamed for it, or is a new reply. An empty part shows nothing,
    /// and is false.
    pub(crate) fn text_completed(&mut self, action: &str, text: String, fold: &mut Fold) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.note_text(action, &text, true) {
            return true;
        }
        let part = self.parts.entry(action.to_owned()).or_default();
        let nth = *part;
        *part = part.saturating_add(1);
        let found = self
            .entries
            .iter_mut()
            .enumerate()
            .filter_map(|(at, entry)| match entry {
                Entry::Reply { action: has, reply } if has == action => Some((at, reply)),
                Entry::Reply { .. }
                | Entry::Steer(_)
                | Entry::Group(_)
                | Entry::Aside(_)
                | Entry::Band(_)
                | Entry::Answers(_)
                | Entry::Message(_) => None,
            })
            .nth(nth);
        match found {
            Some((at, reply)) => {
                reply.set(text);
                self.below_logged(at);
            }
            None => self.reply(action, text, fold),
        }
        true
    }

    /// Moves the streamed reply at entry `at` below what the log holds
    /// before it: thinking the provider streamed no text for, and calls whose
    /// arguments did not stream, reach the log only once the reply has
    /// streamed, so they were placed under it. They join the group above the
    /// reply, as they do when the log is read back (`docs/tui.md`,
    /// "Thinking"). What is still streaming follows the text and stays.
    fn below_logged(&mut self, mut at: usize) {
        let mut next = at.saturating_add(1);
        while let Some(entry) = self.entries.get(next) {
            let &Entry::Group(index) = entry else {
                next = next.saturating_add(1);
                continue;
            };
            let Some(group) = self.groups.get_mut(index).filter(|group| group.is_logged()) else {
                next = next.saturating_add(1);
                continue;
            };
            let split = group.is_streaming().then(|| group.take_logged());
            let above = match at.checked_sub(1).and_then(|at| self.entries.get(at)) {
                Some(&Entry::Group(above)) => Some(above),
                _ => None,
            };
            let seq = self.entry_seqs.get(next).copied().flatten();
            if split.is_none() && self.open_group == Some(index) {
                self.open_group = None;
            }
            match (above, split) {
                (Some(above), Some(taken)) => {
                    if let Some(group) = self.groups.get_mut(above) {
                        group.absorb(taken);
                    }
                    next = next.saturating_add(1);
                }
                (Some(above), None) => {
                    self.entries.remove(next);
                    if next < self.entry_seqs.len() {
                        self.entry_seqs.remove(next);
                    }
                    let moved = self.remove_group(index);
                    let above = above.saturating_sub(usize::from(above > index));
                    if let Some(group) = self.groups.get_mut(above) {
                        group.absorb(moved);
                    }
                }
                (None, split) => {
                    let entry = match split {
                        Some(taken) => {
                            self.groups.push(taken);
                            next = next.saturating_add(1);
                            Entry::Group(self.groups.len().saturating_sub(1))
                        }
                        None => {
                            if next < self.entry_seqs.len() {
                                self.entry_seqs.remove(next);
                            }
                            self.entries.remove(next)
                        }
                    };
                    self.entries.insert(at, entry);
                    if at <= self.entry_seqs.len() {
                        self.entry_seqs.insert(at, seq);
                    }
                    at = at.saturating_add(1);
                    next = next.saturating_add(1);
                }
            }
        }
    }

    /// Takes the group at `index` out of the card, renumbering the later ones.
    /// Its entry is already gone.
    fn remove_group(&mut self, index: usize) -> Group {
        for entry in &mut self.entries {
            if let Entry::Group(other) = entry
                && *other > index
            {
                *other = other.saturating_sub(1);
            }
        }
        if let Some(open) = &mut self.open_group
            && *open > index
        {
            *open = open.saturating_sub(1);
        }
        self.groups.remove(index)
    }

    /// A new reply, which ends the open group.
    fn reply(&mut self, action: &str, text: String, fold: &mut Fold) {
        self.entries.push(Entry::Reply {
            action: action.to_owned(),
            reply: markdown::Reply::new(text, fold.id()),
        });
        self.open_group = None;
    }

    /// `tool_call_arguments_delta` under message `action`.
    pub(crate) fn arguments_delta(
        &mut self,
        action: &str,
        delta: ToolCallArgumentsDelta,
        ts: u64,
        fold: &mut Fold,
    ) {
        self.message = Some(action.to_owned());
        for group in self.groups_mut() {
            if let Some(call) = group
                .streaming
                .iter_mut()
                .find(|call| call.message == action && call.index == delta.index)
            {
                call.text.push_str(&delta.text);
                if delta.name.is_some() {
                    call.name = delta.name;
                }
                group.touch(ts);
                return;
            }
        }
        let group = self.group(ts, fold);
        group.streaming.push(Streaming {
            message: action.to_owned(),
            index: delta.index,
            name: delta.name,
            text: delta.text,
        });
    }

    /// `reasoning_started`: a thinking block joins the open group; false
    /// when it already has.
    pub(crate) fn reasoning_started(&mut self, action: &str, ts: u64, fold: &mut Fold) -> bool {
        if self
            .groups_mut()
            .any(|group| group.thought(action).is_some())
        {
            return false;
        }
        let step = self.step;
        let group = self.group(ts, fold);
        group.key.get_or_insert_with(|| action.to_owned());
        group.section(step).thoughts.push(Thought {
            id: target_id(action),
            action: action.to_owned(),
            started: ts,
            ..Thought::default()
        });
        true
    }

    /// `reasoning_delta`; false when the block was never started here.
    pub(crate) fn reasoning_delta(&mut self, action: &str, text: &str, ts: u64) -> bool {
        self.groups_mut().any(|group| {
            group.thought(action).is_some_and(|thought| {
                thought.text.push_str(text);
                true
            }) && group.touched(ts)
        })
    }

    /// `reasoning_completed`; false when the block was never started here.
    pub(crate) fn reasoning_completed(&mut self, action: &str, text: String, ts: u64) -> bool {
        let mut text = Some(text);
        self.groups_mut().any(|group| {
            group.thought(action).is_some_and(|thought| {
                thought.text = text.take().unwrap_or_default();
                thought.ended = Some(ts);
                true
            }) && group.touched(ts)
        })
    }

    /// `tool_call_requested`: the call joins the group whose raw arguments
    /// announced it, the lowest index of the latest message, else the open
    /// group.
    pub(crate) fn call_requested(
        &mut self,
        action: &str,
        requested: ToolCallRequested,
        ts: u64,
        fold: &mut Fold,
        recipients: &Recipients<'_>,
    ) {
        self.calls = self.calls.saturating_add(1);
        let message = self.message.clone();
        let announced = self
            .groups
            .iter()
            .enumerate()
            .flat_map(|(at, group)| {
                group
                    .streaming
                    .iter()
                    .filter(|call| Some(&call.message) == message.as_ref())
                    .map(move |call| (call.index, at))
            })
            .min();
        let step = self.step;
        let group = match announced.and_then(|(index, at)| Some(index).zip(self.groups.get_mut(at)))
        {
            Some((index, group)) => {
                group
                    .streaming
                    .retain(|call| Some(&call.message) != message.as_ref() || call.index != index);
                group.touch(ts);
                group
            }
            None => self.group(ts, fold),
        };
        group.key.get_or_insert_with(|| action.to_owned());
        let arguments = match requested.repair {
            Some(repair) => Value::Object(repair.repaired),
            None => requested.arguments,
        };
        // An inner call keeps its outer call's id, so the ledger nests
        // it under that call; a command-anchored inner or no anchor
        // keeps none and stays top-level.
        let outer_action_id = requested.ran_by.and_then(|ran_by| match ran_by.anchor {
            Anchor::OuterCall(id) => Some(id),
            Anchor::Command(_) => None,
        });
        let recipient = recipients.of(&requested.name, &arguments);
        group.section(step).calls.push(Call {
            id: target_id(action),
            action: action.to_owned(),
            name: requested.name,
            arguments,
            recipient,
            outer_action_id,
            ..Call::default()
        });
    }

    /// `tool_call_started`; false when the call is not in this turn.
    pub(crate) fn call_started(&mut self, action: &str, ts: u64) -> bool {
        self.groups_mut().any(|group| {
            group.call(action).is_some_and(|call| {
                call.timing = group::Timing::Started(ts);
                true
            }) && group.touched(ts)
        })
    }

    /// The arguments a `before_tool` hook rewrote for `action`, and the
    /// extensions that took attribution (`docs/events.md`, "`changed_by`"):
    /// the call's arguments become the rewrite, so every reader of them
    /// agrees. An empty list names no one. Timing and `asking` stay;
    /// nothing changes when the call is not in this turn.
    pub(crate) fn rewritten(
        &mut self,
        action: &str,
        arguments: serde_json::Map<String, Value>,
        changed_by: Option<Vec<String>>,
    ) {
        if let Some(call) = self.groups_mut().find_map(|group| group.call(action)) {
            call.arguments = Value::Object(arguments);
            call.changed_by = changed_by.filter(|names| !names.is_empty());
        }
    }

    /// `tool_call_completed`; false when the call is not in this turn.
    /// `session` stamps the call's images with their segment, so one
    /// path in two segments draws two images.
    pub(crate) fn call_completed(
        &mut self,
        session: &contract::SessionId,
        action: &str,
        done: &ToolCallCompleted,
        ts: u64,
    ) -> bool {
        self.groups_mut().any(|group| {
            group.call(action).is_some_and(|call| {
                call.status = Some(done.status);
                call.changes = done.changes.clone().unwrap_or_default();
                // Details ride as JSON text and parse when the call
                // opens, never on load. A `null` details counts as
                // none: the views fall back to the content, never to
                // a `content` argument.
                let content = format::content_text(done);
                call.result = Some(Box::new(group::CallResult {
                    details: done
                        .details
                        .clone()
                        .filter(|details| !details.is_null())
                        .map(|details| details.to_string()),
                    artifact: done.artifact.clone(),
                    kept: done.kept.clone(),
                    signal: done
                        .process
                        .as_ref()
                        .and_then(|process| process.signal.clone()),
                    headline: format::headline(done),
                    content,
                    protected: done
                        .protected_paths
                        .as_ref()
                        .map(|report| report.warning_lines())
                        .unwrap_or_default(),
                }));
                call.exit = done.process.as_ref().and_then(|process| process.exit_code);
                if let group::Timing::Started(started) = call.timing {
                    call.timing = group::Timing::Took(ts.saturating_sub(started));
                }
                call.lines = call.content().lines().count() as u64;
                call.images = crate::image::parts(session, &done.content);
                true
            }) && group.touched(ts)
        })
    }

    /// `permission_requested` (`asking`) or `permission_resolved` for a
    /// call; false when the call is not in this turn.
    pub(crate) fn permission(&mut self, action: &str, asking: bool) -> bool {
        self.groups_mut().any(|group| {
            group.call(action).is_some_and(|call| {
                call.asking = asking;
                true
            })
        })
    }

    /// The open group, or a new one started at `ts`.
    fn group(&mut self, ts: u64, fold: &mut Fold) -> &mut Group {
        let at = match self.open_group {
            Some(at) => at,
            None => {
                self.groups.push(Group {
                    open: fold.ledgers,
                    first: ts,
                    ..Group::default()
                });
                let at = self.groups.len().saturating_sub(1);
                self.entries.push(Entry::Group(at));
                self.open_group = Some(at);
                at
            }
        };
        #[expect(
            clippy::indexing_slicing,
            reason = "`open_group` only ever holds an index into `groups`"
        )]
        let group = &mut self.groups[at];
        group.touch(ts);
        group
    }

    /// The card's groups.
    pub(crate) fn groups(&self) -> impl Iterator<Item = &Group> {
        self.groups.iter()
    }

    /// The card's groups, to change.
    pub(crate) fn groups_mut(&mut self) -> impl Iterator<Item = &mut Group> {
        self.groups.iter_mut()
    }

    /// Toggles what `target` opens, returning its new state when found.
    pub(crate) fn toggle(&mut self, target: Target) -> Option<bool> {
        match target {
            Target::Group(id) => {
                let group = self
                    .groups
                    .iter_mut()
                    .find(|group| group.key.as_deref().is_some_and(|key| target_id(key) == id))?;
                group.open = !group.open;
                Some(group.open)
            }
            Target::Thought(id) => {
                let thought = self
                    .groups
                    .iter_mut()
                    .flat_map(|group| group.sections.iter_mut())
                    .flat_map(|section| section.thoughts.iter_mut())
                    .find(|thought| thought.id == id)?;
                thought.open = !thought.open;
                Some(thought.open)
            }
            Target::Call(id) => {
                let call = self
                    .groups
                    .iter_mut()
                    .flat_map(|group| group.sections.iter_mut())
                    .flat_map(|section| section.calls.iter_mut())
                    .find(|call| call.id == id)?;
                call.open = !call.open;
                Some(call.open)
            }
            Target::Note(id) => self.entries.iter_mut().find_map(|entry| match entry {
                Entry::Band(band) => band.toggle(Target::Note(id)),
                Entry::Reply { .. }
                | Entry::Steer(_)
                | Entry::Group(_)
                | Entry::Aside(_)
                | Entry::Answers(_)
                | Entry::Message(_) => None,
            }),
            Target::Orphans(_) | Target::Summary(_) => {
                self.entries.iter_mut().find_map(|entry| match entry {
                    Entry::Aside(aside) => aside.toggle(target),
                    Entry::Reply { .. }
                    | Entry::Steer(_)
                    | Entry::Group(_)
                    | Entry::Band(_)
                    | Entry::Answers(_)
                    | Entry::Message(_) => None,
                })
            }
            Target::Login
            | Target::Image(_)
            | Target::Copy { .. }
            | Target::CallView(_)
            | Target::Shell(_) => None,
        }
    }

    /// Sets what `target` opens to `open`; false when it is not in this turn.
    pub(crate) fn set_open(&mut self, target: &Target, open: bool) -> bool {
        self.groups
            .iter_mut()
            .any(|group| group.set_open(target, open))
            || self.entries.iter_mut().any(|entry| match entry {
                Entry::Aside(aside) => aside.set_open(target, open),
                Entry::Band(band) => band.set_open(target, open),
                Entry::Reply { .. }
                | Entry::Steer(_)
                | Entry::Group(_)
                | Entry::Answers(_)
                | Entry::Message(_) => false,
            })
    }

    /// `assistant_message_started`: one more attempt of the request.
    fn message_started(&mut self) {
        self.attempts = self.attempts.saturating_add(1);
    }

    /// `retry_scheduled`: the retry pends, and the open group counts the
    /// call that failed.
    fn retry(&mut self, retry: RetryScheduled, ts: u64, fold: &mut Fold) {
        let step = self.step;
        let code = format::code(&retry.code);
        let failed = self.attempts;
        self.group(ts, fold)
            .section(step)
            .failed
            .push((code, failed));
        self.retry = Some(PendingRetry {
            retry,
            attempt: failed.saturating_add(1),
            ts,
        });
    }
}

/// What the terminal holds about a message call's recipient, read when the
/// call folds: the held name of each session and the held description of
/// each delegate. It reads no hub state and no `App`; the owner of the
/// fold lends it.
pub(crate) struct Recipients<'a> {
    pub(crate) sessions: &'a HashMap<SessionId, String>,
    /// The delegates held so far.
    pub(crate) delegates: &'a Delegates,
    /// A history fold's page-local starts, read before `delegates`; none
    /// on the live path.
    pub(crate) page: Option<&'a Delegates>,
}

impl Recipients<'_> {
    /// A `session_message` call's held session name, or a
    /// `delegate_message` call's held delegate description, for the `id`
    /// the call names; none for any other call. Only an empty text counts
    /// as not held: a name of only whitespace is held and drawn as it is.
    pub(crate) fn of(&self, name: &str, arguments: &Value) -> Option<String> {
        let id = arguments.get("id")?.as_str()?;
        let held = match format::kind(name, arguments) {
            format::Kind::SessionMessage => self
                .sessions
                .get(&SessionId(id.to_owned()))
                .map(String::as_str),
            format::Kind::DelegateMessage => {
                let job = JobId(id.to_owned());
                self.page
                    .and_then(|page| page.get(&job))
                    .or_else(|| self.delegates.get(&job))
            }
            format::Kind::Read
            | format::Kind::Search
            | format::Kind::List
            | format::Kind::Edit
            | format::Kind::Write
            | format::Kind::Shell
            | format::Kind::Delegate
            | format::Kind::DelegateModels
            | format::Kind::Jobs
            | format::Kind::Ask(_)
            | format::Kind::Fetch
            | format::Kind::Web
            | format::Kind::Skill
            | format::Kind::Tools
            | format::Kind::Session
            | format::Kind::Notes
            | format::Kind::Other => None,
        }?;
        (!held.is_empty()).then(|| held.to_owned())
    }
}

/// The stopped-job names preserved in a rewind's start note, sorted as
/// they appear on the rewind line.
fn stopped_jobs_from_rewind_note(note: &str) -> Vec<String> {
    let Some((_, listed)) = note
        .split_once("Jobs that were running when this conversation was rewound were stopped:\n")
    else {
        return Vec::new();
    };
    let mut jobs: Vec<String> = listed
        .lines()
        .take_while(|line| line.starts_with("- "))
        .filter_map(|line| {
            let job = line.strip_prefix("- ")?;
            Some(
                job.split_once(": ")
                    .map_or(job, |(_, description)| description)
                    .to_owned(),
            )
        })
        .collect();
    jobs.sort();
    jobs.dedup();
    jobs
}

/// Folds one line of the attached session's stream into `turns`; false
/// when it changed no card.
pub(crate) fn fold_line(
    turns: &mut Vec<Turn>,
    fold: &mut Fold,
    envelope: &Envelope,
    recipients: &Recipients<'_>,
) -> bool {
    let action = envelope.action_id.as_ref().map(|id| id.0.as_str());
    let ts = envelope.ts;
    let kind = envelope.kind();
    crash::before_line(fold, envelope);
    if kind == EventKind::SessionStarted
        && let Some(started) = read!(envelope, SessionStarted)
        && let Some(rewind) = started.rewind
    {
        let jobs = stopped_jobs_from_rewind_note(&rewind.note);
        let jobs = if jobs.is_empty() {
            String::new()
        } else {
            format!(" · jobs stopped: {}", jobs.join(", "))
        };
        let line = format!("⟲ {} · nothing restored{jobs}", envelope.session_id.0);
        let aside = match rewind.summary {
            Some(summary) => crash::Aside::Rewind {
                id: fold.id(),
                line,
                summary,
                open: false,
            },
            None => crash::Aside::Line(Line::raw(line)),
        };
        crash::place(turns, fold, aside);
        return true;
    }
    // A new attempt ends the wait to retry, even before its first delta.
    if matches!(
        kind,
        EventKind::AssistantMessageStarted
            | EventKind::AssistantMessageDelta
            | EventKind::TextCompleted
            | EventKind::ReasoningStarted
            | EventKind::TurnCompleted
            | EventKind::ToolCallRequested
            | EventKind::ToolCallArgumentsDelta
            | EventKind::ToolCallStarted
            | EventKind::ToolCallDelta
            | EventKind::ToolCallCompleted
    ) && let Some(turn) = open(turns)
    {
        turn.retry = None;
    }
    // The request ends at a compaction, whose note request is its own, and at a
    // call that completed; a failed call is the request's retry.
    let request_ended = kind == EventKind::CompactionStarted
        || (kind == EventKind::AssistantMessageCompleted
            && read!(envelope, AssistantMessageCompleted)
                .is_some_and(|done| done.outcome != MessageOutcome::Failed));
    if request_ended && let Some(turn) = open(turns) {
        turn.attempts = 0;
    }
    let changed = match kind {
        EventKind::TurnStarted => read!(envelope, TurnStarted).is_some_and(|started| {
            let prompts = started
                .input
                .iter()
                .filter_map(|input| match input {
                    InputItem::Message {
                        content, sender, ..
                    } if sender.origin == Origin::Driver => {
                        Some(images::prompt_of(&envelope.session_id, content))
                    }
                    InputItem::Message { .. }
                    | InputItem::ShellCommand { .. }
                    | InputItem::Jobs { .. }
                    | InputItem::Compaction { .. }
                    | InputItem::Rewind { .. }
                    | InputItem::Unknown => None,
                })
                .collect();
            let messages = started
                .input
                .iter()
                .filter_map(|input| match input {
                    InputItem::Message {
                        content, sender, ..
                    } => message_of(&envelope.session_id, sender, content, ts),
                    InputItem::ShellCommand { .. }
                    | InputItem::Jobs { .. }
                    | InputItem::Compaction { .. }
                    | InputItem::Rewind { .. }
                    | InputItem::Unknown => None,
                })
                .collect::<Vec<_>>();
            let mut turn = Turn::new(prompts, ts);
            turn.entries
                .extend(messages.into_iter().map(Entry::Message));
            turns.push(turn);
            true
        }),
        EventKind::TurnCompleted => read!(envelope, TurnCompleted).is_some_and(|done| {
            open(turns).is_some_and(|turn| {
                turn.complete(done, ts);
                true
            })
        }),
        EventKind::UsageRecorded => read!(envelope, UsageRecorded).is_some_and(|line| {
            // A line folds where its generation already is, so a late
            // correction updates a closed card; else into the open turn.
            let known = turns
                .iter()
                .rposition(|turn| turn.spend.holds(&line.generation_id));
            // A new call, not a correction, may size a compaction. Only one
            // under an action is a request: the reviewer's and an
            // extension's calls belong to none (`docs/events.md`,
            // `usage_recorded`).
            let sized =
                known.is_none() && envelope.action_id.is_some() && compaction::sized(turns, &line);
            let turn = match known {
                Some(at) => turns.get_mut(at),
                None => open(turns),
            };
            turn.is_some_and(|turn| {
                turn.spend.record(None, line);
                true
            }) || sized
        }),
        EventKind::SteeringApplied => read!(envelope, SteeringApplied).is_some_and(|applied| {
            open(turns).is_some_and(|turn| {
                if applied.sender.origin == Origin::Driver {
                    turn.steer(
                        text_of(&applied.content),
                        crate::image::parts(&envelope.session_id, &applied.content),
                        ts,
                    );
                } else if let Some(message) =
                    message_of(&envelope.session_id, &applied.sender, &applied.content, ts)
                {
                    turn.push_rule(Entry::Message(message));
                }
                true
            })
        }),
        EventKind::StepStarted => {
            if let Some(turn) = open(turns) {
                turn.step_started();
            }
            false
        }
        EventKind::AssistantMessageStarted => {
            if let Some(turn) = open(turns) {
                turn.message_started();
            }
            false
        }
        EventKind::RetryScheduled => read!(envelope, RetryScheduled).is_some_and(|retry| {
            open(turns).is_some_and(|turn| {
                turn.retry(retry, ts, fold);
                true
            })
        }),
        EventKind::McpServerFailed
        | EventKind::FiberStarted
        | EventKind::FiberExited
        | EventKind::JobStarted
        | EventKind::JobCompleted
        | EventKind::KeeperStarted
        | EventKind::KeeperBound
        | EventKind::Rewound => crash::fold(turns, fold, envelope),
        EventKind::PreambleBuilt
        | EventKind::CompactionStarted
        | EventKind::CompactionCompleted
        | EventKind::ContextNudged => compaction::fold(turns, fold, envelope),
        // Interaction lines name their calls in the payload, not the
        // envelope.
        EventKind::InteractionRequested | EventKind::InteractionResolved => {
            answers::fold(turns, envelope)
        }
        EventKind::SessionStarted
        | EventKind::ReviewerDisabled
        | EventKind::WorkspaceIdentified
        | EventKind::Moved
        | EventKind::SteeringQueue
        | EventKind::ShellCommand
        | EventKind::ShellCommandStarted
        | EventKind::ShellCommandDelta
        | EventKind::DirectoryAdded
        | EventKind::SessionNamed
        | EventKind::Archived
        | EventKind::Clients
        | EventKind::SessionStatus
        | EventKind::ContextAdded
        | EventKind::AssistantMessageDelta
        | EventKind::AssistantMessageCompleted
        | EventKind::TextCompleted
        | EventKind::ToolCallArgumentsDelta
        | EventKind::ReasoningStarted
        | EventKind::ReasoningDelta
        | EventKind::ReasoningCompleted
        | EventKind::ToolCallRequested
        | EventKind::ToolCallStarted
        | EventKind::ToolCallDelta
        | EventKind::ToolCallCompleted
        | EventKind::PermissionRequested
        | EventKind::PermissionResolved
        | EventKind::RepositoryCodeOffered
        | EventKind::RepositoryCodeResolved
        | EventKind::QuotaNoticed
        | EventKind::QuotaRearmed
        | EventKind::Notice
        | EventKind::ModelChanged
        | EventKind::OpeningMessage
        | EventKind::InstructionFile
        | EventKind::DateChanged
        | EventKind::SkillsChanged
        | EventKind::SkillsResent
        | EventKind::ReviewerKept
        | EventKind::McpServerReady
        | EventKind::Reloaded
        | EventKind::ExtensionsLoaded
        | EventKind::ExtensionStateSet
        | EventKind::ExtensionStateUnset
        | EventKind::ExtensionUi
        | EventKind::ExtensionMessage
        | EventKind::ExtensionLog
        | EventKind::ExtensionExec
        | EventKind::DelegateStarted
        | EventKind::JobDelta
        | EventKind::JobLine
        | EventKind::DelegateFinished
        | EventKind::JobsPendingNotified
        | EventKind::CommandAccepted
        | EventKind::CommandRejected
        | EventKind::Unknown(_) => {
            action.is_some_and(|action| fold_action(turns, fold, envelope, action, recipients))
        }
    };
    let compact_note_changed = if kind == EventKind::ToolCallCompleted {
        compaction::fold(turns, fold, envelope)
    } else {
        false
    };
    let changed = changed || compact_note_changed;
    if let Some(turn) = open(turns) {
        turn.last = turn.last.max(ts);
        turn.written = ts;
    }
    changed
}

/// The turn still running, if any.
fn open(turns: &mut [Turn]) -> Option<&mut Turn> {
    turns.last_mut().filter(|turn| turn.is_open())
}

/// Folds a line about one action into `turns`; false when it changed no
/// card.
fn fold_action(
    turns: &mut [Turn],
    fold: &mut Fold,
    envelope: &Envelope,
    action: &str,
    recipients: &Recipients<'_>,
) -> bool {
    let ts = envelope.ts;
    // Completions may follow their turn's end, so they search back
    // through every card; streaming goes only to the open one.
    match envelope.kind() {
        EventKind::ToolCallStarted => {
            // A payload that does not decode still starts its call.
            let mut rewrite = read!(envelope, ToolCallStarted)
                .and_then(|started| Some((started.arguments?, started.changed_by)));
            turns.iter_mut().rev().any(|turn| {
                let started = turn.call_started(action, ts);
                if started && let Some((arguments, changed_by)) = rewrite.take() {
                    turn.rewritten(action, arguments, changed_by);
                }
                started
            })
        }
        EventKind::ToolCallCompleted => read!(envelope, ToolCallCompleted).is_some_and(|done| {
            turns
                .iter_mut()
                .rev()
                .any(|turn| turn.call_completed(&envelope.session_id, action, &done, ts))
        }),
        EventKind::PermissionRequested | EventKind::PermissionResolved => {
            let asking = envelope.kind() == EventKind::PermissionRequested;
            // A reviewed call's decision with no request holds the
            // rewrite no `tool_call_started` does when the call is denied.
            let mut rewrite = if asking {
                None
            } else {
                read!(envelope, PermissionResolved)
                    .and_then(|resolved| resolved.call)
                    .and_then(|call| Some((call.arguments?, call.changed_by)))
            };
            turns.iter_mut().rev().any(|turn| {
                let found = turn.permission(action, asking);
                if found && let Some((arguments, changed_by)) = rewrite.take() {
                    turn.rewritten(action, arguments, changed_by);
                }
                found
            })
        }
        EventKind::ReasoningCompleted => read!(envelope, ReasoningCompleted).is_some_and(|done| {
            let mut text = Some(done.text);
            turns
                .iter_mut()
                .rev()
                .any(|turn| turn.reasoning_completed(action, text.take().unwrap_or_default(), ts))
        }),
        EventKind::ReviewerDisabled => false,
        kind @ (EventKind::FiberStarted
        | EventKind::FiberExited
        | EventKind::SessionStarted
        | EventKind::WorkspaceIdentified
        | EventKind::Rewound
        | EventKind::Moved
        | EventKind::TurnStarted
        | EventKind::StepStarted
        | EventKind::TurnCompleted
        | EventKind::SteeringApplied
        | EventKind::SteeringQueue
        | EventKind::ShellCommand
        | EventKind::ShellCommandStarted
        | EventKind::ShellCommandDelta
        | EventKind::DirectoryAdded
        | EventKind::SessionNamed
        | EventKind::Archived
        | EventKind::Clients
        | EventKind::SessionStatus
        | EventKind::ContextAdded
        | EventKind::AssistantMessageStarted
        | EventKind::AssistantMessageDelta
        | EventKind::AssistantMessageCompleted
        | EventKind::TextCompleted
        | EventKind::ToolCallArgumentsDelta
        | EventKind::ReasoningStarted
        | EventKind::ReasoningDelta
        | EventKind::ToolCallRequested
        | EventKind::ToolCallDelta
        | EventKind::InteractionRequested
        | EventKind::InteractionResolved
        | EventKind::RepositoryCodeOffered
        | EventKind::RepositoryCodeResolved
        | EventKind::UsageRecorded
        | EventKind::QuotaNoticed
        | EventKind::QuotaRearmed
        | EventKind::RetryScheduled
        | EventKind::Notice
        | EventKind::PreambleBuilt
        | EventKind::ModelChanged
        | EventKind::OpeningMessage
        | EventKind::InstructionFile
        | EventKind::DateChanged
        | EventKind::SkillsChanged
        | EventKind::CompactionStarted
        | EventKind::CompactionCompleted
        | EventKind::SkillsResent
        | EventKind::ContextNudged
        | EventKind::ReviewerKept
        | EventKind::McpServerFailed
        | EventKind::McpServerReady
        | EventKind::Reloaded
        | EventKind::ExtensionsLoaded
        | EventKind::ExtensionStateSet
        | EventKind::ExtensionStateUnset
        | EventKind::ExtensionUi
        | EventKind::ExtensionMessage
        | EventKind::ExtensionLog
        | EventKind::ExtensionExec
        | EventKind::JobStarted
        | EventKind::DelegateStarted
        | EventKind::JobDelta
        | EventKind::JobLine
        | EventKind::DelegateFinished
        | EventKind::JobCompleted
        | EventKind::JobsPendingNotified
        | EventKind::KeeperStarted
        | EventKind::KeeperBound
        | EventKind::CommandAccepted
        | EventKind::CommandRejected
        | EventKind::Unknown(_)) => {
            let Some(turn) = turns.last_mut().filter(|turn| turn.is_open()) else {
                return false;
            };
            match kind {
                EventKind::AssistantMessageCompleted => turn.message_completed(action),
                EventKind::AssistantMessageDelta => read!(envelope, TextDelta)
                    .is_some_and(|delta| turn.text_delta(action, &delta.text, fold)),
                EventKind::TextCompleted => read!(envelope, TextCompleted)
                    .is_some_and(|done| turn.text_completed(action, done.text, fold)),
                EventKind::ToolCallArgumentsDelta => read!(envelope, ToolCallArgumentsDelta)
                    .is_some_and(|delta| {
                        turn.arguments_delta(action, delta, ts, fold);
                        true
                    }),
                EventKind::ReasoningStarted => turn.reasoning_started(action, ts, fold),
                EventKind::ReasoningDelta => read!(envelope, TextDelta)
                    .is_some_and(|delta| turn.reasoning_delta(action, &delta.text, ts)),
                EventKind::ToolCallRequested => {
                    read!(envelope, ToolCallRequested).is_some_and(|requested| {
                        turn.call_requested(action, requested, ts, fold, recipients);
                        true
                    })
                }
                EventKind::FiberStarted
                | EventKind::FiberExited
                | EventKind::SessionStarted
                | EventKind::WorkspaceIdentified
                | EventKind::Rewound
                | EventKind::Moved
                | EventKind::TurnStarted
                | EventKind::StepStarted
                | EventKind::TurnCompleted
                | EventKind::SteeringApplied
                | EventKind::SteeringQueue
                | EventKind::ShellCommand
                | EventKind::ShellCommandStarted
                | EventKind::ShellCommandDelta
                | EventKind::DirectoryAdded
                | EventKind::SessionNamed
                | EventKind::Archived
                | EventKind::Clients
                | EventKind::SessionStatus
                | EventKind::ContextAdded
                | EventKind::AssistantMessageStarted
                | EventKind::ReasoningCompleted
                | EventKind::ToolCallStarted
                | EventKind::ToolCallDelta
                | EventKind::ToolCallCompleted
                | EventKind::PermissionRequested
                | EventKind::PermissionResolved
                | EventKind::InteractionRequested
                | EventKind::InteractionResolved
                | EventKind::RepositoryCodeOffered
                | EventKind::RepositoryCodeResolved
                | EventKind::UsageRecorded
                | EventKind::QuotaNoticed
                | EventKind::QuotaRearmed
                | EventKind::RetryScheduled
                | EventKind::Notice
                | EventKind::PreambleBuilt
                | EventKind::ModelChanged
                | EventKind::OpeningMessage
                | EventKind::InstructionFile
                | EventKind::DateChanged
                | EventKind::SkillsChanged
                | EventKind::CompactionStarted
                | EventKind::CompactionCompleted
                | EventKind::SkillsResent
                | EventKind::ContextNudged
                | EventKind::ReviewerKept
                | EventKind::McpServerFailed
                | EventKind::McpServerReady
                | EventKind::Reloaded
                | EventKind::ExtensionsLoaded
                | EventKind::ExtensionStateSet
                | EventKind::ExtensionStateUnset
                | EventKind::ExtensionUi
                | EventKind::ExtensionMessage
                | EventKind::ExtensionLog
                | EventKind::ExtensionExec
                | EventKind::JobStarted
                | EventKind::DelegateStarted
                | EventKind::JobDelta
                | EventKind::JobLine
                | EventKind::DelegateFinished
                | EventKind::JobCompleted
                | EventKind::JobsPendingNotified
                | EventKind::KeeperStarted
                | EventKind::KeeperBound
                | EventKind::CommandAccepted
                | EventKind::CommandRejected
                | EventKind::ReviewerDisabled
                | EventKind::Unknown(_) => false,
            }
        }
    }
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
