use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::{OWNER_MARKER, TempDir, owner_marker_path, path_from_cstr};
use crate::MUST_SUCCEED_WITHIN;
use crate::children::Ready;
use crate::clock::FakeClock;
use crate::deadline::Deadline;
use support::clock::Clock;

/// The child test [`a_killed_run_leaves_a_directory_a_later_one_does_not_reuse`]
/// re-executes. Unset, the test does nothing.
const CHILD: &str = "temp_dir::tests::child_leaves_a_read_only_directory";
const CHILD_PREFIX: &str = "FAKES_TEMP_PREFIX";

#[test]
fn temporary_directories_are_private_by_default() {
    let parent = TempDir::new("private-parent");
    let child = TempDir::under(parent.path(), "private-child");
    for directory in [parent.path(), child.path()] {
        assert_eq!(
            fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[test]
fn kernel_path_uses_bytes_through_the_first_nul() {
    assert_eq!(
        path_from_cstr(b"/private/tmp/fh-aaaa1111\0tail"),
        Some(Path::new("/private/tmp/fh-aaaa1111").to_path_buf())
    );
    assert_eq!(path_from_cstr(b"\0"), None);
    assert_eq!(path_from_cstr(b""), None);
    assert_eq!(path_from_cstr(b"no-nul"), None);
    assert_eq!(
        path_from_cstr(b"/x\0\0"),
        Some(Path::new("/x").to_path_buf())
    );
}

fn name_is(path: &Path, prefix: &str) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(suffix) = name.strip_prefix(&format!("{prefix}-")) else {
        return false;
    };
    suffix.len() == 8
        && suffix
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn assert_empty_dir_and_sibling_owner_marker(path: &Path) {
    assert_eq!(
        fs::read_dir(path).unwrap().count(),
        0,
        "a new temporary directory is empty"
    );
    assert_eq!(
        fs::read_to_string(owner_marker_path(path)).unwrap(),
        std::process::id().to_string(),
        "the sibling {OWNER_MARKER} names the creating process"
    );
}

#[test]
fn under_places_the_directory_under_its_parent_and_removes_it_on_drop() {
    let parent = TempDir::new("under-parent");
    let child = TempDir::under(parent.path(), "kid");
    assert_eq!(child.path().parent(), Some(parent.path()));
    assert!(name_is(child.path(), "kid"), "{}", child.path().display());
    assert!(child.path().is_dir());
    assert_empty_dir_and_sibling_owner_marker(child.path());
    let path = child.path().to_path_buf();
    let marker = owner_marker_path(&path);
    drop(child);
    assert!(!path.exists());
    assert!(!marker.exists());
}

#[test]
fn write_creates_nested_parents_and_content() {
    let dir = TempDir::new("w");
    dir.write("a/b/c.txt", "hello");
    assert_eq!(
        fs::read_to_string(dir.path().join("a/b/c.txt")).unwrap(),
        "hello"
    );
    dir.write("top.txt", "top");
    assert_eq!(
        fs::read_to_string(dir.path().join("top.txt")).unwrap(),
        "top"
    );
    dir.write("a/b/c.txt", "again");
    assert_eq!(
        fs::read_to_string(dir.path().join("a/b/c.txt")).unwrap(),
        "again"
    );
}

#[test]
fn two_directories_differ_and_leave_nothing() {
    let parent = std::env::temp_dir();
    let a = TempDir::new("t");
    let b = TempDir::new("t");
    assert_ne!(a.path(), b.path());
    assert_eq!(a.path().parent(), Some(parent.as_path()));
    assert_eq!(b.path().parent(), Some(parent.as_path()));
    assert!(a.path().is_dir());
    assert!(b.path().is_dir());
    assert_empty_dir_and_sibling_owner_marker(a.path());
    assert_empty_dir_and_sibling_owner_marker(b.path());
    assert!(name_is(a.path(), "t"), "{}", a.path().display());
    assert!(name_is(b.path(), "t"), "{}", b.path().display());
    let path_a = a.path().to_path_buf();
    let path_b = b.path().to_path_buf();
    let marker_a = owner_marker_path(&path_a);
    let marker_b = owner_marker_path(&path_b);
    drop(a);
    drop(b);
    assert!(!path_a.exists());
    assert!(!path_b.exists());
    assert!(!marker_a.exists());
    assert!(!marker_b.exists());
}

#[test]
fn new_leaves_a_live_owner_alone() {
    let unique = TempDir::new("live-owner");
    let prefix = format!(
        "live-{}",
        unique.path().file_name().unwrap().to_string_lossy()
    );
    let live = TempDir::new(&prefix);
    let next = TempDir::new(&prefix);

    assert!(live.path().is_dir(), "the live owner's directory was swept");
    assert_empty_dir_and_sibling_owner_marker(live.path());
    assert_empty_dir_and_sibling_owner_marker(next.path());
}

#[test]
fn an_existing_candidate_is_left_and_the_next_is_created() {
    let parent = TempDir::new("skip");
    let stale = parent.path().join("pref-aaaa");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("keep"), "x").unwrap();
    let got = super::create(
        parent.path(),
        "pref",
        ["aaaa".to_owned(), "bbbb".to_owned()].into_iter(),
    );
    assert_eq!(got, parent.path().join("pref-bbbb"));
    assert!(got.is_dir());
    assert_eq!(fs::read_dir(&got).unwrap().count(), 0);
    assert!(stale.is_dir());
    assert_eq!(fs::read_to_string(stale.join("keep")).unwrap(), "x");
}

#[test]
fn every_taken_candidate_panics_naming_the_prefix() {
    let parent = TempDir::new("full");
    for suffix in ["aaaa", "bbbb"] {
        fs::create_dir(parent.path().join(format!("pref-{suffix}"))).unwrap();
    }
    let path = parent.path().to_path_buf();
    let caught = std::panic::catch_unwind(|| {
        super::create(
            &path,
            "pref",
            ["aaaa".to_owned(), "bbbb".to_owned()].into_iter(),
        )
    });
    let message = panic_message(caught.unwrap_err());
    assert!(message.contains("pref"), "{message}");
}

#[test]
fn an_error_other_than_a_taken_name_panics_at_once_naming_the_path() {
    let parent = TempDir::new("gone");
    let missing = parent.path().join("missing");
    let caught = std::panic::catch_unwind(|| {
        super::create(&missing, "pref", ["aaaa".to_owned()].into_iter())
    });
    let message = panic_message(caught.unwrap_err());
    assert!(message.contains("creating"), "{message}");
    assert!(
        message.contains(&missing.display().to_string()),
        "{message}"
    );
}

#[test]
fn a_read_only_tree_is_removed_on_drop() {
    let dir = TempDir::new("ro");
    let path = dir.path().to_path_buf();
    let locked = path.join("locked");
    fs::create_dir(&locked).unwrap();
    crate::set_mode(&locked, 0o000);
    let readonly = path.join("readonly");
    fs::create_dir(&readonly).unwrap();
    fs::write(readonly.join("file"), "x").unwrap();
    crate::set_mode(&readonly, 0o555);
    drop(dir);
    assert!(!path.exists());
}

#[test]
fn a_symlink_is_not_followed_when_modes_are_restored() {
    let outside = TempDir::new("out");
    fs::write(outside.path().join("marker"), "keep").unwrap();
    let mode = fs::metadata(outside.path()).unwrap().permissions().mode();
    let dir = TempDir::new("in");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    crate::set_mode(&locked, 0o000);
    let path = dir.path().to_path_buf();
    drop(dir);
    assert!(!path.exists());
    assert_eq!(
        fs::read_to_string(outside.path().join("marker")).unwrap(),
        "keep"
    );
    assert_eq!(
        fs::metadata(outside.path()).unwrap().permissions().mode(),
        mode
    );
}

/// Run by [`a_killed_run_leaves_a_directory_a_later_one_does_not_reuse`]:
/// creates a directory, locks a subdirectory, prints the path and waits.
/// Run on its own it does nothing.
#[test]
#[allow(clippy::print_stdout, reason = "the parent test reads this line")]
#[allow(
    clippy::print_stderr,
    reason = "the parent test quotes this line in its failure message"
)]
fn child_leaves_a_read_only_directory() {
    let Ok(prefix) = std::env::var(CHILD_PREFIX) else {
        return;
    };
    let dir = TempDir::new(&prefix);
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    crate::set_mode(&locked, 0o000);
    println!("{}", dir.path().display());
    std::io::Write::flush(&mut std::io::stdout()).unwrap();
    let mut rest = String::new();
    let read = std::io::stdin().read_line(&mut rest);
    eprintln!("read_line: {read:?}");
}

