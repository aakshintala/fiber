//! The protected-path baseline: identity, storage, locking and capture
//! (`docs/sandbox.md`, "Protected paths"). Fail closed when discovery or
//! capture is incomplete, so a confined call never runs unprotected.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io::{self, Read as _};
use std::os::fd::{AsFd as _, BorrowedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use super::pinned::{
    NameKind, Site, gap, kind_at, list, open_dir_at, open_file_at, open_parent, read_link_at,
};
use contract::clock::Clock;
use serde::{Deserialize, Serialize};

/// The baseline file's format version. The format is private Fiber state,
/// never a wire format.
const BASELINE_VERSION: u32 = 2;

/// The version an older Fiber wrote, which names and targets as lossy text.
/// A file left behind by one is still read; the next call writes version 2.
const LEGACY_BASELINE_VERSION: u32 = 1;

/// The maximum time to resolve a project's Git identity.
pub const BASELINE_IDENTITY_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Debug, Clone)]
pub(crate) struct Identity {
    /// The identity path.
    pub(crate) path: PathBuf,
    /// Whether `git rev-parse` found a repository.
    pub(crate) in_repository: bool,
}

/// Resolves the identity of `workspace` with one `git rev-parse`, through
/// the scrubbed git command, so the caller's environment cannot redirect
/// the discovery. A workspace that cannot name a project key is rejected
/// before Git is invoked. Outside a repository the workspace itself is the
/// identity. A `.git` file with no parsable target, or whose target is
/// missing or has no `HEAD`, also uses the workspace identity. A `.git`
/// directory remains a repository marker even without `HEAD`, so other Git
/// failures there remain errors rather than silently omitting protected paths.
pub(crate) fn identity(
    workspace: &Path,
    program: &str,
    bound: Duration,
    clock: &dyn Clock,
) -> Result<Identity, String> {
    config::ProjectKey::new(support::project_key::project_key(workspace))
        .map_err(|source| source.to_string())?;
    let mut command = git_identity_command(workspace, program);
    identity_from_output(
        workspace,
        support::git::output_bounded(&mut command, bound, clock),
    )
}

fn git_identity_command(workspace: &Path, program: &str) -> Command {
    let mut command = support::git::command(program);
    command.arg("-C").arg(workspace).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
    ]);
    command
}

fn identity_from_output(workspace: &Path, common: io::Result<Output>) -> Result<Identity, String> {
    match common {
        Ok(out) if out.status.success() => {
            let mut raw = out.stdout.as_slice();
            while let [rest @ .., b'\n'] = raw {
                raw = rest;
            }
            let path = PathBuf::from(OsString::from_vec(raw.to_vec()));
            Ok(Identity {
                path: path.canonicalize().unwrap_or(path),
                in_repository: true,
            })
        }
        Ok(out) => fallback_or_fail(workspace, &describe(&out.status, &out.stderr)),
        Err(source) => fallback_or_fail(workspace, &source.to_string()),
    }
}

