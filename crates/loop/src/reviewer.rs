//! Step 7 of the permission order (`docs/permissions.md`, "The reviewer"):
//! a call no earlier step decided is judged by a separate reviewer model.

use std::sync::Arc;
use std::thread;

use contract::diag::{DebugLog, Observe};
use contract::events::{
    AskStep, CacheLifetime, DecidedBy, Decision, Escalation, Event, Notice, PermissionResolved,
    ReviewedCall, ReviewerRef, ReviewerUse, RuleOffer, ToolCallCompleted, ToolCallRequested,
};
use contract::provider::{CallError, Cost, Input, ModelCall, ModelRequest, Provider, Reply};
use contract::shapes::Failure;
use contract::tool::Effects;
use contract::{ActionId, ErrorCode, RequestId, TurnId};

use crate::before_tool::Prepared;
use crate::calls::{Asked, Decided};
use crate::cancel::TurnCancel;
use crate::{Error, Loop, Model};

mod request;
mod selection;
mod shown;

pub(crate) use shown::summary_turn;
/// What the reviewer is shown, and how the loop renders it
/// (`docs/permissions.md`, "What it is shown"). Public for the `review`
/// jig's replay, which folds a source log through the same renderer
/// (`docs/testing.md`, "Jigs").
pub use shown::{PendingAsks, Reviewed, Shown, render_reviewed, summary_skips};

/// What a `no_model` escalation and notice say: nothing chose the
/// reviewer's model, so every reviewed call goes to a person
/// (`docs/permissions.md`, "How it runs").
pub const NO_MODEL_MESSAGE: &str =
    "No reviewer model is set, so every reviewed call goes to a person. Set reviewer.model.";

/// What judges a reviewed call (`docs/permissions.md`, "How it runs").
pub struct Reviewer {
    /// The provider the reviewer's requests go to.
    pub provider: Arc<dyn Provider>,
    /// The reviewer's model, and how its calls are priced.
    pub model: Model,
    /// Stage one asks for the lowest declared level. Stage two asks the
    /// selected target with a fallback to that baseline.
    pub thinking_levels: Vec<contract::ThinkingLevel>,
    /// The prompt-cache lifetime its requests ask for: `cache.lifetime`
    /// resolved for the reviewer's model (`docs/prompt-cache.md`, "Cache
    /// lifetime").
    pub cache_lifetime: CacheLifetime,
    /// The reviewer model's context window, in tokens.
    pub context_window: u64,
}

/// When a reviewer block hands the call to a person
/// (`docs/permissions.md`, "What happens on a block").
pub struct BlockLimits {
    /// Consecutive blocks before a person is asked.
    pub consecutive: u64,
    /// Blocks in a session before a person is asked.
    pub session: u64,
}

impl Default for BlockLimits {
    fn default() -> Self {
        Self {
            consecutive: 3,
            session: 20,
        }
    }
}

/// The reviewer's instructions (`docs/system-prompt.md`, "The texts").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sections {
    /// What every reviewer request carries as its system prompt.
    pub shared: String,
    /// The first stage's instruction.
    pub first: String,
    /// The second stage's instruction.
    pub second: String,
    /// The compaction selection's instruction.
    pub compaction: String,
    /// The compaction selection's re-ask note, sent when a selection reply
    /// does not read.
    pub compaction_reask: String,
}

impl Sections {
    /// Splits reviewer policy Markdown into the sections Fiber uses.
    pub fn from_markdown(markdown: &str) -> Self {
        Self {
            shared: crate::prompt::section(markdown, "shared"),
            first: crate::prompt::section(markdown, "first-pass"),
            second: crate::prompt::section(markdown, "second-pass"),
            compaction: crate::prompt::section(markdown, "compaction"),
            compaction_reask: crate::prompt::section(markdown, "compaction-reask"),
        }
    }
}

/// The reviewer's instructions, split per `docs/system-prompt.md`'s rule.
pub fn sections() -> Sections {
    Sections::from_markdown(include_str!("../prompt/reviewer.md"))
}

/// How reviewer requests carry context from earlier reviewed calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewerShape {
    /// Send today's independent request for every check.
    #[default]
    Fresh,
    /// Extend one request chain per check stage.
    Chain {
        /// Whether parsed verdict words enter the chain.
        verdicts: bool,
    },
}

/// The stage one's output-token ceiling (`docs/permissions.md`, "How it runs").
pub const REVIEWER_FIRST_STAGE_OUTPUT_TOKENS: u64 = request::FIRST_STAGE_OUTPUT_TOKENS;

/// The lowest thinking level declared by a reviewer model.
pub fn reviewer_lowest(levels: &[contract::ThinkingLevel]) -> Option<contract::ThinkingLevel> {
    request::lowest(levels)
}

/// The second-stage thinking level selected for a reviewer model.
pub fn reviewer_second_stage(
    levels: &[contract::ThinkingLevel],
) -> Option<contract::ThinkingLevel> {
    request::second_stage(levels)
}

/// One stage in the reviewer's independent request chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewStage {
    First,
    Second,
}

/// One chain's previous request and the reviewed-history cursor it covered.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReviewerChain {
    conversation: Vec<Input>,
    reviewed_cut: usize,
}

/// A reviewer request's system prompt (`docs/permissions.md`, "What the
/// person tells it"): the shared instructions alone where the person
/// wrote no notes, else the notes after them. One builder serves both
/// stages and the compaction selection, so every reviewer request shares
/// one system prompt.
fn system_prompt(shared: &str, notes: &str) -> String {
    if notes.trim().is_empty() {
        return shared.to_owned();
    }
    format!("{shared}\n\n{notes}")
}

/// What a first-stage verdict that read says.
#[derive(Debug)]
pub(crate) enum First {
    Allow,
    Check,
}

/// What a second-stage verdict that read says.
#[derive(Debug, PartialEq)]
pub(crate) enum Second {
    Allow { reason: Option<String> },
    Block { reason: String },
}

/// Reads a first-stage verdict: `check` or `allow`, cleaned.
pub(crate) fn read_first(text: &str) -> Result<First, String> {
    match clean(text).as_str() {
        "allow" => Ok(First::Allow),
        "check" => Ok(First::Check),
        _ => Err("expected one word, `check` or `allow`".to_owned()),
    }
}

