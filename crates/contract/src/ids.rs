//! The identifiers the vocabulary names (`docs/events.md`, "Identity and
//! ordering"). Each kind of id is its own type, so one cannot be passed where
//! another belongs.

use serde::{Deserialize, Serialize};

const INVALID_SESSION_ID: &str = "a session id is `s_` followed by 16 lowercase hex digits";

/// Whether `id` has the lowercase session-id grammar minted by the Hub.
pub fn is_minted_session_id(id: &str) -> bool {
    SessionId::parse(id).is_ok()
}

#[cfg(test)]
#[path = "ids_tests.rs"]
mod tests;

/// The session an event belongs to. Opaque, and unique within Fiber home.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub String);

impl SessionId {
    /// Returns the session id's inner string unchanged.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Parses a session id: `s_` followed by exactly 16 lowercase hex digits.
    pub fn parse(text: &str) -> Result<Self, String> {
        let Some(hex) = text.strip_prefix("s_") else {
            return Err(INVALID_SESSION_ID.to_owned());
        };
        if hex.len() == 16
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            Ok(Self(text.to_owned()))
        } else {
            Err(INVALID_SESSION_ID.to_owned())
        }
    }
}

/// The turn an event is about. Opaque, and unique within its session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnId(pub String);

/// The action an event is about. Opaque, and unique within its session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionId(pub String);

/// A durable event's position in its session log: contiguous, never reset or
/// reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seq(pub u64);

/// A driver command, minted by the client that sends it
/// (`docs/invocation.md`, "The command line").
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CommandId(pub String);

/// An approval or interaction waiting on an answer; a `reply` names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(pub String);

/// A background job, a delegate's included.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub String);

/// The provider's own id for one generation, on `usage_recorded`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GenerationId(pub String);

/// The provider's own id for a tool call. Recorded to rebuild provider
/// history, never used for correlation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderCallId(pub String);
