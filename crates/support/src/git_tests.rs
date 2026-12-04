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
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::{
    command, common_dir_above, hooked_command, is_bare, read_bounded, read_gitdir_pointer,
};
use crate::deadline::Deadline;
use crate::deadline::test_support::{MUST_SUCCEED_WITHIN, TempDir, Watchdog};

/// Creates the markers Git needs for a repository-path test.
fn initialize_repo(path: &Path) {
    let git = path.join(".git");
    fs::create_dir_all(git.join("objects")).unwrap();
    fs::create_dir_all(git.join("refs")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        git.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
    )
    .unwrap();
}

/// A temporary directory with a minimal `.git` directory.
fn repo(prefix: &str) -> TempDir {
    let home = TempDir::new(prefix);
    initialize_repo(home.path());
    home
}

/// Starts a command in its own process group, collects its output and kills
/// any process left in the group. Both the command and cleanup are bounded.
fn run_output(command: &mut Command, what: &str, deadline: Deadline) -> Output {
    command.process_group(0);
    let child = command
        .spawn()
        .unwrap_or_else(|error| panic!("starting {what}: {error}"));
    let group = child.id();
    let watchdog = Watchdog::group(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let _sent = done.send(child.wait_with_output());
    });

    let within = deadline.left();
    let output = match deadline.recv(&finished) {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => panic!("collecting {what}: {error}"),
        Err(_) => {
            let _killed = crate::group::signal(group, rustix::process::Signal::KILL);
            let reaped = Deadline::after(MUST_SUCCEED_WITHIN).recv(&finished).is_ok();
            let empty = group_empties(group, Deadline::after(MUST_SUCCEED_WITHIN));
            drop(watchdog);
            panic!("waited {within:?} for {what} (reaped: {reaped}, group empty: {empty})");
        }
    };

    if !group_empties(group, Deadline::after(MUST_SUCCEED_WITHIN / 2)) {
        let _killed = crate::group::signal(group, rustix::process::Signal::KILL);
        let empty = group_empties(group, Deadline::after(MUST_SUCCEED_WITHIN));
        drop(watchdog);
        panic!("{what} left processes in its group (killed; group empty: {empty})");
    }
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
    output
}

fn group_empties(group: u32, deadline: Deadline) -> bool {
    while crate::group::alive(group) {
        if deadline.left().is_zero() {
            return false;
        }
        thread::yield_now();
    }
    true
}

/// Re-runs one test with a scrubbed proxy environment and prepared stdio.
fn rerun_prepared(
    test: &str,
    env: &[(&str, &str)],
    deadline: Deadline,
    prepare: impl FnOnce(&mut Command),
) -> Output {
    let exe = std::env::current_exe().expect("the test binary path is available");
    let mut command = Command::new(exe);
    command.args(["--exact", test, "--nocapture", "--test-threads=1"]);
    for name in [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        command.env_remove(name);
    }
    command
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    prepare(&mut command);
    run_output(&mut command, test, deadline)
}

/// A normal repository resolves directly to its shared `.git` directory.
#[test]
fn git_reader_finds_plain_repository() {
    let temp = TempDir::new("support-git-reader");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    initialize_repo(&repo);
    let expected = std::fs::canonicalize(repo.join(".git")).unwrap();
    assert_eq!(read_gitdir_pointer(&repo), Some(expected.clone()));
    std::fs::create_dir_all(repo.join("nested")).unwrap();
    assert_eq!(common_dir_above(&repo.join("nested")), Some(expected));
}

/// The bounded pointer accepts 511 and 512 bytes, and declines at 513.
#[test]
fn git_pointer_bound_includes_exactly_512_bytes() {
    use std::os::unix::fs::symlink;

    let source = repo("support-git-pointer-bound");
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
    let source = repo("support-git-reader-no-commondir");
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
    let repo = repo("support-git-reader-worktree");
    let linked = repo.path().join("linked");
    let gitdir = repo.path().join(".git/worktrees/linked");
    fs::create_dir_all(&linked).unwrap();
    fs::create_dir_all(&gitdir).unwrap();
    fs::write(linked.join(".git"), "gitdir: ../.git/worktrees/linked\n").unwrap();
    fs::write(gitdir.join("commondir"), "../..\n").unwrap();
    assert_eq!(
        read_gitdir_pointer(&linked),
        Some(std::fs::canonicalize(repo.path().join(".git")).unwrap())
    );
}

/// A symlinked `.git` pointer and a pointer whose target escapes `.git` decline.
#[test]
fn git_reader_declines_symlinks_and_pointer_escapes() {
    use std::os::unix::fs::symlink;

    let repo = repo("support-git-reader-unsafe");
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
    let source = repo("support-git-reader-commondir-escape");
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

    let source = repo("support-git-reader-commondir-error");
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
    let temp = TempDir::new("support-git-stdin");
    let byte = temp.path().join("byte");
    fs::write(&byte, b"x").unwrap();
    let out = rerun_prepared(
        &this("stdin_is_null"),
        &[(STDIN_CHILD, "1")],
        Deadline::after(Duration::from_secs(60)),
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
    let temp = TempDir::new("support-git-redirect");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    initialize_repo(&repo);
    let decoy = temp.path().join("decoy");
    fs::create_dir_all(&decoy).unwrap();
    initialize_repo(&decoy);
    let out = rerun_prepared(
        &this("a_redirected_git_dir_does_not_reach_the_command"),
        &[
            (REDIRECT_CHILD, "1"),
            (REDIRECT_REPO, repo.to_str().unwrap()),
            ("GIT_DIR", decoy.join(".git").to_str().unwrap()),
        ],
        Deadline::after(Duration::from_secs(60)),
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
    let temp = TempDir::new("support-bounded-reader");
    let file = temp.path().join("bytes");
    fs::write(&file, b"abcde").unwrap();

    let bytes = read_bounded(&file, 3).unwrap();
    // Kills the `+`-to-`*` mutant: the reader must take four, not three, bytes.
    assert_eq!(bytes.len(), 4);
    // Kills the `+`-to-`*` mutant: the extra byte must be the file's fourth byte.
    assert_eq!(bytes, b"abcd");
}

/// Bare-repository detection requires every marker and accepts dangling symlinks.
#[test]
fn bare_repository_marker_matrix() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("support-bare-marker-matrix");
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
    let temp = TempDir::new("support-gitdir-outside-dot-git");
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

    let repo = repo("support-common-dir-walk-error");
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
    let result = Deadline::after(Duration::from_secs(10)).recv(&receiver);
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

    let temp = TempDir::new("support-git-process-group");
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
    let temp = TempDir::new("support-common-dir-nested-bare");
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
    let result = Deadline::after(Duration::from_secs(10)).recv(&receiver);
    assert_eq!(result.unwrap(), None);
}
