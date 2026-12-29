//! `delete` (`docs/invocation.md`, "Deleting and pruning"): removes an
//! exited session's directory, its log and artifacts together, and drops
//! it from the feed. A session another process holds is refused, and so is
//! one that forks or rewinds continue, unless `cascade` deletes them too.
//! With `cascade`, `expect` names the sessions the person confirmed; when
//! the sessions the hub would remove differ, the delete is refused and
//! nothing is deleted.
//!
//! The hub takes the lock of every session it deletes before removing any,
//! so a session process opening one meanwhile is refused as held. Each
//! directory loses its log first: a process that takes a lock left behind
//! once removal began finds no log to open, so nothing writes into a
//! directory being removed.

use contract::{ErrorCode, SessionId};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::connection::{Hub, Refused};
use crate::feed::{Forgotten, invalid};
use crate::resume::{HELD_POLL, SHUTDOWN_BOUND, exited_in, not_found};

/// `delete`: removes `session`, and with `cascade` every session that
/// continues it, dependents first. With `cascade`, `expect` holds the set
/// the person confirmed; without `cascade` it is checked but not compared.
/// With `dry_run`, answers `sessions`, the ids the delete would remove,
/// `held`, those another process holds, and `names`, those that have a
/// name or a first prompt, and deletes nothing. Accepted
/// with no `result`, except the dry run's answer.
pub(crate) fn delete(hub: &Hub, args: &Map<String, Value>) -> Result<Option<Value>, DeleteRefused> {
    let parsed = parse(args).ok_or_else(invalid)?;
    let session = parsed.session;
    let cascade = parsed.cascade;
    let expect = parsed.expect;
    // No resume starts a process for a session while it is deleted.
    let _gate = support::lock(&hub.resume_gate);
    let set = resolve(hub, &session, cascade, expect.as_ref())?;
    // Held until every removal ends. A dry run is a reader
    // (`docs/events.md`, "Writing"): it reads each candidate's
    // lock label and reports the ids whose pid still runs, taking no lock
    // and refusing nothing. Held is advisory; the real delete, which takes
    // the lock, decides. A real delete probes every candidate before
    // refusing, so one busy session never hides a later lock failure, and
    // refuses before removing any part of the set.
    let mut locks = Vec::with_capacity(set.len());
    let mut busy: Vec<String> = Vec::new();
    // One bound for the whole set, started at the first session that is
    // still held after its exit.
    let mut deadline = None;
    for (id, _, dir) in &set {
        if parsed.dry_run {
            let held = dry_run_held(dir);
            #[cfg(test)]
            fire_dry_run_pause();
            if held {
                busy.push(id.as_str().to_owned());
            }
        } else {
            match hold_exiting(hub, dir, &mut deadline)
                .map_err(|error| io_failed(id, &error, &[]))?
            {
                log::Hold::Held(lock) => locks.push(lock),
                log::Hold::Busy => busy.push(id.as_str().to_owned()),
            }
        }
    }
    if parsed.dry_run {
        let ids: Vec<&str> = set.iter().map(|(id, _, _)| id.as_str()).collect();
        let mut answer = Map::from_iter([
            ("sessions".to_owned(), serde_json::json!(ids)),
            ("held".to_owned(), serde_json::json!(busy)),
        ]);
        let names = display_names(&set);
        if !names.is_empty() {
            answer.insert("names".to_owned(), Value::Object(names));
        }
        return Ok(Some(Value::Object(answer)));
    }
    if let Some(first) = busy.first().cloned() {
        return Err(held_refused(&first, busy));
    }
    // Discovery order puts each session after the one it continues, so in
    // reverse no survivor points at a removed session.
    let mut removed = Vec::new();
    for ((id, project, dir), lock) in set.iter().zip(locks.iter()).rev() {
        log::delete_session(dir, lock).map_err(|error| io_failed(id, &error, &removed))?;
        hub.feed.forget(id.as_str(), project, Forgotten::Deleted);
        removed.push(id.as_str().to_owned());
    }
    drop(locks);
    Ok(None)
}

/// Each session's display name by id; a session with none is left out.
fn display_names(set: &[(SessionId, String, PathBuf)]) -> Map<String, Value> {
    set.iter()
        .filter_map(|(id, _, dir)| {
            let name = log::clean_name(&log::session_display_name(dir)?);
            (!name.is_empty()).then(|| (id.as_str().to_owned(), Value::String(name)))
        })
        .collect()
}

