//! `sessions` (`docs/invocation.md`, "The hub"): one answer holding every
//! live top-level session's latest `session_status` and every exited
//! session's `recent.jsonl` row, scoped as `recent` is. A hub before the
//! end of its first scan of `run/` answers after it.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use contract::SessionId;
use contract::clock::Clock;
use contract::diag::{Op, Timing};
use contract::events::SessionStatus;
use serde_json::{Map, Value, json};

use crate::connection::{Hub, Refused};
#[cfg(test)]
use crate::feed::Feed;
use crate::feed::invalid;
use crate::listing_wire::Listing;
use crate::recent;

/// Answers `sessions`: the live snapshot is copied first, then
/// `recent.jsonl` is read, and `exited` leaves out exactly the ids in that
/// snapshot, so every session is listed once. The timer covers the whole
/// attempt, from entry through the snapshot and row reads: an invalid
/// argument is an entered attempt, not an unlisted one.
pub(crate) fn answer(
    hub: &Hub,
    args: &Map<String, Value>,
    clock: &dyn Clock,
    timing: Option<&Timing>,
) -> Result<Answered, Refused> {
    // The start stamp comes from the caller's clock, so the helper takes
    // no start read of its own; without a callable no clock is read.
    let started = timing.map(|_| clock.now());
    let _timer = timing.and_then(|timing| timing(Op::SessionsList, None, started));
    let (project, active, archived) = session_args(args)?;
    hub.feed.settled();
    let live = hub.feed.live();
    let running: BTreeSet<String> = live.iter().map(|(id, _)| id.clone()).collect();
    let raw_rows = recent::read_all(&hub.home);
    let mut snapshot = recent::newest_first(raw_rows);
    let candidates = recent::archive_candidates(
        &snapshot,
        project,
        hub.keep_exited,
        &running,
        once_per_path(|workspace| std::fs::metadata(workspace).map(|_| ())),
    );
    let selected: Vec<_> = snapshot
        .iter()
        .filter(|row| candidates.contains(&row.session_id))
        .cloned()
        .collect();
    for candidate in selected {
        crate::archive::try_archive_into_snapshot(hub, &candidate, &mut snapshot);
    }
    // `listed_from_rows` accepts file order and applies `newest_first` itself.
    // Keep the archive snapshot newest-first, then restore file order here.
    let rows = recent::listed_from_rows(&hub.home, snapshot.into_iter().rev().collect(), project);
    Ok(list_from_rows(
        live, rows, &hub.home, project, active, archived,
    ))
}

/// The `result` of a `sessions` command.
#[derive(serde::Serialize)]
#[serde(untagged)]
pub(crate) enum Answered {
    /// The default listing, written straight from its rows.
    Rows(Listing),
    /// A listing with each entry's activity, built as a tree.
    Tree(Value),
}

/// `stat`, run once for each distinct path: a repeat answers as the first
/// run did, keeping the error's kind. Many rows share one workspace.
fn once_per_path(
    mut stat: impl FnMut(&str) -> io::Result<()>,
) -> impl FnMut(&str) -> io::Result<()> {
    let mut seen: BTreeMap<String, Option<io::ErrorKind>> = BTreeMap::new();
    move |path| {
        let failed = match seen.get(path) {
            Some(failed) => *failed,
            None => {
                let failed = stat(path).err().map(|error| error.kind());
                seen.insert(path.to_owned(), failed);
                failed
            }
        };
        failed.map_or(Ok(()), |kind| Err(kind.into()))
    }
}

/// `project` (a string keeping only its sessions), `active` (a boolean
/// adding each entry's activity) and `archived` (a boolean listing only
/// archived sessions): all optional, absent reads as off. Any other key,
/// a wrong type, or an explicit `null` is rejected, so the default
/// listing never opens a session log.
fn session_args(args: &Map<String, Value>) -> Result<(Option<&str>, bool, bool), Refused> {
    let mut project = None;
    let mut active = false;
    let mut archived = false;
    for (key, value) in args {
        match (key.as_str(), value) {
            ("project", Value::String(kept)) => project = Some(kept.as_str()),
            ("active", Value::Bool(wanted)) => active = *wanted,
            ("archived", Value::Bool(wanted)) => archived = *wanted,
            _ => return Err(invalid()),
        }
    }
    Ok((project, active, archived))
}

/// The answer from a captured `live` snapshot and `home`'s `recent.jsonl`
/// as it reads now, without opening any session log: the default listing.
/// Test-only: the wire path goes through [`answer`], and the unit tests pin
/// this default.
#[cfg(test)]
pub(crate) fn list(
    live: Vec<(String, SessionStatus)>,
    home: &Path,
    project: Option<&str>,
) -> Value {
    list_with_active(live, home, project, false, false)
}

/// The same answer, but with `active` every entry also carries its
/// activity, read from that entry's session log. With `archived`, only
/// archived rows are listed and there are no live entries; without it,
/// archived rows are left out. Stale rows for running sessions are
/// suppressed in both, so every session is listed once.
#[cfg(test)]
fn list_with_active(
    live: Vec<(String, SessionStatus)>,
    home: &Path,
    project: Option<&str>,
    active: bool,
    archived: bool,
) -> Value {
    let answered = list_from_rows(
        live,
        recent::listed(home, project),
        home,
        project,
        active,
        archived,
    );
    serde_json::to_value(answered).unwrap_or_default()
}

fn list_from_rows(
    live: Vec<(String, SessionStatus)>,
    rows: Vec<recent::RecentRow>,
    home: &Path,
    project: Option<&str>,
    active: bool,
    archived: bool,
) -> Answered {
    let running: BTreeSet<String> = live.iter().map(|(id, _)| id.clone()).collect();
    let exited_rows: Vec<recent::RecentRow> = rows
        .into_iter()
        .filter(|row| !running.contains(row.session_id.as_str()))
        .filter(|row| row.archived == archived)
        .collect();
    if !active {
        // The default listing opens no session log, and its typed rows
        // are written straight into the line, keeping the
        // `sessions_list_ms` budget.
        let live = if archived {
            Vec::new()
        } else {
            live.into_iter()
                .filter(|(_, status)| project.is_none_or(|key| status.project == key))
                .collect()
        };
        return Answered::Rows(Listing {
            live,
            exited: exited_rows,
        });
    }
    let live: Vec<Value> = if archived {
        Vec::new()
    } else {
        live.into_iter()
            .filter(|(_, status)| project.is_none_or(|key| status.project == key))
            .map(|(id, status)| {
                let activity = SessionId::parse(&id)
                    .ok()
                    .map(|session| active_of(&log::session_dir(home, &status.project, &session)))
                    .unwrap_or(Value::Null);
                json!({"session_id": id, "status": status, "active": activity})
            })
            .collect()
    };
    let exited: Vec<Value> = exited_rows
        .into_iter()
        .map(|row| {
            let mut entry = serde_json::to_value(&row).unwrap_or(Value::Null);
            let dir = log::session_dir(home, &row.project, &row.session_id);
            if let Value::Object(ref mut map) = entry {
                map.insert("active".to_owned(), active_of(&dir));
            }
            entry
        })
        .collect();
    Answered::Tree(json!({"live": live, "exited": exited}))
}

/// An entry's activity: its log's last complete line's `ts`, else its
/// opening line's `ts`, else JSON null when neither can be read. Neither
/// the row's `ts` nor `status.started` is ever used.
fn active_of(dir: &Path) -> Value {
    match log::activity_ts(dir) {
        Some(ts) => Value::from(ts),
        None => Value::Null,
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
