//! `recent.jsonl` at the top of Fiber home (`docs/state.md`, "What each part holds"): one JSON line per session that exited. A session
//! appends its own row as it exits; the hub appends a crashed session's.
//! Nothing rewrites the file, and every reader skips a row whose session
//! directory is gone.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(test)]
use std::sync::MutexGuard;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;

use contract::ErrorCode;
use contract::SessionId;
use contract::clock::Clock;
use contract::events::SessionStatus;
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use support::lock;

/// The rows `recent` answers with per page.
pub(crate) const RECENT_PAGE: usize = 50;

/// The newest rows the hub reads at start.
pub(crate) const RECENT_KEEP: usize = 100;

/// How a session's process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Left {
    /// Its log ends in `fiber_exited` or `rewound`.
    Exited,
    /// Anything else: the process died.
    Crashed,
}

/// One line of `recent.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentRow {
    /// The session.
    pub session_id: SessionId,
    /// When it exited, in milliseconds since the epoch.
    pub ts: u64,
    /// The project's key: the name of its `projects/<key>` directory.
    pub project: String,
    /// The workspace path.
    pub workspace: String,
    /// The session's name or first prompt, or `""` when neither exists.
    pub name: String,
    /// How it ended.
    pub how: Left,
    /// What it stopped on: its last `session_status` payload, absent when
    /// it never wrote one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<SessionStatus>,
    /// Whether the session is archived (`docs/invocation.md`,
    /// "Archiving"): omitted when false, so ordinary rows read and write
    /// as before, and a row from an older build reads as not archived.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

impl RecentRow {
    /// Cuts both names to the stored-name limit (`docs/tools.md`, "Naming
    /// the session"): a session's status can carry a whole first prompt,
    /// and rows written by older builds do.
    fn clean(&mut self) {
        self.name = log::clean_name(&self.name);
        if let Some(status) = &mut self.status {
            status.name = log::clean_name(&status.name);
        }
    }

    /// Whether the session exited waiting on a person: the hub lists it
    /// as waiting (`docs/invocation.md`, "Lifecycle").
    pub(crate) fn waiting(&self) -> bool {
        self.how == Left::Exited && self.status.as_ref().is_some_and(is_waiting)
    }

    /// Whether the session was a delegate: its status names a parent.
    /// Delegates are never in the feed, so `recent` skips them too.
    pub(crate) fn delegate(&self) -> bool {
        self.status.as_ref().is_some_and(is_delegate)
    }

    /// The session directory named by this row's project key. Listing uses
    /// the persisted key and its legacy path, not the opening event: the
    /// workspace is not a prerequisite for listing an exited row.
    fn located_dir(&self, home: &Path) -> Option<(String, PathBuf)> {
        log::find_session_in_project(home, &self.project, &self.session_id)
    }
}

/// Whether `status` is waiting on a person.
pub(crate) fn is_waiting(status: &SessionStatus) -> bool {
    matches!(status.state, contract::events::SessionState::Waiting { .. })
}

/// Whether `status` names a parent: the session is a delegate.
pub(crate) fn is_delegate(status: &SessionStatus) -> bool {
    status.parent.is_some()
}

/// What can go wrong appending an exited row: the session's log is
/// unaffected, only its `recent.jsonl` listing.
#[derive(Debug, thiserror::Error)]
pub enum RecentError {
    /// Writing `recent.jsonl` failed.
    #[error("{}: {source}", path.display())]
    Write {
        /// The file the row could not be appended to.
        path: PathBuf,
        /// Why the append failed.
        source: io::Error,
    },
}

impl RecentError {
    /// The code from `docs/errors.md`: a filesystem failure.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Write { .. } => ErrorCode::IoFailed,
        }
    }
}

/// Appends `row` to `home`'s `recent.jsonl` as one write of one line on a
/// file opened for append, created mode 0600 (`docs/state.md`, "Concurrent
/// access"). Every writer goes through here, so no row stores a name over
/// the stored-name limit.
pub fn append(home: &Path, row: &RecentRow) -> io::Result<()> {
    let mut row = row.clone();
    row.clean();
    let bytes = serde_json::to_vec(&row)?;
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path(home))?;
    support::framing::write_line(&mut file, &bytes)
}

/// One parsed line with its names cut, or `None` when it does not parse.
fn parse_row(line: &[u8]) -> Option<RecentRow> {
    let mut row: RecentRow = serde_json::from_slice(line).ok()?;
    row.clean();
    Some(row)
}