/// Reads a second-stage verdict: reason lines followed by `allow` or
/// `block` alone on the last non-empty line. The verdict word may carry
/// one trailing `.` outside or inside one wrapping pair of `**`, `*`,
/// backticks or quotes. A verdict sharing its line with other words does
/// not read, and neither does a reply whose reason ends in the opposite
/// verdict word. A `block` with an empty reason does not read; an `allow`
/// may have none.
pub(crate) fn read_second(text: &str) -> Result<Second, String> {
    let mut lines = text.split('\n').rev();
    let Some(verdict_line) = lines.find(|line| !line.trim().is_empty()) else {
        return Err("expected a reason, then `allow` or `block` alone on the last line".to_owned());
    };
    let verdict = unwrap_verdict(verdict_line.trim());
    let allow = verdict.eq_ignore_ascii_case("allow");
    let block = verdict.eq_ignore_ascii_case("block");
    if !allow && !block {
        return Err("expected a reason, then `allow` or `block` alone on the last line".to_owned());
    }

    let mut reason = String::new();
    let mut has_line = false;
    for line in lines {
        if has_line {
            reason.insert(0, '\n');
        }
        reason.insert_str(0, line);
        has_line = true;
    }
    if let Some((first, rest)) = reason.split_once('\n') {
        let first = first.trim_start_matches(|character: char| {
            character.is_whitespace() || matches!(character, '-' | '—' | ':')
        });
        reason = if first.is_empty() {
            rest.to_owned()
        } else {
            format!("{first}\n{rest}")
        };
    } else {
        reason = reason
            .trim_start_matches(|character: char| {
                character.is_whitespace() || matches!(character, '-' | '—' | ':')
            })
            .to_owned();
    }
    let reason = reason.trim_end().to_owned();
    if let Some(disagreement) = disagrees(&reason, allow) {
        return Err(disagreement);
    }
    if block {
        if reason.is_empty() {
            Err("expected a reason, then `allow` or `block` alone on the last line".to_owned())
        } else {
            Ok(Second::Block { reason })
        }
    } else {
        Ok(Second::Allow {
            reason: (!reason.is_empty()).then_some(reason),
        })
    }
}

fn parsed_verdict(stage: ReviewStage, text: &str) -> Option<&'static str> {
    match stage {
        ReviewStage::First => match read_first(text).ok()? {
            First::Allow => Some("allow"),
            First::Check => Some("check"),
        },
        ReviewStage::Second => match read_second(text).ok()? {
            Second::Allow { .. } => Some("allow"),
            Second::Block { .. } => Some("block"),
        },
    }
}

/// Removes one trailing `.`, one matched wrapping pair and one more
/// trailing `.` from a second-stage verdict, then trims it: `"Allow."`
/// reads, as does `"allow".`, while `**"allow"**` keeps its inner pair
/// and does not.
fn unwrap_verdict(verdict: &str) -> &str {
    let verdict = verdict.strip_suffix('.').unwrap_or(verdict);
    let verdict = ["**", "*", "`", "\"", "'"]
        .into_iter()
        .find_map(|wrapper| {
            verdict
                .strip_prefix(wrapper)
                .and_then(|inner| inner.strip_suffix(wrapper))
        })
        .unwrap_or(verdict);
    verdict.strip_suffix('.').unwrap_or(verdict).trim()
}

/// Whether a failed reviewer request is sent once more before it counts
/// as a failure (`docs/permissions.md`, "Its verdict"): only the first
/// transient failure of a stage retries, delegating to the model-call
/// policy with one attempt, so no new configuration key is needed. The
/// `Fail` failure is the policy's, so an over-cap wait carries code
/// `rate_limited`.
pub(crate) fn reviewer_retry(
    policy: &crate::Retry,
    failure: &Failure,
    should_retry: Option<bool>,
    retried: bool,
) -> crate::Decision {
    if retried || policy.attempts == 0 {
        return crate::Decision::Fail(failure.clone());
    }
    let once = crate::Retry {
        attempts: 1,
        initial: policy.initial,
        max: policy.max,
    };
    once.decide(failure, should_retry, 0)
}

/// A reason whose last word is the opposite verdict word: the reply does
/// not read. Words are ASCII-alphanumeric runs, so the terminal
/// `.,;:!?` and an interior join such as an em-dash both break words,
/// with no Unicode classification. `None` when the reason agrees with the
/// verdict or says nothing.
fn disagrees(reason: &str, allow: bool) -> Option<String> {
    let opposite = if allow { "block" } else { "allow" };
    let last = reason.split_whitespace().last()?;
    let stripped = last.trim_matches(['.', ',', ';', ':', '!', '?']);
    let word = stripped
        .split(|character: char| !character.is_ascii_alphanumeric())
        .rfind(|word| !word.is_empty())?;
    if word.eq_ignore_ascii_case(opposite) {
        let verdict = if allow { "allow" } else { "block" };
        Some(format!(
            "the reason ends in `{opposite}` but the verdict is `{verdict}`"
        ))
    } else {
        None
    }
}

/// One word as a verdict reads it.
fn clean(word: &str) -> String {
    let mut cleaned = word.trim().to_ascii_lowercase();
    loop {
        let stripped = cleaned
            .trim_matches(['`', '"', '\''])
            .trim_end_matches('.')
            .trim();
        if stripped == cleaned {
            return stripped.to_owned();
        }
        cleaned = stripped.to_owned();
    }
}

#[cfg(test)]
#[path = "reviewer_tests.rs"]
mod tests;

/// One call under review: everything step 7 needs after the stages read it.
/// Shared by the serial ask and the batch build, so both judge the same call.
pub(crate) struct UnderReview<'a> {
    pub(crate) call: &'a ToolCallRequested,
    pub(crate) id: &'a ActionId,
    pub(crate) turn: &'a TurnId,
    pub(crate) prepared: &'a Prepared,
}

/// What sends a reviewer request: the reviewer's provider and model, cloned
/// off the loop so a request borrows nothing while it runs.
pub(crate) struct ReviewEndpoint {
    /// The reviewer's provider: the only handle a stage-1 worker holds.
    pub(crate) provider: Arc<dyn Provider>,
    /// The reviewer's model reference, carried on the usage line.
    pub(crate) reference: String,
    /// The reviewer's model prices, carried on the usage line.
    pub(crate) cost: Option<Cost>,
    /// Whether a subscription serves the reviewer.
    pub(crate) subscription: bool,
    /// The prompt-cache lifetime its requests ask for.
    pub(crate) cache_lifetime: CacheLifetime,
    /// The first-stage thinking level: the lowest declared level.
    pub(crate) thinking: Option<contract::ThinkingLevel>,
    /// The selected second-stage thinking level, with the first stage as fallback.
    pub(crate) second_thinking: Option<contract::ThinkingLevel>,
}

/// What one full stage (with its one re-ask) said.
enum StageReply<T> {
    Read(T),
    Fail(Failure),
    Cancelled,
    Budget,
}

impl Loop {
    /// Judges `call` at step 7 (`docs/permissions.md`, "The reviewer").
    ///
    /// Public for the `review` jig's replay, which replays a source log's
    /// recorded calls through the same judge (`docs/testing.md`, "Jigs").
    /// The reviewer's model call inputs snapshotted before a concurrent
    /// batch fans out: everything its first-stage sends need, while the
    /// reviewed prefix stays fixed for the batch. `None` when the reviewer
    /// could not be set up, and the batch falls back to the serial path.
    pub(crate) fn reviewer_sections(&self) -> Sections {
        self.reviewer_policy.clone().unwrap_or_else(sections)
    }

    /// System prompt for one stage or a section-less reviewer request.
    fn request_system_prompt(&self, shared: &str, stage: Option<&str>) -> String {
        match (self.reviewer_shape, stage) {
            (ReviewerShape::Chain { .. }, Some(stage)) => {
                if self.reviewer_notes.trim().is_empty() {
                    format!("{shared}\n\n{stage}")
                } else {
                    format!("{shared}\n\n{stage}\n\n{}", self.reviewer_notes)
                }
            }
            (ReviewerShape::Fresh, _) | (ReviewerShape::Chain { .. }, None) => {
                system_prompt(shared, &self.reviewer_notes)
            }
        }
    }

