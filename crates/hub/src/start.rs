//! `start`: minting the session id, running the session command, waiting
//! for `run/<id>` to accept, and holding `content` as the first prompt.
//!
//! The hub mints the id with the session-id format and starts the internal
//! session command, never `--prompt`. It waits for `run/<id>` to accept a
//! connection before answering. With `content`, it subscribes `summary` on
//! a connection of its own before answering, and sends the prompt on that
//! connection after answering (`crate::first`).

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use contract::diag::Op;
use contract::{CommandId, ErrorCode, SessionId};
use log::diag::Severity;
use serde_json::Value;

use crate::connection::{Hub, Refused};

/// How long a session started by `start` has to bind `run/<id>` or exit.
pub(crate) const START_DEADLINE: Duration = Duration::from_secs(30);

/// [`START_DEADLINE`], or a debug build's `FIBER_BIND_BOUND_MS` when it
/// parses, so a binary-level test need not sit out the whole deadline.
#[cfg(debug_assertions)]
fn start_deadline() -> Duration {
    std::env::var("FIBER_BIND_BOUND_MS")
        .ok()
        .and_then(|text| text.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(START_DEADLINE)
}

/// [`START_DEADLINE`]: release builds read no override.
// Exempt: tests build with debug assertions, so this is never compiled
// where mutants run (`docs/testing/mutants.md`, "Proving a test bites").
#[cfg(not(debug_assertions))]
#[cfg_attr(false, mutants::skip)]
fn start_deadline() -> Duration {
    START_DEADLINE
}

/// How often `start` retries the session's socket on the injected clock:
/// the step the bind-wait tests park on.
pub(crate) const START_POLL: Duration = Duration::from_millis(10);

/// How long the `content` handshake waits for the session's acknowledgement.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// What `start` answers with.
pub(crate) enum Outcome {
    /// The session bound its socket, and accepted the hub's `summary`
    /// subscription when `content` was sent.
    Accepted {
        /// The minted session id.
        session_id: SessionId,
        /// The first prompt, still to send: `Some` exactly when `content`
        /// was sent.
        first: Option<Box<Held>>,
    },
    /// The `start` is rejected: why.
    Rejected(Refused),
}

/// The hub's own `summary` connection to a started session, subscribed,
/// with the first prompt it will send and the `start` that asked for it.
pub(crate) struct Held {
    stream: UnixStream,
    id: SessionId,
    command: CommandId,
    content: Value,
    started: Box<dyn crate::Started>,
}

/// Runs `start` (`command`) for `workspace`, with `model` and `content`
/// when the client named them, each of `overrides` passed to the session
/// as `-c`, and each `env` pair carried to the session in order, in a new
/// worktree of the workspace with `worktree` (`docs/invocation.md`, "Isolation").
/// `workspace` is absolute and an existing directory; anything else is
/// `invalid_arguments`. With `continues` naming a session, the session
/// runs in that session's recorded worktree instead: `continues` naming
/// the new session itself, `continues` with `worktree` true, a session
/// the hub does not know, a session with no recorded worktree, or a
/// worktree that is not the workspace is `invalid_arguments`, while a
/// missing or unreadable log is `session_not_found` and an unreadable
/// first line is `log_corrupt`. A `continues` start is a new session:
/// its `supervised` comes only from the new request, never from the old
/// session. With `content`, the prompt is held, not sent: the caller answers
/// first, then sends it with [`prompt`].
#[allow(
    clippy::too_many_arguments,
    reason = "the start call takes each launch option once"
)]
#[allow(
    clippy::expect_used,
    reason = "mint appends exactly 16 lowercase hexadecimal digits to the prefix"
)]
pub(crate) fn run_with_pre_session_exit(
    hub: &Hub,
    command: &CommandId,
    workspace: &str,
    model: Option<&str>,
    overrides: &[&str],
    env: &[&str],
    worktree: bool,
    content: Option<&Value>,
    continues: Option<&SessionId>,
    supervised: bool,
    pre_session_exit: Option<Box<dyn FnOnce(String) + Send>>,
) -> Outcome {
    // Admission first: the increment precedes the flag load, so a
    // sessions stop stored before this refuses it, and one stored
    // after waits for this bind in its zero-wait. The guard drops only
    // after `await_bind` returns, and on any arm but `Connected` after
    // `started.kill()`.
    let _admitted = match hub.admit() {
        Ok(admitted) => admitted,
        Err(refused) => return Outcome::Rejected(refused),
    };
    // Stamped at bind, emitted at return: a failure measures through
    // the failure, and an invalid request is an entered start.
    let mut timer = log::diag::timed(&hub.diag, Op::HubSessionStart, None, None);
    let workspace_path = Path::new(workspace);
    if !workspace_path.is_absolute() {
        return invalid("The workspace is not an absolute path.");
    }
    if !workspace_path.is_dir() {
        return invalid("The workspace is not an existing directory.");
    }
    let id = SessionId::parse(&mint("s_")).expect("mint creates a valid session id");
    if let Some(old) = continues {
        if worktree {
            return invalid(
                "A start that continues a session keeps that session's worktree: it takes no new one.",
            );
        }
        if let Err(outcome) = check_continues(hub, &id, workspace, old) {
            return outcome;
        }
    }
    let started = match hub.starter.start(
        &id,
        workspace_path,
        model,
        overrides,
        env,
        worktree,
        continues,
        supervised,
    ) {
        Ok(started) => started,
        Err(error) => {
            return io_failed(hub, &id, Cause::Spawn, &format!("{error}."), None);
        }
    };
    let socket = hub.home.join("run").join(id.as_str());
    let stream = match await_bind(hub, &socket, started.as_ref(), &|| {
        log::find_session(&hub.home, &id).is_some_and(|(_, dir)| crate::resume::keeper_holds(&dir))
    }) {
        Bind::Connected(stream) => {
            // The session's socket accepts here: the content handshake
            // after this is its own wait, not this start's.
            if let Some(timer) = timer.as_mut() {
                timer.stop();
            }
            stream
        }
        Bind::Exited => {
            if let Some((_, mut line)) = crate::resume::last_fiber_exited_line(&hub.home, &id)
                && let Some(callback) = pre_session_exit
            {
                line.push(b'\n');
                if let Ok(line) = String::from_utf8(line) {
                    callback(line);
                }
            }
            return exited_or_io(hub, &id, started.as_ref());
        }
        Bind::Stopping => {
            started.kill();
            return Outcome::Rejected(crate::connection::stopping());
        }
        Bind::TimedOut {
            child_alive,
            elapsed_ms,
        } => {
            // The guard releases after the kill below, as on every
            // other unsuccessful arm: a child that outlives the wait
            // must never bind after the stop's scans.
            started.kill();
            return io_failed(
                hub,
                &id,
                Cause::TimedOut,
                "it did not bind its socket.",
                Some((child_alive, elapsed_ms)),
            );
        }
        Bind::Failed(detail) => {
            started.kill();
            return io_failed(hub, &id, Cause::BindFailed, &detail, None);
        }
    };
    if let Some(callback) = pre_session_exit {
        started.watch_pre_session_exit(callback);
    }
    let first = match content {
        Some(content) => {
            if let Err(outcome) = subscribe_summary(&stream, &id, started.as_ref(), hub) {
                return outcome;
            }
            Some(Box::new(Held {
                stream,
                id: id.clone(),
                command: command.clone(),
                content: content.clone(),
                started,
            }))
        }
        None => None,
    };
    hub.diag.line(
        Severity::Info,
        Some(&id),
        "session_started",
        "Session started for local.",
    );
    Outcome::Accepted {
        session_id: id,
        first,
    }
}

