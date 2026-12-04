//! The scrubbed `git` command builder carries its `-c` pairs, its pinned
//! variables and its removed variables, passes another program through,
//! starts with null stdin, and is not redirected by a `GIT_DIR` the caller
//! exported.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code; a failure is the test's"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use super::{
    OutputFiles, command, common_dir_above, create_output_file_at, hooked_command, is_bare, output,
    output_bounded, read_bounded, read_gitdir_pointer, read_limited,
};
use crate::clock::{Clock, Manual, Miss, Sleep};

/// A normal repository resolves directly to its shared `.git` directory.
#[test]
fn git_reader_finds_plain_repository() {
    let temp = fakes::TempDir::new("support-git-reader");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    fakes::git::git(&repo, &["init", "--quiet"]);
    let expected = std::fs::canonicalize(repo.join(".git")).unwrap();
    assert_eq!(read_gitdir_pointer(&repo), Some(expected.clone()));
    std::fs::create_dir_all(repo.join("nested")).unwrap();
    assert_eq!(common_dir_above(&repo.join("nested")), Some(expected));
}

/// The bounded pointer accepts 511 and 512 bytes, and declines at 513.
#[test]
fn git_pointer_bound_includes_exactly_512_bytes() {
    use std::os::unix::fs::symlink;

    let source = fakes::git::repo("support-git-pointer-bound");
    let real_git = source.path().join(".git");
    let storage = source.path().join("storage/.git/real");
    std::fs::create_dir_all(storage.parent().unwrap()).unwrap();
    std::fs::rename(&real_git, &storage).unwrap();
    let expected = std::fs::canonicalize(storage).unwrap();
    for (pointer_len, should_read) in [(511, true), (512, true), (513, false)] {
        let fixture = source.path().join(format!("fixture-{pointer_len}"));
        let target_len = pointer_len - "gitdir: ".len();
        let first = "a".repeat(200);
        let second = "b".repeat(200);
        let third = "c".repeat(target_len - first.len() - second.len() - 2);
        let target = format!("{first}/{second}/{third}");
        assert_eq!(target.len(), target_len);
        let target_path = fixture.join(&target);
        std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();
        symlink(&expected, &target_path).unwrap();
        std::fs::write(fixture.join(".git"), format!("gitdir: {target}")).unwrap();
        assert_eq!(
            read_gitdir_pointer(&fixture),
            should_read.then(|| expected.clone())
        );
    }
}

/// A gitdir without `commondir` is its own common directory.
#[test]
fn git_reader_uses_gitdir_when_commondir_is_missing() {
    let source = fakes::git::repo("support-git-reader-no-commondir");
    let fixture = source.path().join("worktree");
    let gitdir = source.path().join("registry/.git/actual");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::create_dir_all(gitdir.parent().unwrap()).unwrap();
    std::fs::rename(source.path().join(".git"), &gitdir).unwrap();
    std::fs::write(fixture.join(".git"), "gitdir: ../registry/.git/actual").unwrap();
    assert_eq!(
        read_gitdir_pointer(&fixture),
        Some(std::fs::canonicalize(gitdir).unwrap())
    );
}

/// A worktree pointer resolves through `commondir` to the main repository.
#[test]
fn git_reader_resolves_a_worktrees_commondir() {
    let repo = fakes::git::repo("support-git-reader-worktree");
    let linked = repo.path().join("linked");
    fakes::git::git(
        repo.path(),
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "linked",
            linked.to_str().unwrap(),
        ],
    );
    assert_eq!(
        read_gitdir_pointer(&linked),
        Some(std::fs::canonicalize(repo.path().join(".git")).unwrap())
    );
}

/// A symlinked `.git` pointer and a pointer whose target escapes `.git` decline.
#[test]
fn git_reader_declines_symlinks_and_pointer_escapes() {
    use std::os::unix::fs::symlink;

    let repo = fakes::git::repo("support-git-reader-unsafe");
    let escaped = repo.path().join("not-dot-git");
    std::fs::create_dir_all(&escaped).unwrap();
    let fixture = repo.path().join("fixture");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::write(
        fixture.join(".git"),
        format!("gitdir: {}", escaped.display()),
    )
    .unwrap();
    assert_eq!(read_gitdir_pointer(&fixture), None);

    let symlinked = repo.path().join("symlinked");
    std::fs::create_dir_all(&symlinked).unwrap();
    symlink(repo.path().join(".git"), symlinked.join(".git")).unwrap();
    assert_eq!(read_gitdir_pointer(&symlinked), None);
}

