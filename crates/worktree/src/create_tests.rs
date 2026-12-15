//! Tests for creating a worktree and counting commits beyond a base, through
//! real `git` in temporary directories.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use contract::ErrorCode;
use support::clock::{Clock, Manual, Miss, Sleep};

use super::*;
use crate::{Error, Inspected, Inspection, Removed, ignored, inspect, remove};
use fakes::git::{branch_exists, git, repo};
use fakes::{Deadline, Watchdog};

/// One budget for the whole wait: setup, the code under test and the
/// assertions run on one thread under one deadline (`docs/testing.md`,
/// "Waits and timeouts").
const BUDGET: Duration = Duration::from_secs(40);

/// A re-run child's own bound: it fires before the parent's wait, so the
/// two no longer contradict.
const CHILD_BUDGET: Duration = Duration::from_secs(20);

/// A parent's wait for a re-run child: inside half of nextest's per-test
/// timeout (`.config/nextest.toml`, `docs/testing.md`, "Waits and timeouts").
const RERUN_WITHIN: Duration = Duration::from_secs(30);

/// The outer wait around a test that re-runs a child: at least twice the
/// parent's wait (`docs/testing.md`, "Waits and timeouts").
const RERUN_OUTER: Duration = Duration::from_secs(60);

const HANG_PID_FILE: &str = ".fake-git-hang.pid";

/// Re-run bounds keep their margins: the child's budget is below the
/// parent's wait, the wait stays inside half of nextest's per-test timeout,
/// and the outer wrapper is at least twice the wait.
const _: () = assert!(
    CHILD_BUDGET.as_secs() < RERUN_WITHIN.as_secs()
        && RERUN_WITHIN.as_secs() <= 30
        && RERUN_OUTER.as_secs() >= 2 * RERUN_WITHIN.as_secs()
);

/// The plain `add` runner: `Command::output`, as `doors::isolate` passes a
/// cancellable one.
fn direct(command: &mut Command) -> io::Result<Output> {
    command.output()
}

/// The linked worktree `inspect` found, or the test fails.
fn worktree_of(found: Inspection) -> Inspected {
    match found {
        Inspection::Worktree(inspected) => inspected,
        Inspection::NotAWorktree | Inspection::Detached => {
            panic!("expected a worktree, found {found:?}")
        }
    }
}

/// Whether `refs/heads/<branch>` exists in the repository, with the
/// variables that redirect git elsewhere removed: the hostile-environment
/// child's own checks, after the creation under test ran under them.
fn branch_exists_without_redirect(repo: &Path, branch: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether `path` names anything at all, without following a final link.
fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

#[test]
fn create_makes_the_branch_at_head_and_checks_it_out() {
    fakes::within(
        "create_makes_the_branch_at_head_and_checks_it_out",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create");
            let path = home.path().join("wt");
            let created = create(home.path(), &path, "fiber/x", &direct).unwrap();
            let head = git(home.path(), &["rev-parse", "HEAD"]);
            assert_eq!(created.base, head);
            assert_eq!(created.branch, "fiber/x");
            assert_eq!(
                created.path,
                fs::canonicalize(&path).unwrap(),
                "the recorded path is canonical"
            );
            assert!(path.join("file.txt").is_file());
            assert_eq!(git(home.path(), &["rev-parse", "fiber/x"]), head);
            let inspected = worktree_of(inspect(&path).unwrap());
            assert_eq!(inspected.branch, "fiber/x");
        },
    );
}

#[test]
fn the_created_path_is_canonical_through_a_symlinked_parent() {
    fakes::within(
        "the_created_path_is_canonical_through_a_symlinked_parent",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-symlink");
            let real = home.path().join("real");
            fs::create_dir(&real).unwrap();
            std::os::unix::fs::symlink(&real, home.path().join("link")).unwrap();
            let path = home.path().join("link/wt");
            let created = create(home.path(), &path, "fiber/x", &direct).unwrap();
            // On Linux the temp directory holds no symlink of its own, so
            // only this link kills a dropped `canonicalize`.
            assert_eq!(created.path, fs::canonicalize(&real).unwrap().join("wt"),);
        },
    );
}

#[test]
fn create_from_a_subdirectory_makes_a_worktree_of_the_whole_repository() {
    fakes::within(
        "create_from_a_subdirectory_makes_a_worktree_of_the_whole_repository",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-sub");
            let sub = home.path().join("sub");
            fs::create_dir(&sub).unwrap();
            let path = home.path().join("wt");
            let created = create(&sub, &path, "fiber/x", &direct).unwrap();
            assert_eq!(created.base, git(home.path(), &["rev-parse", "HEAD"]));
            assert!(path.join("file.txt").is_file());
        },
    );
}

#[test]
fn a_plain_directory_is_not_a_repository() {
    fakes::within(
        "a_plain_directory_is_not_a_repository",
        Deadline::after(BUDGET),
        || {
            let home = fakes::TempDir::new("worktree-create-plain");
            let launch = home.path().join("plain");
            fs::create_dir(&launch).unwrap();
            let path = launch.join("wt");
            let err = create(&launch, &path, "fiber/x", &direct).unwrap_err();
            assert!(matches!(err, Error::NotARepository { .. }), "{err:?}");
            assert_eq!(err.code(), ErrorCode::Usage);
            assert!(err.to_string().contains(launch.to_str().unwrap()), "{err}");
            assert!(!exists(&path), "nothing was created");
        },
    );
}

#[test]
fn the_inside_of_dot_git_is_not_a_repository() {
    fakes::within(
        "the_inside_of_dot_git_is_not_a_repository",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-gitdir");
            let launch = home.path().join(".git");
            // `rev-parse --is-inside-work-tree` succeeds here, printing
            // `false`: only the output tells it apart.
            let err = create(&launch, &launch.join("wt"), "fiber/x", &direct).unwrap_err();
            assert!(matches!(err, Error::NotARepository { .. }), "{err:?}");
        },
    );
}

