//! Owns the session directory (`docs/events.md`, "Writing" and "The session
//! directory"; `docs/state.md`). It is the only thing that opens
//! `events.jsonl`, holds `session.lock`, mints `seq` and decides when to
//! fsync, and it hands every event to whoever is watching.
//!
//! [`Log`] is the writing side, one per session process. [`read`] and
//! [`Watcher`] are the reading side, which `hub` and `doors` may use
//! (`docs/architecture.md`, "The call rules"). [`crash`] installs the
//! panic hook: one crash report under `crashes/` in Fiber home before the
//! process aborts.

// The `diag` module re-exported below shadows the `diag` crate in later
// `use` paths, so the re-exports name the crate through this alias.
extern crate diag as diag_crate;

mod artifact;
pub mod crash;
mod delete;
mod dependents;
mod escalations;
mod export;
#[cfg(test)]
mod fixtures;
mod history;
mod media;
mod name;
mod offsets;
mod read;
mod resolve;
mod scan;
mod search;
mod state_fold;
mod weak_emit;
mod write;

#[cfg(test)]
#[path = "session_dir_tests.rs"]
mod session_dir_tests;

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use contract::{ErrorCode, SessionId};

pub use artifact::{
    OutputRead, Refusal, Unreadable, check_artifact_path, open_artifact, read_output_file,
    replace_output_file,
};
pub use delete::{delete_session, is_plain_dir};
pub use dependents::{Children, dependents};
#[cfg(feature = "alloc-stats")]
pub use diag_crate::alloc_stats;
pub use diag_crate::diag;
pub use diag_crate::usage;
pub use diag_crate::{Rate, RateFold};
pub use escalations::{AllowedEscalation, ShellCall, allowed_escalations, reviewer_shell_calls};
pub use export::export;
pub use history::{Segment, history, history_to, last_line, last_seq};
pub use media::read_media;
pub use name::session_parent;
pub use name::{clean_name, session_display_name, session_name};
pub use read::find_session_dir;
#[cfg(debug_assertions)]
pub use read::lookup_work;
pub use read::{
    Injector, Lines, ProjectDirs, Scan, Watcher, complete_len_of, find_logged_session,
    find_logged_session_in, find_session, find_session_in_project, is_archived, kind_of, last_kind,
    legacy_slug, lines, lines_from, read, tail_lines,
};
pub use resolve::activity_ts;
pub use resolve::{
    explain_missing, explain_missing_removable, most_recent, most_recent_in, opening_ts, resolve,
    resolve_removable,
};
pub use scan::workspace_identified;
pub use scan::{
    FirstLineError, Hold, MalformedWorktree, SessionLock, SessionStarted, Started, last_line_where,
    last_ts, remaining, session_bytes, started_first, started_sessions, started_sessions_in,
    try_hold,
};
pub use search::{Identity, SessionScan};
pub use state_fold::{Fold, Ruled, StateSeed, fold, fold_boundary, fold_from, seed};
pub use weak_emit::WeakEmit;
pub use write::lock_label;
pub use write::{Log, Subscription, cut_joined, cut_notice};

impl std::fmt::Display for FirstLineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Incomplete => "the session's first line is missing or incomplete",
            Self::Corrupt => "the session's first line is corrupt",
        })
    }
}

/// The log's name in a session directory.
const EVENTS: &str = "events.jsonl";
/// The lock file's name in a session directory.
const LOCK: &str = "session.lock";
/// The directory for bytes too large to inline.
const ARTIFACTS: &str = "artifacts";

/// A project's persisted key (`docs/state.md`, "Projects"): its legacy
/// slug followed by the first 16 lowercase hex digits of the SHA-256 of its
/// encoded identity path. `project` has symlinks already resolved.
pub fn project_key(project: &Path) -> String {
    support::project_key::project_key(project)
}

