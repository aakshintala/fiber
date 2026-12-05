//! Creates, inspects and removes the git worktrees sessions and delegates run in,
//! and resolves a launch directory to its project, by running the `git`
//! program (`docs/architecture.md`).

use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use contract::ErrorCode;
use support::clock::Clock;

/// The shared bound for Git commands in worktree operations.
pub const DELEGATE_WORKTREE_BOUND: Duration = Duration::from_secs(120);

/// What can go wrong inspecting, removing or creating a worktree.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `git` is not installed.
    #[error("git is not installed.")]
    GitMissing,
    /// `launch` is not inside a git work tree.
    #[error("{path} is not in a git repository, so it cannot have a worktree.")]
    NotARepository {
        /// The directory that is not in a repository.
        path: PathBuf,
    },
    /// The path, or the branch's ref path, already exists; nothing was touched.
    #[error("{path} already exists, so Fiber did not make a worktree there.")]
    Exists {
        /// The existing path, or the branch's ref path.
        path: PathBuf,
    },
    /// A `git` command on a worktree failed.
    #[error("{path}: git {command}: {stderr}")]
    Git {
        /// The worktree the command ran for.
        path: PathBuf,
        /// The subcommand, such as `rev-parse`.
        command: String,
        /// The command's stderr.
        stderr: String,
    },
    /// A file system call failed.
    #[error("{path}: {source}")]
    Io {
        /// The path the call was for.
        path: PathBuf,
        /// The failure.
        source: std::io::Error,
    },
}

impl Error {
    /// The stable code a caller switches on (`docs/errors.md`, "Registry").
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::GitMissing => ErrorCode::Usage,
            Self::NotARepository { .. } => ErrorCode::Usage,
            Self::Exists { .. } => ErrorCode::IoFailed,
            Self::Git { .. } => ErrorCode::IoFailed,
            Self::Io { .. } => ErrorCode::IoFailed,
        }
    }
}

/// What `inspect` found in a linked worktree.
#[derive(Debug)]
pub struct Inspected {
    /// The short branch the worktree checks out.
    pub branch: String,
    /// The repository's common directory, to run removals from.
    pub common_dir: PathBuf,
    /// Whether `git status` reports anything. Ignored files are not
    /// counted: they are not uncommitted.
    pub uncommitted: bool,
    /// How many commits on the branch are on no other branch or remote.
    pub unique_commits: u64,
}

/// What `inspect` found at a path.
#[derive(Debug)]
pub enum Inspection {
    /// A linked worktree on a branch.
    Worktree(Inspected),
    /// Not a linked worktree: no `.git` entry, a toplevel that differs, or
    /// a main worktree.
    NotAWorktree,
    /// A worktree with a detached HEAD.
    Detached,
}

/// Inspects the worktree at `path` through `git`.
pub fn inspect(path: &Path) -> Result<Inspection, Error> {
    inspect_with("git", path)
}

/// Inspects with `program` as `git`, so tests can point at a missing one.
fn inspect_with(program: &str, path: &Path) -> Result<Inspection, Error> {
    // Without a `.git` entry the path is not a worktree, and no `git`
    // command runs.
    match std::fs::symlink_metadata(path.join(".git")) {
        Ok(_) => {}
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(Inspection::NotAWorktree);
        }
        Err(source) => {
            return Err(Error::Io {
                path: path.to_owned(),
                source,
            });
        }
    }
    let out = run(
        program,
        &support::clock::System,
        path,
        path,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ],
    )?;
    if !out.status.success() {
        return Err(git_failed(path, "rev-parse", &out));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let toplevel = PathBuf::from(lines.next().unwrap_or(""));
    let common = PathBuf::from(lines.next().unwrap_or(""));
    // Toplevel is the worktree's own directory: anything else, such as a
    // plain directory under a repository, is not one. A main worktree
    // points at its own `.git` as the common directory.
    let canonical = std::fs::canonicalize(path).map_err(|source| Error::Io {
        path: path.to_owned(),
        source,
    })?;
    if toplevel != canonical || common == canonical.join(".git") {
        return Ok(Inspection::NotAWorktree);
    }
    let out = run(
        program,
        &support::clock::System,
        path,
        path,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?;
    let branch = if out.status.success() {
        let branch = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if branch.is_empty() {
            return Err(git_failed(path, "symbolic-ref", &out));
        }
        branch
    } else if out.status.code() == Some(1) {
        return Ok(Inspection::Detached);
    } else {
        return Err(git_failed(path, "symbolic-ref", &out));
    };
    // Ignored files are not changes, so `status` runs without
    // `--ignored`: an ignored-only worktree reports clean.
    // `--untracked-files=all` pins `status.showUntrackedFiles`: `no` in
    // the config would otherwise hide an untracked file that is not
    // ignored.
    // `--ignore-submodules=none` pins `submodule.*.ignore`: `all` would
    // otherwise hide a modified submodule. The Git command builder turns
    // `core.fsmonitor` off: a hook that reports nothing changed would
    // otherwise hide a modified tracked file.
    let out = run(
        program,
        &support::clock::System,
        path,
        path,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?;
    if !out.status.success() {
        return Err(git_failed(path, "status", &out));
    }
    let uncommitted = !out.stdout.is_empty();
    // The `--exclude` pattern names the branch without `refs/heads/`,
    // because a pattern before `--branches` matches with that prefix
    // removed. It applies only to the `--branches` right after it, so
    // every remote-tracking ref still counts.
    let head = format!("refs/heads/{branch}");
    let exclude = format!("--exclude={branch}");
    let out = run(
        program,
        &support::clock::System,
        path,
        path,
        &[
            "rev-list",
            "--count",
            &head,
            "--not",
            &exclude,
            "--branches",
            "--remotes",
        ],
    )?;
    if !out.status.success() {
        return Err(git_failed(path, "rev-list", &out));
    }
    let count = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .map_err(|_| git_failed(path, "rev-list", &out))?;
    Ok(Inspection::Worktree(Inspected {
        branch,
        common_dir: common,
        uncommitted,
        unique_commits: count,
    }))
}

/// One path `git ls-files --others --ignored --exclude-standard
/// --directory` lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredEntry {
    /// Relative to the worktree's top, without a trailing slash.
    pub path: PathBuf,
    /// Whether git listed it as a directory (a trailing `/`).
    pub is_dir: bool,
}

/// The ignored files and directories in the worktree at `path`, which
/// `inspect` found to be a linked worktree. Never follows a link; reads no
/// file contents.
pub fn ignored(path: &Path) -> Result<Vec<IgnoredEntry>, Error> {
    let out = run(
        "git",
        &support::clock::System,
        path,
        path,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--full-name",
        ],
    )?;
    if !out.status.success() {
        return Err(git_failed(path, "ls-files", &out));
    }
    let mut entries = Vec::new();
    for record in out.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let (record, is_dir) = match record.strip_suffix(b"/") {
            Some(stripped) => (stripped, true),
            None => (record, false),
        };
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(record))
        };
        #[cfg(not(unix))]
        let path = PathBuf::from(String::from_utf8_lossy(record).into_owned());
        entries.push(IgnoredEntry { path, is_dir });
    }
    Ok(entries)
}

