//! The relay from one client connection to session sockets
//! (`docs/invocation.md`, "What the hub speaks"): a command with a
//! `session_id` is passed to that session's socket without the key, and
//! what the session sends is passed back. A session whose socket accepts
//! no connection is resumed first.
//!
//! A subscription belongs to the hub connection, not to one session
//! socket: a `subscribe` is kept once the session accepts it, and a later
//! accepted `subscribe` replaces the kept one, so a reconnect to that
//! session sends it again under a hub-minted id before the client's
//! command, replacing its accepted full acknowledgement with `stream_reopened`
//! before the fold and muting other replay acknowledgements. A `subscribe`
//! the session rejects, or never answers, is not kept. A reconnect waits
//! for the old relay thread to deliver every acknowledgement it read
//! before it reads the kept subscription, so the replay is the accepted
//! level. The wait holds no lock; the joined thread waits only on the
//! session stream and the client writer. A client that stops reading can
//! hold the old thread in its forward of a later line, after that line is
//! already kept, until the client reads or disconnects; only that client's
//! own reconnect waits.
//!
//! A `closing` answer from a session whose log ends in `fiber_exited` is
//! not passed on: the command is routed again to the resumed session. A
//! relay that saw the exited window, or whose write failed, is retiring:
//! commands routed to it queue unsent, and its thread passes them on in
//! the order they were read (`crate::retire`).
//!
//! A session that resumes is subscribed again at the level the connection
//! last held, with no client command (`crate::rejoin`), and a full replay
//! sends `stream_reopened` before the fold. A running session
//! that closes the connection gets `stream_closed` and loses the kept
//! level first (`crate::closed`).

use std::io::BufReader;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use contract::commands::SubscribeLevel;
use contract::diag::DebugLog;
use contract::{CommandId, ErrorCode, HubEventKind, SessionId};
pub(crate) use contract::{from_session_message, unreadable_target_message};
use serde_json::{Map, Value};

mod ack;
mod delegate_tail;
mod relays;

use crate::connection::{Hub, Refused, lock, reject};
use crate::retire::{AckOrder, Retire, report};

pub(crate) use ack::Ack;
pub(crate) use ack::Verdict;
#[cfg(test)]
pub(crate) use ack::ack_parses;
#[cfg(test)]
pub(crate) use ack::acknowledgement_and_seq;
use ack::{Settled, kept_has, muted, settle};
pub(crate) use relays::Relays;

/// Private metadata the hub adds after parsing a local client's command.
const FORWARDED_PEER_PID: &str = "__fiber_caller_pid";

/// The commands relayed on one session connection that the session has
/// not acknowledged yet: each command id, its line without the
/// `session_id`, and how far its write got, so a `closing`
/// answer can route it again and a retiring relay can pass on what it
/// never wrote. Shared by the relay entry and its thread.
pub(crate) type Kept = Arc<Mutex<Vec<(String, Map<String, Value>, CommandState)>>>;

/// One relayed command's delivery state
/// (`docs/invocation.md`, "What the hub speaks"): the canonical state
/// lives in [`crate::retire::AckOrder`], which owns every move between
/// these states; a relay entry's kept commands only ever hold the write
/// outcomes (`Writing`, `Queued`, `Written`, `Partial`), since an entry
/// drops a command once it is answered and only passes on what it never
/// wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandState {
    /// The hub read the command; it reached no session socket.
    Read,
    /// A live write is in flight, owned by the kept attempt until the
    /// write or an acknowledgement wins it: an internal transient, never
    /// a client-visible result.
    Writing,
    /// Held unsent, never read by a session: queued on a retiring relay,
    /// or kept back by a write that accepted nothing.
    Queued,
    /// The whole line reached the session socket; the hub waits for its
    /// answer.
    Written,
    /// The write failed after accepting bytes the session may have read,
    /// including a whole JSON body without its line feed.
    Partial,
    /// Handed to the resumed session: the one permitted re-route.
    Rerouted,
    /// Exactly one answer reached the client.
    Answered,
    /// Ended with no answer: the client disconnected, or the session was
    /// rewound or moved.
    #[allow(
        dead_code,
        reason = "production cleanup removes state without publishing Dropped, while the transition stays in the tested lifecycle contract"
    )]
    Dropped,
}

/// The hub-minted `subscribe` ids whose acknowledgements one relay thread
/// drops: the replay it sent again, and any level transferred onto its
/// session later. Shared by the entry and its thread, so a transfer lands
/// even while the thread runs.
pub(crate) type Replayed = Arc<Mutex<Vec<String>>>;

/// One relay: the session connection, the writer the next command for it
/// uses, and the commands it has not acknowledged. The relay thread owns
/// the reader; only the write half shuts down on a failed write, so every
/// answer already in the kernel buffer is still read. The thread handle is
/// what liveness checks read: an entry whose thread is gone is recovered
/// with its queue first (`crate::retire`), so a reconnect proceeds without
/// a thread or after a panic. Acknowledgements reach the client in the
/// order the connection read the commands: each new command waits on the
/// connection's acknowledgement queue (`crate::retire`), except one the
/// session answers when it ends.
pub(crate) struct Relay {
    pub(crate) session: String,
    pub(crate) epoch: u64,
    pub(crate) writer: UnixStream,
    pub(crate) kept: Kept,
    pub(crate) replayed: Replayed,
    pub(crate) thread: Option<thread::JoinHandle<()>>,
    /// Why the relay no longer takes writes, if it does not.
    pub(crate) retiring: Option<Retire>,
    /// The session server the entry writes to, as a live pid, an
    /// unreadable live target, or a synthetic replay: the process whose
    /// ancestry the refusal check reads.
    pub(crate) target: RelayTarget,
}

/// What the relay entry's target process is: a live session server pid, a
/// live target whose pid, parent or walk could not be read (fail closed),
/// or a synthetic replay of an exited delegate, which has no target
/// process. Never an ambiguous `Option<u32>`: a live target
/// peer-credential failure cannot be mistaken for replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelayTarget {
    /// A live session server process.
    Live { pid: support::peer::Pid },
    /// A live target the check could not read: refusals fail closed.
    LiveUnreadable,
    /// A synthetic replay of an exited delegate: no target process, so no
    /// refusal applies to it.
    SyntheticReplay,
}

/// The refused command class a `from_session` message names
/// (`docs/permissions.md`, "Sessions on the sockets").
pub(crate) enum FromSessionRefusal<'a> {
    /// An approval answer to a session.
    Approval {
        /// The session the approval is for.
        target: &'a SessionId,
    },
    /// `prompt`, `steer`, `reply` or `sandbox` to a session on the
    /// caller's walk or sharing a session process with it.
    SessionCommand {
        /// The refused wire command.
        command: &'a str,
        /// The refused session.
        target: &'a SessionId,
    },
    /// `pairing_code`.
    PairingCode,
}

impl<'a> From<FromSessionRefusal<'a>> for contract::FromSessionRefusal<'a> {
    fn from(refusal: FromSessionRefusal<'a>) -> Self {
        match refusal {
            FromSessionRefusal::Approval { target } => Self::Approval { target },
            FromSessionRefusal::SessionCommand { command, target } => {
                Self::SessionCommand { command, target }
            }
            FromSessionRefusal::PairingCode => Self::PairingCode,
        }
    }
}

impl<'a> From<&'a crate::connection::Attribution> for contract::FromSessionAttribution<'a> {
    fn from(attribution: &'a crate::connection::Attribution) -> Self {
        match attribution {
            crate::connection::Attribution::Local { .. } => Self::Local,
            crate::connection::Attribution::Incomplete { pid: Some(pid), .. } => {
                Self::IncompleteWalk { pid: *pid }
            }
            crate::connection::Attribution::Incomplete { peer_error, .. } => Self::Unidentified {
                peer_error: peer_error.as_deref(),
            },
            crate::connection::Attribution::Remote => Self::Unidentified { peer_error: None },
        }
    }
}

/// Whether the stripped session command answers an approval: a `reply`
/// carrying the approval answer key (`docs/invocation.md`, "Replying").
fn is_approval_reply(stripped: &Map<String, Value>) -> bool {
    stripped.get("command").and_then(Value::as_str) == Some("reply")
        && stripped
            .get("args")
            .and_then(Value::as_object)
            .is_some_and(|args| args.contains_key("decision"))
}

/// The `from_session` refusal for a session-targeted command, if any
/// (`docs/permissions.md`, "Sessions on the sockets"). Refusal 1 rejects
/// an approval answer from an owned or incomplete local connection, with
/// no exception. Refusal 2 rejects `prompt`, `steer`, `reply` and
/// `sandbox` when the target pid is on the caller's walk, or when a
/// session-host pid from the target's parent walk is also on the caller's
/// walk, unless the target's direct parent is keeper-classified and that
/// keeper's kernel parent is the connecting peer. A synthetic replay has no
/// target process, so no refusal applies to it. An unreadable target pid,
/// parent, or walk fails closed.
pub(crate) fn session_command_refusal(
    attribution: &crate::connection::Attribution,
    stripped: &Map<String, Value>,
    target: &SessionId,
    target_state: RelayTarget,
    read: &dyn support::peer::ProcessRead,
    clock: &dyn support::clock::Clock,
) -> Option<crate::connection::Refused> {
    use crate::connection::{Attribution, Refused};
    let caller_matches: &[support::peer::Pid] = match attribution {
        Attribution::Local {
            session_process_pids,
            ..
        } => {
            if session_process_pids.is_empty() {
                return None;
            }
            session_process_pids
        }
        Attribution::Incomplete { .. } => &[],
        Attribution::Remote => return None,
    };
    // A synthetic replay has no live target process and keeps its existing
    // not-found behavior. Refusal 1 applies to every live session socket,
    // regardless of the target ancestry.
    if matches!(target_state, RelayTarget::SyntheticReplay) {
        return None;
    }
    if is_approval_reply(stripped) {
        return Some(Refused {
            code: ErrorCode::FromSession,
            message: from_session_message(attribution, FromSessionRefusal::Approval { target }),
        });
    }
    // An incomplete caller walk fails closed unless the target's direct
    // parent is a keeper whose kernel parent is the known peer.
    let command = stripped
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| contract::commands::is_from_session_command(command))?;
    let refusal = || FromSessionRefusal::SessionCommand { command, target };
    let target_pid = match target_state {
        RelayTarget::SyntheticReplay => unreachable!("synthetic replay returned above"),
        RelayTarget::LiveUnreadable => {
            return Some(Refused {
                code: ErrorCode::FromSession,
                message: unreadable_target_message(target, command),
            });
        }
        RelayTarget::Live { pid } => pid,
    };
    let target_walk = match support::peer::walk_ancestors_until(
        target_pid,
        crate::connection::process_boundary_pid(),
        read,
        clock,
        contract::session_process::is_session_process,
        contract::session_process::is_keeper_process,
    ) {
        Ok(walk) if walk.reached_boundary => walk.walk,
        Ok(_) | Err(_) => {
            return Some(Refused {
                code: ErrorCode::FromSession,
                message: unreadable_target_message(target, command),
            });
        }
    };
    // Parent and session-host ancestors come from one kernel walk, so a
    // second parent read cannot authorize against a different process tree.
    let keeper_parent_exception =
        target_walk.parent_is_keeper && target_walk.grandparent_pid == attribution.peer_pid();
    if matches!(attribution, Attribution::Incomplete { .. }) && !keeper_parent_exception {
        return Some(Refused {
            code: ErrorCode::FromSession,
            message: from_session_message(attribution, refusal()),
        });
    }
    if keeper_parent_exception {
        return None;
    }
    match attribution {
        Attribution::Incomplete { .. } => Some(Refused {
            code: ErrorCode::FromSession,
            message: from_session_message(attribution, refusal()),
        }),
        Attribution::Remote => None,
        Attribution::Local { .. } => {
            if caller_matches.contains(&target_pid)
                || target_walk
                    .matched_pids
                    .iter()
                    .any(|pid| caller_matches.contains(pid))
            {
                Some(Refused {
                    code: ErrorCode::FromSession,
                    message: from_session_message(attribution, refusal()),
                })
            } else {
                None
            }
        }
    }
}