#[test]
fn an_unborn_head_is_a_git_error_and_creates_nothing() {
    fakes::within(
        "an_unborn_head_is_a_git_error_and_creates_nothing",
        Deadline::after(BUDGET),
        || {
            let home = fakes::TempDir::new("worktree-create-unborn");
            git(home.path(), &["init", "--quiet"]);
            let path = home.path().join("wt");
            let err = create(home.path(), &path, "fiber/x", &direct).unwrap_err();
            assert!(matches!(err, Error::Git { .. }), "{err:?}");
            assert_eq!(err.code(), ErrorCode::IoFailed);
            assert!(!exists(&path), "nothing was created");
            assert!(!branch_exists(home.path(), "fiber/x"));
        },
    );
}

#[test]
fn an_existing_branch_is_refused_and_left_where_it_was() {
    fakes::within(
        "an_existing_branch_is_refused_and_left_where_it_was",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-branch");
            git(home.path(), &["branch", "fiber/x"]);
            let sha = git(home.path(), &["rev-parse", "fiber/x"]);
            let path = home.path().join("wt");
            let err = create(home.path(), &path, "fiber/x", &direct).unwrap_err();
            assert!(matches!(err, Error::Exists { .. }), "{err:?}");
            assert_eq!(err.code(), ErrorCode::IoFailed);
            assert_eq!(git(home.path(), &["rev-parse", "fiber/x"]), sha);
            assert!(!exists(&path), "the path was left alone");
        },
    );
}

#[test]
fn an_existing_empty_directory_is_refused() {
    fakes::within(
        "an_existing_empty_directory_is_refused",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-empty");
            let path = home.path().join("wt");
            fs::create_dir(&path).unwrap();
            let err = create(home.path(), &path, "fiber/x", &direct).unwrap_err();
            // Git itself accepts an empty directory: only the check refuses it.
            assert!(matches!(err, Error::Exists { .. }), "{err:?}");
            assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
            assert!(!branch_exists(home.path(), "fiber/x"));
        },
    );
}

#[test]
fn an_existing_non_empty_path_is_refused_and_left_alone() {
    fakes::within(
        "an_existing_non_empty_path_is_refused_and_left_alone",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-full");
            let path = home.path().join("wt");
            fs::create_dir(&path).unwrap();
            fs::write(path.join("precious.txt"), "precious").unwrap();
            let err = create(home.path(), &path, "fiber/x", &direct).unwrap_err();
            assert!(matches!(err, Error::Exists { .. }), "{err:?}");
            assert_eq!(
                fs::read_to_string(path.join("precious.txt")).unwrap(),
                "precious"
            );
            assert!(!branch_exists(home.path(), "fiber/x"));
        },
    );
}

#[test]
fn a_dangling_symlink_at_the_path_is_refused() {
    fakes::within(
        "a_dangling_symlink_at_the_path_is_refused",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-dangling");
            let path = home.path().join("wt");
            std::os::unix::fs::symlink(home.path().join("no-such-target"), &path).unwrap();
            let err = create(home.path(), &path, "fiber/x", &direct).unwrap_err();
            // `Path::exists` follows the link and says missing: only
            // `symlink_metadata` refuses it.
            assert!(matches!(err, Error::Exists { .. }), "{err:?}");
            assert_eq!(
                fs::read_link(&path).unwrap(),
                home.path().join("no-such-target")
            );
            assert!(!branch_exists(home.path(), "fiber/x"));
        },
    );
}

#[test]
fn an_unreadable_parent_is_an_io_error() {
    fakes::within(
        "an_unreadable_parent_is_an_io_error",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-noperm");
            let parent = home.path().join("dark");
            fs::create_dir(&parent).unwrap();
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o000)).unwrap();
            let err = create(home.path(), &parent.join("wt"), "fiber/x", &direct).unwrap_err();
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
            // A lookup error other than `NotFound` is an I/O error, never
            // "absent".
            assert!(matches!(err, Error::Io { .. }), "{err:?}");
            assert!(!branch_exists(home.path(), "fiber/x"));
        },
    );
}

#[test]
fn a_failing_post_checkout_hook_leaves_nothing_behind() {
    fakes::within(
        "a_failing_post_checkout_hook_leaves_nothing_behind",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-hook");
            git(home.path(), &["branch", "keep"]);
            let keep = git(home.path(), &["rev-parse", "keep"]);
            let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/failing-hook");
            git(
                home.path(),
                &["config", "core.hooksPath", hooks.to_str().unwrap()],
            );
            let path = home.path().join("wt");
            // A failing `post-checkout` exits non-zero after making both
            // names: the rollback removes what this call made.
            let err = create(home.path(), &path, "fiber/x", &direct).unwrap_err();
            match err {
                Error::Git { command, .. } => assert_eq!(command, "worktree add"),
                Error::GitMissing
                | Error::NotARepository { .. }
                | Error::Exists { .. }
                | Error::Io { .. } => panic!("expected a worktree add error, found {err:?}"),
            }
            assert!(!exists(&path), "the path is gone");
            assert!(!branch_exists(home.path(), "fiber/x"), "the branch is gone");
            assert_eq!(git(home.path(), &["worktree", "list"]).lines().count(), 1);
            assert_eq!(git(home.path(), &["rev-parse", "keep"]), keep);
        },
    );
}

#[test]
fn a_missing_git_is_git_missing() {
    fakes::within(
        "a_missing_git_is_git_missing",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-nogit");
            let err = create_with(
                "fiber-no-such-git",
                &support::clock::System,
                home.path(),
                &home.path().join("wt"),
                "fiber/x",
                &direct,
            )
            .unwrap_err();
            assert!(matches!(err, Error::GitMissing), "{err:?}");
            assert_eq!(err.code(), ErrorCode::Usage);
        },
    );
}

#[test]
fn a_git_that_cannot_execute_is_an_io_error() {
    fakes::within(
        "a_git_that_cannot_execute_is_an_io_error",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-noexec");
            let err = create_with(
                home.path().to_str().unwrap(),
                &support::clock::System,
                home.path(),
                &home.path().join("wt"),
                "fiber/x",
                &direct,
            )
            .unwrap_err();
            assert!(matches!(err, Error::Io { .. }), "{err:?}");
            assert_eq!(err.code(), ErrorCode::IoFailed);
        },
    );
}

