//! A workspace's project: git's shared directory inside a repository,
//! otherwise the launch directory itself.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use support::clock::{Clock, Parker, System};

/// The total time `rev-parse` gets to exit and close stdout.
const GIT_PROBE_BOUND: Duration = Duration::from_secs(2);
/// How often to check whether the `rev-parse` leader exited.
const GIT_PROBE_POLL: Duration = Duration::from_millis(10);

/// A workspace's project and whether git found a repository there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// The project's identity path (`docs/state.md`, "Projects"): git's
    /// shared directory inside a repository, otherwise the launch directory
    /// itself, symlinks resolved.
    pub path: PathBuf,
    /// Whether `git rev-parse` found a repository at the launch directory,
    /// a bare repository and a `.git` directory included.
    pub in_repository: bool,
}

/// The project's identity path (`docs/state.md`, "Projects"), from
/// [`resolve_project`].
pub fn project(launch: &Path) -> PathBuf {
    resolve_project(launch).path
}

/// Resolves the project's identity path (`docs/state.md`, "Projects") by
/// reading a verified `.git` directly, falling back to git's scrubbed
/// `rev-parse` when the direct reader cannot decide. A `.git` directory
/// without the bare markers is not a repository git accepts, so the
/// fallback decides instead of claiming its parent.
pub fn resolve_project(launch: &Path) -> Project {
    let direct =
        support::git::common_dir_above(launch).filter(|common| support::git::is_bare(common));
    let (identity, in_repository) = match direct {
        Some(common) => (common, true),
        None => {
            let mut command = support::git::command("git");
            command
                .arg("-C")
                .arg(launch)
                .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .stderr(Stdio::null());
            let clock = System;
            let common = git_output(&mut command, &clock);
            match common {
                Ok(out) if out.status.success() => (
                    PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n')),
                    true,
                ),
                Ok(_) | Err(_) => (launch.to_path_buf(), false),
            }
        }
    };
    Project {
        path: identity.canonicalize().unwrap_or(identity),
        in_repository,
    }
}

/// Runs `rev-parse` without letting an inherited stdout pipe hold this
/// caller: the leader and its output reader share one bound, and a late
/// reader stays on its own thread after the result falls back.
fn git_output(command: &mut Command, clock: &dyn Clock) -> io::Result<Output> {
    let mut child = command.stdout(Stdio::piped()).spawn()?;
    let Some(mut stdout) = child.stdout.take() else {
        stop_git(&mut child);
        return Err(io::Error::other("git rev-parse stdout was not piped"));
    };
    let (sent, received) = mpsc::channel();
    let wake = Arc::new(Parker::new());
    let reader_wake = Arc::clone(&wake);
    if let Err(error) = thread::Builder::new()
        .name("fiber-git-output".to_owned())
        .spawn(move || {
            let mut bytes = Vec::new();
            let result = stdout.read_to_end(&mut bytes).map(|_| bytes);
            sent.send(result).unwrap_or(());
            reader_wake.bump();
        })
    {
        stop_git(&mut child);
        return Err(error);
    }

    let start = clock.now();
    let end = start.checked_add(GIT_PROBE_BOUND).unwrap_or(start);
    let mut status = None;
    let mut output = None;
    loop {
        let seen = wake.generation();
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(exit)) => status = Some(exit),
                Ok(None) => {}
                Err(error) => {
                    stop_git(&mut child);
                    return Err(error);
                }
            }
        }
        if output.is_none() {
            match received.try_recv() {
                Ok(Ok(bytes)) => output = Some(bytes),
                Ok(Err(error)) => {
                    stop_git(&mut child);
                    return Err(error);
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    stop_git(&mut child);
                    return Err(io::Error::other("git rev-parse output reader stopped"));
                }
            }
        }
        if status.is_some() && output.is_some() {
            let (Some(status), Some(stdout)) = (status.take(), output.take()) else {
                continue;
            };
            return Ok(Output {
                status,
                stdout,
                stderr: Vec::new(),
            });
        }
        if clock.now() >= end {
            stop_git(&mut child);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "git rev-parse did not finish before its bound",
            ));
        }
        wake.park_polled(clock, Some(end), Some(GIT_PROBE_POLL), seen);
    }
}

/// Kills and reaps the git leader on every path that abandons its output.
fn stop_git(child: &mut std::process::Child) {
    child.kill().unwrap_or(());
    let _reaped = child.wait();
}

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;
