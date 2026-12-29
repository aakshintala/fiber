//! The protected paths across confined shell calls (`docs/sandbox.md`,
//! "What it cannot do" and the restore the sandbox promises): the shared
//! `.git/config` and hooks, each registered worktree's `.git` pointer and
//! workspace-local `.fiber/`. One baseline per project lives under Fiber
//! home; each confined call ends by comparing the paths against it,
//! restoring any difference and reporting it. Execution never holds the
//! baseline lock, and the baseline stays fixed while any call is active
//! (`docs/state.md`, "Projects"). A restore that fails keeps the baseline:
//! the next call fails before spawn until every path restores. When the
//! `restore-failed` marker cannot be written, the baseline is renamed to
//! `baseline.json.failed`, so every session's reusing call finds no baseline
//! and refuses; the next call with no active holder renames it back.
//!
//! The lock order is the short exclusive `baseline.lock`, then the
//! non-blocking exclusive probe of `active.lock`. A call that finds no
//! active holder restores against the old baseline, snapshots a fresh one
//! and converts its active take to shared; a call that finds holders takes a
//! shared active lock and reuses the baseline, unless a finished call's
//! failed restore left the `restore-failed` marker beside it. The baseline lock is never held across execution; the
//! active shared lock lasts until the call's final report, including after
//! adoption. The spawn builder opens a separate shared hold of the same
//! lock for the confined child to inherit, so the baseline stays fixed
//! while any child of a dead keeper still runs. A guardian above each confined
//! command holds it too, for leftovers that closed theirs. Every active probe is
//! non-blocking, so an ending call waiting on the baseline lock cannot
//! deadlock a beginning call. Fiber unlocks each of its own holds and probes
//! before closing it ([`ActiveLock`]).
//!
//! A `call-open` file beside the baseline tells a dead call's baseline from
//! a finished one's. A call that finds no holder writes it with the fresh
//! baseline; the last call to end removes it, under the baseline lock, once
//! its compare and registry step left nothing failed. A baseline with the
//! file present was left by a call that never ended: the next call or session
//! start with no holder treats every worktree or submodule registration the
//! baseline does not hold as ambiguous, since a person may have made it after
//! the death, and moves it aside (`registry`) instead of deleting it. A
//! baseline without the file was left by calls that all ended, so a
//! registration made since is kept and adopted by the next snapshot.
//!
//! The baseline half lives in [`baseline`]: identity, storage, locking and
//! capture, failing closed when discovery or capture is incomplete. The
//! restore half lives in [`restore`]: one recursive reconciler with
//! symlink-safe comparison.

pub(crate) mod baseline;
pub(crate) mod pinned;
pub(crate) mod provenance;
mod raw_names;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod registry;
mod restore;

/// Off Linux nothing confines a call, so the end of a call only compares.
#[cfg(not(any(target_os = "linux", test)))]
mod registry {
    use std::path::Path;

    use super::baseline::{Baseline, StatePaths};
    use super::{Report, restore};

    // Exempted from mutation testing: mutants run on Linux, where this
    // off-Linux shim is not compiled; macOS tests build the real registry, so
    // the shim only forwards to the compare.
    #[cfg_attr(false, mutants::skip)]
    pub(crate) fn restore_entries(held: &Baseline, _dir: &StatePaths, _workspace: &Path) -> Report {
        restore::compare_restore_entries(&held.entries)
    }

    // Exempted from mutation testing: mutants run on Linux, where this
    // off-Linux shim is not compiled; macOS tests build the real registry, so
    // the shim only forwards to the compare.
    #[cfg_attr(false, mutants::skip)]
    pub(crate) fn restore_report(
        dir: &StatePaths,
        _workspace: &Path,
    ) -> Result<Report, std::io::Error> {
        restore::compare_restore_report(dir)
    }

    // Exempted from mutation testing: mutants run on Linux, where this
    // off-Linux shim is not compiled. Only `recover` calls it here; `begin`,
    // which also quarantines, is Linux-only.
    #[cfg_attr(false, mutants::skip)]
    pub(crate) fn quarantine_report(
        dir: &StatePaths,
        _workspace: &Path,
        _stamp: u64,
    ) -> Result<Report, std::io::Error> {
        restore::compare_restore_report(dir)
    }
}

#[cfg(test)]
mod raw_names_tests;

use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::fs::OpenOptions;
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use contract::clock::Clock;

type PendingBaselines = Arc<Mutex<HashMap<PathBuf, baseline::Baseline>>>;

/// Failed restores of this session whose marker failed to persist and whose
/// baseline could not be set aside, by state directory. The only signal a
/// call that reuses the baseline can read.
#[cfg(any(target_os = "linux", test))]
type UnrestoredPaths = Arc<Mutex<HashMap<PathBuf, Vec<RestoreFailure>>>>;

/// One session's handle on the protected paths of its project. The handle
/// carries only Fiber home; the project is derived from the workspace of
/// each call, so calls from another registered worktree of the same
/// repository share the one baseline (`docs/state.md`, "Projects").
#[derive(Debug)]
pub struct ProtectedPaths {
    #[cfg(any(target_os = "linux", test))]
    home: PathBuf,
    dir: OnceLock<Result<baseline::StatePaths, String>>,
    workspace: PathBuf,
    #[cfg(any(target_os = "linux", test))]
    deferred_identity: bool,
    pending: PendingBaselines,
    #[cfg(any(target_os = "linux", test))]
    unrestored: UnrestoredPaths,
}

/// What `begin` hands the call: the guard that owns the end-of-call
/// compare, restore and report, carrying the paths a stale baseline
/// restored on its way in.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
pub(crate) struct Begin {
    /// The active-lock owner, consumed exactly once by the call's end.
    pub guard: Guard,
}

/// Fiber's own hold or probe of `active.lock`, never one a child is meant to
/// keep. A `flock` belongs to the open file description, which every child
/// forked while it is open shares until the kernel releases that child's copy,
/// possibly after the child's exec-status pipe has closed. Closing Fiber's
/// descriptor therefore need not release the lock. `LOCK_UN` releases it for
/// every copy before it returns, so dropping this unlocks first.
#[derive(Debug)]
pub(crate) struct ActiveLock(File);

impl ActiveLock {
    fn open(path: &Path) -> io::Result<Self> {
        baseline::open_lock(path).map(Self)
    }
}

impl std::ops::Deref for ActiveLock {
    type Target = File;

    fn deref(&self) -> &File {
        &self.0
    }
}

impl Drop for ActiveLock {
    fn drop(&mut self) {
        // A failed unlock leaves the close that follows to release the lock.
        let _unlocked = self.0.unlock();
    }
}

/// Owns the call's active shared lock until its end. Consumed exactly once:
/// the foreground path and the background job's common finish path each
/// take it once, and dropping it without finishing only releases the lock.
#[derive(Debug)]
pub(crate) struct Guard {
    /// The project's state files.
    pub(crate) dir: baseline::StatePaths,
    /// The active lock, shared for the call's life.
    active: ActiveLock,
    /// What a stale baseline left behind, restored on the way in and
    /// reported with the call's own end. Never holds a failure: a failed
    /// restore refuses the call before this guard exists.
    pub(crate) recovered: Report,
    /// Approved writes whose baseline update could not be persisted. Their
    /// in-memory entries keep active calls from restoring stale bytes.
    pending: PendingBaselines,
    /// The workspace the call began in, which the registry step never rolls
    /// the checkout of back.
    workspace: PathBuf,
    /// A failed restore whose marker could not be written and whose baseline
    /// could not be set aside, kept so this session's reusing calls still
    /// fail closed.
    #[cfg(any(target_os = "linux", test))]
    unrestored: UnrestoredPaths,
}

