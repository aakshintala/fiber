//! The `--resume` selector (`docs/invocation.md`, "Lifecycle"): a full
//! session id or any prefix of one that is unique among the project's
//! sessions.

use std::path::{Path, PathBuf};

use contract::SessionId;
use contract::events::Event;

use crate::{EVENTS, Error, candidate_sessions_dirs};

/// The session used most recently in `sessions`
/// (`docs/invocation.md`, "Commands and flags"): the one whose log's
/// last line is newest, live or exited alike, never an archived one
/// (`docs/invocation.md`, "Archiving"). A directory counts only
/// when [`resolve`] would accept it, and never when its first line names
/// a parent: a delegate resumes only through its parent
/// (`docs/delegates.md`), which the hub refuses to resume. `in_project`
/// receives the worktree's recorded repository when `session_started`
/// records one, else the workspace. Activity is
/// the `ts` of the log's last complete line; when that line does not
/// parse, or holds no numeric `ts`, the first line's `ts` stands in, so
/// a session is never skipped for a corrupt tail. Ties go to the greater
/// id. A missing `sessions` directory holds no candidate.
pub fn most_recent(sessions: &Path, in_project: &dyn Fn(&str) -> bool) -> Option<SessionId> {
    let entries = std::fs::read_dir(sessions).ok()?;
    entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = SessionId::parse(&name.to_string_lossy()).ok()?;
            let opening = opening(&entry.path(), in_project)?;
            if opening.parent.is_some() {
                return None;
            }
            if crate::is_archived(&entry.path()) {
                return None;
            }
            let activity = crate::last_ts(&entry.path()).unwrap_or(opening.ts);
            Some((activity, id))
        })
        .max()
        .map(|(_, id)| id)
}

/// The most recent accepted session across a fixed set of derived session
/// directories. No other project directory is enumerated.
pub fn most_recent_in(
    sessions: &[PathBuf],
    in_project: &dyn Fn(&str) -> bool,
) -> Option<SessionId> {
    sessions
        .iter()
        .filter_map(|sessions| {
            let id = most_recent(sessions, in_project)?;
            let dir = crate::SessionDir::new(sessions, &id);
            Some((crate::activity_ts(dir.path())?, id))
        })
        .max()
        .map(|(_, id)| id)
}

/// Resolves `selector` to the session it names in `sessions`: a name that
/// equals it, or the one name it prefixes. A directory is a session only
/// when its first complete line is `session_started` (`docs/events.md`,
/// "The session directory") and `in_project` accepts the worktree's
/// recorded repository when one is recorded, else that line's workspace, so a crash between `Log::create` and the first write leaves
/// nothing to resolve, and a slug shared by two workspaces (`docs/state.md`,
/// "Projects") never reaches another project's sessions. A missing, torn,
/// empty or unparseable first line is not a session, without failing the
/// lookup. The selector is only compared with names listed in `sessions`,
/// never joined into a path, so nothing outside `sessions` is read or
/// returned, whatever the selector holds. An empty selector would prefix
/// every name, so it matches nothing. A delegate is not matched: a
/// selector naming only one is [`Error::Delegate`].
pub fn resolve(
    sessions: &Path,
    selector: &str,
    in_project: &dyn Fn(&str) -> bool,
) -> Result<SessionId, Error> {
    select(sessions, selector, in_project, &|_| false)
}

/// As [`resolve`], for `sessions export` and `sessions delete`
/// (`docs/invocation.md`, "Lifecycle"): a delegate whose parent has no
/// directory in any project of `home` is matched like any other session.
pub fn resolve_removable(
    home: &Path,
    sessions: &Path,
    selector: &str,
    in_project: &dyn Fn(&str) -> bool,
) -> Result<SessionId, Error> {
    select(sessions, selector, in_project, &|parent| {
        parent_gone(home, parent)
    })
}

