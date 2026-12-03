//! The protected-path baseline: identity, storage, locking and capture
//! (`docs/sandbox.md`, "Protected paths"). Fail closed when discovery or
//! capture is incomplete, so a confined call never runs unprotected.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The baseline file's format version. The format is private Fiber state,
/// never a wire format.
const BASELINE_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub(crate) struct Identity {
    /// The identity path.
    pub(crate) path: PathBuf,
    /// Whether `git rev-parse` found a repository.
    in_repository: bool,
}

/// Resolves the identity of `workspace` with one `git rev-parse`, through
/// the scrubbed git command, so the caller's environment cannot redirect
/// the discovery. Outside a repository the workspace itself is the
/// identity. When a `.git` entry is reachable from the workspace but git
/// cannot answer, the discovery is incomplete — the protected config may
/// itself be what broke git — so the lookup fails instead of leaving the
/// shared paths unprotected.
pub(crate) fn identity(workspace: &Path) -> Result<Identity, String> {
    let common = support::git::command("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output();
    match common {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            let raw = text.trim_end_matches('\n');
            let path = PathBuf::from(raw);
            Ok(Identity {
                path: path.canonicalize().unwrap_or(path),
                in_repository: true,
            })
        }
        Ok(out) => fallback_or_fail(workspace, &describe(&out.status, &out.stderr)),
        Err(source) => fallback_or_fail(workspace, &source.to_string()),
    }
}

/// The workspace itself when no `.git` entry is reachable from it, else
/// the git failure that leaves discovery incomplete.
fn fallback_or_fail(workspace: &Path, cause: &str) -> Result<Identity, String> {
    if has_git_entry(workspace) {
        return Err(format!(
            "the project identity of {} could not be read: {cause}",
            workspace.display()
        ));
    }
    Ok(Identity {
        path: workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf()),
        in_repository: false,
    })
}

/// Whether `workspace` or any ancestor holds a `.git` entry: a repository
/// git cannot see is broken discovery, never a plain directory.
fn has_git_entry(workspace: &Path) -> bool {
    let base = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    base.ancestors()
        .any(|ancestor| ancestor.join(".git").symlink_metadata().is_ok())
}

/// Why a git lookup failed: git's own diagnostic when it printed one, else
/// its exit status.
fn describe(status: &std::process::ExitStatus, stderr: &[u8]) -> String {
    let trimmed = String::from_utf8_lossy(stderr);
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        format!("git exited with {status}")
    } else {
        trimmed.to_owned()
    }
}

/// The project's state files under
/// `FIBER_HOME/projects/<key>/protected-paths/`: one JSON baseline, one
/// short baseline lock, and one active lock.
#[derive(Debug, Clone)]
pub(crate) struct StatePaths {
    /// The directory holding the three files.
    pub(crate) dir: PathBuf,
    /// The recorded baseline.
    pub(crate) baseline: PathBuf,
    /// The short exclusive lock around baseline reads and writes.
    pub(crate) baseline_lock: PathBuf,
    /// One shared hold per active call.
    pub(crate) active_lock: PathBuf,
    /// The identity marker records the project's exact identity.
    pub(crate) identity_marker: PathBuf,
    /// Resolved project identity, reused to snapshot without another git lookup.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) identity: Identity,
}

/// The state files for `workspace`'s project, under the config layout's
/// projects root (`docs/state.md`, "Projects"). The key names one file in
/// `projects/`; anything else fails closed before spawn.
pub(crate) fn state_paths(home: &Path, workspace: &Path) -> Result<StatePaths, String> {
    let identity = identity(workspace)?;
    // Match `log::project_key` without adding a dependency from tools to log.
    let key = config::ProjectKey::new(support::project_key::project_key(&identity.path))
        .map_err(|source| source.to_string())?;
    let identity_marker = if identity.in_repository {
        identity.path.join("config")
    } else {
        workspace.join(".fiber")
    };
    let dir = config::project_protected_paths_dir(home, &key);
    Ok(StatePaths {
        baseline: dir.join("baseline.json"),
        baseline_lock: dir.join("baseline.lock"),
        active_lock: dir.join("active.lock"),
        identity_marker,
        #[cfg(any(target_os = "linux", test))]
        identity,
        dir,
    })
}

/// One registered worktree: its root, and whether git lists it first.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
pub(crate) struct Worktree {
    /// The worktree's root.
    pub(crate) root: PathBuf,
    /// Listed first by `git worktree list`: the main checkout.
    pub(crate) main: bool,
}