/// What changed while a confined call ran: the shared protected-path
/// report (`docs/events.md`, "Payload types"). Empty means nothing
/// changed: every surface omits it, and the warning lines name each
/// changed path for the model and the person.
pub use contract::shapes::{ProtectedPathFailure as RestoreFailure, ProtectedPaths as Report};

/// Why [`ProtectedPaths::registering`] failed.
#[derive(Debug, PartialEq, Eq)]
pub enum Registering<E> {
    /// The creation itself failed with its own error.
    Create(E),
    /// The protection could not be held, or the creation could not be
    /// recorded as approved: the cause. A created worktree stays in place.
    Protect(String),
}

/// Why a confined command never started: the baseline could not be read or
/// recorded. The caller fails the call closed with this cause before spawn.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SetupError {
    /// What could not be read or recorded.
    pub message: String,
}

#[cfg(any(target_os = "linux", test))]
impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

#[cfg(any(target_os = "linux", test))]
impl std::error::Error for SetupError {}

/// Why session startup could not open protected-path state.
#[derive(Debug, thiserror::Error)]
pub enum ProtectedPathsOpenError {
    /// The project's identity or state key could not be resolved.
    #[error("{0}")]
    Project(String),
    /// Fiber home exists but cannot hold protected-path state.
    #[error("{path} is not a directory, so protected-path state cannot be recorded")]
    HomeNotDirectory {
        /// The Fiber home path that is not a directory.
        path: PathBuf,
    },
    /// A stale protected-path baseline could not be recovered.
    #[error("protected-path recovery failed: {0}")]
    Recovery(#[source] io::Error),
}

fn pending_lock(
    pending: &Mutex<HashMap<PathBuf, baseline::Baseline>>,
) -> MutexGuard<'_, HashMap<PathBuf, baseline::Baseline>> {
    pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn pending_entries(
    pending: &PendingBaselines,
    dir: &baseline::StatePaths,
) -> Option<baseline::Baseline> {
    let held = pending_lock(pending).get(&dir.dir).cloned()?;
    baseline::belongs_to_project(&held.entries, &dir.identity_marker).then_some(held)
}

#[cfg(any(target_os = "linux", test))]
fn unrestored_lock(
    unrestored: &Mutex<HashMap<PathBuf, Vec<RestoreFailure>>>,
) -> MutexGuard<'_, HashMap<PathBuf, Vec<RestoreFailure>>> {
    unrestored
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn set_pending(pending: &PendingBaselines, dir: &Path, held: baseline::Baseline) {
    pending_lock(pending).insert(dir.to_path_buf(), held);
}

fn clear_pending(pending: &PendingBaselines, dir: &Path) {
    pending_lock(pending).remove(dir);
}

impl ProtectedPaths {
    /// Opens the handle for `workspace`'s project and recovers a stale
    /// baseline: when no active holder exists, compares the recorded paths
    /// against the baseline, restores any difference, reports it and drops
    /// the baseline once every entry restored. A baseline whose restore
    /// failed is kept, and the report names the failure; one set aside as
    /// `baseline.json.failed` is renamed back first. A live baseline is
    /// left untouched. Returns the handle and the startup report, when a
    /// stale baseline changed a path.
    pub fn open(
        home: &Path,
        workspace: &Path,
        program: &str,
        bound: std::time::Duration,
        clock: &dyn Clock,
    ) -> Result<(Arc<Self>, Option<Report>), ProtectedPathsOpenError> {
        let dir = baseline::state_paths(home, workspace, program, bound, clock)
            .map_err(ProtectedPathsOpenError::Project)?;
        let normalized_workspace = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf());
        if !dir.dir.exists() {
            // No state yet: no stale baseline can exist, and the first
            // confined call's begin records it. A session that ends
            // before any call leaves the home untouched. A home that
            // exists but is no directory can never hold state, so
            // opening fails closed instead of deferring the failure.
            if std::fs::metadata(home).is_ok_and(|meta| !meta.is_dir()) {
                return Err(ProtectedPathsOpenError::HomeNotDirectory {
                    path: home.to_path_buf(),
                });
            }
            return Ok((
                Arc::new(Self {
                    #[cfg(any(target_os = "linux", test))]
                    home: home.to_path_buf(),
                    dir: OnceLock::from(Ok(dir)),
                    workspace: normalized_workspace.clone(),
                    #[cfg(any(target_os = "linux", test))]
                    deferred_identity: false,
                    pending: Arc::default(),
                    #[cfg(any(target_os = "linux", test))]
                    unrestored: Arc::default(),
                }),
                None,
            ));
        }
        let recovered = recover(&dir, &normalized_workspace, clock)
            .map_err(ProtectedPathsOpenError::Recovery)?;
        Ok((
            Arc::new(Self {
                #[cfg(any(target_os = "linux", test))]
                home: home.to_path_buf(),
                dir: OnceLock::from(Ok(dir)),
                workspace: normalized_workspace,
                #[cfg(any(target_os = "linux", test))]
                deferred_identity: false,
                pending: Arc::default(),
                #[cfg(any(target_os = "linux", test))]
                unrestored: Arc::default(),
            }),
            recovered,
        ))
    }

    /// Opens existing protected state for startup recovery, or defers identity
    /// discovery when the home has no project state yet.
    pub fn open_or_defer(
        home: &Path,
        workspace: &Path,
        program: &str,
        bound: std::time::Duration,
        clock: &dyn Clock,
    ) -> Result<(Arc<Self>, Option<Report>), ProtectedPathsOpenError> {
        if config::has_project_state(home) {
            Self::open(home, workspace, program, bound, clock)
        } else {
            Self::deferred(home, workspace).map(|handle| (handle, None))
        }
    }

    /// Creates a session handle without resolving project identity. The
    /// first confined call initializes and caches protected-path state.
    pub fn deferred(home: &Path, workspace: &Path) -> Result<Arc<Self>, ProtectedPathsOpenError> {
        if std::fs::metadata(home).is_ok_and(|meta| !meta.is_dir()) {
            return Err(ProtectedPathsOpenError::HomeNotDirectory {
                path: home.to_path_buf(),
            });
        }
        Ok(Arc::new(Self {
            #[cfg(any(target_os = "linux", test))]
            home: home.to_path_buf(),
            dir: OnceLock::new(),
            workspace: workspace
                .canonicalize()
                .unwrap_or_else(|_| workspace.to_path_buf()),
            #[cfg(any(target_os = "linux", test))]
            deferred_identity: true,
            pending: Arc::default(),
            #[cfg(any(target_os = "linux", test))]
            unrestored: Arc::default(),
        }))
    }

