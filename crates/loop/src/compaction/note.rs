//! Owns the note request to the model, its recording, and the compaction run.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use contract::events::{
    BackgroundTail, CompactionCompleted, CompactionStarted, CompactionTrigger, ContextAdded,
    Control, Event, Note, Notice, Outcome, TurnCompleted, TurnOutcome,
};
use contract::provider::{
    CallError, Cost, CostLookup, Finish, Input, ModelCall, ModelRequest, Provider, Reply,
    ReplyAction,
};
use contract::shapes::Failure;
use contract::{ActionId, ErrorCode, TurnId};

use super::BackgroundCoverage;
use crate::lifecycle::Started;
use crate::prompt::{fill, message};
use crate::retry::Attempted;
use crate::{Error, Loop, cancel};

/// A completed background request, kept out of the event stream until the
/// loop can account for its usage or use its note.
pub(crate) struct BackgroundOutput {
    pub(crate) reply: Result<Reply, CallError>,
}

/// The accounting identity captured when a background request starts.
pub(crate) struct BackgroundUsage {
    pub(crate) turn: TurnId,
    pub(crate) model: String,
    pub(crate) prices: Option<Cost>,
    pub(crate) subscription: bool,
    pub(crate) lookup: Option<Arc<dyn CostLookup>>,
}

/// How a nonblocking poll of a background request ended.
pub(super) enum PollBackground {
    Pending,
    Ready(BackgroundOutput),
    Closed,
}

/// A request being written for a particular covered context.
pub(crate) struct BackgroundPending {
    pub(super) coverage: BackgroundCoverage,
    receiver: Receiver<BackgroundOutput>,
    call: Option<Arc<dyn ModelCall>>,
    ready: Option<BackgroundOutput>,
    pub(super) usage: BackgroundUsage,
    action: ActionId,
    usage_recorded: bool,
    invalidated: bool,
}

impl BackgroundPending {
    #[cfg(test)]
    pub(crate) fn from_receiver(
        coverage: BackgroundCoverage,
        receiver: Receiver<BackgroundOutput>,
        usage: BackgroundUsage,
    ) -> Self {
        Self {
            coverage,
            receiver,
            call: None,
            ready: None,
            usage,
            action: ActionId(crate::mint("a_")),
            usage_recorded: false,
            invalidated: false,
        }
    }

    pub(super) fn start(
        coverage: BackgroundCoverage,
        request: ModelRequest,
        provider: Arc<dyn Provider>,
        observe: Option<contract::diag::Observe>,
        usage: BackgroundUsage,
    ) -> Self {
        let action = ActionId(crate::mint("a_"));
        let call = match observe {
            Some(observe) => observe(&request, std::num::NonZeroU32::MIN),
            None => provider.call(&request),
        };
        let call: Arc<dyn ModelCall> = call.into();
        let worker_call = Arc::clone(&call);
        let (send, receiver) = mpsc::channel();
        thread::spawn(move || {
            let reply = worker_call.run(&mut |_| {});
            let _sent = send.send(BackgroundOutput { reply });
        });
        Self {
            coverage,
            receiver,
            call: Some(call),
            ready: None,
            usage,
            action,
            usage_recorded: false,
            invalidated: false,
        }
    }

    pub(super) fn invalidate(&mut self) {
        if self.invalidated {
            return;
        }
        self.invalidated = true;
        if self.ready.is_none()
            && let Some(call) = &self.call
        {
            call.cancel();
        }
    }

    pub(super) fn poll(&mut self) -> PollBackground {
        if self.ready.is_some() {
            return PollBackground::Pending;
        }
        match self.receiver.try_recv() {
            Ok(output) => PollBackground::Ready(output),
            Err(TryRecvError::Empty) => PollBackground::Pending,
            Err(TryRecvError::Disconnected) => PollBackground::Closed,
        }
    }

    pub(super) fn cache(&mut self, output: BackgroundOutput) {
        self.ready = Some(output);
    }

