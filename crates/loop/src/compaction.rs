//! Compaction (`docs/compaction.md`): the context's restart from a note the
//! session's own model or a `before_compaction` hook writes. This module holds the settings, context size
//! and automatic check. Its child modules hold the note request, recording,
//! compaction run, and render state that makes the live conversation and a
//! resume's rebuild agree.

use std::path::Path;
use std::sync::Arc;

use contract::events::{
    BackgroundTail, CompactionTrigger, ContextNudged, Event, EventKind, Notice, Outcome, SkillLoad,
    SkillSent, SkillsResent, ToolCallRequested, TurnCompleted, TurnOutcome, group_notices,
    grouped_lead,
};
use contract::provider::{Input, ModelRequest};
use contract::shapes::{DeclaredEffects, Effect, Failure, Tokens};
use contract::skills::{SkillRead, Skills};
use contract::tool::Effects;
use contract::{ActionId, Envelope, ErrorCode, Seq, TurnId};

use crate::{Error, Loop, Step};

mod carry;
mod hook;
mod note;

#[cfg(test)]
mod hook_tests;

use note::cancelled;
#[cfg(test)]
pub(crate) use note::note_request_text;
#[cfg(test)]
pub(crate) use note::{BackgroundOutput, BackgroundPending, BackgroundUsage};
pub(crate) use note::{failure, reply_note};

pub(crate) use carry::{Carry, Measuring};

/// How automatic compaction is set (`docs/configuration.md`, `compaction.*`).
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionSettings {
    /// `compaction.enabled`: whether automatic compaction runs.
    pub enabled: bool,
    /// `compaction.tokens`: the token trigger.
    pub tokens: u64,
    /// `compaction.window_fraction`: the trigger as a fraction of the model's
    /// context window.
    pub window_fraction: f64,
    /// `compaction.nudge`: whether the nudge is given.
    pub nudge: bool,
}

/// A completed background note that can be used after its usage is accounted.
struct TakenBackgroundNote {
    reply: contract::provider::Reply,
    tail: BackgroundTail,
    action: ActionId,
    call_note: Option<String>,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            tokens: 400_000,
            window_fraction: 0.7,
            nudge: true,
        }
    }
}

/// The context size, in tokens, at which an automatic compaction runs: the
/// token trigger, or the window fraction when that comes first. `None` when
/// automatic compaction is off.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "a window is far below 2^53 tokens, and the product is floored and non-negative"
)]
pub(crate) fn trigger_at(settings: &CompactionSettings, window: u64) -> Option<u64> {
    if !settings.enabled {
        return None;
    }
    let by_window = (settings.window_fraction * window as f64).floor() as u64;
    Some(settings.tokens.min(by_window))
}

/// The size at which a background note starts, rounded up to the next
/// whole token. A context at the configured trigger takes the synchronous
/// compaction path instead.
pub(crate) fn background_eligible(trigger_at: Option<u64>, size: u64) -> bool {
    let Some(trigger_at) = trigger_at else {
        return false;
    };
    let start = trigger_at - trigger_at / 5;
    size >= start && size < trigger_at
}

/// The exact context boundary a background note represents. The sequence
/// locates the last durable line at that boundary; the snapshot lets the
/// loop verify the cached prefix and retain every later input verbatim.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BackgroundCoverage {
    boundary: Seq,
    session: String,
    model: String,
    cache_key: String,
    conversation: Vec<Input>,
}

impl BackgroundCoverage {
    pub(crate) fn new(
        boundary: Seq,
        session: &str,
        model: &str,
        cache_key: &str,
        conversation: Vec<Input>,
    ) -> Self {
        Self {
            boundary,
            session: session.to_owned(),
            model: model.to_owned(),
            cache_key: cache_key.to_owned(),
            conversation,
        }
    }

    pub(crate) fn boundary(&self) -> Seq {
        self.boundary
    }

    /// The exact tail after this note's coverage, only when the original
    /// session, model, cache key and complete covered prefix still match.
    pub(crate) fn tail_for<'a>(
        &self,
        session: &str,
        model: &str,
        cache_key: &str,
        conversation: &'a [Input],
    ) -> Option<&'a [Input]> {
        if self.session != session || self.model != model || self.cache_key != cache_key {
            return None;
        }
        if !conversation.starts_with(&self.conversation) {
            return None;
        }
        conversation.get(self.conversation.len()..)
    }
}

