//! One temporary directory per test, removed on drop
//! (`docs/testing.md`, "Running tests").

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::BuildHasher;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use support::clock::Clock;

use crate::MUST_SUCCEED_WITHIN;
use crate::clock::SystemClock;
use crate::deadline::Deadline;
use crate::process_group::{pid_alive, pids_exit, stop_closed};

/// The suffix of the sibling marker naming a temporary directory's owner.
const OWNER_MARKER: &str = ".fiber-owner-pid";

/// How many names [`TempDir::new`] tries before giving up.
const ATTEMPTS: usize = 64;

/// How long [`command_line`] waits for its `ps` when the drop names a
/// holder: the test has already failed, so a hung `ps` must not add a
/// must-succeed wait per holder.
const COMMAND_LINE_TIMEOUT: Duration = Duration::from_secs(5);

static NEXT: AtomicU64 = AtomicU64::new(0);
static STATE: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// A temporary directory, owned by the caller.
///
/// Drop removes it, including a nested directory left mode `0o000` or
/// `0o555`, once no live process holds it: a holder still running past the
/// bound fails the test naming the directory and the holder. A directory
/// the caller already removed is left alone.
pub struct TempDir {
    path: PathBuf,
    owner: Option<String>,
}

/// The name of the thread creating the directory, best-effort: the test's
/// name on a test thread, for the drop failure to name.
// Exempt: feeds only the drop failure message text naming the creating test; no consumer reads it.
// (`docs/testing/mutants.md`, "Proving a test bites").
#[cfg_attr(false, mutants::skip)]
fn creating_thread_name() -> Option<String> {
    thread::current().name().map(str::to_owned)
}

impl TempDir {
    /// Creates `<temp>/<prefix>-<8 lowercase hex digits>` and records its
    /// creating process in sibling `<dir>.fiber-owner-pid`. Before creation,
    /// matching directories and markers owned by this uid are removed when
    /// their owner has exited and no process holds the directory.
    ///
    /// # Panics
    ///
    /// When the system temporary directory cannot be read for the sweep or
    /// the marker cannot be written, as well as when creating the directory
    /// fails.
    #[allow(
        clippy::panic,
        reason = "a directory without its owner marker cannot be safely returned"
    )]
    pub fn new(prefix: &str) -> Self {
        let parent = std::env::temp_dir();
        sweep(&parent, prefix);
        let path = create(&parent, prefix, std::iter::from_fn(suffix));
        let marker = owner_marker_path(&path);
        if let Err(error) = fs::write(&marker, std::process::id().to_string()) {
            remove_owned(&path);
            panic!("writing {}: {error}", marker.display());
        }
        Self {
            path,
            owner: creating_thread_name(),
        }
    }

    /// Creates `<parent>/<prefix>-<8 lowercase hex digits>` and records its
    /// creating process in sibling `<dir>.fiber-owner-pid`. Before creation,
    /// matching directories and markers owned by this uid are removed when
    /// their owner has exited and no process holds the directory. A
    /// directory that holds a socket or a Fiber home a `fiber` process runs
    /// in under a short parent such as `/tmp`: socket paths are limited to
    /// SUN_LEN bytes.
    ///
    /// # Panics
    ///
    /// When the parent cannot be read for the sweep or the marker cannot be
    /// written, as well as when creating the directory fails.
    #[allow(
        clippy::panic,
        reason = "a directory without its owner marker cannot be safely returned"
    )]
    pub fn under(parent: &Path, prefix: &str) -> Self {
        sweep(parent, prefix);
        let path = create(parent, prefix, std::iter::from_fn(suffix));
        let marker = owner_marker_path(&path);
        if let Err(error) = fs::write(&marker, std::process::id().to_string()) {
            remove_owned(&path);
            panic!("writing {}: {error}", marker.display());
        }
        Self {
            path,
            owner: creating_thread_name(),
        }
    }

    /// Writes `content` to `rel` under the directory, creating parent
    /// directories first.
    ///
    /// # Panics
    ///
    /// When a parent directory cannot be created or the file cannot be
    /// written.
    #[allow(
        clippy::panic,
        clippy::unwrap_used,
        reason = "a test helper; a failure is the test's"
    )]
    pub fn write(&self, rel: &str, content: &str) {
        let path = self.path.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// The directory's path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // A drop while unwinding never waits and never panics: the original
        // failure is already on its way out, so this only tries to remove.
        if thread::panicking() {
            remove_owned(&self.path);
            return;
        }
        let clock = SystemClock;
        let holders = wait_for_holders(&self.path, &clock, clock.now(), MUST_SUCCEED_WITHIN);
        if !holders.is_empty() {
            fail_on_holders(&self.path, self.owner.as_deref(), &holders);
        }
        remove_owned(&self.path);
    }
}