    #[cfg(any(target_os = "linux", test))]
    fn state_paths(
        &self,
        program: &str,
        bound: std::time::Duration,
        clock: &dyn Clock,
    ) -> Result<&baseline::StatePaths, String> {
        self.dir
            .get_or_init(|| {
                baseline::state_paths(&self.home, &self.workspace, program, bound, clock)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    #[cfg(test)]
    pub(super) fn initialized_for_test(
        home: &Path,
        workspace: &Path,
        deferred_identity: bool,
        dir: baseline::StatePaths,
    ) -> Self {
        Self {
            home: home.to_path_buf(),
            dir: OnceLock::from(Ok(dir)),
            workspace: workspace
                .canonicalize()
                .unwrap_or_else(|_| workspace.to_path_buf()),
            deferred_identity,
            pending: Arc::default(),
            unrestored: Arc::default(),
        }
    }

    /// Legacy full-restore fixture for tests that supply no write grants.
    /// Production Linux calls use `begin_tracked` and record `prepare`'s grants.
    #[cfg(test)]
    pub(crate) fn begin(
        &self,
        workspace: &Path,
        program: &str,
        bound: std::time::Duration,
        clock: &dyn Clock,
    ) -> Result<Begin, SetupError> {
        self.begin_inner(workspace, program, bound, clock, false)
    }

    /// Linux calls record their exact prepared grants before spawning.
    #[cfg(target_os = "linux")]
    pub(crate) fn begin_tracked(
        &self,
        workspace: &Path,
        program: &str,
        bound: std::time::Duration,
        clock: &dyn Clock,
    ) -> Result<Begin, SetupError> {
        self.begin_inner(workspace, program, bound, clock, true)
    }

    #[cfg(any(target_os = "linux", test))]
    fn begin_inner(
        &self,
        workspace: &Path,
        program: &str,
        bound: std::time::Duration,
        clock: &dyn Clock,
        track_folders: bool,
    ) -> Result<Begin, SetupError> {
        let requested = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf());
        let dir = self
            .state_paths(program, bound, clock)
            .map_err(|message| SetupError { message })?
            .clone();
        if requested != self.workspace {
            let live = baseline::identity(workspace, program, bound, clock)
                .map_err(|message| SetupError { message })?;
            let _key = config::ProjectKey::new(support::project_key::project_key(&live.path))
                .map_err(|source| SetupError {
                    message: source.to_string(),
                })?;
            if live.path != dir.identity.path {
                return Err(SetupError {
                    message: "the protected-path baseline belongs to another project identity"
                        .to_owned(),
                });
            }
        } else if !self.deferred_identity {
            let live = baseline::identity(workspace, program, bound, clock)
                .map_err(|message| SetupError { message })?;
            if live.path != dir.identity.path {
                return Err(SetupError {
                    message: "the protected-path baseline belongs to another project identity"
                        .to_owned(),
                });
            }
        }
        baseline::create_dir(&dir.dir).map_err(setup)?;
        let baseline_file = baseline::open_lock(&dir.baseline_lock).map_err(setup)?;
        baseline_file.lock().map_err(setup)?;
        let active_file = ActiveLock::open(&dir.active_lock).map_err(setup)?;
        let probe = {
            let _no_child_forking = support::spawn::hold();
            active_file.try_lock()
        };
        let guard = match probe {
            Ok(()) => {
                // No active holder: recover a stale baseline left by a dead
                // session, then snapshot fresh. The recovered report joins
                // the call's own report below. Discovery or capture that
                // is incomplete fails before spawn. A baseline set aside by a
                // failed restore comes back first, under the marker.
                if let Some(report) = reclaim_failed_baseline(&dir).map_err(setup)? {
                    return Err(restore_refusal(&report, &failed_baseline(&dir)));
                }
                // A mark with the baseline means the last call died before its
                // end: a registration the baseline does not hold may be a
                // person's, so it is moved aside, never deleted.
                let was_open = call_was_open(&dir);
                let stamp = contract::clock::wall_ms(clock.wall());
                let recovered = match pending_entries(&self.pending, &dir) {
                    Some(entries) => {
                        let report = if was_open {
                            registry::quarantine_entries(&entries, &dir, workspace, stamp)
                        } else {
                            restore::compare_restore_baseline(&entries, &dir.identity.path)
                        };
                        baseline::write_with_folders(
                            &dir.baseline,
                            &entries.entries,
                            entries.writable_folders.clone(),
                        )
                        .map_err(setup)?;
                        clear_pending(&self.pending, &dir.dir);
                        report
                    }
                    None if was_open => {
                        registry::quarantine_report(&dir, workspace, stamp).map_err(setup)?
                    }
                    None => restore::compare_restore_report(&dir).map_err(setup)?,
                };
                // A restore that failed leaves the old baseline the only
                // reference for the damaged path: snapshotting now would
                // adopt the damage, so the call fails before spawn instead.
                let mut recovered = recovered;
                if !recovered.failed.is_empty() {
                    // No holder exists and this call refuses, so the next
                    // call compares again whether or not the marker landed.
                    let _marker = record_restore_failure(&dir, &mut recovered);
                    return Err(restore_refusal(&recovered, &dir.baseline));
                }
                clear_restore_failure(&dir).map_err(setup)?;
                unrestored_lock(&self.unrestored).remove(&dir.dir);
                let entries = baseline::snapshot_with_identity(workspace, &dir.identity)
                    .map_err(|message| SetupError { message })?;
                #[cfg(target_os = "linux")]
                if track_folders {
                    baseline::write_snapshot(&dir.baseline, &entries).map_err(setup)?;
                } else {
                    baseline::write_baseline(&dir.baseline, &entries).map_err(setup)?;
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = track_folders;
                    baseline::write_baseline(&dir.baseline, &entries).map_err(setup)?;
                }
                mark_call_open(&dir).map_err(setup)?;
                active_file.lock_shared().map_err(setup)?;
                drop(baseline_file);
                Begin {
                    guard: Guard {
                        dir,
                        active: active_file,
                        recovered,
                        pending: self.pending.clone(),
                        workspace: workspace.to_path_buf(),
                        unrestored: self.unrestored.clone(),
                    },
                }
            }
            Err(TryLockError::WouldBlock) => {
                // Calls are active: reuse the fixed baseline. Validate its
                // bytes too, so an approved-write persistence failure that
                // invalidated it makes this call fail closed. The shared take
                // is compatible with the ending calls' own shared holds, and
                // the holders of a brief exclusive take never wait, so this
                // cannot deadlock.
                if let Some(held) = pending_entries(&self.pending, &dir) {
                    baseline::write_with_folders(
                        &dir.baseline,
                        &held.entries,
                        held.writable_folders,
                    )
                    .map_err(setup)?;
                    clear_pending(&self.pending, &dir.dir);
                } else {
                    match baseline::read_baseline(&dir.baseline) {
                        Ok(baseline)
                            if baseline::belongs_to_project(
                                &baseline.entries,
                                &dir.identity_marker,
                            ) => {}
                        Ok(_) => {
                            return Err(SetupError {
                                message: "the protected-path baseline belongs to another project identity".to_owned(),
                            });
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            return Err(SetupError {
                                message: format!(
                                    "the protected-path baseline is missing while confined calls are active in {}",
                                    dir.dir.display()
                                ),
                            });
                        }
                        Err(source) => return Err(setup(source)),
                    }
                }
                // A tree damaged by a call that still runs is that call's
                // to restore at its end. Only a restore that already failed
                // stops this call: the marker holds that failure's report.
                if let Some(failed) = read_restore_failure(&dir) {
                    return Err(restore_refusal(&failed, &dir.baseline));
                }
                // A failure no file could record is still known here.
                let unrestored = unrestored_lock(&self.unrestored).get(&dir.dir).cloned();
                if let Some(failed) = unrestored {
                    let report = Report {
                        restored: Vec::new(),
                        failed,
                    };
                    return Err(restore_refusal(&report, &dir.baseline));
                }
                active_file.lock_shared().map_err(setup)?;
                drop(baseline_file);
                Begin {
                    guard: Guard {
                        dir,
                        active: active_file,
                        recovered: Report {
                            restored: Vec::new(),
                            failed: Vec::new(),
                        },
                        pending: self.pending.clone(),
                        workspace: workspace.to_path_buf(),
                        unrestored: self.unrestored.clone(),
                    },
                }
            }
            Err(TryLockError::Error(source)) => {
                return Err(setup(source));
            }
        };
        Ok(guard)
    }

    /// Advances the baseline entry holding `path` after an approved Fiber
    /// `write` or `edit` landed, under the short baseline lock. A path no
    /// protected entry holds, or a project with no baseline yet, is a
    /// no-op. Any other failure fails the tool: the caller reports it, so
    /// the approved write is never silently restored away.
    pub(crate) fn note_approved_write(&self, workspace: &Path, path: &Path) -> Result<(), String> {
        if workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf())
            != self.workspace
        {
            return Err(
                "the protected-path baseline belongs to another project identity".to_owned(),
            );
        }
        let Some(Ok(dir)) = self.dir.get() else {
            return Ok(());
        };
        if !dir.dir.exists() {
            // No state yet: no baseline can hold the path, and the first
            // confined call's begin will snapshot it.
            return Ok(());
        }
        let baseline_file =
            baseline::open_lock(&dir.baseline_lock).map_err(|source| source.to_string())?;
        baseline_file.lock().map_err(|source| source.to_string())?;
        let Some(mut entries) = self.recorded_entries(dir)? else {
            return Ok(());
        };
        let path = baseline::canonical(path).unwrap_or_else(|| path.to_path_buf());
        let mut changed = false;
        for entry in &mut entries {
            let entry_path = Path::new(&entry.path);
            let comparable_entry =
                baseline::canonical(entry_path).unwrap_or_else(|| entry_path.to_path_buf());
            // The entry holds the path itself, or the directory holding
            // it: re-snapshotting the entry records the approved landing.
            if comparable_entry == path
                || (matches!(entry.kind, baseline::EntryKind::Dir { .. })
                    && path.starts_with(&comparable_entry))
            {
                *entry = baseline::snapshot_entry(entry_path, &entry.display)?;
                changed = true;
            }
        }
        if changed {
            self.persist(dir, entries)?;
        }
        Ok(())
    }

    /// The entries an approved change advances, under the baseline lock: the
    /// in-memory entries of an unpersisted approval first, then the file.
    /// `None` when the project has no baseline yet.
    fn recorded_entries(
        &self,
        dir: &baseline::StatePaths,
    ) -> Result<Option<Vec<baseline::Entry>>, String> {
        if let Some(held) = pending_entries(&self.pending, dir) {
            return Ok(Some(held.entries));
        }
        match baseline::read_baseline(&dir.baseline) {
            Ok(baseline)
                if baseline::belongs_to_project(&baseline.entries, &dir.identity_marker) =>
            {
                Ok(Some(baseline.entries))
            }
            Ok(_) => {
                Err("the protected-path baseline belongs to another project identity".to_owned())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Records `entries` as the baseline after an approved change, under the
    /// baseline lock. They reach in-process guards before disk is tried, so
    /// a failed write never lets a guard restore the old baseline over the
    /// approved landing; the failed write invalidates the file.
    fn persist(
        &self,
        dir: &baseline::StatePaths,
        entries: Vec<baseline::Entry>,
    ) -> Result<(), String> {
        let mut held = match pending_entries(&self.pending, dir) {
            Some(held) => held,
            None => baseline::read_baseline(&dir.baseline).map_err(|source| source.to_string())?,
        };
        held.entries = entries;
        set_pending(&self.pending, &dir.dir, held.clone());
        if let Err(source) =
            baseline::write_with_folders(&dir.baseline, &held.entries, held.writable_folders)
        {
            let message = match baseline::invalidate_baseline(&dir.baseline) {
                Ok(()) => source.to_string(),
                Err(invalidation) => {
                    format!("{source}; stale baseline could not be invalidated: {invalidation}")
                }
            };
            return Err(message);
        }
        clear_pending(&self.pending, &dir.dir);
        Ok(())
    }

    /// Runs `create`, a Fiber-made worktree creation, so that no confined
    /// call's end rolls the registration back (`docs/sandbox.md`, "Protected
    /// paths"). The baseline lock is held from before `create` registers the
    /// worktree until the baseline records it: a call that ends in between,
    /// in any session of the project, waits for the lock rather than
    /// seeing a registration with no approval. `root` names the created
    /// worktree's root, or `None` when `create` made none. A project with no
    /// state yet, or whose identity cannot be resolved, runs `create` alone:
    /// no confined call can hold a baseline there. A failed `create` writes
    /// no approval, so the next call's end rolls back any registration it
    /// left. Off Linux no call is confined, so it only runs `create`.
    #[cfg(any(target_os = "linux", test))]
    pub fn registering<T, E>(
        &self,
        workspace: &Path,
        bound: std::time::Duration,
        clock: &dyn Clock,
        create: impl FnOnce() -> Result<T, E>,
        root: impl FnOnce(&T) -> Option<PathBuf>,
    ) -> Result<T, Registering<E>> {
        let Ok(dir) = baseline::state_paths(&self.home, workspace, "git", bound, clock) else {
            return create().map_err(Registering::Create);
        };
        if !dir.dir.exists() {
            return create().map_err(Registering::Create);
        }
        let baseline_file = baseline::open_lock(&dir.baseline_lock)
            .map_err(|source| Registering::Protect(source.to_string()))?;
        baseline_file
            .lock()
            .map_err(|source| Registering::Protect(source.to_string()))?;
        let created = create().map_err(Registering::Create)?;
        if let Some(root) = root(&created) {
            self.approve_registration(&dir, workspace, &root)
                .map_err(Registering::Protect)?;
        }
        drop(baseline_file);
        Ok(created)
    }

    /// Off Linux: nothing confines a call, so there is nothing to approve.
    #[cfg(not(any(target_os = "linux", test)))]
    // Exempted from mutation testing: mutants run on Linux, where this
    // off-Linux twin is not compiled; it only runs `create`.
    #[cfg_attr(false, mutants::skip)]
    pub fn registering<T, E>(
        &self,
        _workspace: &Path,
        _bound: std::time::Duration,
        _clock: &dyn Clock,
        create: impl FnOnce() -> Result<T, E>,
        _root: impl FnOnce(&T) -> Option<PathBuf>,
    ) -> Result<T, Registering<E>> {
        create().map_err(Registering::Create)
    }

    /// Adds the protected paths of the worktree at `root` to the baseline,
    /// under the baseline lock, so the end of an active call keeps it. No
    /// baseline is a no-op.
    #[cfg(any(target_os = "linux", test))]
    fn approve_registration(
        &self,
        dir: &baseline::StatePaths,
        workspace: &Path,
        root: &Path,
    ) -> Result<(), String> {
        let Some(mut entries) = self.recorded_entries(dir)? else {
            return Ok(());
        };
        let recorded = entries.len();
        for entry in registry::approved_entries(workspace, &dir.identity, root)? {
            if !entries.iter().any(|held| held.path == entry.path) {
                entries.push(entry);
            }
        }
        if entries.len() == recorded {
            return Ok(());
        }
        self.persist(dir, entries)
    }
}

impl Guard {
    /// Compares the protected paths against the baseline, restores any
    /// difference and reports it, then releases both locks. Runs once, after
    /// the call's final output is collected. The paths a stale baseline
    /// restored join the call's own end, each named once. A compare or
    /// baseline-read failure is never an empty report: it lands as a
    /// `failed` entry naming the baseline and its cause.
    pub(crate) fn finish(self) -> Report {
        let Self {
            dir,
            active,
            recovered,
            pending,
            workspace,
            #[cfg(any(target_os = "linux", test))]
            unrestored,
        } = self;
        let mut active = Some(active);
        let end = match baseline::open_lock(&dir.baseline_lock) {
            Ok(file) => {
                if file.lock().is_err() {
                    finish_failure("the baseline lock could not be taken")
                } else {
                    let report = match pending_entries(&pending, &dir) {
                        Some(entries) => {
                            let mut report = registry::restore_entries(&entries, &dir, &workspace);
                            match baseline::write_with_folders(
                                &dir.baseline,
                                &entries.entries,
                                entries.writable_folders.clone(),
                            ) {
                                Ok(()) => clear_pending(&pending, &dir.dir),
                                Err(source) => {
                                    let message = match baseline::invalidate_baseline(&dir.baseline)
                                    {
                                        Ok(()) => source.to_string(),
                                        Err(invalidation) => format!(
                                            "{source}; stale baseline could not be invalidated: {invalidation}"
                                        ),
                                    };
                                    report.failed.push(RestoreFailure {
                                        path: "baseline.json".to_owned(),
                                        message,
                                    });
                                }
                            }
                            report
                        }
                        None if !dir.baseline.exists() => {
                            // No baseline while a holder exists: restoring
                            // is impossible, so report the missing state.
                            finish_failure(&format!(
                                "the protected-path baseline is missing from {}",
                                dir.baseline.display()
                            ))
                        }
                        None => match registry::restore_report(&dir, &workspace) {
                            Ok(report) => report,
                            Err(source) => finish_failure(&source.to_string()),
                        },
                    };
                    let mut report = report;
                    // The last call to end clears the mark, but only when
                    // this end left nothing unrestored: a failed end keeps the
                    // mark and the baseline, so the next start finishes the
                    // job.
                    if report.failed.is_empty()
                        && let Some(active) = active.take()
                        && let Err(message) = close_call(&dir, active)
                    {
                        report.failed.push(RestoreFailure {
                            path: "call-open".to_owned(),
                            message,
                        });
                    }
                    if !record_restore_failure(&dir, &mut report)
                        && std::fs::rename(&dir.baseline, failed_baseline(&dir)).is_err()
                    {
                        // No marker, so a call that reuses the baseline
                        // while others run could not learn the restore
                        // failed from a file. The rename sets the baseline
                        // aside with every byte, so those calls find none
                        // and refuse. When the rename fails too, this
                        // session remembers the failure and refuses its own
                        // reusing calls.
                        //
                        // debt: a call in another session still reuses the
                        // baseline; upgrade when state gains a second
                        // channel that survives a read-only directory.
                        // Trigger: a report of a read-only Fiber state
                        // directory.
                        #[cfg(any(target_os = "linux", test))]
                        unrestored_lock(&unrestored).insert(dir.dir.clone(), report.failed.clone());
                    }
                    drop(file);
                    report
                }
            }
            Err(source) => finish_failure(&source.to_string()),
        };
        let mut restored = recovered.restored;
        for path in end.restored {
            if !restored.contains(&path) {
                restored.push(path);
            }
        }
        let report = Report {
            restored,
            failed: end.failed,
        };
        // Dropping the hold unlocks the shared active take.
        drop(active);
        report
    }

    /// The end of a call that never spawned: takes the baseline lock, clears
    /// the call's mark when it is the last call, and releases. Nothing ran, so
    /// nothing is compared or reported.
    ///
    /// debt: a release that cannot take the baseline lock or clear the mark
    /// leaves the mark, so the next start moves registrations made since into
    /// quarantine; upgrade when these call sites can report a notice.
    /// Trigger: a report of a registration moved after a refused call.
    pub(crate) fn release(self) {
        let Self { dir, active, .. } = self;
        let Ok(file) = baseline::open_lock(&dir.baseline_lock) else {
            return;
        };
        if file.lock().is_err() {
            return;
        }
        let _closed = close_call(&dir, active);
        drop(file);
    }
}

/// The mark beside the baseline that says a call began against it and no call
/// has ended since. An empty file.
fn call_open_marker(dir: &baseline::StatePaths) -> PathBuf {
    dir.baseline.with_file_name("call-open")
}

/// A dead call's baseline: the mark and `baseline.json` both exist. A mark
/// with no baseline belongs to a baseline the owner deleted to accept the live
/// state, so it is ignored.
fn call_was_open(dir: &baseline::StatePaths) -> bool {
    call_open_marker(dir).exists() && dir.baseline.exists()
}

/// Creates the mark if absent; never truncates it.
#[cfg(any(target_os = "linux", test))]
fn mark_call_open(dir: &baseline::StatePaths) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(call_open_marker(dir))
        .map(drop)
}

/// Removes the mark. Absent is already removed.
fn remove_call_open(dir: &baseline::StatePaths) -> io::Result<()> {
    match std::fs::remove_file(call_open_marker(dir)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The end of one call, under the baseline lock the caller holds: drops the
/// call's own shared hold on `active.lock`, then probes it exclusively and
/// non-blockingly. Success means no peer and no inherited child still holds
/// the lock, so this was the last call and the mark goes; `WouldBlock` means
/// another call is active and the mark stays for it. The probe is dropped
/// before the caller releases the baseline lock.
///
/// A child another thread starts may still hold a copy of this call's
/// descriptor. Dropping `active` unlocks it for every copy, so the probe does
/// not read that copy as a live call.
fn close_call(dir: &baseline::StatePaths, active: ActiveLock) -> Result<(), String> {
    drop(active);
    let _no_child_forking = support::spawn::hold();
    let probe = ActiveLock::open(&dir.active_lock).map_err(|source| source.to_string())?;
    match probe.try_lock() {
        Ok(()) => {
            remove_call_open(dir).map_err(|source| source.to_string())?;
            drop(probe);
            Ok(())
        }
        Err(TryLockError::WouldBlock) => Ok(()),
        Err(TryLockError::Error(source)) => Err(source.to_string()),
    }
}

/// Drops `probe`, the exclusive hold on `active.lock`, then `baseline`, the
/// baseline lock: a call queued on the baseline lock must never find the probe
/// still held, or it would read the baseline recovery just removed as a live
/// call's.
pub(super) fn release_in_order<P, B>(probe: P, baseline: B) {
    drop(probe);
    drop(baseline);
}

/// A stale-baseline recovery at session start: with no active holder,
/// compares, restores and reports, then drops the baseline once every entry
/// restored. With holders, or with no baseline, recovers nothing.
fn recover(
    dir: &baseline::StatePaths,
    workspace: &Path,
    clock: &dyn Clock,
) -> Result<Option<Report>, io::Error> {
    let baseline_file = baseline::open_lock(&dir.baseline_lock)?;
    baseline_file.lock()?;
    let active_file = ActiveLock::open(&dir.active_lock)?;
    let probe = {
        let _no_child_forking = support::spawn::hold();
        active_file.try_lock()
    };
    match probe {
        Ok(()) => {
            // No holder: the last call died before its end ran.
            if let Some(report) = reclaim_failed_baseline(dir)? {
                return Ok(Some(report));
            }
            // A mark with the baseline means the dead call never ended: a
            // registration the baseline does not hold may be a person's, so
            // it is moved aside, never deleted.
            let mut report = if call_was_open(dir) {
                let stamp = contract::clock::wall_ms(clock.wall());
                registry::quarantine_report(dir, workspace, stamp)?
            } else {
                restore::compare_restore_report(dir)?
            };
            // A baseline whose restore failed is the only reference for the
            // damaged path: keep it, with the marker that tells calls
            // reusing it, until a later restore succeeds.
            if report.failed.is_empty() {
                clear_restore_failure(dir)?;
                if dir.baseline.exists() {
                    std::fs::remove_file(&dir.baseline)?;
                }
                remove_call_open(dir)?;
            } else {
                // Same as `begin`: no holder, so the next call compares again.
                let _marker = record_restore_failure(dir, &mut report);
            }
            release_in_order(active_file, baseline_file);
            Ok((!report.is_empty()).then_some(report))
        }
        Err(TryLockError::WouldBlock) => {
            // Calls are live: the baseline stays fixed for them. A colliding
            // project key must not join another identity's active baseline.
            if let Ok(baseline) = baseline::read_baseline(&dir.baseline)
                && !baseline::belongs_to_project(&baseline.entries, &dir.identity_marker)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the protected-path baseline belongs to another project identity",
                ));
            }
            release_in_order(active_file, baseline_file);
            Ok(None)
        }
        Err(TryLockError::Error(source)) => Err(source),
    }
}

/// The marker a failed restore leaves beside the baseline. Its content is
/// the failed report, so a call that reuses the baseline can refuse without
/// comparing the live paths.
fn restore_failed_marker(dir: &baseline::StatePaths) -> PathBuf {
    dir.baseline.with_file_name("restore-failed")
}

/// Leaves the marker for a report that has a failed path, atomically: a
/// temp file, then a rename onto the marker. A marker that cannot be
/// written joins the report as one more failure, so it is never silent, and
/// the function returns `false` so the caller can fail closed another way.
fn record_restore_failure(dir: &baseline::StatePaths, report: &mut Report) -> bool {
    if report.failed.is_empty() {
        return true;
    }
    let marker = restore_failed_marker(dir);
    let written = serde_json::to_vec(&report.failed)
        .map_err(io::Error::other)
        .and_then(|bytes| support::private_fs::write_private_file(&marker, &bytes));
    let Err(source) = written else {
        return true;
    };
    report.failed.push(RestoreFailure {
        path: "restore-failed".to_owned(),
        message: source.to_string(),
    });
    false
}

/// Where a baseline goes when its restore failed and the marker could not
/// be written: beside it, so the rename needs no new space.
fn failed_baseline(dir: &baseline::StatePaths) -> PathBuf {
    dir.baseline.with_file_name("baseline.json.failed")
}

/// Brings a baseline set aside by a failed restore back, with no active
/// holder and no `baseline.json`. The marker is written first, so the
/// caller's restore runs under it; a marker that cannot be written leaves
/// `baseline.json.failed` in place and returns the report that refuses.
fn reclaim_failed_baseline(dir: &baseline::StatePaths) -> io::Result<Option<Report>> {
    let failed = failed_baseline(dir);
    if dir.baseline.exists() || !failed.exists() {
        return Ok(None);
    }
    let mut report = Report {
        restored: Vec::new(),
        failed: vec![RestoreFailure {
            path: "baseline.json.failed".to_owned(),
            message: "an earlier restore failed and its marker could not be written".to_owned(),
        }],
    };
    if !record_restore_failure(dir, &mut report) {
        return Ok(Some(report));
    }
    std::fs::rename(&failed, &dir.baseline)?;
    Ok(None)
}

/// Removes the marker once every path restored. Absent is already removed.
fn clear_restore_failure(dir: &baseline::StatePaths) -> io::Result<()> {
    match std::fs::remove_file(restore_failed_marker(dir)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The failed report a marker holds, when the marker and the baseline both
/// exist: a marker with no baseline belongs to a baseline the owner deleted,
/// which accepts the current state. A marker that cannot be read still
/// refuses, naming why.
#[cfg(any(target_os = "linux", test))]
fn read_restore_failure(dir: &baseline::StatePaths) -> Option<Report> {
    let failed = match std::fs::read(restore_failed_marker(dir)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => Err(error.to_string()),
        Ok(bytes) => serde_json::from_slice::<Vec<RestoreFailure>>(&bytes)
            .map_err(|source| source.to_string()),
    };
    if !dir.baseline.exists() {
        return None;
    }
    let failed = failed.unwrap_or_else(|message| {
        vec![RestoreFailure {
            path: "restore-failed".to_owned(),
            message,
        }]
    });
    Some(Report {
        restored: Vec::new(),
        failed,
    })
}

/// The refusal for a call that starts while a protected path is not
/// restored: the report's warning lines, then the two ways out.
#[cfg(any(target_os = "linux", test))]
fn restore_refusal(report: &Report, baseline: &Path) -> SetupError {
    let mut lines = report.warning_lines();
    lines.push(format!(
        "The protected-path baseline is kept; confined calls fail until every protected path restores. Fix the cause above, or delete {} to accept the current state",
        baseline.display()
    ));
    SetupError {
        message: lines.join(" "),
    }
}

/// A finish that never compared: one `failed` entry naming the baseline
/// file and its cause, never an empty report.
fn finish_failure(cause: &str) -> Report {
    Report {
        restored: Vec::new(),
        failed: vec![RestoreFailure {
            path: "baseline.json".to_owned(),
            message: cause.to_owned(),
        }],
    }
}

/// A shared hold that keeps the baseline fixed while a confined command is
/// prepared and started. Fiber never hands it to a child, so it unlocks on
/// drop.
#[cfg(target_os = "linux")]
pub(crate) fn gate_active(baseline: &Path) -> io::Result<ActiveLock> {
    inherit_active(baseline).map(ActiveLock)
}

/// Opens a separate shared hold of the active lock for a confined child
/// to inherit across exec (`docs/tools.md`, "The keeper"). The hold is a
/// new open file description, so dropping the session guard or the
/// builder's copy never unlocks the child's copy; only the last child's
/// exit releases it. It takes the shared lock without blocking: the caller
/// holds the session guard across the spawn, so an unexpected exclusive
/// holder is a setup error. The descriptor stays close-on-exec in the
/// parent; the child clears that flag before the policy applies.
///
/// This hold is never unlocked, so no other child may copy it: a caller that
/// starts a confined child takes it through [`inherit_for_child`].
///
/// The child's copy is not what tracks its descendants: they can close it.
/// `sandbox::guardian` holds the same lock for as long as any of them lives.
#[cfg(target_os = "linux")]
pub(crate) fn inherit_active(baseline: &Path) -> io::Result<File> {
    if baseline
        .file_name()
        .is_none_or(|name| name != "baseline.json")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a protected-path baseline", baseline.display()),
        ));
    }
    // Open the existing sibling lock without creating it: a missing state
    // fails before execution, never as an unprotected spawn.
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .open(baseline.with_file_name("active.lock"))?;
    match held.try_lock_shared() {
        Ok(()) => Ok(held),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("the active lock {} is held exclusively", baseline.display()),
        )),
        Err(TryLockError::Error(source)) => Err(source),
    }
}

