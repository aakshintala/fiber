//! How a process the test did not spawn ended, and who held a file lock
//! meanwhile (`docs/testing/running.md`, "Flaky tests"). It only builds
//! failure text: every failed lookup, open or read becomes part of the text.

use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{major, minor};
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use support::clock::Clock;

use crate::clock::SystemClock;
use crate::{POLL, pid_alive};

/// A watch on one process, armed while it is alive and then started. The
/// process is never signalled or reaped.
pub struct ExitWatch {
    pid: u32,
    pidfd: Result<OwnedFd, String>,
    lock: PathBuf,
}

/// A started [`ExitWatch`]: one observer thread. Dropping it ends the thread.
pub struct Observing {
    pid: u32,
    stop: mpsc::Sender<()>,
    thread: thread::JoinHandle<Seen>,
    killed: Instant,
}

struct Seen {
    pidfd: Result<OwnedFd, String>,
    exited: Option<Instant>,
    holder: Option<(i64, bool)>,
    lock_error: Option<String>,
    poll_error: Option<String>,
}

impl ExitWatch {
    /// Opens a pidfd on `pid`, and remembers `lock`, whose flock holders the
    /// observer reports.
    #[must_use]
    pub fn arm(pid: u32, lock: PathBuf) -> Self {
        let pidfd = i32::try_from(pid)
            .ok()
            .and_then(Pid::from_raw)
            .ok_or_else(|| "not a pid".to_owned())
            .and_then(|pid| {
                pidfd_open(pid, PidfdFlags::empty()).map_err(|error| error.to_string())
            });
        Self { pid, pidfd, lock }
    }

    /// Starts the observer. `killed` is when the step that should end the
    /// process ran; times are reported from it.
    #[must_use]
    pub fn observe(self, killed: Instant) -> Observing {
        let (stop, stopped) = mpsc::channel();
        let pid = self.pid;
        let thread = thread::spawn(move || watch(self, &stopped));
        Observing {
            pid,
            stop,
            thread,
            killed,
        }
    }
}

fn watch(watch: ExitWatch, stopped: &mpsc::Receiver<()>) -> Seen {
    let ExitWatch { pidfd, lock, .. } = watch;
    let mut exited = None;
    let mut holder = None;
    let mut lock_error = None;
    let mut poll_error = None;
    // The device and inode stay the same for the file's life, and are looked
    // up once it exists.
    let mut file = None;
    loop {
        // Asked before sampling, so one last sample follows the stop.
        let last = !matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty));
        match flock_holder(&lock, &mut file) {
            Ok(Some(pid)) => {
                let alive = u32::try_from(pid).is_ok_and(|pid| pid > 0 && pid_alive(pid));
                holder = Some((pid, alive));
            }
            Ok(None) => {}
            Err(error) => lock_error = Some(error.to_string()),
        }
        if exited.is_some() {
            break;
        }
        // The last pass still asks, without waiting, so an exit just before
        // the stop is seen.
        let within = if last { Duration::ZERO } else { POLL };
        match pidfd.as_ref().map(|fd| readable(fd, within)) {
            // Sample the lock once more after the exit.
            Ok(Ok(true)) => exited = Some(SystemClock.now()),
            Ok(Ok(false)) if last => break,
            Ok(Ok(false)) => {}
            Ok(Err(error)) => {
                poll_error = Some(error.to_string());
                if last {
                    break;
                }
                SystemClock.sleep(POLL);
            }
            Err(_) if last => break,
            Err(_) => SystemClock.sleep(POLL),
        }
    }
    Seen {
        pidfd,
        exited,
        holder,
        lock_error,
        poll_error,
    }
}

fn readable(fd: &OwnedFd, within: Duration) -> io::Result<bool> {
    let timeout = Timespec::try_from(within).map_err(io::Error::other)?;
    let mut fds = [PollFd::new(fd, PollFlags::IN)];
    Ok(poll(&mut fds, Some(&timeout))? > 0)
}