#[test]
fn a_killed_run_leaves_a_directory_a_later_one_does_not_reuse() {
    let prefix = unique_child_prefix();
    let mut child = spawn_child(&prefix);
    let leftover = printed_dir(&mut child);

    if let Some(running) = child.0.as_mut() {
        match running.kill() {
            Ok(()) | Err(_) => {}
        }
    }
    let mut killed = child.0.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = killed.wait().and_then(|status| {
            let mut stderr = String::new();
            match killed.stderr.take() {
                Some(mut pipe) => {
                    use std::io::Read;
                    pipe.read_to_string(&mut stderr).map(|_| (status, stderr))
                }
                None => Ok((status, stderr)),
            }
        });
        match tx.send(result) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    let (status, stderr) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| panic!("waited {MUST_SUCCEED_WITHIN:?} for the killed child to exit"))
        .unwrap();
    assert!(
        status.signal() == Some(9),
        "the child did not die by SIGKILL: {status}; its stderr: {stderr:?}"
    );
    assert!(
        leftover.exists(),
        "the kill left {}; the child's stderr: {stderr:?}",
        leftover.display()
    );
    let leftover_marker = owner_marker_path(&leftover);
    assert!(
        leftover_marker.exists(),
        "the killed child left sibling marker {}; its stderr: {stderr:?}",
        leftover_marker.display()
    );

    let next = TempDir::new(&prefix);
    assert_ne!(next.path(), leftover);
    assert!(next.path().is_dir());
    assert!(
        !leftover.exists(),
        "the next directory removed the killed run's leftover"
    );
    assert!(
        !leftover_marker.exists(),
        "the next directory removed the killed run's sibling marker"
    );
    assert_empty_dir_and_sibling_owner_marker(next.path());
    fs::write(next.path().join("probe"), "ok").unwrap();
}