/// Lists the main checkout and every registered worktree with one
/// `git worktree list --porcelain`. A repository git just proved through
/// `identity` is listed completely or not at all: a failure, or a listing
/// that names no checkout, fails instead of leaving registered checkouts
/// unprotected.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn enumerate(workspace: &Path) -> Result<Vec<Worktree>, String> {
    let out = support::git::command("git")
        .arg("-C")
        .arg(workspace)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .map_err(|source| {
            format!(
                "the worktrees of {} could not be listed: {source}",
                workspace.display()
            )
        })?;
    if !out.status.success() {
        return Err(format!(
            "the worktrees of {} could not be listed: {}",
            workspace.display(),
            describe(&out.status, &out.stderr)
        ));
    }
    parse_worktrees(workspace, &out.stdout)
}

/// Reads one `git worktree list --porcelain` output: each `worktree ` line
/// names a checkout, the first one the main checkout. A listing that names
/// none fails, so a repository git proved never snapshots a single
/// checkout as its whole project.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_worktrees(workspace: &Path, stdout: &[u8]) -> Result<Vec<Worktree>, String> {
    let mut worktrees = Vec::new();
    for line in String::from_utf8_lossy(stdout).lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            let root = PathBuf::from(path);
            let main = worktrees.is_empty();
            worktrees.push(Worktree { root, main });
        }
    }
    if worktrees.is_empty() {
        return Err(format!(
            "the worktrees of {} could not be listed: git listed none",
            workspace.display()
        ));
    }
    Ok(worktrees)
}

/// One protected path: where it is, how the report names it relative to
/// the project's main checkout, and what the baseline recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    /// The absolute path.
    pub(crate) path: String,
    /// The report name, relative to the owning worktree.
    pub(crate) display: String,
    /// What the baseline recorded.
    pub(crate) kind: EntryKind,
}

/// What one path held: file bytes losslessly as JSON byte values, distinct
/// file, directory, symlink and missing entries, with the permissions a
/// restore reapplies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum EntryKind {
    /// A regular file: its bytes and its permission bits.
    File {
        /// The Unix permission bits.
        mode: u32,
        /// The file's exact bytes.
        bytes: Vec<u8>,
    },
    /// A directory: its permission bits and its entries by file name.
    Dir {
        /// The Unix permission bits.
        mode: u32,
        /// The entries by file name.
        children: BTreeMap<String, EntryKind>,
    },
    /// A symlink: its target, exactly as `read_link` read it.
    Symlink {
        /// The link's target.
        target: String,
    },
    /// The path held nothing when the baseline was taken.
    Missing,
}

/// The baseline file: the recorded entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Baseline {
    /// The format version.
    pub(crate) version: u32,
    /// One entry per protected path.
    pub(crate) entries: Vec<Entry>,
}