/// Starts a hub fork in the selected workspace and waits for its socket.
/// The source point is supplied by the connection router after it reads
/// the source log's last complete durable line.
pub(crate) fn run_fork(hub: &Hub, workspace: &str, from: &SessionId, seq: u64) -> Outcome {
    let _admitted = match hub.admit() {
        Ok(admitted) => admitted,
        Err(refused) => return Outcome::Rejected(refused),
    };
    let workspace_path = Path::new(workspace);
    if !workspace_path.is_absolute() {
        return invalid("The workspace is not an absolute path.");
    }
    if !workspace_path.is_dir() {
        return invalid("The workspace is not an existing directory.");
    }
    let id = SessionId(mint("s_"));
    let started = match hub.starter.fork(&id, workspace_path, from, seq) {
        Ok(started) => started,
        Err(error) => return io_failed(hub, &id, Cause::Spawn, &format!("{error}."), None),
    };
    let socket = hub.home.join("run").join(&id.0);
    match await_bind(hub, &socket, started.as_ref(), &|| {
        log::find_session(&hub.home, &id).is_some_and(|(_, dir)| crate::resume::keeper_holds(&dir))
    }) {
        Bind::Connected(_stream) => {
            hub.diag.line(
                Severity::Info,
                Some(&id),
                "session_started",
                "Hub fork started.",
            );
            Outcome::Accepted {
                session_id: id,
                first: None,
            }
        }
        Bind::Exited => exited_or_io(hub, &id, started.as_ref()),
        Bind::Stopping => {
            started.kill();
            Outcome::Rejected(crate::connection::stopping())
        }
        Bind::TimedOut {
            child_alive,
            elapsed_ms,
        } => {
            started.kill();
            io_failed(
                hub,
                &id,
                Cause::TimedOut,
                "it did not bind its socket.",
                Some((child_alive, elapsed_ms)),
            )
        }
        Bind::Failed(detail) => {
            started.kill();
            io_failed(hub, &id, Cause::BindFailed, &detail, None)
        }
    }
}