#[test]
fn sweep_keeps_a_directory_for_either_a_live_owner_or_a_holder() {
    assert!(super::sweep_must_keep_directory(true, || false));
    assert!(super::sweep_must_keep_directory(false, || true));
    assert!(!super::sweep_must_keep_directory(false, || false));
}

#[test]
fn owner_uid_must_match_the_current_effective_uid() {
    let current = rustix::process::geteuid().as_raw();
    assert!(!super::same_euid(current.wrapping_sub(1), current));
    assert!(super::same_euid(current, current));
    assert!(!super::same_euid(current.wrapping_add(1), current));
}

#[test]
fn sweep_skips_foreign_uid_directories_and_markers() {
    let parent = TempDir::new("sweep-foreign-owner");
    let stale = parent.path().join("foreign-stale");
    fs::create_dir(&stale).unwrap();
    let marker = owner_marker_path(&stale);
    let owner = Command::new("true").spawn().unwrap();
    let owner_pid = owner.id();
    assert!(
        crate::wait_output(owner, "the foreign marker owner")
            .status
            .success()
    );
    fs::write(&marker, owner_pid.to_string()).unwrap();

    let current_uid = rustix::process::geteuid().as_raw();
    let foreign_uid = current_uid.wrapping_add(1);
    super::sweep_directory_with_uids(&stale, &marker, current_uid, foreign_uid, current_uid);
    assert!(stale.is_dir(), "a foreign-euid directory was swept");
    assert!(marker.exists(), "its marker was removed");

    super::sweep_directory_with_uids(&stale, &marker, current_uid, current_uid, foreign_uid);
    assert!(
        stale.is_dir(),
        "a directory with a foreign-euid marker was swept"
    );
    assert!(marker.exists(), "the foreign-euid marker was removed");
}

#[test]
fn sweep_keeps_a_directory_when_the_process_scan_fails() {
    let parent = TempDir::new("sweep-scan-failure-parent");
    let stale = parent.path().join("sweep-scan-failure-stale");
    fs::create_dir(&stale).unwrap();
    let marker = owner_marker_path(&stale);
    let owner = Command::new("true").spawn().unwrap();
    let owner_pid = owner.id();
    assert!(
        crate::wait_output(owner, "the stale directory owner")
            .status
            .success()
    );
    fs::write(&marker, owner_pid.to_string()).unwrap();

    let current_uid = rustix::process::geteuid().as_raw();
    let mut scanned = false;
    super::sweep_directory_with_uids_and_scan(
        &stale,
        &marker,
        current_uid,
        current_uid,
        current_uid,
        |path| {
            assert_eq!(path, stale);
            scanned = true;
            Err(std::io::ErrorKind::PermissionDenied.into())
        },
    );

    assert!(scanned, "the exited owner did not reach the process scan");
    assert!(stale.is_dir(), "a failed process scan swept the directory");
    assert!(marker.exists(), "a failed process scan removed the marker");
}

#[test]
fn owner_marker_pid_rejects_zero_and_one() {
    let parent = TempDir::new("owner-pid-lower-bound");
    let marker = parent.path().join("owned.fiber-owner-pid");
    let current = rustix::process::geteuid().as_raw();

    for pid in [0, 1] {
        fs::write(&marker, pid.to_string()).unwrap();
        assert_eq!(super::owner_pid(&marker, current), None, "pid {pid}");
    }
    fs::write(&marker, "2").unwrap();
    assert_eq!(super::owner_pid(&marker, current), Some(2));
}

