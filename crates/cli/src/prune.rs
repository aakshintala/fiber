//! `fiber sessions prune` (`docs/invocation.md`, "Deleting and pruning"):
//! deletes old exited sessions through the hub, removes kept worktrees
//! that hold nothing to lose, removes pinned copies no worktree matches,
//! and deletes old diagnostic logs and crash files, with `--dry-run`,
//! `--yes` and the space freed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader, IsTerminal, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::SystemTime;

use contract::ErrorCode;
use contract::SessionId;
use contract::clock::Clock;
use contract::commands::hub::{HubCommand, Prune, PruneExpect};
use contract::shapes::Failure;
use log::diag::{OldFile, old_diagnostics};
use serde::Deserialize;

mod hub;
mod ignored;
mod pinned;
mod sessions;
mod worktrees;

pub use hub::{
    HubDelete, HubPruneRemoved, HubPruneSelection, HubPruneSession, HubPruneWant, remove_for_hub,
    select_for_hub,
};

use crate::approve::{confirmed, say};
use crate::sessions::{Ask, request_value};
use crate::{CliError, with_dirs_code, write_line};

/// What the prompt asks.
const PRUNE_PROMPT: &str = "prune? [y/N]";

/// The usage failure when there is nobody to ask.
const PRUNE_NOBODY: &str =
    "`fiber sessions prune` has no terminal to ask on. Pass `--yes` to prune without asking.";

fn cascade_held_failure(item: String) -> (String, ErrorCode, String) {
    (
        item,
        ErrorCode::SessionHeld,
        "its cascade set is held by another process.".to_owned(),
    )
}

/// The projects a prune selection covers: one repository's project, or
/// every project on the machine.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Scope<'a> {
    /// The repository's project at this workspace, as today.
    Project(&'a Path),
    /// Every project under `home`.
    HubWide,
}

/// `fiber sessions prune`'s arguments.
pub struct PruneArgs {
    /// Deletes every exited session whose last line is older than this,
    /// such as `30d`. Without it no session is deleted.
    pub older_than: Option<String>,
    /// Deletes with `cascade: true`, listing every dependent.
    pub cascade: bool,
    /// Prints what would be deleted and frees nothing.
    pub dry_run: bool,
    /// Prunes without asking.
    pub yes: bool,
    /// Removes a worktree even when removing it would lose something.
    /// A worktree a running session works in is never removed.
    pub force: bool,
}