/// The credential label an opening `subscribe` asks the resumed session
/// to start on: `None` when the command names no label. Only a subscribe
/// whose args name `credential` is read here, as the closed command line
/// (where an optional key is absent, never null), so a malformed value
/// or an unknown arg is refused `invalid_arguments` before any process
/// starts instead of launching one on a partially read hint. Anything
/// else is left for the session to read, as today.
fn startup_credential(stripped: &Map<String, Value>) -> Result<Option<String>, Refused> {
    const UNFIT: &str = "The arguments do not fit this command.";
    let is_subscribe = stripped.get("command").and_then(Value::as_str) == Some("subscribe");
    let names_credential = stripped
        .get("args")
        .and_then(Value::as_object)
        .is_some_and(|args| args.contains_key("credential"));
    if !is_subscribe || !names_credential {
        return Ok(None);
    }
    let mut command = stripped.clone();
    command.remove(FORWARDED_PEER_PID);
    match serde_json::from_value::<contract::commands::CommandLine>(Value::Object(command)) {
        Ok(line) => {
            if let contract::commands::Command::Subscribe(args) = line.command {
                Ok(args.credential)
            } else {
                Err(Refused {
                    code: ErrorCode::InvalidArguments,
                    message: UNFIT.to_owned(),
                })
            }
        }
        Err(_) => Err(Refused {
            code: ErrorCode::InvalidArguments,
            message: UNFIT.to_owned(),
        }),
    }
}

/// Passes the line to the session's socket without the `session_id` key,
/// resuming the session first when its socket accepts no connection. A
/// session the hub cannot find is rejected `session_not_found`; a resume
/// that fails is rejected with its failure. The refusal checks run in
/// [`route`], where the target session pid is known.
pub(crate) fn relay_command(
    id: &CommandId,
    session: &str,
    value: &Value,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    attribution: &crate::connection::Attribution,
) {
    if SessionId::parse(session).is_err() {
        not_found(writer, hub, id, session);
        return;
    }
    let Some(object) = value.as_object() else {
        return;
    };
    let mut stripped = object.clone();
    stripped.remove("session_id");
    stripped.remove(FORWARDED_PEER_PID);
    if let crate::connection::Attribution::Local {
        peer_pid,
        session_process_pids,
    } = attribution
        && session_process_pids.is_empty()
        && stripped
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(contract::commands::is_from_session_command)
    {
        stripped.insert(FORWARDED_PEER_PID.to_owned(), Value::from(peer_pid.0));
    }
    route(
        id,
        session,
        stripped,
        hub,
        writer,
        relays,
        None,
        false,
        Some(attribution),
    );
    #[cfg(test)]
    {
        if let Some(after) = lock(&hub.after_relay).take() {
            after();
        }
    }
}

/// Passes `stripped` to the session's oldest relay newer than `from`
/// (`None`: the oldest of all), or to a new connection: the socket that
/// accepts, or a resumed session. With `exited`, the session's log ends
/// in `fiber_exited` and a socket that accepts may be its exiting process,
/// so the connection comes from [`crate::resume::resume_exited`].
///
/// A command for a retiring relay queues unsent when its thread is alive,
/// and its thread passes the queue on in read order. A relay whose thread
/// is gone is recovered with its queue first (`crate::retire`), so a
/// reconnect proceeds without a thread or after a panic. A new command is
/// enqueued on the session's acknowledgement queue in read order, except
/// one the session answers when it ends, such as `shell`: acknowledgements
/// wait on that queue so the client reads them in command order.
/// The message of the `closing` refusal for a command to a session closed
/// through the hub, after its exit.
const CLOSED: &str = "The session was closed; a prompt resumes it.";

