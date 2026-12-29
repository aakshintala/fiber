//! The registry step of a confined call's end (`docs/sandbox.md`,
//! "Protected paths"): a worktree or submodule registered while the call ran
//! is not in the baseline, so the compare cannot restore it. This step finds
//! each registration the baseline does not hold, proves it is a real
//! registration of that checkout in both directions, and rolls it back: the
//! admin or module directory, the checkout's `.git` pointer and its
//! `.fiber/`. The checkout's files stay. It runs after the compare restored
//! every recorded path, under the baseline lock, and never writes the
//! baseline.
//!
//! A dead call has no end to roll its registration back, and a registration a
//! person made after the session died looks the same on disk, so startup and
//! `begin` never delete one: they move it aside. The registration's admin or
//! module directory is renamed into `<git common dir>/fiber-quarantine/<stamp>/`
//! (keeping `worktrees/<name>` or `modules/<path>`) and the checkout's `.git`
//! pointer is renamed beside itself to `.git.fiber-quarantined-<stamp>`. Both
//! are renames inside one directory tree, so no move crosses a filesystem and
//! no copy exists. Git no longer sees the checkout; renaming both entries back
//! restores it. The checkout's own files, `.fiber/` included, are not touched.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use super::baseline::{self, Baseline, Entry, Identity, StatePaths, WritableFolder};
use super::provenance;
use super::restore;
use super::{Report, RestoreFailure};
use contract::shapes::QUARANTINE_MARK;

/// The failure label of a registry that could not be discovered.
const REGISTRY_LABEL: &str = "the worktree and submodule registry";

/// The directory of the git common directory that holds one stamp directory
/// per recovery that moved a registration aside.
const QUARANTINE_DIR: &str = "fiber-quarantine";

/// The prefix of a pointer's new name; the recovery's stamp follows it.
const POINTER_PREFIX: &str = ".git.fiber-quarantined-";

/// What the registry step does to a registration the entries do not hold.
#[derive(Clone, Copy)]
enum Disposal {
    /// A live call's own registration has no ambiguity: delete it.
    Remove,
    /// A dead call's registration cannot be told from a person's: move it
    /// aside, into the directory named for `stamp`.
    Quarantine { stamp: u64 },
}

/// Compares and restores `entries`, then rolls back the registrations they do
/// not hold. A compare that failed to restore a path returns alone: with a
/// recorded pointer unrestored, rediscovery would be unsound.
pub(crate) fn restore_entries(held: &Baseline, dir: &StatePaths, workspace: &Path) -> Report {
    settle_entries(held, dir, workspace, Disposal::Remove)
}

/// `restore_entries`, but a registration the entries do not hold is moved
/// aside, never removed: its admin or module directory to
/// `<git common dir>/fiber-quarantine/<stamp>/` and its `.git` pointer
/// renamed in place to `.git.fiber-quarantined-<stamp>`.
pub(crate) fn quarantine_entries(
    held: &Baseline,
    dir: &StatePaths,
    workspace: &Path,
    stamp: u64,
) -> Report {
    settle_entries(held, dir, workspace, Disposal::Quarantine { stamp })
}

fn settle_entries(
    held: &Baseline,
    dir: &StatePaths,
    workspace: &Path,
    disposal: Disposal,
) -> Report {
    let mut report = restore::compare_restore_baseline(held, &dir.identity.path);
    if report.failed.is_empty() {
        merge(
            &mut report,
            reconcile(
                workspace,
                &dir.identity,
                &held.entries,
                disposal,
                held.writable_folders.as_deref(),
            ),
        );
    }
    report
}

/// Compares and restores the baseline file, then rolls back the registrations
/// it does not hold. No baseline file records nothing, so nothing is new.
pub(crate) fn restore_report(dir: &StatePaths, workspace: &Path) -> Result<Report, std::io::Error> {
    settle_report(dir, workspace, Disposal::Remove)
}

/// `restore_report`, with the move of `quarantine_entries`.
pub(crate) fn quarantine_report(
    dir: &StatePaths,
    workspace: &Path,
    stamp: u64,
) -> Result<Report, std::io::Error> {
    settle_report(dir, workspace, Disposal::Quarantine { stamp })
}