    pub(crate) fn review_endpoint(&self) -> Option<ReviewEndpoint> {
        match &self.reviewer {
            Ok(reviewer) => Some(ReviewEndpoint {
                provider: Arc::clone(&reviewer.provider),
                reference: reviewer.model.reference.clone(),
                cost: reviewer.model.cost.clone(),
                subscription: reviewer.model.subscription,
                cache_lifetime: reviewer.cache_lifetime,
                thinking: request::lowest(&reviewer.thinking_levels),
                second_thinking: request::second_stage(&reviewer.thinking_levels),
            }),
            Err(_) => None,
        }
    }

    /// Judges `call` at step 7 (`docs/permissions.md`, "The reviewer").
    ///
    /// Public for the `review` jig's replay, which replays a source log's
    /// recorded calls through the same judge (`docs/testing.md`, "Jigs").
    pub fn review(
        &mut self,
        call: &ToolCallRequested,
        id: &ActionId,
        turn: &TurnId,
        prepared: Prepared,
    ) -> Result<Decided, Error> {
        let prompt = self.reviewer_sections();
        if self.review_over_budget() {
            return self.budget_deny(id, turn);
        }
        let under = UnderReview {
            call,
            id,
            turn,
            prepared: &prepared,
        };
        let endpoint = match &self.reviewer {
            Ok(reviewer) => ReviewEndpoint {
                provider: Arc::clone(&reviewer.provider),
                reference: reviewer.model.reference.clone(),
                cost: reviewer.model.cost.clone(),
                subscription: reviewer.model.subscription,
                cache_lifetime: reviewer.cache_lifetime,
                thinking: request::lowest(&reviewer.thinking_levels),
                second_thinking: request::second_stage(&reviewer.thinking_levels),
            },
            Err(failure) => {
                let failure = failure.clone();
                self.no_model_notice(turn, &failure)?;
                return self.review_failure(&under, failure, None);
            }
        };
        match self.ask_stage(
            ReviewStage::First,
            &under,
            &endpoint,
            &prompt.shared,
            &prompt.first,
            endpoint.thinking,
            |id| ReviewerUse::Stage1 { action_id: id },
            Some(request::FIRST_STAGE_OUTPUT_TOKENS),
            read_first,
        )? {
            StageReply::Read(First::Allow) => self.second_allow(&under, &endpoint, 1, None),
            StageReply::Read(First::Check) => match self.ask_stage(
                ReviewStage::Second,
                &under,
                &endpoint,
                &prompt.shared,
                &prompt.second,
                endpoint.second_thinking,
                |id| ReviewerUse::Stage2 { action_id: id },
                None,
                read_second,
            )? {
                StageReply::Read(Second::Allow { reason }) => {
                    self.second_allow(&under, &endpoint, 2, reason)
                }
                StageReply::Read(Second::Block { reason }) => {
                    self.second_block(&under, &endpoint, reason)
                }
                StageReply::Fail(failure) => {
                    let reviewer = Some(ReviewerRef {
                        model: endpoint.reference.clone(),
                        stage: 2,
                    });
                    self.review_failure(&under, failure, reviewer)
                }
                StageReply::Cancelled => self.review_cancelled(under.id, under.turn),
                StageReply::Budget => self.budget_deny(under.id, under.turn),
            },
            StageReply::Fail(failure) => {
                let reviewer = Some(ReviewerRef {
                    model: endpoint.reference.clone(),
                    stage: 1,
                });
                self.review_failure(&under, failure, reviewer)
            }
            StageReply::Cancelled => self.review_cancelled(id, turn),
            StageReply::Budget => self.budget_deny(id, turn),
        }
    }

    /// Judges a call directly at stage 2, as though stage 1 had returned
    /// `check`. Used by offline reviewer sweeps for a selected cohort.
    pub fn review_stage2_only(
        &mut self,
        call: &ToolCallRequested,
        id: &ActionId,
        turn: &TurnId,
        prepared: Prepared,
    ) -> Result<Decided, Error> {
        let prompt = self.reviewer_sections();
        if self.review_over_budget() {
            return self.budget_deny(id, turn);
        }
        let under = UnderReview {
            call,
            id,
            turn,
            prepared: &prepared,
        };
        let endpoint = match &self.reviewer {
            Ok(reviewer) => ReviewEndpoint {
                provider: Arc::clone(&reviewer.provider),
                reference: reviewer.model.reference.clone(),
                cost: reviewer.model.cost.clone(),
                subscription: reviewer.model.subscription,
                cache_lifetime: reviewer.cache_lifetime,
                thinking: request::lowest(&reviewer.thinking_levels),
                second_thinking: request::second_stage(&reviewer.thinking_levels),
            },
            Err(failure) => {
                let failure = failure.clone();
                self.no_model_notice(turn, &failure)?;
                return self.review_failure(&under, failure, None);
            }
        };
        match self.ask_stage(
            ReviewStage::Second,
            &under,
            &endpoint,
            &prompt.shared,
            &prompt.second,
            endpoint.second_thinking,
            |id| ReviewerUse::Stage2 { action_id: id },
            None,
            read_second,
        )? {
            StageReply::Read(Second::Allow { reason }) => {
                self.second_allow(&under, &endpoint, 2, reason)
            }
            StageReply::Read(Second::Block { reason }) => {
                self.second_block(&under, &endpoint, reason)
            }
            StageReply::Fail(failure) => self.review_failure(
                &under,
                failure,
                Some(ReviewerRef {
                    model: endpoint.reference.clone(),
                    stage: 2,
                }),
            ),
            StageReply::Cancelled => self.review_cancelled(id, turn),
            StageReply::Budget => self.budget_deny(id, turn),
        }
    }