/// Snapshots every protected path of `workspace`'s project: the shared
/// `.git/config` and hooks once, each worktree's `.git` pointer, `config.worktree`
/// and `.fiber/`, nested `.git` entries, and shared submodule config and hooks.
/// Worktree membership is captured here and never re-read while calls are
/// active. A protected entry that cannot be read or recorded fails closed with
/// its cause, and incomplete discovery fails the same way, so the call never
/// runs unprotected.
#[cfg(test)]
pub(crate) fn snapshot(workspace: &Path) -> Result<Vec<Entry>, String> {
    let found = identity(workspace)?;
    snapshot_with_identity(workspace, &found)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn snapshot_with_identity(
    workspace: &Path,
    found: &Identity,
) -> Result<Vec<Entry>, String> {
    let worktrees = if found.in_repository {
        enumerate(workspace)?
    } else {
        vec![Worktree {
            root: workspace.to_path_buf(),
            main: true,
        }]
    };
    let main_root = worktrees
        .iter()
        .find(|worktree| worktree.main)
        .map(|worktree| worktree.root.clone())
        .unwrap_or_else(|| workspace.to_path_buf());
    let mut entries = Vec::new();
    let mut recorded = BTreeSet::new();
    if found.in_repository {
        let common = &found.path;
        record(
            &mut entries,
            &mut recorded,
            &main_root,
            &common.join("config"),
        )?;
        record(
            &mut entries,
            &mut recorded,
            &main_root,
            &common.join("hooks"),
        )?;
        snapshot_module_dirs(
            &common.join("modules"),
            &main_root,
            &mut entries,
            &mut recorded,
        )?;
    }
    for worktree in &worktrees {
        let pointer = worktree.root.join(".git");
        // A directory `.git` on the main checkout is the shared directory
        // itself, whose objects, refs and logs stay writable for commits:
        // only the shared config and hooks above are recorded.
        let is_shared_dir = pointer.is_dir()
            && canonical(&pointer).is_some_and(|resolved| Some(resolved) == canonical(&found.path));
        if !is_shared_dir {
            record(&mut entries, &mut recorded, &main_root, &pointer)?;
            if pointer.is_file() {
                let text = super::super::read_capped(&pointer)
                    .map_err(|error| format!("cannot read {}: {error}", pointer.display()))?;
                if let Some(gitdir) = super::super::pointer_gitdir(&worktree.root, &text) {
                    record(
                        &mut entries,
                        &mut recorded,
                        &main_root,
                        &gitdir.join("commondir"),
                    )?;
                }
            }
        }
        let gitdir = if pointer.is_dir() {
            Some(pointer.clone())
        } else if pointer.is_file() {
            let text = super::super::read_capped(&pointer)
                .map_err(|error| format!("cannot read {}: {error}", pointer.display()))?;
            super::super::pointer_gitdir(&worktree.root, &text)
        } else {
            None
        };
        if let Some(gitdir) = gitdir {
            record(
                &mut entries,
                &mut recorded,
                &main_root,
                &gitdir.join("config.worktree"),
            )?;
        }
        let fiber = worktree.root.join(".fiber");
        record(&mut entries, &mut recorded, &main_root, &fiber)?;
        snapshot_nested_git_entries(
            &worktree.root,
            &worktree.root,
            &main_root,
            &mut entries,
            &mut recorded,
        )?;
    }
    Ok(entries)
}

/// Records a path once, preserving one restore operation per filesystem path.
#[cfg(any(target_os = "linux", test))]
fn record(
    entries: &mut Vec<Entry>,
    recorded: &mut BTreeSet<PathBuf>,
    root: &Path,
    path: &Path,
) -> Result<(), String> {
    if recorded.insert(path.to_path_buf()) {
        entries.push(snapshot_entry(path, &display(root, path))?);
    }
    Ok(())
}

/// Captures the config, hooks and optional worktree config for each Git
/// directory under the shared submodule metadata directory.
#[cfg(any(target_os = "linux", test))]
fn snapshot_module_dirs(
    dir: &Path,
    root: &Path,
    entries: &mut Vec<Entry>,
    recorded: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let listing = match std::fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{} could not be listed: {error}", dir.display())),
    };
    let mut directories = Vec::new();
    for item in listing {
        let item =
            item.map_err(|error| format!("{} could not be listed: {error}", dir.display()))?;
        let metadata = item
            .file_type()
            .map_err(|error| format!("{} could not be read: {error}", item.path().display()))?;
        if metadata.is_dir() {
            directories.push(item.path());
        }
    }
    for module in directories {
        if module.join("HEAD").is_file() {
            record(entries, recorded, root, &module.join("config"))?;
            record(entries, recorded, root, &module.join("hooks"))?;
            record(entries, recorded, root, &module.join("config.worktree"))?;
            snapshot_module_dirs(&module.join("modules"), root, entries, recorded)?;
        } else {
            snapshot_module_dirs(&module, root, entries, recorded)?;
        }
    }
    Ok(())
}

/// Finds nested repository `.git` entries without following symlinks or
/// descending into Git metadata and Fiber's own workspace state.
#[cfg(any(target_os = "linux", test))]
fn snapshot_nested_git_entries(
    dir: &Path,
    worktree: &Path,
    root: &Path,
    entries: &mut Vec<Entry>,
    recorded: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let listing = std::fs::read_dir(dir)
        .map_err(|error| format!("{} could not be listed: {error}", dir.display()))?;
    for item in listing {
        let item =
            item.map_err(|error| format!("{} could not be listed: {error}", dir.display()))?;
        let path = item.path();
        let name = item.file_name();
        if name == ".git" {
            if path != worktree.join(".git") {
                record(entries, recorded, root, &path)?;
            }
            continue;
        }
        if name == ".fiber" {
            continue;
        }
        let file_type = item
            .file_type()
            .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
        if file_type.is_dir() {
            snapshot_nested_git_entries(&path, worktree, root, entries, recorded)?;
        }
    }
    Ok(())
}

/// The report name: relative to the project's main checkout, else absolute.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn display(root: &Path, path: &Path) -> String {
    let root = absolute(root);
    let path = absolute(path);
    if root.components().next() != path.components().next() {
        return path.to_string_lossy().into_owned();
    }
    let root_components: Vec<_> = root.components().collect();
    let path_components: Vec<_> = path.components().collect();
    let common = root_components
        .iter()
        .zip(&path_components)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for component in root_components.iter().skip(common) {
        match component {
            std::path::Component::Normal(_) | std::path::Component::ParentDir => {
                relative.push("..");
            }
            std::path::Component::CurDir => {}
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                return path.to_string_lossy().into_owned();
            }
        }
    }
    for component in path_components.iter().skip(common) {
        relative.push(component.as_os_str());
    }
    if relative.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        relative.to_string_lossy().into_owned()
    }
}

/// Makes a path absolute so reports can include registered worktrees outside
/// the main checkout without losing their workspace-relative name.
#[cfg(any(target_os = "linux", test))]
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    }
}