/// The project key a session directory sits under: the name of its
/// grandparent (`projects/<key>/sessions/<id>`); `""` when it has none.
pub fn project_of(dir: &Path) -> String {
    dir.parent()
        .and_then(|sessions| sessions.parent())
        .and_then(|project| project.file_name())
        .map(|key| key.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The session directory of `id` in `project`: `home/projects/<key>/sessions/<id>`,
/// a plain join. Rows in `recent.jsonl` are written by Fiber, so no shape
/// check happens here.
pub fn session_dir(home: &Path, project: &str, id: &SessionId) -> PathBuf {
    home.join("projects")
        .join(project)
        .join("sessions")
        .join(id.as_str())
}

/// Whether the session directory is still there, following links as
/// [`Path::is_dir`] does.
pub fn dir_exists(dir: &Path) -> bool {
    dir.is_dir()
}

/// Whether `dir` sits at `expected`: `dir` canonicalized inside `log`
/// equals the expected path, expressed under a canonical root with normal
/// path components. Do not canonicalize a possibly linked candidate to
/// form `expected`: that would accept a link at or above `dir`. A failed
/// canonicalization is not placed, so the caller keeps its own refusal.
pub fn dir_is_at(dir: &Path, expected: &Path) -> bool {
    std::fs::canonicalize(dir).is_ok_and(|real| real.as_path() == expected)
}

/// A session directory: `sessions/<id>`, holding `events.jsonl`,
/// `session.lock` and `artifacts/` (`docs/events.md`, "The session
/// directory"). The only shape check is [`SessionDir::require_dir`]; the
/// join itself is plain, like [`session_dir`].
pub struct SessionDir(PathBuf);

impl SessionDir {
    /// The session directory of `id` in `sessions`: `sessions/<id>`, a plain
    /// join. No existence check happens here.
    pub fn new(sessions: &Path, id: &SessionId) -> Self {
        Self(session_path(sessions, id))
    }

    /// The log in this session directory.
    pub fn events(&self) -> PathBuf {
        self.0.join(EVENTS)
    }

    /// The directory for bytes too large to inline in this session directory.
    pub fn artifacts(&self) -> PathBuf {
        self.0.join(ARTIFACTS)
    }

    /// The session directory itself, for the existing `&Path` boundaries.
    /// It is never a base for another session-path join.
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Whether the session directory is still there, following links as
    /// [`Path::is_dir`] does. A missing directory, or a regular file in its
    /// place, is [`Error::NotFound`] naming the session directory; any other
    /// metadata failure is [`Error::Io`] naming it.
    pub fn require_dir(&self) -> Result<(), Error> {
        match std::fs::metadata(&self.0) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => Err(Error::NotFound(self.0.clone())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err(Error::NotFound(self.0.clone()))
            }
            Err(source) => Err(Error::Io {
                path: self.0.clone(),
                source,
            }),
        }
    }
}

/// Where a project's session directories live in Fiber home
/// (`docs/state.md`, "Projects"): `projects/<key>/sessions`, the key from
/// [`support::project_key::project_key`].
pub fn sessions_dir(home: &Path, project: &Path) -> PathBuf {
    home.join("projects")
        .join(support::project_key::project_key(project))
        .join("sessions")
}

/// The candidate session directories for a project.
pub type SessionDirs = [PathBuf; 2];

/// The current hashed and unmoved legacy session directories derived from an identity.
pub fn candidate_sessions_dirs(home: &Path, identity: &Path) -> SessionDirs {
    [
        home.join("projects")
            .join(support::project_key::legacy_project_slug(identity))
            .join("sessions"),
        sessions_dir(home, identity),
    ]
}

/// Whether a hashed project directory carries the exact legacy slug marker.
pub fn legacy_marker_matches(project_dir: &Path, legacy_slug: &str) -> bool {
    let marker = project_dir.join("legacy-key");
    std::fs::symlink_metadata(&marker).is_ok_and(|meta| meta.file_type().is_file())
        && std::fs::read(marker).is_ok_and(|bytes| bytes == legacy_slug.as_bytes())
}

/// Where the sessions of the project named by `key` live in Fiber home:
/// `projects/<key>/sessions`. `None` when `key` is not one normal path
/// component, so a path never leaves `projects/`. Callers holding only a
/// worktree path use this after reading the key off it; the join stays in
/// `log` (`docs/architecture.md`, rule 3).
pub fn sessions_dir_for_key(home: &Path, key: &str) -> Option<PathBuf> {
    // Checked before any path is built from it, so a path never leaves
    // `projects/`.
    let mut parts = Path::new(key).components();
    if !matches!(parts.next(), Some(std::path::Component::Normal(_))) || parts.next().is_some() {
        return None;
    }
    Some(home.join("projects").join(key).join("sessions"))
}

/// What can go wrong opening, writing or reading a session.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Another writer holds the session's lock.
    #[error("session {session} is held by {holder}; only one Fiber process may write a session")]
    Held {
        /// The session.
        session: String,
        /// Who holds it, such as `process 4242`.
        holder: String,
    },
    /// An earlier write or fsync failed, so the log refuses to write more.
    /// Reopening the session carries on from its last complete line.
    #[error(
        "session {session} stopped writing after a failed write ({cause}); reopen it to carry on"
    )]
    Poisoned {
        /// The session.
        session: String,
        /// The failure that stopped it.
        cause: String,
    },
    /// The session ended: nothing more is written to its log.
    #[error("session {session} has ended; nothing more is written to it")]
    Ended {
        /// The session.
        session: String,
    },
    /// The session directory, or its log, does not exist.
    #[error("no session at {0}")]
    NotFound(PathBuf),
    /// A session selector did not match a session.
    #[error("no session matching {0}")]
    SelectorNotFound(String),
    /// A selector naming a delegate, which only its parent acts on.
    #[error("{id} is a delegate of session {parent}; use the parent's id")]
    Delegate {
        /// The delegate.
        id: String,
        /// Its parent.
        parent: String,
    },
    /// A selector naming another project's session.
    #[error("no session matching {selector} in this project; it belongs to another project, so run the command from {}", dir.display())]
    OtherProject {
        /// The selector.
        selector: String,
        /// The other project's directory.
        dir: PathBuf,
    },
    /// A selector naming a session of a project whose directory is gone.
    #[error("no session matching {selector} in this project; its directory {} is gone, so it can be opened or deleted from Home's session list (run `fiber`)", dir.display())]
    ProjectGone {
        /// The selector.
        selector: String,
        /// The directory that is gone.
        dir: PathBuf,
    },
    /// A `--resume` selector matching more than one session.
    #[error("\"{selector}\" matches more than one session: {}", matches.join(", "))]
    Ambiguous {
        /// The selector.
        selector: String,
        /// The matching ids, sorted.
        matches: Vec<String>,
    },
    /// The export target already exists: an export writes a new directory.
    #[error("{0} already exists; export writes a new directory")]
    Exists(PathBuf),
    /// A history pointer names a line no log holds: a fork or rewind
    /// point past its log's end, or a chain that repeats a session
    /// (`docs/events.md`, "Rewind"). A log whose last line gives no
    /// boundary, such as a torn-only log or a last line with no `seq`,
    /// is one too.
    #[error("{path}: {reason}")]
    Pointer {
        /// The log the pointer was read from.
        path: PathBuf,
        /// Why it names no line.
        reason: String,
    },
    /// A complete line in the log is not an event line.
    #[error("{path}, line {line}: {source}")]
    Unreadable {
        /// The log.
        path: PathBuf,
        /// The line's number, from 1.
        line: usize,
        /// Why it did not parse.
        source: serde_json::Error,
    },
    /// An event could not be written as JSON.
    #[error("cannot write an event as JSON: {0}")]
    Encode(#[from] serde_json::Error),
    /// The file system refused.
    #[error("{path}: {source}")]
    Io {
        /// The file or directory.
        path: PathBuf,
        /// The failure.
        source: io::Error,
    },
}