/// Whether no project of `home` holds a directory for `parent`. A directory
/// counts whether or not its log can be read. Only a confirmed absence is
/// gone: a lookup that fails for any other reason leaves the parent existing,
/// so nothing is deleted on a guess.
fn parent_gone(home: &Path, parent: &str) -> bool {
    SessionId::parse(parent)
        .ok()
        .is_none_or(|id| crate::read::ProjectDirs::read(home).lacks_session_dir(&id))
}

fn select(
    sessions: &Path,
    selector: &str,
    in_project: &dyn Fn(&str) -> bool,
    orphaned: &dyn Fn(&str) -> bool,
) -> Result<SessionId, Error> {
    if selector.is_empty() {
        return Err(Error::SelectorNotFound(selector.to_owned()));
    }
    let mut names: Vec<String> = Vec::new();
    let mut delegates: Vec<(String, String)> = Vec::new();
    let entries = match std::fs::read_dir(sessions) {
        Ok(entries) => entries,
        Err(_) => return Err(Error::SelectorNotFound(selector.to_owned())),
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if SessionId::parse(&name).is_err() {
            continue;
        }
        if entry.file_type().map(|k| k.is_dir()).unwrap_or(false)
            && entry.path().join(EVENTS).is_file()
            && let Some(opening) = opening(&entry.path(), in_project)
        {
            match opening.parent {
                Some(parent) if !orphaned(&parent) => delegates.push((name, parent)),
                _ => names.push(name),
            }
        }
    }
    if names.iter().any(|name| name == selector) {
        return SessionId::parse(selector)
            .map_err(|_| Error::SelectorNotFound(selector.to_owned()));
    }
    let mut matches: Vec<String> = names
        .into_iter()
        .filter(|name| name.starts_with(selector))
        .collect();
    matches.sort();
    match matches.len() {
        1 => SessionId::parse(&matches.remove(0))
            .map_err(|_| Error::SelectorNotFound(selector.to_owned())),
        0 => {
            delegates.retain(|(id, _)| id.starts_with(selector));
            match delegates.pop() {
                Some((id, parent)) if delegates.is_empty() => Err(Error::Delegate { id, parent }),
                _ => Err(Error::SelectorNotFound(selector.to_owned())),
            }
        }
        _ => Err(Error::Ambiguous {
            selector: selector.to_owned(),
            matches,
        }),
    }
}

/// Words a selector that matched nothing in `project`'s directories: when
/// it names one session of another project, the error says where that is.
/// Any other `error`, and a selector matching none or several elsewhere, is
/// returned as it came. The other projects are read only to word the error
/// (`docs/state.md`, "Projects"); nothing acts on what is found.
pub fn explain_missing(
    home: &Path,
    project: &Path,
    selector: &str,
    in_project: &dyn Fn(&str) -> bool,
    error: Error,
) -> Error {
    explain(home, project, selector, in_project, error, &|_| false)
}

/// As [`explain_missing`], for [`resolve_removable`]: a delegate whose
/// parent is gone is located like any other session.
pub fn explain_missing_removable(
    home: &Path,
    project: &Path,
    selector: &str,
    in_project: &dyn Fn(&str) -> bool,
    error: Error,
) -> Error {
    explain(home, project, selector, in_project, error, &|parent| {
        parent_gone(home, parent)
    })
}

fn explain(
    home: &Path,
    project: &Path,
    selector: &str,
    in_project: &dyn Fn(&str) -> bool,
    error: Error,
    orphaned: &dyn Fn(&str) -> bool,
) -> Error {
    if !matches!(error, Error::SelectorNotFound(_)) || selector.is_empty() {
        return error;
    }
    let [legacy, keyed] = candidate_sessions_dirs(home, project);
    let mut found: Vec<(String, Opening)> = Vec::new();
    for started in crate::started_sessions(home) {
        let sessions = started.dir.parent();
        if sessions == Some(keyed.as_path()) || !started.id.as_str().starts_with(selector) {
            continue;
        }
        // The legacy directory can be shared with another project.
        let here = |recorded: &str| sessions == Some(legacy.as_path()) && in_project(recorded);
        if let Some(opening) = opening(&started.dir, &|recorded| !here(recorded)) {
            found.push((started.id.as_str().to_owned(), opening));
        }
    }
    let (Some((id, opening)), true) = (found.pop(), found.is_empty()) else {
        return error;
    };
    if let Some(parent) = opening.parent
        && !orphaned(&parent)
    {
        return Error::Delegate { id, parent };
    }
    // A repository is recorded as git's common directory.
    let mut dir = PathBuf::from(opening.identity);
    if dir.ends_with(".git") {
        dir.pop();
    }
    let selector = selector.to_owned();
    if dir.is_dir() {
        Error::OtherProject { selector, dir }
    } else {
        Error::ProjectGone { selector, dir }
    }
}