    pub(super) fn take_ready(&mut self) -> Option<BackgroundOutput> {
        self.ready.take()
    }

    pub(super) fn action(&self) -> &ActionId {
        &self.action
    }

    // This guard only changes how long an already-accounted cached result is
    // retained in internal invalidated state; it changes no event or usage
    // visible to a consumer.
    #[cfg_attr(false, mutants::skip)]
    pub(super) fn has_ready(&self) -> bool {
        self.ready.is_some()
    }

    // Each receiver result is recorded once before it is cached, and cached
    // results do not re-enter usage recording. This guard changes no usage
    // event visible to a consumer.
    #[cfg_attr(false, mutants::skip)]
    pub(super) fn usage_recorded(&self) -> bool {
        self.usage_recorded
    }

    // The one-shot receiver path never needs to record a cached result again;
    // setting this internal marker changes no usage event visible to a consumer.
    #[cfg_attr(false, mutants::skip)]
    pub(super) fn mark_usage_recorded(&mut self) {
        self.usage_recorded = true;
    }
}

/// The request for the note: `compaction-note`, then `compaction-focus` when there
/// are instructions.
pub(crate) fn note_request_text(session_log: &str, instructions: Option<&str>) -> String {
    let mut text = fill(message("compaction-note"), &[("session_log", session_log)]);
    if let Some(instructions) = instructions {
        text.push_str("\n\n");
        text.push_str(&fill(
            message("compaction-focus"),
            &[("instructions", instructions)],
        ));
    }
    text
}

/// The turn's end when a compaction was cancelled: a person cancelled the turn.
pub(super) fn cancelled(outcome: Outcome) -> Option<TurnCompleted> {
    (outcome == Outcome::Cancelled).then(|| crate::ended(TurnOutcome::Interrupted, None))
}

/// What the note request came to.
pub(super) enum Noted {
    /// The reply is the note; its message action carries it.
    Note {
        action: ActionId,
        tail: Option<BackgroundTail>,
    },
    /// A `before_compaction` hook wrote the note instead; no note request
    /// was made.
    Hook {
        note_text: String,
        extension: String,
        state: Vec<contract::hook::StateLine>,
    },
    /// The request or the reply failed.
    Failed(Failure),
    /// A person cancelled the turn.
    Cancelled,
}

/// The facts needed to record one note request.
enum NoteRecording {
    /// A foreground note request records usage with its reply.
    Foreground { call_note: Option<String> },
    /// A background note request already recorded usage and carries a tail.
    Background {
        tail: BackgroundTail,
        call_note: Option<String>,
    },
}

pub(crate) fn failure(code: ErrorCode, message: &str) -> Failure {
    Failure {
        code,
        message: message.to_owned(),
        retry_after_ms: None,
        provider: None,
    }
}