/// Takes `dir`'s lock like [`log::try_hold`], except that a session whose
/// log ends in `fiber_exited` is tried again every [`HELD_POLL`] on the
/// injected clock until `deadline`, which starts at the first wait and is
/// [`SHUTDOWN_BOUND`] long: such a session has exited even while its process
/// is still shutting down (`docs/invocation.md`, "The hub"), and its
/// `session_left` can reach a client before the lock is released. Past the
/// bound the session reads busy, as a session that never exited does at
/// once.
fn hold_exiting(
    hub: &Hub,
    dir: &Path,
    deadline: &mut Option<Instant>,
) -> Result<log::Hold, log::Error> {
    loop {
        let held = log::try_hold(dir)?;
        if !matches!(held, log::Hold::Busy) || !exited_in(dir) {
            return Ok(held);
        }
        let now = hub.clock.now();
        if now >= *deadline.get_or_insert(now + SHUTDOWN_BOUND) {
            return Ok(held);
        }
        hub.tick.until(hub.clock.as_ref(), now + HELD_POLL);
    }
}

#[cfg(test)]
thread_local! {
    /// Fires once after the dry run's first candidate probe, so the
    /// no-lock test can race a concurrent open inside the probe window.
    static DRY_RUN_PAUSE: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// Arms the one-shot hook fired after the dry run's first candidate
/// probe. Test only: production has no seam there.
#[cfg(test)]
pub(crate) fn pause_dry_run(hook: impl FnOnce() + 'static) {
    DRY_RUN_PAUSE.with(|slot| slot.set(Some(Box::new(hook))));
}

/// Fires the armed hook, if any, and disarms it. Test only.
#[cfg(test)]
fn fire_dry_run_pause() {
    DRY_RUN_PAUSE.with(|slot| {
        if let Some(hook) = slot.take() {
            hook();
        }
    });
}

/// Whether the dry run reads `dir` as held: its lock label's trailing pid
/// still runs. Only the labels a holder writes count: `<pid>` from a
/// session and `keeper <pid>` from a keeper. A missing, empty or
/// unparsable label, or a dead pid, reads not held. A recycled pid can
/// read a dead holder as held, which over-reports and is safe for a
/// report.
fn dry_run_held(dir: &Path) -> bool {
    let Some(label) = log::lock_label(dir) else {
        return false;
    };
    let mut words = label.split_whitespace();
    let pid_text = match words.next() {
        None => return false,
        Some("keeper") => match words.next() {
            Some(pid) => pid,
            None => return false,
        },
        Some(pid) => pid,
    };
    if words.next().is_some() {
        return false;
    }
    if pid_text.bytes().any(|byte| !byte.is_ascii_digit()) {
        return false;
    }
    pid_text.parse::<u32>().is_ok_and(support::group::pid_alive)
}

/// The sessions a delete would remove: `session` first, then every session
/// that continues it, each with its directory. Refuses a missing session,
/// dependents without `cascade`, and a confirmed set that differs, exactly
/// as the removing path does. Takes no lock and removes nothing.
fn resolve(
    hub: &Hub,
    session: &SessionId,
    cascade: bool,
    expect: Option<&BTreeSet<SessionId>>,
) -> Result<Vec<(SessionId, String, PathBuf)>, Refused> {
    let Some((project, dir)) = session_dir(hub, session) else {
        return Err(not_found(session));
    };
    let dependents = log::dependents(&hub.home, session);
    if !cascade && !dependents.is_empty() {
        let mut names: Vec<String> = dependents
            .iter()
            .map(|id| format!("`{}`", id.as_str()))
            .collect();
        names.sort();
        return Err(Refused {
            code: ErrorCode::SessionHasDependents,
            message: format!(
                "Session `{}` has sessions that continue it: {}. `--cascade` deletes them too.",
                session.as_str(),
                names.join(", ")
            ),
        });
    }
    let mut set = vec![(session.clone(), project, dir)];
    // A dependent whose directory went since the walk is not deleted.
    set.extend(
        dependents
            .into_iter()
            .filter_map(|id| session_dir(hub, &id).map(|(project, dir)| (id, project, dir))),
    );
    if cascade && let Some(expect) = expect {
        let set_ids: BTreeSet<&SessionId> = set.iter().map(|(id, _, _)| id).collect();
        let wanted: BTreeSet<&SessionId> = expect.iter().collect();
        confirm(&set_ids, &wanted)?;
    }
    Ok(set)
}

/// `session` (a minted id), `cascade` (default false) and `expect` (an
/// optional array of minted ids); `None` for any other shape. The ids are
/// only compared, never joined into a path except `session`, whose shape is
/// checked here as it is joined into a path; every `expect` element is
/// checked the same way.
struct DeleteArgs {
    session: SessionId,
    cascade: bool,
    expect: Option<BTreeSet<SessionId>>,
    dry_run: bool,
}

fn parse(args: &Map<String, Value>) -> Option<DeleteArgs> {
    if args
        .keys()
        .any(|key| key != "session" && key != "cascade" && key != "expect" && key != "dry_run")
    {
        return None;
    }
    let session = SessionId::parse(args.get("session")?.as_str()?).ok()?;
    let cascade = match args.get("cascade") {
        None => false,
        Some(Value::Bool(cascade)) => *cascade,
        Some(_) => return None,
    };
    let dry_run = match args.get("dry_run") {
        None => false,
        Some(Value::Bool(dry_run)) => *dry_run,
        Some(_) => return None,
    };
    let expect = match args.get("expect") {
        None => None,
        Some(Value::Array(elements)) => {
            let mut set = BTreeSet::new();
            for element in elements {
                set.insert(SessionId::parse(element.as_str()?).ok()?);
            }
            Some(set)
        }
        Some(_) => return None,
    };
    Some(DeleteArgs {
        session,
        cascade,
        expect,
        dry_run,
    })
}

/// The set the hub would remove matches the confirmed set, or the delete
/// is refused naming the set it would remove now. Takes no lock and
/// removes nothing.
fn confirm(set_ids: &BTreeSet<&SessionId>, expect: &BTreeSet<&SessionId>) -> Result<(), Refused> {
    if set_ids == expect {
        return Ok(());
    }
    let names: Vec<String> = set_ids
        .iter()
        .map(|id| format!("`{}`", id.as_str()))
        .collect();
    Err(Refused {
        code: ErrorCode::StaleRequest,
        message: format!(
            "The sessions this delete would remove are now {}. Nothing was deleted.",
            names.join(", ")
        ),
    })
}

/// `session`'s directory and its project key: a real directory, never a
/// link, whether or not it holds its log. The link check precedes the lock,
/// which would create `session.lock` inside whatever `dir` names, so a
/// linked directory stays untouched.
fn session_dir(hub: &Hub, session: &SessionId) -> Option<(String, PathBuf)> {
    log::find_session_dir(&hub.home, session)
}

/// A delete refusal: only a real `session_held` refusal carries the busy
/// ids, in the order the hub checked them. The variants keep it that way:
/// a non-held refusal has no field for `held` at all.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeleteRefused {
    /// A real `session_held` refusal, with the busy ids in check order.
    Held {
        /// The rejection message, naming the first held session.
        message: String,
        /// Busy ids in check order.
        held: Vec<String>,
    },
    /// Any other refusal: the generic shape, never carrying `held`.
    Other(Refused),
}