/// The `ts` of the log's last complete line, or the opening line's `ts`
/// when the last line has no numeric timestamp.
pub fn activity_ts(dir: &Path) -> Option<u64> {
    crate::last_ts(dir).or_else(|| opening_ts(dir))
}

/// The `ts` of `dir`'s first complete line, when it is `session_started`.
/// `None` for an empty log, a torn first line, or a first line that does
/// not parse or is not `session_started`. Unlike [`most_recent`]'s opening
/// read, no project or delegate check applies: the hub's `sessions`
/// answer lists whatever `recent` lists.
pub fn opening_ts(dir: &Path) -> Option<u64> {
    let mut lines = crate::lines(dir).ok()?;
    let first = lines.next()?;
    let line = first.ok()?;
    match Event::from_envelope(&line) {
        Ok(Some(Event::SessionStarted(_))) => Some(line.ts),
        _ => None,
    }
}

/// What `dir`'s first complete line says, when it holds one of this
/// project's sessions: its `ts`, its identity, and the parent it names, which
/// makes the session a delegate (`docs/delegates.md`). `None` when it
/// holds none: an empty log, a torn first line, a first line that does
/// not parse or is not `session_started`, or a workspace `in_project`
/// refuses.
struct Opening {
    /// The first line's `ts`.
    ts: u64,
    /// The worktree repository, else the workspace.
    identity: String,
    /// The parent session the first line names.
    parent: Option<String>,
}

/// The identity a first line records: its worktree repository when one is
/// recorded, else its workspace. Neither field recorded means no identity.
pub(crate) fn recorded_identity<'a>(
    workspace: Option<&'a str>,
    repository: Option<&'a str>,
) -> Option<&'a str> {
    repository.or(workspace)
}

