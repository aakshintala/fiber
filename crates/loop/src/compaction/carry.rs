//! Owns the render state a compaction reads and the restart conversation.

use std::collections::{HashMap, HashSet};

use contract::ActionId;
use contract::events::{
    CompactionCompleted, ContextNudged, Control, Event, KeptMessage, MessageOutcome, Note, Outcome,
    ShellCommand, SkillLoad,
};
use contract::events::{PreambleBuilt, SentTool};
use contract::provider::Input;
use contract::shapes::Question;

use crate::compaction::{Measured, context_tokens};
use crate::prompt::{fill, message};
use crate::reviewer::{PendingAsks, Reviewed, Shown, render_reviewed};

/// The render state a compaction reads: the same fold in the live loop and in a
/// rebuild, so the two never differ (`docs/loop.md`, "What the model is
/// sent").
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Carry {
    /// Inner actions never enter the model's conversation or compaction carry.
    pub(crate) inner: HashSet<ActionId>,
    /// The conversation's length at the open `compaction_started`.
    pub(crate) window: Option<usize>,
    /// The conversation's length before the rewind summary turn.
    pub(crate) summary: Option<usize>,
    /// This turn's input: its message items and the steering messages
    /// applied, in log order. A compaction labels a copy, leaving this source
    /// untouched for ordinary rendering.
    pub(crate) input: Vec<Input>,
    /// The conversation positions of this turn's inputs, matching `input`.
    pub(crate) input_positions: Vec<usize>,
    /// Tail inputs held until the new opening, hook contexts and skills render.
    pub(crate) pending_tail: Vec<Input>,
    /// Conversation positions at recorded background-note coverage boundaries.
    pub(crate) coverage_positions: HashMap<u64, usize>,
    /// The jobs started and not completed, in start order, as
    /// `(job id, description)`.
    pub(crate) jobs: Vec<(String, String)>,
    /// Extension-owned jobs, retained after completion so later ends and
    /// orphan records never render for the model.
    pub(crate) extension_jobs: HashSet<String>,
    /// The session log's path, from the latest opening message.
    pub(crate) session_log: String,
    /// Whether the session log's path is an authoritative continuation
    /// override: a fork or rewind pinned the seed to its own log, so no
    /// later opening moves it back to the parent's.
    pub(crate) session_log_pinned: bool,
    /// The system prompt and tool definitions from the last preamble build,
    /// used to fence opaque reasoning state when a later build changes them.
    pub(crate) preamble: Option<PreambleInputs>,
    /// The last reply's size in the context a rebuild rendered, which the
    /// new loop starts from.
    pub(crate) measured: Option<Measured>,
    /// Whether this context was nudged.
    pub(crate) nudged: bool,
    /// The text parts the actions of a compaction window completed, by action:
    /// a completed compaction takes them; a window that ends otherwise leaves
    /// its few lines, which no later note names.
    pub(crate) texts: Vec<(ActionId, String)>,
    /// The calls of the last reply, in call order, with their results.
    pub(crate) step: Vec<StepCall>,
    /// The artifact of each tool result in this context that has one, by
    /// call, as a path relative to the session directory.
    pub(crate) artifacts: Vec<(ActionId, String)>,
    /// The skills this context loaded, in first-load order, one per name,
    /// each with the path of its latest load: every completed call's
    /// `control.skill` (`docs/tools.md`, "Skills"). A completed compaction
    /// moves it into `resend`.
    pub(crate) skills: Vec<SkillLoad>,
    /// The previous context's loads, in first-load order, armed by a
    /// completed compaction: the next opening sends each one again
    /// (`docs/compaction.md`, "What the model sees after a compaction"). A
    /// completed compaction replaces it, and the `skills_resent` render, the
    /// `opening_message` render and `write_opening` taking it clear it.
    pub(crate) resend: Vec<SkillLoad>,
    /// Where the next `session_start` context goes, once an opening
    /// message rendered: right after it, so the hook's contexts sit
    /// between the opening and the turn's input and the note
    /// (`docs/compaction.md`, "What the model sees after a compaction").
    /// `None` anywhere else: any other rendered event clears it, and only
    /// a `session_start` context honours it.
    pub(crate) after_opening: Option<usize>,
    /// The `shell_command` lines written since the last turn, with their
    /// line `seq`s, in written order: the next `turn_started` names each
    /// one once (`docs/events.md`, `turn_started`).
    pub(crate) shells: Vec<(u64, ShellCommand)>,
    /// Where the person's kept messages go in the context a completed
    /// compaction started: right after the opening message and its
    /// `session_start` contexts, before the carried input
    /// (`docs/compaction.md`, "What the model sees after a compaction"). Only a
    /// completed compaction arms it, at 0; the opening and each
    /// `session_start` context placed while it is armed move it on by one;
    /// the `reviewer_kept` line takes it.
    pub(crate) input_at: Option<usize>,
    /// The messages and replies the reviewer still holds, rendered by the
    /// same fold. Tool-call entries are discarded after they break links.
    pub(crate) reviewed: Vec<Reviewed>,
    /// The eliciting requests a person's answer resolves, staged by
    /// request id for the renderer's resolve arm. Each reviewed list
    /// keeps its own store, so a request staged for one list never feeds
    /// another's resolve.
    pub(crate) pending_asks: PendingAsks,
    /// Durable edit evidence used before any permission allow.
    pub(crate) restore_guard: crate::restore_guard::RestoreGuard,
    /// The number of person occurrences before this turn: its input is
    /// carried whole, so a kept message at or after it is not inserted
    /// again. A position, never a key: a fork's log counts `seq` from its
    /// own start, so a parent's message can share a key with this turn's.
    pub(crate) turn_from: usize,
}