fn settle_report(
    dir: &StatePaths,
    workspace: &Path,
    disposal: Disposal,
) -> Result<Report, std::io::Error> {
    let mut report = restore::compare_restore_report(dir)?;
    if report.failed.is_empty()
        && let Ok(baseline) = baseline::read_baseline(&dir.baseline)
    {
        merge(
            &mut report,
            reconcile(
                workspace,
                &dir.identity,
                &baseline.entries,
                disposal,
                baseline.writable_folders.as_deref(),
            ),
        );
    }
    Ok(report)
}

/// The protected paths of a worktree Fiber itself just made at `root`: the
/// ones a snapshot would record for it, so the baseline holds the worktree and
/// the end of an active call keeps it. The worktree is proved a real
/// registration in both directions first. Outside a repository there is none.
pub(crate) fn approved_entries(
    workspace: &Path,
    found: &Identity,
    root: &Path,
) -> Result<Vec<Entry>, String> {
    if !found.in_repository {
        return Ok(Vec::new());
    }
    let discovered = baseline::discover_present(workspace, found)?;
    let wanted = baseline::canonical(root)
        .ok_or_else(|| format!("{} could not be resolved", root.display()))?;
    let listed = discovered
        .worktrees
        .iter()
        .find(|tree| !tree.main && baseline::canonical(&tree.root).as_deref() == Some(&wanted))
        .ok_or_else(|| format!("git does not list {} as a worktree", root.display()))?;
    let pointer = listed.root.join(".git");
    let text = regular_pointer(&pointer)?
        .ok_or_else(|| format!("{} does not exist", pointer.display()))?;
    let admin = verify_worktree(&pointer, &text, &found.path)?;
    [
        pointer,
        admin.join("commondir"),
        admin.join("config.worktree"),
        listed.root.join(".fiber"),
    ]
    .iter()
    .map(|path| baseline::snapshot_entry(path, &baseline::display(&discovered.main_root, path)))
    .collect()
}

/// Adds `step` to `into`, naming a restored path once. `into` holds no failure
/// here: both callers merge only after a compare that failed nothing.
fn merge(into: &mut Report, step: Report) {
    for label in step.restored {
        if !into.restored.contains(&label) {
            into.restored.push(label);
        }
    }
    into.failed.extend(step.failed);
}

/// One registration the baseline does not hold: the checkout's root and the
/// `.git` pointer in it.
struct Candidate {
    root: PathBuf,
    pointer: PathBuf,
    submodule: bool,
}

/// Rolls back every registration of `workspace`'s project that `entries` do
/// not hold, or moves it aside under `Disposal::Quarantine`. Outside a
/// repository it does nothing. A discovery that fails touches nothing, and a
/// candidate that does not verify is a failure, never a removal or a move.
fn reconcile(
    workspace: &Path,
    found: &Identity,
    entries: &[Entry],
    disposal: Disposal,
    folders: Option<&[WritableFolder]>,
) -> Report {
    let mut report = Report {
        restored: Vec::new(),
        failed: Vec::new(),
    };
    if !found.in_repository {
        return report;
    }
    let discovered = match baseline::discover_present(workspace, found) {
        Ok(discovered) => discovered,
        Err(message) => {
            report.failed.push(RestoreFailure {
                path: REGISTRY_LABEL.to_owned(),
                message,
            });
            return report;
        }
    };
    let recorded: BTreeSet<&Path> = entries.iter().map(|entry| Path::new(&entry.path)).collect();
    let mut candidates = Vec::new();
    for worktree in discovered.worktrees.iter().filter(|tree| !tree.main) {
        let pointer = worktree.root.join(".git");
        if !recorded.contains(pointer.as_path()) {
            candidates.push(Candidate {
                root: worktree.root.clone(),
                pointer,
                submodule: false,
            });
        }
    }
    for metadata in &discovered.git_metadata {
        let is_pointer = metadata.path.file_name().is_some_and(|name| name == ".git");
        if let (true, Some(root)) = (is_pointer, metadata.path.parent())
            && !recorded.contains(metadata.path.as_path())
        {
            candidates.push(Candidate {
                root: root.to_path_buf(),
                pointer: metadata.path.clone(),
                submodule: true,
            });
        }
    }
    let workspace = baseline::canonical(workspace).unwrap_or_else(|| workspace.to_path_buf());
    // Made when the first candidate verifies, so a dead call that registered
    // nothing leaves no directory; its outcome is kept for every candidate.
    let mut stamp_dir: Option<Result<PathBuf, String>> = None;
    for candidate in candidates {
        // The call's own checkout is never rolled back from under it.
        if baseline::canonical(&candidate.root).is_some_and(|root| workspace.starts_with(root)) {
            continue;
        }
        let shown = shown(&discovered.main_root, &candidate.root);
        let verified = verify(&candidate, &found.path);
        if let Ok(Some(paths)) = &verified
            && paths
                .first()
                .is_some_and(|admin| !provenance::covers(folders, admin))
        {
            continue;
        }
        match (verified, disposal) {
            (Ok(None), _) => {}
            (Ok(Some(paths)), Disposal::Remove) => {
                roll_back(&discovered.main_root, &candidate, &paths, &mut report);
            }
            (Ok(Some(paths)), Disposal::Quarantine { stamp }) => {
                let common = baseline::canonical(&found.path).unwrap_or_else(|| found.path.clone());
                let stamp_dir = stamp_dir
                    .get_or_insert_with(|| make_stamp_dir(&common, stamp))
                    .clone();
                move_aside(
                    &discovered.main_root,
                    &candidate,
                    &paths,
                    &Move {
                        common: &common,
                        stamp_dir,
                        stamp,
                    },
                    &mut report,
                );
            }
            (Err(message), disposal) => report.failed.push(RestoreFailure {
                path: shown,
                message: format!(
                    "{}: {message}",
                    match disposal {
                        Disposal::Remove => "not removed",
                        Disposal::Quarantine { .. } => "not moved",
                    }
                ),
            }),
        }
    }
    report
}