/// [`inherit_active`] under the spawn lock, taken before the hold is opened.
/// The caller starts the confined child with [`support::group::spawn_last`],
/// which closes the parent's copy of the hold before releasing the lock. The
/// hold comes first in the pair, so dropping the pair closes it first too.
#[cfg(target_os = "linux")]
pub(crate) fn inherit_for_child(
    baseline: &Path,
) -> io::Result<(File, std::sync::MutexGuard<'static, ()>)> {
    open_for_child(baseline, inherit_active)
}

/// [`inherit_for_child`] with the open passed in, so a test can look at the
/// spawn lock at the moment of the open.
#[cfg(target_os = "linux")]
pub(crate) fn open_for_child<T>(
    baseline: &Path,
    open: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<(T, std::sync::MutexGuard<'static, ()>)> {
    let held = support::spawn::hold();
    Ok((open(baseline)?, held))
}

/// A setup failure naming what could not be read or recorded.
#[cfg(any(target_os = "linux", test))]
fn setup(source: io::Error) -> SetupError {
    SetupError {
        message: source.to_string(),
    }
}

/// The processes a confined call must not signal below Landlock ABI 6:
/// the session host, whose death would skip the end-of-call restore, and
/// the hub that spawned it, when one did. The pids are known when the
/// filter is built; every other same-user process stays open below ABI 6
/// (`docs/sandbox.md`, "What it cannot do").
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Supervisor {
    /// The session host's pid.
    pub session_pid: u32,
    /// Its process group.
    pub session_pgid: u32,
    /// The spawning hub's pid, or the session host when no hub spawned it.
    pub hub_pid: u32,
    /// Its process group.
    pub hub_pgid: u32,
}

/// The mutually exclusive Linux signal policies. Existing socket and
/// `io_uring_setup` denials stay in both cases.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinuxPolicy {
    /// Landlock signal scoping from ABI 6; no seccomp signal rule is added.
    LandlockSignalScope,
    /// Deny signals to the supervisor with `EPERM` below ABI 6.
    SupervisorSeccomp(Vec<(i64, Vec<seccompiler::SeccompRule>)>),
}

