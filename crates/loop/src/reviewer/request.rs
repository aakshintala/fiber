//! Reviewer request levels: the first stage asks for the reviewer's lowest
//! declared level; the second stage asks its selected target when supported,
//! otherwise the highest supported level between the baseline and target.

use contract::ThinkingLevel;

/// The first stage's output ceiling: a runaway guard, not the answer's
/// length (`docs/permissions.md`, "How it runs"). A model that answers with
/// one word stops on its own; a model that reasons first is billed for its
/// reasoning anyway, so cutting at the answer's length saves little and
/// loses the answer. Without a ceiling a model that ignores "one word" can
/// write up to its own output limit (131,072 tokens on Muse).
///
/// Measured on 2026-10-08 at `api.meta.ai/v1/responses`, at `minimal` with
/// no cap: `muse-spark-1.3` wrote 123-319 tokens (2.4-5.7 s) and
/// `muse-spark-1.3-contributor` wrote 195-293 tokens (2.5-6.9 s). With no
/// level sent, they wrote 533-1,315. `claude-sonnet-5-5` (and OpenRouter's
/// `anthropic/claude-sonnet-5.5`) take 3-4 tokens; `gpt-6-luna` and
/// `gemini-3.8-flash` reason for up to 50 and 82 tokens before the word.
pub(super) const FIRST_STAGE_OUTPUT_TOKENS: u64 = 4096;

/// The measured target for the second-stage request.
pub(super) const SECOND_STAGE_TARGET: ThinkingLevel = ThinkingLevel::Medium;

/// The lowest of `levels` in `ThinkingLevel::ALL` order; `None` for none.
/// Array order is ignored: what bounds the stage's cost is the model's
/// lowest declared level (`docs/model-routing.md`, "Thinking").
pub(super) fn lowest(levels: &[ThinkingLevel]) -> Option<ThinkingLevel> {
    ThinkingLevel::ALL
        .into_iter()
        .find(|level| levels.contains(level))
}

/// The target when declared; otherwise the highest declared level below the
/// target that is above the first-stage baseline. Falls back to that baseline,
/// and returns `None` when the model declares no levels.
pub(super) fn second_stage(levels: &[ThinkingLevel]) -> Option<ThinkingLevel> {
    let baseline = lowest(levels)?;
    if levels.contains(&SECOND_STAGE_TARGET) {
        return Some(SECOND_STAGE_TARGET);
    }

    ThinkingLevel::ALL
        .into_iter()
        .take_while(|level| *level != SECOND_STAGE_TARGET)
        .filter(|level| *level != baseline && levels.contains(level))
        .last()
        .or(Some(baseline))
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;
