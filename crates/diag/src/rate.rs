//! The bytes-to-tokens rate of the last preamble build (`docs/tools.md`,
//! "Seeing the tools"): every input token the build's first own request
//! reported in `usage_recorded`, whether uncached, read from the cache or
//! written to it, over that request's input size in bytes. A request that
//! reported no input tokens, as one that failed before the provider named
//! its generation, is skipped for the next. `Log::open` folds
//! one over the events it replays; the appends after it are not folded here,
//! so whoever wants the rate to follow them folds the events
//! `Log::subscribe` offers.

use std::collections::HashSet;

use contract::Envelope;
use contract::events::{Event, EventKind, UsageRecorded};

/// The bytes-to-tokens rate of the last preamble build (`docs/tools.md`,
/// "Seeing the tools").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rate {
    /// Every input token of the first own request after the build;
    /// None until that request's `usage_recorded`.
    input_tokens: Option<u64>,
    /// That request's input size in bytes; 0 before one.
    input_bytes: u64,
}

impl Rate {
    /// `bytes` in tokens: floor(bytes * input_tokens / input_bytes) in u128,
    /// saturating at u64::MAX; None before the first own request after the
    /// last build, or when that request's input size is 0 bytes.
    pub fn tokens(&self, bytes: u64) -> Option<u64> {
        let input_tokens = self.input_tokens?;
        if self.input_bytes == 0 {
            return None;
        }
        let tokens = u128::from(bytes) * u128::from(input_tokens) / u128::from(self.input_bytes);
        Some(u64::try_from(tokens).unwrap_or(u64::MAX))
    }

    /// The source numerator and denominator for a projected view input.
    pub fn source_values(&self) -> (Option<u64>, u64) {
        (self.input_tokens, self.input_bytes)
    }
}

/// What `log` keeps to fold the rate: the rate, the last build's model, and
/// the action ids of the `assistant_message_started` lines since the latest
/// build while its numerator is unset.
#[derive(Debug, Default, Clone)]
pub struct RateFold {
    rate: Rate,
    model: Option<String>,
    started: HashSet<String>,
}

impl RateFold {
    /// Folds one appended or replayed line.
    pub fn fold(&mut self, line: &Envelope) {
        let kind = line.kind();
        if kind == EventKind::PreambleBuilt {
            self.rate = Rate::default();
            self.model = line
                .payload
                .get("model")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            self.started.clear();
        } else if kind == EventKind::AssistantMessageStarted {
            if self.rate.input_tokens.is_none()
                && let Some(action) = &line.action_id
            {
                self.started.insert(action.0.clone());
            }
        } else if kind == EventKind::UsageRecorded
            && self.rate.input_tokens.is_none()
            && line
                .action_id
                .as_ref()
                .is_some_and(|action| self.started.contains(&action.0))
            && let Ok(Some(Event::UsageRecorded(recorded))) = Event::from_envelope(line)
            && recorded.extension.is_none()
            && recorded.origin_session_id.is_none()
            && self.model.as_deref() == Some(recorded.model.as_str())
            && recorded.input_media != Some(true)
            && recorded.input_bytes > 0
            && input_tokens(&recorded) > 0
        {
            self.rate = Rate {
                input_tokens: Some(input_tokens(&recorded)),
                input_bytes: recorded.input_bytes,
            };
            self.started.clear();
        }
    }

    /// Whether [`RateFold::fold`] reads a line of this kind. `Log::open`
    /// fully parses only these and the latest-wins kinds.
    pub fn reads(kind: &str) -> bool {
        matches!(
            EventKind::from_name(kind),
            EventKind::PreambleBuilt
                | EventKind::AssistantMessageStarted
                | EventKind::UsageRecorded
        )
    }

    /// The rate folded so far.
    pub fn rate(&self) -> Rate {
        self.rate
    }
}

/// Every input token `recorded` reports: uncached, read from the cache and
/// written to it, each addition saturating.
pub(crate) fn input_tokens(recorded: &UsageRecorded) -> u64 {
    recorded.tokens.cache_write.values().fold(
        recorded
            .tokens
            .input
            .saturating_add(recorded.tokens.cache_read),
        |sum, written| sum.saturating_add(*written),
    )
}

#[cfg(test)]
#[path = "rate_tests.rs"]
mod tests;