/// Selects the Linux signal policy: the seccomp supervisor rule when the
/// kernel is below ABI 6, Landlock signal scope from ABI 6. One call from
/// the sandbox setup, keeping every other policy behavior unchanged.
#[cfg(target_os = "linux")]
pub(crate) fn linux_policy() -> Result<LinuxPolicy, String> {
    use landlock::{Access as _, Compatible as _, RulesetAttr as _};
    if landlock::Ruleset::default()
        .set_compatibility(landlock::CompatLevel::HardRequirement)
        .handle_access(landlock::AccessFs::from_all(landlock::ABI::V6))
        .and_then(|ruleset| ruleset.create())
        .is_ok()
    {
        return Ok(LinuxPolicy::LandlockSignalScope);
    }
    Ok(LinuxPolicy::SupervisorSeccomp(supervisor_rules(
        &supervisor(),
    )?))
}

/// Collects the supervisor pids: the session host itself, and the spawning
/// hub when the hub marker says one spawned this process. A hub-spawned
/// session is the hub's direct child, so the parent pid names the hub;
/// without the marker the hub slot names the session host, adding no rule.
#[cfg(target_os = "linux")]
pub(crate) fn supervisor() -> Supervisor {
    let session_pid = std::process::id();
    let session_pgid = process_group(None).unwrap_or(session_pid);
    if std::env::var_os(contract::HUB_SESSION_MARKER).is_some() {
        let hub_pid = parent_pid().unwrap_or(session_pid);
        let hub_pgid = process_group(Some(hub_pid)).unwrap_or(hub_pid);
        Supervisor {
            session_pid,
            session_pgid,
            hub_pid,
            hub_pgid,
        }
    } else {
        Supervisor {
            session_pid,
            session_pgid,
            hub_pid: session_pid,
            hub_pgid: session_pgid,
        }
    }
}