/// The parsed rows of one home's `recent.jsonl`, read once and then only
/// past where the last read ended: a request never reads the whole file
/// again. Each line is read and its names cut on its own, so an old file
/// with long names costs one line of memory at a time.
#[doc(hidden)]
#[derive(Debug)]
pub struct RecentIndex {
    path: PathBuf,
    held: Mutex<Option<Held>>,
}

/// What [`RecentIndex`] has read so far.
struct Held {
    /// Kept open, so its inode is not reused while the rows are held.
    file: File,
    /// The bytes read: always the end of a complete line.
    end: u64,
    /// The digest of those `end` bytes.
    read: Context,
    /// The file as it was when the bytes were last read or checked.
    stamp: Stamp,
    rows: Vec<RecentRow>,
}

impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Held")
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

/// What changes when a file is written: its length, modification time and
/// change time.
type Stamp = (u64, i64, i64, i64, i64);

fn stamp(found: &Metadata) -> Stamp {
    (
        found.len(),
        found.mtime(),
        found.mtime_nsec(),
        found.ctime(),
        found.ctime_nsec(),
    )
}

impl Held {
    /// Whether `found`, the file now at the path, is the one read and still
    /// starts with the bytes read. Nothing in Fiber rewrites the file; a
    /// replaced, shortened or overwritten one is read again from its start.
    /// The bytes read are checked only when the file has been written since.
    fn reads(&self, found: &Metadata) -> bool {
        self.file.metadata().is_ok_and(|held| {
            (held.dev(), held.ino()) == (found.dev(), found.ino()) && found.len() >= self.end
        }) && (stamp(found) == self.stamp || self.unchanged().unwrap_or(false))
    }

    /// Whether the first `end` bytes are still the ones read, hashed a
    /// chunk at a time and not parsed.
    fn unchanged(&self) -> io::Result<bool> {
        let mut now = Context::new(&SHA256);
        let mut file = &self.file;
        file.seek(SeekFrom::Start(0))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file.take(self.end));
        loop {
            let chunk = reader.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            now.update(chunk);
            let len = chunk.len();
            reader.consume(len);
        }
        Ok(now.finish().as_ref() == self.read.clone().finish().as_ref())
    }

    /// Reads the complete lines appended since the last read, and returns
    /// the row of a last line with no newline yet, which is not kept.
    fn advance(&mut self) -> io::Result<Option<RecentRow>> {
        self.file.seek(SeekFrom::Start(self.end))?;
        let mut reader = BufReader::new(&self.file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            if line.last() != Some(&b'\n') {
                return Ok(parse_row(&line));
            }
            self.end += read as u64;
            self.read.update(&line);
            self.rows.extend(parse_row(&line));
        }
    }
}

impl RecentIndex {
    /// The index of `home`'s `recent.jsonl`, nothing read yet.
    pub fn new(home: &Path) -> Self {
        Self {
            path: path(home),
            held: Mutex::new(None),
        }
    }

    /// Every row in file order; a line that does not parse is skipped, and
    /// a missing or unreadable file is empty.
    pub fn rows(&self) -> Vec<RecentRow> {
        let mut held = lock(&self.held);
        let Ok(found) = fs::metadata(&self.path) else {
            *held = None;
            return Vec::new();
        };
        let mut current = match held.take().filter(|held| held.reads(&found)) {
            Some(current) => current,
            None => match File::open(&self.path) {
                Ok(file) => Held {
                    file,
                    end: 0,
                    read: Context::new(&SHA256),
                    stamp: stamp(&found),
                    rows: Vec::new(),
                },
                Err(_) => return Vec::new(),
            },
        };
        // Taken before the read, so a write during it is checked next time.
        current.stamp = stamp(&found);
        let Ok(unfinished) = current.advance() else {
            return Vec::new();
        };
        let mut rows = current.rows.clone();
        rows.extend(unfinished);
        *held = Some(current);
        rows
    }

    /// Tests only: holds every read back until the guard drops.
    #[cfg(test)]
    pub(crate) fn stall(&self) -> MutexGuard<'_, impl Sized + use<>> {
        lock(&self.held)
    }
}

/// Every row of `home`'s `recent.jsonl`, read afresh.
#[cfg(test)]
pub(crate) fn read_all(home: &Path) -> Vec<RecentRow> {
    RecentIndex::new(home).rows()
}

/// The latest row of each session, newest file entry first.
pub(crate) fn newest_first(rows: Vec<RecentRow>) -> Vec<RecentRow> {
    let mut seen = BTreeSet::new();
    rows.into_iter()
        .rev()
        .filter(|row| seen.insert(row.session_id.clone()))
        .collect()
}