/// Whether `stripped` resumes a session closed through the hub: `prompt`,
/// a `full` `subscribe`, `rewind` or `change_workspace`.
fn resumes_closed(stripped: &Map<String, Value>) -> bool {
    match stripped.get("command").and_then(Value::as_str) {
        Some("prompt" | "rewind" | "change_workspace") => true,
        Some("subscribe") => subscribe_level(stripped) == Some(SubscribeLevel::Full),
        _ => false,
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the command, its session, the hub, the client and the relays are one hand-off"
)]
pub(crate) fn route(
    id: &CommandId,
    session: &str,
    stripped: Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    from: Option<u64>,
    exited: bool,
    admit: Option<&crate::connection::Attribution>,
) {
    let Some(bytes) = line_bytes(&stripped) else {
        return;
    };
    let Ok(session_id) = SessionId::parse(session) else {
        not_found(writer, hub, id, session);
        return;
    };
    // An initial route receives attribution from the accepted connection.
    // A reroute can start in the relay thread or the queue pump, so recover
    // the same immutable connection attribution from its Relays state.
    let fallback_admit = admit
        .is_none()
        .then(|| lock(relays).attribution.clone())
        .flatten();
    let admit = admit.or(fallback_admit.as_ref());
    let order = lock(relays).order.clone();
    let closing = stripped.get("command").and_then(Value::as_str) == Some("close");
    // Run before a `close` is written to the session, holding no relays
    // lock: the feed follows it first (`Feed::follow_before_close`).
    let follow_if_closing = || !closing || hub.feed.follow_before_close(session);
    // A `close` no follower could be secured for is never passed on: its
    // `session_left` might never come.
    let refuse_unfollowed = |id: &CommandId| {
        crate::retire::refuse(
            writer,
            hub,
            relays,
            session,
            id,
            &ErrorCode::IoFailed,
            "The hub could not follow the session, so it did not pass the close on.",
        );
    };
    // Both refusal classes run against a live target below. Unknown and
    // exited sessions keep their existing not-found behavior.
    // A `full` subscribe for a finished delegate never reaches a relay,
    // an opener or a resume: the exited run's log is the view, replayed
    // below, and the kept subscription follows a resume. Above
    // `serve_existing`, so the live relay never sees the command. The
    // credential check runs first, so a malformed subscribe gains no
    // accepted answer.
    let full_subscribe = stripped.get("command").and_then(Value::as_str) == Some("subscribe")
        && subscribe_level(&stripped) == Some(SubscribeLevel::Full);
    if full_subscribe {
        if let Err(refused) = startup_credential(&stripped) {
            crate::retire::refuse(
                writer,
                hub,
                relays,
                session,
                id,
                &refused.code,
                &refused.message,
            );
            return;
        }
        if crate::resume::exited_delegate(&hub.home, &session_id) {
            replay_exited_delegate(id, &session_id, &stripped, hub, writer, relays);
            return;
        }
    }
    // A `full` subscribe or `history` for a session whose workspace is
    // gone and cannot be made again reads from the log instead of
    // reaching a relay, an opener or a resume (`docs/invocation.md`,
    // "Lifecycle"). A finished delegate keeps its replay above, a
    // served session keeps its relay, and every other command falls
    // through to the resume path. The log reads run before the relays
    // snapshot is taken, holding no lock across them.
    let history = stripped.get("command").and_then(Value::as_str) == Some("history");
    if (full_subscribe || history)
        && let Some((dir, workspace_gone)) = crate::resume::gone_readable(&hub.home, &session_id)
        && !relay_serves(relays, session, from)
    {
        if full_subscribe {
            replay_gone_workspace(
                id,
                session,
                &stripped,
                hub,
                writer,
                relays,
                &dir,
                &workspace_gone,
            );
        } else {
            replay_history(id, &session_id, &stripped, hub, writer, relays, &dir);
        }
        return;
    }
    // Serves the command on the session's published relay, when one
    // outlives this call's check: every path below serves it and reports
    // true. False when no relay for the session is published: the caller
    // opens one. The re-check after taking the gate below reuses this
    // branch unchanged.
    let serve_existing = || -> bool {
        // Snapshot the target under the lock; the owner and parent reads
        // below hold no lock.
        let snapshot = {
            let held = lock(relays);
            held.entries.iter().find_map(|entry| {
                (entry.session == session && from.is_none_or(|from| entry.epoch > from))
                    .then_some((entry.epoch, entry.target))
            })
        };
        let Some((epoch, target_state)) = snapshot else {
            return false;
        };
        if let Some(attribution) = admit {
            let read = crate::connection::read_for(hub);
            if let Some(refused) = session_command_refusal(
                attribution,
                &stripped,
                &session_id,
                target_state,
                read.as_ref(),
                hub.clock.as_ref(),
            ) {
                crate::retire::refuse(
                    writer,
                    hub,
                    relays,
                    session,
                    id,
                    &refused.code,
                    &refused.message,
                );
                return true;
            }
            // The entry may have turned over while the kernel was read:
            // only the snapshotted epoch may route.
            let current = lock(relays)
                .entries
                .iter()
                .any(|entry| entry.session == session && entry.epoch == epoch);
            if !current {
                return false;
            }
        }
        let followed = follow_if_closing();
        let mut held = lock(relays);
        let Some(at) = held.entries.iter().position(|entry| {
            entry.session == session && from.is_none_or(|from| entry.epoch > from)
        }) else {
            return false;
        };
        // Liveness before enqueue: nobody passes the queue on when
        // the thread is gone, so its unsent commands are routed
        // first, then this command, each with this bound.
        let alive = held.entries.get(at).is_some_and(|entry| {
            entry
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
        });
        if !alive {
            let entry = held.entries.remove(at);
            drop(held);
            crate::retire::recover(
                entry,
                id,
                session,
                stripped.clone(),
                exited,
                hub,
                writer,
                relays,
                from,
                admit,
            );
            return true;
        }
        // A retiring relay writes nothing: what it keeps is routed again.
        if !followed
            && held
                .entries
                .get(at)
                .is_some_and(|entry| entry.retiring.is_none())
        {
            drop(held);
            refuse_unfollowed(id);
            return true;
        }
        // A new command joins the session's acknowledgement queue in
        // read order, except one the session answers when it ends.
        // After the liveness check, so a recovered queue keeps its
        // read order ahead of this command.
        if from.is_none() {
            crate::retire::enqueue_new(&order, session, id, &stripped);
        }
        if held
            .entries
            .get(at)
            .is_some_and(|entry| entry.retiring.is_some())
        {
            // Kept before anything else, so the relay thread passes
            // it on in the order it was read. Never written: the
            // session is exiting or gone.
            if let Some(entry) = held.entries.get(at) {
                lock(&entry.kept).push((id.0.clone(), stripped.clone(), CommandState::Queued));
            }
            // A recovered command is already queued; a rerouted one keeps
            // its claim.
            report(&order, id, CommandState::Queued);
            return true;
        }
        // Kept as `Writing` before the write, so the relay thread finds
        // the in-flight attempt when the session answers: the kept lock
        // arbitrates the attempt between the write and the
        // acknowledgement. The canonical `Writing` report lands only from
        // `Read` or `Queued`; a rerouted command keeps its `Rerouted`
        // claim while only its local attempt is `Writing`. The drain never
        // sees the push without the write's outcome: it collects under the
        // relays lock, which this hold keeps until the write's result
        // claims the attempt.
        #[cfg(test)]
        let before_write = held.before_command_write.take();
        #[cfg(test)]
        let after_write = held.after_command_write.take();
        #[cfg(test)]
        let cap = command_cap(before_write, &bytes);
        #[cfg(not(test))]
        let cap = None;
        let outcome = held.entries.get(at).map(|entry| {
            lock(&entry.kept).push((id.0.clone(), stripped.clone(), CommandState::Writing));
            report(&order, id, CommandState::Writing);
            write_client_command(&entry.writer, &bytes, cap)
        });
        #[cfg(test)]
        if let Some(after_write) = after_write {
            after_write();
        }
        // One candidate outcome for the kept attempt and the canonical
        // report: the kept entry takes it first, then the same value is
        // reported to `AckOrder`. An acknowledgement that consumed the
        // attempt first already won and was forwarded, so the late outcome
        // changes nothing and is not reported. The canonical claim wins
        // when the two differ: a report the command already moved past is
        // refused and keeps its state, so a `Partial` candidate after the
        // `Written -> Rerouted` claim leaves the canonical state
        // `Rerouted`.
        let state = match &outcome {
            Some(Ok(())) => CommandState::Written,
            Some(Err(partial)) if partial.written > 0 => CommandState::Partial,
            _ => CommandState::Queued,
        };
        let mut published = false;
        if let Some(entry) = held.entries.get_mut(at)
            && let Some(kept) = lock(&entry.kept)
                .iter_mut()
                .find(|(kept, _, _)| *kept == id.0)
        {
            kept.2 = state;
            published = true;
        }
        if published {
            // The whole line landed, a write that accepted nothing keeps
            // the command unsent, and a write that accepted bytes may
            // still have reached the session. A rerouted command keeps its
            // claim through the write: a `Written` report is refused and
            // the canonical state stays `Rerouted`, so a second clean exit
            // still answers it `closing`.
            report(&order, id, state);
        }
        if matches!(outcome, Some(Ok(()))) {
            return true;
        }
        // The write failed: the session is gone. Only the write half
        // shuts, so every answer already in the kernel buffer is still
        // read.
        if let Some(entry) = held.entries.get_mut(at) {
            entry.retiring = Some(Retire::Dead);
            match entry.writer.shutdown(Shutdown::Write) {
                Ok(()) | Err(_) => {}
            }
        }
        true
    };
    if serve_existing() {
        return;
    }
    // No relay for the session: at most one opener runs past here. The
    // gate is cloned under the relays lock, which is dropped before
    // blocking on it; the guard is held until the attach below
    // publishes. An opener ahead publishes first: the re-check finds its
    // entry and serves there instead.
    let gate = lock(relays).gate(session);
    #[cfg(test)]
    let at_gate = lock(relays).at_gate.take();
    #[cfg(test)]
    if let Some(at_gate) = at_gate {
        at_gate();
    }
    #[cfg(test)]
    let blocked_gate = lock(relays).blocked_gate.take();
    #[cfg(test)]
    let _held_gate = crate::connection::lock_gate(&gate, blocked_gate);
    #[cfg(not(test))]
    let _held_gate = lock(&gate);
    // Mark opening before the re-check, under one lock hold with the
    // kept read: a rejoin worker either published before this mark (the
    // check below sees its entry) or sees the mark and refuses its
    // exclusive attach, so none publishes between the check and this
    // opener's attach.
    let (kept, _opening) = {
        let mut held = lock(relays);
        (
            held.subscription(session),
            crate::rejoin::Opening::mark(&mut held, relays, session),
        )
    };
    if serve_existing() {
        // An opener ahead published first: serve there. The Opening
        // guard drops here with no lock held; its Drop takes the relays
        // lock itself.
        return;
    }
    #[cfg(test)]
    {
        // Taken out first: the pause below blocks, and must not hold
        // the hub lock while parked, so a test can re-arm it meanwhile.
        let before_open = lock(&hub.before_open).take();
        if let Some(before_open) = before_open {
            before_open();
        }
    }
    if from.is_none() {
        crate::retire::enqueue_new(&order, session, id, &stripped);
    }
    // The startup label comes from the current command, never from a
    // kept subscription. A label-bearing subscribe is read as the closed
    // command line before any process starts, so a value the session
    // would refuse never launches one; anything else is left for the
    // session to read, as today.
    let credential = match startup_credential(&stripped) {
        Ok(credential) => credential,
        Err(refused) => {
            crate::retire::refuse(
                writer,
                hub,
                relays,
                session,
                id,
                &refused.code,
                &refused.message,
            );
            return;
        }
    };
    // A session closed through the hub stays closed after its exit: only a
    // prompt, full subscribe, rewind or workspace change resumes it
    // (`docs/invocation.md`, "Lifecycle").
    let closed_exit = hub.closed(&session_id) && crate::resume::exited(&hub.home, &session_id);
    if closed_exit && !resumes_closed(&stripped) {
        crate::retire::refuse(
            writer,
            hub,
            relays,
            session,
            id,
            &ErrorCode::Closing,
            CLOSED,
        );
        return;
    }
    let opened = if exited {
        crate::resume::resume_exited(hub, &session_id, credential.as_deref())
    } else {
        crate::resume::connect_live(hub, &session_id)
            .or_else(|_| crate::resume::resume(hub, &session_id, credential.as_deref()))
    };
    let stream = match opened {
        Ok(stream) => stream,
        Err(refused) => {
            crate::retire::refuse(
                writer,
                hub,
                relays,
                session,
                id,
                &refused.code,
                &refused.message,
            );
            return;
        }
    };
    if closed_exit {
        hub.reopened(&session_id);
    }
    // With no relay published, the target identity comes from the newly
    // connected socket: a peer-credential failure is a live unreadable
    // target, never a replay. The refusal runs before the relay publishes
    // or the pending command is written.
    let target_state = match support::peer::peer_pid(&stream) {
        Ok(pid) => RelayTarget::Live { pid },
        Err(_) => RelayTarget::LiveUnreadable,
    };
    if let Some(attribution) = admit {
        let read = crate::connection::read_for(hub);
        if let Some(refused) = session_command_refusal(
            attribution,
            &stripped,
            &session_id,
            target_state,
            read.as_ref(),
            hub.clock.as_ref(),
        ) {
            crate::retire::refuse(
                writer,
                hub,
                relays,
                session,
                id,
                &refused.code,
                &refused.message,
            );
            return;
        }
    }
    #[cfg(test)]
    {
        // Taken out first: the pause below blocks, and must not hold
        // the hub lock while parked, so a test can re-arm it meanwhile.
        let after_connect = lock(&hub.after_connect).take();
        if let Some(after_connect) = after_connect {
            after_connect();
        }
    }
    if !follow_if_closing() {
        refuse_unfollowed(id);
        return;
    }
    // The retry below sends the same subscription and command again, so
    // copies stay beside the originals: the first attach moves them.
    let retry_kept = kept.clone();
    let retry_resumes = resumes_closed(&stripped);
    let retry_command = Some((id.clone(), bytes.clone(), stripped.clone()));
    // The connection's subscription first, under an id of the hub's own,
    // so the client's command reaches a subscribed connection.
    match attach_inner(
        session,
        stream,
        hub,
        writer,
        relays,
        kept,
        Some((id.clone(), bytes, stripped)),
        false,
        None,
        true,
    ) {
        AttachOutcome::Done => {}
        AttachOutcome::Stale => {
            // The just-connected socket went stale before the pending
            // command was written: the exiting process tore it down
            // between the connect and the write, so the command reached
            // no session. Resume the exited session once and attach the
            // same command id and payload there, under the same opener
            // gate and opening mark; a command is delivered once, in the
            // order read (`docs/invocation.md`, "Lifecycle"). A retry
            // that also fails is refused with the resume's own failure,
            // never a new `session_not_found` for a log that exists. A
            // session closed through the hub is not resumed for it unless
            // it is a prompt, full subscribe, rewind or workspace change.
            if hub.closed(&session_id) && !retry_resumes {
                crate::retire::refuse(
                    writer,
                    hub,
                    relays,
                    session,
                    id,
                    &ErrorCode::Closing,
                    CLOSED,
                );
                return;
            }
            match crate::resume::resume_exited(hub, &session_id, credential.as_deref()) {
                Ok(stream) => {
                    hub.reopened(&session_id);
                    #[cfg(test)]
                    {
                        // Taken out before the attach below, as
                        // `after_connect` is: the hook shuts the retry
                        // stream down, so the retry write fails.
                        let after_resume = lock(&hub.after_resume_connect).take();
                        if let Some(after_resume) = after_resume {
                            after_resume(&stream);
                        }
                    }
                    if !follow_if_closing() {
                        refuse_unfollowed(id);
                        return;
                    }
                    match attach_inner(
                        session,
                        stream,
                        hub,
                        writer,
                        relays,
                        retry_kept,
                        retry_command,
                        false,
                        None,
                        true,
                    ) {
                        AttachOutcome::Done => {}
                        AttachOutcome::Stale => {
                            // The resumed socket went stale before the
                            // write: the resumed session ended without
                            // answering, so the hub rejects the command
                            // `closing` instead of leaving it unanswered
                            // (`docs/invocation.md`, "Lifecycle").
                            crate::retire::refuse(
                                writer,
                                hub,
                                relays,
                                session,
                                id,
                                &ErrorCode::Closing,
                                "The session ended before answering.",
                            );
                        }
                        AttachOutcome::Indeterminate => {
                            // The resumed socket accepted part of the
                            // command before it went stale: the session
                            // may have read it, so the hub answers it
                            // `indeterminate` instead of refusing it
                            // `closing`.
                            crate::retire::refuse(
                                writer,
                                hub,
                                relays,
                                session,
                                id,
                                &ErrorCode::Indeterminate,
                                crate::retire::PARTIAL_WRITE_MAY_HAVE_RUN,
                            );
                        }
                    }
                }
                Err(refused) => {
                    crate::retire::refuse(
                        writer,
                        hub,
                        relays,
                        session,
                        id,
                        &refused.code,
                        &refused.message,
                    );
                }
            }
        }
        AttachOutcome::Indeterminate => {
            // The just-connected socket accepted part of the command
            // before it went stale: the session may have read it, so the
            // hub answers it `indeterminate` without resuming or
            // retrying, and never delivers it again.
            crate::retire::refuse(
                writer,
                hub,
                relays,
                session,
                id,
                &ErrorCode::Indeterminate,
                crate::retire::PARTIAL_WRITE_MAY_HAVE_RUN,
            );
        }
    }
}

