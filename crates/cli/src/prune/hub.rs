//! Hub-wide prune selection and removal, with shared printing and deletion
//! helpers supplied by the parent `prune` module.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, SystemTime};

use contract::ErrorCode;
use contract::SessionId;
use contract::clock::Clock;
use contract::shapes::Failure;
use log::diag::{OldFile, old_diagnostics};

use super::{Scope, pinned, sessions, worktrees};

/// The session-delete callback the hub path invokes once per selected
/// session, and the local path once per delete with no `expect`. The
/// lifetime is the callback's borrows, which end when the seam call
/// returns; a bare alias would demand `'static` and refuse either caller.
pub type HubDelete<'a> =
    dyn FnMut(&SessionId, bool, Option<&BTreeSet<SessionId>>) -> Result<(), Failure> + Send + 'a;

/// What a hub-wide selection answers: the printable lines, the per-session
/// sets, the file keys and the bytes the preview would free. File keys are
/// the dry-run line strings: worktree directory paths, pinned hashes and
/// diagnostic paths.
pub struct HubPruneSelection {
    /// The preview lines, in print order.
    pub lines: Vec<String>,
    /// The sessions to delete, in send order.
    pub sessions: Vec<HubPruneSession>,
    /// The worktree directory paths to remove.
    pub worktrees: Vec<String>,
    /// The pinned-copy hashes to remove.
    pub pinned: Vec<String>,
    /// The diagnostic paths to remove.
    pub diagnostics: Vec<String>,
    /// The bytes the preview would free.
    pub would_free: u64,
}

/// One session a hub-wide selection deletes.
pub struct HubPruneSession {
    /// The session to delete.
    pub id: SessionId,
    /// Whether the preview deletes with `cascade`.
    pub cascade: bool,
    /// The listed bytes the delete would free.
    pub bytes: u64,
    /// The confirmed set the delete removes; empty is an unconstrained
    /// preview, deleted without `expect`.
    pub expect: BTreeSet<SessionId>,
}

/// The previewed items a confirmed hub prune removes: each named as the
/// dry run names it.
pub struct HubPruneWant {
    /// The sessions to delete, each with its previewed cascade set; an
    /// empty set is an unconstrained preview.
    pub sessions: BTreeMap<SessionId, BTreeSet<SessionId>>,
    /// The worktree directory paths to remove.
    pub worktrees: BTreeSet<String>,
    /// The pinned-copy hashes to remove.
    pub pinned: BTreeSet<String>,
    /// The diagnostic paths to remove.
    pub diagnostics: BTreeSet<String>,
}

/// What a confirmed hub prune removed: the space freed, each item that
/// failed or was skipped, and how many items it tried to remove.
#[derive(Debug)]
pub struct HubPruneRemoved {
    /// The bytes removed.
    pub freed: u64,
    /// Each item that failed or was skipped: what stayed, its code and why.
    pub failures: Vec<(String, ErrorCode, String)>,
    /// How many selected items the confirm handled, including refused roots.
    pub total: usize,
}

/// Selects hub-wide prune work across every project under `home`: the
/// printable lines, the per-session sets, the file keys and the bytes the
/// preview would free. Without `older_than` no session is selected.
pub fn select_for_hub(
    home: &Path,
    older_than: Option<Duration>,
    cascade: bool,
    force: bool,
    now: SystemTime,
    clock: &dyn Clock,
) -> HubPruneSelection {
    let started = log::started_sessions(home);
    let selected =
        sessions::select_scoped(home, &started, Scope::HubWide, older_than, cascade, now);
    // The scan holds no locks: the dry run drops each taken lock at once.
    let planned = worktrees::select_scoped(home, &started, Scope::HubWide, force, true, now);
    let pinned_plan = pinned::select_scoped(home, &started, Scope::HubWide, clock);
    let logs = old_diagnostics(&config::logs_dir(home), now);
    let crashes = old_diagnostics(&config::crashes_dir(home), now);
    let lines = super::listing_lines(
        &selected.rows,
        &planned.rows,
        &pinned_plan.rows,
        &logs,
        &crashes,
        now,
    );
    let sets = expect_sets(&selected);
    let sessions = selected
        .deletes
        .iter()
        .enumerate()
        .map(|(index, delete)| {
            let mut bytes = 0_u64;
            for row in &selected.rows {
                let (row_bytes, at) = match row {
                    sessions::SessionRow::Deletable {
                        bytes, delete: at, ..
                    }
                    | sessions::SessionRow::Continues {
                        bytes, delete: at, ..
                    } => (bytes, at),
                    sessions::SessionRow::Blocked { .. }
                    | sessions::SessionRow::Cycle { .. }
                    | sessions::SessionRow::Unreadable { .. }
                    | sessions::SessionRow::Refused { .. } => continue,
                };
                if *at == index {
                    bytes += *row_bytes;
                }
            }
            HubPruneSession {
                id: delete.id.clone(),
                cascade: delete.cascade,
                bytes,
                expect: sets.get(&delete.id).cloned().unwrap_or_default(),
            }
        })
        .collect();
    let would_free = super::session_listed_bytes(&selected.rows)
        + worktrees::listed_bytes(&planned)
        + pinned::listed_bytes(&pinned_plan)
        + super::diag_bytes(&logs)
        + super::diag_bytes(&crashes);
    HubPruneSelection {
        lines,
        sessions,
        worktrees: planned
            .removals
            .iter()
            .map(|removal| removal.dir.display().to_string())
            .collect(),
        pinned: pinned_plan
            .removals
            .iter()
            .map(|removal| removal.hash.clone())
            .collect(),
        diagnostics: logs
            .iter()
            .chain(crashes.iter())
            .map(|file| file.path.display().to_string())
            .collect(),
        would_free,
    }
}

