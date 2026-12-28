//! Creates, inspects and removes the git worktrees sessions and delegates run in,
//! and resolves a launch directory to its project, by running the `git`
//! program (`docs/architecture.md`).

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use contract::ErrorCode;
use support::clock::Clock;

/// The shared bound for Git commands in worktree operations.
pub const DELEGATE_WORKTREE_BOUND: Duration = Duration::from_secs(120);

/// How long a workspace identity read may run before it is skipped or refused.
const WORKSPACE_IDENTITY_BOUND: Duration = Duration::from_secs(10);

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

/// The root commits reachable from `HEAD`, in the form the durable identity
/// event records. A shallow, empty or non-git workspace, and a read that
/// exceeds its bound, has no identity to record.
pub fn root_commits(path: &Path) -> Option<Vec<String>> {
    root_commits_cancelled(path, &AtomicBool::new(false))
}

/// The root commits reachable from `HEAD`, unless `cancel` is set while Git
/// is running. Cancellation kills and reaps that child before returning.
pub fn root_commits_cancelled(path: &Path, cancel: &AtomicBool) -> Option<Vec<String>> {
    root_commits_with_cancel(
        "git",
        &support::clock::System,
        WORKSPACE_IDENTITY_BOUND,
        path,
        cancel,
    )
}

/// The clock- and program-injected root read, for bounded-read tests.
#[cfg(test)]
fn root_commits_with(
    program: &str,
    clock: &dyn Clock,
    bound: Duration,
    path: &Path,
) -> Option<Vec<String>> {
    root_commits_with_cancel(program, clock, bound, path, &AtomicBool::new(false))
}

/// The clock-, program- and cancellation-injected root read.
fn root_commits_with_cancel(
    program: &str,
    clock: &dyn Clock,
    bound: Duration,
    path: &Path,
    cancel: &AtomicBool,
) -> Option<Vec<String>> {
    let started = clock.now();
    let shallow = run_identity_command(IdentityCommand {
        program,
        clock,
        started,
        bound,
        path,
        args: &["rev-parse", "--is-shallow-repository"],
        input: None,
        cancel: Some(cancel),
    })
    .ok()??;
    if shallow.status.success() && String::from_utf8_lossy(&shallow.stdout).trim() == "true" {
        return None;
    }
    let roots = run_identity_command(IdentityCommand {
        program,
        clock,
        started,
        bound,
        path,
        args: &["rev-list", "--max-parents=0", "HEAD"],
        input: None,
        cancel: Some(cancel),
    })
    .ok()??;
    if !roots.status.success() || cancel.load(Ordering::SeqCst) {
        return None;
    }
    let text = String::from_utf8(roots.stdout).ok()?;
    let mut roots: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .map(str::to_lowercase)
        .collect();
    roots.sort();
    roots.dedup();
    (!roots.is_empty()).then_some(roots)
}

/// A process output pipe drained while the child runs, so a large root list
/// cannot fill a pipe and stall the bounded wait.
type OutputReader = JoinHandle<io::Result<Vec<u8>>>;

fn output_reader<R: Read + Send + 'static>(mut pipe: R) -> io::Result<OutputReader> {
    std::thread::Builder::new()
        .name("fiber-git-identity-output".to_owned())
        .spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).map(|_| bytes)
        })
}

fn read_output(reader: OutputReader) -> io::Result<Vec<u8>> {
    reader
        .join()
        .map_err(|_| io::Error::other("git output reader panicked"))?
}

/// A bounded Git invocation and its cancellation signal.
struct IdentityCommand<'a> {
    program: &'a str,
    clock: &'a dyn Clock,
    started: std::time::Instant,
    bound: Duration,
    path: &'a Path,
    args: &'a [&'a str],
    input: Option<&'a [u8]>,
    cancel: Option<&'a AtomicBool>,
}