#[test]
fn owner_marker_pid_rejects_values_above_the_process_id_range() {
    let parent = TempDir::new("owner-pid-upper-bound");
    let marker = parent.path().join("owned.fiber-owner-pid");
    let current = rustix::process::geteuid().as_raw();
    let max = u32::try_from(i32::MAX).unwrap();

    fs::write(&marker, max.to_string()).unwrap();
    assert_eq!(super::owner_pid(&marker, current), Some(max));
    fs::write(&marker, (max + 1).to_string()).unwrap();
    assert_eq!(super::owner_pid(&marker, current), None);
}

#[test]
fn owner_marker_pid_rejects_a_symlink_marker() {
    let parent = TempDir::new("owner-pid-symlink");
    let target = parent.path().join("target");
    let marker = parent.path().join("owned.fiber-owner-pid");
    fs::write(&target, "2").unwrap();
    std::os::unix::fs::symlink(&target, &marker).unwrap();

    let current = rustix::process::geteuid().as_raw();
    assert_eq!(super::owner_pid(&marker, current), None);
}

#[test]
fn remove_treats_a_missing_directory_as_removed_and_reports_other_errors() {
    let parent = TempDir::new("remove-results");
    let missing = parent.path().join("missing");
    assert!(super::remove(&missing));

    let file = parent.path().join("not-a-directory");
    fs::write(&file, "keep").unwrap();
    assert!(!super::remove(&file));
    assert_eq!(fs::read_to_string(file).unwrap(), "keep");
}

#[test]
fn remove_marker_treats_missing_as_success_and_reports_other_errors() {
    let parent = TempDir::new("remove-marker-results");
    let marker = parent.path().join("missing.marker");
    assert!(super::remove_marker(&marker).is_ok());

    fs::create_dir(&marker).unwrap();
    assert!(super::remove_marker(&marker).is_err());
    assert!(marker.is_dir());
}

#[test]
fn a_marker_survives_when_its_directory_cannot_be_removed() {
    let parent = TempDir::new("remove-owner-parent");
    let child = TempDir::under(parent.path(), "remove-owner");
    let path = child.path().to_path_buf();
    let marker = owner_marker_path(&path);
    let parent_mode = fs::metadata(parent.path()).unwrap().permissions().mode();

    crate::set_mode(parent.path(), parent_mode & !0o222);
    assert!(!super::remove_owned(&path));
    assert!(path.is_dir());
    assert!(marker.exists(), "the marker is kept with the directory");

    crate::set_mode(parent.path(), parent_mode);
    assert!(super::remove_owned(&path));
    assert!(!path.exists());
    assert!(!marker.exists());
}

#[test]
fn sweep_removes_an_orphan_marker_for_an_exited_owner() {
    let parent = TempDir::new("sweep-orphan-parent");
    let prefix = "sweep-orphan";
    let orphaned_dir = parent.path().join(format!("{prefix}-abandoned"));
    fs::create_dir(&orphaned_dir).unwrap();
    let marker = owner_marker_path(&orphaned_dir);
    let owner = Command::new("true").spawn().unwrap();
    let owner_pid = owner.id();
    assert!(
        crate::wait_output(owner, "the orphan marker owner")
            .status
            .success()
    );
    fs::write(&marker, owner_pid.to_string()).unwrap();
    fs::remove_dir(&orphaned_dir).unwrap();
    assert!(marker.exists());

    let _fresh = TempDir::under(parent.path(), prefix);
    assert!(
        !marker.exists(),
        "the exited owner's orphan marker is removed"
    );
}

#[test]
fn sweep_keeps_a_directory_held_by_another_process() {
    let parent = TempDir::new("sweep-holder-parent");
    let prefix = "sweep-held";
    let stale = TempDir::under(parent.path(), prefix);
    let stale_path = stale.path().to_path_buf();
    let marker = owner_marker_path(&stale_path);
    let owner = Command::new("true").spawn().unwrap();
    let owner_pid = owner.id();
    assert!(
        crate::wait_output(owner, "the stale directory owner")
            .status
            .success()
    );
    fs::write(&marker, owner_pid.to_string()).unwrap();

    let ready = Ready::new(parent.path());
    let holder = spawn_cwd_holder(&stale, &ready);
    assert_eq!(
        ready.wait(Deadline::after(MUST_SUCCEED_WITHIN)),
        [holder.pid()]
    );

    let next = TempDir::under(parent.path(), prefix);
    assert!(stale_path.is_dir(), "the live holder's directory is kept");
    assert!(
        marker.exists(),
        "the marker remains beside the held directory"
    );
    assert!(next.path().is_dir());

    reap_holder(holder);
    let _later = TempDir::under(parent.path(), prefix);
    assert!(
        !stale_path.exists(),
        "the unheld stale directory is removed"
    );
    assert!(
        !marker.exists(),
        "the removed directory's marker is removed"
    );
}