/// The workspace itself when no usable repository marker is reachable;
/// other Git failures beside a `.git` directory with a `HEAD` entry remain
/// errors.
fn fallback_or_fail(workspace: &Path, cause: &str) -> Result<Identity, String> {
    if has_git_identity_marker(workspace) {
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

/// Whether the nearest `.git` entry marks existing repository metadata for
/// a failed Git lookup. A `.git` directory always marks it, even without
/// `HEAD`; a `.git` file does so only when its parsed target has `HEAD`.
/// Metadata errors count as a marker, so unreadable Git state still fails
/// closed rather than becoming a workspace identity.
fn has_git_identity_marker(workspace: &Path) -> bool {
    let base = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    for ancestor in base.ancestors() {
        let dot_git = ancestor.join(".git");
        let metadata = match std::fs::symlink_metadata(&dot_git) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return true,
        };
        if metadata.file_type().is_dir() {
            return true;
        }
        if !metadata.file_type().is_file() {
            return true;
        }
        let text = match std::fs::read_to_string(&dot_git) {
            Ok(text) => text,
            Err(_) => return true,
        };
        let Some(declared) = text
            .strip_prefix("gitdir: ")
            .and_then(|text| text.lines().next())
            .map(str::trim)
            .filter(|path| !path.is_empty())
        else {
            return false;
        };
        let declared = PathBuf::from(declared);
        let target = if declared.is_absolute() {
            declared
        } else {
            ancestor.join(declared)
        };
        return has_git_head(&target);
    }
    false
}

/// Whether `gitdir/HEAD` exists, treating access errors as an incomplete
/// identity lookup.
fn has_git_head(gitdir: &Path) -> bool {
    match std::fs::metadata(gitdir) {
        Ok(metadata) if metadata.is_dir() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
        Ok(_) => return false,
    }
    match std::fs::symlink_metadata(gitdir.join("HEAD")) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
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
pub(crate) fn state_paths(
    home: &Path,
    workspace: &Path,
    program: &str,
    bound: Duration,
    clock: &dyn Clock,
) -> Result<StatePaths, String> {
    let identity = identity(workspace, program, bound, clock)?;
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
#[cfg(any(target_os = "linux", target_os = "macos", test))]
#[derive(Debug)]
pub(crate) struct Worktree {
    /// The worktree's root.
    pub(crate) root: PathBuf,
    /// Listed first by `git worktree list`: the main checkout.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) main: bool,
}

/// Lists the main checkout and every registered worktree with one
/// `git worktree list --porcelain`. A repository git just proved through
/// `identity` is listed completely or not at all: a failure, or a listing
/// that names no checkout, fails instead of leaving registered checkouts
/// unprotected.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn enumerate(workspace: &Path) -> Result<Vec<Worktree>, String> {
    let mut command = support::git::command("git");
    command
        .arg("-C")
        .arg(workspace)
        .args(["worktree", "list", "--porcelain"]);
    let out = support::git::output(&mut command).map_err(|source| {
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
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn parse_worktrees(workspace: &Path, stdout: &[u8]) -> Result<Vec<Worktree>, String> {
    let mut worktrees = Vec::new();
    for line in stdout.split(|byte| *byte == b'\n') {
        if let Some(path) = line.strip_prefix(b"worktree ") {
            let root = PathBuf::from(OsString::from_vec(path.to_vec()));
            #[cfg(any(target_os = "linux", test))]
            let main = worktrees.is_empty();
            worktrees.push(Worktree {
                root,
                #[cfg(any(target_os = "linux", test))]
                main,
            });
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

/// A Git metadata path to protect. `subtree` is true only for `hooks/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitMetadataPath {
    /// The exact protected file or named hooks directory.
    pub(crate) path: PathBuf,
    /// Whether writes beneath this path are protected.
    pub(crate) subtree: bool,
}

/// The metadata paths discovered from registered worktrees and gitlinks.
/// Missing optional module directories remain named; discovery never walks a
/// worktree and only `.git/modules` is traversed to match registered links.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn registered_git_metadata(workspace: &Path) -> Result<Vec<GitMetadataPath>, String> {
    let found = identity(
        workspace,
        "git",
        BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )?;
    if !found.in_repository {
        return Ok(Vec::new());
    }
    let worktrees = enumerate(workspace)?;
    registered_git_metadata_for_worktrees(&found.path, &worktrees)
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn registered_git_metadata_for_worktrees(
    common: &Path,
    worktrees: &[Worktree],
) -> Result<Vec<GitMetadataPath>, String> {
    let mut paths = BTreeMap::new();
    let mut roots = VecDeque::new();
    for worktree in worktrees {
        let gitdir = registered_worktree_gitdir(&worktree.root)?;
        paths.insert(gitdir.join("config.worktree"), false);
        roots.push_back(worktree.root.clone());
    }

    let modules_root = super::super::rooted_path(&common.join("modules"));
    let mut pointers = BTreeSet::new();
    let mut modules = BTreeSet::new();
    let mut visited = BTreeSet::new();
    while let Some(root) = roots.pop_front() {
        let root = super::super::rooted_path(&root);
        if !visited.insert(root.clone()) {
            continue;
        }
        for relative in gitlinks(&root)? {
            let submodule = root.join(relative);
            let pointer = submodule.join(".git");
            pointers.insert(super::super::rooted_path(&pointer));
            paths.insert(pointer.clone(), false);
            match std::fs::symlink_metadata(&pointer) {
                Err(error) => {
                    if let io::ErrorKind::NotFound = error.kind() {
                        continue;
                    }
                    return Err(format!("{} could not be read: {error}", pointer.display()));
                }
                Ok(metadata) if metadata.file_type().is_file() => {
                    let text = super::super::read_capped(&pointer).map_err(|error| {
                        format!("{} could not be read: {error}", pointer.display())
                    })?;
                    let gitdir = super::super::pointer_gitdir(&submodule, &text)
                        .ok_or_else(|| format!("{} is not a Git pointer", pointer.display()))?;
                    if !inside_modules(&modules_root, &gitdir) {
                        return Err(format!(
                            "{} points outside {}",
                            pointer.display(),
                            modules_root.display()
                        ));
                    }
                    modules.insert(gitdir.clone());
                    if submodule.is_dir() && gitdir.is_dir() {
                        roots.push_back(submodule);
                    }
                }
                Ok(_) => {
                    return Err(format!(
                        "{} is not a regular submodule Git pointer",
                        pointer.display()
                    ));
                }
            }
        }
    }

    modules.extend(discover_registered_modules(&modules_root, &pointers)?);
    for module in modules {
        paths.insert(module.join("config"), false);
        paths.insert(module.join("hooks"), true);
        paths.insert(module.join("config.worktree"), false);
    }
    Ok(paths
        .into_iter()
        .map(|(path, subtree)| GitMetadataPath { path, subtree })
        .collect())
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn registered_worktree_gitdir(root: &Path) -> Result<PathBuf, String> {
    let pointer = root.join(".git");
    match std::fs::symlink_metadata(&pointer) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(pointer),
        Ok(metadata) if metadata.file_type().is_file() => {
            let text = super::super::read_capped(&pointer)
                .map_err(|error| format!("{} could not be read: {error}", pointer.display()))?;
            super::super::pointer_gitdir(root, &text)
                .ok_or_else(|| format!("{} is not a Git pointer", pointer.display()))
        }
        Ok(_) => Err(format!(
            "{} is not a Git directory or pointer",
            pointer.display()
        )),
        Err(error) => Err(format!("{} could not be read: {error}", pointer.display())),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn inside_modules(modules: &Path, gitdir: &Path) -> bool {
    let modules = super::super::rooted_path(modules);
    let gitdir = super::super::rooted_path(gitdir);
    gitdir != modules && gitdir.starts_with(modules)
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn gitlinks(worktree: &Path) -> Result<Vec<PathBuf>, String> {
    let out = support::spawn::spawn(
        support::git::command("git")
            .arg("-C")
            .arg(worktree)
            .args(["ls-files", "--stage", "-z"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .and_then(std::process::Child::wait_with_output)
    .map_err(|source| {
        format!(
            "the Git links in {} could not be listed: {source}",
            worktree.display()
        )
    })?;
    if !out.status.success() {
        return Err(format!(
            "the Git links in {} could not be listed: {}",
            worktree.display(),
            describe(&out.status, &out.stderr)
        ));
    }
    parse_gitlinks(worktree, &out.stdout)
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn parse_gitlinks(worktree: &Path, stdout: &[u8]) -> Result<Vec<PathBuf>, String> {
    let mut links = BTreeSet::new();
    for record in stdout
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
    {
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            return Err(format!(
                "the Git links in {} could not be parsed",
                worktree.display()
            ));
        };
        let Some(header) = record.get(..tab) else {
            return Err(format!(
                "the Git links in {} could not be parsed",
                worktree.display()
            ));
        };
        let Some(path_bytes) = record.get(tab.saturating_add(1)..) else {
            return Err(format!(
                "the Git links in {} could not be parsed",
                worktree.display()
            ));
        };
        let mut fields = header.split(|byte| *byte == b' ');
        if fields.next() != Some(b"160000".as_slice()) {
            continue;
        }
        let path = PathBuf::from(OsString::from_vec(path_bytes.to_vec()));
        if path.as_os_str().is_empty()
            || path.is_absolute()
            || !path
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        {
            return Err(format!(
                "Git listed an invalid submodule path in {}",
                worktree.display()
            ));
        }
        links.insert(path);
    }
    Ok(links.into_iter().collect())
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn discover_registered_modules(
    modules_root: &Path,
    pointers: &BTreeSet<PathBuf>,
) -> Result<BTreeSet<PathBuf>, String> {
    let mut found = BTreeSet::new();
    let mut pending = vec![modules_root.to_path_buf()];
    let mut visited = BTreeSet::new();
    while let Some(directory) = pending.pop() {
        let directory = super::super::rooted_path(&directory);
        if !visited.insert(directory.clone()) {
            continue;
        }
        let listing = match std::fs::read_dir(&directory) {
            Ok(listing) => listing,
            Err(error) => {
                if let io::ErrorKind::NotFound = error.kind() {
                    continue;
                }
                return Err(format!(
                    "{} could not be listed: {error}",
                    directory.display()
                ));
            }
        };
        for item in listing {
            let item = item
                .map_err(|error| format!("{} could not be listed: {error}", directory.display()))?;
            let kind = item
                .file_type()
                .map_err(|error| format!("{} could not be read: {error}", item.path().display()))?;
            if !kind.is_dir() {
                continue;
            }
            let module = item.path();
            let head = module.join("HEAD");
            match std::fs::symlink_metadata(&head) {
                Err(error) => {
                    if let io::ErrorKind::NotFound = error.kind() {
                        pending.push(module);
                    } else {
                        return Err(format!("{} could not be read: {error}", head.display()));
                    }
                }
                Ok(metadata) if metadata.file_type().is_file() => {
                    let backpointer = module.join("gitdir");
                    match std::fs::symlink_metadata(&backpointer) {
                        Err(error) => {
                            if let io::ErrorKind::NotFound = error.kind() {
                                // A module without a worktree backpointer is not registered.
                            } else {
                                return Err(format!(
                                    "{} could not be read: {error}",
                                    backpointer.display()
                                ));
                            }
                        }
                        Ok(metadata) if metadata.file_type().is_file() => {
                            let back =
                                super::super::read_capped(&backpointer).map_err(|error| {
                                    format!("{} could not be read: {error}", backpointer.display())
                                })?;
                            let back = back.lines().next().unwrap_or_default().trim();
                            if back.is_empty() {
                                return Err(format!("{} is empty", backpointer.display()));
                            }
                            if pointers.contains(&super::super::rooted_path(&module.join(back))) {
                                found.insert(module.clone());
                            }
                        }
                        Ok(_) => {
                            return Err(format!("{} is not a regular file", backpointer.display()));
                        }
                    }
                    pending.push(module.join("modules"));
                }
                Ok(_) => {
                    return Err(format!("{} is not a regular file", head.display()));
                }
            }
        }
    }
    Ok(found)
}

/// One protected path: where it is, how the report names it relative to
/// the project's main checkout, and what the baseline recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    /// The absolute path, as the raw bytes the filesystem holds.
    #[serde(with = "super::raw_names::path")]
    pub(crate) path: PathBuf,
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
        /// The entries by raw file name.
        #[serde(with = "super::raw_names::children")]
        children: BTreeMap<OsString, EntryKind>,
    },
    /// A symlink: its target, exactly as `read_link` read it.
    Symlink {
        /// The link's target, as the raw bytes `read_link` returned.
        #[serde(with = "super::raw_names::path")]
        target: PathBuf,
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
    /// Resolved folders granted by calls using this baseline. Missing means
    /// legacy, full restoration; only Linux relies on these Landlock bounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) writable_folders: Option<Vec<WritableFolder>>,
}

/// A lossless path in the baseline's write provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct WritableFolder(#[serde(with = "super::raw_names::path")] pub(crate) PathBuf);

/// Snapshots every protected path of `workspace`'s project: shared
/// `.git/config` and hooks, registered worktree pointers and `config.worktree`,
/// registered submodule pointers and named module metadata, and `.fiber/`.
/// Worktree membership is captured here and never re-read while calls are
/// active. Discovery and capture failures fail closed, so the call never runs
/// without a complete baseline.
#[cfg(test)]
pub(crate) fn snapshot(workspace: &Path) -> Result<Vec<Entry>, String> {
    let found = identity(
        workspace,
        "git",
        BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )?;
    snapshot_with_identity(workspace, &found)
}

/// What a snapshot reads before it records anything, and what the
/// end-of-call registry step reads again to find registrations a call made:
/// the worktrees (the main checkout first), the main root, and the Git
/// metadata paths of the registered worktrees and submodules.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
pub(crate) struct Discovered {
    /// Every worktree git lists, the main checkout first.
    pub(crate) worktrees: Vec<Worktree>,
    /// The main checkout's root: the first listed worktree, else the workspace.
    pub(crate) main_root: PathBuf,
    /// The registered Git metadata paths of those worktrees.
    pub(crate) git_metadata: Vec<GitMetadataPath>,
}

/// Lists the worktrees and registered Git metadata of `workspace`'s project.
/// A repository git proved (`found.in_repository`) is listed completely or
/// the call fails; outside one the workspace is the single main worktree and
/// no metadata path exists.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn discover(workspace: &Path, found: &Identity) -> Result<Discovered, String> {
    discover_listed(workspace, found, false)
}

/// Like [`discover`], but a listed linked worktree whose root or `.git`
/// pointer is gone (git calls it prunable) is left out whole: the end-of-call
/// registry step has nothing to roll back there, while a snapshot keeps the
/// error so a prunable registration still fails the next call closed.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn discover_present(workspace: &Path, found: &Identity) -> Result<Discovered, String> {
    discover_listed(workspace, found, true)
}

#[cfg(any(target_os = "linux", test))]
fn discover_listed(
    workspace: &Path,
    found: &Identity,
    skip_vanished: bool,
) -> Result<Discovered, String> {
    let mut worktrees = if found.in_repository {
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
    if skip_vanished {
        worktrees.retain(|worktree| {
            worktree.main
                || !matches!(
                    std::fs::symlink_metadata(worktree.root.join(".git")),
                    Err(error) if error.kind() == io::ErrorKind::NotFound
                )
        });
    }
    let git_metadata = if found.in_repository {
        registered_git_metadata_for_worktrees(&found.path, &worktrees)?
    } else {
        Vec::new()
    };
    Ok(Discovered {
        worktrees,
        main_root,
        git_metadata,
    })
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn snapshot_with_identity(
    workspace: &Path,
    found: &Identity,
) -> Result<Vec<Entry>, String> {
    let Discovered {
        worktrees,
        main_root,
        git_metadata,
    } = discover(workspace, found)?;
    let mut snapshot = SnapshotBuilder::new(&main_root);
    if found.in_repository {
        let common = &found.path;
        snapshot.record(&common.join("config"))?;
        snapshot.record(&common.join("hooks"))?;
    }
    for metadata in &git_metadata {
        snapshot.record(&metadata.path)?;
    }
    for worktree in &worktrees {
        let pointer = worktree.root.join(".git");
        // A directory `.git` on the main checkout is the shared directory
        // itself, whose objects, refs and logs stay writable for commits:
        // only the shared config and hooks above are recorded.
        let is_shared_dir = pointer.is_dir()
            && canonical(&pointer).is_some_and(|resolved| Some(resolved) == canonical(&found.path));
        if !is_shared_dir {
            snapshot.record(&pointer)?;
            if pointer.is_file() {
                let text = super::super::read_capped(&pointer)
                    .map_err(|error| format!("cannot read {}: {error}", pointer.display()))?;
                if let Some(gitdir) = super::super::pointer_gitdir(&worktree.root, &text) {
                    snapshot.record(&gitdir.join("commondir"))?;
                }
            }
        }
        let fiber = worktree.root.join(".fiber");
        snapshot.record(&fiber)?;
    }
    Ok(snapshot.entries)
}

#[cfg(any(target_os = "linux", test))]
struct SnapshotBuilder<'a> {
    entries: Vec<Entry>,
    recorded: BTreeSet<PathBuf>,
    root: &'a Path,
}

#[cfg(any(target_os = "linux", test))]
impl SnapshotBuilder<'_> {
    fn new(root: &Path) -> SnapshotBuilder<'_> {
        SnapshotBuilder {
            entries: Vec::new(),
            recorded: BTreeSet::new(),
            root,
        }
    }

    /// Records a path once, preserving one restore operation per filesystem path.
    fn record(&mut self, path: &Path) -> Result<(), String> {
        if self.recorded.insert(path.to_path_buf()) {
            self.entries
                .push(snapshot_entry(path, &display(self.root, path))?);
        }
        Ok(())
    }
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
        path: path.to_path_buf(),
        display: shown.to_owned(),
        kind: snapshot_kind(path)?,
    })
}

/// Records what `path` holds now. A path nothing holds is `Missing`; any
/// other read failure names the path and its cause. The path's parent is
/// opened once and every name below it is read through that descriptor
/// without following a link, so a name a call swaps while the snapshot runs
/// fails the record instead of redirecting it.
pub(crate) fn snapshot_kind(path: &Path) -> Result<EntryKind, String> {
    let (parent, name) = match open_parent(path, false) {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(EntryKind::Missing),
        Err(error) => {
            return Err(format!("{} could not be recorded: {error}", path.display()));
        }
    };
    snapshot_at(parent.as_fd(), &name, path)
}

/// Records the name in the open directory `parent`; `path` is only for
/// messages and the pause points.
fn snapshot_at(parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Result<EntryKind, String> {
    let recorded =
        |source: io::Error| format!("{} could not be recorded: {source}", path.display());
    let found = match kind_at(parent, name) {
        Ok(found) => found,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(EntryKind::Missing),
        Err(error) => return Err(recorded(error)),
    };
    match found {
        NameKind::Symlink => {
            let target = read_link_at(parent, name).map_err(recorded)?;
            Ok(EntryKind::Symlink {
                target: PathBuf::from(target),
            })
        }
        NameKind::Dir => {
            gap::reach(Site::SnapshotList, path);
            let dir = open_dir_at(parent, name, None).map_err(recorded)?;
            let mode = held_mode(dir.as_fd()).map_err(recorded)?;
            let mut children = BTreeMap::new();
            for child in list(dir.as_fd()).map_err(recorded)? {
                let kind = snapshot_at(dir.as_fd(), &child, &path.join(&child))?;
                children.insert(child, kind);
            }
            Ok(EntryKind::Dir { mode, children })
        }
        NameKind::File => {
            gap::reach(Site::SnapshotRead, path);
            let mut file = open_file_at(parent, name).map_err(recorded)?;
            let mode = held_mode(file.as_fd()).map_err(recorded)?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(recorded)?;
            Ok(EntryKind::File { mode, bytes })
        }
        NameKind::Other => Ok(EntryKind::Missing),
    }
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

/// The mode of the open file or directory, as the baseline records it.
fn held_mode(fd: BorrowedFd<'_>) -> io::Result<u32> {
    let held = std::fs::File::from(fd.try_clone_to_owned()?);
    Ok(unix_mode(&held.metadata()?))
}

/// Creates the state directory and its parents.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn create_dir(dir: &Path) -> Result<(), io::Error> {
    support::private_fs::create_private_dir(dir)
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
        .mode(0o600)
        .open(path)
}

/// Reads the recorded baseline. A missing file means no baseline was ever
/// taken; a corrupt one fails the call closed rather than running
/// unprotected.
pub(crate) fn read_baseline(path: &Path) -> Result<Baseline, io::Error> {
    let bytes = std::fs::read(path)?;
    let baseline: Baseline = serde_json::from_slice(&bytes)
        .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?;
    if !matches!(baseline.version, LEGACY_BASELINE_VERSION | BASELINE_VERSION) {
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
#[cfg(any(target_os = "linux", test))]
pub(crate) fn write_baseline(path: &Path, entries: &[Entry]) -> Result<(), io::Error> {
    let writable_folders = read_baseline(path)
        .ok()
        .and_then(|old| old.writable_folders);
    write_with_folders(path, entries, writable_folders)
}

/// A new snapshot can forget earlier grants only with the exclusive active
/// hold: confined descendants inherit that hold, including after keeper death.
#[cfg(target_os = "linux")]
pub(crate) fn write_snapshot(path: &Path, entries: &[Entry]) -> Result<(), io::Error> {
    write_with_folders(path, entries, Some(Vec::new()))
}

pub(crate) fn write_with_folders(
    path: &Path,
    entries: &[Entry],
    writable_folders: Option<Vec<WritableFolder>>,
) -> Result<(), io::Error> {
    let baseline = Baseline {
        version: BASELINE_VERSION,
        entries: entries.to_vec(),
        writable_folders,
    };
    let bytes = serde_json::to_vec(&baseline)
        .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?;
    support::private_fs::write_private_file(path, &bytes)
}

#[cfg(test)]
mod sandbox_tests {
    use super::*;
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::Duration;

    use fakes::Deadline;
    use fakes::clock::FakeClock;
    use support::clock::Sleep;

    #[test]
    fn protected_state_creation_is_private() {
        if !fakes::under_group_writable_umask(concat!(
            module_path!(),
            "::protected_state_creation_is_private"
        )) {
            return;
        }
        use std::os::unix::fs::PermissionsExt as _;

        let home = fakes::TempDir::new("protected-state-private");
        let dir = home.path().join("protected-paths");
        create_dir(&dir).expect("create protected state");
        let baseline_lock = dir.join("baseline.lock");
        let active_lock = dir.join("active.lock");
        let _baseline = open_lock(&baseline_lock).expect("open baseline lock");
        let _active = open_lock(&active_lock).expect("open active lock");
        let baseline = dir.join("baseline.json");
        write_baseline(&baseline, &[]).expect("write baseline");
        let modes: Vec<_> = [&dir, &baseline_lock, &active_lock, &baseline]
            .into_iter()
            .map(|path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777)
            .collect();
        assert_eq!(modes, vec![0o700, 0o600, 0o600, 0o600]);
    }

    const TEST_DEADLINE: Duration = Duration::from_secs(25);

    fn fake_program(dir: &Path, name: &str, script: &str) -> String {
        use std::os::unix::fs::PermissionsExt as _;

        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}"))
            .unwrap_or_else(|error| panic!("write fake Git: {error}"));
        let mut permissions = std::fs::metadata(&path)
            .unwrap_or_else(|error| panic!("fake Git metadata: {error}"))
            .permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&path, permissions)
            .unwrap_or_else(|error| panic!("make fake Git executable: {error}"));
        path.to_string_lossy().into_owned()
    }

    fn bounded_identity_result(
        clock: &FakeClock,
        result: &mpsc::Receiver<Result<Identity, String>>,
    ) -> Result<Identity, String> {
        const FIRST_POLL: Duration = Duration::from_millis(1);
        const LATER_POLL: Duration = Duration::from_millis(10);

        let deadline = Deadline::after(TEST_DEADLINE);
        let mut first_poll = true;
        loop {
            match result.try_recv() {
                Ok(identity) => return identity,
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("identity worker disconnected")
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            let elapsed = clock.now().saturating_duration_since(clock.origin());
            let interval = if first_poll { FIRST_POLL } else { LATER_POLL };
            let poll = interval.min(BASELINE_IDENTITY_BOUND.saturating_sub(elapsed));
            if poll.is_zero() {
                thread::yield_now();
                continue;
            }
            let pause = poll.min(deadline.left());
            assert!(
                !pause.is_zero(),
                "identity lookup did not finish before its deadline"
            );
            let expected = clock.now() + poll;
            match clock.try_advance_when_parked(Some(expected), None, poll, pause) {
                Ok(_) => first_poll = false,
                Err(fakes::clock::Miss::NoPark) => {}
                Err(miss) => panic!("identity lookup parked unexpectedly: {miss}"),
            }
        }
    }

    #[test]
    fn a_hung_identity_lookup_fails_within_its_bound_and_kills_the_group() {
        let root = fakes::TempDir::new("fiber-baseline-identity-bound");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".git")).unwrap();
        let ready = fakes::children::Ready::new(root.path());
        let program = fake_program(
            root.path(),
            "fake-git-hang",
            &format!(
                "echo $$ > {}; /bin/sleep 3600 & wait\n",
                fakes::shell_quote(ready.path())
            ),
        );
        let clock = FakeClock::with_sleep(Sleep::Waits);
        let worker_clock = Arc::clone(&clock);
        let worker_workspace = workspace.clone();
        let worker_program = program.clone();
        let (done, result) = mpsc::channel();
        thread::spawn(move || {
            let result = identity(
                &worker_workspace,
                &worker_program,
                BASELINE_IDENTITY_BOUND,
                &*worker_clock,
            );
            drop(done.send(result));
        });

        let pids = ready.wait(Deadline::after(TEST_DEADLINE));
        let group = *pids.first().expect("fake git reports its process group");
        let watchdog = fakes::Watchdog::group(group);
        let error = bounded_identity_result(&clock, &result)
            .expect_err("a timed-out repository lookup fails closed");
        assert!(error.contains("did not finish before its bound"), "{error}");
        assert!(
            fakes::group_empties(group, Deadline::after(TEST_DEADLINE)),
            "the timeout kills the fake git process group"
        );
        watchdog.stand_down(Deadline::after(TEST_DEADLINE));
    }

    #[test]
    fn identity_lookup_keeps_the_git_path_and_workspace_fallback() {
        let root = fakes::TempDir::new("fiber-baseline-identity-prompt");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".git")).unwrap();
        let gitdir = workspace.join(".git");
        let quoted_gitdir = fakes::shell_quote(&gitdir);
        let path_program = fake_program(
            root.path(),
            "fake-git-prompt",
            &format!("printf '%s\\n' {quoted_gitdir}\n"),
        );
        let clock = support::clock::System;
        let found = identity(&workspace, &path_program, BASELINE_IDENTITY_BOUND, &clock)
            .expect("a prompt git command resolves the identity");
        assert_eq!(found.path, gitdir.canonicalize().unwrap());
        assert!(found.in_repository);

        let plain = root.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        let failed_program = fake_program(root.path(), "fake-git-fail", "exit 1\n");
        let fallback = identity(&plain, &failed_program, BASELINE_IDENTITY_BOUND, &clock)
            .expect("a workspace without a Git marker keeps its fallback");
        assert_eq!(fallback.path, plain.canonicalize().unwrap());
        assert!(!fallback.in_repository);
    }

    /// A literal baseline file with `entries` as its raw JSON array text.
    fn baseline_text(version: u32, entries: &str) -> String {
        format!("{{\"version\":{version},\"entries\":{entries}}}")
    }

    fn read_text(dir: &Path, text: &str) -> Result<Baseline, io::Error> {
        let file = dir.join("baseline.json");
        std::fs::write(&file, text).expect("baseline text written");
        read_baseline(&file)
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::symlink_metadata(path)
            .expect("metadata reads")
            .permissions()
            .mode()
    }

    #[test]
    fn raw_names_identity_keeps_non_utf8_common_dir() {
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::process::ExitStatusExt as _;

        let output = Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: b"/x/rp\xff/.git\n".to_vec(),
            stderr: Vec::new(),
        };
        let found = identity_from_output(Path::new("/x/rp"), Ok(output))
            .expect("a successful lookup names the identity");
        assert_eq!(found.path.as_os_str().as_bytes(), b"/x/rp\xff/.git");
    }

    #[test]
    fn raw_names_baseline_version_gate() {
        let root = fakes::TempDir::new("fiber-raw-names-version");
        for (version, readable) in [(0, false), (1, true), (2, true), (3, false)] {
            let result = read_text(root.path(), &baseline_text(version, "[]"));
            match (readable, result) {
                (true, Ok(read)) => assert!(read.entries.is_empty(), "version {version}"),
                (false, Err(error)) => {
                    assert_eq!(
                        error.kind(),
                        io::ErrorKind::InvalidData,
                        "version {version}"
                    );
                    assert!(
                        error
                            .to_string()
                            .contains("unsupported protected-path baseline version"),
                        "version {version}: {error}"
                    );
                }
                (true, Err(error)) => panic!("version {version} must read: {error}"),
                (false, Ok(_)) => panic!("version {version} must be refused"),
            }
        }

        let dir = root.path().join("dir");
        std::fs::create_dir(&dir).expect("dir created");
        std::fs::write(dir.join("keep.txt"), b"orig").expect("file written");
        std::os::unix::fs::symlink("keep.txt", dir.join("link")).expect("link created");
        let v1 = serde_json::json!([{
            "path": dir.to_str().expect("path is UTF-8"),
            "display": "shown",
            "kind": {"Dir": {
                "mode": mode_of(&dir),
                "children": {
                    "keep.txt": {"File": {
                        "mode": mode_of(&dir.join("keep.txt")),
                        "bytes": [111, 114, 105, 103],
                    }},
                    "link": {"Symlink": {"target": "keep.txt"}},
                },
            }},
        }]);
        let read =
            read_text(root.path(), &baseline_text(1, &v1.to_string())).expect("a v1 file reads");
        assert_eq!(
            read.entries,
            vec![snapshot_entry(&dir, "shown").expect("snapshot")],
            "a v1 file reads as the v2 snapshot of the same data"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn raw_names_wire_shapes_are_pinned() {
        let root = fakes::TempDir::new("fiber-raw-names-wire");
        let dir = root.path().join("dir");
        std::fs::create_dir(&dir).expect("dir created");
        std::fs::write(dir.join("keep.txt"), b"k").expect("file written");
        std::fs::write(dir.join(OsString::from_vec(b"a\xff".to_vec())), b"x")
            .expect("raw child written");
        std::os::unix::fs::symlink(OsString::from_vec(b"t\xfex".to_vec()), dir.join("l"))
            .expect("link created");

        let entry = snapshot_entry(&dir, "shown").expect("snapshot");
        let wire = serde_json::to_value(&entry).expect("entry serializes");

        assert_eq!(
            wire["path"],
            serde_json::json!(dir.to_str().expect("UTF-8"))
        );
        assert_eq!(
            wire.pointer("/kind/Dir/children")
                .expect("children present"),
            &serde_json::json!([
                [[97, 255], {"File": {"mode": mode_of(&dir.join(OsString::from_vec(b"a\xff".to_vec()))), "bytes": [120]}}],
                ["keep.txt", {"File": {"mode": mode_of(&dir.join("keep.txt")), "bytes": [107]}}],
                ["l", {"Symlink": {"target": [116, 254, 120]}}],
            ])
        );
    }

    #[test]
    fn raw_names_a_byte_outside_u8_is_invalid_data() {
        let root = fakes::TempDir::new("fiber-raw-names-bytes");
        let ok = read_text(
            root.path(),
            &baseline_text(
                2,
                r#"[{"path":[47,112,255],"display":"x","kind":"Missing"}]"#,
            ),
        )
        .expect("a raw path reads");
        assert_eq!(
            Path::new(&ok.entries[0].path)
                .as_os_str()
                .as_encoded_bytes(),
            b"/p\xff"
        );
        for bad in [
            r#"[{"path":[256],"display":"x","kind":"Missing"}]"#,
            r#"[{"path":"/p","display":"x","kind":{"Symlink":{"target":[-1]}}}]"#,
            r#"[{"path":"/p","display":"x","kind":{"Dir":{"mode":16877,"children":[["a","Missing"],["a","Missing"]]}}}]"#,
        ] {
            let error = read_text(root.path(), &baseline_text(2, bad))
                .expect_err("a corrupt baseline fails closed");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{bad}");
        }
    }
}