/// The pid `/proc/locks` shows holding an flock on `path`'s file. That is the
/// process that took the lock, not one that inherited the descriptor, so it
/// can name a process that has exited while another still holds the lock.
fn flock_holder(path: &Path, file: &mut Option<(u64, u64)>) -> io::Result<Option<i64>> {
    let (dev, inode) = match *file {
        Some(file) => file,
        None => {
            let metadata = fs::metadata(path)?;
            *file.insert((metadata.dev(), metadata.ino()))
        }
    };
    Ok(holder_in(&fs::read_to_string("/proc/locks")?, dev, inode))
}

/// The holder of an flock on the file with `dev` and `inode` in the text of
/// `/proc/locks`. Inode numbers repeat between filesystems, so both must match.
fn holder_in(locks: &str, dev: u64, inode: u64) -> Option<i64> {
    let wanted = format!("{:02x}:{:02x}:{inode}", major(dev), minor(dev));
    locks.lines().find_map(|line| {
        // `1: FLOCK ADVISORY WRITE <pid> <major>:<minor>:<inode> 0 EOF`, the
        // device in hex; a blocked waiter has `->` second, and holds nothing.
        let mut fields = line.split_whitespace().skip(1);
        if fields.next() != Some("FLOCK") {
            return None;
        }
        let pid = fields.nth(2)?.parse().ok()?;
        (fields.next()? == wanted).then_some(pid)
    })
}

/// The last holder seen, and any lookup that failed, which may have hidden a
/// later one.
fn holder_text(holder: Option<(i64, bool)>, lock_error: Option<String>) -> String {
    let seen = holder.map(|(holder, alive)| {
        let alive = if alive { "alive" } else { "not alive" };
        format!("last flock holder seen: pid={holder} ({alive})")
    });
    match (seen, lock_error) {
        (Some(seen), Some(error)) => format!("{seen}; a flock holder lookup failed: {error}"),
        (Some(seen), None) => seen,
        (None, Some(error)) => format!("flock holder unavailable: {error}"),
        (None, None) => "no flock holder seen".to_owned(),
    }
}

/// The wait status the kernel kept for a pidfd's process, readable once the
/// process is reaped, by whoever reaped it.
#[allow(
    unsafe_code,
    reason = "PIDFD_GET_INFO is an ioctl with no safe wrapper in the crates Fiber uses"
)]
fn exit_status(pidfd: &OwnedFd) -> Result<ExitStatus, String> {
    // SAFETY: `pidfd_info` is plain integers, so all zeroes is a value of it.
    let mut info: libc::pidfd_info = unsafe { std::mem::zeroed() };
    info.mask = u64::from(libc::PIDFD_INFO_EXIT);
    // SAFETY: the request number carries the size of `pidfd_info`, and `info`
    // is a live, writable value of that type for the whole call.
    let result = unsafe { libc::ioctl(pidfd.as_raw_fd(), libc::PIDFD_GET_INFO, &raw mut info) };
    if result != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    if info.mask & u64::from(libc::PIDFD_INFO_EXIT) == 0 {
        return Err("the kernel returned no exit information".to_owned());
    }
    Ok(ExitStatus::from_raw(info.exit_code))
}

impl Observing {
    /// Ends the observer and says how the process ended, how long after
    /// `killed`, and who last held the lock.
    #[must_use]
    pub fn report(self) -> String {
        drop(self.stop);
        let pid = self.pid;
        let Ok(seen) = self.thread.join() else {
            return format!("process {pid}: observer panicked");
        };
        let ended = match (&seen.pidfd, seen.exited) {
            (Err(error), _) => format!("exit status unavailable: pidfd_open: {error}"),
            (Ok(_), None) => match seen.poll_error {
                Some(error) => format!("exit not observed: poll: {error}"),
                None => "still running".to_owned(),
            },
            (Ok(pidfd), Some(at)) => {
                let after = at.saturating_duration_since(self.killed);
                match exit_status(pidfd) {
                    Ok(status) => format!("ended with {status} {after:?} after the kill"),
                    Err(error) => {
                        format!("ended {after:?} after the kill, exit status unavailable: {error}")
                    }
                }
            }
        };
        let holder = holder_text(seen.holder, seen.lock_error);
        format!("process {pid} {ended}; {holder}")
    }
}

#[cfg(test)]
#[path = "exit_watch_tests.rs"]
mod tests;
