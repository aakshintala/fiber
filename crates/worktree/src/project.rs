//! A workspace's project: git's shared directory inside a repository,
//! otherwise the launch directory itself.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The maximum time the `rev-parse` probe gets to exit.
const GIT_PROBE_BOUND: Duration = Duration::from_secs(2);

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
    resolve_project_with_clock(launch, &support::clock::System)
}

/// Resolves a project's identity using the supplied clock for the bounded git probe.
fn resolve_project_with_clock(launch: &Path, clock: &dyn support::clock::Clock) -> Project {
    let direct =
        support::git::common_dir_above(launch).filter(|common| support::git::is_bare(common));
    let (identity, in_repository) = match direct {
        Some(common) => (common, true),
        None => {
            let mut command = support::git::command("git");
            command.arg("-C").arg(launch).args([
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
            ]);
            let common = support::git::output_bounded(&mut command, GIT_PROBE_BOUND, clock);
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

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;