    /// Asks one stage, once more when its verdict does not read and once
    /// more when a transient failure interrupts it, in whatever order the
    /// two arise. `parse` reads a verdict, or says what was wrong.
    #[allow(
        clippy::too_many_arguments,
        reason = "the call under review, the endpoint, the prompts, how the stage marks its usage, the cap, and the verdict reader are one ask"
    )]
    fn ask_stage<T>(
        &mut self,
        stage_kind: ReviewStage,
        under: &UnderReview<'_>,
        endpoint: &ReviewEndpoint,
        shared: &str,
        stage: &str,
        thinking: Option<contract::ThinkingLevel>,
        make_reviewer: fn(ActionId) -> ReviewerUse,
        max_output_tokens: Option<u64>,
        parse: fn(&str) -> Result<T, String>,
    ) -> Result<StageReply<T>, Error> {
        let reviewer = make_reviewer(under.id.clone());
        let mut note: Option<String> = None;
        let mut why = String::new();
        let mut last = String::new();
        let mut retried = false;
        let mut reasked = false;
        // A budget already reached admits no stage and times nothing.
        if self.review_over_budget() {
            return Ok(StageReply::Budget);
        }
        // One entered stage's timer, with the session's registered name
        // for the call under review. The public replay entry built
        // outside the registry has no validated name and times nothing.
        // The registry lookup is diagnostic-only: at `info` the cost
        // stays one level check, with no lookup, clone or allocation.
        let _stage = self
            .diag
            .writer()
            .debugging()
            .then(|| {
                self.tools
                    .get_key_value(under.call.name.as_str())
                    .and_then(|(registered, _)| {
                        self.diag
                            .timed_tool(contract::diag::Op::ToolReviewer, registered)
                    })
            })
            .flatten();
        for _ in 0.. {
            if self.review_over_budget() {
                return Ok(StageReply::Budget);
            }
            let (conversation, previous, chain, cut) = match self.reviewer_shape {
                ReviewerShape::Fresh => {
                    let (conversation, previous) =
                        self.review_conversation(under, stage, note.as_deref());
                    (conversation, previous, None, None)
                }
                ReviewerShape::Chain { .. } => {
                    let (conversation, base, previous, cut) =
                        self.chain_conversation(under, stage_kind, note.as_deref());
                    (conversation, previous, Some(base), Some(cut))
                }
            };
            match self.send_review_with_thinking(
                under.turn,
                endpoint,
                thinking,
                reviewer.clone(),
                shared,
                Some(stage),
                conversation,
                previous,
                max_output_tokens,
            )? {
                Ok(reply) => {
                    let text = reply.text();
                    let parsed = parse(&text);
                    // Only a reply that reads extends the chain: an unread
                    // reply leaves it as it was, so the re-ask rebuilds from
                    // the same base and never repeats the item and tail.
                    if let (Some(chain), Some(cut), true) = (chain, cut, parsed.is_ok()) {
                        let word = parsed_verdict(stage_kind, &text);
                        self.remember_reviewer_chain(stage_kind, chain, cut, endpoint, word);
                    }
                    match parsed {
                        Ok(reading) => return Ok(StageReply::Read(reading)),
                        Err(unread) => {
                            why = unread;
                            last = text;
                            if reasked {
                                break;
                            }
                            reasked = true;
                            note = Some(format!(
                                "Your reply could not be read: {why}. Reply in the form the \
                                 instructions give."
                            ));
                        }
                    }
                }
                Err(CallError::Failed {
                    failure,
                    should_retry,
                    ..
                }) => match reviewer_retry(&self.retry, &failure, should_retry, retried) {
                    crate::Decision::Retry(delay) => {
                        retried = true;
                        // A budget reached while the failure was in hand
                        // denies without waiting.
                        if self.review_over_budget() {
                            return Ok(StageReply::Budget);
                        }
                        // A cancel that landed during the failing call ends
                        // the turn before any wait.
                        if self.turn_cancelled() {
                            return Ok(StageReply::Cancelled);
                        }
                        // The deadline is anchored before the wait, as the
                        // model-call retries anchor it.
                        let clock = self.log.clock().clone();
                        let now = clock.now();
                        let until = now.checked_add(delay).unwrap_or(now);
                        if self.wait_retry(until) {
                            return Ok(StageReply::Cancelled);
                        }
                    }
                    crate::Decision::Fail(failure) => {
                        return Ok(StageReply::Fail(failure));
                    }
                },
                Err(CallError::Cancelled { .. }) => return Ok(StageReply::Cancelled),
            }
        }
        // The escalation carries the last reply, quoted: a person's
        // escalation may show reviewer text that no reviewer request may.
        Ok(StageReply::Fail(unreadable(&format!(
            "{why}, but got {last:?}"
        ))))
    }

    /// A reviewer `allow`: the call runs.
    fn second_allow(
        &mut self,
        under: &UnderReview<'_>,
        endpoint: &ReviewEndpoint,
        stage: u8,
        reason: Option<String>,
    ) -> Result<Decided, Error> {
        self.consecutive = 0;
        let reviewer = Some(ReviewerRef {
            model: endpoint.reference.clone(),
            stage,
        });
        let mut line = resolved(None, Decision::Allow, DecidedBy::Reviewer, reason, reviewer);
        line.call = Some(reviewed_call(under));
        line.hosts = under.prepared.effects.hosts.clone();
        self.append(&Event::PermissionResolved(line), under.turn, Some(under.id))?;
        Ok(Ok(under.prepared.clone()))
    }

    /// A reviewer `block`: counted, then escalated or returned to the model.
    fn second_block(
        &mut self,
        under: &UnderReview<'_>,
        endpoint: &ReviewEndpoint,
        reason: String,
    ) -> Result<Decided, Error> {
        self.consecutive += 1;
        self.session_blocks += 1;
        let reviewer = Some(ReviewerRef {
            model: endpoint.reference.clone(),
            stage: 2,
        });
        let cause = if self.consecutive >= self.limits.consecutive {
            Escalation::ConsecutiveBlocks {
                reason: reason.clone(),
            }
        } else if self.session_blocks >= self.limits.session {
            Escalation::SessionBlocks {
                reason: reason.clone(),
            }
        } else {
            let completed = self.reviewer_deny(under, reason, reviewer)?;
            return Ok(Err(completed));
        };
        self.escalate(under, cause, reason, reviewer)
    }

    /// A reviewer failure: counted and escalated. Never an allow. `reviewer`
    /// names the model and the stage that failed; `None` when the reviewer
    /// could not be set up, and the denial is then `no_reviewer`.
    fn review_failure(
        &mut self,
        under: &UnderReview<'_>,
        failure: Failure,
        reviewer: Option<ReviewerRef>,
    ) -> Result<Decided, Error> {
        self.consecutive += 1;
        self.session_blocks += 1;
        let reason = failure.message.clone();
        let escalation = Escalation::ReviewerFailed { error: failure };
        self.escalate(under, escalation, reason, reviewer)
    }

    /// Whether a session cannot receive an answer from a person.
    pub(crate) fn no_answer_possible(&self) -> bool {
        !self.answerable
    }

    /// Hands the call to a person, or denies it where no answer is possible.
    fn escalate(
        &mut self,
        under: &UnderReview<'_>,
        escalation: Escalation,
        reason: String,
        reviewer: Option<ReviewerRef>,
    ) -> Result<Decided, Error> {
        if self.no_answer_possible() {
            let completed = self.reviewer_deny(under, reason, reviewer)?;
            return Ok(Err(completed));
        }
        match self.ask(
            under.id,
            under.turn,
            &under.call.name,
            &under.prepared.effects,
            AskStep::Review {
                escalation: Some(escalation),
                rule: rule_offer(&under.prepared.effects),
            },
            under.prepared.rewrite(),
        )? {
            Asked::Allow => {
                self.consecutive = 0;
                Ok(Ok(under.prepared.clone()))
            }
            Asked::Deny(completed) => {
                self.consecutive = 0;
                Ok(Err(completed))
            }
            Asked::Gone(completed) => {
                // No answer is possible: the block budget still applies.
                self.check_block_end();
                Ok(Err(completed))
            }
            // A cancel is neither a reviewer allow nor a person's answer, so
            // the run of consecutive blocks stands (`docs/permissions.md`,
            // "What happens on a block").
            Asked::Cancelled => Ok(Err(self.cancelled_before_ran())),
            // The idle delay passed. `idle_left` is set; the caller writes
            // nothing for this call.
            Asked::Idle => Ok(Err(self.cancelled_before_ran())),
            // The close already denied the request by `cancel`: the block
            // budget still applies, and the call completes as the reviewer's
            // block (`docs/events.md`, `permission_resolved`).
            Asked::Closed => {
                self.check_block_end();
                Ok(Err(blocked(&reason)))
            }
        }
    }

    /// The reviewer's conversation: the transcript cut after the call, then
    /// its effects, then the stage item. Moves the shared cursor past the
    /// cut; the batch builds through `cut_for` and `stage_conversation`
    /// instead, chaining a local cursor so the shared one moves once.
    /// Visible for the batch-build unit test's serial oracle.
    pub(crate) fn review_conversation(
        &mut self,
        under: &UnderReview<'_>,
        stage: &str,
        note: Option<&str>,
    ) -> (Vec<Input>, Option<usize>) {
        let cut = cut_for(&self.reviewed, under.id);
        let previous = self.reviewer_sent;
        self.reviewer_sent = Some(cut);
        let item = under_item(
            under.prepared,
            &under.call.name,
            &self.workspace_label,
            self.changes.added(),
        );
        (
            stage_conversation(&self.reviewed, cut, item, stage, note),
            previous,
        )
    }

    fn chain_conversation(
        &self,
        under: &UnderReview<'_>,
        stage_kind: ReviewStage,
        note: Option<&str>,
    ) -> (Vec<Input>, Vec<Input>, Option<usize>, usize) {
        let cut = cut_for(&self.reviewed, under.id);
        let prior = match stage_kind {
            ReviewStage::First => self.reviewer_first_chain.as_ref(),
            ReviewStage::Second => self.reviewer_second_chain.as_ref(),
        };
        let previous_end = prior.map(|chain| chain.conversation.len());
        let previous_cut = prior.map_or(0, |chain| chain.reviewed_cut).min(cut);
        let mut base = prior.map_or_else(Vec::new, |chain| chain.conversation.clone());
        base.extend(
            self.reviewed
                .iter()
                .skip(previous_cut)
                .take(cut.saturating_sub(previous_cut))
                .map(|item| item.input.clone()),
        );
        base.push(under_item(
            under.prepared,
            &under.call.name,
            &self.workspace_label,
            self.changes.added(),
        ));
        base.push(Input::User {
            text: match stage_kind {
                ReviewStage::First => {
                    "Quick check of the call above: reply with one word, check or allow."
                }
                ReviewStage::Second => {
                    "Careful check of the call above: one-sentence reason, then allow or block on the last line."
                }
            }
            .to_owned(),
            images: Vec::new(),
        });
        let mut conversation = base.clone();
        if let Some(note) = note {
            conversation.push(Input::User {
                text: note.to_owned(),
                images: Vec::new(),
            });
        }
        (conversation, base, previous_end, cut)
    }

    fn remember_reviewer_chain(
        &mut self,
        stage: ReviewStage,
        mut conversation: Vec<Input>,
        cut: usize,
        endpoint: &ReviewEndpoint,
        word: Option<&'static str>,
    ) {
        if matches!(self.reviewer_shape, ReviewerShape::Chain { verdicts: true })
            && let Some(word) = word
        {
            conversation.push(Input::Assistant {
                model: endpoint.reference.clone(),
                text: word.to_owned(),
                provider_item: None,
            });
        }
        let chain = Some(ReviewerChain {
            conversation,
            reviewed_cut: cut,
        });
        match stage {
            ReviewStage::First => self.reviewer_first_chain = chain,
            ReviewStage::Second => self.reviewer_second_chain = chain,
        }
    }

    /// Builds one first-stage request without moving the shared cursor:
    /// `sent` is the cursor the build chains from, and `cut` is the value
    /// the shared cursor holds after it. The batch builds every call's in
    /// request order over the fixed `reviewed` vec, so the bytes match the
    /// serial path's; only the provider round trips overlap.
    #[allow(
        clippy::too_many_arguments,
        reason = "the call under review, the endpoint and prompts, the note, and the chained cursor are one build"
    )]
    pub(crate) fn build_stage1(
        &self,
        under: &UnderReview<'_>,
        endpoint: &ReviewEndpoint,
        shared: &str,
        stage: &str,
        note: Option<&str>,
        sent: Option<usize>,
    ) -> BuiltStage1 {
        let cut = cut_for(&self.reviewed, under.id);
        let item = under_item(
            under.prepared,
            &under.call.name,
            &self.workspace_label,
            self.changes.added(),
        );
        let conversation = stage_conversation(&self.reviewed, cut, item, stage, note);
        let request = self.review_request(
            endpoint,
            endpoint.thinking,
            self.request_system_prompt(shared, Some(stage)),
            conversation,
            sent,
            Some(request::FIRST_STAGE_OUTPUT_TOKENS),
        );
        BuiltStage1 {
            request,
            reviewer_use: ReviewerUse::Stage1 {
                action_id: under.id.clone(),
            },
            cut,
        }
    }
    /// Sends one reviewer request and records its usage, marked with what
    /// the reviewer was doing, so the spend ties to the call under review.
    /// A call that ended without a reply writes what it saw, and a reviewer
    /// reply is not streamed to watchers.
    #[allow(
        clippy::too_many_arguments,
        reason = "the turn, the endpoint, what the reviewer was doing, and the request are one send"
    )]
    fn send_review(
        &mut self,
        turn: &TurnId,
        endpoint: &ReviewEndpoint,
        reviewer: ReviewerUse,
        shared: &str,
        conversation: Vec<Input>,
        previous_end: Option<usize>,
        max_output_tokens: Option<u64>,
    ) -> Result<Result<Reply, CallError>, Error> {
        self.send_review_with_thinking(
            turn,
            endpoint,
            endpoint.thinking,
            reviewer,
            shared,
            None,
            conversation,
            previous_end,
            max_output_tokens,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the turn, endpoint, stage level, reviewer use, prompt and request are one send"
    )]
    fn send_review_with_thinking(
        &mut self,
        turn: &TurnId,
        endpoint: &ReviewEndpoint,
        thinking: Option<contract::ThinkingLevel>,
        reviewer: ReviewerUse,
        shared: &str,
        stage_section: Option<&str>,
        conversation: Vec<Input>,
        previous_end: Option<usize>,
        max_output_tokens: Option<u64>,
    ) -> Result<Result<Reply, CallError>, Error> {
        let request = self.review_request(
            endpoint,
            thinking,
            self.request_system_prompt(shared, stage_section),
            conversation,
            previous_end,
            max_output_tokens,
        );
        self.send_snapshot(endpoint, reviewer, request, turn)
    }

    /// Sends one stage request built from the snapshot and records its
    /// usage inline, as the serial path does.
    fn send_snapshot(
        &mut self,
        endpoint: &ReviewEndpoint,
        reviewer: ReviewerUse,
        request: ModelRequest,
        turn: &TurnId,
    ) -> Result<Result<Reply, CallError>, Error> {
        let call = start_review_call(&endpoint.provider, self.reviewer_observe.as_ref(), &request);
        let reply = crate::cancel::run_cancellable(&self.cancel, call, &mut |_| {});
        self.record_review_usage(&reply, endpoint, reviewer, turn)?;
        Ok(reply)
    }

    /// One reviewer request's bytes: the shared instructions with the
    /// person's notes, the stage's conversation, and the cursor the cache
    /// chain extends from. One builder serves the serial send and every
    /// batch request, so the two match byte for byte.
    fn review_request(
        &self,
        endpoint: &ReviewEndpoint,
        thinking: Option<contract::ThinkingLevel>,
        system_prompt: String,
        conversation: Vec<Input>,
        previous_end: Option<usize>,
        max_output_tokens: Option<u64>,
    ) -> ModelRequest {
        ModelRequest {
            system_prompt,
            tools: Vec::new(),
            thinking,
            tool_choice: "auto".to_owned(),
            cache_lifetime: endpoint.cache_lifetime,
            cache_key: self.reviewer_key.clone(),
            conversation: conversation.into(),
            previous_end,
            sent_tools: None,
            max_output_tokens,
            // No input the reviewer builds holds an image or a PDF.
            media: Arc::default(),
        }
    }

    /// Records one reviewer reply's usage, marked with what the reviewer
    /// was doing, so the spend ties to the call under review. The serial
    /// send, the batch write-back and re-classification share it, so a
    /// fanned-out request records the same line the serial path would.
    pub(crate) fn record_review_usage(
        &mut self,
        reply: &Result<Reply, CallError>,
        endpoint: &ReviewEndpoint,
        reviewer: ReviewerUse,
        turn: &TurnId,
    ) -> Result<(), Error> {
        let (usage, inline) = match reply {
            Ok(reply) => (reply.usage(), reply.cost),
            Err(error) => (error.usage().clone(), None),
        };
        let mut recorded = crate::usage::recorded(
            usage,
            inline,
            &endpoint.reference,
            endpoint.cost.as_ref(),
            endpoint.subscription,
        );
        recorded.line.reviewer = Some(reviewer);
        let lookup = endpoint.provider.cost_lookup();
        self.write_usage(recorded, lookup, Some(turn), None)
    }

    /// Records every send of one stage in send order, and returns the reply
    /// the stage judges: the last send. Both stages share it; write-back
    /// records in request order, never the fan-out.
    fn recorded_reply(
        &mut self,
        sent: Vec<Result<Reply, CallError>>,
        reviewer: ReviewerUse,
        endpoint: &ReviewEndpoint,
        turn: &TurnId,
    ) -> Result<Result<Reply, CallError>, Error> {
        let mut last = None;
        for send in sent {
            self.record_review_usage(&send, endpoint, reviewer.clone(), turn)?;
            last = Some(send);
        }
        let Some(last) = last else {
            unreachable!("a judged stage always sent at least once");
        };
        Ok(last)
    }

    /// Judges a fanned-out call that never read: a failure or a cancel takes
    /// its serial path at `stage`. Both stages share it; only the verdict
    /// read differs.
    fn failed_stage(
        &mut self,
        error: CallError,
        stage: u8,
        under: &UnderReview<'_>,
        endpoint: &ReviewEndpoint,
    ) -> Result<Decided, Error> {
        match error {
            CallError::Failed { failure, .. } => {
                self.review_failure(under, failure, Some(reviewer_ref(endpoint, stage)))
            }
            CallError::Cancelled { .. } => self.review_cancelled(under.id, under.turn),
        }
    }

    /// Applies one call's fanned-out first-stage reply at write-back, in
    /// request order: then judges exactly as the serial path does — an
    /// allow applies, a check applies the pre-sent second stage, and
    /// failures, cancels and unreadable verdicts take their serial
    /// paths. A grant installed while an earlier call applied moots the
    /// stored second stage instead of preventing its send.
    pub(crate) fn apply_stage1(
        &mut self,
        under: &UnderReview<'_>,
        endpoint: &ReviewEndpoint,
        staged: StagedStage1,
        turn: &TurnId,
    ) -> Result<Decided, Error> {
        let StagedStage1 {
            sent,
            cancelled,
            second,
            reviewer_use,
            cut: _,
        } = staged;
        // A cancel that ended a retry wait decides the call cancelled: no
        // later send went out for any stage to judge. Write-back records
        // the cancelled call's usages when it decides the call without
        // applying, so nothing records here.
        if cancelled {
            return self.review_cancelled(under.id, under.turn);
        }
        let reply = self.recorded_reply(sent, reviewer_use, endpoint, turn)?;
        match reply {
            Err(error) => self.failed_stage(error, 1, under, endpoint),
            Ok(first) => match read_first(&first.text()) {
                Ok(First::Allow) => self.second_allow(under, endpoint, 1, None),
                Ok(First::Check) => self.apply_stored_stage2(under, endpoint, second, turn),
                // A re-ask the pre-send could not read fails here, as the
                // serial path's second unreadable reply does.
                Err(unread) => self.review_failure(
                    under,
                    unreadable(&format!("{unread}, but got {:?}", first.text())),
                    Some(reviewer_ref(endpoint, 1)),
                ),
            },
        }
    }

    /// Re-sends one first stage after an unreadable verdict or a transient
    /// failure, serially: the same note bytes and cursor the serial path's
    /// next attempt sends. Nothing records here: write-back records every
    /// send's usage, in request order.
    #[allow(
        clippy::result_large_err,
        reason = "the error is the reviewer call's, returned unchanged"
    )]
    pub(crate) fn resend_stage1(
        &mut self,
        under: &UnderReview<'_>,
        endpoint: &ReviewEndpoint,
        prompt: &Sections,
        note: Option<&str>,
        cut: usize,
    ) -> Result<Reply, CallError> {
        let item = under_item(
            under.prepared,
            &under.call.name,
            &self.workspace_label,
            self.changes.added(),
        );
        let conversation = stage_conversation(&self.reviewed, cut, item, &prompt.first, note);
        let request = self.review_request(
            endpoint,
            endpoint.thinking,
            self.request_system_prompt(&prompt.shared, Some(&prompt.first)),
            conversation,
            Some(cut),
            Some(request::FIRST_STAGE_OUTPUT_TOKENS),
        );
        self.send_only(endpoint, request)
    }

    /// Applies one call's pre-sent second stage: records its usages in
    /// send order, then judges exactly as the serial path's second ask
    /// does. A grant installed while an earlier call applied moots the
    /// stored reply instead of preventing its send.
    fn apply_stored_stage2(
        &mut self,
        under: &UnderReview<'_>,
        endpoint: &ReviewEndpoint,
        second: Option<StagedSecond>,
        turn: &TurnId,
    ) -> Result<Decided, Error> {
        let Some(second) = second else {
            unreachable!("the pre-send fans out every second stage the first asks for");
        };
        let StagedSecond { sent, cancelled } = second;
        // A cancel that ended a retry wait decides the call cancelled, as
        // the first stage does. Write-back records the cancelled call's
        // usages when it decides the call without applying, so nothing
        // records here.
        if cancelled {
            return self.review_cancelled(under.id, under.turn);
        }
        let reviewer = ReviewerUse::Stage2 {
            action_id: under.id.clone(),
        };
        let reply = self.recorded_reply(sent, reviewer, endpoint, turn)?;
        match reply {
            Err(error) => self.failed_stage(error, 2, under, endpoint),
            Ok(first) => match read_second(&first.text()) {
                Ok(Second::Allow { reason }) => self.second_allow(under, endpoint, 2, reason),
                Ok(Second::Block { reason }) => self.second_block(under, endpoint, reason),
                // A re-ask the pre-send could not read fails here, as the
                // serial path's second unreadable reply does.
                Err(unread) => self.review_failure(
                    under,
                    unreadable(&format!("{unread}, but got {:?}", first.text())),
                    Some(reviewer_ref(endpoint, 2)),
                ),
            },
        }
    }

    /// Sends one second-stage request built from the call's snapshot: the
    /// transcript cut, the call's effects item, and the second instruction.
    /// Nothing records here: write-back records the usage in request order.
    #[allow(
        clippy::result_large_err,
        reason = "the error is the reviewer call's, returned unchanged"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "the call under review, the endpoint and prompts, the snapshot item and cut, the re-ask note, and the turn are one send"
    )]
    pub(crate) fn send_stage2(
        &mut self,
        endpoint: &ReviewEndpoint,
        prompt: &Sections,
        item: &Input,
        cut: usize,
        note: Option<&str>,
    ) -> Result<Reply, CallError> {
        let conversation =
            stage_conversation(&self.reviewed, cut, item.clone(), &prompt.second, note);
        let request = self.review_request(
            endpoint,
            endpoint.second_thinking,
            self.request_system_prompt(&prompt.shared, Some(&prompt.second)),
            conversation,
            Some(cut),
            None,
        );
        self.send_only(endpoint, request)
    }

    /// Sends one reviewer request without recording its usage: the
    /// batch's pre-sends go out before any call applies, and write-back
    /// records every usage in request order.
    #[allow(
        clippy::result_large_err,
        reason = "the error is the reviewer call's, returned unchanged"
    )]
    fn send_only(
        &mut self,
        endpoint: &ReviewEndpoint,
        request: ModelRequest,
    ) -> Result<Reply, CallError> {
        let call = start_review_call(&endpoint.provider, self.reviewer_observe.as_ref(), &request);
        crate::cancel::run_cancellable(&self.cancel, call, &mut |_| {})
    }

    /// A cancelled review completes `cancelled`, not denied: its resolved
    /// line stays, decided by the cancel.
    fn review_cancelled(&mut self, id: &ActionId, turn: &TurnId) -> Result<Decided, Error> {
        self.append(
            &Event::PermissionResolved(resolved(
                None,
                Decision::Deny,
                DecidedBy::Cancel,
                Some("The review was cancelled.".to_owned()),
                None,
            )),
            turn,
            Some(id),
        )?;
        Ok(Err(self.cancelled_before_ran()))
    }

    /// Denies the call with no `permission_requested`: no answer is
    /// possible. With a reviewer it is the reviewer's block; with none, none
    /// could be set up, and the denial is `no_reviewer`. Past the session
    /// limit, the turn ends `failed` with code `blocked` once the step's
    /// calls complete.
    fn reviewer_deny(
        &mut self,
        under: &UnderReview<'_>,
        reason: String,
        reviewer: Option<ReviewerRef>,
    ) -> Result<Box<ToolCallCompleted>, Error> {
        let decided_by = if reviewer.is_some() {
            DecidedBy::Reviewer
        } else {
            DecidedBy::NoReviewer
        };
        let mut line = resolved(
            None,
            Decision::Deny,
            decided_by,
            Some(reason.clone()),
            reviewer,
        );
        line.call = Some(reviewed_call(under));
        self.append(&Event::PermissionResolved(line), under.turn, Some(under.id))?;
        self.check_block_end();
        Ok(blocked(&reason))
    }

    /// When the session limit is reached with no person to answer, the
    /// turn ends `failed` with code `blocked` once the step's calls
    /// complete.
    fn check_block_end(&mut self) {
        if self.session_blocks >= self.limits.session {
            self.turn_blocked = Some(Failure {
                code: ErrorCode::Blocked,
                message: format!(
                    "The reviewer blocked {} calls and no person can answer.",
                    self.session_blocks
                ),
                retry_after_ms: None,
                provider: None,
            });
        }
    }

    /// Denies the call without counting or escalating: the spending-budget
    /// denial goes through here.
    fn deny_quietly(
        &mut self,
        id: &ActionId,
        turn: &TurnId,
        decided_by: DecidedBy,
        reason: &str,
        tool_reason: &str,
    ) -> Result<Decided, Error> {
        self.append(
            &Event::PermissionResolved(resolved(
                None,
                Decision::Deny,
                decided_by,
                Some(reason.to_owned()),
                None,
            )),
            turn,
            Some(id),
        )?;
        Ok(Err(crate::completion::denied(
            tool_reason,
            format!("{reason} It did not run."),
        )))
    }

    /// Whether billed spend has reached `budget.usd`.
    fn review_over_budget(&self) -> bool {
        self.budget
            .is_some_and(|limit| self.ledger.spend() >= limit)
    }

    /// Denies the call at the spending budget.
    fn budget_deny(&mut self, id: &ActionId, turn: &TurnId) -> Result<Decided, Error> {
        self.deny_quietly(
            id,
            turn,
            DecidedBy::Budget,
            "The session reached its spending budget.",
            "budget_exceeded",
        )
    }

    /// The `no_model` notice, once per session, before the escalation it
    /// explains.
    fn no_model_notice(&mut self, turn: &TurnId, failure: &Failure) -> Result<(), Error> {
        if failure.code == ErrorCode::NoModel && !self.no_model_noticed {
            self.no_model_noticed = true;
            self.append(
                &Event::Notice(Notice {
                    code: ErrorCode::NoModel,
                    message: NO_MODEL_MESSAGE.to_owned(),
                    extension: None,
                }),
                turn,
                None,
            )?;
        }
        Ok(())
    }
}