#[test]
fn an_interrupted_add_creates_nothing() {
    fakes::within(
        "an_interrupted_add_creates_nothing",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-interrupted");
            let path = home.path().join("wt");
            let runner =
                |_: &mut Command| -> io::Result<Output> { Err(io::ErrorKind::Interrupted.into()) };
            let err = create(home.path(), &path, "fiber/x", &runner).unwrap_err();
            match err {
                Error::Io { source, .. } => assert_eq!(source.kind(), io::ErrorKind::Interrupted),
                Error::GitMissing
                | Error::NotARepository { .. }
                | Error::Exists { .. }
                | Error::Git { .. } => panic!("expected an I/O error, found {err:?}"),
            }
            assert!(!exists(&path), "no path");
            assert!(!branch_exists(home.path(), "fiber/x"), "no branch");
        },
    );
}

#[test]
fn an_add_cancelled_after_it_ran_is_rolled_back() {
    fakes::within(
        "an_add_cancelled_after_it_ran_is_rolled_back",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-cancelled");
            let path = home.path().join("wt");
            // A cancel that arrived after git made both names: the call
            // ran, and only the error stands in for the kill.
            let runner = |command: &mut Command| -> io::Result<Output> {
                let _ = command.output()?;
                Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
            };
            let err = create(home.path(), &path, "fiber/x", &runner).unwrap_err();
            assert!(matches!(err, Error::Io { .. }), "{err:?}");
            assert!(!exists(&path), "the path is gone");
            assert!(!branch_exists(home.path(), "fiber/x"), "the branch is gone");
        },
    );
}

#[test]
fn no_command_but_add_runs_a_hook() {
    if std::env::var("FIBER_WORKTREE_HOOKS_CHILD").is_ok() {
        fakes::within(
            "no_command_but_add_runs_a_hook child",
            Deadline::after(CHILD_BUDGET),
            || {
                hooks_child();
            },
        );
        return;
    }
    fakes::within(
        "no_command_but_add_runs_a_hook",
        Deadline::after(RERUN_OUTER),
        || {
            let home = fakes::TempDir::new("worktree-hooks");
            let log = home.path().join("hooks.log");
            fs::write(&log, "").unwrap();
            let name = module_path!().split_once("::").unwrap().1;
            let out = fakes::rerun_within(
                &format!("{name}::no_command_but_add_runs_a_hook"),
                &[
                    ("FIBER_WORKTREE_HOOKS_CHILD", home.path().to_str().unwrap()),
                    ("FIBER_TEST_HOOK_LOG", log.to_str().unwrap()),
                ],
                Deadline::after(RERUN_WITHIN),
            );
            assert!(
                out.status.success(),
                "the hook child failed:\n{}",
                String::from_utf8_lossy(&out.stdout)
            );
        },
    );
}

/// The hook test's body, in the re-run child with `FIBER_TEST_HOOK_LOG`
/// set: every git command the crate runs, and the rollback alone, must
/// leave the log empty, while a hook run directly writes to it.
fn hooks_child() {
    let base = PathBuf::from(std::env::var("FIBER_WORKTREE_HOOKS_CHILD").unwrap());
    let log = PathBuf::from(std::env::var("FIBER_TEST_HOOK_LOG").unwrap());
    hooks_child_in(&base, &log);
}

/// Builds the repository under `base` and runs the hook assertions there.
fn hooks_child_in(base: &Path, log: &Path) {
    let dir = base.join("repo");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "--quiet"]);
    fs::write(dir.join("file.txt"), "x").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "first"]);
    let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/logging-hooks");
    git(&dir, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let read_log = || fs::read_to_string(log).unwrap();
    // `create` runs `add` with hooks on: truncate what it legitimately
    // wrote, then nothing else may run one.
    let path = dir.join("wt");
    let created = create(&dir, &path, "fiber/x", &direct).unwrap();
    fs::write(log, "").unwrap();
    let inspected = worktree_of(inspect(&path).unwrap());
    assert_eq!(commits_beyond(&path, "fiber/x", &created.base).unwrap(), 0);
    assert!(ignored(&path).unwrap().is_empty());
    match remove(&path, &inspected, false).unwrap() {
        Removed::Whole => {}
        Removed::BranchKept(_) => panic!("the branch was kept"),
    }
    assert_eq!(read_log(), "", "only `add` runs a hook");
    // The rollback alone: the runner runs `add` (which legitimately runs
    // its hooks), truncates, and only then fails.
    let second = dir.join("wt2");
    let runner = |command: &mut Command| -> io::Result<Output> {
        command.output()?;
        fs::write(log, "").unwrap();
        Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
    };
    assert!(create(&dir, &second, "fiber/y", &runner).is_err());
    assert_eq!(read_log(), "", "the rollback runs no hook");
    // The control: a hook run directly writes to the log, so the test
    // above bites.
    git(&dir, &["branch", "control"]);
    git(&dir, &["branch", "-D", "control"]);
    assert!(
        read_log().contains("reference-transaction"),
        "the control hook ran"
    );
}

#[test]
fn git_environment_cannot_redirect_creation() {
    if let Ok(launch) = std::env::var("FIBER_WORKTREE_CREATE_ENV_CHILD") {
        fakes::within(
            "git_environment_cannot_redirect_creation child",
            Deadline::after(CHILD_BUDGET),
            || {
                let launch = PathBuf::from(launch);
                let path = launch.join("wt");
                create(&launch, &path, "fiber/x", &direct).unwrap();
                // The test's own checks run with the redirect removed; the
                // creation above ran under it.
                assert!(
                    branch_exists_without_redirect(&launch, "fiber/x"),
                    "the branch is in the launch repository"
                );
                let other =
                    PathBuf::from(std::env::var("FIBER_WORKTREE_CREATE_ENV_OTHER").unwrap());
                assert!(
                    !branch_exists_without_redirect(&other, "fiber/x"),
                    "and not in the other one"
                );
            },
        );
        return;
    }
    fakes::within(
        "git_environment_cannot_redirect_creation",
        Deadline::after(RERUN_OUTER),
        || {
            let home = repo("worktree-create-env");
            let other = repo("worktree-create-env-other");
            let wrong_index = home.path().join("wrong-index");
            fs::write(&wrong_index, "not an index").unwrap();
            let name = module_path!().split_once("::").unwrap().1;
            let out = fakes::rerun_within(
                &format!("{name}::git_environment_cannot_redirect_creation"),
                &[
                    ("GIT_DIR", other.path().join(".git").to_str().unwrap()),
                    ("GIT_WORK_TREE", other.path().to_str().unwrap()),
                    (
                        "GIT_COMMON_DIR",
                        other.path().join(".git").to_str().unwrap(),
                    ),
                    ("GIT_INDEX_FILE", wrong_index.to_str().unwrap()),
                    (
                        "FIBER_WORKTREE_CREATE_ENV_CHILD",
                        home.path().to_str().unwrap(),
                    ),
                    (
                        "FIBER_WORKTREE_CREATE_ENV_OTHER",
                        other.path().to_str().unwrap(),
                    ),
                ],
                Deadline::after(RERUN_WITHIN),
            );
            assert!(
                out.status.success(),
                "creation must see past the redirect:\n{}",
                String::from_utf8_lossy(&out.stdout)
            );
        },
    );
}

