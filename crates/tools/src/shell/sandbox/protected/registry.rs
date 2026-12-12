//! The registry step of a confined call's end (`docs/sandbox.md`,
//! "Protected paths"): a worktree or submodule registered while the call ran
//! is not in the baseline, so the compare cannot restore it. This step finds
//! each registration the baseline does not hold, proves it is a real
//! registration of that checkout in both directions, and rolls it back: the
//! admin or module directory, the checkout's `.git` pointer and its
//! `.fiber/`. The checkout's files stay. It runs after the compare restored
//! every recorded path, under the baseline lock, and never writes the
//! baseline.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::baseline::{self, Entry, Identity, StatePaths};
use super::restore;
use super::{Report, RestoreFailure};

/// The failure label of a registry that could not be discovered.
const REGISTRY_LABEL: &str = "the worktree and submodule registry";

/// Compares and restores `entries`, then rolls back the registrations they do
/// not hold. A compare that failed to restore a path returns alone: with a
/// recorded pointer unrestored, rediscovery would be unsound.
pub(crate) fn restore_entries(entries: &[Entry], dir: &StatePaths, workspace: &Path) -> Report {
    let mut report = restore::compare_restore_entries(entries);
    if report.failed.is_empty() {
        merge(&mut report, reconcile(workspace, &dir.identity, entries));
    }
    report
}

/// Compares and restores the baseline file, then rolls back the registrations
/// it does not hold. No baseline file records nothing, so nothing is new.
pub(crate) fn restore_report(dir: &StatePaths, workspace: &Path) -> Result<Report, std::io::Error> {
    let mut report = restore::compare_restore_report(dir)?;
    if report.failed.is_empty()
        && let Ok(baseline) = baseline::read_baseline(&dir.baseline)
    {
        merge(
            &mut report,
            reconcile(workspace, &dir.identity, &baseline.entries),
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

/// Adds `step` to `into`, naming a path once.
fn merge(into: &mut Report, step: Report) {
    for label in step.restored {
        if !into.restored.contains(&label) {
            into.restored.push(label);
        }
    }
    for failure in step.failed {
        if !into.failed.iter().any(|held| held.path == failure.path) {
            into.failed.push(failure);
        }
    }
}

/// One registration the baseline does not hold: the checkout's root and the
/// `.git` pointer in it.
struct Candidate {
    root: PathBuf,
    pointer: PathBuf,
    submodule: bool,
}

/// Rolls back every registration of `workspace`'s project that `entries` do
/// not hold. Outside a repository it does nothing. A discovery that fails
/// removes nothing, and a candidate that does not verify is a failure, never
/// a removal.
fn reconcile(workspace: &Path, found: &Identity, entries: &[Entry]) -> Report {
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
    for candidate in candidates {
        // The call's own checkout is never rolled back from under it.
        if baseline::canonical(&candidate.root).is_some_and(|root| workspace.starts_with(root)) {
            continue;
        }
        let shown = shown(&discovered.main_root, &candidate.root);
        match verify(&candidate, &found.path) {
            Ok(None) => {}
            Ok(Some(paths)) => roll_back(&discovered.main_root, &candidate, &paths, &mut report),
            Err(message) => report.failed.push(RestoreFailure {
                path: shown,
                message: format!("not removed: {message}"),
            }),
        }
    }
    report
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
