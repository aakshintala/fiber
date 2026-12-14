//! Which sessions prune deletes (Ruling 6): the scope filter, the graph,
//! cycles and selection, all over `log::started_sessions`.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use contract::SessionId;
use contract::clock::wall_ms;

/// A session prune will delete, with the hub call that deletes it.
pub(crate) struct Delete {
    /// The session to send.
    pub(crate) id: SessionId,
    /// Whether to send `cascade: true`.
    pub(crate) cascade: bool,
}

/// A session row prune prints.
pub(crate) enum SessionRow {
    /// An old exited session to delete.
    Deletable {
        /// The session.
        id: SessionId,
        /// Whole days old, floored.
        age_days: u64,
        /// Logical bytes.
        bytes: u64,
        /// The session's directory.
        dir: PathBuf,
        /// The index into the deletes that removes it.
        delete: usize,
    },
    /// An old session kept because a session it is not deleting points at it.
    Blocked {
        /// The session.
        id: SessionId,
        /// Whole days old, floored.
        age_days: u64,
        /// `D(s)` minus `C`, sorted.
        blockers: Vec<SessionId>,
    },
    /// A session skipped with the cycle it sits in or under.
    Cycle {
        /// The session.
        id: SessionId,
        /// Whole days old, floored.
        age_days: u64,
        /// The cyclic sessions in its closure, sorted.
        members: Vec<SessionId>,
    },
    /// A session whose last line does not read.
    Unreadable {
        /// The session.
        id: SessionId,
    },
    /// A dependent cascade deletes with its root.
    Continues {
        /// The session.
        id: SessionId,
        /// Whole days old, floored; `None` when its last line does not
        /// read, which never blocks the root's cascade delete.
        age_days: Option<u64>,
        /// Logical bytes.
        bytes: u64,
        /// The session's directory.
        dir: PathBuf,
        /// The session it directly continues.
        parent: SessionId,
        /// The index into the deletes that removes it.
        delete: usize,
    },
    /// A member of a cascade set that was refused because a lock could not be
    /// taken for one of its members.
    Refused {
        /// The session.
        id: SessionId,
        /// Whole days old, floored; `None` when the member's last line does not read.
        age_days: Option<u64>,
    },
}

/// What prune deletes and lists on the session side.
pub(crate) struct Selected {
    /// The session rows, sessions by id.
    pub(crate) rows: Vec<SessionRow>,
    /// The hub calls, in send order.
    pub(crate) deletes: Vec<Delete>,
    /// Cascade sets refused because a member's lock could not be taken.
    pub(crate) refused: Vec<RefusedSet>,
}

/// A cascade root and the complete set of its members, including itself.
pub(crate) struct RefusedSet {
    /// The root that would have been sent with `cascade: true`.
    pub(crate) root: SessionId,
    /// The full cascade set, including `root`.
    pub(crate) members: BTreeSet<SessionId>,
}

/// An old exited in-scope session with its age and size.
struct Candidate {
    id: SessionId,
    dir: PathBuf,
    age_days: u64,
    bytes: u64,
}

/// The workspace form of [`select_scoped`], kept for the module's tests:
/// it scopes to its project, as it always has.
#[cfg(test)]
pub(crate) fn select(
    home: &Path,
    all: &[log::Started],
    workspace: &Path,
    older_than: Option<Duration>,
    cascade: bool,
    now: SystemTime,
) -> Selected {
    select_scoped(
        home,
        all,
        super::Scope::Project(workspace),
        older_than,
        cascade,
        now,
    )
}