/// What `move_aside` needs beyond the candidate: the canonical common
/// directory, the stamp directory (or why it could not be made) and the stamp.
struct Move<'a> {
    common: &'a Path,
    stamp_dir: Result<PathBuf, String>,
    stamp: u64,
}

/// Makes `<common>/fiber-quarantine/<stamp>`. The stamp directory is made
/// with `create_dir`, so one that exists is an error: a recovery never reuses
/// or overwrites an earlier one.
fn make_stamp_dir(common: &Path, stamp: u64) -> Result<PathBuf, String> {
    let parent = common.join(QUARANTINE_DIR);
    std::fs::create_dir_all(&parent)
        .map_err(|error| format!("{} could not be made: {error}", parent.display()))?;
    let dir = parent.join(stamp.to_string());
    std::fs::create_dir(&dir)
        .map_err(|error| format!("{} could not be made: {error}", dir.display()))?;
    Ok(dir)
}

/// Where the admin or module directory `admin` goes: `<stamp_dir>/<admin
/// relative to common>`. The relative path must begin with `worktrees` or
/// `modules`, so no destination can leave the stamp directory.
pub(crate) fn admin_destination(
    common: &Path,
    stamp_dir: &Path,
    admin: &Path,
) -> Result<PathBuf, String> {
    let outside = || {
        format!(
            "{} is not inside {} or {}",
            admin.display(),
            common.join("worktrees").display(),
            common.join("modules").display()
        )
    };
    let relative = admin.strip_prefix(common).map_err(|_| outside())?;
    let mut parts = relative.components();
    match parts.next() {
        Some(Component::Normal(first)) if first == "worktrees" || first == "modules" => {}
        _ => return Err(outside()),
    }
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(outside());
    }
    Ok(stamp_dir.join(relative))
}

/// The pointer's new name, beside it.
fn pointer_destination(pointer: &Path, stamp: u64) -> PathBuf {
    pointer.with_file_name(format!("{POINTER_PREFIX}{stamp}"))
}

/// Fails when `destination` exists: a rename onto an existing path would
/// replace it. A destination that cannot be looked at (permission, a file in
/// the path) fails the rename that follows, so only a hit needs reporting.
fn vacant(destination: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(destination) {
        Ok(_) => Err(format!("{} already exists", destination.display())),
        Err(_) => Ok(()),
    }
}

