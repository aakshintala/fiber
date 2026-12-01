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
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{command, common_dir_above, hooked_command, read_gitdir_pointer};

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