#[test]
fn commits_beyond_counts_zero_then_one_then_two() {
    fakes::within(
        "commits_beyond_counts_zero_then_one_then_two",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-count");
            let path = home.path().join("wt");
            let created = create(home.path(), &path, "fiber/x", &direct).unwrap();
            assert_eq!(commits_beyond(&path, "fiber/x", &created.base).unwrap(), 0);
            fs::write(path.join("a.txt"), "a").unwrap();
            git(&path, &["add", "."]);
            git(&path, &["commit", "--quiet", "-m", "one"]);
            assert_eq!(commits_beyond(&path, "fiber/x", &created.base).unwrap(), 1);
            fs::write(path.join("b.txt"), "b").unwrap();
            git(&path, &["add", "."]);
            git(&path, &["commit", "--quiet", "-m", "two"]);
            assert_eq!(commits_beyond(&path, "fiber/x", &created.base).unwrap(), 2);
        },
    );
}

#[test]
fn a_commit_merged_elsewhere_still_counts_beyond_the_base() {
    fakes::within(
        "a_commit_merged_elsewhere_still_counts_beyond_the_base",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-merged");
            let path = home.path().join("wt");
            let created = create(home.path(), &path, "fiber/x", &direct).unwrap();
            fs::write(path.join("more.txt"), "y").unwrap();
            git(&path, &["add", "."]);
            git(&path, &["commit", "--quiet", "-m", "second"]);
            git(home.path(), &["branch", "other", "fiber/x"]);
            let inspected = worktree_of(inspect(&path).unwrap());
            assert_eq!(inspected.unique_commits, 0);
            assert_eq!(commits_beyond(&path, "fiber/x", &created.base).unwrap(), 1);
        },
    );
}

#[test]
fn a_bad_base_is_a_git_error() {
    fakes::within("a_bad_base_is_a_git_error", Deadline::after(BUDGET), || {
        let home = repo("worktree-create-badbase");
        let path = home.path().join("wt");
        create(home.path(), &path, "fiber/x", &direct).unwrap();
        let err = commits_beyond(&path, "fiber/x", "no-such-base").unwrap_err();
        match err {
            Error::Git { command, .. } => assert_eq!(command, "rev-list"),
            Error::GitMissing
            | Error::NotARepository { .. }
            | Error::Exists { .. }
            | Error::Io { .. } => panic!("expected a rev-list error, found {err:?}"),
        }
    });
}

#[test]
fn recreate_makes_the_branch_at_the_new_head() {
    fakes::within(
        "recreate_makes_the_branch_at_the_new_head",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-recreate");
            fs::write(home.path().join("second.txt"), "y").unwrap();
            git(home.path(), &["add", "."]);
            git(home.path(), &["commit", "--quiet", "-m", "second"]);
            let head = git(home.path(), &["rev-parse", "HEAD"]);
            let common = home.path().join(".git");
            let path = home.path().join("wt");
            let created = recreate(&common, &path, "fiber/y", &direct).unwrap();
            assert_eq!(created.base, head);
            assert_eq!(created.branch, "fiber/y");
            assert_eq!(created.path, fs::canonicalize(&path).unwrap());
            assert!(path.join("second.txt").is_file());
            assert_eq!(git(home.path(), &["rev-parse", "fiber/y"]), head);
            let inspected = worktree_of(inspect(&path).unwrap());
            assert_eq!(inspected.branch, "fiber/y");
        },
    );
}

#[test]
fn recreate_refuses_a_plain_a_root_and_a_missing_repository() {
    fakes::within(
        "recreate_refuses_a_plain_a_root_and_a_missing_repository",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-recreate-notrepo");
            // A plain directory: the common-dir read fails.
            let plain = home.path().join("plain");
            fs::create_dir(&plain).unwrap();
            let err = recreate(&plain, &plain.join("wt"), "fiber/y", &direct).unwrap_err();
            match &err {
                Error::NotARepository { path } => assert_eq!(path, &plain),
                Error::GitMissing | Error::Exists { .. } | Error::Git { .. } | Error::Io { .. } => {
                    panic!("expected NotARepository, found {err:?}")
                }
            }
            assert!(!exists(&plain.join("wt")));
            // The work-tree root: its common dir is `<repo>/.git`, not itself.
            let root = home.path().to_path_buf();
            let err = recreate(&root, &root.join("wt"), "fiber/y", &direct).unwrap_err();
            match &err {
                Error::NotARepository { path } => assert_eq!(path, &root),
                Error::GitMissing | Error::Exists { .. } | Error::Git { .. } | Error::Io { .. } => {
                    panic!("expected NotARepository, found {err:?}")
                }
            }
            assert!(!exists(&root.join("wt")));
            assert!(!branch_exists(home.path(), "fiber/y"));
            // A missing directory.
            let missing = home.path().join("no-such-repo");
            let err = recreate(&missing, &home.path().join("wt"), "fiber/y", &direct).unwrap_err();
            match &err {
                Error::NotARepository { path } => assert_eq!(path, &missing),
                Error::GitMissing | Error::Exists { .. } | Error::Git { .. } | Error::Io { .. } => {
                    panic!("expected NotARepository, found {err:?}")
                }
            }
            assert!(!exists(&home.path().join("wt")));
            assert!(!branch_exists(home.path(), "fiber/y"));
        },
    );
}