/// Refuses `id` for `session` when its exited log cannot be replayed:
/// the freshly cut socket pair, its clone, or the relay thread failed to
/// start. One `IoFailed` wording for all three, so a transient resource
/// shortage reads the same wherever the replay fails.
fn could_not_replay(
    writer: &Arc<Mutex<UnixStream>>,
    hub: &Arc<Hub>,
    relays: &Arc<Mutex<Relays>>,
    session: &str,
    id: &CommandId,
) {
    crate::retire::refuse(
        writer,
        hub,
        relays,
        session,
        id,
        &ErrorCode::IoFailed,
        &format!("The hub could not replay session `{session}`."),
    );
}

/// Whether a relay already serves `session` past `from`: a gone
/// workspace reads from the log only when no relay owns the session,
/// so a draining relay keeps the command it is passing on.
fn relay_serves(relays: &Arc<Mutex<Relays>>, session: &str, from: Option<u64>) -> bool {
    lock(relays)
        .entries
        .iter()
        .any(|entry| entry.session == session && from.is_none_or(|from| entry.epoch > from))
}

/// Serves a `full` subscribe for a finished delegate from its log: the
/// replay branch of [`route`] calls this when
/// [`crate::resume::exited_delegate`] holds, before any opener, relay or
/// resume. The fold the exited run left is the view: one relay thread owns
/// a socket pair preloaded with the accept and the fold, so settling,
/// forwarding and teardown run exactly as for a session close. The entry
/// is born retiring, so a command routed while it drains queues and is
/// passed on, never written into the preloaded void; the kept `full`
/// subscription the accept settles survives the teardown, so the rejoin
/// sweep follows the delegate into its resumed run with no client command.
/// A log that vanished answers `session_not_found`, one that cannot be
/// read or serialised `log_corrupt`: never a partial fold, never a hang.
fn replay_exited_delegate(
    id: &CommandId,
    session: &SessionId,
    stripped: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
) {
    let Some((_, dir)) = crate::recent::lookup_logged(&hub.home, session) else {
        crate::retire::refuse_not_found(writer, hub, relays, session.as_str(), id);
        return;
    };
    replay_fold(
        id,
        session.as_str(),
        stripped,
        hub,
        writer,
        relays,
        &dir,
        None,
    );
}

/// Serves a `full` subscribe for a session whose workspace is gone and
/// cannot be made again from its log, as [`replay_exited_delegate`]
/// serves a finished delegate: the accept carries the missing path
/// beside the fold's boundary (`docs/invocation.md`, "Lifecycle"), and
/// nothing resumes the session. The route calls this only when no relay
/// serves the session and the delegate branch did not fire.
#[allow(
    clippy::too_many_arguments,
    reason = "the command, its session, the hub, the client and the log to replay are one hand-off"
)]
fn replay_gone_workspace(
    id: &CommandId,
    session: &str,
    stripped: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    dir: &std::path::Path,
    workspace_gone: &std::path::Path,
) {
    replay_fold(
        id,
        session,
        stripped,
        hub,
        writer,
        relays,
        dir,
        Some(&workspace_gone.display().to_string()),
    );
}

/// Replays the fold in `dir` through the synthetic-relay machinery
/// [`replay_exited_delegate`] describes: one relay thread owns a socket
/// pair preloaded with the accept and the fold, the accept carrying the
/// fold's boundary and, when given, the missing workspace path. A log
/// that vanished answers `session_not_found`, one that cannot be read
/// or serialised `log_corrupt`.
#[allow(
    clippy::too_many_arguments,
    reason = "the command, its session, the hub, the client and the log to replay are one hand-off"
)]
fn replay_fold(
    id: &CommandId,
    session: &str,
    stripped: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    dir: &std::path::Path,
    workspace_gone: Option<&str>,
) {
    let fold_read = exited_fold(dir);
    if let Some(code) = fold_read.error {
        crate::retire::refuse(
            writer,
            hub,
            relays,
            session,
            id,
            &code,
            &format!("The log of session `{session}` cannot be replayed."),
        );
        return;
    }
    let fold = fold_read.lines;
    let last = fold.last().and_then(|line| line.seq.map(|seq| seq.0));
    let mut result = Map::new();
    if let Some(last) = last {
        result.insert("last_seq".into(), Value::from(last));
    }
    if let Some(gone) = workspace_gone {
        result.insert("workspace_gone".into(), Value::from(gone));
    }
    let mut payload = Map::new();
    payload.insert("command_id".into(), Value::String(id.0.clone()));
    payload.insert("result".into(), Value::Object(result));
    let mut preloaded = crate::connection::line(hub, HubEventKind::CommandAccepted, payload);
    preloaded.push(b'\n');
    for line in &fold {
        let Ok(bytes) = serde_json::to_vec(line) else {
            crate::retire::refuse(
                writer,
                hub,
                relays,
                session,
                id,
                &ErrorCode::LogCorrupt,
                &format!("The log of session `{session}` cannot be replayed."),
            );
            return;
        };
        preloaded.extend_from_slice(&bytes);
        preloaded.push(b'\n');
    }
    let order = lock(relays).order.clone();
    crate::retire::enqueue_new(&order, session, id, stripped);
    // The preloaded fold is the synthetic session's read: the replayed
    // command counts as written, so its end may still claim the one
    // re-route.
    report(&order, id, CommandState::Written);
    let kept: Kept = Arc::new(Mutex::new(vec![(
        id.0.clone(),
        stripped.clone(),
        CommandState::Written,
    )]));
    let mark = crate::rejoin::Mark::now(&hub.home, session);
    let (hub_end, preload_end) = match UnixStream::pair() {
        Ok(pair) => pair,
        Err(_) => {
            could_not_replay(writer, hub, relays, session, id);
            return;
        }
    };
    let reader = match hub_end.try_clone() {
        Ok(reader) => reader,
        Err(_) => {
            could_not_replay(writer, hub, relays, session, id);
            return;
        }
    };
    let mut held = lock(relays);
    // The entry is born retiring, so it takes no writes, and a command
    // routed while it drains queues on it and is passed on at its end.
    // Admission with exclusive=false always succeeds, so Refused never
    // fires here; it shares the failure answer.
    match establish(
        session,
        hub,
        writer,
        relays,
        &mut held,
        Establishment {
            mark,
            exclusive: false,
            stream: hub_end,
            reader,
            kept,
            reopen: None,
            replayed: Replayed::default(),
            retiring: Some(Retire::Dead),
            pending: None,
            // A synthetic replay has no target process: the socket pair
            // is the hub's own, so its peer pid says nothing.
            target: RelayTarget::SyntheticReplay,
        },
        spawn_relay_thread,
    ) {
        Established::Running => {}
        Established::SpawnFailed(_) | Established::Refused(_, _) => {
            drop(held);
            could_not_replay(writer, hub, relays, session, id);
            return;
        }
    }
    drop(held);
    // The relay thread drains this side: a write that fails leaves a
    // thread that ends at once, and its drain drops the kept command
    // without an answer, as a session close does today.
    if write_all(&preload_end, &preloaded).is_ok() {
        preload_end.shutdown(Shutdown::Write).unwrap_or(());
    }
}

/// The durable lines of an exited delegate's log, root first: the fold a
/// `full` subscribe replays. Keep lines before a read failure so an opening
/// relay can forward that prefix before it closes an incomplete stream.
struct ExitedFold {
    lines: Vec<contract::Envelope>,
    error: Option<ErrorCode>,
}