/// Selects the sessions to delete: the scope filter, then Ruling 6 over
/// `log::started_sessions`. Without `older_than` no session is deleted
/// and no session is listed.
pub(crate) fn select_scoped(
    home: &Path,
    all: &[log::Started],
    scope: super::Scope<'_>,
    older_than: Option<Duration>,
    cascade: bool,
    now: SystemTime,
) -> Selected {
    let Some(older_than) = older_than else {
        return Selected {
            rows: Vec::new(),
            deletes: Vec::new(),
            refused: Vec::new(),
        };
    };
    let mut by_id: HashMap<SessionId, (PathBuf, Option<SessionId>)> = HashMap::new();
    for started in all {
        by_id
            .entry(started.id.clone())
            .or_insert((started.dir.clone(), started.forked_from.clone()));
    }
    let children = log::Children::of(all);
    let dependents_of = |id: &SessionId| children.dependents(id);
    let cyclic: BTreeSet<SessionId> = children.cyclic().into_iter().collect();
    let project = match scope {
        super::Scope::Project(workspace) => Some(worktree::resolve_project(workspace)),
        super::Scope::HubWide => None,
    };
    let sessions_dirs = project
        .as_ref()
        .map(|resolved| log::candidate_sessions_dirs(home, &resolved.path))
        .unwrap_or_default();
    let mut memo: HashMap<String, bool> = HashMap::new();
    let now_ms = wall_ms(now);
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut unreadable: Vec<SessionId> = Vec::new();
    let mut in_scope = |dir: &Path, workspace: &Option<String>| -> bool {
        let Some(resolved) = project.as_ref() else {
            return true;
        };
        if resolved.in_repository {
            if !sessions_dirs
                .iter()
                .any(|sessions| dir.parent() == Some(sessions.as_path()))
            {
                return false;
            }
            let Some(work) = workspace else {
                return true;
            };
            if !Path::new(work).exists() {
                return true;
            }
            *memo
                .entry(work.clone())
                .or_insert_with(|| worktree::project(Path::new(work)) == resolved.path)
        } else {
            true
        }
    };
    for started in all {
        if !in_scope(&started.dir, &started.workspace) {
            continue;
        }
        if started.workspace.is_none() {
            continue;
        }
        let Ok(hold) = log::try_hold(&started.dir) else {
            continue;
        };
        let exited = matches!(hold, log::Hold::Held(_));
        drop(hold);
        if !exited {
            continue;
        }
        let Some(ts) = log::last_ts(&started.dir) else {
            unreadable.push(started.id.clone());
            continue;
        };
        let diff = now_ms.saturating_sub(ts);
        if Duration::from_millis(diff) <= older_than {
            continue;
        }
        candidates.push(Candidate {
            id: started.id.clone(),
            dir: started.dir.clone(),
            age_days: diff / (24 * 60 * 60 * 1000),
            bytes: log::session_bytes(&started.dir),
        });
    }
    candidates.sort_by(|a, b| a.id.cmp(&b.id));
    unreadable.sort();
    let in_c: BTreeSet<SessionId> = candidates.iter().map(|c| c.id.clone()).collect();
    let depend_sets: HashMap<SessionId, BTreeSet<SessionId>> = candidates
        .iter()
        .map(|c| {
            (
                c.id.clone(),
                dependents_of(&c.id).into_iter().collect::<BTreeSet<_>>(),
            )
        })
        .collect();
    let closure_has_cycle = |id: &SessionId| -> bool {
        if cyclic.contains(id) {
            return true;
        }
        depend_sets
            .get(id)
            .is_some_and(|set| set.iter().any(|d| cyclic.contains(d)))
    };
    let cycle_members = |id: &SessionId| -> Vec<SessionId> {
        let mut members: BTreeSet<SessionId> = BTreeSet::new();
        if cyclic.contains(id) {
            members.insert(id.clone());
        }
        if let Some(set) = depend_sets.get(id) {
            members.extend(set.iter().filter(|d| cyclic.contains(*d)).cloned());
        }
        members.into_iter().collect()
    };
    if cascade {
        select_cascade(
            &candidates,
            &depend_sets,
            &by_id,
            &unreadable,
            closure_has_cycle,
            cycle_members,
            now_ms,
        )
    } else {
        select_plain(
            &candidates,
            &in_c,
            &depend_sets,
            &unreadable,
            closure_has_cycle,
            cycle_members,
        )
    }
}

/// Selection without `--cascade`: `s` is deleted when `D(s)` is a subset of
/// `C`, sent without cascade ordered by `|D|` then id.
fn select_plain(
    candidates: &[Candidate],
    in_c: &BTreeSet<SessionId>,
    depend_sets: &HashMap<SessionId, BTreeSet<SessionId>>,
    unreadable: &[SessionId],
    closure_has_cycle: impl Fn(&SessionId) -> bool,
    cycle_members: impl Fn(&SessionId) -> Vec<SessionId>,
) -> Selected {
    let mut rows = Vec::new();
    let mut ordered: Vec<&Candidate> = Vec::new();
    for candidate in candidates {
        if closure_has_cycle(&candidate.id) {
            rows.push(SessionRow::Cycle {
                id: candidate.id.clone(),
                age_days: candidate.age_days,
                members: cycle_members(&candidate.id),
            });
            continue;
        }
        let empty = BTreeSet::new();
        let set = depend_sets.get(&candidate.id).unwrap_or(&empty);
        if set.iter().all(|d| in_c.contains(d)) {
            ordered.push(candidate);
        } else {
            let mut blockers: Vec<SessionId> =
                set.iter().filter(|d| !in_c.contains(*d)).cloned().collect();
            blockers.sort();
            rows.push(SessionRow::Blocked {
                id: candidate.id.clone(),
                age_days: candidate.age_days,
                blockers,
            });
        }
    }
    ordered.sort_by(|a, b| {
        let ka = depend_sets.get(&a.id).map(BTreeSet::len).unwrap_or(0);
        let kb = depend_sets.get(&b.id).map(BTreeSet::len).unwrap_or(0);
        ka.cmp(&kb).then(a.id.cmp(&b.id))
    });
    let mut deletes = Vec::new();
    for candidate in ordered {
        let delete = deletes.len();
        deletes.push(Delete {
            id: candidate.id.clone(),
            cascade: false,
        });
        rows.push(SessionRow::Deletable {
            id: candidate.id.clone(),
            age_days: candidate.age_days,
            bytes: candidate.bytes,
            dir: candidate.dir.clone(),
            delete,
        });
    }
    for id in unreadable {
        rows.push(SessionRow::Unreadable { id: id.clone() });
    }
    rows.sort_by(row_id_cmp);
    Selected {
        rows,
        deletes,
        refused: Vec::new(),
    }
}

