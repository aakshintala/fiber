//! What a session's `command_accepted` and `command_rejected` lines settle:
//! the kept command each one answers, and the replayed acknowledgements the
//! relay replaces with an opening boundary at full.

use contract::SessionId;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::{CommandState, Kept, Replayed};
use crate::connection::{Hub, lock};

/// Whether `kept` still holds `id`: an acknowledgement for one it does
/// not was passed on, and is answered where it went.
pub(super) fn kept_has(kept: &Kept, id: &str) -> bool {
    lock(kept).iter().any(|(kept, _, _)| kept == id)
}

/// What settling an acknowledged command decides: either the command is
/// routed again, an accepted `rewind` or `change_workspace` starts the
/// session it names, an accepted `subscribe` becomes the kept
/// subscription, or a command the hub only partly wrote is answered
/// `indeterminate`, suppressing whatever the session sent for it.
pub(super) enum Settled {
    Reroute(String, Map<String, Value>),
    Rewound(SessionId),
    Subscribed(Map<String, Value>),
    Indeterminate(String),
}

/// Settles a kept command `line` acknowledges: it is no longer kept. A
/// command the hub only partly wrote may still have reached the session,
/// and end-of-file framing delivers its cut bytes as a final line, so any
/// answer the session sends for it is suspect: the hub suppresses it and
/// settles one `indeterminate` answer instead, and the command is never
/// routed again (`docs/invocation.md`, "Lifecycle"). A `closing`
/// rejection of any other command returns it, to be routed again, once
/// this thread has seen the exited window, whether in this answer
/// (`crate::resume::exited`) or an earlier one (`exiting`). An accepted
/// `subscribe` returns its line, to become the kept subscription.
pub(super) fn settle(
    ack: Option<&Ack>,
    kept: &Kept,
    hub: &Hub,
    session: &str,
    exiting: bool,
) -> Option<Settled> {
    let ack = ack?;
    let (id, command, state) = {
        let mut kept = lock(kept);
        if kept.is_empty() {
            return None;
        }
        let at = kept.iter().position(|(kept, _, _)| *kept == ack.id)?;
        let (_, command, state) = kept.remove(at);
        (ack.id.clone(), command, state)
    };
    // The kept lock is released before the caller takes the relays lock:
    // `route` takes relays and then kept, so the reverse order deadlocks.
    if state == CommandState::Partial {
        return Some(Settled::Indeterminate(id));
    }
    // An accepted `close` marks the session: once it exits, only a person
    // acting on it resumes it (`docs/invocation.md`, "Lifecycle").
    if ack.verdict == Verdict::Accepted
        && command.get("command").and_then(Value::as_str) == Some("close")
        && let Ok(session) = SessionId::parse(session)
    {
        hub.mark_closed(session);
    }
    match &ack.verdict {
        Verdict::Closing
            if exiting
                || SessionId::parse(session)
                    .ok()
                    .is_some_and(|session| crate::resume::exited(&hub.home, &session)) =>
        {
            Some(Settled::Reroute(id, command))
        }
        Verdict::Accepted
            if command.get("command").and_then(Value::as_str) == Some("subscribe") =>
        {
            Some(Settled::Subscribed(command))
        }
        Verdict::Accepted
            if matches!(
                command.get("command").and_then(Value::as_str),
                Some("rewind" | "change_workspace")
            ) =>
        {
            ack.rewound.clone().map(Settled::Rewound)
        }
        Verdict::Accepted | Verdict::Rejected | Verdict::Closing => None,
    }
}

/// The `command_id` of a session's `command_accepted` or
/// `command_rejected`, and what the acknowledgement settles.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Accepted,
    Rejected,
    Closing,
}

/// What one parse of a relayed session line settles: the acknowledged
/// command's id and verdict, and the session an accepted `rewind` or
/// `change_workspace` starts (`docs/events.md`, "Command acknowledgements"):
/// `result.new_session_id` with the shape the hub mints. `None` for an
/// acknowledgement that names none or names one of another shape, which
/// starts nothing. `settle` still starts one only for a kept `rewind` or
/// `change_workspace`, so a `new_session_id` value on any other command
/// is ignored.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Ack {
    pub(crate) id: String,
    pub(crate) verdict: Verdict,
    pub(crate) rewound: Option<SessionId>,
    pub(crate) last_seq: Option<u64>,
}