/// The tokens a request held and its reply added: the prompt plus the
/// output.
pub(crate) fn context_tokens(tokens: &Tokens) -> u64 {
    prompt_tokens(tokens).saturating_add(tokens.output)
}

/// The tokens a request held: `input`, the cache reads and every cache
/// write. 0 for a call that reported no input, such as one that failed
/// before its provider named a generation.
pub(crate) fn prompt_tokens(tokens: &Tokens) -> u64 {
    let written: u64 = tokens.cache_write.values().sum();
    tokens
        .input
        .saturating_add(tokens.cache_read)
        .saturating_add(written)
}

/// The estimate for sparse bytes plus one token for each dense byte.
fn estimate_parts(sparse_bytes: u64, dense_bytes: u64) -> u64 {
    sparse_bytes.div_ceil(4).saturating_add(dense_bytes)
}

/// Counts non-whitespace bytes in matching base64-like spans.
fn dense_base64_bytes(bytes: &[u8]) -> usize {
    let mut dense = 0usize;
    let mut span_bytes = 0usize;
    let mut symbols = 0u128;
    for &byte in bytes {
        if matches!(byte, b'\r' | b'\n') {
            continue;
        }
        let Some(symbol) = base64_symbol(byte) else {
            dense = dense.saturating_add(qualifying_base64_span(span_bytes, symbols));
            span_bytes = 0;
            symbols = 0;
            continue;
        };
        span_bytes = span_bytes.saturating_add(1);
        symbols |= 1u128 << symbol;
    }
    dense.saturating_add(qualifying_base64_span(span_bytes, symbols))
}

/// Returns a span's size when it meets the dense-base64 thresholds.
fn qualifying_base64_span(bytes: usize, symbols: u128) -> usize {
    if bytes >= 256 && symbols.count_ones() >= 12 {
        bytes
    } else {
        0
    }
}

/// The bit position for a standard or URL-safe base64 symbol, including padding.
fn base64_symbol(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        b'-' => Some(64),
        b'_' => Some(65),
        b'=' => Some(66),
        _ => None,
    }
}

/// Estimates sparse text at `ceil(bytes / 4)` and matching base64 spans at
/// one token per byte; `other_sparse_bytes` keeps structured names sparse.
fn estimate_text(text: &str, other_sparse_bytes: usize) -> u64 {
    let dense_bytes = dense_base64_bytes(text.as_bytes());
    let sparse_bytes = other_sparse_bytes.saturating_add(text.len().saturating_sub(dense_bytes));
    estimate_parts(
        u64::try_from(sparse_bytes).unwrap_or(u64::MAX),
        u64::try_from(dense_bytes).unwrap_or(u64::MAX),
    )
}

/// An estimate of the tokens `input` adds: sparse text at `ceil(bytes / 4)`
/// and one token per byte in matching base64 spans.
pub(crate) fn estimate(input: &Input) -> u64 {
    match input {
        Input::User { text, .. }
        | Input::Assistant { text, .. }
        | Input::Reasoning { text, .. }
        | Input::ToolResult { text, .. } => estimate_text(text, 0),
        Input::ToolCall { call, .. } => estimate_text(&call.arguments.to_string(), call.name.len()),
        Input::ToolSearchResult { loaded, .. } => {
            estimate_text(&contract::provider::loaded_text(loaded), 0)
        }
    }
}

/// The size of the last session-model reply, measured, and the conversation
/// length it was measured at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Measured {
    tokens: u64,
    pub(crate) at: usize,
}

/// How many tool-started compactions may run in consecutive steps of a turn
/// (`docs/compaction.md`, "A tool").
const MAX_TOOL_COMPACTIONS: u32 = 5;

