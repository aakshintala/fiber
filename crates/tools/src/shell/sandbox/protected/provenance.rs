//! Linux write provenance for protected paths. Landlock prevents namespace
//! changes outside these folders, but does not prevent truncate or chmod.

use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
use super::baseline;
use super::baseline::{Entry, EntryKind, WritableFolder};

/// Adds the exact grants before spawn, under the same lock as restoration.
/// A legacy baseline stays legacy, including when an older Fiber joins it.
#[cfg(target_os = "linux")]
pub(crate) fn record(path: &Path, folders: &[PathBuf]) -> io::Result<()> {
    let lock = baseline::open_lock(&path.with_file_name("baseline.lock"))?;
    lock.lock()?;
    let mut recorded = baseline::read_baseline(path)?;
    if let Some(held) = &mut recorded.writable_folders {
        for folder in folders {
            let folder = WritableFolder(folder.clone());
            if !held.contains(&folder) {
                held.push(folder);
            }
        }
        baseline::write_with_folders(path, &recorded.entries, recorded.writable_folders)?;
    }
    Ok(())
}

/// Missing provenance, and every macOS baseline, retain full restoration.
pub(super) fn covers(folders: Option<&[WritableFolder]>, path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(folders) = folders {
        let Some(resolved) = resolve_parent(path) else {
            return true;
        };
        return folders.iter().any(|folder| resolved.starts_with(&folder.0));
    }
    let _ = (folders, path);
    true
}

/// Resolves the deepest existing ancestor without following the leaf: a
/// protected symlink is itself an entry, not a grant to its target. Missing
/// parents still need coverage when restoration has to recreate them.
#[cfg(any(target_os = "linux", test))]
fn resolve_parent(path: &Path) -> Option<PathBuf> {
    let mut parent = path.parent()?;
    let mut suffix = vec![path.file_name()?.to_os_string()];
    loop {
        match std::fs::canonicalize(parent) {
            Ok(mut resolved) => {
                for part in suffix.iter().rev() {
                    resolved.push(part);
                }
                return Some(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                suffix.push(parent.file_name()?.to_os_string());
                parent = parent.parent()?;
            }
            Err(_) => return None,
        }
    }
}

/// A removed registration cannot have been removed through a grant to its
/// checkout or admin directory: removing the admin needs its parent writable.
/// Use recorded pointer bytes, never a possibly repointed live pointer.
pub(super) fn removed_worktrees(
    entries: &[Entry],
    common: &Path,
    folders: Option<&[WritableFolder]>,
) -> Vec<PathBuf> {
    let registry = common.join("worktrees");
    if covers(folders, &registry) {
        return Vec::new();
    }
    let mut removed = Vec::new();
    for entry in entries {
        let EntryKind::File { bytes, .. } = &entry.kind else {
            continue;
        };
        if entry.path.file_name().is_none_or(|name| name != ".git") {
            continue;
        }
        let Some(root) = entry.path.parent() else {
            continue;
        };
        let Some(pointer) = bytes.strip_prefix(b"gitdir: ") else {
            continue;
        };
        let line = pointer
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        let line = line.trim_ascii();
        let declared = PathBuf::from(std::ffi::OsString::from_vec(line.to_vec()));
        #[cfg(target_os = "linux")]
        let Some(admin) = resolve_parent(&root.join(declared)) else {
            continue;
        };
        #[cfg(not(target_os = "linux"))]
        let admin = super::super::rooted_path(&root.join(declared));
        if admin.parent() == Some(registry.as_path())
            && std::fs::symlink_metadata(&admin)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            removed.push(root.to_path_buf());
            removed.push(admin);
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::resolve_parent;

    #[test]
    fn missing_parents_keep_the_resolved_ancestor() {
        let root = fakes::TempDir::new("fiber-provenance-missing");
        let real = root.path().join("real");
        std::fs::create_dir(&real).expect("real directory");
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).expect("directory alias");
        let expected = std::fs::canonicalize(&real)
            .expect("resolved directory")
            .join("missing/inner/file");

        assert_eq!(
            resolve_parent(&alias.join("missing/inner/file")),
            Some(expected),
            "missing protected parents must still be mapped to their writable grant"
        );
    }

    #[test]
    fn a_non_directory_parent_keeps_full_protection() {
        let root = fakes::TempDir::new("fiber-provenance-notdir");
        std::fs::write(root.path().join("file"), b"not a directory").expect("file");

        assert_eq!(
            resolve_parent(&root.path().join("file/inner/protected")),
            None,
            "an unexpected resolution error must not classify protected data as outside"
        );
    }
}