/// Reads the durable fold of an exited session, root first. A failed
/// segment retains every whole line read before the failure, while `error`
/// keeps ordinary full-subscribe replay fail-closed.
fn exited_fold(dir: &std::path::Path) -> ExitedFold {
    let segments = match log::history(dir) {
        Ok(segments) => segments,
        Err(error) => {
            return ExitedFold {
                lines: Vec::new(),
                error: Some(exited_fold_error(error)),
            };
        }
    };
    let mut fold = Vec::new();
    for segment in &segments {
        match segment.lines(0) {
            Ok(lines) => fold.extend(lines),
            Err(_) => {
                let mut lines = match log::lines(&segment.dir) {
                    Ok(lines) => lines,
                    Err(_) => {
                        return ExitedFold {
                            lines: fold,
                            error: Some(ErrorCode::LogCorrupt),
                        };
                    }
                };
                let mut line_number = 0_u64;
                while let Some(Ok(line)) = lines.next() {
                    fold.push(line);
                    if segment.to.is_some_and(|to| to.0 == line_number) {
                        break;
                    }
                    line_number = line_number.saturating_add(1);
                }
                return ExitedFold {
                    lines: fold,
                    error: Some(ErrorCode::LogCorrupt),
                };
            }
        }
    }
    ExitedFold {
        error: fold.is_empty().then_some(ErrorCode::LogCorrupt),
        lines: fold,
    }
}

fn exited_fold_error(error: log::Error) -> ErrorCode {
    match error {
        log::Error::NotFound(_)
        | log::Error::SelectorNotFound(_)
        | log::Error::Delegate { .. }
        | log::Error::OtherProject { .. }
        | log::Error::ProjectGone { .. } => ErrorCode::SessionNotFound,
        // Only an append meets `Ended`; a history is read.
        log::Error::Ended { .. } => ErrorCode::Closing,
        log::Error::Held { .. }
        | log::Error::Poisoned { .. }
        | log::Error::Ambiguous { .. }
        | log::Error::Exists(_)
        | log::Error::Pointer { .. }
        | log::Error::Unreadable { .. }
        | log::Error::Encode(_)
        | log::Error::Io { .. } => ErrorCode::LogCorrupt,
    }
}

/// A hub-answered `history` page holds at most as many lines as the
/// session's own (`crates/doors/src/client.rs`, [`HISTORY` there]).
const HISTORY_PAGE: usize = 256;

/// The hub-answered `history` refusals, byte-identical to the session's
/// own (`crates/doors/src/client.rs`, "history").
const HISTORY_PAST: &str = "`from_seq` is past the latest line.";
const HISTORY_REVERSED: &str = "`to_seq` is before `from_seq`.";
const HISTORY_UNFIT: &str = "The arguments do not fit this command.";

/// The wording every hub-answered gone-workspace failure carries when
/// the log itself is at fault, as [`replay_fold`] answers them: the log
/// cannot be replayed.
fn cannot_replay(session: &str) -> String {
    format!("The log of session `{session}` cannot be replayed.")
}

/// Answers `history` for a session whose workspace is gone from its
/// log, page-for-page as the session would
/// (`crates/doors/src/client.rs`, "history"): at most [`HISTORY_PAGE`]
/// lines, `from_seq` past the latest line and a reversed window refused
/// `invalid_arguments`, an ancestor outside the `forked_from` chain
/// refused the same way. A log that vanished mid-route answers
/// `session_not_found`, one that cannot be read or serialised
/// `log_corrupt`. Answered directly: no relay thread exists to keep
/// order against, so nothing is queued.
#[allow(
    clippy::too_many_arguments,
    reason = "the command, its session, the hub, the client and the log to read are one hand-off"
)]
fn replay_history(
    id: &CommandId,
    session: &SessionId,
    stripped: &Map<String, Value>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    dir: &std::path::Path,
) {
    let refuse = |code: &ErrorCode, message: &str| {
        crate::retire::refuse(writer, hub, relays, session.as_str(), id, code, message);
    };
    let args: contract::commands::HistoryArgs = match stripped.get("args") {
        None => contract::commands::HistoryArgs {
            session_id: None,
            from_seq: None,
            to_seq: None,
        },
        Some(args) => match serde_json::from_value(args.clone()) {
            Ok(args) => args,
            Err(_) => {
                refuse(&ErrorCode::InvalidArguments, HISTORY_UNFIT);
                return;
            }
        },
    };
    let own = session.clone();
    // The ancestor the window counts in, resolved exactly as the session
    // resolves it: an invalid id and an id outside the `forked_from`
    // chain are refused with the session's sentences. The walk runs only
    // for an ancestor query, as the session's does, so a failure past
    // the own log the helper just read is the unresolvable parent.
    let ancestor: Option<log::Segment> = match args.session_id.as_ref().filter(|id| *id != &own) {
        None => None,
        Some(wanted) => {
            if SessionId::parse(wanted.as_str()).is_err() {
                refuse(
                    &ErrorCode::InvalidArguments,
                    &format!(
                        "{} is not a session id: one is `s_` followed by 16 lowercase hex digits.",
                        wanted.as_str()
                    ),
                );
                return;
            }
            let chain = match log::history(dir) {
                Ok(chain) => chain,
                Err(log::Error::NotFound(path)) if path.as_path() != dir => {
                    refuse(&ErrorCode::InvalidArguments, HISTORY_UNFIT);
                    return;
                }
                Err(log::Error::NotFound(_)) => {
                    refuse(
                        &ErrorCode::SessionNotFound,
                        &cannot_replay(session.as_str()),
                    );
                    return;
                }
                Err(_) => {
                    refuse(&ErrorCode::InvalidArguments, HISTORY_UNFIT);
                    return;
                }
            };
            match chain
                .into_iter()
                .rev()
                .skip(1)
                .find(|segment| segment.session_id == *wanted)
            {
                Some(segment) => Some(segment),
                None => {
                    refuse(
                        &ErrorCode::InvalidArguments,
                        &format!(
                            "Session {} is neither this session nor one it continues.",
                            wanted.as_str()
                        ),
                    );
                    return;
                }
            }
        }
    };
    // How many durable lines the window counts in: one past the
    // ancestor's held line, else the own log's lines. The helper just
    // proved the log ends in `fiber_exited`, so an open failure is the
    // mid-route vanish and a shape failure is corruption.
    let count = match ancestor.as_ref().and_then(|segment| segment.to) {
        Some(to) => to.0.saturating_add(1),
        None => match log::last_seq(dir) {
            Ok(last) => last.map_or(0, |last| last.0.saturating_add(1)),
            Err(log::Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                refuse(
                    &ErrorCode::SessionNotFound,
                    &cannot_replay(session.as_str()),
                );
                return;
            }
            Err(_) => {
                refuse(&ErrorCode::LogCorrupt, &cannot_replay(session.as_str()));
                return;
            }
        },
    };
    // The window, computed exactly as the session computes it.
    let (start, max, to) = match args.from_seq {
        Some(from_seq) => {
            let from = from_seq.0;
            if from >= count {
                refuse(&ErrorCode::InvalidArguments, HISTORY_PAST);
                return;
            }
            let max = match args.to_seq {
                Some(to) if to < from_seq => {
                    refuse(&ErrorCode::InvalidArguments, HISTORY_REVERSED);
                    return;
                }
                Some(to) => usize::try_from(to.0 - from).map_or(HISTORY_PAGE, |span| {
                    span.saturating_add(1).min(HISTORY_PAGE)
                }),
                None => HISTORY_PAGE,
            };
            (from, max, args.to_seq.map_or(u64::MAX, |to| to.0))
        }
        None => {
            if count == 0 {
                let result = serde_json::to_value(&contract::events::CommandResult::History {
                    lines: vec![],
                });
                match result {
                    Ok(result) => {
                        let _ = crate::connection::accept_result(writer, hub, id, result);
                    }
                    Err(_) => refuse(&ErrorCode::LogCorrupt, &cannot_replay(session.as_str())),
                }
                return;
            }
            let end = args.to_seq.map_or(count - 1, |to| to.0.min(count - 1));
            let back = u64::try_from(HISTORY_PAGE - 1).map_or(end, |back| back.min(end));
            let start = end - back;
            let max = usize::try_from(back).map_or(HISTORY_PAGE, |back| back + 1);
            (start, max, end)
        }
    };
    // The window's lines, read from the ancestor's segment or the whole
    // own log, then bounded by `to_seq`: a page read fails as the
    // session's fails.
    let segment = ancestor.unwrap_or(log::Segment {
        session_id: own,
        dir: dir.to_path_buf(),
        to: None,
    });
    let lines = match segment.range(start, max) {
        Ok(lines) => lines,
        Err(_) => {
            refuse(&ErrorCode::InvalidArguments, HISTORY_UNFIT);
            return;
        }
    };
    let lines: Vec<contract::Envelope> = lines
        .into_iter()
        .filter(|line| line.seq.is_some_and(|seq| seq.0 <= to))
        .collect();
    match serde_json::to_value(&contract::events::CommandResult::History { lines }) {
        Ok(result) => {
            let _ = crate::connection::accept_result(writer, hub, id, result);
        }
        Err(_) => refuse(&ErrorCode::LogCorrupt, &cannot_replay(session.as_str())),
    }
}

/// Everything `establish` needs beyond the connection: the mark to admit
/// under, the stream the entry writes and the reader its thread drains,
/// the kept subscription, the replayed ids the thread mutes, why the
/// entry no longer takes writes, and `attach_inner`'s pending-replay guard,
/// moved into the pending slot once the worker can observe its
/// acknowledgement (the replay path passes none).
struct Establishment {
    mark: crate::rejoin::Mark,
    exclusive: bool,
    stream: UnixStream,
    reader: UnixStream,
    kept: Kept,
    reopen: Option<String>,
    replayed: Replayed,
    retiring: Option<Retire>,
    pending: Option<(String, log::diag::Timer)>,
    target: RelayTarget,
}

/// What `establish` leaves behind: a thread running behind a pushed entry,
/// a refused admission (no entry pushed, the stream back for the caller to
/// shut down), or a thread that never started (no entry pushed). The
/// pending-replay guard rides along for the caller to emit outside the
/// relays lock.
enum Established {
    Running,
    Refused(Option<log::diag::Timer>, UnixStream),
    SpawnFailed(Option<log::diag::Timer>),
}

/// Starts a relay thread for `establish`: the spawner every production
/// call shares, so a test can inject a deterministic failure without a
/// resource the harness cannot control.
type RelaySpawner = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<thread::JoinHandle<()>>;