/// Finds, while a rebuild reads the log, the size the live loop measured: the
/// last completed session-model reply's tokens, and the conversation length
/// after that reply. A note request's reply is not one, and a completed
/// compaction starts a context no reply has measured.
#[derive(Default)]
pub(crate) struct Measuring {
    compacting: bool,
    reply: Option<ActionId>,
    tokens: Option<u64>,
}

impl Measuring {
    /// Folds one line's event, after it rendered into `length` inputs.
    pub(crate) fn observe(
        &mut self,
        event: &Event,
        action: Option<&ActionId>,
        length: usize,
        measured: &mut Option<Measured>,
    ) {
        let replying = action.is_some() && action == self.reply.as_ref();
        if let Event::CompactionStarted(_) = event {
            self.compacting = true;
        } else if let Event::CompactionCompleted(done) = event {
            self.compacting = false;
            if done.outcome == Outcome::Completed {
                *measured = None;
            }
        } else if let Event::FiberStarted(_) = event {
            // A process that died while compacting left its window open.
            self.compacting = false;
        } else if let Event::AssistantMessageStarted(_) = event
            && !self.compacting
        {
            self.reply = action.cloned();
            self.tokens = None;
        } else if let Event::UsageRecorded(recorded) = event
            && replying
            && recorded.extension.is_none()
            && recorded.origin_session_id.is_none()
        {
            self.tokens = Some(context_tokens(&recorded.tokens));
        } else if let Event::AssistantMessageCompleted(done) = event
            && replying
        {
            self.reply = None;
            if let Some(tokens) = self.tokens.take()
                && done.outcome == MessageOutcome::Completed
            {
                *measured = Some(Measured { tokens, at: length });
            }
        }
    }
}

/// The two preamble fields that bind replayed provider state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreambleInputs {
    pub(crate) system_prompt: String,
    pub(crate) tools: Vec<SentTool>,
}

impl PreambleInputs {
    fn of(built: &PreambleBuilt) -> Self {
        Self {
            system_prompt: built.system_prompt.clone(),
            tools: built.tools.clone(),
        }
    }
}

impl Carry {
    /// Records a preamble build and reports whether its system prompt or tools
    /// differ from the preceding build. The first build has no prior boundary.
    pub(crate) fn preamble_changed(&mut self, built: &PreambleBuilt) -> bool {
        let current = PreambleInputs::of(built);
        let changed = self
            .preamble
            .as_ref()
            .is_some_and(|previous| previous != &current);
        self.preamble = Some(current);
        changed
    }

    /// Opens the summary's temporary conversation without replacing turn input.
    pub(crate) fn open_summary(&mut self, at: usize) {
        self.summary = Some(at);
    }

    /// Removes the summary turn's context on completion or after a crash.
    pub(crate) fn close_summary(&mut self, conversation: &mut Vec<Input>) {
        if let Some(at) = self.summary.take() {
            conversation.truncate(at);
            self.truncate_inputs(at);
        }
    }

    /// Whether rendered lines belong to a rewind summary turn.
    pub(crate) fn in_summary(&self) -> bool {
        self.summary.is_some()
    }

    /// Takes the opening slot: every rendered durable event clears it,
    /// and the opening and context arms below set what follows.
    pub(crate) fn take_after_opening(&mut self) -> Option<usize> {
        self.after_opening.take()
    }