/// Snapshots one path: file bytes and mode, directory mode and recursive
/// entries, the symlink target, or the missing mark. Anything but a
/// missing path that cannot be read fails closed.
pub(crate) fn snapshot_entry(path: &Path, shown: &str) -> Result<Entry, String> {
    Ok(Entry {
        path: path.to_string_lossy().into_owned(),
        display: shown.to_owned(),
        kind: snapshot_kind(path)?,
    })
}

/// Records what `path` holds now. A path nothing holds is `Missing`; any
/// other read failure names the path and its cause.
pub(crate) fn snapshot_kind(path: &Path) -> Result<EntryKind, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(EntryKind::Missing),
        Err(error) => {
            return Err(format!("{} could not be recorded: {error}", path.display()));
        }
    };
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path)
            .map_err(|source| format!("{} could not be recorded: {source}", path.display()))?;
        return Ok(EntryKind::Symlink {
            target: target.to_string_lossy().into_owned(),
        });
    }
    if meta.file_type().is_dir() {
        let mut children = BTreeMap::new();
        let entries = std::fs::read_dir(path)
            .map_err(|source| format!("{} could not be recorded: {source}", path.display()))?;
        for entry in entries {
            let entry = entry
                .map_err(|source| format!("{} could not be recorded: {source}", path.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            children.insert(name, snapshot_kind(&entry.path())?);
        }
        return Ok(EntryKind::Dir {
            mode: unix_mode(&meta),
            children,
        });
    }
    if meta.file_type().is_file() {
        let bytes = std::fs::read(path)
            .map_err(|source| format!("{} could not be recorded: {source}", path.display()))?;
        return Ok(EntryKind::File {
            mode: unix_mode(&meta),
            bytes,
        });
    }
    Ok(EntryKind::Missing)
}

/// The canonical path, when it resolves.
pub(crate) fn canonical(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// The Unix permission bits of file metadata.
#[cfg(unix)]
fn unix_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode()
}

/// No permission bits off Unix.
// Mutants run on Linux, where this definition is not compiled.
#[cfg_attr(false, mutants::skip)]
#[cfg(not(unix))]
fn unix_mode(_meta: &std::fs::Metadata) -> u32 {
    0
}

/// Creates the state directory and its parents.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn create_dir(dir: &Path) -> Result<(), io::Error> {
    std::fs::create_dir_all(dir)
}

/// Whether `entries` record the path that identifies this project. Compare
/// the parent canonically but leave the final component lexical, so aliases
/// of one project agree without following a protected symlink.
pub(crate) fn belongs_to_project(entries: &[Entry], marker: &Path) -> bool {
    fn normalized(path: &Path) -> PathBuf {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => parent
                .canonicalize()
                .unwrap_or_else(|_| parent.to_path_buf())
                .join(name),
            _ => path.to_path_buf(),
        }
    }

    let marker = normalized(marker);
    entries
        .iter()
        .any(|entry| normalized(Path::new(&entry.path)) == marker)
}

/// Opens a lock file, creating it. The lock lives on the descriptor, so
/// the file is never truncated.
pub(crate) fn open_lock(path: &Path) -> Result<std::fs::File, io::Error> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// Reads the recorded baseline. A missing file means no baseline was ever
/// taken; a corrupt one fails the call closed rather than running
/// unprotected.
pub(crate) fn read_baseline(path: &Path) -> Result<Baseline, io::Error> {
    let bytes = std::fs::read(path)?;
    let baseline: Baseline = serde_json::from_slice(&bytes)
        .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?;
    if baseline.version != BASELINE_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "unsupported protected-path baseline version {}",
                baseline.version
            ),
        ));
    }
    Ok(baseline)
}

/// Makes the old baseline unreadable when an atomic replacement fails, so
/// another process cannot restore stale bytes over an approved write.
pub(crate) fn invalidate_baseline(path: &Path) -> Result<(), io::Error> {
    let file = OpenOptions::new().write(true).open(path)?;
    file.set_len(0)?;
    file.sync_all()
}

/// Records the baseline atomically: the bytes go to a temporary file in
/// the same directory, then rename onto the baseline, so a concurrent
/// reader never sees a half-written file.
pub(crate) fn write_baseline(path: &Path, entries: &[Entry]) -> Result<(), io::Error> {
    let baseline = Baseline {
        version: BASELINE_VERSION,
        entries: entries.to_vec(),
    };
    let bytes = serde_json::to_vec(&baseline)
        .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?;
    let parent = path.parent().unwrap_or_else(|| Path::new("/"));
    let temp = parent.join(format!(".baseline-{}.tmp", std::process::id()));
    std::fs::write(&temp, &bytes)?;
    if let Err(source) = std::fs::rename(&temp, path) {
        let _removed = std::fs::remove_file(&temp);
        return Err(source);
    }
    Ok(())
}