impl Error {
    /// The stable code a consumer switches on (`docs/errors.md`,
    /// "Registry").
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Held { .. } => ErrorCode::SessionHeld,
            Self::Ended { .. } => ErrorCode::Closing,
            Self::NotFound(_)
            | Self::SelectorNotFound(_)
            | Self::Delegate { .. }
            | Self::OtherProject { .. }
            | Self::ProjectGone { .. } => ErrorCode::SessionNotFound,
            Self::Ambiguous { .. } | Self::Exists(_) => ErrorCode::Usage,
            // Only a failed write or fsync stops a log.
            Self::Poisoned { .. } | Self::Io { .. } => ErrorCode::IoFailed,
            Self::Unreadable { .. } | Self::Encode(_) | Self::Pointer { .. } => {
                ErrorCode::LogCorrupt
            }
        }
    }
}

/// Wraps an I/O failure with the path it happened on.
fn io_at(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_owned(),
        source,
    }
}

/// Opens the log in the session directory `dir`: the one open every other
/// reader goes through. A missing log is [`Error::NotFound`] naming the
/// session directory; any other failure is [`Error::Io`] naming the log.
pub(crate) fn open_log(dir: &Path) -> Result<File, Error> {
    let path = dir.join(EVENTS);
    File::open(&path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            Error::NotFound(dir.to_owned())
        } else {
            io_at(&path)(error)
        }
    })
}

/// The session directory of `id` in `sessions`.
fn session_path(sessions: &Path, id: &SessionId) -> PathBuf {
    sessions.join(id.as_str())
}
