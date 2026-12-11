use crate::SessionId;
use support::peer::Pid;

/// The caller information needed to format a refused session command.
/// Hub and doors retain their own process-attribution types and convert only
/// the details that affect this sentence.
pub enum FromSessionAttribution<'a> {
    /// The connection comes from inside a session.
    Local,
    /// The process walk stopped at an unreadable pid.
    IncompleteWalk {
        /// The unreadable pid.
        pid: Pid,
    },
    /// The peer process could not be identified, with its read error when
    /// one is available.
    Unidentified {
        /// The peer-credential error, when one is available.
        peer_error: Option<&'a str>,
    },
}

/// The refused command class named in a `from_session` message.
pub enum FromSessionRefusal<'a> {
    /// An approval answer to a session.
    Approval {
        /// The session the approval is for.
        target: &'a SessionId,
    },
    /// A command sent to a session.
    SessionCommand {
        /// The refused wire command.
        command: &'a str,
        /// The refused session.
        target: &'a SessionId,
    },
    /// A pairing-code request. Doors do not convert any request to this
    /// hub-only case.
    PairingCode,
}

impl FromSessionRefusal<'_> {
    fn command(&self) -> &str {
        match self {
            FromSessionRefusal::Approval { .. } => "reply",
            FromSessionRefusal::SessionCommand { command, .. } => command,
            FromSessionRefusal::PairingCode => "pairing_code",
        }
    }
}

/// Formats the `from_session` refusal sentence for the caller and command.
pub fn from_session_message<'a>(
    attribution: impl Into<FromSessionAttribution<'a>>,
    refusal: impl Into<FromSessionRefusal<'a>>,
) -> String {
    let attribution = attribution.into();
    let refusal = refusal.into();
    match attribution {
        FromSessionAttribution::Local => match refusal {
            FromSessionRefusal::Approval { target } => format!(
                "Only a person answers an approval. This connection comes from inside a session, so `reply` to session `{}` is refused.",
                target.0
            ),
            FromSessionRefusal::SessionCommand { command, target } => format!(
                "A connection from inside a session cannot send `{command}` to session `{}`.",
                target.0
            ),
            FromSessionRefusal::PairingCode => {
                "A connection from inside a session cannot ask for a pairing code.".to_owned()
            }
        },
        FromSessionAttribution::IncompleteWalk { pid } => {
            let command = refusal.command();
            format!(
                "The process walk from this connection is incomplete at unreadable pid `{pid}`, so `{command}` is refused."
            )
        }
        FromSessionAttribution::Unidentified { peer_error } => {
            let command = refusal.command();
            format!(
                "This connection's process could not be identified ({}), so `{command}` is refused.",
                peer_error.unwrap_or("unknown error")
            )
        }
    }
}

/// Formats the refusal sentence when the refused target session's process
/// cannot be read. The sentence names the target, not the caller.
pub fn unreadable_target_message(target: &SessionId, command: &str) -> String {
    format!(
        "Session `{}`'s process could not be read, so `{command}` is refused.",
        target.0
    )
}