/// What the loop keeps for compaction: the settings, the trigger the preamble
/// recorded, the context's measure and the per-turn block.
pub(crate) struct State {
    pub(crate) settings: CompactionSettings,
    /// `preamble_built.trigger_at`: what the check compares against.
    pub(crate) trigger_at: Option<u64>,
    /// Runs on every completed compaction (`docs/tools.md`, "File tools").
    forget: Option<Arc<dyn Fn() + Send + Sync>>,
    /// What the conversation's rendering carries across a compaction.
    pub(crate) carry: Carry,
    /// The last reply's size; `None` in a context no reply has measured.
    pub(crate) measured: Option<Measured>,
    /// A failed compaction blocks the automatic trigger for the rest of the
    /// turn.
    blocked: bool,
    /// The instructions of each person's `compact` taken and not yet run, in
    /// arrival order: the next step boundary runs them as one compaction.
    pub(crate) held: Vec<Option<String>>,
    /// Whether this turn began as a person's `compact` between turns.
    person_turn: bool,
    /// Whether a compaction of any trigger ran in this step: the overflow rule
    /// runs at most once per step, and a tool's compaction does not follow one.
    pub(crate) step_ran: bool,
    /// How many steps in a row, up to the last, ran a tool's compaction.
    tools_in_a_row: u32,
    /// Whether a tool's compaction completed in this step.
    tool_ran: bool,
    /// The in-flight note request, if one started before the automatic trigger.
    pub(crate) background: Option<note::BackgroundPending>,
    /// Invalidated calls remain here until their usage can be written by the loop.
    invalidated_background: Vec<note::BackgroundPending>,
}

impl State {
    /// A fresh state around what a rebuild carried.
    pub(crate) fn new(mut carry: Carry) -> Self {
        let measured = carry.measured.take();
        Self {
            settings: CompactionSettings::default(),
            trigger_at: None,
            forget: None,
            carry,
            measured,
            blocked: false,
            held: Vec::new(),
            person_turn: false,
            step_ran: false,
            tools_in_a_row: 0,
            tool_ran: false,
            background: None,
            invalidated_background: Vec::new(),
        }
    }

    /// A new turn lifts the block. `person` is whether the turn began as a
    /// person's `compact` between turns.
    pub(crate) fn new_turn(&mut self, person: bool) {
        self.blocked = false;
        self.person_turn = person;
        self.tools_in_a_row = 0;
        self.tool_ran = false;
    }

    /// Restores what `turn` had counted before it was suspended, from its
    /// logged lines: the steps in a row that ran a tool's compaction, and
    /// whether its open step already compacted. A tool's compaction is a
    /// completed one that no `compaction_started` opened.
    pub(crate) fn resume_turn(&mut self, lines: &[Envelope], turn: &TurnId) {
        let mut started = false;
        for line in lines
            .iter()
            .filter(|line| line.turn_id.as_ref() == Some(turn))
        {
            let kind = line.kind();
            if kind == EventKind::StepStarted {
                if !std::mem::take(&mut self.tool_ran) {
                    self.tools_in_a_row = 0;
                }
                self.step_ran = false;
            } else if kind == EventKind::CompactionStarted {
                started = true;
                self.step_ran = true;
            } else if kind == EventKind::CompactionCompleted {
                let completed =
                    line.payload.get("outcome").and_then(|v| v.as_str()) == Some("completed");
                if !std::mem::take(&mut started) && completed {
                    self.tools_in_a_row += 1;
                    self.tool_ran = true;
                }
                self.step_ran = true;
            }
        }
    }
}

impl Loop {
    /// Turns automatic compaction on or off and sets its triggers. Default
    /// [`CompactionSettings::default`].
    pub fn compaction(mut self, settings: CompactionSettings) -> Self {
        self.compaction.settings = settings;
        self
    }

    /// Runs `forget` on every completed compaction: what the model had seen of
    /// the files is no longer in its context.
    pub fn on_compaction(mut self, forget: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.compaction.forget = Some(forget);
        self
    }

    /// The request the preamble, the key and the previous request's end make
    /// around `conversation`. `None` before the preamble is built. Each
    /// logged search renders against the preamble's deferred set
    /// (`docs/tools.md`, "Tool search"). The request's media is every image
    /// and PDF `conversation` names, read through `log` and encoded once per
    /// session: the provider does no file I/O.
    pub(crate) fn request_for(&self, conversation: Vec<Input>) -> Option<ModelRequest> {
        let built = self.preamble.as_ref()?;
        let conversation = crate::render_loaded::render(conversation, built.deferred.as_ref());
        let media = self.media.resolve(self.log.dir(), &conversation);
        Some(ModelRequest {
            system_prompt: built.system_prompt.clone(),
            tools: built.tools.clone(),
            // A rewound session's first request sends its parent's logged
            // build verbatim (`docs/events.md`, "Rewind").
            sent_tools: built.sent_tools.clone(),
            thinking: built.thinking,
            tool_choice: built.tool_choice.clone(),
            cache_lifetime: built.cache_lifetime,
            cache_key: self.cache_key.clone(),
            conversation: conversation.into(),
            previous_end: self.sent,
            max_output_tokens: None,
            media,
        })
    }