#[test]
fn under_removes_an_exited_owner_and_keeps_a_live_owner() {
    let parent = TempDir::new("sweep-parent");
    let prefix = "fiber-tools-shell-sandbox-protected";
    let mut child = Command::new("true").process_group(0).spawn().unwrap();
    let exited_pid = child.id();
    assert!(child.wait().unwrap().success());

    let stale = parent.path().join(format!("{prefix}-exited"));
    fs::create_dir(&stale).unwrap();
    let stale_marker = owner_marker_path(&stale);
    fs::write(&stale_marker, exited_pid.to_string()).unwrap();

    let live = parent.path().join(format!("{prefix}-live"));
    fs::create_dir(&live).unwrap();
    let live_marker = owner_marker_path(&live);
    fs::write(&live_marker, std::process::id().to_string()).unwrap();

    let next = TempDir::under(parent.path(), prefix);
    assert!(
        !stale.exists(),
        "the exited owner's directory was not swept"
    );
    assert!(
        !stale_marker.exists(),
        "the stale sibling marker was not swept"
    );
    assert!(live.is_dir(), "the live owner's directory was swept");
    assert_eq!(
        fs::read_to_string(live_marker).unwrap(),
        std::process::id().to_string()
    );
    assert_empty_dir_and_sibling_owner_marker(next.path());
}

#[test]
fn under_leaves_an_exited_owner_outside_its_prefix_alone() {
    let parent = TempDir::new("sweep-parent");
    let prefix = "fiber-tools-shell-sandbox-protected";
    let mut child = Command::new("true").process_group(0).spawn().unwrap();
    let exited_pid = child.id();
    assert!(child.wait().unwrap().success());

    let outside_prefix = parent.path().join("other-prefix-exited");
    fs::create_dir(&outside_prefix).unwrap();
    let outside_marker = owner_marker_path(&outside_prefix);
    fs::write(&outside_marker, exited_pid.to_string()).unwrap();

    let next = TempDir::under(parent.path(), prefix);
    assert!(
        outside_prefix.is_dir(),
        "the sweep reached a directory outside its own prefix"
    );
    assert!(
        outside_marker.exists(),
        "the sweep removed an outside marker"
    );
    assert_empty_dir_and_sibling_owner_marker(next.path());
}

#[test]
fn under_leaves_a_pid_one_marker_alone() {
    let parent = TempDir::new("sweep-parent");
    let prefix = "fiber-tools-shell-sandbox-protected";
    let pid_one = parent.path().join(format!("{prefix}-pid-one"));
    fs::create_dir(&pid_one).unwrap();
    let marker = owner_marker_path(&pid_one);
    fs::write(&marker, "1").unwrap();

    let next = TempDir::under(parent.path(), prefix);
    assert!(pid_one.is_dir(), "the PID 1 marker directory was removed");
    assert_eq!(fs::read_to_string(marker).unwrap(), "1");
    assert_empty_dir_and_sibling_owner_marker(next.path());
}

#[test]
fn a_closed_stdin_lets_the_child_exit_and_clean_up() {
    let prefix = unique_child_prefix();
    let mut child = spawn_child(&prefix);
    let leftover = printed_dir(&mut child);
    drop(child.0.as_mut().unwrap().stdin.take());
    let mut exited = child.0.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = exited.wait().and_then(|status| {
            let mut stderr = String::new();
            match exited.stderr.take() {
                Some(mut pipe) => {
                    use std::io::Read;
                    pipe.read_to_string(&mut stderr).map(|_| (status, stderr))
                }
                None => Ok((status, stderr)),
            }
        });
        match tx.send(result) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }
    });
    let (status, stderr) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| {
            panic!("waited {MUST_SUCCEED_WITHIN:?} for the child to exit after stdin closed")
        })
        .unwrap();
    assert!(
        status.code() == Some(0),
        "the child did not exit cleanly: {status}; its stderr: {stderr:?}"
    );
    assert!(
        stderr.contains("read_line: Ok(0)"),
        "the child's stderr did not report a clean stdin close: {stderr:?}"
    );
    assert!(
        !leftover.exists(),
        "closing stdin left {}; the child's stderr: {stderr:?}",
        leftover.display()
    );
}

/// Kills the child unless it was already reaped, so a failed wait does not
/// leave it running.
struct ChildGuard(Option<Child>);