/// The acknowledgement, if any, and envelope sequence number from one
/// parse of a relayed session line.
pub(crate) fn acknowledgement_and_seq(line: &[u8]) -> (Option<Ack>, Option<u64>) {
    #[cfg(test)]
    ACK_PARSES.with(|count| count.set(count.get().saturating_add(1)));
    serde_json::from_slice::<Value>(line)
        .ok()
        .and_then(object::<RawAck>)
        .map(RawAck::into_parts)
        .unwrap_or((None, None))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AckKind {
    CommandAccepted,
    CommandRejected,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AckCode {
    Closing,
    #[serde(other)]
    Other,
}

fn object<T: DeserializeOwned>(value: Value) -> Option<T> {
    value
        .is_object()
        .then(|| serde_json::from_value(value).ok())
        .flatten()
}

#[derive(Deserialize)]
struct RawAck {
    #[serde(default)]
    kind: Value,
    #[serde(default)]
    payload: Value,
    #[serde(default)]
    seq: Value,
}

#[derive(Deserialize)]
struct RawPayload {
    #[serde(default)]
    command_id: Value,
    #[serde(default)]
    code: Value,
    #[serde(default)]
    result: Value,
}

#[derive(Deserialize)]
struct RawResult {
    #[serde(default)]
    last_seq: Value,
    #[serde(default)]
    new_session_id: Value,
}

impl RawAck {
    fn into_parts(self) -> (Option<Ack>, Option<u64>) {
        let seq = self.seq.as_u64();
        (self.into_ack(), seq)
    }

    fn into_ack(self) -> Option<Ack> {
        let kind = serde_json::from_value::<AckKind>(self.kind).ok()?;
        if matches!(kind, AckKind::Other) {
            return None;
        }
        let payload = object::<RawPayload>(self.payload)?;
        let id = payload.command_id.as_str()?.to_owned();
        let code = serde_json::from_value::<AckCode>(payload.code).ok();
        let verdict = if matches!(kind, AckKind::CommandAccepted) {
            Verdict::Accepted
        } else if matches!(code, Some(AckCode::Closing)) {
            Verdict::Closing
        } else {
            Verdict::Rejected
        };
        let result = object::<RawResult>(payload.result);
        let rewound = if matches!(kind, AckKind::CommandAccepted) {
            result
                .as_ref()
                .and_then(|result| result.new_session_id.as_str())
                .and_then(|next| SessionId::parse(next).ok())
        } else {
            None
        };
        let last_seq = if verdict == Verdict::Accepted {
            result.and_then(|result| result.last_seq.as_u64())
        } else {
            None
        };
        Some(Ack {
            id,
            verdict,
            rewound,
            last_seq,
        })
    }
}

// Counts the typed passes over relayed lines, on the calling thread: the
// parse's result is consumed inside the relay thread, and no client-visible
// line differs between one parse and five, so nothing outside can count it.
// Test-only; non-test builds never call it.
#[cfg(test)]
thread_local! {
    static ACK_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many typed passes over relayed lines the calling thread has made
/// (`docs/testing.md`, "Testing"). The counted-work test reads it on the relay thread.
#[cfg(test)]
pub(crate) fn ack_parses() -> usize {
    ACK_PARSES.with(|count| count.get())
}

/// Whether `ack` is a subscription the hub sent again on this relay:
/// its id is dropped from the shared list once, so a transferred
/// level never leaks its acknowledgement to the client, while a later
/// transfer for the same relay still drops its own.
pub(super) fn muted(ack: Option<&Ack>, replayed: &Replayed) -> bool {
    let Some(ack) = ack else {
        return false;
    };
    let mut replayed = lock(replayed);
    if let Some(at) = replayed.iter().position(|muted| *muted == ack.id) {
        replayed.remove(at);
        true
    } else {
        false
    }
}
