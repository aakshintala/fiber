//! Compare and restore baseline entries (`docs/sandbox.md`, "Protected
//! paths"). One recursive reconciler restores file, directory, symlink and
//! missing entries; the top-level wrapper opens the entry's parent, creating
//! what is missing, and records the report. Every name below the parent is
//! read, written, listed and removed through an open directory descriptor,
//! so a path a call swaps while the restore runs cannot redirect it. File
//! comparison never follows symlinks.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read as _};
use std::os::fd::{AsFd as _, BorrowedFd};
use std::path::Path;

use super::baseline::{Entry, EntryKind, StatePaths, read_baseline};
use super::pinned::{
    NameKind, Site, gap, kind_at, list, make_dir_at, make_symlink_at, mode_of, open_dir_at,
    open_file_at, open_parent, read_link_at, remove_at, replace_file_at, set_mode,
};
use super::{Report, RestoreFailure};

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;

/// Compares every protected path against the baseline, restores any
/// difference and reports it. A missing baseline records nothing, so a
/// recovery with no baseline restores nothing. A baseline for another
/// project identity is an error and remains untouched. A failed entry is
/// reported with its cause and never as restored.
pub(crate) fn compare_restore_report(dir: &StatePaths) -> Result<Report, std::io::Error> {
    let baseline = match read_baseline(&dir.baseline) {
        Ok(baseline) => baseline,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Report {
                restored: Vec::new(),
                failed: Vec::new(),
            });
        }
        Err(error) => return Err(error),
    };
    if !super::baseline::belongs_to_project(&baseline.entries, &dir.identity_marker) {
        // A colliding project key can name this directory too. Do not treat
        // the other identity's baseline as empty: recovery would then delete
        // the only copy of its pending restore.
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the protected-path baseline belongs to another project identity",
        ));
    }
    Ok(compare_restore_entries(&baseline.entries))
}

/// Compares a supplied baseline, allowing an approved write to finish safely
/// when its new entries are held in memory after a failed persistence.
pub(crate) fn compare_restore_entries(entries: &[Entry]) -> Report {
    let mut report = Report {
        restored: Vec::new(),
        failed: Vec::new(),
    };
    for entry in entries {
        if let Err(source) = reconcile(entry, &mut report) {
            report.failed.push(RestoreFailure {
                path: entry.display.clone(),
                message: source,
            });
        }
    }
    report
}

/// Compares one top-level entry and restores it when it differs. The entry's
/// parent is opened once, creating the ancestors a file or directory needs,
/// and everything below it is reached through that descriptor, so a name a
/// call swaps for a link while the restore runs is never followed. Returns
/// the cause when the compare or the restore fails.
pub(crate) fn reconcile(entry: &Entry, report: &mut Report) -> Result<(), String> {
    let path = entry.path.as_path();
    let create = matches!(entry.kind, EntryKind::File { .. } | EntryKind::Dir { .. });
    let (parent, name) = match open_parent(path, create) {
        Ok(opened) => opened,
        Err(error)
            if matches!(entry.kind, EntryKind::Missing)
                && error.kind() == io::ErrorKind::NotFound =>
        {
            return Ok(());
        }
        Err(error) => return Err(error.to_string()),
    };
    if reconcile_at(parent.as_fd(), &name, path, &entry.kind)? {
        report.restored.push(entry.display.clone());
    }
    Ok(())
}

/// Compares one recorded kind against the name in `parent` and restores it
/// when it differs. Returns whether the name changed. `path` is only for
/// messages. A symlink to a file with matching bytes is a changed symlink,
/// never an unchanged file: the file case checks the entry type without
/// following links.
fn reconcile_at(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    path: &Path,
    kind: &EntryKind,
) -> Result<bool, String> {
    match kind {
        EntryKind::File { mode, bytes } => {
            // A symlink, a directory or a missing name is never an unchanged
            // file: it falls through to the restore below. A read failure on
            // a regular file is a failed compare, never a mismatch: the
            // caller reports it with the path instead of restoring over an
            // unreadable file.
            if kind_at(parent, name).is_ok_and(|found| found == NameKind::File) {
                gap::reach(Site::RestoreCompare, path);
                let compared = |source: io::Error| {
                    format!("{} could not be compared: {source}", path.display())
                };
                let mut file = open_file_at(parent, name).map_err(compared)?;
                let mut current = Vec::new();
                file.read_to_end(&mut current).map_err(compared)?;
                let recorded = mode & 0o7777;
                if current == *bytes && mode_of(file.as_fd()).is_ok_and(|held| held == recorded) {
                    return Ok(false);
                }
            }
            replace_file_at(parent, name, bytes, *mode).map_err(|source| source.to_string())?;
            Ok(true)
        }
        EntryKind::Dir { mode, children } => {
            let mut changed = false;
            let dir = if kind_at(parent, name).is_ok_and(|found| found == NameKind::Dir) {
                open_dir_at(parent, name, Some(*mode)).map_err(|source| source.to_string())?
            } else {
                remove_at(parent, name).map_err(|source| source.to_string())?;
                make_dir_at(parent, name).map_err(|source| source.to_string())?;
                changed = true;
                open_dir_at(parent, name, Some(*mode)).map_err(|source| source.to_string())?
            };
            gap::reach(Site::RestoreMode, path);
            set_mode(dir.as_fd(), *mode).map_err(|source| source.to_string())?;
            if mode_of(dir.as_fd()).map_or(true, |held| held != mode & 0o7777) {
                changed = true;
            }
            reconcile_children(dir.as_fd(), path, children, &mut changed)?;
            Ok(changed)
        }
        EntryKind::Symlink { target } => {
            // Bytes, not `Path` equality: that compares components, so `a/`
            // and `./a` would pass for `a`.
            let same =
                read_link_at(parent, name).is_ok_and(|current| current == target.as_os_str());
            if same {
                return Ok(false);
            }
            gap::reach(Site::RestoreSymlink, path);
            remove_at(parent, name).map_err(|source| source.to_string())?;
            make_symlink_at(parent, name, target.as_os_str())
                .map_err(|source| source.to_string())?;
            Ok(true)
        }
        EntryKind::Missing => {
            if kind_at(parent, name).is_err() {
                return Ok(false);
            }
            remove_at(parent, name).map_err(|source| source.to_string())?;
            Ok(true)
        }
    }
}

/// Reconciles a recorded directory's children: restores each recorded
/// child, and removes every current entry the baseline never recorded, so
/// a rename, a new file or a new directory entry cannot escape detection.
fn reconcile_children(
    dir: BorrowedFd<'_>,
    dir_path: &Path,
    children: &BTreeMap<OsString, EntryKind>,
    changed: &mut bool,
) -> Result<(), String> {
    for (name, kind) in children {
        if reconcile_at(dir, name, &dir_path.join(name), kind)? {
            *changed = true;
        }
    }
    for name in list(dir).map_err(|source| source.to_string())? {
        if !children.contains_key(&name) {
            remove_at(dir, &name).map_err(|source| source.to_string())?;
            *changed = true;
        }
    }
    Ok(())
}

/// Removes whatever `path` holds: a file or symlink, or a directory tree.
/// Absent is already removed.
#[cfg(any(target_os = "linux", test))]
pub(super) fn remove_any(path: &Path) -> Result<(), String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    if meta.file_type().is_dir() {
        std::fs::remove_dir_all(path).map_err(|source| source.to_string())
    } else {
        std::fs::remove_file(path).map_err(|source| source.to_string())
    }
}