/// A first-stage request built for one call: the request itself, what the
/// reviewer was doing for its usage line, and where `reviewed` cut for it.
/// `cut` is both the stage-2 rebuild point and the cursor value after it.
pub(crate) struct BuiltStage1 {
    /// The request as the serial path would send it.
    pub(crate) request: ModelRequest,
    /// What the reviewer was doing, for the usage line.
    pub(crate) reviewer_use: ReviewerUse,
    /// Where `reviewed` cut for the call.
    pub(crate) cut: usize,
}

/// One call's fanned-out first-stage reply, waiting for write-back in
/// request order. A second stage the first stage asked for is sent before
/// any call applies, in request order, so a later grant moots an already
/// sent reply instead of preventing its send (`docs/permissions.md`,
/// "How it runs").
pub(crate) struct StagedStage1 {
    /// Every first-stage send in send order: the fan-out's reply, then at
    /// most one retry and one re-ask. The last send is the one judged, and
    /// every send's usage records first at write-back.
    pub(crate) sent: Vec<Result<Reply, CallError>>,
    /// Whether a cancel ended a retry wait: no later send went out, and
    /// the call is decided cancelled.
    pub(crate) cancelled: bool,
    /// The pre-sent second stage, when the first stage asked for more.
    pub(crate) second: Option<StagedSecond>,
    /// What the usage line marks the reply as.
    pub(crate) reviewer_use: ReviewerUse,
    /// Where the shared cursor stood for the batch.
    pub(crate) cut: usize,
}

