//! One temporary directory per test, removed on drop
//! (`docs/testing.md`, "Running tests").

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::BuildHasher;
use std::io;
#[cfg(any(target_os = "macos", test))]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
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

// debt: ceiling two TempDir implementations, one in each crate. Upgrade trigger: a third copy is
// needed; consolidate without restoring support's fakes dev edge.
/// A temporary directory, owned by the caller.
///
/// Drop removes it, including a nested directory left mode `0o000` or
/// `0o555`, once no live process holds it: a holder still running past the
/// bound fails the test naming the directory and the holder. A directory
/// the caller already removed is left alone.
pub struct TempDir {
    path: PathBuf,
    owner: Option<String>,
    holders_within: Duration,
    /// Hears each holder scan of the drop, so a test can release a holder
    /// only once the drop has seen it.
    #[cfg(test)]
    scanned: Option<mpsc::Sender<Vec<u32>>>,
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
            #[cfg(test)]
            scanned: None,
            path,
            owner: creating_thread_name(),
            holders_within: MUST_SUCCEED_WITHIN,
        }
    }

    /// Creates `<parent>/<prefix>-<8 lowercase hex digits>` and records its
    /// creating process in sibling `<dir>.fiber-owner-pid`. Before creation,
    /// matching directories and markers owned by this uid are removed when
    /// their owner has exited and no process holds the directory. Put a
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
            #[cfg(test)]
            scanned: None,
            path,
            owner: creating_thread_name(),
            holders_within: MUST_SUCCEED_WITHIN,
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

    /// Sets how long the drop waits for the directory's holders, for a test
    /// whose holder outlives it on purpose. The default is
    /// [`MUST_SUCCEED_WITHIN`].
    pub fn set_holders_within(&mut self, within: Duration) {
        self.holders_within = within;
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
        let scan = |path: &Path| {
            let found = holder_pids(path);
            #[cfg(test)]
            if let (Some(scanned), Ok(pids)) = (&self.scanned, &found) {
                match scanned.send(pids.clone()) {
                    Ok(()) | Err(_) => {}
                }
            }
            found
        };
        let holders =
            wait_for_holders_with_scan(&self.path, &clock, clock.now(), self.holders_within, scan);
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
    let mut child = match support::spawn::spawn(
        &mut Command::new("ps")
            .args(["-o", "args=", "-p", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    ) {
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
#[cfg(test)]
fn wait_for_holders(path: &Path, clock: &dyn Clock, start: Instant, bound: Duration) -> Vec<u32> {
    wait_for_holders_with_scan(path, clock, start, bound, holder_pids)
}

fn wait_for_holders_with_scan(
    path: &Path,
    clock: &dyn Clock,
    start: Instant,
    bound: Duration,
    mut scan_holders: impl FnMut(&Path) -> io::Result<Vec<u32>>,
) -> Vec<u32> {
    loop {
        // A failed scan still means nothing to wait for on drop.
        let holders = scan_holders(path).unwrap_or_default();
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
fn holder_pids(path: &Path) -> io::Result<Vec<u32>> {
    let dir = fs::canonicalize(path)?;
    let own = std::process::id();
    let mut holders = Vec::new();
    for pid in candidate_pids()? {
        if !scanned_pid(pid, own) {
            continue;
        }
        if holds(&dir, pid) {
            holders.push(pid);
        }
    }
    holders.sort();
    Ok(holders)
}

/// Whether `pid` is even a scan candidate: an id of 1 or less reaches
/// processes the test does not own, and the test's own process is never
/// its own holder.
fn scanned_pid(pid: u32, own: u32) -> bool {
    pid > 1 && pid != own
}

/// Every pid the scan filters: the `/proc` entries naming one.
#[cfg(target_os = "linux")]
fn candidate_pids() -> io::Result<Vec<u32>> {
    let entries = fs::read_dir("/proc")?;
    let mut pids = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Some(pid) = parse_pid(&entry.file_name()) {
            pids.push(pid);
        }
    }
    Ok(pids)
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
fn holds(dir: &Path, pid: u32) -> bool {
    let proc = Path::new("/proc").join(pid.to_string());
    for file in ["cwd", "exe"] {
        if let Ok(target) = fs::read_link(proc.join(file))
            && support::peer::within_dir(dir, &target)
        {
            return true;
        }
    }
    let Ok(fds) = fs::read_dir(proc.join("fd")) else {
        return false;
    };
    for fd in fds.flatten() {
        if let Ok(target) = fs::read_link(fd.path())
            && support::peer::within_dir(dir, &target)
        {
            return true;
        }
    }
    false
}

/// Every pid the kernel lists right now, best-effort: whatever
/// `proc_listallpids` reports, skipping nothing. The holder scan filters and
/// matches these; it never kills.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "proc_listallpids into a caller-sized pid buffer: the size probe passes no buffer, and the fill passes a buffer the probe sized"
)]
#[must_use]
fn all_pids() -> Vec<u32> {
    // SAFETY: the size probe passes a null buffer with no room, so the
    // kernel writes nothing and reports how many pids it holds.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    if count == 0 {
        return Vec::new();
    }
    let mut buffer: Vec<libc::pid_t> = vec![0; count];
    let Ok(size) = libc::c_int::try_from(buffer.len() * std::mem::size_of::<libc::pid_t>()) else {
        return Vec::new();
    };
    // SAFETY: `buffer` is `count` whole pids alive for the call, and `size`
    // is its whole length; the kernel fills it or fails.
    let filled =
        unsafe { libc::proc_listallpids(buffer.as_mut_ptr().cast::<libc::c_void>(), size) };
    let Ok(filled) = usize::try_from(filled) else {
        return Vec::new();
    };
    buffer.truncate(filled.min(buffer.len()));
    buffer
        .into_iter()
        .filter_map(|pid| u32::try_from(pid).ok())
        .collect()
}

/// The current directory and executable image of one macOS process,
/// best-effort: whatever the kernel reports, skipping what it does not, so a
/// vanished or foreign-owned process contributes nothing. The holder scan
/// matches these against the directory; it never kills.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[must_use]
fn dirs_of(pid: support::peer::Pid) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = current_dir_of(pid) {
        dirs.push(dir);
    }
    if let Some(image) = image_of(pid) {
        dirs.push(image);
    }
    dirs
}

/// The current directory of one macOS process from its vnode info, or
/// nothing when the kernel does not report it.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "proc_pidinfo PROC_PIDVNODEPATHINFO into a caller-sized proc_vnodepathinfo: the pid converts losslessly, the flavor and zero arg are fixed, and the buffer is exactly one structure the kernel fills or fails"
)]
fn current_dir_of(pid: support::peer::Pid) -> Option<PathBuf> {
    let pid_arg = libc::c_int::try_from(pid.0).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_vnodepathinfo>()).ok()?;
    // SAFETY: `pid_arg` is the wanted pid, the flavor and zero arg select
    // the vnode-path info of that pid, and `info` with `size` is one whole
    // `proc_vnodepathinfo` of plain integers the kernel fills or fails.
    let read = unsafe {
        libc::proc_pidinfo(
            pid_arg,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast::<libc::c_void>(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: the call above filled every byte or failed, and the size
    // check holds a whole structure.
    let info = unsafe { info.assume_init() };
    // SAFETY: `vip_path` is one contiguous kernel-filled path of plain
    // bytes; reading it never outruns the structure.
    let raw = unsafe {
        std::slice::from_raw_parts(
            info.pvi_cdir.vip_path.as_ptr().cast::<u8>(),
            std::mem::size_of_val(&info.pvi_cdir.vip_path),
        )
    };
    path_from_cstr(raw)
}

/// The executable image of one macOS process from `proc_pidpath`, or nothing
/// when the kernel does not report it.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "proc_pidpath into a caller-sized byte buffer: the pid converts losslessly, the buffer is MAXPATHLEN zeroed bytes alive for the call, and the size is its whole length"
)]
fn image_of(pid: support::peer::Pid) -> Option<PathBuf> {
    let pid_arg = libc::c_int::try_from(pid.0).ok()?;
    let length = usize::try_from(libc::MAXPATHLEN).ok()?;
    let mut buffer: Vec<libc::c_char> = vec![0; length];
    let Ok(size) = u32::try_from(buffer.len()) else {
        return None;
    };
    // SAFETY: `buffer` is `length` whole bytes alive for the call, and
    // `size` is its whole length; the kernel fills it or fails.
    let read =
        unsafe { libc::proc_pidpath(pid_arg, buffer.as_mut_ptr().cast::<libc::c_void>(), size) };
    if read < 0 {
        return None;
    }
    // SAFETY: the buffer was zeroed and the kernel filled at most `length`
    // bytes, so a NUL ends it; reading to that NUL never outruns it.
    let raw = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len()) };
    path_from_cstr(raw)
}

