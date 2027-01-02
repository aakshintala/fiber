use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use rustix::fs::{FlockOperation, flock};
use support::clock::Clock;

use super::ExitWatch;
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

#[test]
fn an_orphans_end_is_reported_as_it_ended() {
    for (end, status) in [
        ("exit 0", "exit status: 0"),
        ("exit 1", "exit status: 1"),
        ("kill -KILL $$", "signal: 9 (SIGKILL)"),
    ] {
        let report = watched_orphan(end);
        assert!(
            report.contains(&format!("ended with {status} "))
                || report.contains("exit status unavailable: "),
            "{end}: {report}"
        );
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
