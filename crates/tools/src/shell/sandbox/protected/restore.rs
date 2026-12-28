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

use super::baseline::{Baseline, Entry, EntryKind, StatePaths, WritableFolder, read_baseline};
use super::pinned::{
    NameKind, Site, gap, kind_at, list, make_dir_at, make_symlink_at, mode_of, open_dir_at,
    open_file_at, open_parent, read_link_at, remove_at, replace_file_at, set_mode,
};
use super::provenance;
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
    #[cfg(target_os = "linux")]
    let common = dir.identity.path.as_path();
    // Only Linux uses write provenance; other platforms restore every entry.
    #[cfg(not(target_os = "linux"))]
    let common = Path::new("/");
    Ok(compare_restore_baseline(&baseline, common))
}

/// Compares a supplied baseline, allowing an approved write to finish safely
/// when its new entries are held in memory after a failed persistence.
#[cfg(any(not(target_os = "linux"), test))]
pub(crate) fn compare_restore_entries(entries: &[Entry]) -> Report {
    compare_restore_scoped(entries, None, Path::new("/"))
}

/// Pending approved writes carry the contents and provenance together, even
/// if a persistence failure has invalidated their on-disk baseline.
pub(crate) fn compare_restore_baseline(held: &Baseline, common: &Path) -> Report {
    compare_restore_scoped(&held.entries, held.writable_folders.as_deref(), common)
}

fn compare_restore_scoped(
    entries: &[Entry],
    folders: Option<&[WritableFolder]>,
    common: &Path,
) -> Report {
    let removed = provenance::removed_worktrees(entries, common, folders);
    let mut report = Report {
        restored: Vec::new(),
        failed: Vec::new(),
    };
    for entry in entries {
        if removed.iter().any(|root| entry.path.starts_with(root)) {
            continue;
        }
        if let Err(source) = reconcile(entry, &mut report, folders) {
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
fn reconcile(
    entry: &Entry,
    report: &mut Report,
    folders: Option<&[WritableFolder]>,
) -> Result<(), String> {
    let path = entry.path.as_path();
    let writable = provenance::covers(folders, path);
    let create = writable && matches!(entry.kind, EntryKind::File { .. } | EntryKind::Dir { .. });
    let (parent, name) = match open_parent(path, create) {
        Ok(opened) => opened,
        Err(error)
            if (!writable || matches!(entry.kind, EntryKind::Missing))
                && error.kind() == io::ErrorKind::NotFound =>
        {
            return Ok(());
        }
        Err(error) => return Err(error.to_string()),
    };
    if reconcile_at(parent.as_fd(), &name, path, &entry.kind, folders)? {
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
    folders: Option<&[WritableFolder]>,
) -> Result<bool, String> {
    let writable = provenance::covers(folders, path);
    match kind {
        EntryKind::File { mode, bytes } => {
            // A symlink, a directory or a missing name is never an unchanged
            // file: it falls through to the restore below. A read failure on
            // a regular file is a failed compare, never a mismatch: the
            // caller reports it with the path instead of restoring over an
            // unreadable file.
            if kind_at(parent, name).is_ok_and(|found| found == NameKind::File) {
                if !writable {
                    let stat =
                        rustix::fs::statat(parent, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                            .map_err(|source| source.to_string())?;
                    if u64::from(stat.st_mode) & 0o7777 != u64::from(*mode) & 0o7777 {
                        replace_file_at(parent, name, bytes, *mode)
                            .map_err(|source| source.to_string())?;
                        return Ok(true);
                    }
                }
                gap::reach(Site::RestoreCompare, path);
                let compared = |source: io::Error| {
                    format!("{} could not be compared: {source}", path.display())
                };
                let mut file = open_file_at(parent, name).map_err(compared)?;
                let mut current = Vec::new();
                file.read_to_end(&mut current).map_err(compared)?;
                let recorded = mode & 0o7777;
                let held = mode_of(file.as_fd()).map_err(compared)?;
                if current == *bytes && held == recorded {
                    return Ok(false);
                }
                if !writable && held == recorded && !could_truncate(bytes, &current) {
                    return Ok(false);
                }
            } else if !writable {
                return Ok(false);
            }
            replace_file_at(parent, name, bytes, *mode).map_err(|source| source.to_string())?;
            Ok(true)
        }
        EntryKind::Dir { mode, children } => {
            let mut changed = false;
            let dir = if kind_at(parent, name).is_ok_and(|found| found == NameKind::Dir) {
                open_dir_at(parent, name, Some(*mode)).map_err(|source| source.to_string())?
            } else if !writable {
                return Ok(false);
            } else {
                remove_at(parent, name).map_err(|source| source.to_string())?;
                make_dir_at(parent, name).map_err(|source| source.to_string())?;
                changed = true;
                open_dir_at(parent, name, Some(*mode)).map_err(|source| source.to_string())?
            };
            gap::reach(Site::RestoreMode, path);
            let held = mode_of(dir.as_fd()).map_err(|source| source.to_string())?;
            if held != mode & 0o7777 {
                set_mode(dir.as_fd(), *mode).map_err(|source| source.to_string())?;
                changed = true;
            }
            reconcile_children(dir.as_fd(), path, children, &mut changed, folders)?;
            Ok(changed)
        }
        EntryKind::Symlink { target } => {
            if !writable {
                return Ok(false);
            }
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
            if !writable || kind_at(parent, name).is_err() {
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
    folders: Option<&[WritableFolder]>,
) -> Result<(), String> {
    for (name, kind) in children {
        if reconcile_at(dir, name, &dir_path.join(name), kind, folders)? {
            *changed = true;
        }
    }
    for name in list(dir).map_err(|source| source.to_string())? {
        if !children.contains_key(&name) && provenance::covers(folders, &dir_path.join(&name)) {
            remove_at(dir, &name).map_err(|source| source.to_string())?;
            *changed = true;
        }
    }
    Ok(())
}

/// A truncate can retain a prefix, then extend it with zeros. It cannot
/// introduce any other bytes. Equal bytes need no content restoration.
fn could_truncate(recorded: &[u8], current: &[u8]) -> bool {
    let shared = recorded
        .iter()
        .zip(current)
        .take_while(|(a, b)| a == b)
        .count();
    recorded != current && current.iter().skip(shared).all(|byte| *byte == 0)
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