/// `fiber sessions prune [--hub <name>] ...` in the current directory:
/// with a hub the hub prunes its own machine across every project;
/// without one the local machine is pruned as before.
pub fn prune(
    args: &PruneArgs,
    hub: Option<&str>,
    clock: &dyn Clock,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> i32 {
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    with_dirs_code(|home, workspace| {
        let ask = Ask {
            yes: args.yes,
            terminal,
            input: &mut stdin.lock(),
            err: &mut io::stderr(),
        };
        match hub {
            Some(_) => prune_listed(args, ask, &mut io::stdout(), connect),
            None => prune_run(
                home,
                workspace,
                args,
                clock,
                ask,
                &mut io::stdout(),
                connect,
            ),
        }
    })
}

/// The `id` of the hub `prune` commands this flow sends: one preview
/// round trip, then one confirm, each answered in turn.
const PRUNE_ID: &str = "c_prune";

/// `fiber sessions prune --hub <name>` on its hub: the hub prunes its own
/// machine across every project. `--dry-run` prints the hub's lines and
/// the space it would free and deletes nothing; `--yes` sends one
/// confirmed request with no `expect`; otherwise the preview prints, asks,
/// and the confirm sends the previewed items as `expect`, or nothing is
/// deleted. Hub refusals keep their codes; `freed` and `failures` print
/// and exit as a local prune does. Gives the exit code: 1 when the person
/// declines.
fn prune_listed(
    args: &PruneArgs,
    ask: Ask<'_>,
    out: &mut dyn Write,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> Result<i32, CliError> {
    // `--dry-run` never asks and needs no terminal; otherwise nobody to
    // ask fails before connecting, as locally.
    if !args.dry_run && !ask.yes && !ask.terminal {
        return Err(CliError::NobodyToAsk {
            message: PRUNE_NOBODY.to_owned(),
        });
    }
    let (stream, _) = connect().map_err(CliError::Hub)?;
    let mut read = BufReader::new(stream);
    if args.dry_run {
        let preview = preview(&mut read, args)?;
        print_lines(out, &preview.lines)?;
        write_line(
            out,
            &format!("would free {}", format_size(preview.would_free)),
        )?;
        return Ok(0);
    }
    if ask.yes {
        let confirmed = confirm(&mut read, args, None)?;
        return finish_listed(out, ask.err, &confirmed).map(|()| 0);
    }
    let preview = preview(&mut read, args)?;
    print_lines(out, &preview.lines)?;
    if !confirmed(PRUNE_PROMPT, PRUNE_NOBODY, ask.terminal, ask.input, ask.err)? {
        say(ask.err, "nothing deleted\n");
        return Ok(1);
    }
    let confirmed = confirm(&mut read, args, Some(preview.items))?;
    finish_listed(out, ask.err, &confirmed).map(|()| 0)
}

/// Prints each preview line.
fn print_lines(out: &mut dyn Write, lines: &[String]) -> Result<(), CliError> {
    for line in lines {
        write_line(out, line)?;
    }
    Ok(())
}

/// The hub's dry-run answer: the lines prune would print, the space it
/// would free, and the items it would remove.
#[derive(Deserialize)]
struct Preview {
    lines: Vec<String>,
    would_free: u64,
    items: PruneExpect,
}

/// Sends the dry run: the preview lines, the space it would free, and the
/// items, which the confirm sends back as `expect`. An unreadable
/// `older_than` fails here with the hub's `invalid_arguments`: duration
/// validation stays machine-side.
fn preview(read: &mut BufReader<UnixStream>, args: &PruneArgs) -> Result<Preview, CliError> {
    let result = request_value(
        read,
        PRUNE_ID,
        HubCommand::Prune(Prune {
            older_than: args.older_than.clone(),
            cascade: args.cascade.then_some(true),
            force: args.force.then_some(true),
            dry_run: Some(true),
            expect: None,
        }),
    )?;
    serde_json::from_value::<Preview>(result).map_err(prune_answer)
}

/// The hub's confirmed answer: the space freed, how many items it tried,
/// and each item that failed.
#[derive(Deserialize)]
struct Confirmed {
    freed: u64,
    total: usize,
    failures: Vec<ConfirmedFailure>,
}

/// One confirmed item that stayed: what stayed, its code and why.
#[derive(Deserialize)]
struct ConfirmedFailure {
    item: String,
    code: ErrorCode,
    message: String,
}

/// Sends the confirmed run: with `Some` the preview's exact items as
/// `expect`, with `None` (`--yes`) the current selection, as locally.
fn confirm(
    read: &mut BufReader<UnixStream>,
    args: &PruneArgs,
    expect: Option<PruneExpect>,
) -> Result<Confirmed, CliError> {
    let result = request_value(
        read,
        PRUNE_ID,
        HubCommand::Prune(Prune {
            older_than: args.older_than.clone(),
            cascade: args.cascade.then_some(true),
            force: args.force.then_some(true),
            dry_run: None,
            expect,
        }),
    )?;
    serde_json::from_value::<Confirmed>(result).map_err(prune_answer)
}

/// A hub `prune` answer that did not parse: `io_failed`, naming the
/// command as the `sessions` answer error does for its own. No new error
/// variant: the code matches the existing answer error.
fn prune_answer(error: serde_json::Error) -> CliError {
    CliError::Forwarded(Failure {
        code: ErrorCode::IoFailed,
        message: format!("the hub's answer to `prune`: {error}"),
        provider: None,
        retry_after_ms: None,
    })
}

/// Prints `freed`, and when any deletion failed the per-item stderr lines
/// and the `<failed>` of `<total>` failure with the first failure's code:
/// the local `finish` mapping over the hub's answer.
fn finish_listed(
    out: &mut dyn Write,
    err: &mut dyn Write,
    confirmed: &Confirmed,
) -> Result<(), CliError> {
    write_line(out, &format!("freed {}", format_size(confirmed.freed)))?;
    if confirmed.failures.is_empty() {
        return Ok(());
    }
    for failure in &confirmed.failures {
        say(
            err,
            &format!(
                "fiber: {} could not be deleted: {}\n",
                failure.item, failure.message
            ),
        );
    }
    let code = confirmed
        .failures
        .first()
        .map_or(ErrorCode::IoFailed, |failure| failure.code.clone());
    Err(CliError::PruneFailed {
        code,
        failed: confirmed.failures.len(),
        total: confirmed.total,
    })
}

/// Runs prune for `home` and `workspace` on `clock`: lists, asks unless
/// `yes` or `dry_run`, deletes diagnostics, then worktrees, then pinned
/// copies, then sessions, and prints the space freed. `--dry-run` never
/// connects and never asks. Gives the exit code: 1 when the person declines.
fn prune_run(
    home: &Path,
    workspace: &Path,
    args: &PruneArgs,
    clock: &dyn Clock,
    ask: Ask<'_>,
    out: &mut dyn Write,
    connect: &mut dyn FnMut() -> Result<doors::hub::Hub, doors::Error>,
) -> Result<i32, CliError> {
    let now = clock.wall();
    let older_than = match &args.older_than {
        None => None,
        Some(text) => match config::parse_duration(text) {
            Some(duration) => Some(duration),
            None => return Err(CliError::OlderThanUnreadable),
        },
    };
    // No terminal and no `--yes` is a usage error before anything is
    // scanned. `--dry-run` never asks and needs no terminal.
    if !args.dry_run && !ask.yes && !ask.terminal {
        return Err(CliError::NobodyToAsk {
            message: PRUNE_NOBODY.to_owned(),
        });
    }
    let logs = old_diagnostics(&home.join("logs"), now);
    let crashes = old_diagnostics(&home.join("crashes"), now);
    let started = log::started_sessions(home);
    let scope = Scope::Project(workspace);
    let selected = sessions::select_scoped(home, &started, scope, older_than, args.cascade, now);
    let mut planned =
        worktrees::select_scoped(home, &started, scope, args.force, args.dry_run, now);
    let pinned_plan = pinned::select_scoped(home, &started, scope, clock);
    let has_sessions = !selected.deletes.is_empty();
    let has_worktrees = !planned.removals.is_empty();
    let has_pinned = pinned_plan
        .rows
        .iter()
        .any(|row| matches!(row, pinned::PinnedRow::Removable { .. }));
    let has_diagnostics = !logs.is_empty() || !crashes.is_empty();
    if !has_sessions
        && selected.refused.is_empty()
        && !has_worktrees
        && !has_pinned
        && !has_diagnostics
    {
        print_rows(
            out,
            &selected.rows,
            &planned.rows,
            &pinned_plan.rows,
            &logs,
            &crashes,
            now,
        )?;
        let total = if args.dry_run {
            format!("would free {}", format_size(0))
        } else {
            format!("freed {}", format_size(0))
        };
        write_line(out, &total)?;
        return Ok(0);
    }
    let would_free = session_listed_bytes(&selected.rows)
        + worktrees::listed_bytes(&planned)
        + pinned::listed_bytes(&pinned_plan)
        + diag_bytes(&logs)
        + diag_bytes(&crashes);
    if args.dry_run {
        print_rows(
            out,
            &selected.rows,
            &planned.rows,
            &pinned_plan.rows,
            &logs,
            &crashes,
            now,
        )?;
        write_line(out, &format!("would free {}", format_size(would_free)))?;
        return Ok(0);
    }
    print_rows(
        out,
        &selected.rows,
        &planned.rows,
        &pinned_plan.rows,
        &logs,
        &crashes,
        now,
    )?;
    if !ask.yes && !confirmed(PRUNE_PROMPT, PRUNE_NOBODY, ask.terminal, ask.input, ask.err)? {
        say(ask.err, "nothing deleted\n");
        return Ok(1);
    }
    let removed_logs = remove_diagnostics(&logs);
    let removed_crashes = remove_diagnostics(&crashes);
    let mut failures: Vec<(String, ErrorCode, String)> = removed_logs
        .failures
        .into_iter()
        .chain(removed_crashes.failures)
        .map(|(path, message)| (path, ErrorCode::IoFailed, message))
        .collect();
    let diag_total = logs.len() + crashes.len();
    let removed_worktrees = worktrees::remove_planned(home, &mut planned, args.force, &mut |_| {});
    let removed_pinned = pinned::remove_planned(home, &pinned_plan, clock, &mut |_| {});
    let freed =
        removed_logs.freed + removed_crashes.freed + removed_worktrees.freed + removed_pinned.freed;
    failures.extend(removed_worktrees.failures);
    failures.extend(removed_pinned.failures);
    let other_total = removed_worktrees.total + removed_pinned.total;
    drop(planned);
    if !has_sessions {
        failures.extend(refused_failures(&selected.rows));
        return finish(
            out,
            ask.err,
            &selected.rows,
            freed,
            failures,
            diag_total,
            other_total,
        )
        .map(|()| 0);
    }
    let stream = match connect() {
        Ok((stream, _)) => stream,
        Err(e) => {
            // No `delete` was accepted: every remaining directory fails
            // with the connection error, as `reconcile` reports.
            let failure = Failure::from(CliError::Hub(e));
            let results: Vec<Result<(), Failure>> = selected
                .deletes
                .iter()
                .map(|_| Err(failure.clone()))
                .collect();
            return reconcile(
                out,
                &selected,
                &results,
                freed,
                failures,
                diag_total,
                other_total,
                ask.err,
            )
            .map(|()| 0);
        }
    };
    let mut read = BufReader::new(stream);
    // The local path sends deletes with no `expect`.
    let none: BTreeMap<SessionId, BTreeSet<SessionId>> = BTreeMap::new();
    let mut sent = 0_usize;
    let mut send = |id: &SessionId, cascade: bool, _expect: Option<&BTreeSet<SessionId>>| {
        sent += 1;
        let command_id = format!("c_prune_{sent}");
        crate::sessions::delete_value(&mut read, &command_id, id, cascade).map_err(Failure::from)
    };
    let results = delete_sessions(&selected.deletes, &none, &mut send);
    reconcile(
        out,
        &selected,
        &results,
        freed,
        failures,
        diag_total,
        other_total,
        ask.err,
    )
    .map(|()| 0)
}

/// Every row prune prints, in print order: sessions by id, then worktrees
/// by name, then pinned copies by hash, then `logs/` then `crashes/` by
/// file name, fields separated by two spaces. The local print and the
/// hub-wide preview share it, so both list the same lines.
fn listing_lines(
    sessions: &[sessions::SessionRow],
    worktrees: &[worktrees::WorktreeRow],
    pinned: &[pinned::PinnedRow],
    logs: &[OldFile],
    crashes: &[OldFile],
    now: SystemTime,
) -> Vec<String> {
    let mut lines = Vec::new();
    for row in sessions {
        lines.push(session_line(row));
    }
    for row in worktrees {
        lines.push(worktrees::worktree_line(row));
    }
    for row in pinned {
        lines.push(pinned::pinned_line(row));
    }
    for file in logs {
        lines.push(diag_line("log", &file.path, file.bytes, now));
    }
    for file in crashes {
        lines.push(diag_line("crash", &file.path, file.bytes, now));
    }
    lines
}

/// Prints every row.
fn print_rows(
    out: &mut dyn Write,
    sessions: &[sessions::SessionRow],
    worktrees: &[worktrees::WorktreeRow],
    pinned: &[pinned::PinnedRow],
    logs: &[OldFile],
    crashes: &[OldFile],
    now: SystemTime,
) -> Result<(), CliError> {
    for line in listing_lines(sessions, worktrees, pinned, logs, crashes, now) {
        write_line(out, &line)?;
    }
    Ok(())
}

/// Deletes each session through `delete` in send order, one answer per
/// delete. `expects` carries the previewed cascade set per session; the
/// local path passes none, as today, and an empty set stays unconstrained.
fn delete_sessions(
    deletes: &[sessions::Delete],
    expects: &BTreeMap<SessionId, BTreeSet<SessionId>>,
    delete: &mut HubDelete<'_>,
) -> Vec<Result<(), Failure>> {
    deletes
        .iter()
        .map(|one| {
            let expect = expects.get(&one.id).filter(|set| !set.is_empty());
            delete(&one.id, one.cascade, expect)
        })
        .collect()
}

/// One session row, fields separated by two spaces.
fn session_line(row: &sessions::SessionRow) -> String {
    match row {
        sessions::SessionRow::Deletable {
            id,
            age_days,
            bytes,
            ..
        } => {
            format!(
                "session  {}  {}  {}",
                id.as_str(),
                format_age(*age_days),
                format_size(*bytes)
            )
        }
        sessions::SessionRow::Blocked {
            id,
            age_days,
            blockers,
        } => {
            let who = join_session_ids(blockers);
            let verb = if blockers.len() == 1 {
                "continues it"
            } else {
                "continue it"
            };
            format!(
                "session  {}  {}  skipped: {who} {verb}",
                id.as_str(),
                format_age(*age_days)
            )
        }
        sessions::SessionRow::Cycle {
            id,
            age_days,
            members,
        } => {
            let who = join_session_ids(members);
            if members.len() == 1 {
                format!(
                    "session  {}  {}  skipped: {who} continues itself",
                    id.as_str(),
                    format_age(*age_days)
                )
            } else {
                format!(
                    "session  {}  {}  skipped: {who} continue each other",
                    id.as_str(),
                    format_age(*age_days)
                )
            }
        }
        sessions::SessionRow::Unreadable { id } => {
            format!(
                "session  {}  skipped: its last line does not read",
                id.as_str()
            )
        }
        sessions::SessionRow::Continues {
            id,
            age_days,
            bytes,
            parent,
            ..
        } => {
            let age = match age_days {
                Some(days) => format_age(*days),
                None => "unknown".to_owned(),
            };
            format!(
                "session  {}  {age}  {}  continues {}",
                id.as_str(),
                format_size(*bytes),
                parent.as_str()
            )
        }
        sessions::SessionRow::Refused { id, age_days } => {
            let age = age_days
                .map(format_age)
                .unwrap_or_else(|| "unknown".to_owned());
            format!(
                "session  {}  {age}  refused: its cascade set is held",
                id.as_str()
            )
        }
    }
}

fn join_session_ids(ids: &[SessionId]) -> String {
    ids.iter()
        .map(SessionId::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// One diagnostics row: its kind, file name, age and size.
fn diag_line(kind: &str, path: &Path, bytes: u64, now: SystemTime) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "{kind}  {name}  {}  {}",
        diag_age(path, now),
        format_size(bytes)
    )
}

/// A diagnostics file's age in whole days, floored: 0 when its mtime does
/// not read or lies in the future.
fn diag_age(path: &Path, now: SystemTime) -> String {
    format_age(diag_age_days(path, now))
}

/// A diagnostics file's age in whole days, floored.
fn diag_age_days(path: &Path, now: SystemTime) -> u64 {
    let at = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    now.duration_since(at)
        .map(|d| d.as_secs() / (24 * 60 * 60))
        .unwrap_or(0)
}

/// Whole days, floored.
fn format_age(days: u64) -> String {
    format!("{days}d")
}

/// Logical bytes: `N B` below 1024, otherwise one decimal in the largest
/// of KiB, MiB or GiB that is at least 1. Shared with the hub client's
/// summary line, which prints the same sizes.
pub fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let count = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if count >= GIB {
        format!("{:.1} GiB", count / GIB)
    } else if count >= MIB {
        format!("{:.1} MiB", count / MIB)
    } else {
        format!("{:.1} KiB", count / KIB)
    }
}

/// The listed bytes of every session row prune deletes: each deletable and
/// each cascade dependent.
fn session_listed_bytes(rows: &[sessions::SessionRow]) -> u64 {
    rows.iter()
        .map(|row| match row {
            sessions::SessionRow::Deletable { bytes, .. }
            | sessions::SessionRow::Continues { bytes, .. } => *bytes,
            sessions::SessionRow::Blocked { .. }
            | sessions::SessionRow::Cycle { .. }
            | sessions::SessionRow::Unreadable { .. }
            | sessions::SessionRow::Refused { .. } => 0,
        })
        .sum()
}

/// The listed bytes of diagnostics rows.
fn diag_bytes(files: &[OldFile]) -> u64 {
    files.iter().map(|file| file.bytes).sum()
}

/// What removing diagnostics files freed and what it could not: a
/// `NotFound` is neither a failure nor counted, and every other error is
/// kept so the rest still runs.
struct DiagRemoved {
    freed: u64,
    /// Each file that stayed: its path and why.
    failures: Vec<(String, String)>,
}

/// Removes every diagnostics file, keeping every failure.
fn remove_diagnostics(files: &[OldFile]) -> DiagRemoved {
    let mut freed = 0_u64;
    let mut failures = Vec::new();
    for file in files {
        match std::fs::remove_file(&file.path) {
            Ok(()) => freed += file.bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => failures.push((file.path.display().to_string(), e.to_string())),
        }
    }
    DiagRemoved { freed, failures }
}

/// Reconciles each session row with `log::remaining` after every `delete`
/// has been answered: freed is listed minus remaining, and a row whose
/// `delete` was not accepted and whose directory remains is a failure
/// keeping the hub's code and message. `failures` already holds the
/// diagnostics files and worktrees that stayed. A failed hub connection
/// passes one error per delete, which reports every remaining directory
/// with the connection error.
#[allow(
    clippy::too_many_arguments,
    reason = "one hand-off of the reconcile: the rows, the hub answers and what already ran"
)]
fn reconcile(
    out: &mut dyn Write,
    selected: &sessions::Selected,
    results: &[Result<(), Failure>],
    diag_freed: u64,
    failures: Vec<(String, ErrorCode, String)>,
    diag_total: usize,
    other_total: usize,
    err: &mut dyn Write,
) -> Result<(), CliError> {
    let mut freed = diag_freed;
    let mut failures = failures;
    for row in &selected.rows {
        let (id, dir, bytes, delete) = match row {
            sessions::SessionRow::Deletable {
                id,
                bytes,
                dir,
                delete,
                ..
            }
            | sessions::SessionRow::Continues {
                id,
                bytes,
                dir,
                delete,
                ..
            } => (id, dir, *bytes, *delete),
            sessions::SessionRow::Blocked { .. }
            | sessions::SessionRow::Cycle { .. }
            | sessions::SessionRow::Unreadable { .. }
            | sessions::SessionRow::Refused { .. } => continue,
        };
        let accepted = results.get(delete).is_some_and(Result::is_ok);
        let hub_failure = match results.get(delete) {
            Some(Err(failure)) => Some(failure),
            Some(Ok(())) | None => None,
        };
        match log::remaining(dir) {
            Ok(None) => {
                freed += bytes;
            }
            Ok(Some(left)) => {
                freed += bytes.saturating_sub(left);
                if !accepted && let Some(failure) = hub_failure {
                    failures.push((
                        format!("session {}", id.as_str()),
                        failure.code.clone(),
                        failure.message.clone(),
                    ));
                }
            }
            Err(_) => {
                if let Some(failure) = hub_failure {
                    failures.push((
                        format!("session {}", id.as_str()),
                        failure.code.clone(),
                        failure.message.clone(),
                    ));
                } else {
                    failures.push((
                        format!("session {}", id.as_str()),
                        ErrorCode::IoFailed,
                        format!("{} could not be read after pruning", id.as_str()),
                    ));
                }
            }
        }
    }
    failures.extend(refused_failures(&selected.rows));
    finish(
        out,
        err,
        &selected.rows,
        freed,
        failures,
        diag_total,
        other_total,
    )
}

