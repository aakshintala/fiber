//! Caller attribution and the `from_session` refusal that hub and doors
//! share (`docs/permissions.md`, "Sessions on the sockets").

use crate::SessionId;
use crate::session_process::{is_keeper_process, is_session_process};
use support::clock::Clock;
use support::peer::{IncompleteWalk, PeerCredentialError, Pid, ProcessRead};

/// What a socket connection is, for the session-socket refusals: a local
/// connection carries the kernel peer pid and every session-process pid on
/// its walk, a remote websocket or port connection carries nothing, and a
/// local connection whose peer credential or walk could not be read carries
/// what is known. An incomplete walk keeps a known peer pid so the keeper
/// parent-of-parent exception can be checked; a bare direct parent is not
/// an exception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attribution {
    /// A local connection with its kernel peer pid and matching
    /// session-process pids.
    Local {
        /// The kernel-reported peer pid.
        peer_pid: Pid,
        /// Every session-process pid on the peer's strict-ancestor walk,
        /// nearest first.
        session_process_pids: Vec<Pid>,
    },
    /// A local connection whose peer credential or walk could not be
    /// read, failing closed.
    Incomplete {
        /// The kernel-reported peer pid, when the credential read held.
        peer_pid: Option<Pid>,
        /// The unreadable pid, when the walk failed; `None` when the peer
        /// credential itself could not be read.
        pid: Option<Pid>,
        /// The peer-credential read's error text, when the credential
        /// itself could not be read; the refusal names it.
        peer_error: Option<String>,
        /// The failed process read and its position in the caller walk.
        walk: Option<IncompleteWalk>,
    },
    /// A websocket or port connection, which only the hub accepts.
    Remote,
}

impl Attribution {
    /// The attribution of one accepted local connection: the kernel peer
    /// pid first, then every session-process pid on its walk. With a
    /// `boundary`, a walk that does not reach it holds no session process.
    /// A failed peer credential or walk reads as
    /// [`Attribution::Incomplete`], never as remote. The accepted socket
    /// peer's own arguments are never read: only strict ancestors are
    /// walked.
    pub fn of_peer(
        peer: Result<Pid, PeerCredentialError>,
        boundary: Option<Pid>,
        read: &dyn ProcessRead,
        clock: &dyn Clock,
    ) -> Self {
        let peer_pid = match peer {
            Ok(peer_pid) => peer_pid,
            Err(error) => {
                return Self::Incomplete {
                    peer_pid: None,
                    pid: None,
                    peer_error: Some(error.to_string()),
                    walk: None,
                };
            }
        };
        match walk_sessions(peer_pid, boundary, read, clock) {
            Ok(walk) => Self::Local {
                peer_pid,
                session_process_pids: if walk.reached_boundary || boundary.is_none() {
                    walk.walk.matched_pids
                } else {
                    Vec::new()
                },
            },
            Err(incomplete) => Self::Incomplete {
                peer_pid: Some(peer_pid),
                pid: Some(incomplete.pid),
                peer_error: None,
                walk: Some(incomplete),
            },
        }
    }

    /// Whether the connection may belong to a session: an owned local
    /// connection, or an incomplete local one, failing closed.
    pub fn session_owned(&self) -> bool {
        match self {
            Self::Local {
                session_process_pids,
                ..
            } => !session_process_pids.is_empty(),
            Self::Incomplete { .. } => true,
            Self::Remote => false,
        }
    }

    /// The kernel peer pid, when the credential read held.
    pub fn peer_pid(&self) -> Option<Pid> {
        match self {
            Self::Local { peer_pid, .. } => Some(*peer_pid),
            Self::Incomplete { peer_pid, .. } => *peer_pid,
            Self::Remote => None,
        }
    }
}

impl<'a> From<&'a Attribution> for FromSessionAttribution<'a> {
    fn from(attribution: &'a Attribution) -> Self {
        match attribution {
            Attribution::Local { .. } => Self::Local,
            Attribution::Incomplete { pid: Some(pid), .. } => Self::IncompleteWalk { pid: *pid },
            Attribution::Incomplete { peer_error, .. } => Self::Unidentified {
                peer_error: peer_error.as_deref(),
            },
            Attribution::Remote => Self::Unidentified { peer_error: None },
        }
    }
}

/// The session-process walk from `pid`, through `boundary` when there is one.
fn walk_sessions(
    pid: Pid,
    boundary: Option<Pid>,
    read: &dyn ProcessRead,
    clock: &dyn Clock,
) -> Result<support::peer::BoundedProcessWalk, IncompleteWalk> {
    match boundary {
        Some(boundary) => support::peer::walk_ancestors_until(
            pid,
            boundary,
            read,
            clock,
            is_session_process,
            is_keeper_process,
        ),
        None => {
            support::peer::walk_ancestors(pid, read, clock, is_session_process, is_keeper_process)
                .map(|walk| support::peer::BoundedProcessWalk {
                    walk,
                    reached_boundary: false,
                })
        }
    }
}