/// Why a page could not be answered.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PageError {
    /// `before` names no session in the list.
    UnknownBefore,
}

/// Every exited session, newest first, newest row per session only:
/// delegates' rows and rows whose directory is gone are skipped; with
/// `project`, only that key.
#[cfg(test)]
pub(crate) fn listed(home: &Path, project: Option<&str>) -> Vec<RecentRow> {
    listed_from_rows(&project_dirs(home), read_all(home), project)
}

/// One directory snapshot for all the lookups in an answer.
pub(crate) fn project_dirs(home: &Path) -> log::ProjectDirs {
    log::ProjectDirs::read(home)
}

/// The visible recent rows derived from an already loaded file snapshot.
pub(crate) fn listed_from_rows(
    projects: &log::ProjectDirs,
    rows: Vec<RecentRow>,
    project: Option<&str>,
) -> Vec<RecentRow> {
    let mut legacy_matches = BTreeMap::new();
    newest_first(rows)
        .into_iter()
        .filter(|row| !row.delegate())
        .filter(|row| {
            project.is_none_or(|key| {
                row.project == key
                    || (log::legacy_slug(&row.project).is_none()
                        && *legacy_matches
                            .entry(row.project.clone())
                            .or_insert_with(|| projects.legacy_marker_matches(key, &row.project)))
            })
        })
        .filter_map(|mut row| {
            let (physical_key, _) =
                projects.find_session_in_project(&row.project, &row.session_id)?;
            row.project = physical_key;
            Some(row)
        })
        .filter(|row| project.is_none_or(|key| row.project == key))
        .collect()
}

/// Sessions to auto-archive from one newest-first snapshot. Workspace
/// metadata is read once for each eligible row; only NotFound means absent.
pub(crate) fn archive_candidates(
    rows: &[RecentRow],
    project: Option<&str>,
    keep: usize,
    running: &BTreeSet<String>,
    mut workspace_stat: impl FnMut(&str) -> io::Result<()>,
) -> BTreeSet<SessionId> {
    let mut missing = BTreeSet::new();
    for row in rows {
        if row.archived
            || row.how != Left::Exited
            || running.contains(row.session_id.as_str())
            || project.is_some_and(|key| row.project != key)
        {
            continue;
        }
        if !row.workspace.is_empty()
            && workspace_stat(&row.workspace)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            missing.insert(row.session_id.clone());
        }
    }
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut selected = missing;
    for row in rows {
        if row.archived
            || row.how != Left::Exited
            || row.delegate()
            || running.contains(row.session_id.as_str())
            || project.is_some_and(|key| row.project != key)
        {
            continue;
        }
        let ordinal = seen.entry(&row.project).or_default();
        *ordinal += 1;
        if keep > 0 && *ordinal > keep {
            selected.insert(row.session_id.clone());
        }
    }
    selected
}

/// One page of exited sessions and the query's total, from one read of
/// `recent.jsonl`: a row written mid-answer cannot make them disagree.
/// The page starts after `before`'s row; the total counts every row the
/// pages walk, whatever `before` and the page hold. With `archived`, only
/// archived rows are listed; without it, archived rows are left out. The
/// filter applies to each session's newest row, so an older unarchived
/// row never resurrects an archived session; `before` is resolved in the
/// filtered list, so a filtered-out `before` is unknown.
#[cfg(test)]
pub(crate) fn page_with_total(
    home: &Path,
    before: Option<&str>,
    project: Option<&str>,
    running: &BTreeSet<String>,
    archived: bool,
) -> Result<(Vec<RecentRow>, usize), PageError> {
    page_from_rows(listed(home, project), before, running, archived)
}

/// A page from the loaded listing rows; unlike [`page_with_total`], this
/// does not reopen `recent.jsonl`.
pub(crate) fn page_from_rows(
    rows: Vec<RecentRow>,
    before: Option<&str>,
    running: &BTreeSet<String>,
    archived: bool,
) -> Result<(Vec<RecentRow>, usize), PageError> {
    let listed: Vec<RecentRow> = rows
        .into_iter()
        .filter(|row| row.archived == archived)
        .collect();
    let start = match before {
        None => 0,
        Some(before) => {
            listed
                .iter()
                .position(|row| row.session_id.as_str() == before)
                .ok_or(PageError::UnknownBefore)?
                + 1
        }
    };
    let total = listed
        .iter()
        .filter(|row| !running.contains(row.session_id.as_str()))
        .count();
    let rows = listed
        .into_iter()
        .skip(start)
        .filter(|row| !running.contains(row.session_id.as_str()))
        .take(RECENT_PAGE)
        .collect();
    Ok((rows, total))
}