/// Renames the admin or module directory (`paths[0]`) into the stamp
/// directory, then the pointer (`paths[1]`) beside itself, one `restored`
/// label each; `.fiber/` stays. Nothing is deleted or overwritten. When the
/// pointer cannot move, the first rename is undone and one `failed` entry
/// names the pointer; a failure of the first rename names the admin
/// directory and leaves both where they were.
fn move_aside(
    main_root: &Path,
    candidate: &Candidate,
    paths: &[PathBuf],
    moving: &Move<'_>,
    report: &mut Report,
) {
    let (Some(admin), Some(pointer)) = (paths.first(), paths.get(1)) else {
        return;
    };
    let fail = |report: &mut Report, path: &Path, message: String| {
        report.failed.push(RestoreFailure {
            path: shown(main_root, path),
            message: format!("not moved: {message}"),
        });
    };
    let stamp_dir = match &moving.stamp_dir {
        Ok(dir) => dir,
        Err(message) => return fail(report, admin, message.clone()),
    };
    let admin_to = match admin_destination(moving.common, stamp_dir, admin) {
        Ok(to) => to,
        Err(message) => return fail(report, admin, message),
    };
    let moved_admin = vacant(&admin_to)
        .and_then(|()| match admin_to.parent() {
            Some(parent) => std::fs::create_dir_all(parent)
                .map_err(|error| format!("{} could not be made: {error}", parent.display())),
            None => Ok(()),
        })
        .and_then(|()| {
            std::fs::rename(admin, &admin_to)
                .map_err(|error| format!("{} could not be moved: {error}", admin.display()))
        });
    if let Err(message) = moved_admin {
        return fail(report, admin, message);
    }
    let pointer_to = pointer_destination(pointer, moving.stamp);
    let moved_pointer = vacant(&pointer_to).and_then(|()| {
        std::fs::rename(pointer, &pointer_to)
            .map_err(|error| format!("{} could not be moved: {error}", pointer.display()))
    });
    if let Err(message) = moved_pointer {
        let undone = std::fs::rename(&admin_to, admin);
        let message = match undone {
            Ok(()) => message,
            Err(error) => format!(
                "{message}; {} could not be moved back from {}: {error}",
                admin.display(),
                admin_to.display()
            ),
        };
        return fail(report, pointer, message);
    }
    for (from, to) in [(admin, &admin_to), (pointer, &pointer_to)] {
        report.restored.push(format!(
            "{}{QUARANTINE_MARK}{}; the files in {} remain)",
            baseline::display(main_root, from),
            to.display(),
            baseline::display(main_root, &candidate.root)
        ));
    }
}

/// Removes `paths` in order, one `restored` label each. The first removal
/// that fails is one `failed` entry and stops the rest, so a half-removed
/// registration leaves a stale pointer rather than a prunable one.
fn roll_back(main_root: &Path, candidate: &Candidate, paths: &[PathBuf], report: &mut Report) {
    for path in paths {
        match restore::remove_any(path) {
            Ok(()) => report.restored.push(format!(
                "{} (removed; the files in {} remain)",
                shown(main_root, path),
                shown(main_root, &candidate.root)
            )),
            Err(message) => {
                report.failed.push(RestoreFailure {
                    path: shown(main_root, path),
                    message,
                });
                return;
            }
        }
    }
}

/// The report name of `path`, with no comma: the notice joins names with
/// `", "`, so a comma inside a path would read as two paths.
fn shown(main_root: &Path, path: &Path) -> String {
    baseline::display(main_root, path).replace(',', ";")
}

/// Proves `candidate` is a registration of its checkout in both directions
/// and returns the paths to remove, in the order to remove them: the admin or
/// module directory first, then the pointer, then `.fiber/` when present.
/// `Ok(None)` is nothing to roll back: the checkout or its pointer is gone.
///
/// debt: a stale `.git` file outside the call's grants, naming an admin
/// directory the call then recreates with a matching `gitdir`, passes both
/// directions; removal is limited to that root's `.git` and `.fiber/`, and
/// the call needed write access to the registry to forge it. Upgrade when
/// the end of a call can learn the call's grants.
fn verify(candidate: &Candidate, common: &Path) -> Result<Option<Vec<PathBuf>>, String> {
    let Some(pointer) = regular_pointer(&candidate.pointer)? else {
        return Ok(None);
    };
    let registry = if candidate.submodule {
        verify_module(&candidate.root, &candidate.pointer, &pointer)?
    } else {
        verify_worktree(&candidate.pointer, &pointer, common)?
    };
    let mut paths = vec![registry, candidate.pointer.clone()];
    let fiber = candidate.root.join(".fiber");
    if std::fs::symlink_metadata(&fiber).is_ok() {
        paths.push(fiber);
    }
    Ok(Some(paths))
}