fn unique_child_prefix() -> String {
    let unique = TempDir::new("fk-parent");
    format!(
        "fk-{}",
        unique.path().file_name().unwrap().to_string_lossy()
    )
}

fn spawn_child(prefix: &str) -> ChildGuard {
    ChildGuard(Some(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD, "--nocapture"])
            .env(CHILD_PREFIX, prefix)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ))
}

fn printed_dir(child: &mut ChildGuard) -> PathBuf {
    let stdout = child.0.as_mut().unwrap().stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut lines = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match lines.read_line(&mut line) {
                Ok(0) => {
                    send_line(&tx, None);
                    break;
                }
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.starts_with('/') {
                        send_line(&tx, Some(trimmed.to_owned()));
                        // Drain to EOF: the child's harness prints to stdout after
                        // the test body, and a closed pipe would make it panic.
                        loop {
                            line.clear();
                            match lines.read_line(&mut line) {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {}
                            }
                        }
                        break;
                    }
                }
                Err(_) => {
                    send_line(&tx, None);
                    break;
                }
            }
        }
    });
    let printed = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .unwrap_or_else(|_| {
            panic!("waited {MUST_SUCCEED_WITHIN:?} for the child to print its directory")
        });
    let Some(printed) = printed else {
        panic!("the child exited before printing its directory");
    };
    let leftover = PathBuf::from(printed);
    assert!(
        leftover.is_dir(),
        "the child printed {}",
        leftover.display()
    );
    leftover
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            match child.kill() {
                Ok(()) | Err(_) => {}
            }
            match child.wait() {
                Ok(_) | Err(_) => {}
            }
        }
    }
}

/// Spawns a shell that signals readiness on `ready`, then holds `dir` as
/// its working directory under `sleep`: the holder the drop must wait for.
/// The paths travel as arguments, never interpolated, so no quoting can
/// break them.
fn spawn_cwd_holder(dir: &TempDir, ready: &Ready) -> ChildGuard {
    ChildGuard(Some(
        Command::new("/bin/sh")
            .arg("-c")
            .arg("echo $$ > \"$2\"; exec sleep 300")
            .arg("sh")
            .arg(dir.path())
            .arg(ready.path())
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap(),
    ))
}

/// Spawns a shell with the same shape as [`spawn_cwd_holder`], except it
/// reads its standard input: the holder lives until the test closes it, then
/// exits on its own, so the drop removes the directory without any explicit
/// reap.
fn spawn_short_holder(dir: &TempDir, ready: &Ready) -> ChildGuard {
    ChildGuard(Some(
        Command::new("/bin/sh")
            .arg("-c")
            .arg("echo $$ > \"$2\"; read -r _")
            .arg("sh")
            .arg(dir.path())
            .arg(ready.path())
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap(),
    ))
}

/// Spawns a shell that holds `dir` through an open file after changing
/// directory away from it, then signals readiness and sleeps: the
/// file-descriptor holder the working-directory scan misses. Linux only:
/// macOS has no open-file scan.
#[cfg(target_os = "linux")]
fn spawn_fd_holder(dir: &TempDir, ready: &Ready) -> ChildGuard {
    ChildGuard(Some(
        Command::new("/bin/sh")
            .arg("-c")
            .arg("exec 3> \"$1/hold\"; cd /; echo $$ > \"$2\"; exec sleep 300")
            .arg("sh")
            .arg(dir.path())
            .arg(ready.path())
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap(),
    ))
}

/// Kills the holder and reaps it under the must-succeed bound, so the test
/// itself leaks nothing even when an assert below fails.
fn reap_holder(mut holder: ChildGuard) {
    let Some(mut child) = holder.0.take() else {
        return;
    };
    match child.kill() {
        Ok(()) | Err(_) => {}
    }
    let (done, finished) = mpsc::channel();
    thread::spawn(move || match done.send(child.wait()) {
        Ok(()) | Err(_) => {}
    });
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&finished, "the holder to exit after SIGKILL")
        .unwrap();
}

/// Removes the directory the failed drop left behind, so the test itself
/// leaks nothing even when an assert below fails.
fn remove_left(path: &Path) {
    if path.exists() {
        fs::remove_dir_all(path).unwrap();
    }
}

impl ChildGuard {
    fn pid(&self) -> u32 {
        self.0.as_ref().unwrap().id()
    }
}