/// Starts a relay thread under the `hub-relay` name.
fn spawn_relay_thread(task: Box<dyn FnOnce() + Send>) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("hub-relay".to_owned())
        .spawn(task)
}

/// Mints the epoch, admits the session, starts the relay thread and pushes
/// its entry: the establishment `attach_inner` and `replay_exited_delegate`
/// share. The entry is pushed only when the thread runs. The caller answers
/// the other two its own way: `attach_inner` shuts the returned stream on
/// a refusal and emits the guard outside the lock on either failure; the
/// replay path refuses the command.
fn establish(
    session: &str,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    held: &mut std::sync::MutexGuard<'_, Relays>,
    establishment: Establishment,
    spawner: RelaySpawner,
) -> Established {
    let Establishment {
        mark,
        exclusive,
        stream,
        reader,
        kept,
        reopen,
        replayed,
        retiring,
        pending,
        target,
    } = establishment;
    let epoch = held.mint();
    // The guard moves into the pending slot before the worker can run:
    // its acknowledgement then completes it instead of leaking, and a
    // failed admission or spawn below takes it back out again.
    let pending_key = pending.map(|(minted, timer)| {
        let key = (session.to_owned(), epoch, minted);
        held.pending_replay.insert(key.clone(), timer);
        key
    });
    let admitted = crate::rejoin::admit(held, session, exclusive, mark, epoch);
    // A non-exclusive admission always succeeds, so only `attach_inner`
    // sees a refusal.
    if !admitted {
        let guard = pending_key
            .as_ref()
            .and_then(|key| held.pending_replay.remove(key));
        return Established::Refused(guard, stream);
    }
    let owned = RelayThread {
        epoch,
        reopen,
        replayed: Arc::clone(&replayed),
        kept: Arc::clone(&kept),
        order: Arc::clone(&held.order),
        gone: held.rejoin.closed_flag(),
    };
    // The thread may run before its entry is pushed: on session EOF it
    // only removes an entry it finds.
    let relayed = spawner(Box::new({
        let hub = Arc::clone(hub);
        let writer = Arc::clone(writer);
        let relays = Arc::clone(relays);
        let session = session.to_owned();
        move || relay(owned, &session, reader, &hub, &writer, &relays)
    }));
    let Ok(thread) = relayed else {
        let guard = pending_key
            .as_ref()
            .and_then(|key| held.pending_replay.remove(key));
        return Established::SpawnFailed(guard);
    };
    held.entries.push(Relay {
        session: session.to_owned(),
        epoch,
        writer: stream,
        kept,
        replayed,
        thread: Some(thread),
        retiring,
        target,
    });
    Established::Running
}

/// Sends the kept subscription again under a hub-minted id the relay
/// thread mutes (without `stream_reopened` for this redirect), then the
/// client's command when one is relayed, and
/// follows the session on a relay thread: shared by a new relay and the
/// rewind redirect, which sends only the subscription (its caller keeps
/// the level first). A write that fails reports the socket stale, leaving
/// the pending command unwritten: `route` resumes the exited session and
/// relays the same command there, in command order, while `attach`
/// answers a pending command `session_not_found`; without one nothing is
/// answered. Exclusive gives up when
/// the connection already relays the session or is opening it: the sweep's
/// rejoin, never a client command.
#[allow(
    clippy::too_many_arguments,
    reason = "the session, its stream, the hub, the client, the relays, the replay, the command and its exclusivity are one hand-off"
)]
pub(crate) fn attach(
    session: &str,
    stream: UnixStream,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    replay: Option<Map<String, Value>>,
    command: Option<(CommandId, Vec<u8>, Map<String, Value>)>,
    exclusive: bool,
) {
    let missing = command.as_ref().map(|(id, _, _)| id.clone());
    match attach_inner(
        session, stream, hub, writer, relays, replay, command, exclusive, None, false,
    ) {
        AttachOutcome::Done => {}
        // No resume here: a stale socket refuses the pending command, as
        // before. Only `route` relays it through the exited session instead.
        AttachOutcome::Stale => {
            if let Some(id) = &missing {
                crate::retire::refuse_not_found(writer, hub, relays, session, id);
            }
        }
        // The socket accepted part of the command before it went stale:
        // the session may have read it, so the hub answers it
        // `indeterminate`, as `route` does.
        AttachOutcome::Indeterminate => {
            if let Some(id) = &missing {
                crate::retire::refuse(
                    writer,
                    hub,
                    relays,
                    session,
                    id,
                    &ErrorCode::Indeterminate,
                    crate::retire::PARTIAL_WRITE_MAY_HAVE_RUN,
                );
            }
        }
    }
}

/// Rejoins only if the candidate's mark is still current. It takes the kept
/// subscription under the relays lock and holds that lock through replay and
/// admission, so a superseding subscription can neither be missed nor
/// overwritten by the old candidate.
pub(crate) fn attach_rejoin(
    session: &str,
    stream: UnixStream,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    candidate_epoch: u64,
) {
    attach_inner(
        session,
        stream,
        hub,
        writer,
        relays,
        None,
        None,
        true,
        Some(candidate_epoch),
        true,
    );
}

/// What `attach_inner` left behind: a published relay, a socket that
/// went stale before the pending command was written, for the caller to
/// resume through, or a socket that accepted part of the command, which
/// the caller answers without resuming. The pending command is written
/// exactly once: a stale socket never saw it.
enum AttachOutcome {
    /// The entry published; nothing more to do.
    Done,
    /// The clone, the replay write or the command write failed before
    /// accepting a byte: the connected socket is stale and the pending
    /// command was never written. The clone runs before the command
    /// write, and a failed replay write carries no client command, so a
    /// `Stale` return never follows a delivered client command.
    Stale,
    /// The command write failed after accepting bytes the session may
    /// have read: the caller answers the command `indeterminate`,
    /// without resuming or retrying.
    Indeterminate,
}

#[allow(
    clippy::too_many_arguments,
    reason = "the session, its stream, the hub, the client, the relays, the replay, the command and its admission are one hand-off"
)]
fn attach_inner(
    session: &str,
    stream: UnixStream,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    replay: Option<Map<String, Value>>,
    command: Option<(CommandId, Vec<u8>, Map<String, Value>)>,
    exclusive: bool,
    candidate_epoch: Option<u64>,
    reopen: bool,
) -> AttachOutcome {
    attach_inner_with_spawner(
        session,
        stream,
        hub,
        writer,
        relays,
        replay,
        command,
        exclusive,
        candidate_epoch,
        reopen,
        spawn_relay_thread,
    )
}

/// The establishment `attach_inner` and its tests share: production
/// callers pass the real spawner, while a test injects a deterministic
/// thread failure.
#[allow(
    clippy::too_many_arguments,
    reason = "the session, its stream, the hub, the client, the relays, the replay, the command, its admission and the spawner are one hand-off"
)]
fn attach_inner_with_spawner(
    session: &str,
    stream: UnixStream,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    replay: Option<Map<String, Value>>,
    command: Option<(CommandId, Vec<u8>, Map<String, Value>)>,
    exclusive: bool,
    candidate_epoch: Option<u64>,
    reopen: bool,
    spawner: RelaySpawner,
) -> AttachOutcome {
    let mark = crate::rejoin::Mark::now(&hub.home, session);
    let mut replay = replay;
    let mut replayed_id: Option<String> = None;
    let mut reopening = None;
    let admission = candidate_epoch.map(|_| lock(relays));
    if let Some(candidate_epoch) = candidate_epoch {
        let Some(current) = admission
            .as_ref()
            .and_then(|held| crate::rejoin::kept_for_candidate(held, session, candidate_epoch))
        else {
            return AttachOutcome::Done;
        };
        replay = Some(current);
    }
    // An actual replay starts its timer here, after the candidate
    // resolved: the guard drops at once on a failure below, and moves
    // into the pending slot once the worker can observe its
    // acknowledgement. At info there is no timer, and the early return
    // above keeps none.
    let mut replay_timer = replay.as_ref().and_then(|_| {
        log::diag::timed(
            &hub.diag,
            contract::diag::Op::HubSubscribeReplay,
            None,
            None,
        )
    });
    let replayed: Replayed = Arc::new(Mutex::new(Vec::new()));
    if let Some(line) = replay.as_mut() {
        let minted = crate::start::mint("c_");
        line.insert("id".to_owned(), Value::String(minted.clone()));
        let sent = line_bytes(line).is_some_and(|line| write_all(&stream, &line).is_ok());
        if !sent {
            drop(admission);
            drop(replay_timer);
            return AttachOutcome::Stale;
        }
        lock(&replayed).push(minted.clone());
        if reopen && subscribe_level(line) == Some(SubscribeLevel::Full) {
            reopening = Some(minted.clone());
        }
        replayed_id = Some(minted);
    };
    let kept: Kept = Arc::new(Mutex::new(
        command
            .as_ref()
            .map(|(id, _, stripped)| (id.0.clone(), stripped.clone(), CommandState::Written))
            .into_iter()
            .collect(),
    ));
    // Cloned before the pending-command write below. A `Stale` return
    // leaves the pending command undelivered: `route` resumes the
    // exited session and relays the same command there exactly once, and
    // the first socket never saw it (`docs/invocation.md`, "Lifecycle").
    // An `Indeterminate` return may have delivered part of it, so the
    // caller answers instead of resuming.
    let reader = match stream.try_clone() {
        Ok(reader) => reader,
        Err(_) => {
            drop(admission);
            return AttachOutcome::Stale;
        }
    };
    if let Some((id, bytes, _)) = &command {
        // `attach_rejoin` passes no command, so this never runs while the
        // rejoin guard holds the relays lock: taking the hook here cannot
        // deadlock.
        #[cfg(test)]
        let cap = command_cap(lock(relays).before_command_write.take(), bytes);
        #[cfg(not(test))]
        let cap = None;
        if let Err(partial) = write_client_command(&stream, bytes, cap) {
            drop(admission);
            // Nothing accepted goes stale for a resume and retry, while
            // accepted bytes may have reached the session: that command
            // is answered `indeterminate`, never resumed. A rerouted
            // command keeps its claim, and the refusal settles it either
            // way.
            report(
                &lock(relays).order.clone(),
                id,
                if partial.written > 0 {
                    CommandState::Partial
                } else {
                    CommandState::Queued
                },
            );
            if partial.written > 0 {
                return AttachOutcome::Indeterminate;
            }
            return AttachOutcome::Stale;
        }
        // The whole line landed: a later `closing` answer may still claim
        // the command's one re-route. A rerouted command keeps its claim
        // through the write.
        report(&lock(relays).order.clone(), id, CommandState::Written);
    }
    let mut held = match admission {
        Some(held) => held,
        None => lock(relays),
    };
    // The target's ancestry supplies its session-socket pid; the keeper
    // exemption compares that walk's grandparent pid with the peer pid.
    let target = match support::peer::peer_pid(&stream) {
        Ok(pid) => RelayTarget::Live { pid },
        Err(_) => RelayTarget::LiveUnreadable,
    };
    // A thread that never started leaves no entry: the next command for
    // the session reconnects. Its pending replay guard goes back with
    // it, emitted outside the lock.
    match establish(
        session,
        hub,
        writer,
        relays,
        &mut held,
        Establishment {
            mark,
            exclusive,
            stream,
            reader,
            kept,
            reopen: reopening,
            replayed,
            retiring: None,
            pending: replayed_id.zip(replay_timer.take()),
            target,
        },
        spawner,
    ) {
        Established::Running => {}
        Established::Refused(guard, stream) => {
            drop(held);
            // No production exclusive caller passes a command (`attach`
            // never runs exclusive, `attach_rejoin` never passes one),
            // but a refused admission leaves a written one with no
            // thread to answer it, so it is refused here instead.
            if let Some((id, _, _)) = &command {
                crate::retire::refuse_not_found(writer, hub, relays, session, id);
            }
            drop(guard);
            stream.shutdown(Shutdown::Both).unwrap_or(());
        }
        Established::SpawnFailed(guard) => {
            drop(held);
            // The command above already reached the session socket, and
            // no relay thread will ever read it: refuse it so the client
            // is answered exactly once.
            if let Some((id, _, _)) = &command {
                crate::retire::refuse_not_found(writer, hub, relays, session, id);
            }
            drop(guard);
        }
    }
    AttachOutcome::Done
}

