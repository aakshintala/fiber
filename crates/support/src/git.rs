//! A `git` command with the scrubbed environment and bounded readers for
//! repository pointers.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// The most bytes read from a `.git` or `commondir` pointer.
const MAX_GITFILE_BYTES: usize = 512;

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
    file.take(bound as u64 + 1).read_to_end(&mut bytes).ok()?;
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
        const DIRECTORY_TRIES: usize = 32;

        let mut tried = 0;
        let directory = loop {
            if tried == DIRECTORY_TRIES {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "no free temporary directory for git output",
                ));
            }
            tried += 1;
            let candidate = std::env::temp_dir().join(crate::mint("fiber-git-output-"));
            match fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        };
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

    /// Reads only the bytes present when collection starts. The file size
    /// supplies `read_bounded`'s limit, so later writes by an outside
    /// descriptor holder cannot turn capture into a wait for EOF.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let len = fs::metadata(path)?.len();
        if len == 0 {
            return Ok(Vec::new());
        }
        let bound = usize::try_from(len - 1).unwrap_or(usize::MAX - 1);
        read_bounded(path, bound).ok_or_else(|| io::Error::other("could not read git output"))
    }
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
    Ok(Output {
        status,
        stdout: files.read(&files.stdout)?,
        stderr: files.read(&files.stderr)?,
    })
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