#[test]
fn recreate_with_an_existing_branch_reuses_its_original_commit() {
    fakes::within(
        "recreate_with_an_existing_branch_reuses_its_original_commit",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-recreate-branch");
            git(home.path(), &["branch", "fiber/y"]);
            let sha = git(home.path(), &["rev-parse", "fiber/y"]);
            let path = home.path().join("wt");
            let created = recreate(&home.path().join(".git"), &path, "fiber/y", &direct).unwrap();

            assert_eq!(created.base, sha);
            assert_eq!(created.branch, "fiber/y");
            assert_eq!(created.path, fs::canonicalize(&path).unwrap());
            assert_eq!(git(home.path(), &["rev-parse", "fiber/y"]), sha);
            assert!(path.join("file.txt").is_file());
            assert_eq!(worktree_of(inspect(&path).unwrap()).branch, "fiber/y");
        },
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn recreate_clears_a_stale_registration_for_the_missing_destination() {
    fakes::within(
        "worktree-recreate-stale-registration",
        Deadline::after(Duration::from_secs(40)),
        || {
            let home = repo("worktree-recreate-stale-registration");
            git(home.path(), &["branch", "fiber/y"]);
            let sha = git(home.path(), &["rev-parse", "fiber/y"]);
            let real_parent = home.path().join("real");
            fs::create_dir(&real_parent).unwrap();
            let alias_parent = home.path().join("alias");
            std::os::unix::fs::symlink(&real_parent, &alias_parent).unwrap();
            let path = alias_parent.join("wt");
            let registered_path = fs::canonicalize(&real_parent).unwrap().join("wt");
            git(
                home.path(),
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    path.to_str().unwrap(),
                    "fiber/y",
                ],
            );
            fs::remove_dir_all(&path).unwrap();
            let registrations = git(home.path(), &["worktree", "list", "--porcelain"]);
            assert!(
                registrations.contains(registered_path.to_str().unwrap()),
                "the deleted directory still has a Git worktree registration"
            );

            let created = recreate(&home.path().join(".git"), &path, "fiber/y", &direct).unwrap();

            assert_eq!(created.branch, "fiber/y");
            assert_eq!(created.path, registered_path);
            assert_eq!(git(home.path(), &["rev-parse", "fiber/y"]), sha);
            assert!(path.join("file.txt").is_file());
            assert_eq!(worktree_of(inspect(&path).unwrap()).branch, "fiber/y");
        },
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn recreate_clears_an_exact_stale_registration_when_the_parent_is_missing() {
    fakes::within(
        "worktree-recreate-missing-parent-registration",
        Deadline::after(Duration::from_secs(40)),
        || {
            let home = repo("worktree-recreate-missing-parent-registration");
            git(home.path(), &["branch", "fiber/y"]);
            let sha = git(home.path(), &["rev-parse", "fiber/y"]);
            let parent = home.path().join("parent");
            fs::create_dir(&parent).unwrap();
            let path = parent.join("wt");
            git(
                home.path(),
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    path.to_str().unwrap(),
                    "fiber/y",
                ],
            );
            let path = fs::canonicalize(&path).unwrap();
            fs::remove_dir_all(&parent).unwrap();
            assert!(!parent.exists(), "the registered path's parent is gone");
            let registrations = git(home.path(), &["worktree", "list", "--porcelain"]);
            assert!(
                registrations.contains(path.to_str().unwrap()),
                "the deleted directory still has a Git worktree registration"
            );

            let created = recreate(&home.path().join(".git"), &path, "fiber/y", &direct).unwrap();

            assert_eq!(created.branch, "fiber/y");
            assert_eq!(created.path, path);
            assert_eq!(git(home.path(), &["rev-parse", "fiber/y"]), sha);
            assert!(path.join("file.txt").is_file());
            assert_eq!(worktree_of(inspect(&path).unwrap()).branch, "fiber/y");
        },
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn recreate_refuses_a_different_spelling_when_the_parent_is_missing() {
    fakes::within(
        "worktree-recreate-missing-parent-different-spelling",
        Deadline::after(Duration::from_secs(40)),
        || {
            let home = repo("worktree-recreate-missing-parent-different-spelling");
            git(home.path(), &["branch", "fiber/y"]);
            let sha = git(home.path(), &["rev-parse", "fiber/y"]);
            let parent = home.path().join("parent");
            fs::create_dir(&parent).unwrap();
            let registered_path = parent.join("wt");
            git(
                home.path(),
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    registered_path.to_str().unwrap(),
                    "fiber/y",
                ],
            );
            fs::remove_dir_all(&parent).unwrap();
            let requested_path = parent.join("unresolved").join("..").join("wt");

            let error = recreate(
                &home.path().join(".git"),
                &requested_path,
                "fiber/y",
                &direct,
            )
            .expect_err("a different spelling cannot claim the stale registration");

            assert!(
                matches!(error, Error::Exists { ref path } if path == &PathBuf::from("refs/heads/fiber/y")),
                "expected branch Exists, found {error:?}"
            );
            assert_eq!(git(home.path(), &["rev-parse", "fiber/y"]), sha);
            assert!(!requested_path.exists());
            let registrations = git(home.path(), &["worktree", "list", "--porcelain"]);
            assert!(
                registrations.contains(registered_path.to_str().unwrap()),
                "refusal leaves the stale registration untouched"
            );
        },
    );
}

#[test]
fn recreate_failure_keeps_an_existing_branch_at_its_original_commit() {
    fakes::within(
        "worktree-recreate-existing-branch-failure",
        Deadline::after(Duration::from_secs(40)),
        || {
            let home = repo("worktree-recreate-existing-branch-failure");
            git(home.path(), &["branch", "fiber/y"]);
            let sha = git(home.path(), &["rev-parse", "fiber/y"]);
            let path = home.path().join("wt");
            let fail_after_add = |command: &mut Command| -> io::Result<Output> {
                command.output()?;
                Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
            };

            let error =
                recreate(&home.path().join(".git"), &path, "fiber/y", &fail_after_add).unwrap_err();

            assert!(
                matches!(error, Error::Io { ref source, .. } if source.kind() == io::ErrorKind::Interrupted),
                "the injected add failure is returned: {error:?}"
            );
            assert!(!exists(&path), "the failed worktree is rolled back");
            assert_eq!(git(home.path(), &["rev-parse", "fiber/y"]), sha);
        },
    );
}

#[test]
fn recreate_refuses_an_existing_branch_checked_out_elsewhere_without_moving_it() {
    fakes::within(
        "recreate_refuses_an_existing_branch_checked_out_elsewhere_without_moving_it",
        Deadline::after(Duration::from_secs(40)),
        || {
            let home = repo("worktree-recreate-branch-in-use");
            git(home.path(), &["branch", "fiber/y"]);
            let sha = git(home.path(), &["rev-parse", "fiber/y"]);
            let existing = home.path().join("existing");
            git(
                home.path(),
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    existing.to_str().unwrap(),
                    "fiber/y",
                ],
            );
            let path = home.path().join("wt");

            let error = recreate(&home.path().join(".git"), &path, "fiber/y", &direct)
                .expect_err("a branch checked out elsewhere cannot be reused");

            match &error {
                Error::Exists { path } => {
                    assert_eq!(path, &PathBuf::from("refs/heads/fiber/y"));
                }
                Error::GitMissing
                | Error::NotARepository { .. }
                | Error::Git { .. }
                | Error::Io { .. } => {
                    panic!("expected Exists, found {error:?}")
                }
            }
            assert_eq!(git(home.path(), &["rev-parse", "fiber/y"]), sha);
            assert!(existing.join("file.txt").is_file());
            assert!(!path.exists(), "the missing destination stays absent");
            assert_eq!(worktree_of(inspect(&existing).unwrap()).branch, "fiber/y");
        },
    );
}

#[test]
fn recreate_with_an_existing_path_leaves_it_alone() {
    fakes::within(
        "recreate_with_an_existing_path_leaves_it_alone",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-recreate-path");
            let path = home.path().join("wt");
            fs::create_dir(&path).unwrap();
            fs::write(path.join("precious.txt"), "precious").unwrap();
            let err = recreate(&home.path().join(".git"), &path, "fiber/y", &direct).unwrap_err();
            assert!(matches!(err, Error::Exists { .. }), "{err:?}");
            assert_eq!(
                fs::read_to_string(path.join("precious.txt")).unwrap(),
                "precious"
            );
            assert!(!branch_exists(home.path(), "fiber/y"));
        },
    );
}

