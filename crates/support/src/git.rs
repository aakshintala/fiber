//! A `git` command with the scrubbed environment and bounded readers for
//! repository pointers.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use crate::clock::Clock;

/// The most bytes read from a `.git` or `commondir` pointer.
const MAX_GITFILE_BYTES: usize = 512;
const OUTPUT_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// Read a single git pointer target: the common directory for `dir`'s `.git`.
/// Returns `None` when any pointer cannot be verified without following a
/// symlink, exceeds the bound, or escapes a `.git` directory.
pub fn read_gitdir_pointer(dir: &Path) -> Option<PathBuf> {
    let git = dir.join(".git");
    let meta = std::fs::symlink_metadata(&git).ok()?;
    if meta.is_dir() {
        return git.canonicalize().ok().filter(|path| path.is_dir());
    }
    // removed: read_bounded opens with NOFOLLOW and returns None for non-regular files,
    // so separate symlink and file-type checks here are redundant too.
    let target = parse_pointer(&read_pointer(&git)?, "gitdir: ")?;
    let gitdir = dir.join(target).canonicalize().ok()?;
    if !gitdir.is_dir() || !under_dot_git(&gitdir) {
        return None;
    }
    let commondir = gitdir.join("commondir");
    match std::fs::symlink_metadata(&commondir) {
        Ok(_) => {
            let target = parse_pointer(&read_pointer(&commondir)?, "")?;
            let common = gitdir.join(target).canonicalize().ok()?;
            (common.is_dir() && under_dot_git(&common)).then_some(common)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            gitdir.is_dir().then_some(gitdir)
        }
        // Any other I/O error leaves the repository unverified, so the
        // reader declines and the caller falls back (plan Interfaces).
        Err(_) => None,
    }
}

/// Find the nearest verified `.git` directory at or above `start`.
pub fn common_dir_above(start: &Path) -> Option<PathBuf> {
    if !std::fs::metadata(start).ok()?.is_dir() {
        return None;
    }
    let mut current = start.to_path_buf();
    loop {
        match std::fs::symlink_metadata(current.join(".git")) {
            Ok(_) => return read_gitdir_pointer(&current),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        if is_bare(&current) || !current.pop() {
            return None;
        }
    }
}

fn under_dot_git(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == ".git")
}

fn parse_pointer(bytes: &[u8], prefix: &str) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') {
        return None;
    }
    let target = line.strip_prefix(prefix)?;
    (!target.is_empty()).then(|| target.to_owned())
}

fn read_pointer(path: &Path) -> Option<Vec<u8>> {
    let bytes = read_bounded(path, MAX_GITFILE_BYTES)?;
    (bytes.len() <= MAX_GITFILE_BYTES).then_some(bytes)
}

/// Read at most `bound + 1` bytes from a regular file without following a symlink.
pub fn read_bounded(path: &Path, bound: usize) -> Option<Vec<u8>> {
    read_limited(path, bound.saturating_add(1))
}

/// Read at most `limit` bytes from a regular file without following a symlink.
fn read_limited(path: &Path, limit: usize) -> Option<Vec<u8>> {
    use rustix::fs::OFlags;
    let flags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NONBLOCK);
    let fd: std::os::fd::OwnedFd = rustix::fs::open(path, flags, rustix::fs::Mode::empty()).ok()?;
    let file = std::fs::File::from(fd);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(u64::try_from(limit).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// The private directory holding one command's regular-file outputs.
struct OutputFiles {
    directory: PathBuf,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl OutputFiles {
    /// Creates output files under a private temporary directory.
    fn create() -> io::Result<(Self, File, File)> {
        let directory = create_output_directory(|| {
            std::env::temp_dir().join(crate::mint("fiber-git-output-"))
        })?;
        let files = Self {
            stdout: directory.join("stdout"),
            stderr: directory.join("stderr"),
            directory,
        };
        let stdout = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&files.stdout)?;
        let stderr = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&files.stderr)?;
        Ok((files, stdout, stderr))
    }

    /// Reads only the bytes present when collection starts. Later writes by
    /// an outside descriptor holder cannot extend the captured output.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let len = usize::try_from(fs::metadata(path)?.len()).unwrap_or(usize::MAX);
        read_limited(path, len).ok_or_else(|| io::Error::other("could not read git output"))
    }

    /// Builds a command's captured output from the files it wrote.
    fn collect(&self, status: std::process::ExitStatus) -> io::Result<Output> {
        Ok(Output {
            status,
            stdout: self.read(&self.stdout)?,
            stderr: self.read(&self.stderr)?,
        })
    }
}