/// The owner marker beside `path`, with the suffix appended without converting
/// a potentially non-UTF-8 parent path.
fn owner_marker_path(path: &Path) -> PathBuf {
    let mut marker = path.as_os_str().to_os_string();
    marker.push(OWNER_MARKER);
    PathBuf::from(marker)
}

/// Removes `path`, making a read-only tree writable first. A directory the
/// test already removed makes the second removal a no-op.
fn remove(path: &Path) -> bool {
    match remove_directory(path) {
        Ok(()) => true,
        Err(_) => {
            restore_modes(path);
            remove_directory(path).is_ok()
        }
    }
}

fn remove_directory(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Removes a directory's marker only after the directory is gone.
fn remove_owned(path: &Path) -> bool {
    if !remove(path) {
        return false;
    }
    match remove_marker(&owner_marker_path(path)) {
        Ok(()) | Err(_) => {}
    }
    true
}

fn remove_marker(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn same_euid(owner_uid: u32, current_uid: u32) -> bool {
    owner_uid == current_uid
}

/// Panics naming the directory, the test that created it and every holder
/// pid with its command line, from a final fresh scan.
#[allow(
    clippy::panic,
    reason = "the drop names the holders that outlived the test; a failure past the bound fails the test"
)]
fn fail_on_holders(path: &Path, owner: Option<&str>, holders: &[u32]) -> ! {
    panic!("{}", holders_message(path, owner, holders))
}

/// The drop failure: the directory, the creating test and every holder pid
/// with its command line, from a final fresh scan.
fn holders_message(path: &Path, owner: Option<&str>, holders: &[u32]) -> String {
    let holders = holders
        .iter()
        .map(|pid| {
            let command = command_line(*pid);
            format!("pid {pid} ({command})")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "temp dir {} for test {} outlived by {holders}",
        path.display(),
        owner.unwrap_or("an unnamed test")
    )
}

/// The command line of one process for the drop failure, or `<gone>` when it
/// cannot be read: a best-effort diagnostic, never a wait.
// Exempt: feeds only the drop failure message text naming each holder pid; no consumer reads it.
// (`docs/testing/mutants.md`, "Proving a test bites").
#[cfg_attr(false, mutants::skip)]
fn command_line(pid: u32) -> String {
    const GONE: &str = "<gone>";
    let mut child = match Command::new("ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return GONE.to_owned(),
    };
    let mut stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => return GONE.to_owned(),
    };
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let mut out = String::new();
        let read = std::io::Read::read_to_string(&mut stdout, &mut out).map(|_| out);
        match done.send(read) {
            Ok(()) | Err(_) => {}
        }
    });
    match Deadline::after(COMMAND_LINE_TIMEOUT).recv(&finished) {
        Ok(Ok(out)) => {
            let line = out.trim();
            if line.is_empty() {
                GONE.to_owned()
            } else {
                line.to_owned()
            }
        }
        Ok(Err(_)) | Err(_) => {
            match child.kill() {
                Ok(()) | Err(_) => {}
            }
            match child.wait() {
                Ok(_) | Err(_) => {}
            }
            GONE.to_owned()
        }
    }
}

/// Makes every directory under `path` writable, then readable, so a later
/// `remove_dir_all` can finish. A symlink is left alone: following it would
/// change a tree outside `path`.
fn restore_modes(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    // `symlink_metadata` reports a symlink as not a directory.
    if !meta.is_dir() {
        return;
    }
    let mut perms = meta.permissions();
    perms.set_mode(0o755);
    if fs::set_permissions(path, perms).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        restore_modes(&entry.path());
    }
}

/// The pids still holding `path` once `bound` past `start` runs out on
/// `clock`: scans, waits the listed pids out under what remains of the
/// bound, and rescans until nothing holds it or the bound expires. An
/// expired bound returns the first scan at once, so a post-bound fake clock
/// never waits.
fn wait_for_holders(path: &Path, clock: &dyn Clock, start: Instant, bound: Duration) -> Vec<u32> {
    loop {
        let holders = holder_pids(path);
        if holders.is_empty() {
            return holders;
        }
        let elapsed = clock.now().saturating_duration_since(start);
        if elapsed >= bound {
            return holders;
        }
        match pids_exit(&holders, Deadline::after(bound.saturating_sub(elapsed))) {
            true | false => {}
        }
        pause();
    }
}