/// How waiting for a started session process to bind its socket ended.
pub(crate) enum Bind {
    /// `run/<id>` accepted a connection.
    Connected(UnixStream),
    /// The process exited before its socket accepted.
    Exited,
    TimedOut {
        /// Whether the child was alive at the timeout observation.
        child_alive: bool,
        /// Elapsed injected-clock milliseconds at the timeout observation.
        elapsed_ms: u128,
    },
    /// A sessions stop landed while the socket was missing or refusing:
    /// the starter is killed, the bind refused. Only from the retry
    /// branch, never when the socket accepts.
    Stopping,
    /// Connecting failed in a way waiting cannot mend: the error, as a
    /// sentence.
    Failed(String),
}

/// Waits for the process `started` to bind `socket`, retrying every
/// [`START_POLL`] on the injected clock until [`START_DEADLINE`]: shared by
/// `start` and the resume a relayed command makes.
pub(crate) fn await_bind(
    hub: &Hub,
    socket: &Path,
    started: &dyn crate::Started,
    kept: &dyn Fn() -> bool,
) -> Bind {
    let began = hub.clock.now();
    let deadline = began + start_deadline();
    let _waiting = support::clock::waiting("hub.bind", deadline);
    loop {
        if started.exited().is_some() {
            return Bind::Exited;
        }
        match crate::resume::guarded_connect(socket, kept) {
            Ok(stream) => return Bind::Connected(stream),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                if hub.sessions_stopping.load(Ordering::SeqCst) {
                    return Bind::Stopping;
                }
                if hub.clock.now() >= deadline {
                    let child_alive = started.exited().is_none();
                    let elapsed_ms = hub.clock.now().saturating_duration_since(began).as_millis();
                    return Bind::TimedOut {
                        child_alive,
                        elapsed_ms,
                    };
                }
                hub.clock.sleep(START_POLL);
            }
            Err(error) => return Bind::Failed(format!("{error}.")),
        }
    }
}

/// Subscribes `summary` on the hub's own connection: a session answers no
/// other command before `subscribe`, and `summary` never counts in
/// `clients`. A rejection is the `start` rejection, carrying the session's
/// code and message.
fn subscribe_summary(
    stream: &UnixStream,
    id: &SessionId,
    started: &dyn crate::Started,
    hub: &Hub,
) -> Result<(), Outcome> {
    if stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).is_err() {
        return Err(io_failed(
            hub,
            id,
            Cause::Ack,
            "its acknowledgement could not be read.",
            None,
        ));
    }
    let subscribe_id = mint("c_");
    let subscribe = serde_json::json!({
        "id": subscribe_id,
        "command": "subscribe",
        "args": { "level": "summary" },
    });
    if write_line(stream, &subscribe).is_err() {
        return Err(exited_or_io(hub, id, started));
    }
    match acknowledge(stream, &subscribe_id) {
        Ack::Accepted => Ok(()),
        Ack::Rejected(refused) => {
            // The log keeps the code and a fixed sentence: the session's
            // message may hold model text. The rejection keeps what the
            // session said.
            hub.diag.line(
                Severity::Warn,
                Some(id),
                &code_name(&refused.code),
                &format!("Session {} rejected the hub's subscription.", id.as_str()),
            );
            Err(Outcome::Rejected(refused))
        }
        Ack::Lost => Err(exited_or_io(hub, id, started)),
    }
}