/// What one relay thread owns besides its streams: its epoch, the ids of
/// the subscriptions it sent again, its entry's unacknowledged commands,
/// which outlive the entry, and the connection's acknowledgement queue:
/// acknowledgements wait on it so the client reads them in command order
/// without the thread taking the relays lock to find it.
struct RelayThread {
    epoch: u64,
    reopen: Option<String>,
    replayed: Replayed,
    kept: Kept,
    order: Arc<AckOrder>,
    /// The connection's closed flag (`Rejoin::closed_flag`), read at the
    /// thread's end without the relays lock.
    gone: Arc<AtomicBool>,
}

/// Tests only: runs a relay thread as `attach` would, without an entry:
/// the caller pushes the entry it reads. Each argument is one the relay
/// owns, as in `attach`. The production `attach` derives its own entry
/// state and cannot stage retiring states or `LiveUnreadable` targets;
/// exposing `RelayThread` or `relay` to the sibling test modules would add
/// new production seams, which the ticket forbids.
#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "tests build the relay thread's parts the way attach does"
)]
pub(crate) fn spawn_for_test(
    session: String,
    epoch: u64,
    reader: UnixStream,
    hub: Arc<Hub>,
    writer: Arc<Mutex<UnixStream>>,
    relays: Arc<Mutex<Relays>>,
    kept: Kept,
) -> thread::JoinHandle<()> {
    let (order, gone) = {
        let held = lock(&relays);
        (held.order.clone(), held.rejoin.closed_flag())
    };
    thread::Builder::new()
        .name("hub-relay-test".to_owned())
        .spawn(move || {
            relay(
                RelayThread {
                    epoch,
                    replayed: Replayed::default(),
                    reopen: None,
                    kept,
                    order,
                    gone,
                },
                &session,
                reader,
                &hub,
                &writer,
                &relays,
            );
        })
        .unwrap()
}

fn not_found(writer: &Arc<Mutex<UnixStream>>, hub: &Hub, id: &CommandId, session: &str) {
    let refused = crate::resume::not_found_raw(session);
    reject(writer, hub, Some(id), &refused.code, &refused.message);
}

/// Copies every session line back verbatim onto the client's shared
/// writer, except the acknowledgement of the subscription the hub sent
/// again, replaced at full by `stream_reopened` before the fold on a
/// resume or reconnect, and a `closing` answer from a
/// session whose log ends in `fiber_exited`: that retires this thread's
/// relay and routes the command again, passing its queue on after. An
/// accepted `subscribe` becomes the connection's kept subscription before
/// its acknowledgement is forwarded, so a client that has read it and
/// triggers a reconnect gets that level replayed. A running session that
/// closed the connection gets `stream_closed` and loses the kept level
/// first (`crate::closed`); any other close drops the map entry once the
/// queue is empty, and the next command for it reconnects.
fn relay(
    owned: RelayThread,
    session: &str,
    reader: UnixStream,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
) {
    let Ok(session_id) = SessionId::parse(session) else {
        return;
    };
    let RelayThread {
        epoch,
        replayed,
        kept,
        order,
        gone,
        mut reopen,
    } = owned;
    let mut read = BufReader::new(reader);
    let mut exiting = false;
    // Set once the session closes its socket: only then does the
    // connection follow a `rewound` to the next session. A client that
    // disconnects first fails its forward, and its dead connection
    // follows nothing.
    let mut ended = false;
    let mut accepted_full_last_seq = None;
    let mut last_forwarded_seq = None;
    loop {
        #[cfg(test)]
        if let Some(before_read) = lock(&order.before_read).take() {
            before_read();
        }
        match support::framing::read_line(&mut read, support::framing::MAX_LINE) {
            Ok(None) | Err(_) => {
                ended = true;
                break;
            }
            Ok(Some(mut buf)) => {
                // The forwarded line keeps its one trailing line feed.
                buf.push(b'\n');
                let (mut ack, seq) = ack::acknowledgement_and_seq(&buf);
                let replayed_ack = muted(ack.as_ref(), &replayed);
                #[cfg(test)]
                {
                    if let Some(after_filter) = lock(&hub.after_replay_filter).take() {
                        after_filter(&buf, replayed_ack);
                    }
                }
                if replayed_ack {
                    if let Some(ack) = ack.as_ref() {
                        accepted_full_last_seq = if ack.verdict == Verdict::Accepted {
                            ack.last_seq
                        } else {
                            None
                        };
                    }
                    if let Some(ack) = ack.as_ref()
                        && reopen.as_deref() == Some(ack.id.as_str())
                    {
                        reopen = None;
                        if ack.verdict == Verdict::Accepted {
                            let mut payload = Map::new();
                            payload.insert("session_id".into(), Value::String(session.to_owned()));
                            if let Some(last_seq) = ack.last_seq {
                                payload.insert("last_seq".into(), Value::from(last_seq));
                            }
                            crate::connection::send(
                                writer,
                                hub,
                                HubEventKind::StreamReopened,
                                payload,
                            );
                        }
                    }
                    // The filter hook above already ran: waiting on the
                    // relays lock here cannot hold it back, so the forced
                    // transfer interleaving stays possible. The guard
                    // drops after the lock releases, never under it. The
                    // completion is timing-only: at info no replay was
                    // registered, so neither the id allocation nor the
                    // lock is taken.
                    let guard = if hub.diag.debugging() {
                        ack.as_ref()
                            .and_then(|ack| lock(relays).take_replay(session, epoch, &ack.id))
                    } else {
                        None
                    };
                    drop(guard);
                    continue;
                }
                if ack
                    .as_ref()
                    .is_some_and(|ack| ack.verdict == Verdict::Closing)
                    && !forward_missing_logged_exit(
                        &session_id,
                        &kept,
                        accepted_full_last_seq,
                        &mut last_forwarded_seq,
                        hub,
                        writer,
                        relays,
                        &order,
                        epoch,
                    )
                {
                    break;
                }
                // An acknowledgement for a command the relay no longer
                // keeps was passed on to the resumed session, which
                // answers it there: it is not forwarded again. Read before
                // `settle` removes the acknowledgement it consumes.
                let answered = ack.as_ref().map(|ack| ack.id.clone());
                let known = answered.as_ref().is_some_and(|id| kept_has(&kept, id));
                match settle(ack.as_ref(), &kept, hub, session, exiting) {
                    Some(Settled::Reroute(id, line)) => {
                        exiting = true;
                        // A command re-routes once: the session it was
                        // handed to also ended without answering, so its
                        // own `closing` goes to the client as it is. A
                        // post-exit `closing` proves the session received
                        // the command, so an in-flight or unsent attempt
                        // counts as delivered: the claim confirms `Written`
                        // first, from `Read`, `Queued` or `Writing`. A
                        // second claim is refused and the `closing` falls
                        // through to the forward below. Only the move into
                        // `Rerouted` claims the re-route: a refused claim
                        // falls through to the forward below.
                        report(&order, &CommandId(id.clone()), CommandState::Written);
                        if order
                            .transition(&CommandId(id.clone()), CommandState::Rerouted)
                            .is_ok()
                        {
                            #[cfg(test)]
                            if let Some(claimed) = lock(&hub.after_reroute_claim).take() {
                                claimed();
                            }
                            if crate::retire::hand_over(&order, relays, session, epoch, &id, &line)
                            {
                                route(
                                    &CommandId(id),
                                    session,
                                    line,
                                    hub,
                                    writer,
                                    relays,
                                    Some(epoch),
                                    true,
                                    None,
                                );
                                crate::retire::pass_on(session, epoch, &kept, hub, writer, relays);
                            } else {
                                // The entry is gone: the client
                                // disconnected, so the claimed command is
                                // dropped with the connection instead of
                                // answered.
                                order.drop_ids(&[(session.to_owned(), id)]);
                            }
                            continue;
                        }
                    }
                    Some(Settled::Rewound(next)) => {
                        // The new session starts before the client reads
                        // the acknowledgement, so its next command finds
                        // it running. A start that fails is answered with
                        // the start's own code instead, through the same
                        // ordered forward below, and the old subscription
                        // is kept: the redirect at the socket's end
                        // retries the recorded child once when it sees
                        // EOF.
                        match crate::rewind::reach(hub, &session_id, &next) {
                            Ok(stream) => drop(stream),
                            Err(refused) => {
                                if let Some(id) = answered.clone() {
                                    let mut rejection = crate::connection::line(
                                        hub,
                                        HubEventKind::CommandRejected,
                                        crate::connection::rejection(
                                            Some(&CommandId(id.clone())),
                                            &refused.code,
                                            &refused.message,
                                        ),
                                    );
                                    rejection.push(b'\n');
                                    buf = rejection;
                                    ack = Some(Ack {
                                        id,
                                        verdict: Verdict::Rejected,
                                        rewound: None,
                                        last_seq: None,
                                    });
                                }
                            }
                        }
                    }
                    Some(Settled::Indeterminate(id)) => {
                        // The session answered a command the hub only
                        // partly wrote: end-of-file framing may have
                        // delivered the cut bytes as a final line, so the
                        // answer is suspect. The hub suppresses it and
                        // answers `indeterminate` itself, exactly once,
                        // and never routes the command again
                        // (`docs/invocation.md`, "Lifecycle"). The forward
                        // below writes the rejection in command order.
                        let mut rejection = crate::connection::line(
                            hub,
                            HubEventKind::CommandRejected,
                            crate::connection::rejection(
                                Some(&CommandId(id.clone())),
                                &ErrorCode::Indeterminate,
                                crate::retire::PARTIAL_WRITE_MAY_HAVE_RUN,
                            ),
                        );
                        rejection.push(b'\n');
                        buf = rejection;
                        ack = Some(Ack {
                            id,
                            verdict: Verdict::Rejected,
                            rewound: None,
                            last_seq: None,
                        });
                    }
                    Some(Settled::Subscribed(line)) => {
                        let full = subscribe_level(&line) == Some(SubscribeLevel::Full);
                        accepted_full_last_seq = if full {
                            ack.as_ref().and_then(|ack| ack.last_seq)
                        } else {
                            None
                        };
                        #[cfg(test)]
                        {
                            if let Some(before) = lock(&hub.before_accepted).take() {
                                before(&buf, relays);
                            }
                        }
                        let first = lock(relays).accepted(session, epoch, line);
                        // The session counts this client before it
                        // acknowledges, so the prompt finds it connected.
                        if let Some(first) = first {
                            first.release();
                        }
                    }
                    None => {
                        if answered.is_some() && !known {
                            continue;
                        }
                    }
                }
                if crate::retire::forward(&buf, ack.as_ref(), writer, relays, hub, &order, epoch)
                    .is_err()
                {
                    break;
                }
                if let Some(seq) = seq {
                    last_forwarded_seq = Some(seq);
                }
                // An exiting relay passes its queue on once the
                // acknowledgement ahead of it reached the client, so the
                // replacement never answers a command first. A dead relay
                // passes its queue on only at its end, after the end is
                // classified, so nothing answers before `stream_closed`.
                if crate::retire::is_exiting(relays, session, epoch) {
                    crate::retire::pass_on(session, epoch, &kept, hub, writer, relays);
                }
            }
        }
    }
    if ended
        && !forward_missing_logged_exit(
            &session_id,
            &kept,
            accepted_full_last_seq,
            &mut last_forwarded_seq,
            hub,
            writer,
            relays,
            &order,
            epoch,
        )
    {
        ended = false;
    }
    let mut failed_tail = false;
    if ended && !gone.load(Ordering::SeqCst) {
        match delegate_tail::replay_delegate_tail(
            session,
            accepted_full_last_seq,
            last_forwarded_seq,
            hub,
            writer,
        ) {
            delegate_tail::DelegateTail::Incomplete => {
                delegate_tail::close_failed_delegate_tail(session, hub, writer, relays);
                failed_tail = true;
            }
            delegate_tail::DelegateTail::WriteFailed => ended = false,
            delegate_tail::DelegateTail::NotNeeded | delegate_tail::DelegateTail::Replayed => {}
        }
    }
    crate::closed::on_end(
        session,
        ended && !exiting && !failed_tail,
        hub,
        writer,
        relays,
        &gone,
    );
    // A loop that broke on a failed `forward` did not see the session
    // close: the client is gone.
    let client_gone = gone.load(Ordering::SeqCst) || !ended;
    crate::retire::drain(
        session,
        epoch,
        &kept,
        &order,
        hub,
        writer,
        relays,
        exiting,
        client_gone,
    );
    // This worker's outstanding replays complete here, before any
    // follow-on rewind work: a disconnect or EOF before acknowledgement
    // ends the timer instead of waiting for a healthy close. Each guard
    // drops after the lock releases, never under it. Both drains are
    // timing-only: at info nothing was registered, so no lock is taken.
    let unfinished = if hub.diag.debugging() {
        lock(relays).take_session_replays(session, epoch)
    } else {
        Vec::new()
    };
    drop(unfinished);
    if ended {
        crate::rewind::follow(hub, writer, relays, session);
        // Failure-stamped transfers queued above emit here, outside the
        // lock, without waiting for the target reader to exit.
        let failed = if hub.diag.debugging() {
            lock(relays).take_completed_replays()
        } else {
            Vec::new()
        };
        drop(failed);
    }
}