/// The process group of `pid`, or of this process when absent.
#[cfg(target_os = "linux")]
pub(crate) fn process_group(pid: Option<u32>) -> Option<u32> {
    let raw = match pid {
        Some(pid) => Some(rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)?),
        None => None,
    };
    let group = rustix::process::getpgid(raw).ok()?;
    u32::try_from(group.as_raw_pid()).ok()
}

/// This process's parent pid.
#[cfg(target_os = "linux")]
pub(crate) fn parent_pid() -> Option<u32> {
    let parent = rustix::process::getppid()?;
    u32::try_from(parent.as_raw_pid()).ok()
}

/// The narrow supervisor rule: `EPERM` for `kill`, `tkill` and `tgkill`
/// aimed at the session or hub process, either one's process group, or pid
/// -1, and for `pidfd_open` of the session or hub pid. Signals to the
/// call's own children and process group still work: pid 0 is never denied.
#[cfg(target_os = "linux")]
pub(crate) fn supervisor_rules(
    supervisor: &Supervisor,
) -> Result<Vec<(i64, Vec<seccompiler::SeccompRule>)>, String> {
    use seccompiler::{SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompRule};
    let targeted =
        |pids: &[u64], arg: u8| -> Result<Vec<SeccompRule>, String> {
            let mut rules = Vec::new();
            for pid in pids {
                let condition =
                    SeccompCondition::new(arg, SeccompCmpArgLen::Qword, SeccompCmpOp::Eq, *pid)
                        .map_err(|source| {
                            format!("sandbox setup failed compiling seccomp: {source:?}")
                        })?;
                rules.push(SeccompRule::new(vec![condition]).map_err(|source| {
                    format!("sandbox setup failed compiling seccomp: {source:?}")
                })?);
            }
            Ok(rules)
        };
    let session = u64::from(supervisor.session_pid);
    let hub = u64::from(supervisor.hub_pid);
    // Aimed at a process group, or at every process: the sign-extended
    // 64-bit form of the negative pid, and all-bits for -1.
    let session_group = 0u64.wrapping_sub(u64::from(supervisor.session_pgid));
    let hub_group = 0u64.wrapping_sub(u64::from(supervisor.hub_pgid));
    let everyone = u64::MAX;
    let mut rules = vec![
        (
            libc::SYS_kill,
            targeted(
                &sorted(&[session, hub, session_group, hub_group, everyone]),
                0,
            )?,
        ),
        (libc::SYS_tkill, targeted(&sorted(&[session, hub]), 0)?),
        (libc::SYS_pidfd_open, targeted(&sorted(&[session, hub]), 0)?),
    ];
    // Aimed at the session or hub through either argument: the thread group
    // or the thread.
    let mut tgkill = targeted(&sorted(&[session, hub]), 0)?;
    tgkill.extend(targeted(&sorted(&[session, hub]), 1)?);
    rules.push((libc::SYS_tgkill, tgkill));
    Ok(rules)
}

