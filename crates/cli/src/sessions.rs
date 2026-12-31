//! `fiber sessions export` and `fiber sessions delete` (`docs/invocation.md`,
//! "Deleting and pruning"): export copies a session's log lines and its
//! `artifacts/` into a new directory; delete asks the hub to remove a
//! session, after asking the person.

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use contract::commands::hub::{Archive, Delete, HubCommand, HubCommandLine};
use contract::shapes::Failure;
use contract::{CommandId, ErrorCode, HubEventKind, HubLine, SessionId};
use serde_json::{Map, Value};

use serde::Deserialize;

use crate::CliError;
use crate::approve::{confirmed, say};
use crate::{project_of, resolve_listed, with_dirs, with_dirs_code, write_line};

/// What the delete prompt asks.
const DELETE_PROMPT: &str = "delete? [y/N]";

/// The usage failure when there is nobody to ask.
pub(crate) const DELETE_NOBODY: &str =
    "`fiber sessions delete` has no terminal to ask on. Pass `--yes` to delete without asking.";

/// The `id` of the command `archive` sends.
const ARCHIVE_ID: &str = "c_archive";

/// The `id` of the one command `delete` sends.
const DELETE_ID: &str = "c_delete";

/// `fiber sessions archive [--hub <name>] <id>`: with a hub the id
/// resolves on that hub and archives through it; without one it resolves
/// in the current directory. Archives nothing running or held: the hub
/// answers those refusals with their codes. Prints the id once the hub
/// accepts, and never touches stdin.
pub fn archive(
    selector: &str,
    hub: Option<&str>,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> i32 {
    with_dirs(|home, workspace| {
        archive_to(selector, hub, &mut io::stdout(), home, workspace, connect)
    })
}

/// Resolves `selector` and sends one `archive`, printing the id once the
/// hub accepts. With `hub` the id resolves on that hub, as `resume --hub`
/// does, never reading this machine's directory or logs; without one it
/// resolves in the current directory's project. Hub refusals keep their
/// codes. Nothing is asked and no stdin is touched.
fn archive_to(
    selector: &str,
    hub: Option<&str>,
    out: &mut dyn Write,
    home: &Path,
    workspace: &Path,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> Result<(), CliError> {
    let id = match hub {
        Some(name) => resolve_listed(selector, name, connect)?,
        None => {
            let (sessions, _) = project_of(home, workspace)?;
            resolve_here(home, workspace, &sessions, selector)?
        }
    };
    let (stream, _) = connect().map_err(CliError::Hub)?;
    archive_value(&mut BufReader::new(stream), ARCHIVE_ID, &id)
        .map_err(|e| how_to_stop(e, &id, hub))?;
    print_ids(out, &[id])
}

/// Sends `archive` for `id` and reads until its answer, skipping every
/// other line. An end before the answer is `io_failed`; a rejection is a
/// failure with its code and message.
fn archive_value(
    read: &mut BufReader<UnixStream>,
    command_id: &str,
    id: &SessionId,
) -> Result<(), CliError> {
    request_value(
        read,
        command_id,
        HubCommand::Archive(Archive {
            session: id.clone(),
        }),
    )
    .map(drop)
}

/// `fiber sessions export <id> [<path>]` in the current directory: resolves
/// the session, copies it, and prints the export directory's path.
pub fn export(selector: &str, path: Option<&Path>) -> i32 {
    // The inner run's directory value is discarded once its output
    // succeeds; only the exit code leaves the wrapper.
    with_dirs(|home, workspace| run(home, workspace, selector, path, &mut io::stdout()).map(|_| ()))
}

/// Resolves `selector` in the current directory's project and exports the
/// session into `path`, defaulting to the full session id under the current
/// directory. A relative `path` is taken from the current directory. Gives
/// the export directory's absolute path.
fn run(
    home: &Path,
    workspace: &Path,
    selector: &str,
    path: Option<&Path>,
    out: &mut dyn Write,
) -> Result<PathBuf, CliError> {
    let (sessions, _) = project_of(home, workspace)?;
    let id = resolve_removable_here(home, workspace, &sessions, selector)?;
    let target = match path {
        Some(path) => workspace.join(path),
        None => workspace.join(id.as_str()),
    };
    log::export(&sessions.join(id.as_str()), &target)?;
    write_line(out, &target.display().to_string())?;
    Ok(target)
}

/// `fiber sessions delete [--hub <name>] [--cascade] [--yes] <id>`: with
/// a hub the id resolves on that hub and deletes through it; without one
/// it resolves in the current directory. Asks unless `yes`, and sends the
/// `delete` to the hub `connect` reaches, starting one when none runs.
pub fn delete(
    selector: &str,
    cascade: bool,
    yes: bool,
    hub: Option<&str>,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> i32 {
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    with_dirs_code(|home, workspace| {
        let ask = Ask {
            yes,
            terminal,
            input: &mut stdin.lock(),
            err: &mut io::stderr(),
        };
        match hub {
            Some(name) => delete_listed(name, selector, cascade, ask, &mut io::stdout(), connect),
            None => delete_run(
                home,
                workspace,
                selector,
                cascade,
                ask,
                &mut io::stdout(),
                connect,
            ),
        }
    })
}

/// As [`resolve_here`], for export and delete, which also select a delegate
/// whose parent is gone.
fn resolve_removable_here(
    home: &Path,
    workspace: &Path,
    sessions: &Path,
    selector: &str,
) -> Result<SessionId, CliError> {
    let project = worktree::project(workspace);
    let in_project = |started: &str| worktree::project(Path::new(started)) == project;
    log::resolve_removable(home, sessions, selector, &in_project).map_err(|e| {
        log::explain_missing_removable(home, &project, selector, &in_project, e).into()
    })
}

/// Resolves `selector` in the project at `workspace`, whose sessions are in
/// `sessions`.
fn resolve_here(
    home: &Path,
    workspace: &Path,
    sessions: &Path,
    selector: &str,
) -> Result<SessionId, CliError> {
    let project = worktree::project(workspace);
    let in_project = |started: &str| worktree::project(Path::new(started)) == project;
    log::resolve(sessions, selector, &in_project)
        .map_err(|e| log::explain_missing(home, &project, selector, &in_project, e).into())
}

/// Adds to a `session_held` refusal how to stop the session: the one the
/// message names, which a cascade can make a dependent, else `target`.
fn how_to_stop(error: CliError, target: &SessionId, hub: Option<&str>) -> CliError {
    let CliError::Rejected {
        code: ErrorCode::SessionHeld,
        message,
    } = &error
    else {
        return error;
    };
    let held = message
        .split('`')
        .nth(1)
        .and_then(|id| SessionId::parse(id).ok());
    let id = held.as_ref().unwrap_or(target).as_str();
    let hub = hub.map(|name| format!(" --hub {name}")).unwrap_or_default();
    CliError::Rejected {
        code: ErrorCode::SessionHeld,
        message: format!(
            "{message} To stop it, open it with `fiber resume {id}{hub}` and use `/stop`."
        ),
    }
}

/// How `delete` confirms: `yes` skips the question; otherwise it is asked
/// on `err` and read from `input`, which only a `terminal` may answer.
pub(crate) struct Ask<'a> {
    pub(crate) yes: bool,
    pub(crate) terminal: bool,
    pub(crate) input: &'a mut dyn BufRead,
    pub(crate) err: &'a mut dyn Write,
}

/// Resolves `selector` in the current directory's project, lists what the
/// delete removes on `out` and asks unless `yes`, then sends `delete` and
/// prints each id it sent once the hub accepts. Without `yes` and without
/// a terminal nothing is read and the hub is never reached. Gives the exit
/// code: 1 when the person declines, else 0.
fn delete_run(
    home: &Path,
    workspace: &Path,
    selector: &str,
    cascade: bool,
    ask: Ask<'_>,
    out: &mut dyn Write,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> Result<i32, CliError> {
    if !ask.yes && !ask.terminal {
        return Err(CliError::DeleteNobody);
    }
    let (sessions, _) = project_of(home, workspace)?;
    let id = resolve_removable_here(home, workspace, &sessions, selector)?;
    let mut listed = vec![id.clone()];
    if cascade {
        listed.extend(log::dependents(home, &id));
    }
    if !ask.yes {
        print_ids(out, &listed)?;
        if !confirmed(
            DELETE_PROMPT,
            DELETE_NOBODY,
            ask.terminal,
            ask.input,
            ask.err,
        )? {
            say(ask.err, "nothing deleted\n");
            return Ok(1);
        }
    }
    let (stream, _) = connect().map_err(CliError::Hub)?;
    let mut read = BufReader::new(stream);
    delete_value(&mut read, DELETE_ID, &id, cascade).map_err(|e| how_to_stop(e, &id, None))?;
    print_ids(out, &listed).map(|()| 0)
}

/// Deletes `selector` on hub `name`: resolves it against that hub's
/// `sessions` answer across every project, as `resume --hub` does, never
/// reading this machine's directory or logs. Without `yes` sends a dry
/// run, prints the answered set and asks, then sends `delete` with that
/// exact set as `expect`. With `yes` sends one `delete` with no `expect`.
/// Nobody to ask fails before connecting; hub refusals keep their codes.
/// Gives the exit code as [`delete_run`] does.
fn delete_listed(
    hub: &str,
    selector: &str,
    cascade: bool,
    ask: Ask<'_>,
    out: &mut dyn Write,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> Result<i32, CliError> {
    if !ask.yes && !ask.terminal {
        return Err(CliError::DeleteNobody);
    }
    let id = resolve_listed(selector, hub, connect)?;
    let (stream, _) = connect().map_err(CliError::Hub)?;
    let mut read = BufReader::new(stream);
    if ask.yes {
        confirm(&mut read, &id, cascade, None).map_err(|e| how_to_stop(e, &id, Some(hub)))?;
        return print_ids(out, &[id]).map(|()| 0);
    }
    let set = dry_run(&mut read, &id, cascade).map_err(|e| how_to_stop(e, &id, Some(hub)))?;
    print_ids(out, &set)?;
    if !confirmed(
        DELETE_PROMPT,
        DELETE_NOBODY,
        ask.terminal,
        ask.input,
        ask.err,
    )? {
        say(ask.err, "nothing deleted\n");
        return Ok(1);
    }
    confirm(&mut read, &id, cascade, Some(set.clone()))
        .map_err(|e| how_to_stop(e, &id, Some(hub)))?;
    print_ids(out, &set).map(|()| 0)
}

/// The hub's dry-run answer: the sessions the delete would remove and
/// which of those another process holds.
#[derive(Deserialize)]
struct DryRun {
    sessions: Vec<SessionId>,
    held: Vec<SessionId>,
}

/// Sends `delete` with `dry_run` and reads the answered `sessions`: the
/// set the delete would remove, the session first. The answer is checked
/// before anything prints or asks: a nonempty unique session set that
/// contains the requested session and only ids the hub mints, with `held`
/// a unique subset of it. A busy session retains the CLI's existing
/// refusal before the person is asked.
fn dry_run(
    read: &mut BufReader<UnixStream>,
    id: &SessionId,
    cascade: bool,
) -> Result<Vec<SessionId>, CliError> {
    let result = request_value(
        read,
        DELETE_ID,
        HubCommand::Delete(Delete {
            session: id.clone(),
            cascade: cascade.then_some(true),
            expect: None,
            dry_run: Some(true),
        }),
    )?;
    let dry = serde_json::from_value::<DryRun>(result).map_err(CliError::SessionsAnswer)?;
    checked_dry_run(&dry, id).map_err(CliError::SessionsAnswer)?;
    if let Some(held) = dry
        .sessions
        .iter()
        .find(|session| dry.held.contains(session))
    {
        return Err(CliError::Rejected {
            code: ErrorCode::SessionHeld,
            message: format!("Session `{}` is held by another process.", held.as_str()),
        });
    }
    Ok(dry.sessions)
}

/// Checks the dry-run answer before it prints or asks: `sessions` is a
/// nonempty unique set containing the requested session and only minted
/// ids, and `held` is a unique subset of it. Anything else is an
/// undecodable answer, refused the same way.
fn checked_dry_run(dry: &DryRun, target: &SessionId) -> Result<(), serde_json::Error> {
    use serde::de::Error as _;
    if dry.sessions.is_empty() {
        return Err(serde_json::Error::custom("the dry run names no sessions"));
    }
    let mut seen = BTreeSet::<&str>::new();
    for id in &dry.sessions {
        if SessionId::parse(id.as_str()).is_err() {
            return Err(serde_json::Error::custom(format!(
                "the dry run names an id the hub never mints: `{}`",
                id.as_str()
            )));
        }
        if !seen.insert(id.as_str()) {
            return Err(serde_json::Error::custom(format!(
                "the dry run repeats a session: `{}`",
                id.as_str()
            )));
        }
    }
    if !seen.contains(target.as_str()) {
        return Err(serde_json::Error::custom(format!(
            "the dry run omits the session: `{}`",
            target.as_str()
        )));
    }
    let mut held = BTreeSet::<&str>::new();
    for id in &dry.held {
        if SessionId::parse(id.as_str()).is_err() {
            return Err(serde_json::Error::custom(format!(
                "the dry run holds an id the hub never mints: `{}`",
                id.as_str()
            )));
        }
        if !held.insert(id.as_str()) {
            return Err(serde_json::Error::custom(format!(
                "the dry run repeats a held session: `{}`",
                id.as_str()
            )));
        }
        if !seen.contains(id.as_str()) {
            return Err(serde_json::Error::custom(format!(
                "the dry run holds a session it would not remove: `{}`",
                id.as_str()
            )));
        }
    }
    Ok(())
}

/// Sends the confirmed `delete`: `expect` carries the dry run's exact
/// set, or nothing with `--yes`, which sends one `delete` with no
/// `expect`, as local `--yes` deletes without confirming a set.
fn confirm(
    read: &mut BufReader<UnixStream>,
    id: &SessionId,
    cascade: bool,
    expect: Option<Vec<SessionId>>,
) -> Result<(), CliError> {
    request_value(
        read,
        DELETE_ID,
        HubCommand::Delete(Delete {
            session: id.clone(),
            cascade: cascade.then_some(true),
            expect,
            dry_run: None,
        }),
    )
    .map(drop)
}

/// Sends `delete` for `id` and reads until its answer, skipping every
/// other line.
pub(super) fn delete_value(
    read: &mut BufReader<UnixStream>,
    command_id: &str,
    id: &SessionId,
    cascade: bool,
) -> Result<(), CliError> {
    request_value(
        read,
        command_id,
        HubCommand::Delete(Delete {
            session: id.clone(),
            cascade: cascade.then_some(true),
            expect: None,
            dry_run: None,
        }),
    )
    .map(drop)
}

/// One hub line as the CLI dispatches it: the closed kind set plus the
/// kind-specific body. It deserializes through [`HubLine`], so a line
/// missing `kind`, `ts`, `schema_version` or `payload` is rejected there,
/// and the envelope's `ts` and `schema_version` are checked then dropped:
/// dispatch only reads the kind and the payload.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(from = "HubLine")]
struct HubAnswer {
    kind: HubEventKind,
    payload: Map<String, Value>,
}

impl From<HubLine> for HubAnswer {
    fn from(line: HubLine) -> Self {
        Self {
            kind: line.kind,
            payload: line.payload,
        }
    }
}

/// The hub's answer to `command_id`, when `line` carries it: the accepted
/// `result`, `null` when it has none, or the rejection as a failure.
/// `None` for any other line. A rejection without a usable code is
/// `io_failed`; one without a message names the command.
pub(crate) fn answer_of(line: &HubLine, id: &str, command: &str) -> Option<Result<Value, Failure>> {
    // debt: delete this wrapper once `hub_status` returns `CliError`.
    matched(HubAnswer::from(line.clone()), id, || command.to_owned())
        .map(|r| r.map_err(Failure::from))
}

/// The answer body over an owned line: moves an accepted `result` out of
/// the payload instead of cloning it. `command` runs at most once, only
/// for a rejection with no `message`.
fn matched(
    mut answer: HubAnswer,
    id: &str,
    command: impl FnOnce() -> String,
) -> Option<Result<Value, CliError>> {
    if answer.payload.get("command_id").and_then(Value::as_str) != Some(id) {
        return None;
    }
    match answer.kind {
        HubEventKind::CommandAccepted => {
            Some(Ok(answer.payload.remove("result").unwrap_or(Value::Null)))
        }
        HubEventKind::CommandRejected => {
            let code = answer
                .payload
                .get("code")
                .and_then(Value::as_str)
                .and_then(|code| serde_json::from_value(Value::String(code.to_owned())).ok())
                .unwrap_or(ErrorCode::IoFailed);
            let message = match answer.payload.remove("message") {
                Some(Value::String(message)) => message,
                _ => format!("the hub refused `{}`", command()),
            };
            Some(Err(CliError::Rejected { code, message }))
        }
        HubEventKind::HubHello
        | HubEventKind::Attention
        | HubEventKind::DeviceChanged
        | HubEventKind::SessionLeft
        | HubEventKind::SessionDeleted
        | HubEventKind::SessionArchived
        | HubEventKind::StreamClosed
        | HubEventKind::StreamReopened
        | HubEventKind::Keepers
        | HubEventKind::Unknown(_) => None,
    }
}

/// The name for the messages below, read from the serialised line so a
/// renamed variant cannot leave a stale name here.
fn name_of(bytes: &[u8]) -> String {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|value| {
            value
                .get("command")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Sends hub `command` as `command_id` and reads until its answer,
/// skipping every other line: the accepted `result`, `null` when it has
/// none. An end before the answer is `io_failed`; a rejection is a
/// failure with its code and message.
pub(crate) fn request_value(
    read: &mut BufReader<UnixStream>,
    command_id: &str,
    command: HubCommand,
) -> Result<Value, CliError> {
    let line = HubCommandLine {
        id: CommandId(command_id.to_owned()),
        session_id: None,
        command,
    };
    let bytes = serde_json::to_vec(&line).map_err(CliError::CommandEncode)?;
    let lost = |e: io::Error| CliError::Hub(doors::Error::Local(e));
    support::framing::write_line(read.get_mut(), &bytes).map_err(lost)?;
    loop {
        let Some(buf) =
            support::framing::read_line(read, support::framing::MAX_LINE).map_err(lost)?
        else {
            return Err(CliError::HubClosed {
                command: name_of(&bytes),
            });
        };
        let Ok(answer) = serde_json::from_slice::<HubAnswer>(&buf) else {
            continue;
        };
        if let Some(answered) = matched(answer, command_id, || name_of(&bytes)) {
            return answered;
        }
    }
}

fn print_ids(out: &mut dyn Write, ids: &[SessionId]) -> Result<(), CliError> {
    for id in ids {
        write_line(out, id.as_str())?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
