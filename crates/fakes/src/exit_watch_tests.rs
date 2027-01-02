use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use rustix::fs::{FlockOperation, flock};
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use support::clock::Clock;

use super::{ExitWatch, holder_in, holder_text};
use crate::clock::SystemClock;
use crate::{Deadline, TempDir};

/// Watches a grandchild that runs `end` once told to, after its parent has
/// exited, so the test neither spawned nor can reap it.
fn watched_orphan(end: &str) -> String {
    let dir = TempDir::new("exit-watch");
    // `read` takes the go line from fd 3, which a background job keeps.
    let mut parent = Command::new("sh")
        .args([
            "-c",
            &format!("exec 3<&0; sh -c 'read go <&3; {end}' >/dev/null & echo $!"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(parent.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let mut go = parent.stdin.take().unwrap();
    parent.wait().unwrap();
    let pid = line.trim().parse().unwrap();
    let watch = ExitWatch::arm(pid, dir.path().join("absent"));
    let observing = watch.observe(SystemClock.now());
    go.write_all(b"go\n").unwrap();
    let wait = Deadline::start().start_wait();
    crate::wait_until("the orphan exits and is reaped", wait, move || {
        !PathBuf::from(format!("/proc/{pid}")).exists()
    });
    observing.report()
}

/// Whether this kernel keeps a reaped process's exit status for a pidfd. The
/// running kernel is asked, by a call of the test's own, because a release
/// number misses a backport and the call under test cannot vouch for itself.
#[allow(
    unsafe_code,
    reason = "PIDFD_GET_INFO is an ioctl with no safe wrapper in the crates Fiber uses"
)]
fn kernel_keeps_exit_status() -> bool {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    // Opened before the reap, while the pid is still the child's.
    let pidfd = pidfd_open(pid, PidfdFlags::empty()).unwrap();
    child.wait().unwrap();
    // SAFETY: `pidfd_info` is plain integers, so all zeroes is a value of it.
    let mut info: libc::pidfd_info = unsafe { std::mem::zeroed() };
    info.mask = u64::from(libc::PIDFD_INFO_EXIT);
    // SAFETY: the request number carries the size of `pidfd_info`, and `info`
    // is a live, writable value of that type for the whole call.
    let result = unsafe { libc::ioctl(pidfd.as_raw_fd(), libc::PIDFD_GET_INFO, &raw mut info) };
    result == 0 && info.mask & u64::from(libc::PIDFD_INFO_EXIT) != 0
}

#[test]
fn an_orphans_end_is_reported_as_it_ended() {
    let keeps = kernel_keeps_exit_status();
    for (end, status) in [
        ("exit 0", "exit status: 0"),
        ("exit 1", "exit status: 1"),
        ("kill -KILL $$", "signal: 9 (SIGKILL)"),
    ] {
        let report = watched_orphan(end);
        let expected = if keeps {
            format!("ended with {status} ")
        } else {
            "exit status unavailable: ".to_owned()
        };
        assert!(report.contains(&expected), "{end}: {report}");
        assert!(report.contains(" after the kill"), "{end}: {report}");
    }
}

#[test]
fn a_held_lock_names_its_holder_and_a_free_one_has_none() {
    let dir = TempDir::new("exit-watch");
    let path = dir.path().join("session.lock");
    let file = std::fs::File::create(&path).unwrap();
    let me = std::process::id();
    let report = || {
        ExitWatch::arm(me, path.clone())
            .observe(SystemClock.now())
            .report()
    };
    assert_eq!(
        report(),
        format!("process {me} still running; no flock holder seen")
    );
    flock(&file, FlockOperation::LockExclusive).unwrap();
    assert_eq!(
        report(),
        format!("process {me} still running; last flock holder seen: pid={me} (alive)")
    );
}

#[test]
fn a_lock_on_the_same_inode_of_another_device_is_not_the_holder() {
    // Device 0x10301 is major 0x103, minor 1.
    let locks = "1: FLOCK  ADVISORY  WRITE 11 08:01:42 0 EOF\n\
                 2: FLOCK  ADVISORY  WRITE 22 103:01:42 0 EOF\n";
    assert_eq!(holder_in(locks, 0x10301, 42), Some(22));
    assert_eq!(holder_in(locks, 0x802, 42), None);
}

#[test]
fn a_failed_lookup_is_said_after_a_holder_was_seen() {
    assert_eq!(
        holder_text(Some((7, true)), Some("denied".to_owned())),
        "last flock holder seen: pid=7 (alive); a flock holder lookup failed: denied"
    );
}

#[test]
fn a_pid_that_does_not_exist_is_text() {
    // Above the kernel's largest pid.
    let report = ExitWatch::arm(i32::MAX.unsigned_abs(), PathBuf::from("/nonexistent"))
        .observe(SystemClock.now())
        .report();
    assert!(
        report.contains("exit status unavailable: pidfd_open: "),
        "{report}"
    );
    assert!(report.contains("flock holder unavailable: "), "{report}");
}