/// One call's pre-sent second-stage reply, stored for write-back.
pub(crate) struct StagedSecond {
    /// Every second-stage send in send order, as the first stage's: the
    /// last send is the one judged.
    pub(crate) sent: Vec<Result<Reply, CallError>>,
    /// Whether a cancel ended a retry wait.
    pub(crate) cancelled: bool,
}

/// What a first-stage worker carries across the thread boundary: cloned
/// `Arc`s and, per spawn, an owned call. No `&mut Loop`, no log handle
/// and no rules guard cross, so the deciding thread stays the only writer.
#[derive(Clone)]
pub(crate) struct Stage1Worker {
    /// The reviewer's provider: the only handle a worker holds.
    pub(crate) provider: Arc<dyn Provider>,
    /// The observer of the reviewer's calls, when one is installed.
    pub(crate) observe: Option<Observe>,
    /// The turn's cancel, so a cancelled turn wakes every worker.
    pub(crate) cancel: Arc<TurnCancel>,
}

/// Runs prebuilt first-stage requests, one thread each inside a
/// `thread::scope`, and returns every reply in request order. Every call
/// starts on the deciding thread, in request order, as the serial path
/// starts its own — so a recording provider sees the batch's requests in
/// the order the batch built them — and only the runs overlap. The caller
/// records usage and applies verdicts in order after the join.
pub(crate) fn fanout_stage1(
    worker: &Stage1Worker,
    requests: Vec<ModelRequest>,
) -> Vec<Result<Reply, CallError>> {
    let mut calls = Vec::with_capacity(requests.len());
    for request in requests {
        calls.push(start_review_call(
            &worker.provider,
            worker.observe.as_ref(),
            &request,
        ));
    }
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(calls.len());
        for call in calls {
            let worker = worker.clone();
            handles.push(scope.spawn(
                #[allow(
                    clippy::result_large_err,
                    reason = "the error is the reviewer call's, returned unchanged"
                )]
                move || crate::cancel::run_cancellable(&worker.cancel, call, &mut |_| {}),
            ));
        }
        let mut replies = Vec::with_capacity(handles.len());
        for handle in handles {
            // A panicking provider is a bug: unwinding carries its panic out
            // of the scope, as a serial send would unwind the deciding thread.
            replies.push(match handle.join() {
                Ok(reply) => reply,
                Err(payload) => std::panic::resume_unwind(payload),
            });
        }
        replies
    })
}