#[test]
fn recreate_accepts_a_symlink_to_the_common_dir() {
    fakes::within(
        "recreate_accepts_a_symlink_to_the_common_dir",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-recreate-symlink");
            let other = fakes::TempDir::new("worktree-recreate-symlink-other");
            let link = other.path().join("gitdir");
            std::os::unix::fs::symlink(home.path().join(".git"), &link).unwrap();
            let path = home.path().join("wt");
            let created = recreate(&link, &path, "fiber/y", &direct).unwrap();
            assert_eq!(created.base, git(home.path(), &["rev-parse", "HEAD"]));
            assert!(path.join("file.txt").is_file());
        },
    );
}

#[test]
fn recreate_from_a_bare_repository() {
    fakes::within(
        "recreate_from_a_bare_repository",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-recreate-bare-src");
            fs::write(home.path().join("second.txt"), "y").unwrap();
            git(home.path(), &["add", "."]);
            git(home.path(), &["commit", "--quiet", "-m", "second"]);
            let holder = fakes::TempDir::new("worktree-recreate-bare");
            let bare = holder.path().join("bare.git");
            git(
                holder.path(),
                &[
                    "clone",
                    "--quiet",
                    "--bare",
                    home.path().to_str().unwrap(),
                    bare.to_str().unwrap(),
                ],
            );
            let head = git(&bare, &["rev-parse", "HEAD"]);
            let path = holder.path().join("wt");
            let created = recreate(&bare, &path, "fiber/y", &direct).unwrap();
            assert_eq!(created.base, head);
            assert!(path.join("second.txt").is_file());
        },
    );
}

#[test]
fn recreate_with_a_failing_hook_leaves_nothing_behind() {
    fakes::within(
        "recreate_with_a_failing_hook_leaves_nothing_behind",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-recreate-hook");
            let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/failing-hook");
            git(
                home.path(),
                &["config", "core.hooksPath", hooks.to_str().unwrap()],
            );
            let path = home.path().join("wt");
            let err = recreate(&home.path().join(".git"), &path, "fiber/y", &direct).unwrap_err();
            match err {
                Error::Git { command, .. } => assert_eq!(command, "worktree add"),
                Error::GitMissing
                | Error::NotARepository { .. }
                | Error::Exists { .. }
                | Error::Io { .. } => panic!("expected a worktree add error, found {err:?}"),
            }
            assert!(!exists(&path), "the path is gone");
            assert!(!branch_exists(home.path(), "fiber/y"), "the branch is gone");
        },
    );
}

#[test]
fn a_canonicalize_failure_after_a_successful_add_rolls_back() {
    fakes::within(
        "a_canonicalize_failure_after_a_successful_add_rolls_back",
        Deadline::after(BUDGET),
        || {
            let home = repo("worktree-create-self-delete");
            let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/self-deleting-hook");
            git(
                home.path(),
                &["config", "core.hooksPath", hooks.to_str().unwrap()],
            );
            let path = home.path().join("wt");
            // The hook deletes the checkout after the add succeeds, so the
            // canonicalize fails: the shared body rolls back like any
            // other post-add failure.
            let err = create(home.path(), &path, "fiber/x", &direct).unwrap_err();
            assert!(matches!(err, Error::Io { .. }), "{err:?}");
            assert!(!exists(&path), "no path remains");
            assert!(!branch_exists(home.path(), "fiber/x"), "no branch remains");
        },
    );
}

fn fake_git_hang() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fake-git-hang/git")
        .to_string_lossy()
        .into_owned()
}