/// A `commondir` pointer escaping `.git` declines, so a crafted worktree
/// gitdir outside version control has no common directory.
#[test]
fn git_reader_declines_a_commondir_escape() {
    let source = fakes::git::repo("support-git-reader-commondir-escape");
    let fixture = source.path().join("worktree");
    let gitdir = source.path().join("registry/.git/actual");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::create_dir_all(&gitdir).unwrap();
    let outside = source.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(fixture.join(".git"), "gitdir: ../registry/.git/actual").unwrap();
    std::fs::write(gitdir.join("commondir"), format!("{}\n", outside.display())).unwrap();
    assert_eq!(read_gitdir_pointer(&fixture), None);
}

/// A `commondir` stat error other than not-found declines, so an
/// unreadable worktree gitdir falls back instead of reading as its own
/// common directory (plan Interfaces). A missing `commondir` still falls
/// back to the gitdir itself; only the error kind decides.
#[test]
fn git_reader_declines_a_commondir_stat_error() {
    use std::os::unix::fs::PermissionsExt;

    let source = fakes::git::repo("support-git-reader-commondir-error");
    let fixture = source.path().join("worktree");
    let gitdir = source.path().join("registry/.git/actual");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::create_dir_all(&gitdir).unwrap();
    std::fs::write(fixture.join(".git"), "gitdir: ../registry/.git/actual").unwrap();
    // No `commondir` file: the gitdir itself is the common directory.
    assert_eq!(
        read_gitdir_pointer(&fixture),
        Some(std::fs::canonicalize(&gitdir).unwrap())
    );
    // Removing every permission makes stating the `commondir` child fail
    // with `PermissionDenied`, not `NotFound`, so the reader declines.
    std::fs::set_permissions(&gitdir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let stat = std::fs::symlink_metadata(gitdir.join("commondir"));
    match stat {
        // Running as root (or a platform that ignores mode bits) still
        // stats the child: there is no error to pin, so skip the decline
        // assertion rather than asserting on an error that never fired.
        Ok(_) => {}
        Err(error) => {
            assert_ne!(error.kind(), std::io::ErrorKind::NotFound);
            assert_eq!(read_gitdir_pointer(&fixture), None);
        }
    }
    std::fs::set_permissions(&gitdir, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The scrubbed pairs, pins and removals each builder carries.
#[test]
fn builders_carry_the_scrubbed_environment() {
    check(
        command,
        &[
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ],
    );
    check(hooked_command, &["-c", "core.fsmonitor=false"]);
}

/// One builder's program, args, pinned variables and removed variables.
fn check(build: fn(&str) -> Command, args: &[&str]) {
    let built = build("git");
    assert_eq!(built.get_program(), OsStr::new("git"));
    // The `-c` pairs are a set: the builder promises each pair, not their order.
    let got: BTreeSet<Vec<OsString>> = built
        .get_args()
        .collect::<Vec<_>>()
        .chunks(2)
        .map(|pair| pair.iter().map(|arg| arg.to_os_string()).collect())
        .collect();
    let wanted: BTreeSet<Vec<OsString>> = args
        .chunks(2)
        .map(|pair| pair.iter().map(OsString::from).collect())
        .collect();
    assert_eq!(got, wanted);
    let envs: BTreeMap<&OsStr, Option<&OsStr>> = built.get_envs().collect();
    assert_eq!(
        envs.get(OsStr::new("GIT_OPTIONAL_LOCKS")),
        Some(&Some(OsStr::new("0")))
    );
    assert_eq!(
        envs.get(OsStr::new("GIT_TERMINAL_PROMPT")),
        Some(&Some(OsStr::new("0")))
    );
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
    ] {
        assert_eq!(envs.get(OsStr::new(name)), Some(&None), "{name} is removed");
    }
    // A program other than `git` is passed through: the builder scrubs
    // the environment, not the program.
    assert_eq!(build("other-git").get_program(), OsStr::new("other-git"));
}

/// The child re-run marker: set, the test hashes stdin through the
/// builder; unset, the test re-runs itself with a byte on stdin.
const STDIN_CHILD: &str = "FIBER_SUPPORT_GIT_STDIN_CHILD";

/// This test binary's path of `test`: `module_path!` carries the crate
/// name, which is not part of a test's path.
fn this(test: &str) -> String {
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    format!("{module}::{test}")
}

/// The builder starts with null stdin: the child hashes its stdin and
/// must read the empty blob, not the byte the re-run gave it.
#[test]
fn stdin_is_null() {
    if std::env::var(STDIN_CHILD).is_ok() {
        let child = command("git")
            .args(["hash-object", "--stdin"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
        return;
    }
    let temp = fakes::TempDir::new("support-git-stdin");
    let byte = temp.path().join("byte");
    fs::write(&byte, b"x").unwrap();
    let out = fakes::rerun_prepared(
        &this("stdin_is_null"),
        &[(STDIN_CHILD, "1")],
        fakes::Deadline::after(Duration::from_secs(60)),
        |child| {
            let input = fs::File::open(&byte).unwrap();
            child.stdin(Stdio::from(input));
        },
    );
    assert!(
        out.status.success(),
        "stdin must hash as empty:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Drives bounded output by advancing only after its poll clock parks.
fn bounded_output_result(
    clock: &Manual,
    result: &mpsc::Receiver<std::io::Result<std::process::Output>>,
) -> std::io::Result<std::process::Output> {
    let deadline = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    loop {
        match result.try_recv() {
            Ok(output) => return output,
            Err(mpsc::TryRecvError::Disconnected) => panic!("bounded-output worker disconnected"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let now = clock.now();
        if let Some(until) = clock.parked().into_iter().flatten().next() {
            let advance = until.saturating_duration_since(now);
            if advance.is_zero() {
                std::thread::yield_now();
                continue;
            }
            let pause = Duration::from_millis(10).min(deadline.left());
            assert!(!pause.is_zero(), "bounded-output worker did not finish");
            match clock.try_advance_when_parked(Some(until), None, advance, pause) {
                Ok(_) | Err(Miss::NoPark) => {}
                Err(miss) => panic!("bounded-output worker parked unexpectedly: {miss}"),
            }
        } else {
            assert!(
                !deadline.left().is_zero(),
                "bounded-output worker did not finish"
            );
            std::thread::yield_now();
        }
    }
}

/// The unbounded helper returns while an escaping process holds stdout.
#[test]
fn output_returns_while_an_escaping_child_holds_stdout() {
    use std::io::Write;

    let temp = fakes::TempDir::new("support-git-unbounded-output-holder");
    let ready = fakes::children::Ready::new(temp.path());
    let ready_path = fakes::shell_quote(ready.path());
    let script = format!(
        "echo $$ > {ready_path}\nperl -e 'setpgrp(0,0); open my $f, \">>\", $ARGV[0] or die $!; print {{$f}} \"$$\\n\"; close $f; sleep 600' {ready_path} &\nread -r _\nprintf 'git stdout\\n'\nprintf 'git stderr\\n' >&2\n"
    );
    let (release, child_input) = UnixStream::pair().unwrap();
    let mut child = Command::new("sh");
    child
        .process_group(0)
        .args(["-c", script.as_str()])
        .stdin(Stdio::from(OwnedFd::from(child_input)));
    let (finished, result) = mpsc::channel();
    let worker = thread::spawn(move || drop(finished.send(output(&mut child))));
    let leader = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let leader_watchdog = fakes::Watchdog::group(leader);
    let outside = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let outside_watchdog = fakes::Watchdog::group(outside);

    let mut release = release;
    release.write_all(b"\n").unwrap();
    let output = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&result, "git output while an outside process holds stdout")
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"git stdout\n");
    assert_eq!(output.stderr, b"git stderr\n");
    assert!(fakes::kill_group(outside, "KILL").unwrap());
    assert!(fakes::group_empties(
        outside,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    assert!(fakes::group_empties(
        leader,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    fakes::within(
        "the git output worker",
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || worker.join().unwrap(),
    );
    outside_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    leader_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// A child whose stdout is held by an escaping process must not hold the git output call.
#[test]
fn bounded_output_returns_while_an_escaping_child_holds_stdout() {
    use std::io::Write;

    let temp = fakes::TempDir::new("support-git-output-holder");
    let ready = fakes::children::Ready::new(temp.path());
    let ready_path = fakes::shell_quote(ready.path());
    let script = format!(
        "echo $$ > {ready_path}\nperl -e 'setpgrp(0,0); open my $f, \">>\", $ARGV[0] or die $!; print {{$f}} \"$$\\n\"; close $f; sleep 600' {ready_path} &\nread -r _\nprintf 'git stdout\\n'\nprintf 'git stderr\\n' >&2\n"
    );
    let (release, child_input) = UnixStream::pair().unwrap();
    let mut child = Command::new("sh");
    child
        .process_group(0)
        .args(["-c", script.as_str()])
        .stdin(Stdio::from(OwnedFd::from(child_input)));
    let clock = Manual::with_sleep(Sleep::Waits);
    let worker_clock = Arc::clone(&clock);
    let (finished, result) = mpsc::channel();
    let worker = thread::spawn(move || {
        drop(finished.send(output_bounded(
            &mut child,
            fakes::MUST_SUCCEED_WITHIN,
            worker_clock.as_ref(),
        )));
    });
    let leader = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let leader_watchdog = fakes::Watchdog::group(leader);
    let outside = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    let outside_watchdog = fakes::Watchdog::group(outside);

    let mut release = release;
    release.write_all(b"\n").unwrap();
    let output = bounded_output_result(&clock, &result).unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"git stdout\n");
    assert_eq!(output.stderr, b"git stderr\n");
    assert!(fakes::kill_group(outside, "KILL").unwrap());
    assert!(fakes::group_empties(
        outside,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    assert!(fakes::group_empties(
        leader,
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
    ));
    fakes::within(
        "the git output worker",
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            worker.join().unwrap();
        },
    );
    outside_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    leader_watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// After finding the leader still running, a bounded command waits one millisecond
/// before checking again.
#[test]
fn bounded_output_uses_a_short_first_poll() {
    use std::io::Write;

    const EXPECTED_FIRST_POLL: Duration = Duration::from_millis(1);
    const PARK_ARRIVAL_BOUND: Duration = Duration::from_secs(1);

    let clock = Manual::with_sleep(Sleep::Waits);
    let expected = clock.now() + EXPECTED_FIRST_POLL;
    let (release, child_input) = UnixStream::pair().unwrap();
    let mut command = Command::new("sh");
    command
        .args([
            "-c",
            "read -r _; printf 'git stdout\\n'; printf 'git stderr\\n' >&2",
        ])
        .stdin(Stdio::from(OwnedFd::from(child_input)));
    let worker_clock = Arc::clone(&clock);
    let (finished, result) = mpsc::channel();
    let worker = thread::spawn(move || {
        drop(finished.send(output_bounded(
            &mut command,
            fakes::MUST_SUCCEED_WITHIN,
            worker_clock.as_ref(),
        )));
    });

    // Wait margin (bound - event time, ms):
    // | Park arrival | First poll | Margin |
    // | ---: | ---: | ---: |
    // | 1,000 | 1 | 999 |
    let first_poll = clock.await_parked(
        expected,
        crate::deadline::Deadline::after(PARK_ARRIVAL_BOUND),
    );
    let parked = clock.parked().into_iter().flatten().next();
    let mut release = release;
    release.write_all(b"\n").unwrap();
    if let Some(until) = parked {
        let advance = until.saturating_duration_since(clock.now());
        clock.advance_when_parked(
            Some(until),
            None,
            advance,
            &crate::deadline::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        );
    }
    let output = bounded_output_result(&clock, &result).unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"git stdout\n");
    assert_eq!(output.stderr, b"git stderr\n");
    fakes::within(
        "the bounded-output worker",
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || worker.join().unwrap(),
    );
    assert!(
        first_poll,
        "the bounded command slept for a full 10 ms quantum"
    );
}

/// A bounded command timeout kills descendants as well as its leader.
#[test]
fn bounded_output_kills_the_child_group_when_the_bound_expires() {
    let temp = fakes::TempDir::new("support-git-output-group-cleanup");
    let ready = fakes::children::Ready::new(temp.path());
    let ready_path = fakes::shell_quote(ready.path());
    let script = format!(
        r#"sleep 600 >/dev/null 2>&1 &
printf '%s %s\n' $$ $! > {ready_path}
wait
"#
    );
    let pre = fakes::Watchdog::matching(&ready.path().display().to_string());
    let mut command = Command::new("sh");
    command.process_group(0).args(["-c", script.as_str()]);
    let clock = Manual::with_sleep(Sleep::Waits);
    let worker_clock = Arc::clone(&clock);
    let (finished, result) = mpsc::channel();
    let worker = thread::spawn(move || {
        drop(finished.send(output_bounded(
            &mut command,
            Duration::from_secs(2),
            worker_clock.as_ref(),
        )));
    });
    let pids = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    assert_eq!(pids.len(), 2, "the leader and descendant report readiness");
    let leader = pids[0];
    let descendant = pids[1];
    let watchdog = fakes::Watchdog::group(leader);
    assert!(
        fakes::pid_alive(descendant),
        "the descendant is running before timeout"
    );

    let error = bounded_output_result(&clock, &result).expect_err("the command outlives its bound");
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    fakes::within(
        "the bounded-output worker",
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || worker.join().unwrap(),
    );
    assert!(
        fakes::group_empties(leader, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the bounded timeout killed the descendant process group"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    pre.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// The child re-run markers for the redirect test.
const REDIRECT_CHILD: &str = "FIBER_SUPPORT_GIT_REDIRECT_CHILD";
const REDIRECT_REPO: &str = "FIBER_SUPPORT_GIT_REDIRECT_REPO";

/// A `GIT_DIR` pointing at a decoy repository does not redirect the
/// builder: `-C <repo> rev-parse --absolute-git-dir` still prints the
/// repository's own directory, resolved as git prints it.
#[test]
fn a_redirected_git_dir_does_not_reach_the_command() {
    if std::env::var(REDIRECT_CHILD).is_ok() {
        let repo = PathBuf::from(std::env::var(REDIRECT_REPO).unwrap());
        let out = command("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--absolute-git-dir"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            PathBuf::from(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
            fs::canonicalize(repo.join(".git")).unwrap()
        );
        return;
    }
    let temp = fakes::TempDir::new("support-git-redirect");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    fakes::git::git(&repo, &["init", "--quiet"]);
    let decoy = temp.path().join("decoy");
    fs::create_dir_all(&decoy).unwrap();
    fakes::git::git(&decoy, &["init", "--quiet"]);
    let out = fakes::rerun_prepared(
        &this("a_redirected_git_dir_does_not_reach_the_command"),
        &[
            (REDIRECT_CHILD, "1"),
            (REDIRECT_REPO, repo.to_str().unwrap()),
            ("GIT_DIR", decoy.join(".git").to_str().unwrap()),
        ],
        fakes::Deadline::after(Duration::from_secs(60)),
        |_| {},
    );
    assert!(
        out.status.success(),
        "the builder must see past GIT_DIR:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The bounded reader returns one byte beyond the requested bound.
#[test]
fn bounded_reader_returns_bound_plus_one_bytes() {
    let temp = fakes::TempDir::new("support-bounded-reader");
    let file = temp.path().join("bytes");
    fs::write(&file, b"abcde").unwrap();

    let bytes = read_bounded(&file, 3).unwrap();
    // Kills the `+`-to-`*` mutant: the reader must take four, not three, bytes.
    assert_eq!(bytes.len(), 4);
    // Kills the `+`-to-`*` mutant: the extra byte must be the file's fourth byte.
    assert_eq!(bytes, b"abcd");
}

/// Output capture reads no more than the file size recorded at collection.
#[test]
fn output_reader_stops_at_its_byte_limit() {
    let temp = fakes::TempDir::new("support-git-output-limit");
    let file = temp.path().join("bytes");
    fs::write(&file, b"abcde").unwrap();

    assert_eq!(read_limited(&file, 3).unwrap(), b"abc");
    assert_eq!(read_limited(&file, 0).unwrap(), b"");
}

/// A collision retries, while other create errors return without another candidate.
#[test]
fn output_file_retries_only_name_collisions() {
    let temp = fakes::TempDir::new("support-git-output-file");
    let collision = temp.path().join("collision");
    let available = temp.path().join("available");
    fs::write(&collision, b"collision").unwrap();

    let mut candidates = [collision.clone(), available.clone()].into_iter();
    let mut attempts = 0;
    let (created, file) = create_output_file_at(|| {
        attempts += 1;
        candidates.next().unwrap_or_else(|| available.clone())
    })
    .unwrap();
    assert_eq!(created, available);
    assert_eq!(attempts, 2);
    drop(file);
    fs::remove_file(created).unwrap();

    let blocker = temp.path().join("not-a-directory");
    fs::write(&blocker, b"file").unwrap();
    let mut attempts = 0;
    let error = create_output_file_at(|| {
        attempts += 1;
        blocker.join("child")
    })
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);
    assert_eq!(attempts, 1);
}

/// A run of colliding output-file names stops at the fixed attempt limit.
#[test]
fn output_file_stops_after_32_collisions() {
    let temp = fakes::TempDir::new("support-git-output-file-collisions");
    let collision = temp.path().join("collision");
    fs::write(&collision, b"collision").unwrap();
    let mut attempts = 0;

    let error = create_output_file_at(|| {
        attempts += 1;
        collision.clone()
    })
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(attempts, 32);
}

/// Output files use the temp directory directly and are removed on drop.
#[test]
fn output_files_do_not_create_a_private_directory() {
    let (files, stdout, stderr) = OutputFiles::create().unwrap();
    let temp_dir = std::env::temp_dir();
    let stdout_path = files.stdout.clone();
    let stderr_path = files.stderr.clone();
    assert_eq!(stdout_path.parent(), Some(temp_dir.as_path()));
    assert_eq!(stderr_path.parent(), Some(temp_dir.as_path()));
    assert!(stdout_path.is_file());
    assert!(stderr_path.is_file());

    drop(stdout);
    drop(stderr);
    drop(files);
    assert!(!stdout_path.exists());
    assert!(!stderr_path.exists());
}

/// Bare-repository detection requires every marker and accepts dangling symlinks.
#[test]
fn bare_repository_marker_matrix() {
    use std::os::unix::fs::symlink;

    let temp = fakes::TempDir::new("support-bare-marker-matrix");
    let bare = temp.path().join("bare");
    fs::create_dir_all(bare.join("objects")).unwrap();
    fs::create_dir_all(bare.join("refs")).unwrap();
    fs::write(bare.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    // Kills the whole-function-to-false mutant: a complete marker set is bare.
    assert!(is_bare(&bare));

    let without_objects = temp.path().join("without-objects");
    fs::create_dir_all(without_objects.join("refs")).unwrap();
    fs::write(without_objects.join("HEAD"), b"head").unwrap();
    // Kills the objects-check `&&`-to-`||` mutant: HEAD and refs cannot substitute for objects.
    assert!(!is_bare(&without_objects));

    let without_refs = temp.path().join("without-refs");
    fs::create_dir_all(without_refs.join("objects")).unwrap();
    fs::write(without_refs.join("HEAD"), b"head").unwrap();
    // Kills the refs-check `&&`-to-`||` mutant: HEAD and objects cannot substitute for refs.
    assert!(!is_bare(&without_refs));

    let without_head = temp.path().join("without-head");
    fs::create_dir_all(without_head.join("objects")).unwrap();
    fs::create_dir_all(without_head.join("refs")).unwrap();
    // Kills the HEAD-check `&&`-to-`||` mutant: both directories without HEAD are insufficient.
    assert!(!is_bare(&without_head));

    for marker in ["HEAD", "objects", "refs"] {
        let fixture = temp.path().join(format!("dangling-{marker}"));
        fs::create_dir_all(&fixture).unwrap();
        for other in ["HEAD", "objects", "refs"] {
            if other == marker {
                symlink(fixture.join("missing-target"), fixture.join(marker)).unwrap();
            } else if other == "HEAD" {
                fs::write(fixture.join(other), b"head").unwrap();
            } else {
                fs::create_dir(fixture.join(other)).unwrap();
            }
        }
        // Kills the corresponding marker `||`-to-`&&` mutant: dangling symlinks count as present.
        assert!(is_bare(&fixture), "marker {marker}");
    }

    let empty = temp.path().join("markerless");
    fs::create_dir_all(&empty).unwrap();
    // Kills a false-positive in bare marker detection: a markerless directory is not bare.
    assert!(!is_bare(&empty));
    let head_directory = temp.path().join("head-directory");
    fs::create_dir_all(head_directory.join("HEAD")).unwrap();
    fs::create_dir(head_directory.join("objects")).unwrap();
    fs::create_dir(head_directory.join("refs")).unwrap();
    // Kills the HEAD marker `||`-to-`&&` mutant: a directory named HEAD is not a file marker.
    assert!(!is_bare(&head_directory));
}

/// A worktree pointer cannot target a directory outside any `.git` path.
#[test]
fn git_reader_rejects_gitdir_outside_dot_git() {
    let temp = fakes::TempDir::new("support-gitdir-outside-dot-git");
    let worktree = temp.path().join("wt");
    let store = temp.path().join("store");
    fs::create_dir_all(&worktree).unwrap();
    fs::create_dir_all(&store).unwrap();
    fs::write(worktree.join(".git"), "gitdir: ../store").unwrap();
    // Kills the `||`-to-`&&` mutant: a valid directory still must be under a `.git` component.
    assert_eq!(read_gitdir_pointer(&worktree), None);
}

/// A non-NotFound walk error declines, and a bad loop condition cannot spin forever.
#[test]
fn common_dir_walk_declines_stat_error_without_looping() {
    use std::os::unix::fs::PermissionsExt;

    let repo = fakes::git::repo("support-common-dir-walk-error");
    let start = repo.path().join("a").join("b");
    fs::create_dir_all(&start).unwrap();
    fs::write(start.join("sentinel"), "").unwrap();
    fs::set_permissions(&start, fs::Permissions::from_mode(0o000)).unwrap();
    let probe = fs::symlink_metadata(start.join("sentinel"));
    if probe.is_ok() {
        // Root (or a platform ignoring mode bits) can stat through 000; no decline assertion applies.
        return;
    }

    let (sender, receiver) = mpsc::channel();
    let start_for_thread = start.clone();
    thread::spawn(move || {
        sender
            .send(common_dir_above(&start_for_thread))
            .expect("receiver remains alive until the walk finishes or times out");
    });
    let result = fakes::Deadline::after(Duration::from_secs(10)).recv(&receiver);
    fs::set_permissions(&start, fs::Permissions::from_mode(0o755)).unwrap();

    // The spawned walk must finish at the non-NotFound guard before the timeout.
    let result = result.unwrap();
    // Kills the NotFound-guard-to-true mutant: a permission error must not yield a common directory.
    assert_eq!(result, None);
}

/// Both public builders isolate the Git process and its descendants from the caller's group.
#[test]
fn git_builders_isolate_their_process_groups() {
    use std::os::unix::fs::PermissionsExt;

    let temp = fakes::TempDir::new("support-git-process-group");
    let script = temp.path().join("report-groups");
    fs::write(
        &script,
        "#!/bin/sh\npgid=$(ps -o pgid= -p $$ | tr -d '[:space:]')\nchild_pgid=$(sh -c 'ps -o pgid= -p $$' | tr -d '[:space:]')\nprintf '%s %s\\n' \"$pgid\" \"$child_pgid\"\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let caller = Command::new("ps")
        .args(["-o", "pgid=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    assert!(caller.status.success());
    let caller_pgid = String::from_utf8_lossy(&caller.stdout).trim().to_owned();

    for build in [command, hooked_command] {
        let output = build(script.to_str().unwrap()).output().unwrap();
        assert!(output.status.success());
        let groups: Vec<_> = String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        assert_eq!(groups.len(), 2, "script reports its and its child's PGID");
        assert_ne!(groups[0], caller_pgid, "builder child used caller's group");
        assert_eq!(
            groups[1], groups[0],
            "grandchild did not inherit builder's group"
        );
    }
}

/// A nested bare repository stops the upward walk instead of spinning.
#[test]
fn common_dir_walk_declines_nested_bare_repository() {
    let temp = fakes::TempDir::new("support-common-dir-nested-bare");
    let outer = temp.path().join("outer");
    let bare = outer.join("bare.git");
    fs::create_dir_all(bare.join("objects")).unwrap();
    fs::create_dir_all(bare.join("refs")).unwrap();
    fs::write(bare.join("HEAD"), b"ref: refs/heads/main\n").unwrap();

    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        sender
            .send(common_dir_above(&bare))
            .expect("receiver remains alive until the walk finishes or times out");
    });
    // Kills the `||`-to-`&&` loop mutant: a nested bare repository must terminate with None.
    let result = fakes::Deadline::after(Duration::from_secs(10)).recv(&receiver);
    assert_eq!(result.unwrap(), None);
}