/// The values sorted and deduplicated: the session and hub slots name one
/// process when no hub spawned the session.
#[cfg(target_os = "linux")]
fn sorted(values: &[u64]) -> Vec<u64> {
    let mut ordered = values.to_vec();
    ordered.sort_unstable();
    ordered.dedup();
    ordered
}

#[cfg(test)]
mod deferred_tests {
    use super::*;

    #[test]
    fn restore_failed_marker_is_private() {
        if !fakes::under_group_writable_umask(concat!(
            module_path!(),
            "::restore_failed_marker_is_private"
        )) {
            return;
        }
        use std::os::unix::fs::PermissionsExt as _;
        let temp = fakes::TempDir::new("restore-marker-private");
        let dir = baseline::StatePaths {
            dir: temp.path().to_path_buf(),
            baseline: temp.path().join("baseline.json"),
            baseline_lock: temp.path().join("baseline.lock"),
            active_lock: temp.path().join("active.lock"),
            identity_marker: temp.path().join("identity"),
            identity: baseline::Identity {
                path: temp.path().to_path_buf(),
                in_repository: false,
            },
        };
        let mut report = Report {
            restored: vec![],
            failed: vec![RestoreFailure {
                path: "x".into(),
                message: "failed".into(),
            }],
        };
        assert!(record_restore_failure(&dir, &mut report));
        assert_eq!(
            std::fs::metadata(restore_failed_marker(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // A failed marker write can refuse later commands; exercise its stale-file case directly.
    #[test]
    fn restore_failed_marker_survives_a_leftover_temp_file() {
        if !fakes::under_group_writable_umask(concat!(
            module_path!(),
            "::restore_failed_marker_survives_a_leftover_temp_file"
        )) {
            return;
        }
        use std::os::unix::fs::PermissionsExt as _;
        let temp = fakes::TempDir::new("restore-marker-leftover");
        let dir = baseline::StatePaths {
            dir: temp.path().to_path_buf(),
            baseline: temp.path().join("baseline.json"),
            baseline_lock: temp.path().join("baseline.lock"),
            active_lock: temp.path().join("active.lock"),
            identity_marker: temp.path().join("identity"),
            identity: baseline::Identity {
                path: temp.path().to_path_buf(),
                in_repository: false,
            },
        };
        std::fs::write(
            temp.path()
                .join(format!(".restore-failed-{}.tmp", std::process::id())),
            b"leftover",
        )
        .unwrap();
        let mut report = Report {
            restored: vec![],
            failed: vec![RestoreFailure {
                path: "x".into(),
                message: "failed".into(),
            }],
        };
        assert!(record_restore_failure(&dir, &mut report), "{report:?}");
        let marker = restore_failed_marker(&dir);
        let recorded: Vec<RestoreFailure> =
            serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
        assert_eq!(recorded, report.failed);
        // `docs/state.md`, "File permissions": files are created with mode 0600.
        assert_eq!(
            std::fs::metadata(marker).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn call_open_marker_is_private() {
        if !fakes::under_group_writable_umask(concat!(
            module_path!(),
            "::call_open_marker_is_private"
        )) {
            return;
        }
        use std::os::unix::fs::PermissionsExt as _;
        let temp = fakes::TempDir::new("protected-marker-private");
        let dir = baseline::StatePaths {
            dir: temp.path().to_path_buf(),
            baseline: temp.path().join("baseline.json"),
            baseline_lock: temp.path().join("baseline.lock"),
            active_lock: temp.path().join("active.lock"),
            identity_marker: temp.path().join("identity"),
            identity: baseline::Identity {
                path: temp.path().to_path_buf(),
                in_repository: false,
            },
        };
        mark_call_open(&dir).unwrap();
        assert_eq!(
            std::fs::metadata(call_open_marker(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    /// The last call's end, probing while a spawn of another process is
    /// between fork and exec, clears the mark: the child holds a copy of the
    /// call's lock until it execs, and that copy is not a live call.
    #[cfg(target_os = "linux")]
    #[test]
    #[allow(
        unsafe_code,
        reason = "a pre_exec is the only way to stop a child between fork and exec"
    )]
    fn the_last_end_clears_the_mark_when_a_child_holds_its_lock() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::process::CommandExt as _;
        use std::sync::mpsc;
        use std::time::Duration;

        let temp = fakes::TempDir::new("protected-end-spawn-window");
        let dir = baseline::StatePaths {
            dir: temp.path().to_path_buf(),
            baseline: temp.path().join("baseline.json"),
            baseline_lock: temp.path().join("baseline.lock"),
            active_lock: temp.path().join("active.lock"),
            identity_marker: temp.path().join("identity"),
            identity: baseline::Identity {
                path: temp.path().to_path_buf(),
                in_repository: false,
            },
        };
        let active = ActiveLock::open(&dir.active_lock).unwrap();
        active.lock_shared().unwrap();
        mark_call_open(&dir).unwrap();
        let marker = call_open_marker(&dir);

        let (mut stopped_read, stopped_write) = std::io::pipe().unwrap();
        let (go_read, mut go_write) = std::io::pipe().unwrap();
        let mut command = std::process::Command::new("true");
        // SAFETY: the closure runs in the child between fork and exec, where
        // only async-signal-safe calls are sound. It calls only write and
        // read, on descriptors it owns; it takes no lock and allocates nothing.
        unsafe {
            command.pre_exec(move || {
                rustix::io::write(&stopped_write, b"s")
                    .map_err(|errno| std::io::Error::from_raw_os_error(errno.raw_os_error()))?;
                let mut release = [0_u8; 1];
                rustix::io::read(&go_read, &mut release)
                    .map_err(|errno| std::io::Error::from_raw_os_error(errno.raw_os_error()))?;
                Ok(())
            });
        }
        let spawning = std::thread::spawn(move || support::spawn::spawn(&mut command).unwrap());
        let mut stopped = [0_u8; 1];
        stopped_read.read_exact(&mut stopped).unwrap();

        let (ended_tx, ended) = mpsc::channel();
        std::thread::spawn(move || {
            let _sent = ended_tx.send(close_call(&dir, active));
        });
        // With the bug the end returns at once; a fixed end waits for the spawn.
        let early = fakes::Deadline::after(Duration::from_secs(1))
            .recv(&ended)
            .ok();
        go_write.write_all(b"x").unwrap();
        let mut child = spawning.join().unwrap();
        child.wait().unwrap();
        let outcome = match early {
            Some(outcome) => outcome,
            None => fakes::Deadline::after(Duration::from_secs(10))
                .recv(&ended)
                .unwrap(),
        };

        assert_eq!(outcome, Ok(()));
        assert!(
            !marker.exists(),
            "a child's copy of the lock is not a live call"
        );
    }

    /// A child that is finishing its exec can still hold a copy of an ended
    /// call's lock. The copy here outlives the end, as such a child's would.
    #[test]
    fn a_copy_of_an_ended_calls_hold_is_not_a_live_call() {
        let temp = fakes::TempDir::new("protected-end-copied-hold");
        let home = temp.path().join("home");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace created");
        let clock = fakes::clock::FakeClock::new();
        let bound = std::time::Duration::from_secs(5);
        let handle = ProtectedPaths::deferred(&home, &workspace).expect("handle opens");
        let guard = handle
            .begin(&workspace, "git", bound, clock.as_ref())
            .expect("the call begins")
            .guard;
        let marker = call_open_marker(&guard.dir);
        assert!(marker.exists(), "the running call is marked");
        let _copy = guard.active.try_clone().expect("the hold duplicates");

        let report = guard.finish();

        assert_eq!(report.failed, Vec::new());
        assert!(!marker.exists(), "a copy of the lock is not a live call");
    }

    #[test]
    fn open_or_defer_uses_existing_project_state() {
        let temp = fakes::TempDir::new("fiber-protected-existing-project-state");
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join("projects")).expect("project state directory created");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).expect("workspace created");

        let (handle, _) = ProtectedPaths::open_or_defer(
            &home,
            &workspace,
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("existing project state opens");
        assert!(!handle.deferred_identity);
    }

    #[test]
    fn deferred_rejects_a_home_that_is_a_file() {
        let temp = fakes::TempDir::new("fiber-protected-deferred-file-home");
        let home = temp.path().join("home");
        std::fs::write(&home, b"not a directory").expect("home file created");
        let error = ProtectedPaths::deferred(&home, temp.path())
            .expect_err("a file cannot be a protected-path home");
        assert!(matches!(
            error,
            ProtectedPathsOpenError::HomeNotDirectory { .. }
        ));
    }
}