#[test]
fn a_live_holder_fails_the_drop_naming_the_directory_and_the_holder() {
    let dir = TempDir::new("holder");
    let ready = Ready::new(dir.path());
    let holder = spawn_cwd_holder(&dir, &ready);
    let reported = ready.wait(Deadline::after(MUST_SUCCEED_WITHIN));
    let pid = holder.pid();
    assert_eq!(reported, [pid]);
    let path = dir.path().to_path_buf();
    let clock = FakeClock::new();
    let t0 = clock.now();
    // Past `t0` plus the bound, so the first probe is already expired and
    // the expiry returns at once with no wall wait (`docs/testing.md`,
    // "Values that change every run").
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(MUST_SUCCEED_WITHIN + Duration::from_secs(1));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::wait_for_holders(dir.path(), &*clock, t0, MUST_SUCCEED_WITHIN)
    }));
    reap_holder(holder);
    remove_left(&path);
    let holders = match caught {
        Ok(holders) => holders,
        Err(payload) => panic!("the holder wait panicked: {}", panic_message(payload)),
    };
    assert!(
        holders.contains(&pid),
        "the expired wait missed the live holder {pid}: {holders:?}"
    );
    let message = super::holders_message(&path, dir.owner.as_deref(), &holders);
    assert!(
        message.contains(&path.display().to_string()),
        "the failure names no directory: {message}"
    );
    assert!(
        message.contains(&format!("pid {pid}")),
        "the failure names no holder: {message}"
    );
    assert!(message.contains("for test "), "{message}");
}

#[cfg(target_os = "linux")]
#[test]
fn an_open_file_holder_fails_the_drop_naming_the_directory_and_the_holder() {
    let dir = TempDir::new("holder-fd");
    let ready = Ready::new(dir.path());
    let holder = spawn_fd_holder(&dir, &ready);
    let reported = ready.wait(Deadline::after(MUST_SUCCEED_WITHIN));
    let pid = holder.pid();
    assert_eq!(reported, [pid]);
    let path = dir.path().to_path_buf();
    let clock = FakeClock::new();
    let t0 = clock.now();
    // Past `t0` plus the bound, so the first probe is already expired and
    // the expiry returns at once with no wall wait (`docs/testing.md`,
    // "Values that change every run").
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(MUST_SUCCEED_WITHIN + Duration::from_secs(1));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::wait_for_holders(dir.path(), &*clock, t0, MUST_SUCCEED_WITHIN)
    }));
    reap_holder(holder);
    remove_left(&path);
    let holders = match caught {
        Ok(holders) => holders,
        Err(payload) => panic!("the holder wait panicked: {}", panic_message(payload)),
    };
    assert!(
        holders.contains(&pid),
        "the expired wait missed the live open-file holder {pid}: {holders:?}"
    );
    let message = super::holders_message(&path, dir.owner.as_deref(), &holders);
    assert!(
        message.contains(&path.display().to_string()),
        "the failure names no directory: {message}"
    );
    assert!(
        message.contains(&format!("pid {pid}")),
        "the failure names no holder: {message}"
    );
    assert!(message.contains("for test "), "{message}");
}

#[test]
fn an_exiting_holder_lets_the_drop_remove_the_directory() {
    let mut dir = TempDir::new("holder-gone");
    let (scanned, scans) = mpsc::channel();
    dir.scanned = Some(scanned);
    let ready = Ready::new(dir.path());
    let mut holder = spawn_short_holder(&dir, &ready);
    let reported = ready.wait(Deadline::after(MUST_SUCCEED_WITHIN));
    assert_eq!(reported, [holder.pid()]);
    let path = dir.path().to_path_buf();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        drop(dir);
        match done.send(()) {
            Ok(()) | Err(_) => {}
        }
    });
    let seen = Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&scans, "the drop's first scan");
    assert!(
        seen.contains(&holder.pid()),
        "the drop's first scan missed the live holder: {seen:?}"
    );
    drop(holder.0.as_mut().and_then(|child| child.stdin.take()));
    Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(
        &finished,
        "the drop to remove the directory after its holder exited",
    );
    assert!(!path.exists(), "the drop left {}", path.display());
}

#[test]
fn a_drop_while_unwinding_removes_without_panicking_again() {
    let dir = TempDir::new("holder-unwind");
    let ready = Ready::new(dir.path());
    let holder = spawn_cwd_holder(&dir, &ready);
    ready.wait(Deadline::after(MUST_SUCCEED_WITHIN));
    let path = dir.path().to_path_buf();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> () {
        let _live = dir;
        panic!("the test body failed first");
    }));
    reap_holder(holder);
    remove_left(&path);
    let Err(payload) = caught else {
        panic!("the body panic did not propagate");
    };
    let message = panic_message(payload);
    assert!(
        message.contains("the test body failed first"),
        "the drop replaced the body panic: {message}"
    );
}