/// Where `reviewed` cuts for the call `id`: after its call item, or the end
/// when the call is not shown.
fn cut_for(reviewed: &[Reviewed], id: &ActionId) -> usize {
    reviewed
        .iter()
        .position(|item| matches!(&item.shown, Shown::Call(call) if call == id))
        .map_or(reviewed.len(), |at| at + 1)
}

/// The "Call under review" item sent with the call's declared effects.
pub fn under_item(
    prepared: &Prepared,
    name: &str,
    workspace: &str,
    added: &[std::path::PathBuf],
) -> Input {
    // The call stays where it ran: the item after it names it, so the
    // reviewer never counts on it coming last. A per-call note, when the
    // tool sets one, follows the declared effects on its own line, in both
    // branches, so the cache still keys on the tool definition alone. The
    // added folders ride beside the workspace root, so the reviewer
    // judges the call against the same boundary the loop does.
    let declared = serde_json::to_string(&prepared.effects.declared).unwrap_or_default();
    let note = prepared
        .tool
        .review_note(&prepared.arguments)
        .map(|note| format!("\n{note}"))
        .unwrap_or_default();
    let roots = if added.is_empty() {
        String::new()
    } else {
        let folders = added
            .iter()
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!("\nAdded folders: {folders}")
    };
    let effects = match &prepared.rewritten {
        Some(changed_by) => {
            let names = changed_by.join(", ");
            let arguments = serde_json::to_string(&prepared.arguments).unwrap_or_default();
            format!(
                "Call under review: the last tool call above, {name}.\nDeclared effects: {declared}{note}\nExtension {names} rewrote this call's arguments; it runs with {arguments}\nWorkspace root: {workspace}{roots}"
            )
        }
        None => format!(
            "Call under review: the last tool call above, {name}.\nDeclared effects: {declared}{note}\nWorkspace root: {workspace}{roots}"
        ),
    };
    Input::User {
        text: effects,
        images: Vec::new(),
    }
}