/// The session process a command is sent to.
#[derive(Debug, Clone, Copy)]
pub struct RefusalTarget {
    /// The session server's pid.
    pub pid: Pid,
    /// The process its walk must reach, when there is one.
    pub boundary: Option<Pid>,
}

/// One command to one session, for [`from_session_refusal`].
pub struct SessionRequest<'a> {
    /// The connection sending the command.
    pub attribution: &'a Attribution,
    /// Whether the command answers an approval.
    pub approval_reply: bool,
    /// The wire command name; `None` for a command that is never refused.
    pub command: Option<&'a str>,
    /// The session the command is for.
    pub session: &'a SessionId,
    /// The session's process; `None` when it cannot be read.
    pub target: Option<RefusalTarget>,
    /// Whether the caller is below a keeper the target retained.
    pub handover_caller: bool,
    /// The pid on the target's keeper lifeline, asked only when needed.
    pub lifeline: Option<&'a dyn Fn() -> Option<u32>>,
}

/// The `from_session` refusal sentence for a command to a session, if it is
/// refused. An approval answer from an owned or incomplete local connection
/// is refused with no exception. A command in the refusal set is refused
/// when the target pid is on the caller's walk, or when a session-host pid
/// from the target's parent walk is also on the caller's walk, unless the
/// target's direct parent is keeper-classified and that keeper's kernel
/// parent is the connecting peer. An unreadable target fails closed.
pub fn from_session_refusal(
    request: SessionRequest<'_>,
    read: &dyn ProcessRead,
    clock: &dyn Clock,
) -> Option<String> {
    let SessionRequest {
        attribution,
        approval_reply,
        command,
        session,
        target,
        handover_caller,
        lifeline,
    } = request;
    let caller_matches: &[Pid] = match attribution {
        Attribution::Local {
            session_process_pids,
            ..
        } => {
            if session_process_pids.is_empty() && !handover_caller {
                return None;
            }
            session_process_pids
        }
        // An incomplete caller walk fails closed unless the target's direct
        // parent is a keeper whose kernel parent is the known peer.
        Attribution::Incomplete { .. } => &[],
        Attribution::Remote => return None,
    };
    if approval_reply {
        return Some(from_session_message(
            attribution,
            FromSessionRefusal::Approval { target: session },
        ));
    }
    // The socket and the hub relay read one shared refusal set: a name
    // the set does not hold is never refused, whatever it classifies as.
    let command = command.filter(|command| crate::commands::is_from_session_command(command))?;
    let refused = || {
        Some(from_session_message(
            attribution,
            FromSessionRefusal::SessionCommand {
                command,
                target: session,
            },
        ))
    };
    let unreadable = || Some(unreadable_target_message(session, command));
    let Some(target) = target else {
        return unreadable();
    };
    // Parent and session-host ancestors come from one kernel walk, so a
    // second parent read cannot authorize against a different process tree.
    let target_walk = match walk_sessions(target.pid, target.boundary, read, clock) {
        Ok(walk) if walk.reached_boundary || target.boundary.is_none() => walk.walk,
        Ok(_) | Err(_) => return unreadable(),
    };
    let keeper_parent_exception =
        target_walk.parent_is_keeper && target_walk.grandparent_pid == attribution.peer_pid();
    if keeper_parent_exception {
        return None;
    }
    // An incomplete caller walk has no other exception: the lifeline cannot
    // vouch for a caller whose ancestry is unknown.
    if matches!(attribution, Attribution::Incomplete { .. }) {
        return refused();
    }
    // A caller below a keeper retained by this session is not the person
    // who resumed it, even when the keeper is no longer an ancestor of the
    // resumed session process.
    if handover_caller {
        return refused();
    }
    // The keeper-parent exception is for the session process that owns the
    // target's live keeper, not a shell below that keeper. Keepers also count
    // as session processes for refusal ancestry, so skip the target's direct
    // parent when finding its owning session process.
    if target_walk.parent_is_keeper
        && let (Some(query), Some(peer_pid)) = (lifeline, attribution.peer_pid())
        && query() == Some(peer_pid.0)
    {
        return None;
    }
    match attribution {
        Attribution::Incomplete { .. } => refused(),
        Attribution::Local { .. } => {
            if caller_matches.contains(&target.pid)
                || target_walk
                    .matched_pids
                    .iter()
                    .any(|pid| caller_matches.contains(pid))
            {
                refused()
            } else {
                None
            }
        }
        Attribution::Remote => None,
    }
}

/// The caller information needed to format a refused session command.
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
    /// A pairing-code request, which only the hub takes.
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