/// How `remove` ended.
#[derive(Debug)]
pub enum Removed {
    /// The worktree and its branch are gone.
    Whole,
    /// The worktree is gone but its branch stays, with why.
    BranchKept(Error),
}

/// Removes the worktree at `path` and its branch, through `git` run from
/// the common directory.
pub fn remove(path: &Path, inspected: &Inspected, force: bool) -> Result<Removed, Error> {
    remove_with("git", &support::clock::System, path, inspected, force)
}

/// Removes with an injected git program and clock, for bounded-wait tests.
pub(crate) fn remove_with(
    program: &str,
    clock: &dyn Clock,
    path: &Path,
    inspected: &Inspected,
    force: bool,
) -> Result<Removed, Error> {
    let mut remove = support::git::command(program);
    remove
        .arg("-C")
        .arg(&inspected.common_dir)
        .arg("worktree")
        .arg("remove");
    if force {
        remove.arg("--force");
    }
    remove.arg(path);
    let out = support::git::output_bounded(&mut remove, DELEGATE_WORKTREE_BOUND, clock)
        .map_err(|source| command_failed(path, "worktree remove", source))?;
    if !out.status.success() {
        return Err(git_failed(path, "worktree remove", &out));
    }
    let mut branch = support::git::command(program);
    branch
        .arg("-C")
        .arg(&inspected.common_dir)
        .args(["branch", "-D", &inspected.branch]);
    let out = match support::git::output_bounded(&mut branch, DELEGATE_WORKTREE_BOUND, clock) {
        Ok(out) => out,
        Err(source) => match command_failed(path, "branch -D", source) {
            error @ Error::Git { .. } => return Ok(Removed::BranchKept(error)),
            error @ Error::GitMissing
            | error @ Error::NotARepository { .. }
            | error @ Error::Exists { .. }
            | error @ Error::Io { .. } => return Err(error),
        },
    };
    if out.status.success() {
        Ok(Removed::Whole)
    } else {
        Ok(Removed::BranchKept(git_failed(path, "branch -D", &out)))
    }
}

/// Runs a `git` read for `path` in `dir`: stdin is null, and no lock is
/// taken. A spawn failure of kind `NotFound` means `git` is missing.
fn run(
    program: &str,
    clock: &dyn Clock,
    dir: &Path,
    path: &Path,
    args: &[&str],
) -> Result<Output, Error> {
    let mut command = support::git::command(program);
    command.arg("-C").arg(dir).args(args);
    let command_name = args.first().copied().unwrap_or("git");
    support::git::output_bounded(&mut command, DELEGATE_WORKTREE_BOUND, clock)
        .map_err(|source| command_failed(path, command_name, source))
}

/// A `git` command that failed: its stderr, or how it exited when stderr
/// is empty.
fn git_failed(path: &Path, command: &str, out: &Output) -> Error {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    let stderr = if stderr.is_empty() {
        format!("exited with {}", out.status)
    } else {
        stderr
    };
    Error::Git {
        path: path.to_owned(),
        command: command.to_owned(),
        stderr,
    }
}

/// A bounded `git` command failure: timeouts name the command, while other
/// spawn failures keep the existing error mapping.
fn command_failed(path: &Path, command: &str, source: io::Error) -> Error {
    if source.kind() == io::ErrorKind::TimedOut {
        Error::Git {
            path: path.to_owned(),
            command: command.to_owned(),
            stderr: source.to_string(),
        }
    } else {
        spawn_failed(path, source)
    }
}

/// A `git` spawn failure: kind `NotFound` means `git` is missing, and any
/// other failure is an I/O error on the worktree's path.
fn spawn_failed(path: &Path, source: io::Error) -> Error {
    if source.kind() == io::ErrorKind::NotFound {
        Error::GitMissing
    } else {
        Error::Io {
            path: path.to_owned(),
            source,
        }
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

mod create;
mod list;
mod project;

pub use create::{Created, commits_beyond, create, recreate};
pub use list::{Listed, list};
pub use project::{Project, project, resolve_project};