    /// Holds a written `shell_command` line under its line `seq` for the
    /// next `turn_started` to name.
    pub(crate) fn hold(&mut self, seq: u64, line: &ShellCommand) {
        self.shells.push((seq, line.clone()));
    }

    /// The held lines' `seq`s, in held order, which is `seq` order: takes
    /// hold lines in the order the log wrote them.
    pub(crate) fn pending(&self) -> Vec<u64> {
        self.shells.iter().map(|(seq, _)| *seq).collect()
    }

    /// Takes the held line `seq` names, once: each held line is named by
    /// exactly one `turn_started`. `None` when no held line has `seq`.
    pub(crate) fn release(&mut self, seq: u64) -> Option<ShellCommand> {
        self.shells
            .iter()
            .position(|(held, _)| *held == seq)
            .map(|at| self.shells.remove(at).1)
    }
    /// The opening message rendered: the next `session_start` context
    /// goes right after it, at index 1.
    pub(crate) fn opened(&mut self) {
        self.inserted(0);
        self.after_opening = Some(1);
        if let Some(at) = &mut self.input_at {
            *at += 1;
        }
    }

    /// Opens a context and appends the tail once its standard opening content
    /// has been rendered.
    pub(crate) fn open_with_tail(&mut self, conversation: &mut Vec<Input>) {
        self.opened();
        conversation.append(&mut self.pending_tail);
    }

    /// Keeps input positions aligned when a rendered message is inserted.
    pub(crate) fn inserted(&mut self, at: usize) {
        for position in &mut self.input_positions {
            if *position >= at {
                *position += 1;
            }
        }
    }

    fn truncate_inputs(&mut self, at: usize) {
        self.input_positions.retain(|position| *position < at);
    }

    /// Where a `context_added` with hook `hook` goes given the taken
    /// `slot`, and the slot after it: a `session_start` context takes the
    /// slot and advances it past itself; anything else appends and leaves
    /// the slot cleared.
    pub(crate) fn place_context(&mut self, slot: Option<usize>, hook: &str) -> Option<usize> {
        match (slot, hook) {
            (Some(at), "session_start") => {
                self.after_opening = Some(at + 1);
                if let Some(input_at) = &mut self.input_at {
                    *input_at += 1;
                }
                Some(at)
            }
            _ => None,
        }
    }
}

/// One call of the last reply: the call, its result once written, and the
/// note and questions its result set as `control.compact` and
/// `control.questions`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StepCall {
    pub(crate) action: ActionId,
    pub(crate) call: Input,
    pub(crate) result: Option<Input>,
    pub(crate) note: Option<String>,
    pub(crate) questions: Vec<Question>,
}

impl Carry {
    /// Observes the reviewer's rendered messages and replies once for this
    /// durable event. The summary gate is shared by live, rebuild and fold
    /// callers; call entries only need to live long enough to break links.
    pub(crate) fn observe_reviewed(
        &mut self,
        event: &Event,
        action: Option<&ActionId>,
        seq: Option<contract::Seq>,
        skip_summary: bool,
    ) {
        if skip_summary
            || matches!(event, Event::TurnStarted(started) if crate::reviewer::summary_turn(started))
        {
            return;
        }

        self.restore_guard.fold(event, action);
        if matches!(event, Event::TurnStarted(_)) {
            self.turn_from = self
                .reviewed
                .iter()
                .filter(|entry| matches!(entry.shown, Shown::Person(_)))
                .count();
        }
        let prior_kept = if let Event::ReviewerKept(kept) = event {
            Some(
                self.reviewed
                    .iter()
                    .filter_map(|entry| match &entry.shown {
                        Shown::Person(key) => Some(key),
                        Shown::Call(_) | Shown::DelegateFinished(_) | Shown::Reply(_) => None,
                    })
                    .take(self.turn_from)
                    .filter(|key| kept.kept.contains(*key))
                    .count(),
            )
        } else {
            None
        };
        render_reviewed(
            &mut self.reviewed,
            event,
            action,
            seq,
            &mut self.pending_asks,
        );
        self.reviewed
            .retain(|entry| !matches!(entry.shown, Shown::Call(_) | Shown::DelegateFinished(_)));
        if let Some(prior_kept) = prior_kept {
            self.turn_from = prior_kept;
        }
    }

    /// The conversation after a completed compaction: the carried input, the
    /// note, a line for the jobs still running and, when tools set the note,
    /// the other calls of that step with their results.
    #[cfg(test)]
    pub(crate) fn restart(&mut self, done: &CompactionCompleted) -> Vec<Input> {
        self.restart_from(done, &[], None)
    }