/// One poll pause between rescan probes, holding no lock, like the existing
/// liveness loops.
// Exempt: only paces the holder rescan loop; the bound ends it either way, so no consumer
// sees a difference (`docs/testing/mutants.md`, "Proving a test bites").
#[cfg_attr(false, mutants::skip)]
fn pause() {
    let (_stop, stopped) = mpsc::channel::<()>();
    let _closed = stop_closed(&stopped);
}

/// The live holder pids of `path`: processes other than this one whose
/// working directory, executable image or (Linux only) open file resolves
/// under it. Vanished or unreadable processes are skipped, so a process
/// that exits mid-scan never fails it.
fn holder_pids(path: &Path) -> Vec<u32> {
    let Ok(dir) = fs::canonicalize(path) else {
        return Vec::new();
    };
    let own = std::process::id();
    let mut holders = Vec::new();
    for pid in candidate_pids().pids {
        if !scanned_pid(pid, own) {
            continue;
        }
        if holds(&dir, pid).unwrap_or(false) {
            holders.push(pid);
        }
    }
    holders.sort();
    holders
}

/// Whether `pid` is even a scan candidate: an id of 1 or less reaches
/// processes the test does not own, and the test's own process is never
/// its own holder.
fn scanned_pid(pid: u32, own: u32) -> bool {
    pid > 1 && pid != own
}

/// Every pid the scan filters: the `/proc` entries naming one.
#[cfg(target_os = "linux")]
fn candidate_pids() -> CandidatePids {
    let Ok(entries) = fs::read_dir("/proc") else {
        return CandidatePids {
            pids: Vec::new(),
            complete: false,
        };
    };
    let mut pids = Vec::new();
    let mut complete = true;
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        if let Some(pid) = parse_pid(&entry.file_name()) {
            pids.push(pid);
        }
    }
    CandidatePids { pids, complete }
}

/// The pid a `/proc` entry names: all digits, fitting in a pid.
#[cfg(target_os = "linux")]
fn parse_pid(name: &std::ffi::OsStr) -> Option<u32> {
    let name = name.to_str()?;
    name.parse().ok()
}

/// Whether `pid` holds `dir`: its working directory, its executable image
/// or one of its open files resolves under it.
#[cfg(target_os = "linux")]
fn holds(dir: &Path, pid: u32) -> io::Result<bool> {
    let proc = Path::new("/proc").join(pid.to_string());
    for file in ["cwd", "exe"] {
        let Some(target) = proc_entry(fs::read_link(proc.join(file)))? else {
            continue;
        };
        if support::peer::within_dir(dir, &target) {
            return Ok(true);
        }
    }
    let Some(fds) = proc_entry(fs::read_dir(proc.join("fd")))? else {
        return Ok(false);
    };
    for fd in fds {
        let Some(fd) = proc_entry(fd)? else {
            continue;
        };
        let Some(target) = proc_entry(fs::read_link(fd.path()))? else {
            continue;
        };
        if support::peer::within_dir(dir, &target) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(target_os = "linux")]
fn proc_entry<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Every pid the scan filters: whatever the kernel lists.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where it is not compiled.
#[cfg_attr(false, mutants::skip)]
fn candidate_pids() -> CandidatePids {
    let pids = support::peer::all_pids();
    let complete = !pids.is_empty();
    CandidatePids { pids, complete }
}

/// Whether `pid` holds `dir`: its working directory or executable image
/// resolves under it.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where it is not compiled.
#[cfg_attr(false, mutants::skip)]
fn holds(dir: &Path, pid: u32) -> io::Result<bool> {
    Ok(support::peer::dirs_of(support::peer::Pid(pid))
        .iter()
        .any(|candidate| support::peer::within_dir(dir, candidate)))
}

/// Eight lowercase hex digits. A process-wide counter is hashed so two calls
/// in one process differ; [`RandomState`]'s keys differ per process.
fn suffix() -> Option<String> {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let hash = STATE.hash_one(n) & 0xffff_ffff;
    Some(format!("{hash:08x}"))
}

/// Removes matching directories and orphan markers owned by this process's
/// effective uid when their owner has exited and no process holds the directory.
/// Entries with missing or unreadable markers are left alone.
#[allow(
    clippy::panic,
    reason = "a sweep that cannot inspect siblings must not return a new directory unchecked"
)]
fn sweep(parent: &Path, prefix: &str) {
    let entries = fs::read_dir(parent).unwrap_or_else(|error| {
        panic!("reading {} for stale temp dirs: {error}", parent.display())
    });
    let sibling_prefix = format!("{prefix}-");
    let current_uid = rustix::process::geteuid().as_raw();
    for entry in entries {
        let entry = entry.unwrap_or_else(|error| {
            panic!(
                "reading an entry in {} for stale temp dirs: {error}",
                parent.display()
            )
        });
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(&sibling_prefix) {
            continue;
        }
        if let Some(target_name) = name.strip_suffix(OWNER_MARKER) {
            sweep_orphan_marker(&parent.join(target_name), &entry.path(), current_uid);
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            sweep_directory(&entry.path(), current_uid);
        }
    }
}