/// Sends the held prompt and reads the session's acknowledgement for it.
/// `start` is already answered, so a rejection, an exit or a failed read
/// is written to the hub log with the session id, the `start` command id
/// and the code, never the session's message, and is returned for tests.
pub(crate) fn prompt(held: Held, hub: &Hub) -> Result<(), Outcome> {
    let Held {
        stream,
        id,
        command,
        content,
        started,
    } = held;
    let prompt_id = mint("c_");
    let line = serde_json::json!({
        "id": prompt_id,
        "command": "prompt",
        "args": { "content": content },
    });
    let ack = if write_line(&stream, &line).is_err() {
        Ack::Lost
    } else {
        acknowledge(&stream, &prompt_id)
    };
    let (code, message, sentence) = match ack {
        Ack::Accepted => return Ok(()),
        Ack::Rejected(refused) => (refused.code, refused.message, "rejected"),
        Ack::Lost => match started.exited() {
            Some(failure) => (failure.code, failure.message, "exited before it took"),
            None => (
                ErrorCode::IoFailed,
                format!("Session {} did not take its first prompt.", id.as_str()),
                "did not take",
            ),
        },
    };
    hub.diag.line(
        Severity::Warn,
        Some(&id),
        &code_name(&code),
        &format!(
            "Session {} {sentence} the first prompt of command {}.",
            id.as_str(),
            command.0
        ),
    );
    Err(Outcome::Rejected(Refused { code, message }))
}

/// How the session answered one of the hub's own commands.
enum Ack {
    Accepted,
    Rejected(Refused),
    /// The connection ended, or could not be read, first.
    Lost,
}

/// Reads lines until the session's acknowledgement for `command_id`,
/// skipping every other line.
fn acknowledge(stream: &UnixStream, command_id: &str) -> Ack {
    let Ok(clone) = stream.try_clone() else {
        return Ack::Lost;
    };
    let mut read = BufReader::new(clone);
    loop {
        let buf = match support::framing::read_line(&mut read, support::framing::MAX_LINE) {
            Ok(None) | Err(_) => return Ack::Lost,
            Ok(Some(buf)) => buf,
        };
        let ack: Value = match serde_json::from_slice(&buf) {
            Ok(ack) => ack,
            Err(_) => continue,
        };
        let named = ack
            .get("payload")
            .and_then(|payload| payload.get("command_id"))
            .and_then(Value::as_str)
            == Some(command_id);
        if !named {
            continue;
        }
        match ack
            .get("kind")
            .and_then(Value::as_str)
            .map(contract::events::EventKind::from_name)
        {
            Some(contract::events::EventKind::CommandAccepted) => return Ack::Accepted,
            Some(contract::events::EventKind::CommandRejected) => {
                let payload = ack.get("payload");
                let code = payload
                    .and_then(|payload| payload.get("code"))
                    .and_then(Value::as_str)
                    .unwrap_or("io_failed");
                let code: ErrorCode = serde_json::from_value(Value::String(code.into()))
                    .unwrap_or(ErrorCode::IoFailed);
                let message = payload
                    .and_then(|payload| payload.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("The session rejected the command.")
                    .to_owned();
                return Ack::Rejected(Refused { code, message });
            }
            _ => continue,
        }
    }
}

/// The session exited first with a failure, or `io_failed` naming it when
/// there is none. The log keeps the code and a fixed sentence: a failure's
/// message may hold prompt or model text. The rejection keeps what the
/// session said.
fn exited_or_io(hub: &Hub, id: &SessionId, started: &dyn crate::Started) -> Outcome {
    match started.exited() {
        Some(failure) => {
            hub.diag.line(
                Severity::Warn,
                Some(id),
                &code_name(&failure.code),
                &child_cause_log_line("exited before it answered", id.as_str(), &failure.code),
            );
            Outcome::Rejected(Refused {
                code: failure.code,
                message: failure.message,
            })
        }
        None => io_failed(
            hub,
            id,
            Cause::Ack,
            "its acknowledgement could not be read.",
            None,
        ),
    }
}

pub(crate) fn child_cause_log_line(action: &str, id: &str, code: &ErrorCode) -> String {
    format!("Session {id} {action}: cause=child_{}.", code_name(code))
}

#[derive(Clone, Copy)]
pub(crate) enum Cause {
    Spawn,
    Lookup,
    TimedOut,
    BindFailed,
    Ack,
    FirstPromptHandoff,
}

impl Cause {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Spawn => "spawn",
            Self::Lookup => "lookup",
            Self::TimedOut => "timed_out",
            Self::BindFailed => "bind_failed",
            Self::Ack => "ack",
            Self::FirstPromptHandoff => "first_prompt_handoff",
        }
    }
}