/// The note a reply holds: its text parts in order, joined with a newline.
pub(crate) fn reply_note(reply: &Reply) -> String {
    reply
        .actions
        .iter()
        .filter_map(|action| match action {
            ReplyAction::Text(part) => Some(part.text.as_str()),
            ReplyAction::Reasoning(_)
            | ReplyAction::ToolCall(_)
            | ReplyAction::Hosted(_)
            | ReplyAction::HostedResult { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One compaction's completion from its note: `Completed` keeps the note,
/// a `session_start` failure or cancel drops it.
fn finished(
    note: Option<Note>,
    tokens_before: u64,
    instructions: Option<String>,
    started: Started,
) -> (
    CompactionCompleted,
    Vec<(ContextAdded, Vec<contract::hook::StateLine>)>,
) {
    match started {
        Started::Contexts(contexts) => (
            CompactionCompleted {
                outcome: Outcome::Completed,
                error: None,
                note,
                tokens_before,
                instructions,
            },
            contexts,
        ),
        Started::Failed(failure) => (
            CompactionCompleted {
                outcome: Outcome::Failed,
                error: Some(failure),
                note: None,
                tokens_before,
                instructions,
            },
            Vec::new(),
        ),
        Started::Cancelled => (
            CompactionCompleted {
                outcome: Outcome::Cancelled,
                error: None,
                note: None,
                tokens_before,
                instructions,
            },
            Vec::new(),
        ),
    }
}

/// What one compaction runs from: a requested note, or the tool calls'
/// own arguments as the note (`docs/compaction.md`, "A tool").
pub(super) enum Source {
    /// A compaction with a note request: automatic, a person's or overflow.
    Requested {
        trigger: CompactionTrigger,
        instructions: Option<String>,
    },
    /// A tool-started compaction: the taken note, with no note request.
    Tools { note: Vec<ActionId> },
}

impl Loop {
    /// What a decided compaction leaves to do: its completion, and on a
    /// completed one a new context, unmeasured and missing the cache for
    /// everything after the preamble, under a new opening message with
    /// the `session_start` contexts right after it; the files seen are
    /// forgotten. One guard owns the completion, the opening message and
    /// the contexts, across every outcome the hook decided, so a cancel
    /// or a shutdown applies all or none: a refused commit records the
    /// compaction `cancelled`, with no note, no opening message and no
    /// context. The guard holds the cancellation lock, so only writes
    /// run under it; forgetting and the reviewer selection run after it
    /// is released. With no hooks there is no guard and no new write:
    /// the completion, the opening and the restart go as before.
    pub(super) fn restarted(
        &mut self,
        turn: &TurnId,
        done: CompactionCompleted,
        contexts: Vec<(ContextAdded, Vec<contract::hook::StateLine>)>,
        state: Vec<contract::hook::StateLine>,
    ) -> Result<Outcome, Error> {
        let completed = done.outcome == Outcome::Completed;
        if completed {
            self.sent = None;
            self.compaction.measured = None;
        }
        let outcome = done.outcome;
        let tokens_before = done.tokens_before;
        let instructions = done.instructions.clone();
        #[cfg(test)]
        crate::lifecycle::pause_after_compaction_start_check();
        if self.hooks.is_some() {
            // One flag at a time: no test arms both, so each is consumed
            // by its own check.
            #[cfg(test)]
            if crate::timing_tests::take_fail_compaction_completed() {
                return Err(crate::timing_tests::log_io_error());
            }
            #[cfg(test)]
            if crate::timing_tests::take_fail_restarted() {
                return Err(crate::timing_tests::log_io_error());
            }
            let cancel = Arc::clone(&self.cancel);
            let written = cancel.commit(cancel::Commit::Step, || -> Result<(), Error> {
                if completed {
                    self.write_carried(state, Some(turn))?;
                }
                self.append(&Event::CompactionCompleted(done), turn, None)?;
                if completed {
                    self.write_opening(Some(turn))?;
                    for (added, state) in &contexts {
                        self.write_carried(state.clone(), Some(turn))?;
                        self.append(&Event::ContextAdded(added.clone()), turn, None)?;
                    }
                }
                Ok(())
            });
            let Some(written) = written else {
                self.append(
                    &Event::CompactionCompleted(CompactionCompleted {
                        outcome: Outcome::Cancelled,
                        error: None,
                        note: None,
                        tokens_before,
                        instructions,
                    }),
                    turn,
                    None,
                )?;
                return Ok(Outcome::Cancelled);
            };
            written?;
        } else {
            debug_assert!(contexts.is_empty());
            #[cfg(test)]
            if crate::timing_tests::take_fail_compaction_completed() {
                return Err(crate::timing_tests::log_io_error());
            }
            self.append(&Event::CompactionCompleted(done), turn, None)?;
            #[cfg(test)]
            if crate::timing_tests::take_fail_restarted() {
                return Err(crate::timing_tests::log_io_error());
            }
            if completed {
                self.write_opening(Some(turn))?;
            }
        }
        if completed {
            if let Some(forget) = &self.compaction.forget {
                forget();
            }
            if self.reviewer_enabled {
                self.reviewer_compaction(turn)?;
            }
        }
        Ok(outcome)
    }

    /// One compaction, end to end: `compaction_started`, the note request, then
    /// `compaction_completed` with how it ended (`docs/compaction.md`,
    /// "Recording"). A completed one writes the new opening message. A
    /// tool source makes no request for a note and writes no `started`:
    /// its argument is the note. One guard owns the whole run, across
    /// both sources and their shared recording and restart.
    pub(super) fn run_compaction(
        &mut self,
        turn: &TurnId,
        source: Source,
        tokens_before: u64,
    ) -> Result<Outcome, Error> {
        // The end-to-end scope begins before the first mutation and ends
        // after recording and the restart, or any error.
        let _timer = self.diag.timed(contract::diag::Op::TurnCompaction);
        match source {
            Source::Requested {
                trigger,
                instructions,
            } => self.run_requested_compaction(turn, trigger, instructions, tokens_before),
            Source::Tools { note } => self.run_tool_compaction(turn, note, tokens_before),
        }
    }

    /// A requested compaction: `compaction_started`, the note request, then
    /// `compaction_completed` with how it ended.
    fn run_requested_compaction(
        &mut self,
        turn: &TurnId,
        trigger: CompactionTrigger,
        instructions: Option<String>,
        tokens_before: u64,
    ) -> Result<Outcome, Error> {
        self.compaction.step_ran = true;
        let use_background =
            trigger == CompactionTrigger::Auto && instructions.is_none() && self.hooks.is_none();
        if !use_background {
            self.invalidate_background_note();
        }
        #[cfg(test)]
        if crate::timing_tests::take_fail_compaction_started() {
            return Err(crate::timing_tests::log_io_error());
        }
        self.append(
            &Event::CompactionStarted(CompactionStarted { trigger }),
            turn,
            None,
        )?;
        // The conversation the note request uses, built once: the
        // hook chain sees it without the note request, which belongs
        // to Fiber's own request, and the note request, when one is made,
        // is built from the same conversation, so the overflow hook and
        // the request see the same moved results and no artifact is written
        // twice.
        let has_preamble = self.preamble.is_some();
        let mut request_timer = has_preamble
            .then(|| self.diag.timed(contract::diag::Op::TurnRequest))
            .flatten();
        let mut full = if trigger == CompactionTrigger::Overflow {
            let (conversation, notices) = self.moved_results();
            for notice in notices {
                self.append(&Event::Notice(notice), turn, None)?;
            }
            conversation
        } else {
            self.conversation.clone()
        };
        full.push(Input::User {
            text: note_request_text(&self.compaction.carry.session_log, instructions.as_deref()),
            images: Vec::new(),
        });
        let request = self.request_for(full);
        #[cfg(test)]
        crate::timing_tests::request_note_exit(self.log.clock().as_ref());
        if let Some(timer) = request_timer.as_mut() {
            timer.stop();
        }
        // The request is built before the hook even when a hook note
        // leaves it unused, so a missing preamble still fails here and
        // the hook never sees a corrupt log.
        let noted = match request {
            Some(request) => {
                // The hook runs before the budget check: a hook's note needs
                // no model call, so the budget never stops it. It sees the
                // conversation without the note request, borrowed from the
                // built request, so no second copy is made.
                let hooked = {
                    let conversation: &[Input] = request
                        .conversation
                        .split_last()
                        .map_or(&[], |(_, init)| init);
                    self.hook_note(turn, trigger, instructions.as_deref(), conversation)?
                };
                match hooked {
                    Some(noted) => {
                        // A hook note, a hook failure and a cancel write no
                        // `turn.request` line, because no request is made.
                        if let Some(timer) = request_timer {
                            timer.discard();
                        }
                        noted
                    }
                    // The request path drops the stamped span: one line, with the
                    // assembly's milliseconds and none of the hook's time.
                    None => {
                        drop(request_timer);
                        if use_background {
                            match self.take_background_note()? {
                                Some(background) => self.record_background_note(
                                    background.reply,
                                    background.tail,
                                    background.action,
                                    turn,
                                    background.call_note,
                                )?,
                                None => {
                                    self.invalidate_background_note();
                                    self.request_note(turn, request)?
                                }
                            }
                        } else {
                            self.request_note(turn, request)?
                        }
                    }
                }
            }
            None => {
                // No request is made on this path, so the held span writes
                // no line.
                if let Some(timer) = request_timer {
                    timer.discard();
                }
                Noted::Failed(failure(
                    ErrorCode::LogCorrupt,
                    "The preamble was not built.",
                ))
            }
        };
        // The hook runs once the note is ready, with the reason and
        // not the note; its contexts follow the new opening message.
        // A `blocking` failure ends the compaction `failed` with
        // `hook_failed`, and the session goes on. The automatic
        // trigger does not fire again in that turn. A hook's note
        // completes like the model's: `compaction_start` maps it the same
        // way, so a `session_start` failure or cancel after it ends the
        // compaction `failed` or `cancelled` with no note, as after the
        // model's.
        let (note, state) = match noted {
            Noted::Note { action, tail } => {
                let note = match tail {
                    Some(tail) => Note::Background {
                        note: vec![action],
                        tail,
                    },
                    None => Note::Actions { note: vec![action] },
                };
                (note, Vec::new())
            }
            Noted::Hook {
                note_text,
                extension,
                state,
            } => (
                Note::Hook {
                    note_text,
                    extension,
                },
                state,
            ),
            Noted::Failed(failure) => {
                #[cfg(test)]
                if crate::timing_tests::take_fail_compaction_completed() {
                    return Err(crate::timing_tests::log_io_error());
                }
                self.append(
                    &Event::CompactionCompleted(CompactionCompleted {
                        outcome: Outcome::Failed,
                        error: Some(failure),
                        note: None,
                        tokens_before,
                        instructions,
                    }),
                    turn,
                    None,
                )?;
                self.compaction.blocked = true;
                return Ok(Outcome::Failed);
            }
            Noted::Cancelled => {
                #[cfg(test)]
                if crate::timing_tests::take_fail_compaction_completed() {
                    return Err(crate::timing_tests::log_io_error());
                }
                self.append(
                    &Event::CompactionCompleted(CompactionCompleted {
                        outcome: Outcome::Cancelled,
                        error: None,
                        note: None,
                        tokens_before,
                        instructions,
                    }),
                    turn,
                    None,
                )?;
                return Ok(Outcome::Cancelled);
            }
        };
        let (done, contexts) = finished(
            Some(note),
            tokens_before,
            instructions,
            self.compaction_start(turn)?,
        );
        let outcome = self.restarted(turn, done, contexts, state)?;
        if outcome == Outcome::Failed {
            self.compaction.blocked = true;
        }
        Ok(outcome)
    }

    /// A tool-started compaction: no `started` and no note request, with the
    /// same completion and restart as a requested one. The state flags
    /// stay the tool path's own: no block is set. A `blocking` failure
    /// writes no opening message and takes no further compaction this step,
    /// so the call results stay ordinary results.
    fn run_tool_compaction(
        &mut self,
        turn: &TurnId,
        note: Vec<ActionId>,
        tokens_before: u64,
    ) -> Result<Outcome, Error> {
        let taken = Some(Note::Actions { note });
        let (done, contexts) = finished(taken, tokens_before, None, self.compaction_start(turn)?);
        let outcome = self.restarted(turn, done, contexts, Vec::new())?;
        if outcome != Outcome::Completed {
            self.compaction.step_ran = true;
        }
        Ok(outcome)
    }

    /// Sends the built note request. A cancel that landed before the call
    /// ends it at once, as it ends any call (`cancel::run_cancellable`).
    fn request_note(&mut self, turn: &TurnId, request: ModelRequest) -> Result<Noted, Error> {
        if let Some(over) = self.over_budget().and_then(|ended| ended.error) {
            return Ok(Noted::Failed(over));
        }
        self.sent = Some(self.conversation.len());
        match self.call_with_retries(&request, turn)? {
            Attempted::Replied {
                reply,
                reasoning,
                message,
            } => {
                let call_note = self.compaction_call_note(&reply);
                self.record_note(
                    reply,
                    reasoning,
                    turn,
                    message,
                    NoteRecording::Foreground { call_note },
                )
            }
            Attempted::Failed(failed) => Ok(Noted::Failed(failed)),
            Attempted::Interrupted => Ok(Noted::Cancelled),
        }
    }

    fn record_background_note(
        &mut self,
        reply: Reply,
        tail: BackgroundTail,
        message: ActionId,
        turn: &TurnId,
        call_note: Option<String>,
    ) -> Result<Noted, Error> {
        self.append(
            &Event::AssistantMessageStarted(contract::events::Empty {}),
            turn,
            Some(&message),
        )?;
        self.record_note(
            reply,
            VecDeque::new(),
            turn,
            message,
            NoteRecording::Background { tail, call_note },
        )
    }

    /// Finds the one checked tool call that can carry a note without running.
    /// Text, output limits and hosted calls disqualify it.
    pub(super) fn compaction_call_note(&self, reply: &Reply) -> Option<String> {
        if reply.finish == Finish::OutputLimit || !reply_note(reply).trim().is_empty() {
            return None;
        }
        let mut call = None;
        for action in &reply.actions {
            match action {
                ReplyAction::ToolCall(candidate) if call.is_none() => call = Some(candidate),
                ReplyAction::ToolCall(_)
                | ReplyAction::Hosted(_)
                | ReplyAction::HostedResult { .. } => return None,
                ReplyAction::Text(_) | ReplyAction::Reasoning(_) => {}
            }
        }
        let call = self.repaired(call?.clone());
        let (tool, arguments, _) = self.checked(&call).ok()?;
        let note = tool.compaction_note(&arguments)?;
        (!note.trim().is_empty()).then_some(note)
    }

    /// Writes the note reply as any reply is written. A tool call in it
    /// never runs. A qualifying checked call's result is recorded synthetically.
    fn record_note(
        &mut self,
        reply: Reply,
        reasoning: std::collections::VecDeque<ActionId>,
        turn: &TurnId,
        message: ActionId,
        recording: NoteRecording,
    ) -> Result<Noted, Error> {
        let note = reply_note(&reply);
        let (call_note, tail, calls, finish) = match recording {
            NoteRecording::Foreground { call_note } => {
                let (calls, finish) = self.write_reply(reply, reasoning, turn, &message)?;
                (call_note, None, calls, finish)
            }
            NoteRecording::Background { tail, call_note } => {
                let (calls, finish) =
                    self.write_reply_without_usage(reply, reasoning, turn, &message)?;
                (call_note, Some(tail), calls, finish)
            }
        };
        let noted_action = match (call_note, calls.as_slice()) {
            (Some(note_text), [(action, _)]) => {
                let action = action.clone();
                let mut completed = crate::completion::completed(String::new(), None);
                completed.control = Some(Control {
                    compact: Some(note_text),
                    ..Control::default()
                });
                self.append(&Event::ToolCallCompleted(completed), turn, Some(&action))?;
                Some(action)
            }
            _ => None,
        };
        if let Some(action) = noted_action {
            return Ok(Noted::Note { action, tail });
        }
        for (id, _) in calls {
            let completed = self.cancelled_before_ran();
            self.append(&Event::ToolCallCompleted(*completed), turn, Some(&id))?;
        }
        if finish == Finish::OutputLimit {
            return Ok(Noted::Failed(failure(
                ErrorCode::OutputTruncated,
                "The compaction note reached the output limit.",
            )));
        }
        if note.trim().is_empty() {
            return Ok(Noted::Failed(failure(
                ErrorCode::UnreadableReply,
                "The compaction note reply held no text.",
            )));
        }
        Ok(Noted::Note {
            action: message,
            tail,
        })
    }

    /// The conversation with the last step's tool results moved out: each
    /// result after the last reply input is replaced by a line naming its
    /// artifact, written here where the result has none. A result whose
    /// artifact cannot be written stays inline; the log holds it in full.
    fn moved_results(&self) -> (Vec<Input>, Vec<Notice>) {
        let mut conversation = self.conversation.clone();
        let mut notices = Vec::new();
        // From the end back to the last reply input: what followed the reply.
        let after_reply = conversation.iter_mut().rev().take_while(|input| {
            !matches!(
                input,
                Input::Assistant { .. } | Input::Reasoning { .. } | Input::ToolCall { .. }
            )
        });
        for input in after_reply {
            if let Input::ToolResult {
                action_id, text, ..
            } = input
            {
                let (path, notice) = self.artifact_of(action_id, text);
                if let Some(path) = path {
                    *text = fill(message("moved-result"), &[("path", path.as_str())]);
                }
                if let Some(notice) = notice {
                    notices.push(notice);
                }
            }
        }
        (conversation, notices)
    }

    /// The path of the full text of a tool result: its artifact, or one
    /// written now, named after the call's action.
    fn artifact_of(&self, action: &ActionId, text: &str) -> (Option<String>, Option<Notice>) {
        let relative = match self
            .compaction
            .carry
            .artifacts
            .iter()
            .find(|(id, _)| id == action)
        {
            Some((_, path)) => path.clone(),
            None => {
                let name = format!("{}.txt", action.0);
                #[cfg(test)]
                let artifact = if crate::timing_tests::take_fail_artifact_write() {
                    Err(crate::timing_tests::artifact_write_error(&name))
                } else {
                    self.log.write_artifact(&name, text.as_bytes())
                };
                #[cfg(not(test))]
                let artifact = self.log.write_artifact(&name, text.as_bytes());
                match artifact {
                    Ok((path, _)) => path,
                    Err(error) => {
                        // Every write failure raises the notice: `write_artifact`
                        // writes one plain-named file, so only `Io` escapes it,
                        // and a `Poisoned` or `Ended` log would fail the notice's
                        // own append below just the same. The `Io` message names
                        // the refusing source, as the tests pin.
                        let detail = match &error {
                            log::Error::Io { source, .. } => source.to_string(),
                            log::Error::Held { .. }
                            | log::Error::Poisoned { .. }
                            | log::Error::Ended { .. }
                            | log::Error::NotFound(_)
                            | log::Error::SelectorNotFound(_)
                            | log::Error::Delegate { .. }
                            | log::Error::OtherProject { .. }
                            | log::Error::ProjectGone { .. }
                            | log::Error::Ambiguous { .. }
                            | log::Error::Exists(_)
                            | log::Error::Pointer { .. }
                            | log::Error::Unreadable { .. }
                            | log::Error::Encode(_) => error.to_string(),
                        };
                        let relative = format!("artifacts/{name}");
                        return (
                            None,
                            Some(Notice {
                                code: ErrorCode::IoFailed,
                                message: format!(
                                    "Could not write artifact {relative}: {detail}. The result stays in the note request."
                                ),
                                extension: None,
                            }),
                        );
                    }
                }
            }
        };
        let session = std::path::Path::new(&self.compaction.carry.session_log).parent();
        (
            Some(session.map_or(relative.clone(), |dir| {
                dir.join(&relative).display().to_string()
            })),
            None,
        )
    }
}