/// The path the kernel wrote into a NUL-terminated byte buffer: the bytes up
/// to the first NUL, never an empty path.
#[cfg(any(target_os = "macos", test))]
fn path_from_cstr(bytes: &[u8]) -> Option<PathBuf> {
    let end = bytes.iter().position(|byte| *byte == 0)?;
    let path = bytes.get(..end)?;
    if path.is_empty() {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(path)))
}

/// Every pid the scan filters: whatever the kernel lists.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where it is not compiled.
#[cfg_attr(false, mutants::skip)]
fn candidate_pids() -> io::Result<Vec<u32>> {
    let pids = all_pids();
    if pids.is_empty() {
        // macOS always has at least PID 1; all_pids uses an empty list for
        // syscall failures, so it cannot be a complete scan.
        Err(io::Error::other("macOS process scan returned no pids"))
    } else {
        Ok(pids)
    }
}

/// Whether `pid` holds `dir`: its working directory or executable image
/// resolves under it.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where it is not compiled.
#[cfg_attr(false, mutants::skip)]
fn holds(dir: &Path, pid: u32) -> bool {
    dirs_of(support::peer::Pid(pid))
        .iter()
        .any(|candidate| support::peer::within_dir(dir, candidate))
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
    sweep_directory_with_uids_and_scan(
        path,
        marker,
        current_uid,
        directory_uid,
        marker_uid,
        holder_pids,
    );
}

fn sweep_directory_with_uids_and_scan(
    path: &Path,
    marker: &Path,
    current_uid: u32,
    directory_uid: u32,
    marker_uid: u32,
    scan_holders: impl FnOnce(&Path) -> io::Result<Vec<u32>>,
) {
    if !same_euid(directory_uid, current_uid) || !same_euid(marker_uid, current_uid) {
        return;
    }
    let Some(pid) = owner_pid(marker, current_uid) else {
        return;
    };
    if sweep_must_keep_directory(pid_alive(pid), || {
        scan_holders(path).map_or(true, |holders| !holders.is_empty())
    }) {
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
        match fs::DirBuilder::new().mode(0o700).create(&path) {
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