#[test]
fn an_expired_bound_returns_the_live_holders_without_waiting() {
    let dir = TempDir::new("holder-expired");
    let ready = Ready::new(dir.path());
    let holder = spawn_cwd_holder(&dir, &ready);
    let reported = ready.wait(Deadline::after(MUST_SUCCEED_WITHIN));
    let pid = holder.pid();
    assert_eq!(reported, [pid]);
    let clock = FakeClock::new();
    let t0 = clock.now();
    // Past `t0` plus the bound, so the first probe is already expired and
    // the timeout branch fires at once with no wall wait (`docs/testing.md`,
    // "Values that change every run").
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(MUST_SUCCEED_WITHIN + Duration::from_secs(1));
    let holders = super::wait_for_holders(dir.path(), &*clock, t0, MUST_SUCCEED_WITHIN);
    reap_holder(holder);
    let path = dir.path().to_path_buf();
    remove_left(&path);
    assert!(
        holders.contains(&pid),
        "the expired wait missed the live holder {pid}: {holders:?}"
    );
    let message = super::holders_message(dir.path(), dir.owner.as_deref(), &holders);
    assert!(
        message.contains(&path.display().to_string()),
        "the expiry names no directory: {message}"
    );
    assert!(
        message.contains(&format!("pid {pid}")),
        "the expiry names no holder: {message}"
    );
    match dir.owner.as_deref() {
        Some(name) => assert!(
            message.contains(name),
            "the expiry names no creating test: {message}"
        ),
        None => assert!(message.contains("an unnamed test"), "{message}"),
    }
    assert!(!path.exists(), "the test left {}", path.display());
}

#[test]
fn a_failed_holder_scan_returns_no_holders_for_the_drop_wait() {
    let dir = TempDir::new("holder-scan-failure");
    let clock = FakeClock::new();
    let start = clock.now();
    let mut scanned = false;

    let holders =
        super::wait_for_holders_with_scan(dir.path(), &*clock, start, MUST_SUCCEED_WITHIN, |_| {
            scanned = true;
            Err(std::io::ErrorKind::PermissionDenied.into())
        });

    assert!(scanned, "the drop wait did not attempt a process scan");
    assert!(holders.is_empty(), "a failed scan was treated as a holder");
}

#[test]
fn the_test_process_itself_is_never_a_holder() {
    let dir = TempDir::new("self-hold");
    let _held = fs::File::create(dir.path().join("held")).unwrap();
    let holders = super::holder_pids(dir.path()).unwrap();
    assert!(
        !holders.contains(&std::process::id()),
        "the scan listed the test process itself: {holders:?}"
    );
    let path = dir.path().to_path_buf();
    drop(dir);
    assert!(!path.exists(), "the drop left {}", path.display());
}

#[test]
fn scanned_pid_refuses_small_ids_and_the_test_itself() {
    assert!(super::scanned_pid(2, 99));
    assert!(super::scanned_pid(3, 99));
    assert!(!super::scanned_pid(1, 99));
    assert!(!super::scanned_pid(0, 99));
    assert!(!super::scanned_pid(99, 99));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_candidate_scan_includes_the_test_process_id() {
    let own = std::process::id();
    let candidates = super::candidate_pids().unwrap();
    assert!(
        candidates.contains(&own),
        "the /proc scan omitted its actual process id {own}: {candidates:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn parse_pid_reads_only_all_digit_names() {
    use std::ffi::OsStr;
    assert_eq!(super::parse_pid(OsStr::new("1234")), Some(1234));
    assert_eq!(super::parse_pid(OsStr::new("1")), Some(1));
    assert_eq!(super::parse_pid(OsStr::new("4294967295")), Some(u32::MAX));
    assert_eq!(super::parse_pid(OsStr::new("4294967296")), None);
    assert_eq!(super::parse_pid(OsStr::new("self")), None);
    assert_eq!(super::parse_pid(OsStr::new("")), None);
    assert_eq!(super::parse_pid(OsStr::new("12x")), None);
    assert_eq!(super::parse_pid(OsStr::new(" 12")), None);
}

fn send_line(tx: &mpsc::Sender<Option<String>>, line: Option<String>) {
    match tx.send(line) {
        Ok(()) | Err(mpsc::SendError(_)) => {}
    }
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "panic".to_owned())
}

#[test]
fn set_holders_within_replaces_the_drop_bound() {
    let mut directory = TempDir::new("fakes-holders-bound");
    assert_eq!(directory.holders_within, MUST_SUCCEED_WITHIN);
    directory.set_holders_within(Duration::from_secs(2));
    assert_eq!(directory.holders_within, Duration::from_secs(2));
}