/// The confirmed set for each selected delete and refused cascade root. A
/// plain delete carries no set: unconstrained, as the local path sends it.
fn expect_sets(selected: &sessions::Selected) -> BTreeMap<SessionId, BTreeSet<SessionId>> {
    let mut sets: BTreeMap<SessionId, BTreeSet<SessionId>> = selected
        .deletes
        .iter()
        .enumerate()
        .map(|(index, delete)| {
            let mut set = BTreeSet::from([delete.id.clone()]);
            for row in &selected.rows {
                let (id, at) = match row {
                    sessions::SessionRow::Deletable { id, delete: at, .. } => (id, at),
                    sessions::SessionRow::Continues { id, delete: at, .. } => (id, at),
                    sessions::SessionRow::Blocked { .. }
                    | sessions::SessionRow::Cycle { .. }
                    | sessions::SessionRow::Unreadable { .. }
                    | sessions::SessionRow::Refused { .. } => continue,
                };
                if *at == index {
                    set.insert(id.clone());
                }
            }
            if !delete.cascade {
                set.clear();
            }
            (delete.id.clone(), set)
        })
        .collect();
    for refused in &selected.refused {
        sets.insert(refused.root.clone(), refused.members.clone());
    }
    sets
}

/// The whole-request rejection when a `Some` confirm's preview no longer
/// matches the reselected sets: nothing was removed.
fn stale_selection() -> Failure {
    Failure {
        code: ErrorCode::StaleRequest,
        message: "the prune selection changed since the preview; nothing was removed".to_owned(),
        provider: None,
        retry_after_ms: None,
    }
}