/// One local refusal failure for each member of a refused cascade set.
fn refused_failures(rows: &[sessions::SessionRow]) -> Vec<(String, ErrorCode, String)> {
    rows.iter()
        .filter_map(|row| match row {
            sessions::SessionRow::Refused { id, .. } => {
                Some(cascade_held_failure(format!("session {}", id.as_str())))
            }
            sessions::SessionRow::Deletable { .. }
            | sessions::SessionRow::Blocked { .. }
            | sessions::SessionRow::Cycle { .. }
            | sessions::SessionRow::Unreadable { .. }
            | sessions::SessionRow::Continues { .. } => None,
        })
        .collect()
}

/// Prints `freed`, and when any deletion failed the per-row stderr lines
/// and the `<n>` of `<m>` failure with the first failure's code: session
/// rows first, then the diagnostics files that stayed.
fn finish(
    out: &mut dyn Write,
    err: &mut dyn Write,
    rows: &[sessions::SessionRow],
    freed: u64,
    failures: Vec<(String, ErrorCode, String)>,
    diag_total: usize,
    other_total: usize,
) -> Result<(), CliError> {
    write_line(out, &format!("freed {}", format_size(freed)))?;
    if failures.is_empty() {
        return Ok(());
    }
    for (what, _, message) in &failures {
        say(
            err,
            &format!("fiber: {what} could not be deleted: {message}\n"),
        );
    }
    let total = rows
        .iter()
        .filter(|row| {
            matches!(
                row,
                sessions::SessionRow::Deletable { .. }
                    | sessions::SessionRow::Continues { .. }
                    | sessions::SessionRow::Refused { .. }
            )
        })
        .count()
        + diag_total
        + other_total;
    let (_, code, _) =
        failures
            .first()
            .cloned()
            .unwrap_or((String::new(), ErrorCode::IoFailed, String::new()));
    Err(CliError::PruneFailed {
        code,
        failed: failures.len(),
        total,
    })
}

#[cfg(test)]
#[path = "prune_tests.rs"]
mod tests;