/// Creates a private output directory, retrying only when a candidate exists.
fn create_output_directory(mut candidate: impl FnMut() -> PathBuf) -> io::Result<PathBuf> {
    const DIRECTORY_TRIES: usize = 32;

    for _ in 0..DIRECTORY_TRIES {
        let path = candidate();
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free temporary directory for git output",
    ))
}

impl Drop for OutputFiles {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.directory).unwrap_or(());
    }
}

/// Whether a directory carries the markers of a bare repository: `HEAD` as a
/// file with `objects/` and `refs/` beside it. A marker that exists as a
/// symlink counts, so a symlinked marker is unsafe exactly as a real one is.
pub fn is_bare(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join("HEAD"))
        .is_ok_and(|meta| meta.is_file() || meta.file_type().is_symlink())
        && std::fs::symlink_metadata(dir.join("objects"))
            .is_ok_and(|meta| meta.is_dir() || meta.file_type().is_symlink())
        && std::fs::symlink_metadata(dir.join("refs"))
            .is_ok_and(|meta| meta.is_dir() || meta.file_type().is_symlink())
}

/// A `git` command with the scrubbed environment: `core.fsmonitor` off
/// (`-c core.fsmonitor=false`), `GIT_OPTIONAL_LOCKS` and
/// `GIT_TERMINAL_PROMPT` pinned to `0`, and `GIT_DIR`, `GIT_WORK_TREE`,
/// `GIT_COMMON_DIR` and `GIT_INDEX_FILE` removed, so the caller's
/// environment cannot redirect the invocation. Hooks are off
/// (`-c core.hooksPath=/dev/null`); only [`hooked_command`] builds runs them.
/// Standard input is null; a caller may override stdin, stdout or stderr.
pub fn command(program: &str) -> Command {
    let mut command = hooked_command(program);
    command.args(["-c", "core.hooksPath=/dev/null"]);
    command
}

/// Runs a git command with file-backed output, so an inherited stdout or
/// stderr descriptor cannot hold this caller after the command exits.
pub fn output(command: &mut Command) -> io::Result<Output> {
    let (files, stdout, stderr) = OutputFiles::create()?;
    let status = command
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()?
        .wait()?;
    files.collect(status)
}

/// Runs git with file-backed output and returns a timed-out error if its leader
/// has not exited within `bound`. Its process group is killed on timeout.
pub fn output_bounded(
    command: &mut Command,
    bound: Duration,
    clock: &dyn Clock,
) -> io::Result<Output> {
    let (files, stdout, stderr) = OutputFiles::create()?;
    command.process_group(0);
    let mut child = command
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()?;
    let started = clock.now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                stop_process_group(&mut child);
                return Err(error);
            }
        }
        let elapsed = clock.now().saturating_duration_since(started);
        if elapsed >= bound {
            stop_process_group(&mut child);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "git command did not finish before its bound",
            ));
        }
        clock.sleep(OUTPUT_POLL_INTERVAL.min(bound.saturating_sub(elapsed)));
    };
    files.collect(status)
}

/// Kills and reaps a bounded command's process group after an error or timeout.
fn stop_process_group(child: &mut Child) {
    match crate::group::signal(child.id(), rustix::process::Signal::KILL) {
        Ok(()) | Err(_) => {}
    }
    match child.kill() {
        Ok(()) | Err(_) => {}
    }
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
}

/// A `git` command that runs the repository's hooks: only `git worktree add`
/// is built this way (`post-checkout`, which Git LFS needs).
pub fn hooked_command(program: &str) -> Command {
    let mut command = Command::new(program);
    // The macOS Git shim can orphan xcodebuild in Fiber's foreground group; isolate it so it cannot block teardown.
    command.process_group(0);
    command
        .args(["-c", "core.fsmonitor=false"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null());
    command
}

#[cfg(test)]
#[path = "git_tests.rs"]
mod tests;