/// One stage's conversation over `reviewed` cut at `cut`: the transcript to
/// the cut, then the call's effects item, then the stage item and the re-ask
/// note. Both stages match up to the stage item. The history never changes
/// after a line renders.
fn stage_conversation(
    reviewed: &[Reviewed],
    cut: usize,
    item: Input,
    stage: &str,
    note: Option<&str>,
) -> Vec<Input> {
    let mut conversation: Vec<Input> = reviewed
        .iter()
        .take(cut)
        .map(|item| item.input.clone())
        .collect();
    conversation.push(item);
    conversation.push(Input::User {
        text: stage.to_owned(),
        images: Vec::new(),
    });
    if let Some(note) = note {
        conversation.push(Input::User {
            text: note.to_owned(),
            images: Vec::new(),
        });
    }
    conversation
}

/// Starts one reviewer request: the reviewer's own factory builds the call
/// at the first attempt, never the session's. Every review stage and the
/// compaction selection share this one start; the caller records usage.
fn start_review_call(
    provider: &Arc<dyn Provider>,
    observe: Option<&Observe>,
    request: &ModelRequest,
) -> Box<dyn ModelCall> {
    match observe {
        Some(observe) => observe(request, std::num::NonZeroU32::MIN),
        None => provider.call(request),
    }
}

/// The completion of a call the reviewer blocked: the reviewer's verdict on
/// `reason`, which never ran. What [`Loop::reviewer_deny`] completes a
/// denied call with, and what a `close` taken while an escalation waits
/// completes it with, the decision line already written.
fn blocked(reason: &str) -> Box<ToolCallCompleted> {
    crate::completion::denied(
        "reviewer",
        format!(
            "The reviewer blocked this call: {reason} Respect this boundary and find \
             another way to do the task. It did not run."
        ),
    )
}

/// The reviewed call's declared effects and rewrite, for a decision that
/// raised no request: what the reviewer judged, so the `review` jig can
/// replay a call that never started.
fn reviewed_call(under: &UnderReview<'_>) -> ReviewedCall {
    let (arguments, changed_by) = under.prepared.rewrite();
    ReviewedCall {
        declared: under.prepared.effects.declared.clone(),
        always_reviewed: under.prepared.effects.always_reviewed,
        arguments,
        changed_by,
    }
}

/// A `permission_resolved` line: `request_id`, `decision`, `decided_by`,
/// `reason` and the deciding reviewer. Nothing else is ever set here: a
/// grant rides only a person's allow, feedback only a person's deny.
fn resolved(
    request_id: Option<RequestId>,
    decision: Decision,
    decided_by: DecidedBy,
    reason: Option<String>,
    reviewer: Option<ReviewerRef>,
) -> PermissionResolved {
    PermissionResolved {
        call: None,
        request_id,
        decision,
        decided_by,
        reason,
        feedback: None,
        grant: None,
        rule: None,
        reviewer,
        hosts: None,
    }
}

/// The rule an allow can remember: the call's subject and its prefix, absent
/// when no rule can match the call (`docs/permissions.md`, "What a rule
/// matches").
pub(crate) fn rule_offer(effects: &Effects) -> Option<RuleOffer> {
    if effects.always_reviewed {
        return None;
    }
    let subject = effects.subject.as_ref()?;
    Some(RuleOffer {
        subject: subject.clone(),
        prefix: effects.prefix.clone().unwrap_or_else(|| subject.clone()),
    })
}

/// The escalation a verdict still unreadable on its second ask carries: a
/// model replied, but not in the format Fiber asked for.
fn unreadable(why: &str) -> Failure {
    Failure {
        code: ErrorCode::UnreadableReply,
        message: why.to_owned(),
        retry_after_ms: None,
        provider: None,
    }
}

/// The reviewer a failure or escalation blames, at its stage.
fn reviewer_ref(endpoint: &ReviewEndpoint, stage: u8) -> ReviewerRef {
    ReviewerRef {
        model: endpoint.reference.clone(),
        stage,
    }
}