    /// Sets the trigger the preamble records and the check compares with.
    pub(crate) fn set_trigger(&mut self) {
        let window = self.prompt.context_window;
        self.compaction.trigger_at = trigger_at(&self.compaction.settings, window);
    }

    /// Measures the context at a session-model reply: its tokens, and the
    /// conversation as it stands.
    pub(crate) fn measure(&mut self, tokens: &Tokens) {
        self.compaction.measured = Some(Measured {
            tokens: context_tokens(tokens),
            at: self.conversation.len(),
        });
    }

    /// The context's size: the last reply's tokens plus an estimate of what
    /// was rendered after it. `None` before any reply measured this context.
    fn context_size(&self) -> Option<u64> {
        let measured = self.compaction.measured?;
        let after: u64 = self
            .conversation
            .get(measured.at..)
            .unwrap_or_default()
            .iter()
            .map(estimate)
            .sum();
        Some(measured.tokens.saturating_add(after))
    }

    /// Runs one compaction and, when it completes, moves the loaded names the
    /// new context dropped back to `Deferred` (`docs/tools.md`,
    /// "Tool search").
    fn run_compaction_rows(
        &mut self,
        turn: &TurnId,
        source: note::Source,
        tokens_before: u64,
    ) -> Result<Outcome, Error> {
        let before = self.loaded_names();
        let outcome = self.run_compaction(turn, source, tokens_before)?;
        if outcome == Outcome::Completed {
            self.publish_compaction_rows(&before);
        }
        Ok(outcome)
    }

    /// Starts a note request for the exact conversation and preamble this
    /// session would send, without blocking the step that triggered it.
    fn start_background_note(&mut self, turn: &TurnId) {
        if self.compaction.background.is_some() || self.budget_failure().is_some() {
            return;
        }
        let conversation = self.conversation.clone();
        let mut request_conversation = conversation.clone();
        request_conversation.push(contract::provider::Input::User {
            text: note::note_request_text(&self.compaction.carry.session_log, None),
            images: Vec::new(),
        });
        let Some(request) = self.request_for(request_conversation) else {
            return;
        };
        let coverage = BackgroundCoverage::new(
            Seq(self.log.count().saturating_sub(1)),
            &self.log.dir().display().to_string(),
            &self.model.reference,
            &self.cache_key,
            conversation,
        );
        let usage = note::BackgroundUsage {
            turn: turn.clone(),
            model: self.model.reference.clone(),
            prices: self.model.cost.clone(),
            subscription: self.model.subscription,
            lookup: self.provider.cost_lookup(),
        };
        self.compaction.background = Some(note::BackgroundPending::start(
            coverage,
            request,
            Arc::clone(&self.provider),
            self.observe.clone(),
            usage,
        ));
    }

    fn record_background_usage(
        &mut self,
        pending: &mut note::BackgroundPending,
        output: &note::BackgroundOutput,
    ) -> Result<(), Error> {
        if pending.usage_recorded() {
            return Ok(());
        }
        let (usage, inline_cost) = match &output.reply {
            Ok(reply) => (reply.usage(), reply.cost),
            Err(error) => (error.usage().clone(), None),
        };
        let recorded = crate::usage::recorded(
            usage,
            inline_cost,
            &pending.usage.model,
            pending.usage.prices.as_ref(),
            pending.usage.subscription,
        );
        self.write_usage(
            recorded,
            pending.usage.lookup.clone(),
            Some(&pending.usage.turn),
            Some(pending.action()),
        )?;
        pending.mark_usage_recorded();
        Ok(())
    }