/// The rows the hub seeds its feed from at start: of the newest
/// [`RECENT_KEEP`] rows, each session's newest, when it is crashed or
/// exited waiting, not a delegate, not archived, and its directory is
/// still there.
pub(crate) fn seeds(home: &Path) -> Vec<RecentRow> {
    let rows = match fs::File::open(path(home)) {
        Ok(file) => tail_with(file),
        Err(_) => Vec::new(),
    };
    newest_first(rows)
        .into_iter()
        .filter(|row| !row.delegate())
        .filter(|row| !row.archived)
        .filter(|row| row.how == Left::Crashed || row.waiting())
        .filter_map(|mut row| {
            let (physical_key, _) = row.located_dir(home)?;
            row.project = physical_key;
            Some(row)
        })
        .collect()
}

/// The newest [`RECENT_KEEP`] parsed rows of an open `recent.jsonl`, in
/// file order, newest last: read backward from the tail, so the head is
/// never touched. A line that does not parse is skipped and does not
/// count toward the window; a final line with no newline is a write in
/// progress and is ignored. An empty file or any seek or read error is
/// empty. The seam the counted-reader test drives.
fn tail_with(file: impl Read + Seek) -> Vec<RecentRow> {
    let mut file = file;
    let end = match file.seek(SeekFrom::End(0)) {
        Ok(0) | Err(_) => return Vec::new(),
        Ok(end) => end,
    };
    let (newest_first, _) = super::prompt_history::read_back(
        &mut file,
        end,
        super::prompt_history::CHUNK,
        RECENT_KEEP,
        parse_row,
    )
    .unwrap_or_default();
    newest_first.into_iter().rev().collect()
}

/// How many directory lookups `feed` made: every `follow` connects
/// first, so a stale socket leaves this at 0. Test-only: nextest runs
/// each test in its own process, so the count is race-free.
#[cfg(test)]
pub(crate) static LOOKUPS: AtomicUsize = AtomicUsize::new(0);

/// How many logged-directory lookups resume, rejoin and the granted
/// callers made. Test-only, as above.
#[cfg(test)]
pub(crate) static LOGGED_LOOKUPS: AtomicUsize = AtomicUsize::new(0);

/// Finds session `id`'s directory under any project: its project key
/// and the directory, over [`log::find_session`]. The feed's lookup:
/// a session that crashed before writing a line still gets its crashed
/// row.
pub(crate) fn lookup(home: &Path, id: &SessionId) -> Option<(String, PathBuf)> {
    #[cfg(test)]
    LOOKUPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    log::find_session(home, id)
}

/// Finds session `id`'s logged directory under any project: its project
/// key and the directory, over [`log::find_logged_session`]. The
/// lookup resume, rejoin and the granted callers share, so a log-less
/// directory cannot mask a later log.
pub(crate) fn lookup_logged(home: &Path, id: &SessionId) -> Option<(String, PathBuf)> {
    #[cfg(test)]
    LOGGED_LOOKUPS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    log::find_logged_session(home, id)
}

fn path(home: &Path) -> PathBuf {
    home.join("recent.jsonl")
}

/// Appends `dir`'s exited row to `home`'s `recent.jsonl`: the session's
/// last `session_status` and the clock's time, under its exited name.
/// Writes nothing and returns `Ok(())` when `dir` is not a directory, so
/// a session deleted before it exits leaves nothing behind.
pub fn append_exited(
    home: &Path,
    dir: &Path,
    workspace: &Path,
    status: Option<SessionStatus>,
    clock: &dyn Clock,
) -> Result<(), RecentError> {
    if !log::dir_exists(dir) {
        return Ok(());
    }
    let name = |path: Option<&Path>| {
        path.and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let Ok(session_id) = SessionId::parse(&name(Some(dir))) else {
        return Ok(());
    };
    let row = RecentRow {
        session_id,
        ts: contract::clock::wall_ms(clock.wall()),
        // `projects/<key>/sessions/<id>`: the key names the grandparent.
        project: name(dir.parent().and_then(Path::parent)),
        workspace: workspace.to_string_lossy().into_owned(),
        name: status
            .as_ref()
            .map(|status| status.name.clone())
            .unwrap_or_default(),
        how: Left::Exited,
        status,
        archived: false,
    };
    // A row that cannot be written loses only the listing, not the log.
    append(home, &row).map_err(|source| RecentError::Write {
        path: path(home),
        source,
    })
}

#[cfg(test)]
#[path = "recent_tests.rs"]
mod tests;