    /// Rebuilds the new context and stages a referenced background tail for
    /// after its opening content has been rendered.
    pub(crate) fn restart_from(
        &mut self,
        done: &CompactionCompleted,
        previous: &[Input],
        window_end: Option<usize>,
    ) -> Vec<Input> {
        let mut conversation = self.input.clone();
        self.input_positions = (0..conversation.len()).collect();
        self.pending_tail = match &done.note {
            Some(Note::Background { tail, .. }) => {
                let start = self
                    .coverage_positions
                    .remove(&tail.covered_through.0)
                    .unwrap_or(tail.starts_at);
                let excluded: HashSet<usize> = tail.carried_inputs.iter().copied().collect();
                let end = window_end.unwrap_or(previous.len()).min(previous.len());
                previous
                    .get(start..end)
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                    .filter(|(offset, _)| !excluded.contains(offset))
                    .map(|(_, input)| input.clone())
                    .collect()
            }
            Some(Note::Actions { .. } | Note::Hook { .. }) | None => Vec::new(),
        };
        for input in &mut conversation {
            if let Input::User { text, .. } = input {
                let labelled = fill(message("compaction-new"), &[("message", text.as_str())]);
                *text = labelled;
            }
        }
        let texts = std::mem::take(&mut self.texts);
        let step = std::mem::take(&mut self.step);
        // The loads move into the resend the next opening sends again: a
        // skill sent again counts as loaded in the new context, so a later
        // compaction sends it again too (`docs/compaction.md`, "What the model
        // sees after a compaction").
        self.resend = std::mem::take(&mut self.skills);
        let ids: &[ActionId] = match &done.note {
            Some(Note::Actions { note } | Note::Background { note, .. }) => note,
            Some(Note::Hook { .. }) | None => &[],
        };
        let note = match &done.note {
            Some(Note::Hook { note_text, .. }) => note_text.clone(),
            Some(Note::Actions { .. } | Note::Background { .. }) | None => ids
                .iter()
                .map(|id| {
                    let parts: Vec<&str> = texts
                        .iter()
                        .filter(|(action, _)| action == id)
                        .map(|(_, text)| text.as_str())
                        .collect();
                    if parts.is_empty() {
                        step.iter()
                            .find(|call| call.action == *id)
                            .and_then(|call| call.note.clone())
                            .unwrap_or_default()
                    } else {
                        parts.join("\n")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
        };
        conversation.push(Input::User {
            text: note,
            images: Vec::new(),
        });
        if !self.jobs.is_empty() {
            let listed: Vec<String> = self
                .jobs
                .iter()
                .map(|(id, description)| format!("- {id}: {description}"))
                .collect();
            conversation.push(Input::User {
                text: fill(
                    message("compaction-jobs"),
                    &[("jobs", listed.join("\n").as_str())],
                ),
                images: Vec::new(),
            });
        }
        // The model had not seen the other calls of a step a tool ended: they
        // follow the note, the calls then their results, in call order. A
        // tool ended the step when a note action is one of its calls; a
        // note request's action is a reply, never a call.
        if step.iter().any(|call| ids.contains(&call.action)) {
            let others: Vec<&StepCall> = step
                .iter()
                .filter(|call| !ids.contains(&call.action))
                .collect();
            conversation.extend(others.iter().map(|call| call.call.clone()));
            conversation.extend(others.iter().filter_map(|call| call.result.clone()));
        }
        // Only a result still in this context can be moved out of it.
        self.artifacts.retain(|(id, _)| {
            conversation.iter().any(
                |input| matches!(input, Input::ToolResult { action_id, .. } if action_id == id),
            )
        });
        self.nudged = false;
        self.input_at = Some(0);
        conversation
    }

    /// Carries the earlier kept message/reply pairs into the context a
    /// completed compaction started, at the armed spot and in reviewer order.
    /// It inserts nothing without an armed compaction, leaves this turn's input
    /// in place, and ignores keys with no matching entry.
    pub(crate) fn keep(&mut self, kept: &[KeptMessage], conversation: &mut Vec<Input>) {
        if let Some(mut at) = self.input_at.take() {
            for (key, text) in Reviewed::person_pairs(&self.reviewed)
                .into_iter()
                .take(self.turn_from)
            {
                if kept.contains(&key) {
                    let insert_at = at.min(conversation.len());
                    self.inserted(insert_at);
                    conversation.insert(
                        insert_at,
                        Input::User {
                            text: fill(
                                message("compaction-earlier"),
                                &[("message", text.as_str())],
                            ),
                            images: Vec::new(),
                        },
                    );
                    at = insert_at + 1;
                }
            }
        }
    }

    /// A call of the last reply was requested.
    pub(crate) fn call_requested(&mut self, action: &ActionId, call: &Input) {
        if self.in_summary() {
            return;
        }
        self.step.push(StepCall {
            action: action.clone(),
            call: call.clone(),
            result: None,
            note: None,
            questions: Vec::new(),
        });
    }

    /// A call of the last reply completed, with its result, its artifact and
    /// its `control`, when it completed.
    pub(crate) fn call_completed(
        &mut self,
        action: &ActionId,
        result: &Input,
        artifact: Option<&str>,
        control: Option<&Control>,
    ) {
        if let Some(path) = artifact {
            self.artifacts.push((action.clone(), path.to_owned()));
        }
        if let Some(call) = self.step.iter_mut().find(|call| call.action == *action) {
            call.result = Some(result.clone());
            call.note = control.and_then(|control| control.compact.clone());
            call.questions = control
                .and_then(|control| control.questions.clone())
                .unwrap_or_default();
        }
        if let Some(load) = control.and_then(|control| control.skill.clone()) {
            self.loaded(load);
        }
    }

    /// Records one skill load, in first-load order, one per name, with the
    /// path of its latest load: a reload keeps its position and takes the
    /// new path.
    pub(crate) fn loaded(&mut self, load: SkillLoad) {
        match self.skills.iter_mut().find(|kept| kept.name == load.name) {
            Some(kept) => kept.path = load.path,
            None => self.skills.push(load),
        }
    }

    /// Whether `action` is an inner call's: its request ran under an
    /// extension, so neither it nor its later lines enter the model's
    /// conversation or the compaction carry.
    pub(crate) fn is_inner(&self, action: &ActionId) -> bool {
        self.inner.contains(action)
    }

    /// The questions the last reply's completed calls set, concatenated in
    /// call order (`docs/tools.md`, "What a result carries").
    pub(crate) fn asked(&self) -> Vec<Question> {
        self.step
            .iter()
            .flat_map(|call| call.questions.iter().cloned())
            .collect()
    }

    /// The calls of the last reply whose result set `control.compact`, in
    /// call order.
    pub(crate) fn noted(&self) -> Vec<ActionId> {
        self.step
            .iter()
            .filter(|call| call.note.is_some())
            .map(|call| call.action.clone())
            .collect()
    }

    /// Closes a window left open: truncates `conversation` back to where
    /// the compaction began, and removes only step calls made in that
    /// window. A call that predates the window remains available to the
    /// next fold, including for its `control.questions` and
    /// `control.compact` (`docs/compaction.md`, "Recording").
    pub(crate) fn close_window(&mut self, conversation: &mut Vec<Input>) {
        if let Some(length) = self.window.take() {
            let before: HashSet<ActionId> = conversation
                .iter()
                .take(length)
                .filter_map(|input| match input {
                    Input::ToolCall { action_id, .. } => Some(action_id.clone()),
                    Input::User { .. }
                    | Input::Assistant { .. }
                    | Input::Reasoning { .. }
                    | Input::ToolResult { .. }
                    | Input::ToolSearchResult { .. } => None,
                })
                .collect();
            self.step.retain(|call| before.contains(&call.action));
            conversation.truncate(length);
            self.truncate_inputs(length);
        }
    }

    /// Whether an extension, rather than the model, owns this job's end.
    pub(crate) fn owned(&self, job_id: &str) -> bool {
        self.extension_jobs.contains(job_id)
    }

    /// Tracks the jobs running: started adds, completed removes.
    pub(crate) fn fold_jobs(&mut self, event: &Event) {
        if let Event::JobStarted(job) = event {
            if job.extension.is_some() {
                self.extension_jobs.insert(job.job_id.0.clone());
            }
            self.jobs
                .push((job.job_id.0.clone(), job.description.clone()));
        }
        if let Event::JobCompleted(job) = event {
            self.jobs.retain(|(id, _)| *id != job.job_id.0);
        }
    }

    /// The nudge's text, from its payload.
    pub(crate) fn nudge_text(&self, nudged: &ContextNudged) -> String {
        fill(
            message("nudge"),
            &[
                ("tokens", nudged.tokens.to_string().as_str()),
                ("trigger_at", nudged.trigger_at.to_string().as_str()),
                ("session_log", self.session_log.as_str()),
            ],
        )
    }
}