    /// Polls completed calls on the loop thread, the sole durable-event writer.
    fn poll_background(&mut self) -> Result<(), Error> {
        let uncovered = self.compaction.background.as_ref().is_some_and(|pending| {
            pending
                .coverage
                .tail_for(
                    &self.log.dir().display().to_string(),
                    &self.model.reference,
                    &self.cache_key,
                    &self.conversation,
                )
                .is_none()
        });
        if uncovered {
            self.invalidate_background_note();
        }
        if let Some(mut pending) = self.compaction.background.take() {
            match pending.poll() {
                note::PollBackground::Pending => self.compaction.background = Some(pending),
                note::PollBackground::Ready(output) => {
                    self.record_background_usage(&mut pending, &output)?;
                    pending.cache(output);
                    self.compaction.background = Some(pending);
                }
                note::PollBackground::Closed => {}
            }
        }
        let mut pending_calls = Vec::new();
        for mut pending in std::mem::take(&mut self.compaction.invalidated_background) {
            if pending.has_ready() {
                continue;
            }
            match pending.poll() {
                note::PollBackground::Pending => pending_calls.push(pending),
                note::PollBackground::Ready(output) => {
                    self.record_background_usage(&mut pending, &output)?;
                }
                note::PollBackground::Closed => {}
            }
        }
        self.compaction.invalidated_background = pending_calls;
        Ok(())
    }

    /// Cancels the eligible note but keeps its call to account a late result.
    pub(crate) fn invalidate_background_note(&mut self) {
        if let Some(mut pending) = self.compaction.background.take() {
            pending.invalidate();
            self.compaction.invalidated_background.push(pending);
        }
    }

    /// Takes a completed note only when it covers this context's prefix.
    /// The uncovered inputs stay after the note; current turn inputs that are
    /// already carried before it are marked so the restart does not repeat them.
    fn take_background_note(&mut self) -> Result<Option<TakenBackgroundNote>, Error> {
        let Some(mut pending) = self.compaction.background.take() else {
            return Ok(None);
        };
        let Some(tail) = pending.coverage.tail_for(
            &self.log.dir().display().to_string(),
            &self.model.reference,
            &self.cache_key,
            &self.conversation,
        ) else {
            pending.invalidate();
            self.compaction.invalidated_background.push(pending);
            return Ok(None);
        };
        let start = pending.coverage.conversation.len();
        let carried_inputs = self
            .compaction
            .carry
            .input_positions
            .iter()
            .filter_map(|position| position.checked_sub(start))
            .filter(|offset| *offset < tail.len())
            .collect();
        let tail = BackgroundTail {
            covered_through: pending.coverage.boundary(),
            starts_at: start,
            carried_inputs,
        };
        let Some(output) = pending.take_ready() else {
            pending.invalidate();
            self.compaction.invalidated_background.push(pending);
            return Ok(None);
        };
        let Ok(reply) = output.reply else {
            return Ok(None);
        };
        let call_note = self.compaction_call_note(&reply);
        if reply.finish == contract::provider::Finish::OutputLimit
            || (note::reply_note(&reply).trim().is_empty() && call_note.is_none())
        {
            return Ok(None);
        }
        Ok(Some(TakenBackgroundNote {
            reply,
            tail,
            action: pending.action().clone(),
            call_note,
        }))
    }

    /// The check before each request (`docs/loop.md`, "One step"): compacts
    /// at the trigger, or gives the nudge once per context. Returns the
    /// turn's end when the compaction was cancelled.
    pub(crate) fn check_context(&mut self, turn: &TurnId) -> Result<Option<TurnCompleted>, Error> {
        self.compaction.step_ran = false;
        if !std::mem::take(&mut self.compaction.tool_ran) {
            self.compaction.tools_in_a_row = 0;
        }
        self.poll_background()?;
        if !self.compaction.held.is_empty() {
            return self.run_person_compaction(turn);
        }
        let Some(trigger_at) = self.compaction.trigger_at else {
            return Ok(None);
        };
        let measured_size = self.context_size();
        let size = measured_size.unwrap_or_else(|| self.conversation.iter().map(estimate).sum());
        if size > self.prompt.context_window {
            return Ok(None);
        }
        if size >= trigger_at && !self.compaction.blocked {
            return Ok(cancelled(self.run_compaction_rows(
                turn,
                note::Source::Requested {
                    trigger: CompactionTrigger::Auto,
                    instructions: None,
                },
                size,
            )?));
        }
        if self.compaction.settings.nudge
            && !self.compaction.carry.nudged
            && size.saturating_mul(3) >= trigger_at.saturating_mul(2)
        {
            self.append(
                &Event::ContextNudged(ContextNudged {
                    tokens: size,
                    trigger_at,
                }),
                turn,
                None,
            )?;
        }
        if measured_size.is_some_and(|size| background_eligible(Some(trigger_at), size))
            && !self.compaction.blocked
        {
            self.start_background_note(turn);
        }
        Ok(None)
    }