fn sweep_directory(path: &Path, current_uid: u32) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if !metadata.is_dir() {
        return;
    }
    let marker = owner_marker_path(path);
    let Ok(marker_metadata) = fs::symlink_metadata(&marker) else {
        return;
    };
    sweep_directory_with_uids(
        path,
        &marker,
        current_uid,
        metadata.uid(),
        marker_metadata.uid(),
    );
}

fn sweep_directory_with_uids(
    path: &Path,
    marker: &Path,
    current_uid: u32,
    directory_uid: u32,
    marker_uid: u32,
) {
    if !same_euid(directory_uid, current_uid) || !same_euid(marker_uid, current_uid) {
        return;
    }
    let Some(pid) = owner_pid(marker, current_uid) else {
        return;
    };
    if sweep_must_keep_directory(pid_alive(pid), || sweep_has_holders(path)) {
        return;
    }
    if remove(path) {
        match remove_marker(marker) {
            Ok(()) | Err(_) => {}
        }
    }
}

fn sweep_orphan_marker(target: &Path, marker: &Path, current_uid: u32) {
    let Err(error) = fs::symlink_metadata(target) else {
        return;
    };
    if error.kind() != io::ErrorKind::NotFound {
        return;
    }
    let Some(pid) = owner_pid(marker, current_uid) else {
        return;
    };
    if !pid_alive(pid) {
        match remove_marker(marker) {
            Ok(()) | Err(_) => {}
        }
    }
}

fn owner_pid(marker: &Path, current_uid: u32) -> Option<u32> {
    let metadata = fs::symlink_metadata(marker).ok()?;
    if !metadata.is_file() || !same_euid(metadata.uid(), current_uid) {
        return None;
    }
    let owner = fs::read_to_string(marker).ok()?;
    let pid = owner.trim().parse::<u32>().ok()?;
    if pid > 1 && i32::try_from(pid).is_ok() {
        Some(pid)
    } else {
        None
    }
}

fn sweep_has_holders(path: &Path) -> bool {
    let Ok(dir) = fs::canonicalize(path) else {
        return true;
    };
    sweep_holder_status(candidate_pids(), |pid| holds(&dir, pid)).blocks_sweep()
}

struct CandidatePids {
    pids: Vec<u32>,
    complete: bool,
}

/// An incomplete process scan cannot prove that the directory is unheld.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SweepHolderStatus {
    Unheld,
    Held,
    Unknown,
}

impl SweepHolderStatus {
    fn blocks_sweep(self) -> bool {
        !matches!(self, Self::Unheld)
    }
}

fn sweep_holder_status(
    candidates: CandidatePids,
    mut holds: impl FnMut(u32) -> io::Result<bool>,
) -> SweepHolderStatus {
    if !candidates.complete {
        return SweepHolderStatus::Unknown;
    }
    let mut unreadable = false;
    for pid in candidates.pids {
        match holds(pid) {
            Ok(true) => return SweepHolderStatus::Held,
            Ok(false) => {}
            Err(_) => unreadable = true,
        }
    }
    if unreadable {
        SweepHolderStatus::Unknown
    } else {
        SweepHolderStatus::Unheld
    }
}

fn sweep_must_keep_directory(owner_alive: bool, has_holders: impl FnOnce() -> bool) -> bool {
    owner_alive || has_holders()
}

/// Creates `parent`/`prefix`-`suffix` with `create_dir`. An existing path,
/// including one a killed run left behind, is skipped. `suffixes` ends or
/// [`ATTEMPTS`] names are taken, then this panics naming `prefix`.
#[allow(
    clippy::panic,
    reason = "a test directory that cannot be created cannot run its test"
)]
fn create(parent: &Path, prefix: &str, suffixes: impl Iterator<Item = String>) -> PathBuf {
    for suffix in suffixes.take(ATTEMPTS) {
        let path = parent.join(format!("{prefix}-{suffix}"));
        match fs::create_dir(&path) {
            Ok(()) => return path,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => panic!("creating {}: {err}", path.display()),
        }
    }
    panic!("no unique directory for prefix {prefix}");
}

#[cfg(test)]
#[path = "temp_dir_tests.rs"]
mod tests;