/// Selection with `--cascade`: the roots get one `cascade` delete each,
/// and the rows list each root and every member of its `D`.
#[allow(
    clippy::too_many_arguments,
    reason = "one hand-off of the cascade selection: candidates, sets, lookups and rows"
)]
fn select_cascade(
    candidates: &[Candidate],
    depend_sets: &HashMap<SessionId, BTreeSet<SessionId>>,
    by_id: &HashMap<SessionId, (PathBuf, Option<SessionId>)>,
    unreadable: &[SessionId],
    closure_has_cycle: impl Fn(&SessionId) -> bool,
    cycle_members: impl Fn(&SessionId) -> Vec<SessionId>,
    now_ms: u64,
) -> Selected {
    let clean: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| !closure_has_cycle(&c.id))
        .collect();
    let mut roots: Vec<&Candidate> = clean
        .iter()
        .filter(|c| {
            !clean.iter().any(|t| {
                t.id != c.id
                    && depend_sets
                        .get(&t.id)
                        .is_some_and(|set| set.contains(&c.id))
            })
        })
        .cloned()
        .collect();
    roots.sort_by(|a, b| a.id.cmp(&b.id));
    let mut rows = Vec::new();
    let mut deletes = Vec::new();
    let mut refused = Vec::new();
    let mut listed: BTreeSet<SessionId> = BTreeSet::new();
    for root in &roots {
        let empty = BTreeSet::new();
        let set = depend_sets.get(&root.id).unwrap_or(&empty);
        let mut members = BTreeSet::from([root.id.clone()]);
        members.extend(set.iter().cloned());
        let mut can_delete = true;
        for member in &members {
            if let Some((dir, _)) = by_id.get(member) {
                match log::try_hold(dir) {
                    Ok(log::Hold::Held(hold)) => drop(hold),
                    Ok(log::Hold::Busy) | Err(_) => can_delete = false,
                }
            }
        }
        if !can_delete {
            refused.push(RefusedSet {
                root: root.id.clone(),
                members: members.clone(),
            });
            for id in members {
                if !listed.insert(id.clone()) {
                    continue;
                }
                let age_days = if id == root.id {
                    Some(root.age_days)
                } else {
                    by_id.get(&id).and_then(|(dir, _)| {
                        log::last_ts(dir)
                            .map(|ts| now_ms.saturating_sub(ts) / (24 * 60 * 60 * 1000))
                    })
                };
                rows.push(SessionRow::Refused { id, age_days });
            }
            continue;
        }
        let delete = deletes.len();
        deletes.push(Delete {
            id: root.id.clone(),
            cascade: true,
        });
        rows.push(SessionRow::Deletable {
            id: root.id.clone(),
            age_days: root.age_days,
            bytes: root.bytes,
            dir: root.dir.clone(),
            delete,
        });
        listed.insert(root.id.clone());
        for member in set {
            if !listed.insert(member.clone()) {
                continue;
            }
            let Some((dir, forked)) = by_id.get(member) else {
                continue;
            };
            let age_days =
                log::last_ts(dir).map(|ts| now_ms.saturating_sub(ts) / (24 * 60 * 60 * 1000));
            let parent = forked.clone().unwrap_or_else(|| root.id.clone());
            rows.push(SessionRow::Continues {
                id: member.clone(),
                age_days,
                bytes: log::session_bytes(dir),
                dir: dir.clone(),
                parent,
                delete,
            });
        }
    }
    for candidate in candidates {
        if closure_has_cycle(&candidate.id) {
            rows.push(SessionRow::Cycle {
                id: candidate.id.clone(),
                age_days: candidate.age_days,
                members: cycle_members(&candidate.id),
            });
        }
    }
    for id in unreadable {
        if listed.insert(id.clone()) {
            rows.push(SessionRow::Unreadable { id: id.clone() });
        }
    }
    rows.sort_by(row_id_cmp);
    Selected {
        rows,
        deletes,
        refused,
    }
}

/// Sorts session rows by id.
fn row_id_cmp(a: &SessionRow, b: &SessionRow) -> std::cmp::Ordering {
    row_id(a).cmp(row_id(b))
}

/// A session row's id.
fn row_id(row: &SessionRow) -> &str {
    match row {
        SessionRow::Deletable { id, .. }
        | SessionRow::Blocked { id, .. }
        | SessionRow::Cycle { id, .. }
        | SessionRow::Unreadable { id }
        | SessionRow::Continues { id, .. }
        | SessionRow::Refused { id, .. } => id.as_str(),
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