/// Runs one bounded Git identity command, using `started` as the common
/// deadline for a multi-command root read. `None` means cancellation.
fn run_identity_command(command: IdentityCommand<'_>) -> io::Result<Option<Output>> {
    let IdentityCommand {
        program,
        clock,
        started,
        bound,
        path,
        args,
        input,
        cancel,
    } = command;
    if cancel.is_some_and(|cancel| cancel.load(Ordering::SeqCst)) {
        return Ok(None);
    }
    let mut command = support::git::command(program);
    command
        .arg("-C")
        .arg(path)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = support::spawn::spawn(&mut command)?;
    let stdout = match child
        .stdout
        .take()
        .and_then(|pipe| output_reader(pipe).ok())
    {
        Some(reader) => reader,
        None => {
            stop_identity_child(&mut child);
            return Err(io::Error::other("could not read git stdout"));
        }
    };
    let stderr = match child
        .stderr
        .take()
        .and_then(|pipe| output_reader(pipe).ok())
    {
        Some(reader) => reader,
        None => {
            stop_identity_child(&mut child);
            drop(read_output(stdout));
            return Err(io::Error::other("could not read git stderr"));
        }
    };
    let input_error = if let Some(input) = input {
        match child.stdin.take() {
            Some(mut stdin) => stdin.write_all(input).err(),
            None => Some(io::Error::other("git stdin was not available")),
        }
    } else {
        None
    };

    let mut first_poll = true;
    let status = loop {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::SeqCst)) {
            stop_identity_child(&mut child);
            drop(read_output(stdout));
            drop(read_output(stderr));
            return Ok(None);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                stop_identity_child(&mut child);
                drop(read_output(stdout));
                drop(read_output(stderr));
                return Err(error);
            }
        }
        let elapsed = clock.now().saturating_duration_since(started);
        if elapsed >= bound {
            stop_identity_child(&mut child);
            drop(read_output(stdout));
            drop(read_output(stderr));
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "git command did not finish before its bound",
            ));
        }
        let interval = if first_poll {
            first_poll = false;
            Duration::from_millis(1)
        } else {
            Duration::from_millis(10)
        };
        clock.sleep(interval.min(bound.saturating_sub(elapsed)));
    };
    let stdout = read_output(stdout)?;
    let stderr = read_output(stderr)?;
    if status.success()
        && let Some(source) = input_error
    {
        return Err(source);
    }
    Ok(Some(Output {
        status,
        stdout,
        stderr,
    }))
}

/// Stops and reaps an identity-check child on cancellation or timeout.
fn stop_identity_child(child: &mut Child) {
    match child.kill() {
        Ok(()) | Err(_) => {}
    }
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
}

/// What `check_identity` found at the existing workspace path.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// The path has no git repository sharing a recorded root.
    #[error("{path} now holds a different repository")]
    DifferentRepository {
        /// The workspace path whose repository identity changed.
        path: PathBuf,
    },
    /// Git could not complete the identity check.
    #[error(transparent)]
    Failed(#[from] Error),
}

/// Whether the repository at `path` still contains any recorded root commit.
/// An empty list passes without starting Git, preserving legacy sessions.
pub fn check_identity(path: &Path, recorded: &[String]) -> Result<(), IdentityError> {
    check_identity_with(
        "git",
        &support::clock::System,
        WORKSPACE_IDENTITY_BOUND,
        path,
        recorded,
    )
}

/// The clock- and program-injected identity check, for bounded-read tests.
fn check_identity_with(
    program: &str,
    clock: &dyn Clock,
    bound: Duration,
    path: &Path,
    recorded: &[String],
) -> Result<(), IdentityError> {
    if recorded.is_empty() {
        return Ok(());
    }
    let mut input = Vec::new();
    for root in recorded {
        input.extend_from_slice(root.as_bytes());
        input.push(b'\n');
    }
    let started = clock.now();
    let output = run_identity_command(IdentityCommand {
        program,
        clock,
        started,
        bound,
        path,
        args: &["cat-file", "--batch-check"],
        input: Some(&input),
        cancel: None,
    })
    .map_err(|source| {
        IdentityError::Failed(command_failed(path, "cat-file --batch-check", source))
    })?
    .ok_or_else(|| {
        IdentityError::Failed(Error::Git {
            path: path.to_owned(),
            command: "cat-file --batch-check".to_owned(),
            stderr: "identity check was cancelled".to_owned(),
        })
    })?;
    if output.status.success()
        && String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line.split_ascii_whitespace().nth(1) == Some("commit"))
    {
        return Ok(());
    }
    Err(IdentityError::DifferentRepository {
        path: path.to_owned(),
    })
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