    /// The compaction a person asked for, with the instructions of every
    /// command that arrived before this boundary, in arrival order. It takes
    /// the step's one compaction, so the automatic check does not also run. A
    /// turn that began as the command and holds no message from the person
    /// ends here, with no request after the note.
    fn run_person_compaction(&mut self, turn: &TurnId) -> Result<Option<TurnCompleted>, Error> {
        self.invalidate_background_note();
        let parts: Vec<String> = std::mem::take(&mut self.compaction.held)
            .into_iter()
            .flatten()
            .filter(|instructions| !instructions.is_empty())
            .collect();
        let instructions = (!parts.is_empty()).then(|| parts.join("\n\n"));
        let size = self.context_estimate();
        let ended = cancelled(self.run_compaction_rows(
            turn,
            note::Source::Requested {
                trigger: CompactionTrigger::Person,
                instructions,
            },
            size,
        )?);
        if ended.is_none() && self.compaction.person_turn && self.compaction.carry.input.is_empty()
        {
            return Ok(Some(crate::ended(TurnOutcome::Completed, None)));
        }
        Ok(ended)
    }

    /// The compaction the last step's tools asked for, through
    /// `control.compact`: no note request, because each call's argument is
    /// the note (`docs/compaction.md`, "A tool"). Runs once the step's calls
    /// have completed. At most one compaction runs per step: after an
    /// automatic or person's compaction in this step, it does nothing, and each
    /// call's result stays in the conversation as an ordinary result. Returns
    /// whether a compaction ran and restarted the context.
    pub(crate) fn compaction_from_tools(&mut self, turn: &TurnId) -> Result<bool, Error> {
        if self.compaction.step_ran {
            return Ok(false);
        }
        let note = self.compaction.carry.noted();
        if note.is_empty() {
            return Ok(false);
        }
        let tokens_before = self.context_estimate();
        let outcome =
            self.run_compaction_rows(turn, note::Source::Tools { note }, tokens_before)?;
        let ran = outcome == Outcome::Completed;
        if ran {
            self.compaction.tool_ran = true;
            self.compaction.tools_in_a_row += 1;
        }
        Ok(ran)
    }

    /// The turn's end when the step's tools ask for one compaction more
    /// than may run in a row (`docs/compaction.md`, "A tool").
    pub(crate) fn take_compacted_too_often(&self) -> Option<TurnCompleted> {
        if self.compaction.step_ran
            || self.compaction.tools_in_a_row < MAX_TOOL_COMPACTIONS
            || self.compaction.carry.noted().is_empty()
        {
            return None;
        }
        Some(crate::ended(
            TurnOutcome::Failed,
            Some(failure(
                ErrorCode::CompactedTooOften,
                &format!(
                    "The model compacted its context {MAX_TOOL_COMPACTIONS} times in a row \
                     without continuing, so Fiber stopped the turn. Send a new message to continue."
                ),
            )),
        ))
    }

    /// The size of the context now: measured, or estimated when no reply has
    /// measured this context yet.
    fn context_estimate(&self) -> u64 {
        self.context_size()
            .unwrap_or_else(|| self.conversation.iter().map(estimate).sum())
    }

    /// The overflow rule (`docs/compaction.md`, "Overflow"): a request that
    /// does not fit, or that the provider rejected for size as `failed`,
    /// compacts with the last step's tool results moved out, then sends the
    /// step's request from the new context. Once per step; with automatic
    /// compaction off, or when the compaction does not complete, the turn fails
    /// `context_overflow`.
    pub(crate) fn overflowed(
        &mut self,
        turn: &TurnId,
        failed: Option<Failure>,
    ) -> Result<Step, Error> {
        let over = failed.unwrap_or_else(|| {
            failure(
                ErrorCode::ContextOverflow,
                "The request does not fit the model's context window.",
            )
        });
        if !self.compaction.settings.enabled || self.compaction.step_ran {
            return Ok(Step::Ended(crate::ended(TurnOutcome::Failed, Some(over))));
        }
        let size = self.context_estimate();
        match self.run_compaction_rows(
            turn,
            note::Source::Requested {
                trigger: CompactionTrigger::Overflow,
                instructions: None,
            },
            size,
        )? {
            Outcome::Completed => self.send(turn),
            Outcome::Failed => Ok(Step::Ended(crate::ended(TurnOutcome::Failed, Some(over)))),
            Outcome::Cancelled => Ok(Step::Ended(crate::ended(TurnOutcome::Interrupted, None))),
        }
    }