fn fake_git_hang_with_delay(dir: &Path) -> String {
    let wrapper = dir.join("fake-git-hang-delayed");
    let fixture = PathBuf::from(fake_git_hang());
    let script = format!(
        "#!/bin/sh\nFIBER_FAKE_GIT_DELAY=1 exec {} \"$@\"\n",
        fakes::shell_quote(&fixture)
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    wrapper.to_string_lossy().into_owned()
}

fn finish_bounded<T>(answer: T, watchdog: &mut Option<Watchdog>) -> T {
    if let Some(watchdog) = watchdog.take() {
        watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    }
    answer
}

fn receive_bounded<T>(
    deadline: Deadline,
    result: &mpsc::Receiver<T>,
    watchdog: &mut Option<Watchdog>,
    poll: Duration,
    what: &str,
) -> Option<T> {
    match deadline.within(poll).recv(result) {
        Ok(answer) => Some(finish_bounded(answer, watchdog)),
        Err(mpsc::RecvTimeoutError::Timeout) => None,
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("{what} worker disconnected"),
    }
}

fn bounded_result<T>(clock: &Manual, result: &mpsc::Receiver<T>, what: &str, pid_file: &Path) -> T {
    let deadline = Deadline::after(Duration::from_secs(20));
    let mut watchdog = None;
    let mut last_move = None;
    loop {
        match result.try_recv() {
            Ok(answer) => return finish_bounded(answer, &mut watchdog),
            Err(mpsc::TryRecvError::Disconnected) => panic!("{what} worker disconnected"),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        assert!(!deadline.left().is_zero(), "{what} worker did not finish");
        if watchdog.is_none()
            && let Some(pid) = fs::read_to_string(pid_file)
                .ok()
                .and_then(|contents| contents.trim().parse::<u32>().ok())
        {
            watchdog = Some(Watchdog::group(pid));
        }
        if watchdog.is_some()
            && let Some(mark) = &last_move
        {
            clock.await_any_parked_since(mark, deadline.within(Duration::from_millis(10)));
        }
        let parked = clock.parked().into_iter().flatten().next();
        let poll = parked
            .map(|until| until.saturating_duration_since(clock.now()))
            .unwrap_or(Duration::ZERO);
        if watchdog.is_none() {
            let receive_poll = if poll.is_zero() {
                Duration::from_millis(10)
            } else {
                poll
            };
            if let Some(answer) =
                receive_bounded(deadline, result, &mut watchdog, receive_poll, what)
            {
                return answer;
            }
            let Some(until) = parked else {
                continue;
            };
            if poll.is_zero() {
                continue;
            }
            let advance = poll.min(deadline.left());
            if advance.is_zero() {
                continue;
            }
            match clock.try_advance_when_parked(Some(until), None, advance, advance) {
                Ok(mark) => last_move = Some(mark),
                Err(Miss::NoPark) => {}
                Err(miss) => panic!("{what} worker parked unexpectedly: {miss:?}"),
            }
            continue;
        }
        let Some(until) = parked else {
            if last_move.is_none()
                && let Some(answer) = receive_bounded(
                    deadline,
                    result,
                    &mut watchdog,
                    Duration::from_millis(1),
                    what,
                )
            {
                return answer;
            }
            continue;
        };
        let poll = until.saturating_duration_since(clock.now());
        if poll.is_zero() {
            if last_move.is_none()
                && let Some(answer) = receive_bounded(
                    deadline,
                    result,
                    &mut watchdog,
                    Duration::from_millis(1),
                    what,
                )
            {
                return answer;
            }
            continue;
        }
        let advance = poll.min(deadline.left());
        if advance.is_zero() {
            continue;
        }
        match clock.try_advance_when_parked(Some(until), None, advance, advance) {
            Ok(mark) => last_move = Some(mark),
            Err(Miss::NoPark) => {}
            Err(miss) => panic!("{what} worker parked unexpectedly: {miss:?}"),
        }
    }
}

fn run_with_fake_git_and_clock(
    program: String,
    clock: Arc<Manual>,
    dir: PathBuf,
    path: PathBuf,
) -> Result<Output, Error> {
    let pid_file = dir.join(HANG_PID_FILE);
    std::thread::scope(|scope| {
        let (finished, result) = mpsc::channel();
        let worker_clock = Arc::clone(&clock);
        scope.spawn(move || {
            let args = ["status", "--porcelain", "hang-run"];
            let output = crate::run(&program, worker_clock.as_ref(), &dir, &path, &args);
            finished.send(output).unwrap_or(());
        });
        bounded_result(&clock, &result, "worktree git read", &pid_file)
    })
}

fn remove_with_fake_git_and_clock(
    program: String,
    clock: Arc<Manual>,
    path: PathBuf,
    inspected: Inspected,
) -> Result<Removed, Error> {
    let pid_file = inspected.common_dir.join(HANG_PID_FILE);
    std::thread::scope(|scope| {
        let (finished, result) = mpsc::channel();
        let worker_clock = Arc::clone(&clock);
        scope.spawn(move || {
            let removed =
                crate::remove_with(&program, worker_clock.as_ref(), &path, &inspected, false);
            finished.send(removed).unwrap_or(());
        });
        bounded_result(&clock, &result, "worktree removal", &pid_file)
    })
}

fn assert_git_timeout(error: Error, path: &Path, command: &str) {
    match error {
        Error::Git {
            path: actual_path,
            command: actual_command,
            stderr,
        } => {
            assert_eq!(actual_path, path);
            assert_eq!(actual_command, command);
            assert_eq!(stderr, "git command did not finish before its bound");
        }
        other @ Error::GitMissing
        | other @ Error::NotARepository { .. }
        | other @ Error::Exists { .. }
        | other @ Error::Io { .. } => {
            panic!("expected a bounded {command} git error, got {other:?}")
        }
    }
}

#[test]
fn a_hung_worktree_git_read_is_bounded() {
    fakes::within(
        "a_hung_worktree_git_read_is_bounded",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let home = repo("worktree-hang-read");
            let path = home.path().join("hang-run");
            let result = run_with_fake_git_and_clock(
                fake_git_hang(),
                Manual::with_sleep(Sleep::Waits),
                home.path().to_owned(),
                path.clone(),
            );
            let error = result.expect_err("the hanging read times out");
            assert_git_timeout(error, &path, "status");
        },
    );
}

#[test]
fn a_hung_worktree_remove_is_bounded_and_keeps_the_tree() {
    fakes::within(
        "a_hung_worktree_remove_is_bounded_and_keeps_the_tree",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let home = repo("worktree-hang-remove");
            let path = home.path().join("wt-hang-remove");
            create(home.path(), &path, "fiber/hang-remove", &direct).unwrap();
            let inspected = worktree_of(inspect(&path).unwrap());
            let result = remove_with_fake_git_and_clock(
                fake_git_hang(),
                Manual::with_sleep(Sleep::Waits),
                path.clone(),
                inspected,
            );
            let error = result.expect_err("the hanging removal times out");
            assert_git_timeout(error, &path, "worktree remove");
            assert!(path.is_dir(), "a timed-out removal keeps the worktree");
            assert!(branch_exists(home.path(), "fiber/hang-remove"));
        },
    );
}