/// The text of a checkout's `.git` pointer file. A missing pointer is `None`;
/// a pointer that is not a regular file is an error.
pub(crate) fn regular_pointer(pointer: &Path) -> Result<Option<String>, String> {
    let metadata = match std::fs::symlink_metadata(pointer) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{} could not be read: {error}", pointer.display())),
    };
    if !metadata.file_type().is_file() {
        return Err(format!(
            "{} is not a regular Git pointer file",
            pointer.display()
        ));
    }
    super::super::read_capped(pointer)
        .map(Some)
        .map_err(|error| format!("{} could not be read: {error}", pointer.display()))
}

/// The directory a pointer's `gitdir:` line names, as the pointer spells it.
fn declared_dir(pointer: &Path, text: &str) -> Result<PathBuf, String> {
    let declared = text
        .strip_prefix("gitdir: ")
        .and_then(|rest| rest.lines().next())
        .map(str::trim)
        .filter(|declared| !declared.is_empty())
        .ok_or_else(|| format!("{} is not a Git pointer", pointer.display()))?;
    Ok(pointer.parent().unwrap_or(pointer).join(declared))
}

/// The canonical form of a real directory (never a symlink) a pointer names.
fn real_dir(declared: &Path) -> Result<PathBuf, String> {
    let metadata = std::fs::symlink_metadata(declared)
        .map_err(|error| format!("{} could not be read: {error}", declared.display()))?;
    if !metadata.file_type().is_dir() {
        return Err(format!("{} is not a directory", declared.display()));
    }
    std::fs::canonicalize(declared)
        .map_err(|error| format!("{} could not be resolved: {error}", declared.display()))
}

/// A worktree: `<root>/.git` names an admin directory that is a direct child
/// of `<common>/worktrees`, and that directory's `gitdir` names `<root>/.git`.
fn verify_worktree(pointer: &Path, text: &str, common: &Path) -> Result<PathBuf, String> {
    let admin = real_dir(&declared_dir(pointer, text)?)?;
    let worktrees = std::fs::canonicalize(common.join("worktrees")).map_err(|error| {
        format!(
            "{} could not be resolved: {error}",
            common.join("worktrees").display()
        )
    })?;
    if admin.parent() != Some(worktrees.as_path()) {
        return Err(format!(
            "{} is not a direct child of {}",
            admin.display(),
            worktrees.display()
        ));
    }
    let back = admin.join("gitdir");
    let back_text = regular_text(&back)?;
    let named = back_text.lines().next().unwrap_or_default().trim();
    if named.is_empty()
        || super::super::rooted_path(&admin.join(named)) != super::super::rooted_path(pointer)
    {
        return Err(format!(
            "{} does not name {}",
            back.display(),
            pointer.display()
        ));
    }
    Ok(admin)
}

/// A submodule: `<sub>/.git` names a real module directory, which discovery
/// already proved lies inside `<common>/modules`, and that module's
/// `core.worktree` names `<sub>`. Git writes no `gitdir` file in a module
/// directory, so `core.worktree` is the back-direction.
fn verify_module(root: &Path, pointer: &Path, text: &str) -> Result<PathBuf, String> {
    let module = real_dir(&declared_dir(pointer, text)?)?;
    let config = module.join("config");
    let mut command = support::git::command("git");
    command
        .arg("config")
        .arg("--file")
        .arg(&config)
        .args(["--get", "core.worktree"]);
    let out = support::git::output(&mut command)
        .map_err(|error| format!("{} could not be read: {error}", config.display()))?;
    if !out.status.success() {
        return Err(format!("{} sets no core.worktree", config.display()));
    }
    let value = out
        .stdout
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let named = module
        .join(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(value.to_vec()));
    if super::super::rooted_path(&named) != super::super::rooted_path(root) {
        return Err(format!(
            "{} names {}, not {}",
            config.display(),
            named.display(),
            root.display()
        ));
    }
    Ok(module)
}

/// The text of a regular file, never a symlink.
fn regular_text(path: &Path) -> Result<String, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    super::super::read_capped(path)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))
}