    /// Sends the step's request from the conversation as it stands, once the
    /// budget and the window allow it (`docs/loop.md`, "One step").
    pub(crate) fn send(&mut self, turn: &TurnId) -> Result<Step, Error> {
        // The scope covers assembling the history plus the request, never
        // the budget, window or hook checks after it. A missing preamble
        // only means no timer starts: assembly and the fail-closed path
        // run exactly as before.
        let has_preamble = self.preamble.is_some();
        let _timer = has_preamble
            .then(|| self.diag.timed(contract::diag::Op::TurnRequest))
            .flatten();
        let Some(request) = self.request_for(self.conversation.clone()) else {
            // `turn` builds the preamble before its `turn_started`; reaching
            // a step without one is a bug, so the turn fails closed.
            return Ok(Step::Ended(crate::ended(
                TurnOutcome::Failed,
                Some(failure(
                    ErrorCode::LogCorrupt,
                    "The preamble was not built.",
                )),
            )));
        };
        #[cfg(test)]
        crate::timing_tests::request_send_exit(self.log.clock().as_ref());
        drop(_timer);
        if let Some(completed) = self.over_budget() {
            return Ok(Step::Ended(self.budget_end(completed)));
        }
        let window = self.prompt.context_window;
        if self.context_estimate() > window {
            return self.overflowed(turn, None);
        }
        if let Some(completed) = self.model_call_allowed(turn)? {
            return Ok(Step::Ended(completed));
        }
        // A refused request leaves the previous request's end in place, so a
        // later request still marks the cache where that request ended.
        self.sent = Some(self.conversation.len());
        self.attempt(&request, turn)
    }