#[test]
fn a_hung_branch_delete_keeps_the_branch_after_removing_the_tree() {
    fakes::within(
        "a_hung_branch_delete_keeps_the_branch_after_removing_the_tree",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let mut timed_out = 0;
            for attempt in 0..10 {
                let home = repo(&format!("worktree-hang-branch-delete-{attempt}"));
                let path = home.path().join("wt");
                create(home.path(), &path, "fiber/hang-branch-delete", &direct).unwrap();
                let inspected = worktree_of(inspect(&path).unwrap());
                let result = remove_with_fake_git_and_clock(
                    fake_git_hang_with_delay(home.path()),
                    Manual::with_sleep(Sleep::Waits),
                    path.clone(),
                    inspected,
                );
                match result {
                    Ok(Removed::BranchKept(error)) => {
                        assert_git_timeout(error, &path, "branch -D");
                        assert!(
                            !path.exists(),
                            "the worktree was removed before branch deletion"
                        );
                        assert!(branch_exists(home.path(), "fiber/hang-branch-delete"));
                        assert_eq!(
                            timed_out, 0,
                            "the delayed real worktree remove timed out on {timed_out}/10 attempts"
                        );
                        return;
                    }
                    Ok(Removed::Whole) => panic!("the hanging branch was reported removed"),
                    Err(Error::Git {
                        path: actual_path,
                        command,
                        stderr,
                    }) => {
                        assert_eq!(actual_path, path);
                        assert_eq!(command, "worktree remove");
                        assert_eq!(stderr, "git command did not finish before its bound");
                        timed_out += 1;
                        assert!(path.is_dir(), "a timed-out removal keeps the worktree");
                        assert!(branch_exists(home.path(), "fiber/hang-branch-delete"));
                    }
                    Err(other) => panic!("expected a bounded worktree remove error, got {other:?}"),
                }
            }
            panic!(
                "the delayed real worktree remove timed out on {timed_out}/10 attempts: git command did not finish before its bound"
            );
        },
    );
}

#[test]
fn a_hung_rollback_returns_the_original_add_error_within_the_bound() {
    fakes::within(
        "a_hung_rollback_returns_the_original_add_error_within_the_bound",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let home = repo("worktree-hang-rollback");
            let launch = home.path().to_owned();
            let path = home.path().join("wt-hang-rollback");
            let branch = "fiber/rollback";
            let program = fake_git_hang();
            let pid_file = launch.join(HANG_PID_FILE);
            let clock = Manual::with_sleep(Sleep::Waits);
            let (finished, result) = mpsc::channel();
            let worker_clock = Arc::clone(&clock);
            let worker_path = path.clone();
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    let fail_after_add = |command: &mut Command| {
                        let output = command.output()?;
                        assert!(output.status.success(), "the fixture made the worktree");
                        Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "original add failure",
                        ))
                    };
                    let result = create_with(
                        &program,
                        worker_clock.as_ref(),
                        &launch,
                        &worker_path,
                        branch,
                        &fail_after_add,
                    );
                    finished.send(result).unwrap_or(());
                });
                let result = bounded_result(&clock, &result, "worktree rollback", &pid_file);
                match result {
                    Err(Error::Io { source, .. }) => {
                        assert_eq!(source.kind(), io::ErrorKind::Interrupted);
                        assert_eq!(source.to_string(), "original add failure");
                    }
                    Ok(created) => {
                        panic!("expected the original add failure, got {created:?}")
                    }
                    Err(error @ Error::GitMissing)
                    | Err(error @ Error::NotARepository { .. })
                    | Err(error @ Error::Exists { .. })
                    | Err(error @ Error::Git { .. }) => {
                        panic!("expected the original add failure, got {error:?}")
                    }
                }
            });
            assert!(path.is_dir(), "the timed-out rollback leaves its worktree");
            assert!(branch_exists(home.path(), branch));
        },
    );
}

#[test]
fn a_failing_add_still_rolls_back_its_worktree_and_branch() {
    fakes::within(
        "a_failing_add_still_rolls_back_its_worktree_and_branch",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        || {
            let home = repo("worktree-bounded-rollback-cleanup");
            let path = home.path().join("wt");
            let err = create_with(
                &fake_git_hang(),
                &support::clock::System,
                home.path(),
                &path,
                "fiber/cleanup",
                &|command| {
                    let output = command.output()?;
                    assert!(output.status.success(), "the fixture made the worktree");
                    Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "original add failure",
                    ))
                },
            )
            .unwrap_err();
            match err {
                Error::Io { source, .. } => {
                    assert_eq!(source.kind(), io::ErrorKind::Interrupted);
                    assert_eq!(source.to_string(), "original add failure");
                }
                Error::GitMissing
                | Error::NotARepository { .. }
                | Error::Exists { .. }
                | Error::Git { .. } => {
                    panic!("expected the original add failure, got {err:?}")
                }
            }
            assert!(!path.exists(), "rollback removed the added worktree");
            assert!(!branch_exists(home.path(), "fiber/cleanup"));
        },
    );
}