/// The entry a finished relay thread drops: its own session and epoch, so
/// a stale thread never drops a reconnect's entry.
pub(crate) fn relay_slot(entries: &[Relay], session: &str, epoch: u64) -> Option<usize> {
    entries
        .iter()
        .position(|entry| entry.session == session && entry.epoch == epoch)
}

fn subscribe_level(line: &Map<String, Value>) -> Option<SubscribeLevel> {
    let args =
        serde_json::from_value::<contract::commands::SubscribeArgs>(line.get("args")?.clone())
            .ok()?;
    Some(args.level)
}

/// For a pending `full` subscribe, sends its final logged exit event when
/// neither the fold nor this live relay has already sent that sequence.
/// The kept lock ends before the log lookup; the client write takes no hub
/// state lock.
#[allow(
    clippy::too_many_arguments,
    reason = "the exit event needs the relay's independent queue, sequence, stream and writer state"
)]
fn forward_missing_logged_exit(
    session_id: &SessionId,
    kept: &Kept,
    accepted_full_last_seq: Option<u64>,
    last_forwarded_seq: &mut Option<u64>,
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<Relays>>,
    order: &Arc<AckOrder>,
    epoch: u64,
) -> bool {
    let full_subscribe_pending = lock(kept).iter().any(|(_, command, _)| {
        command.get("command").and_then(Value::as_str) == Some("subscribe")
            && subscribe_level(command) == Some(SubscribeLevel::Full)
    });
    if !full_subscribe_pending {
        return true;
    }
    let Some((seq, mut line)) = crate::resume::last_fiber_exited_line(&hub.home, session_id) else {
        return true;
    };
    if last_forwarded_seq.is_some_and(|forwarded| seq <= forwarded)
        || accepted_full_last_seq.is_some_and(|folded| seq <= folded)
    {
        return true;
    }
    line.push(b'\n');
    if crate::retire::forward(&line, None, writer, relays, hub, order, epoch).is_err() {
        return false;
    }
    *last_forwarded_seq = Some(seq);
    true
}

/// `line` as one JSON line.
fn line_bytes(line: &Map<String, Value>) -> Option<Vec<u8>> {
    let mut bytes = serde_json::to_vec(line).ok()?;
    bytes.push(b'\n');
    Some(bytes)
}

/// What a failed write accepted before it failed: bytes the session may
/// have read.
struct PartialWrite {
    /// Bytes accepted before the failure. Positive when the session may
    /// have read the command, even when the whole buffer went out and
    /// only the flush failed.
    written: usize,
}

/// Counts the bytes the wrapped writer accepts, so a failed write
/// reports how much of the command the session may have read.
struct CountingWriter<'a, W: std::io::Write + ?Sized> {
    inner: &'a mut W,
    written: usize,
}

impl<W: std::io::Write + ?Sized> std::io::Write for CountingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let accepted = std::io::Write::write(&mut self.inner, buf)?;
        self.written += accepted;
        Ok(accepted)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.inner)
    }
}

/// Writes `bytes` through `writer`, counting accepted bytes: success
/// when the line and its flush both land, else how much went out first.
/// A pause for the writer's `Interrupted` stays inside the write, as
/// before.
fn write_through(
    writer: &mut (impl std::io::Write + ?Sized),
    bytes: &[u8],
) -> Result<(), PartialWrite> {
    // Pre-framed buffers carry their line feed; the writer takes the line.
    let line = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let mut counting = CountingWriter {
        inner: writer,
        written: 0,
    };
    match support::framing::write_line(&mut counting, line) {
        Ok(()) => Ok(()),
        Err(_) => Err(PartialWrite {
            written: counting.written,
        }),
    }
}

/// Writes one framed line: the line without its feed, then the feed and a
/// flush, in one buffer as before.
fn write_all(stream: &UnixStream, bytes: &[u8]) -> Result<(), PartialWrite> {
    let mut out: &UnixStream = stream;
    write_through(&mut out, bytes)
}

/// Tests only: a writer that accepts at most `remaining` bytes, then
/// fails: the cut-write tests cap the command write below the byte
/// counter, so the counter observes the partial write.
#[cfg(test)]
struct CappedCommand<'a> {
    inner: &'a UnixStream,
    remaining: usize,
}

#[cfg(test)]
impl std::io::Write for CappedCommand<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "the test cut the command write",
            ));
        }
        let take = buf.len().min(self.remaining);
        let accepted = std::io::Write::write(&mut self.inner, &buf[..take])?;
        self.remaining -= accepted;
        Ok(accepted)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.inner)
    }
}

/// Tests only: runs the one-shot command-write fault the test armed and
/// returns the byte cap it names: `None` writes the whole command, as
/// before.
#[cfg(test)]
fn command_cap(hook: Option<relays::BeforeCommandWrite>, bytes: &[u8]) -> Option<usize> {
    let mut cap = None;
    if let Some(hook) = hook {
        hook(&mut cap, bytes);
    }
    cap
}

/// Writes one client command: the whole line, unless a test capped the
/// write below the byte counter. Outside tests the cap is always `None`.
fn write_client_command(
    stream: &UnixStream,
    bytes: &[u8],
    cap: Option<usize>,
) -> Result<(), PartialWrite> {
    #[cfg(test)]
    if let Some(limit) = cap {
        let mut capped = CappedCommand {
            inner: stream,
            remaining: limit,
        };
        return write_through(&mut capped, bytes);
    }
    let _ = cap;
    write_all(stream, bytes)
}

#[cfg(test)]
#[path = "relay_tests.rs"]
mod tests;