impl DeleteRefused {
    /// The rejection code: `session_held` for the held variant.
    pub(crate) fn code(&self) -> ErrorCode {
        match self {
            Self::Held { .. } => ErrorCode::SessionHeld,
            Self::Other(refused) => refused.code.clone(),
        }
    }

    /// The rejection message.
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Held { message, .. } => message,
            Self::Other(refused) => &refused.message,
        }
    }

    /// The busy ids in check order, only for a real `session_held`
    /// refusal.
    pub(crate) fn held(&self) -> Option<&[String]> {
        match self {
            Self::Held { held, .. } => Some(held),
            Self::Other(_) => None,
        }
    }
}

impl From<Refused> for DeleteRefused {
    fn from(refused: Refused) -> Self {
        Self::Other(refused)
    }
}

/// A real delete blocked by busy sessions. Keep the single-session
/// wording even when `held` names several ids. A later lock-probe failure
/// still refuses `io_failed` instead, without deleting.
fn held_refused(first: &str, held: Vec<String>) -> DeleteRefused {
    DeleteRefused::Held {
        message: format!("Session `{first}` is held by another process."),
        held,
    }
}

fn io_failed(session: &SessionId, error: &impl std::fmt::Display, removed: &[String]) -> Refused {
    let already_removed = if removed.is_empty() {
        String::new()
    } else {
        let names: Vec<String> = removed.iter().map(|id| format!("`{id}`")).collect();
        format!(" Sessions already removed: {}.", names.join(", "))
    };
    Refused {
        code: ErrorCode::IoFailed,
        message: format!(
            "Session `{}` could not be deleted: {error}.{already_removed}",
            session.as_str()
        ),
    }
}

#[cfg(test)]
#[path = "delete_tests.rs"]
mod tests;