pub(crate) fn failure_log_line(
    action: &str,
    id: &SessionId,
    cause: Cause,
    timeout: Option<(bool, u128)>,
) -> String {
    let timeout = timeout.map_or_else(String::new, |(child_alive, elapsed_ms)| {
        format!(" child_alive={child_alive} elapsed_ms={elapsed_ms}")
    });
    format!(
        "Session {} could not {action}: cause={}{timeout}.",
        id.as_str(),
        cause.as_str()
    )
}

pub(crate) fn io_failed(
    hub: &Hub,
    id: &SessionId,
    cause: Cause,
    detail: &str,
    timeout: Option<(bool, u128)>,
) -> Outcome {
    hub.diag.line(
        Severity::Warn,
        Some(id),
        "io_failed",
        &failure_log_line("start", id, cause, timeout),
    );
    Outcome::Rejected(Refused {
        code: ErrorCode::IoFailed,
        message: format!("Session {} could not start: {detail}", id.as_str()),
    })
}

/// Checks the `continues` session `old` names for the new session `new`:
/// naming itself is `invalid_arguments`, before any log is read. Its
/// log's recorded worktree must identify `workspace`, so the new session
/// runs where the old one does (`docs/invocation.md`, "Isolation").
/// `Ok` carries nothing; `Err` carries the refusal. A session the hub
/// does not know, or whose first line is still being written, is
/// `session_not_found`, as for a missing log; an unreadable first line
/// is `log_corrupt`; anything else that is not the workspace is
/// `invalid_arguments`.
fn check_continues(
    hub: &Hub,
    new: &SessionId,
    workspace: &str,
    old: &SessionId,
) -> Result<(), Outcome> {
    if old == new {
        return Err(invalid(&format!(
            "Session `{}` cannot continue itself.",
            new.as_str()
        )));
    }
    let Some((_, dir)) = crate::recent::lookup_logged(&hub.home, old) else {
        return Err(Outcome::Rejected(crate::resume::not_found(old)));
    };
    let recorded = match log::started_first(&dir) {
        Ok(recorded) => recorded,
        Err(log::FirstLineError::Incomplete) => {
            return Err(Outcome::Rejected(crate::resume::not_found(old)));
        }
        Err(log::FirstLineError::Corrupt) => {
            hub.diag.line(
                Severity::Warn,
                Some(old),
                "log_corrupt",
                &format!("Session {} has an unreadable log.", old.as_str()),
            );
            return Err(Outcome::Rejected(Refused {
                code: ErrorCode::LogCorrupt,
                message: format!(
                    "The log of session `{}` does not start with its workspace.",
                    old.as_str()
                ),
            }));
        }
    };
    match recorded.worktree_record() {
        Ok(None) => {
            return Err(invalid(&format!(
                "Session `{}` runs in no worktree to continue.",
                old.as_str()
            )));
        }
        Err(_) => {
            hub.diag.line(
                Severity::Warn,
                Some(old),
                "log_corrupt",
                &format!("Session {} has an unreadable log.", old.as_str()),
            );
            return Err(Outcome::Rejected(Refused {
                code: ErrorCode::LogCorrupt,
                message: format!(
                    "The log of session `{}` does not start with its workspace.",
                    old.as_str()
                ),
            }));
        }
        Ok(Some(record)) => {
            if record.path != workspace {
                return Err(invalid(&format!(
                    "Session `{}` runs in a worktree that is not the workspace.",
                    old.as_str()
                )));
            }
        }
    }
    Ok(())
}

fn invalid(message: &str) -> Outcome {
    Outcome::Rejected(Refused {
        code: ErrorCode::InvalidArguments,
        message: message.to_owned(),
    })
}

fn write_line(stream: &UnixStream, line: &Value) -> std::io::Result<()> {
    // The hub's own line carries no line feed; the writer adds it.
    let bytes = serde_json::to_vec(line)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let mut out: &UnixStream = stream;
    support::framing::write_line(&mut out, &bytes)
}

pub(crate) use support::mint;

pub(crate) fn code_name(code: &ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "io_failed".to_owned())
}

#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;