fn opening(dir: &Path, in_project: &dyn Fn(&str) -> bool) -> Option<Opening> {
    let mut lines = crate::lines(dir).ok()?;
    let first = lines.next()?;
    let line = first.ok()?;
    match Event::from_envelope(&line) {
        Ok(Some(Event::SessionStarted(started))) => {
            let recorded = recorded_identity(
                Some(&started.workspace),
                started
                    .worktree
                    .as_ref()
                    .and_then(|worktree| worktree.repository.as_deref()),
            )?;
            if in_project(recorded) {
                Some(Opening {
                    ts: line.ts,
                    identity: recorded.to_owned(),
                    parent: started.parent.map(|parent| parent.session_id.0),
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "test helpers; a failure is the test's"
    )]

    use std::fs;

    use serde_json::json;

    use super::*;

    #[test]
    fn missing_selector_error_names_selector_not_storage_path() {
        let temp = fakes::TempDir::new("log-missing-selector");
        let sessions = temp.path().join("private-sessions");
        let error = resolve(&sessions, "s_nonesuch", &|_| true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("s_nonesuch"), "{error}");
        assert!(!error.contains("private-sessions"), "{error}");
    }

    #[test]
    fn selectors_exclude_delegates_and_name_their_parent() {
        let temp = fakes::TempDir::new("log-selector-delegate");
        let sessions = temp.path().join("sessions");
        let parent = "s_77ceec1a9c3f6d4a";
        let child = "s_77ceec1a9c3f6d4b";
        let sibling = "s_77ceec1a9c3f6d4c";
        for (id, delegated) in [(parent, false), (child, true), (sibling, true)] {
            let dir = sessions.join(id);
            fs::create_dir_all(&dir).unwrap();
            let mut line: serde_json::Value = serde_json::from_str(&started_line(1)).unwrap();
            if delegated {
                line["payload"]["parent"] = json!({"session_id": parent, "delegate_id": "j_1"});
            }
            fs::write(dir.join(EVENTS), format!("{line}\n")).unwrap();
        }
        assert_eq!(
            resolve(&sessions, "s_77", &|_| true).unwrap().as_str(),
            parent
        );
        let error = resolve(&sessions, child, &|_| true)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("delegate") && error.contains(parent),
            "{error}"
        );
        // A parent whose log is gone still exists, even to export and delete.
        fs::remove_file(sessions.join(parent).join(EVENTS)).unwrap();
        let home = temp.path();
        let stored = home.join("projects/elsewhere/sessions").join(parent);
        fs::create_dir_all(&stored).unwrap();
        assert!(matches!(
            resolve_removable(home, &sessions, child, &|_| true),
            Err(Error::Delegate { .. })
        ));
        fs::remove_dir(&stored).unwrap();
        // A project that cannot be searched may hold the parent. A link to
        // itself fails the lookup even for root.
        let looped = home.join("projects/looped");
        std::os::unix::fs::symlink(&looped, &looped).unwrap();
        assert!(matches!(
            resolve_removable(home, &sessions, child, &|_| true),
            Err(Error::Delegate { .. })
        ));
        fs::remove_file(&looped).unwrap();
        // Nor is it gone when `projects/` itself cannot be listed.
        let unlisted = temp.path().join("unlisted");
        fs::create_dir(&unlisted).unwrap();
        std::os::unix::fs::symlink(unlisted.join("projects"), unlisted.join("projects")).unwrap();
        assert!(matches!(
            resolve_removable(&unlisted, &sessions, child, &|_| true),
            Err(Error::Delegate { .. })
        ));
        assert_eq!(
            resolve_removable(home, &sessions, child, &|_| true)
                .unwrap()
                .as_str(),
            child
        );
        // Two delegates and nothing else name no one parent.
        fs::remove_dir_all(sessions.join(parent)).unwrap();
        assert!(matches!(
            resolve(&sessions, "s_77", &|_| true),
            Err(Error::SelectorNotFound(_))
        ));
    }

    #[test]
    fn missing_selector_reports_other_project_and_gone_directory() {
        let home = fakes::TempDir::new("log-selector-project");
        let workspace = home.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let sessions = home.path().join("projects/other/sessions");
        let dir = sessions.join("s_77ceec1a9c3f6d4a");
        fs::create_dir_all(&dir).unwrap();
        let mut line: serde_json::Value = serde_json::from_str(&started_line(1)).unwrap();
        line["payload"]["workspace"] = json!(workspace);
        fs::write(dir.join(EVENTS), format!("{line}\n")).unwrap();
        // A session the selector does not prefix, from a different workspace.
        let unrelated = sessions.join("s_39b419fc71916d56");
        fs::create_dir_all(&unrelated).unwrap();
        fs::write(unrelated.join(EVENTS), started_line(1)).unwrap();
        // `in_project` speaks only for this project's shared directory, so
        // accepting the workspace does not hide another directory's session.
        let explain_error = |error| {
            explain_missing(
                home.path(),
                Path::new("/here"),
                "s_77ceec1a",
                &|_| true,
                error,
            )
            .to_string()
        };
        let explain = || explain_error(Error::SelectorNotFound("s_77ceec1a".to_owned()));
        let ambiguous = Error::Ambiguous {
            selector: "s_77ceec1a".to_owned(),
            matches: Vec::new(),
        };
        let expected = ambiguous.to_string();
        assert_eq!(explain_error(ambiguous), expected);
        let error = explain();
        assert!(
            error.contains(&workspace.display().to_string()) && error.contains("run"),
            "{error}"
        );
        fs::remove_dir(&workspace).unwrap();
        let error = explain();
        assert!(
            error.contains("gone") && error.contains("Home") && error.contains("deleted"),
            "{error}"
        );
        // A delegate elsewhere is named by its parent until the parent is gone.
        let child = "s_5e1ec7ed00000001";
        line["payload"]["parent"] =
            json!({"session_id": "s_77ceec1a9c3f6d4a", "delegate_id": "j_1"});
        let delegate = home.path().join("projects/third/sessions").join(child);
        fs::create_dir_all(&delegate).unwrap();
        fs::write(delegate.join(EVENTS), format!("{line}\n")).unwrap();
        let explain_removable = || {
            explain_missing_removable(
                home.path(),
                Path::new("/here"),
                child,
                &|_| true,
                Error::SelectorNotFound(child.to_owned()),
            )
        };
        assert!(matches!(explain_removable(), Error::Delegate { .. }));
        fs::remove_dir_all(
            home.path()
                .join("projects/other/sessions/s_77ceec1a9c3f6d4a"),
        )
        .unwrap();
        let error = explain_removable();
        assert!(
            matches!(
                error,
                Error::OtherProject { .. } | Error::ProjectGone { .. }
            ),
            "{error}"
        );
    }

    fn started_line(ts: u64) -> String {
        let line = json!({
            "kind": "session_started", "seq": 0, "session_id": "s_77ceec1a9c3f6d4a",
            "ts": ts, "schema_version": 1,
            "payload": {"workspace": "/w",
                "variables": {"path": "", "names": [], "source": "login_shell"}},
        });
        format!("{line}\n")
    }

    fn other_line(ts: u64) -> String {
        let line = json!({
            "kind": "session_status", "session_id": "s_77ceec1a9c3f6d4a",
            "ts": ts, "schema_version": 1, "payload": {},
        });
        format!("{line}\n")
    }

    #[test]
    fn most_recent_in_selects_latest_activity_across_candidates() {
        let home = fakes::TempDir::new("log-most-recent-candidates");
        let candidates = crate::candidate_sessions_dirs(home.path(), Path::new("/w"));
        for sessions in &candidates {
            fs::create_dir_all(sessions).unwrap();
        }
        let write = |sessions: &Path, id: &str, last_ts: u64| {
            let dir = sessions.join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join(EVENTS),
                format!("{}{}", started_line(1), other_line(last_ts)),
            )
            .unwrap();
        };
        write(&candidates[0], "s_6b3ee9020c3b816b", 10);
        write(&candidates[1], "s_39b419fc71916d56", 20);
        let predicate = |_: &str| true;

        assert_eq!(
            most_recent_in(&candidates, &predicate),
            Some(SessionId::parse("s_39b419fc71916d56").expect("canonical session ID"))
        );
    }

    #[test]
    fn opening_ts_reads_the_first_lines_ts_when_it_opens_a_session() {
        let home = fakes::TempDir::new("log-opening-ts");
        let dir = home.path().join("session");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("events.jsonl"),
            format!("{}{}", started_line(7), other_line(9)),
        )
        .unwrap();
        assert_eq!(opening_ts(&dir), Some(7));
    }

    #[test]
    fn opening_ts_is_none_without_a_session_started_first_line() {
        let home = fakes::TempDir::new("log-opening-none");
        let dir = home.path().join("session");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("events.jsonl"), other_line(9)).unwrap();
        assert_eq!(opening_ts(&dir), None);
    }

    #[test]
    fn opening_ts_is_none_for_a_missing_or_torn_log() {
        let home = fakes::TempDir::new("log-opening-torn");
        let dir = home.path().join("session");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(opening_ts(&dir), None);
        fs::write(dir.join("events.jsonl"), "{\"kind\": \"sess").unwrap();
        assert_eq!(opening_ts(&dir), None);
    }
}