    /// Writes the opening message and its notices, and rebuilds the tracked
    /// instruction-file state from them. Refreshes the maintained skill
    /// set with what the message sent, so `/name` and the `skill` tool
    /// answer from the listing the model was given. Before the opening, a
    /// completed compaction's loads are sent again as `skills_resent`, read
    /// fresh from disk (`docs/compaction.md`, "What the model sees after a
    /// compaction").
    pub(crate) fn write_opening(&mut self, turn: Option<&TurnId>) -> Result<(), Error> {
        // The loop's current inputs, with the maintained disabled list
        // applied: a model switch updates the window `collect` sizes its
        // notices by, and the set's snapshot would keep the old one
        // (`docs/system-prompt.md`, "Size").
        let mut inputs = self.skills.with_disabled(&self.prompt);
        // A fork or rewind has its parent's `skill` mode, so say it in this
        // copy. The loop's own modes stay as configured.
        inputs.modes.tools.insert(
            contract::tool::SKILL_LOADER.to_owned(),
            crate::ToolMode::listed(self.lists_skills()),
        );
        let collected =
            crate::opening::collect_with_added(&inputs, &self.workspace, self.changes.added());
        let crate::opening::Collected {
            message,
            notices,
            found,
            pre_stats,
        } = collected;
        let (refresh_commands, commands_changed) = self.skills.opened(
            found.clone(),
            inputs.skills_disabled.clone(),
            &message.skills,
            &notices,
        );
        let command_notices = if refresh_commands {
            let notices = self.refresh_commands(&inputs, &found);
            if commands_changed {
                notices
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        // The previous context's loads, armed by a completed compaction: the
        // set is now the new listing, so what is sent and what is listed
        // follow one rule.
        let resend = std::mem::take(&mut self.compaction.carry.resend);
        let reader = self.skills.reader();
        let (sent, left_out) = resent_skills(&reader, &|target| self.refuse(target), &resend);
        self.changes =
            crate::changes::State::initial(&message, &self.workspace, &self.prompt, &pre_stats);
        if !sent.is_empty() {
            self.write(
                &Event::SkillsResent(SkillsResent { skills: sent }),
                turn,
                None,
            )?;
        }
        // One pass's notices, grouped by code: the opening's, the
        // refreshed commands', and the resend's, so one pass raises one
        // notice per code (`docs/errors.md`, "Registry").
        let mut batch = notices;
        batch.extend(command_notices);
        batch.extend(left_out);
        for event in std::iter::once(Event::OpeningMessage(message)).chain(
            group_notices(batch, grouped_lead)
                .into_iter()
                .map(Event::Notice),
        ) {
            self.write(&event, turn, None)?;
        }
        Ok(())
    }

    /// Whether the deny steps refuse a resend read of `target`, with the
    /// verdict's reason: the credential deny and the fail-closed answer
    /// for unreadable standing rules apply to a resend exactly as to a
    /// call. The name is empty: a resend is not a call of any tool.
    fn refuse(&self, target: &Path) -> Option<String> {
        let effects = Effects {
            deny_paths: Vec::new(),
            declared: DeclaredEffects {
                effects: vec![Effect::Reads],
                reversible: true,
                paths: Some(vec![target.display().to_string()]),
                confined: false,
            },
            subject: Some(String::new()),
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
        };
        match crate::permission::inner_verdict(
            "",
            &effects,
            &self.rules.read(),
            &self.workspace,
            &self.credentials,
            &self.credential_files,
        ) {
            crate::permission::Verdict::Deny { why, .. } => Some(why),
            crate::permission::Verdict::Ask(_)
            | crate::permission::Verdict::PersonApproval
            | crate::permission::Verdict::Allow(_)
            | crate::permission::Verdict::Review => None,
        }
    }
}

/// Reads each loaded skill again through the listing the new opening sent:
/// the sent entries, in first-load order, and one notice per skill left
/// out, in load order. A skill is sent only when the listing holds it now,
/// its target resolves to UTF-8, the deny steps allow the read and its
/// body reads (`docs/tools.md`, "Skills").
fn resent_skills(
    skills: &dyn Skills,
    refuse: &dyn Fn(&Path) -> Option<String>,
    loaded: &[SkillLoad],
) -> (Vec<SkillSent>, Vec<Notice>) {
    let mut sent = Vec::new();
    let mut left_out = Vec::new();
    for load in loaded {
        let Some(file) = skills.file(&load.name) else {
            left_out.push(resend_notice(
                &load.name,
                ErrorCode::InvalidArguments,
                "it is not in the skills listing now, or it is switched off.",
            ));
            continue;
        };
        let target = match std::fs::canonicalize(&file) {
            Ok(target) => target,
            Err(error) => {
                left_out.push(resend_notice(
                    &load.name,
                    ErrorCode::IoFailed,
                    &format!("Could not read skill {}: {error}.", file.display()),
                ));
                continue;
            }
        };
        if target.to_str().is_none() {
            left_out.push(resend_notice(
                &load.name,
                ErrorCode::InvalidArguments,
                "its path is not valid UTF-8.",
            ));
            continue;
        }
        if let Some(why) = refuse(&target) {
            left_out.push(resend_notice(&load.name, ErrorCode::InvalidArguments, &why));
            continue;
        }
        match skills.body(&load.name, &target) {
            Ok(content) => sent.push(SkillSent {
                name: load.name.clone(),
                path: file.to_string_lossy().into_owned(),
                content,
            }),
            Err(SkillRead::Io(message)) => {
                left_out.push(resend_notice(&load.name, ErrorCode::IoFailed, &message));
            }
            Err(SkillRead::Invalid) => {
                left_out.push(resend_notice(
                    &load.name,
                    ErrorCode::InvalidArguments,
                    "its header no longer parses, names another skill, or turns off model invocation.",
                ));
            }
        }
    }
    (sent, left_out)
}

/// One resend notice: the skill left out, and why it was not sent again.
fn resend_notice(name: &str, code: ErrorCode, why: &str) -> Notice {
    Notice {
        code,
        message: format!("Skill {name} was not sent again after the compaction: {why}"),
        extension: None,
    }
}

/// A reply's calls, as `write_reply` returns them.
pub(crate) type Calls = Vec<(ActionId, ToolCallRequested)>;

#[cfg(test)]
mod tests;