/// Removes `want` across every project under `home`: diagnostics, then
/// worktrees, then pinned copies, then sessions through `delete`. Every
/// side reselects before the first removal. With `Some`, the confirm
/// preflights the exact previewed item sets and each previewed session's
/// cascade set: a newly deletable item, a previewed item that no longer
/// qualifies, or a changed cascade set rejects the request as
/// `stale_request` before anything is removed. A root that is now refused
/// stays in the same expected set and becomes a per-root failure; newly
/// refused roots are kept as failures too. With `None` (`--yes`, no preview
/// and no `expect`), the confirm removes the current eligible selection and
/// reports refused roots without sending them to `delete`.
/// Sessions delete with their cascade set as `expect`; an empty set
/// deletes unconstrained.
pub fn remove_for_hub(
    home: &Path,
    want: Option<&HubPruneWant>,
    older_than: Option<Duration>,
    cascade: bool,
    force: bool,
    clock: &dyn Clock,
    delete: &mut HubDelete<'_>,
) -> Result<HubPruneRemoved, Failure> {
    let now = clock.wall();
    let started_sessions = log::started_sessions(home);
    let mut freed = 0_u64;
    let mut failures = Vec::new();
    // Reselect every side before the first removal, so a `Some`
    // preflight compares the whole selection before anything changes.
    // Diagnostics first, as the local path removes them first.
    let (logs, crashes) = (
        old_diagnostics(&config::logs_dir(home), now),
        old_diagnostics(&config::crashes_dir(home), now),
    );
    let present: BTreeSet<String> = logs
        .iter()
        .chain(crashes.iter())
        .map(|file| file.path.display().to_string())
        .collect();
    // Worktrees reselect with their locks held, as the local confirm does.
    let mut planned =
        worktrees::select_scoped(home, &started_sessions, Scope::HubWide, force, false, now);
    let selected_worktrees: BTreeSet<String> = planned
        .removals
        .iter()
        .map(|removal| removal.dir.display().to_string())
        .collect();
    // Pinned copies reselect the same way.
    let mut pinned_plan = pinned::select_scoped(home, &started_sessions, Scope::HubWide, clock);
    let selected_pinned: BTreeSet<String> = pinned_plan
        .removals
        .iter()
        .map(|removal| removal.hash.clone())
        .collect();
    // Sessions reselect against `older_than` first, as the worktrees do
    // against their locks.
    let reselected = sessions::select_scoped(
        home,
        &started_sessions,
        Scope::HubWide,
        older_than,
        cascade,
        now,
    );
    let current_sessions = expect_sets(&reselected);
    // Without `expect` the confirm removes the current selection:
    // everything each side's reselection still lists. With `Some`,
    // the confirm preflights the exact previewed item sets and every
    // session cascade set: any mismatch rejects the whole request
    // before anything is removed.
    let wanted_diagnostics: BTreeSet<String> = match want {
        Some(want) => want.diagnostics.clone(),
        None => present.clone(),
    };
    let wanted_worktrees: BTreeSet<String> = match want {
        Some(want) => want.worktrees.clone(),
        None => selected_worktrees.clone(),
    };
    let wanted_pinned: BTreeSet<String> = match want {
        Some(want) => want.pinned.clone(),
        None => selected_pinned.clone(),
    };
    let wanted_sessions: BTreeMap<SessionId, BTreeSet<SessionId>> = match want {
        Some(want) => want.sessions.clone(),
        None => current_sessions.clone(),
    };
    if let Some(want) = want {
        let expected_sessions_match = want
            .sessions
            .iter()
            .all(|(id, set)| current_sessions.get(id) == Some(set));
        let no_new_deletes = reselected
            .deletes
            .iter()
            .all(|delete| want.sessions.contains_key(&delete.id));
        if want.diagnostics != present
            || want.worktrees != selected_worktrees
            || want.pinned != selected_pinned
            || !expected_sessions_match
            || !no_new_deletes
        {
            return Err(stale_selection());
        }
    }
    let kept: Vec<OldFile> = logs
        .into_iter()
        .chain(crashes)
        .filter(|file| wanted_diagnostics.contains(&file.path.display().to_string()))
        .collect();
    let removed = super::remove_diagnostics(&kept);
    freed += removed.freed;
    failures.extend(
        removed
            .failures
            .into_iter()
            .map(|(path, message)| (path, ErrorCode::IoFailed, message)),
    );
    planned
        .removals
        .retain(|removal| wanted_worktrees.contains(&removal.dir.display().to_string()));
    let removed_worktrees = worktrees::remove_planned(home, &mut planned, force, &mut |_| {});
    freed += removed_worktrees.freed;
    failures.extend(removed_worktrees.failures);
    pinned_plan
        .removals
        .retain(|removal| wanted_pinned.contains(&removal.hash));
    let removed_pinned = pinned::remove_planned(home, &pinned_plan, clock, &mut |_| {});
    freed += removed_pinned.freed;
    failures.extend(removed_pinned.failures);
    // The preflight above guarantees every wanted session still maps to
    // its previewed set. A root that is now refused does not reach the
    // callback; the refusal below reports it. Each remaining delete carries
    // its cascade set as `expect`; an empty set deletes unconstrained.
    // Listed bytes are read before each delete, so a removed session
    // counts exactly the bytes its set held.
    let refused_roots: BTreeSet<SessionId> = reselected
        .refused
        .iter()
        .map(|refused| refused.root.clone())
        .collect();
    let mut deletes: Vec<sessions::Delete> = Vec::with_capacity(wanted_sessions.len());
    for (id, set) in &wanted_sessions {
        if refused_roots.contains(id) {
            continue;
        }
        deletes.push(sessions::Delete {
            id: id.clone(),
            cascade: !set.is_empty(),
        });
    }
    let listed: BTreeMap<&SessionId, u64> = deletes
        .iter()
        .map(|one| {
            // The set names its root too, so the root is counted once.
            let mut members: BTreeSet<&SessionId> = BTreeSet::new();
            if let Some(set) = wanted_sessions.get(&one.id) {
                members.extend(set.iter());
            }
            members.insert(&one.id);
            let bytes = members
                .into_iter()
                .filter_map(|member| log::find_logged_session(home, member))
                .map(|(_, dir)| log::session_bytes(&dir))
                .sum();
            (&one.id, bytes)
        })
        .collect();
    let results = super::delete_sessions(&deletes, &wanted_sessions, delete);
    for (one, result) in deletes.iter().zip(results) {
        match result {
            Ok(()) => {
                freed += listed.get(&one.id).copied().unwrap_or(0);
            }
            Err(failure) => {
                failures.push((one.id.as_str().to_owned(), failure.code, failure.message));
            }
        }
    }
    failures.extend(reselected.refused.iter().map(|refused| {
        (
            format!("session {}", refused.root.as_str()),
            ErrorCode::SessionHeld,
            "its cascade set is held by another process.".to_owned(),
        )
    }));
    Ok(HubPruneRemoved {
        freed,
        failures,
        total: wanted_diagnostics.len()
            + wanted_worktrees.len()
            + wanted_pinned.len()
            + deletes.len()
            + reselected.refused.len(),
    })
}
