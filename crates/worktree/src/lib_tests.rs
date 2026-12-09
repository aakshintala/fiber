//! Tests for the worktree crate: inspection and removal through `git`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use contract::ErrorCode;

use super::*;
use fakes::Deadline;
use fakes::clock::FakeClock;
use fakes::git::{branch_exists, git, repo};

/// Adds a worktree on a new branch `branch` at `name` under the repository.
fn add(repo: &Path, branch: &str, name: &str) -> PathBuf {
    let path = repo.join(name);
    git(
        repo,
        &["worktree", "add", "-b", branch, path.to_str().unwrap()],
    );
    path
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

/// The common directory of the repository: its `.git`.
fn common_dir(repo: &Path) -> PathBuf {
    repo.canonicalize().unwrap().join(".git")
}

#[test]
fn git_environment_cannot_redirect_inspection() {
    // The child re-runs this test with a hostile environment: the
    // builder must clear each variable, or inspection reads the other
    // repository instead.
    if let Ok(path) = std::env::var("FIBER_WORKTREE_ENV_CHILD") {
        let path = PathBuf::from(path);
        match inspect(&path) {
            Ok(Inspection::Worktree(inspected)) if inspected.uncommitted => {
                std::process::exit(0);
            }
            _ => {
                std::process::exit(1);
            }
        }
    }
    let home = repo("worktree-env");
    let path = add(home.path(), "fiber/x", "wt");
    let other = repo("worktree-env-other");
    let wrong_index = home.path().join("wrong-index");
    fs::write(&wrong_index, "not an index").unwrap();
    fs::write(path.join("file.txt"), "precious change").unwrap();
    let name = module_path!().split_once("::").unwrap().1;
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("{name}::git_environment_cannot_redirect_inspection"),
            "--nocapture",
            "--test-threads=1",
        ])
        .env("GIT_DIR", other.path().join(".git"))
        .env("GIT_WORK_TREE", other.path())
        .env("GIT_COMMON_DIR", other.path().join(".git"))
        .env("GIT_INDEX_FILE", &wrong_index)
        .env("FIBER_WORKTREE_ENV_CHILD", &path)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "inspection must see past the redirect");
}

#[test]
fn a_clean_merged_worktree_reports_nothing_to_lose() {
    let home = repo("worktree-clean");
    let path = add(home.path(), "fiber/x", "wt");
    let inspected = worktree_of(inspect(&path).unwrap());
    assert_eq!(inspected.branch, "fiber/x");
    assert_eq!(inspected.common_dir, common_dir(home.path()));
    assert!(!inspected.uncommitted);
    assert_eq!(inspected.unique_commits, 0);
}

#[test]
fn an_untracked_file_means_uncommitted() {
    let home = repo("worktree-untracked");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join("notes.txt"), "scratch").unwrap();
    let inspected = worktree_of(inspect(&path).unwrap());
    assert!(inspected.uncommitted);
    assert_eq!(inspected.unique_commits, 0);
}

#[test]
fn a_commit_only_on_the_branch_counts_as_unique() {
    let home = repo("worktree-unique");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join("more.txt"), "y").unwrap();
    git(&path, &["add", "."]);
    git(&path, &["commit", "--quiet", "-m", "second"]);
    let inspected = worktree_of(inspect(&path).unwrap());
    assert!(!inspected.uncommitted);
    assert_eq!(inspected.unique_commits, 1);
}

#[test]
fn the_same_commit_on_another_branch_counts_as_merged() {
    let home = repo("worktree-other-branch");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join("more.txt"), "y").unwrap();
    git(&path, &["add", "."]);
    git(&path, &["commit", "--quiet", "-m", "second"]);
    git(home.path(), &["branch", "other", "fiber/x"]);
    let inspected = worktree_of(inspect(&path).unwrap());
    assert_eq!(inspected.unique_commits, 0);
}

#[test]
fn the_same_commit_on_a_remote_counts_as_merged() {
    let home = repo("worktree-remote");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join("more.txt"), "y").unwrap();
    git(&path, &["add", "."]);
    git(&path, &["commit", "--quiet", "-m", "second"]);
    let sha = git(&path, &["rev-parse", "HEAD"]);
    git(home.path(), &["update-ref", "refs/remotes/o/x", &sha]);
    let inspected = worktree_of(inspect(&path).unwrap());
    assert_eq!(inspected.unique_commits, 0);
}

#[test]
fn an_ignored_only_worktree_is_clean_when_untracked_files_are_hidden() {
    let home = repo("worktree-ignored-hidden");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join(".gitignore"), "secret\n").unwrap();
    git(&path, &["add", ".gitignore"]);
    git(&path, &["commit", "--quiet", "-m", "ignore"]);
    fs::write(path.join("secret"), "precious").unwrap();
    git(&path, &["config", "status.showUntrackedFiles", "no"]);
    let inspected = worktree_of(inspect(&path).unwrap());
    assert!(
        !inspected.uncommitted,
        "an ignored-only worktree is clean: ignored files are not changes"
    );
}

#[test]
fn an_untracked_file_is_uncommitted_when_untracked_files_are_hidden() {
    let home = repo("worktree-untracked-hidden");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join("notes.txt"), "scratch").unwrap();
    git(&path, &["config", "status.showUntrackedFiles", "no"]);
    let inspected = worktree_of(inspect(&path).unwrap());
    assert!(
        inspected.uncommitted,
        "--untracked-files=all still reports an untracked file"
    );
}

#[test]
fn ignored_lists_a_directory_and_a_file() {
    let home = repo("worktree-ignored-list");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join(".gitignore"), "target/\n.env\n").unwrap();
    git(&path, &["add", ".gitignore"]);
    git(&path, &["commit", "--quiet", "-m", "ignore"]);
    fs::create_dir_all(path.join("target")).unwrap();
    fs::write(path.join("target/out.bin"), "build").unwrap();
    fs::write(path.join(".env"), "secret").unwrap();
    let mut entries = ignored(&path).unwrap();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(
        entries,
        vec![
            IgnoredEntry {
                path: PathBuf::from(".env"),
                is_dir: false,
            },
            IgnoredEntry {
                path: PathBuf::from("target"),
                is_dir: true,
            },
        ]
    );
}

#[test]
fn ignored_lists_only_the_ignored_entry_under_a_mixed_directory() {
    let home = repo("worktree-ignored-mixed");
    let path = add(home.path(), "fiber/x", "wt");
    fs::create_dir_all(path.join("sub")).unwrap();
    fs::write(path.join("sub/t"), "tracked").unwrap();
    fs::write(path.join(".gitignore"), "sub/build/\n").unwrap();
    git(&path, &["add", "."]);
    git(&path, &["commit", "--quiet", "-m", "mixed"]);
    fs::create_dir_all(path.join("sub/build")).unwrap();
    fs::write(path.join("sub/build/out.bin"), "build").unwrap();
    assert_eq!(
        ignored(&path).unwrap(),
        vec![IgnoredEntry {
            path: PathBuf::from("sub/build"),
            is_dir: true,
        }]
    );
}

#[test]
fn ignored_skips_untracked_files_that_are_not_ignored() {
    let home = repo("worktree-ignored-untracked");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join(".gitignore"), ".env\n").unwrap();
    git(&path, &["add", ".gitignore"]);
    git(&path, &["commit", "--quiet", "-m", "ignore"]);
    fs::write(path.join("notes.txt"), "scratch").unwrap();
    fs::write(path.join(".env"), "secret").unwrap();
    assert_eq!(
        ignored(&path).unwrap(),
        vec![IgnoredEntry {
            path: PathBuf::from(".env"),
            is_dir: false,
        }]
    );
}

#[test]
fn ignored_is_empty_when_nothing_is_ignored() {
    let home = repo("worktree-ignored-empty");
    let path = add(home.path(), "fiber/x", "wt");
    assert!(ignored(&path).unwrap().is_empty());
}

#[test]
fn show_untracked_files_no_changes_nothing_about_ignored() {
    let home = repo("worktree-ignored-showno");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join(".gitignore"), ".env\n").unwrap();
    git(&path, &["add", ".gitignore"]);
    git(&path, &["commit", "--quiet", "-m", "ignore"]);
    fs::write(path.join(".env"), "secret").unwrap();
    git(&path, &["config", "status.showUntrackedFiles", "no"]);
    assert_eq!(
        ignored(&path).unwrap(),
        vec![IgnoredEntry {
            path: PathBuf::from(".env"),
            is_dir: false,
        }]
    );
}

#[test]
fn ignored_keeps_a_newline_in_a_name_as_raw_bytes() {
    let home = repo("worktree-ignored-newline");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join(".gitignore"), "we*ird\n").unwrap();
    git(&path, &["add", ".gitignore"]);
    git(&path, &["commit", "--quiet", "-m", "ignore"]);
    fs::write(path.join("we\nird"), "secret").unwrap();
    assert_eq!(
        ignored(&path).unwrap(),
        vec![IgnoredEntry {
            path: PathBuf::from("we\nird"),
            is_dir: false,
        }]
    );
}

#[test]
fn a_corrupt_index_is_a_ls_files_error() {
    let home = repo("worktree-ignored-corrupt");
    let path = add(home.path(), "fiber/x", "wt");
    let admin = git(&path, &["rev-parse", "--absolute-git-dir"]);
    fs::write(Path::new(&admin).join("index"), "garbage").unwrap();
    match ignored(&path).unwrap_err() {
        Error::Git { command, .. } => assert_eq!(command, "ls-files"),
        Error::GitMissing
        | Error::Io { .. }
        | Error::NotARepository { .. }
        | Error::Exists { .. } => {
            panic!("expected a ls-files error")
        }
    }
}

/// How long the ignored-listing child may run before the test kills it and fails.
const CHILD_DEADLINE: Duration = Duration::from_secs(60);

#[test]
fn git_environment_cannot_redirect_the_ignored_listing() {
    if let Ok(path) = std::env::var("FIBER_WORKTREE_IGNORED_ENV_CHILD") {
        let path = PathBuf::from(path);
        match ignored(&path) {
            Ok(entries)
                if entries
                    == vec![IgnoredEntry {
                        path: PathBuf::from(".env"),
                        is_dir: false,
                    }] =>
            {
                std::process::exit(0);
            }
            _ => {
                std::process::exit(1);
            }
        }
    }
    let home = repo("worktree-ignored-env");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join(".gitignore"), ".env\n").unwrap();
    git(&path, &["add", ".gitignore"]);
    git(&path, &["commit", "--quiet", "-m", "ignore"]);
    fs::write(path.join(".env"), "secret").unwrap();
    let other = repo("worktree-ignored-env-other");
    let wrong_index = home.path().join("wrong-index");
    fs::write(&wrong_index, "not an index").unwrap();
    let name = module_path!().split_once("::").unwrap().1;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("{name}::git_environment_cannot_redirect_the_ignored_listing"),
            "--nocapture",
            "--test-threads=1",
        ])
        .env("GIT_DIR", other.path().join(".git"))
        .env("GIT_WORK_TREE", other.path())
        .env("GIT_COMMON_DIR", other.path().join(".git"))
        .env("GIT_INDEX_FILE", &wrong_index)
        .env("FIBER_WORKTREE_IGNORED_ENV_CHILD", &path)
        .stdin(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || tx.send(child.wait().unwrap()));
    let Ok(status) = Deadline::after(CHILD_DEADLINE).recv(&rx) else {
        fakes::kill_pid(pid, "KILL").unwrap();
        panic!("waited {CHILD_DEADLINE:?} for the ignored-listing child to exit");
    };
    assert!(status.success(), "the listing must see past the redirect");
}

#[test]
fn fsmonitor_cannot_hide_a_modified_tracked_file() {
    let home = repo("worktree-fsmonitor");
    let path = add(home.path(), "fiber/x", "wt");
    let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/test-hooks");
    let fsmonitor = hooks.join("fsmonitor-empty");
    git(
        &path,
        &["config", "core.fsmonitor", fsmonitor.to_str().unwrap()],
    );
    let _ = git(&path, &["status", "--porcelain"]);
    fs::write(path.join("file.txt"), "precious change").unwrap();
    assert!(
        git(&path, &["status", "--porcelain"]).is_empty(),
        "the configured fsmonitor reproduces the hidden modification"
    );
    let inspected = worktree_of(inspect(&path).unwrap());
    assert!(inspected.uncommitted);
}

#[test]
fn ignored_submodule_changes_cannot_be_hidden() {
    let home = repo("worktree-submodule-parent");
    let submodule = repo("worktree-submodule-source");
    git(
        home.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            submodule.path().to_str().unwrap(),
            "dep",
        ],
    );
    git(home.path(), &["add", "dep"]);
    git(home.path(), &["commit", "--quiet", "-m", "submodule"]);
    let path = add(home.path(), "fiber/x", "wt");
    git(
        &path,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--quiet",
        ],
    );
    git(&path, &["config", "submodule.dep.ignore", "all"]);
    fs::write(path.join("dep/file.txt"), "precious change").unwrap();
    assert!(
        git(&path, &["status", "--porcelain"]).is_empty(),
        "submodule.ignore=all hides the modified submodule"
    );
    let inspected = worktree_of(inspect(&path).unwrap());
    assert!(inspected.uncommitted);
}

#[test]
fn a_detached_head_is_detached() {
    let home = repo("worktree-detached");
    let path = home.path().join("wt");
    git(
        home.path(),
        &["worktree", "add", "--detach", path.to_str().unwrap()],
    );
    match inspect(&path).unwrap() {
        Inspection::Detached => {}
        Inspection::Worktree(_) | Inspection::NotAWorktree => {
            panic!("expected detached, inspected {path:?}")
        }
    }
}

#[test]
fn a_plain_directory_is_not_a_worktree_without_running_git() {
    // `fiber-no-such-git` cannot be spawned, so reaching this result proves
    // no `git` command ran.
    let home = fakes::TempDir::new("worktree-plain");
    let outside = home.path().join("plain");
    fs::create_dir(&outside).unwrap();
    match inspect_with("fiber-no-such-git", &outside).unwrap() {
        Inspection::NotAWorktree => {}
        Inspection::Worktree(_) | Inspection::Detached => panic!("plain outside is a worktree"),
    }
    let holder = repo("worktree-plain-inside");
    let inside = holder.path().join("sub");
    fs::create_dir(&inside).unwrap();
    match inspect_with("fiber-no-such-git", &inside).unwrap() {
        Inspection::NotAWorktree => {}
        Inspection::Worktree(_) | Inspection::Detached => panic!("plain inside is a worktree"),
    }
}

#[test]
fn a_main_worktree_is_not_a_worktree() {
    let home = repo("worktree-main");
    match inspect(home.path()).unwrap() {
        Inspection::NotAWorktree => {}
        Inspection::Worktree(_) | Inspection::Detached => panic!("main is a worktree"),
    }
}

#[test]
fn a_foreign_gitdir_is_never_removed() {
    // A `.git` file pointing at another repository is not one of the
    // worktree's own, but git still reads it, so `inspect` reports a
    // worktree. Removal is still safe: git refuses a path that is not a
    // registered worktree, with `--force` too.
    let holder = repo("worktree-foreign");
    let elsewhere = fakes::TempDir::new("worktree-foreign-dir");
    let path = elsewhere.path().join("wt");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("precious.txt"), "precious").unwrap();
    let gitdir = holder.path().join(".git");
    fs::write(path.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
    let inspected = worktree_of(inspect(&path).unwrap());
    assert!(remove(&path, &inspected, false).is_err());
    assert!(remove(&path, &inspected, true).is_err());
    assert_eq!(
        fs::read_to_string(path.join("precious.txt")).unwrap(),
        "precious"
    );
}

#[test]
fn an_unreadable_worktree_is_an_io_error() {
    let home = fakes::TempDir::new("worktree-unreadable");
    let path = home.path().join("wt");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join(".git"), "gitdir: /nonexistent-admin-dir/x\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let err = inspect(&path).unwrap_err();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(err, Error::Io { .. }), "{err}");
    assert_eq!(err.code(), ErrorCode::IoFailed);
}

#[test]
fn a_git_that_cannot_execute_is_an_io_error() {
    let home = repo("worktree-noexec");
    let path = add(home.path(), "fiber/x", "wt");
    let program = home.path().to_str().unwrap();
    let err = inspect_with(program, &path).unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err}");
    assert_eq!(err.code(), ErrorCode::IoFailed);
}

#[test]
fn broken_metadata_is_a_git_error() {
    let home = fakes::TempDir::new("worktree-broken");
    let path = home.path().join("wt");
    fs::create_dir(&path).unwrap();
    fs::write(path.join(".git"), "gitdir: /nonexistent-admin-dir/x\n").unwrap();
    let err = inspect(&path).unwrap_err();
    assert!(matches!(err, Error::Git { .. }), "{err}");
    assert_eq!(err.code(), ErrorCode::IoFailed);
}

#[test]
fn a_corrupt_index_is_a_git_error() {
    let home = repo("worktree-corrupt");
    let path = add(home.path(), "fiber/x", "wt");
    let admin = git(&path, &["rev-parse", "--absolute-git-dir"]);
    fs::write(Path::new(&admin).join("index"), "garbage").unwrap();
    let err = inspect(&path).unwrap_err();
    assert!(matches!(err, Error::Git { .. }), "{err}");
    assert_eq!(err.code(), ErrorCode::IoFailed);
}

#[test]
fn a_missing_git_is_git_missing() {
    let home = repo("worktree-no-git");
    let path = add(home.path(), "fiber/x", "wt");
    let err = inspect_with("fiber-no-such-git", &path).unwrap_err();
    assert!(matches!(err, Error::GitMissing), "{err}");
    assert_eq!(err.code(), ErrorCode::Usage);
    assert!(err.to_string().contains("git is not installed"), "{err}");
}

#[test]
fn a_clean_remove_takes_the_worktree_and_its_branch() {
    let home = repo("worktree-remove-clean");
    let path = add(home.path(), "fiber/x", "wt");
    let inspected = worktree_of(inspect(&path).unwrap());
    match remove(&path, &inspected, false).unwrap() {
        Removed::Whole => {}
        Removed::BranchKept(_) => panic!("branch kept"),
    }
    assert!(!path.exists());
    assert!(!branch_exists(home.path(), "fiber/x"));
}

#[test]
fn a_dirty_remove_without_force_keeps_both() {
    let home = repo("worktree-remove-dirty");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join("notes.txt"), "scratch").unwrap();
    let inspected = worktree_of(inspect(&path).unwrap());
    assert!(inspected.uncommitted);
    assert!(remove(&path, &inspected, false).is_err());
    assert!(path.is_dir());
    assert!(branch_exists(home.path(), "fiber/x"));
}

#[test]
fn a_dirty_remove_with_force_takes_both() {
    let home = repo("worktree-remove-force");
    let path = add(home.path(), "fiber/x", "wt");
    fs::write(path.join("notes.txt"), "scratch").unwrap();
    let inspected = worktree_of(inspect(&path).unwrap());
    match remove(&path, &inspected, true).unwrap() {
        Removed::Whole => {}
        Removed::BranchKept(_) => panic!("branch kept"),
    }
    assert!(!path.exists());
    assert!(!branch_exists(home.path(), "fiber/x"));
}

#[test]
fn a_branch_checked_out_elsewhere_is_kept() {
    let home = repo("worktree-remove-kept");
    let path = home.path().join("wt");
    git(
        home.path(),
        &["worktree", "add", "--detach", path.to_str().unwrap()],
    );
    // `main` is checked out in the main worktree, so `branch -D` refuses
    // it after the detached worktree is gone.
    let inspected = Inspected {
        branch: "main".to_owned(),
        common_dir: common_dir(home.path()),
        uncommitted: false,
        unique_commits: 0,
    };
    let kept = match remove(&path, &inspected, false).unwrap() {
        Removed::BranchKept(err) => err,
        Removed::Whole => panic!("branch gone"),
    };
    assert_eq!(kept.code(), ErrorCode::IoFailed);
    assert!(!path.exists());
    assert!(branch_exists(home.path(), "main"));
}

#[test]
fn each_error_maps_to_its_code() {
    assert_eq!(Error::GitMissing.code(), ErrorCode::Usage);
    assert_eq!(
        Error::Git {
            path: PathBuf::from("/w"),
            command: "status".to_owned(),
            stderr: "fatal: x".to_owned(),
        }
        .code(),
        ErrorCode::IoFailed
    );
    assert_eq!(
        Error::Io {
            path: PathBuf::from("/w"),
            source: std::io::Error::other("boom"),
        }
        .code(),
        ErrorCode::IoFailed
    );
}

/// A repository with two independent roots joined by a merge.
fn two_root_repo(prefix: &str) -> fakes::TempDir {
    let home = repo(prefix);
    git(home.path(), &["checkout", "--quiet", "--orphan", "other"]);
    fs::write(home.path().join("other.txt"), "other").unwrap();
    git(home.path(), &["add", "."]);
    git(home.path(), &["commit", "--quiet", "-m", "other"]);
    git(home.path(), &["checkout", "--quiet", "main"]);
    git(
        home.path(),
        &[
            "merge",
            "--quiet",
            "--allow-unrelated-histories",
            "other",
            "-m",
            "merge",
        ],
    );
    home
}

#[test]
fn root_commits_are_sorted_lowercase_full_hex_and_unique() {
    let home = two_root_repo("worktree-roots-sorted");
    let roots = root_commits(home.path()).expect("two reachable roots");
    let mut expected: Vec<_> = git(home.path(), &["rev-list", "--max-parents=0", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    expected.sort();
    expected.dedup();
    assert_eq!(roots, expected);
    assert_eq!(roots.len(), 2);
    for root in &roots {
        assert!(!root.is_empty(), "root ids are full object ids");
        assert!(root.chars().all(|c| c.is_ascii_hexdigit()), "{root}");
        assert_eq!(root.to_lowercase(), *root, "{root}");
    }
}

#[test]
fn root_commits_skips_plain_empty_and_shallow_workspaces() {
    let plain_parent = fakes::TempDir::new("worktree-roots-plain");
    let plain = plain_parent.path().join("workspace");
    fs::create_dir(&plain).unwrap();
    assert_eq!(root_commits(&plain), None);

    let empty = fakes::TempDir::new("worktree-roots-empty");
    git(empty.path(), &["init", "--quiet"]);
    assert_eq!(root_commits(empty.path()), None);

    let source = repo("worktree-roots-shallow-source");
    let shallow_parent = fakes::TempDir::new("worktree-roots-shallow");
    let shallow = shallow_parent.path().join("clone");
    let source_url = format!("file://{}", source.path().display());
    let status = Command::new("git")
        .args([
            "-c",
            "protocol.file.allow=always",
            "clone",
            "--quiet",
            "--depth",
            "1",
        ])
        .arg(source_url)
        .arg(&shallow)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "the shallow clone is created");
    assert_eq!(
        git(&shallow, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    assert_eq!(root_commits(&shallow), None);
}

#[test]
fn root_commits_cancelled_returns_roots_only_before_cancellation() {
    let home = repo("worktree-roots-cancelled");
    let roots = root_commits(home.path()).expect("fixture has a root");
    assert!(!roots.is_empty());
    let cancel = std::sync::atomic::AtomicBool::new(false);
    assert_eq!(root_commits_cancelled(home.path(), &cancel), Some(roots));
    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(root_commits_cancelled(home.path(), &cancel), None);
}

#[test]
fn check_identity_accepts_a_later_shared_root_not_only_the_first() {
    let source = two_root_repo("worktree-identity-two-roots");
    let roots = root_commits(source.path()).expect("two roots");
    let shared_later = roots.last().expect("sorted roots have a last entry");
    git(
        source.path(),
        &["branch", "identity-target", shared_later.as_str()],
    );
    let clone_parent = fakes::TempDir::new("worktree-identity-later-root");
    let clone = clone_parent.path().join("clone");
    let status = Command::new("git")
        .args([
            "clone",
            "--quiet",
            "--no-local",
            "--single-branch",
            "--branch",
            "identity-target",
        ])
        .arg(source.path())
        .arg(&clone)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "the one-root clone is created");
    assert_eq!(root_commits(&clone), Some(vec![shared_later.clone()]));
    assert_ne!(
        root_commits(&clone).as_deref(),
        Some(std::slice::from_ref(&roots[0]))
    );
    check_identity(&clone, &roots).expect("the later shared root is sufficient");
}

#[test]
fn check_identity_refuses_no_common_roots_and_a_non_git_directory() {
    let recorded = root_commits(repo("worktree-identity-recorded").path()).expect("recorded roots");
    let other = fakes::TempDir::new("worktree-identity-other");
    git(other.path(), &["init", "--quiet"]);
    fs::write(other.path().join("other.txt"), "a different root").unwrap();
    git(other.path(), &["add", "."]);
    git(other.path(), &["commit", "--quiet", "-m", "different root"]);
    let error = check_identity(other.path(), &recorded).expect_err("no common roots");
    assert!(
        matches!(error, IdentityError::DifferentRepository { .. }),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        format!(
            "{} now holds a different repository",
            other.path().display()
        )
    );

    let plain_parent = fakes::TempDir::new("worktree-identity-not-git");
    let plain = plain_parent.path().join("workspace");
    fs::create_dir(&plain).unwrap();
    let error = check_identity(&plain, &recorded).expect_err("not a repository");
    assert!(
        matches!(error, IdentityError::DifferentRepository { .. }),
        "{error}"
    );
}

#[test]
fn check_identity_with_no_recorded_roots_does_not_run_git() {
    let plain = fakes::TempDir::new("worktree-identity-empty-record");
    check_identity_with(
        "fiber-no-such-git",
        &support::clock::System,
        Duration::from_secs(1),
        plain.path(),
        &[],
    )
    .expect("legacy sessions skip the check");
}

#[test]
fn check_identity_reports_a_stalled_git_as_timed_out() {
    let home = repo("worktree-identity-timeout");
    let roots = root_commits(home.path()).expect("fixture roots");
    let fake_git = fakes::TempDir::new("worktree-identity-timeout-git");
    let program = fake_git.path().join("git");
    fs::write(&program, "#!/bin/sh\nexec sleep 30\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();

    let clock = FakeClock::new();
    let error = check_identity_with(
        program.to_str().unwrap(),
        &*clock,
        Duration::from_secs(1),
        home.path(),
        &roots,
    )
    .expect_err("a stalled identity check reaches its injected-clock deadline");
    match error {
        IdentityError::Failed(Error::Git {
            command, stderr, ..
        }) => {
            assert_eq!(command, "cat-file --batch-check");
            assert_eq!(stderr, "git command did not finish before its bound");
        }
        IdentityError::DifferentRepository { path } => {
            panic!("a stalled git is a different repository, not {path:?}");
        }
        IdentityError::Failed(error) => panic!("a stalled git failed unexpectedly: {error:?}"),
    }
}

#[test]
fn root_commits_skips_a_stalled_git_at_its_injected_deadline() {
    let home = repo("worktree-roots-timeout");
    let fake_git = fakes::TempDir::new("worktree-roots-timeout-git");
    let program = fake_git.path().join("git");
    fs::write(&program, "#!/bin/sh\nexec sleep 30\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();

    let clock = FakeClock::new();
    assert_eq!(
        root_commits_with(
            program.to_str().unwrap(),
            &*clock,
            Duration::from_secs(1),
            home.path(),
        ),
        None,
        "a root read past its bound records no identity"
    );
}

#[test]
fn root_commits_rejects_a_failed_rev_list_even_when_it_prints_roots() {
    let home = fakes::TempDir::new("worktree-roots-failed-output");
    let fake_git = fakes::TempDir::new("worktree-roots-failed-output-git");
    let program = fake_git.path().join("git");
    fs::write(
        &program,
        "#!/bin/sh\nfor arg in \"$@\"; do if [ \"$arg\" = \"rev-list\" ]; then echo abcdef1234567890abcdef1234567890abcdef12; exit 1; fi; done\necho false\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();

    // The process clock, as in production: a fake clock advances past the
    // bound while polling a child that exits at once, so the read would
    // time out instead of reporting the failure.
    assert_eq!(
        root_commits_with(
            program.to_str().unwrap(),
            &support::clock::System,
            WORKSPACE_IDENTITY_BOUND,
            home.path(),
        ),
        None,
        "a failed root read records no identity even when it prints output"
    );
}

#[test]
fn stop_identity_child_kills_and_reaps_a_running_child() {
    use std::process::Stdio;

    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(
        child.try_wait().unwrap().is_none(),
        "the sleep child is running before the stop"
    );
    stop_identity_child(&mut child);
    assert!(
        child.try_wait().unwrap().is_some(),
        "the stopped child is reaped"
    );
}

#[allow(
    clippy::disallowed_methods,
    reason = "the test observes process time where a fake clock passes vacuously: it ends on the stopped child, and the bound only names the prompt-kill edge"
)]
#[test]
fn stop_identity_child_kills_promptly_and_leaves_no_zombie() {
    use std::process::Stdio;

    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(
        child.try_wait().unwrap().is_none(),
        "the sleep child is running before the stop"
    );
    // A fake clock cannot move a real child, so the suite observes the
    // process clock: the stop ends on the reaped child, never on a wait.
    let started = std::time::Instant::now();
    stop_identity_child(&mut child);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "the stop kills at once instead of waiting out the 30 s sleep: {elapsed:?}"
    );
    // `kill -0` names a zombie as living: only a reaped child is gone. The
    // check reads the pid without touching the child, so it cannot reap
    // what the stop left behind.
    assert!(
        process_exited(child.id()),
        "the stopped child is reaped, not left as a zombie"
    );
}

/// Whether the process is gone: `kill -0` succeeds for a zombie, so only a
/// reaped child reports as gone.
fn process_exited(pid: u32) -> bool {
    use std::process::Stdio;

    !Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("the test environment has kill")
        .success()
}

/// A `git` stand-in that answers every command from the real Git except the
/// roots scan, which records the hung child's pid and stalls: the recorded
/// pid proves the read reached the scan, and the stall lets the test cancel
/// it there. When `record_all` holds, every invocation records its pid, so
/// the test observes even the first spawn.
fn hanging_roots_git(dir: &fakes::TempDir, pid_file: &Path, record_all: bool) -> PathBuf {
    let program = dir.path().join("git");
    let pid = pid_file
        .to_str()
        .expect("the pid file path is UTF-8")
        .replace('\'', "'\\''");
    let record = format!("printf '%s\\n' \"$$\" > '{pid}'\n");
    let record_all = if record_all { record.as_str() } else { "" };
    fs::write(
        &program,
        format!(
            "#!/bin/sh\n{record_all}for arg in \"$@\"; do\n  if [ \"$arg\" = \"rev-list\" ]; then\n    printf '%s\\n' \"$$\" > '{pid}'\n    exec sleep 30\n  fi\ndone\nexec git \"$@\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    program
}

/// Spins until the roots scan records its hung child: the recorded pid is
/// the signal the scan started, so the test ends on it, never on a clock.
/// The cap only fails a runaway scan instead of hanging on it.
fn await_roots_scan(pid_file: &Path) {
    for _ in 0..10_000_000 {
        if let Ok(pid) = fs::read_to_string(pid_file)
            && !pid.trim().is_empty()
        {
            return;
        }
        std::thread::yield_now();
    }
    panic!("the roots scan never recorded its child");
}

#[allow(
    clippy::disallowed_methods,
    reason = "the test observes process time where a fake clock passes vacuously: it ends on the cancelled read's return, and the bound only names the prompt-cancel edge"
)]
#[test]
fn root_commits_cancelled_mid_run_kills_its_git_and_reaps_it() {
    let home = repo("worktree-roots-cancel-mid-run");
    let scratch = fakes::TempDir::new("worktree-roots-cancel-mid-run-git");
    let pid_file = scratch.path().join("roots.pid");
    let program = hanging_roots_git(&scratch, &pid_file, false);
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let thread_cancel = std::sync::Arc::clone(&cancel);
    let pid_path = pid_file.clone();
    let setter = thread::spawn(move || {
        await_roots_scan(&pid_path);
        thread_cancel.store(true, Ordering::SeqCst);
    });
    // A fake clock advances past the bound while polling a child that only
    // the cancel stops, so the read would time out instead of cancelling:
    // the process clock keeps the cancel as the only way out.
    let started = std::time::Instant::now();
    let roots = root_commits_with_cancel(
        program.to_str().expect("the stand-in path is UTF-8"),
        &support::clock::System,
        WORKSPACE_IDENTITY_BOUND,
        home.path(),
        &cancel,
    );
    let elapsed = started.elapsed();
    setter.join().unwrap();
    assert_eq!(roots, None, "cancelling the roots scan records no roots");
    assert!(
        elapsed < WORKSPACE_IDENTITY_BOUND,
        "the cancel stops the scan instead of waiting out its bound: {elapsed:?}"
    );
    let pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .expect("the scan records its child's pid");
    assert!(
        process_exited(pid),
        "the cancelled scan reaps its git child"
    );
}

#[test]
fn root_commits_cancelled_before_start_spawns_no_git() {
    let home = repo("worktree-roots-cancel-before-start");
    let scratch = fakes::TempDir::new("worktree-roots-cancel-before-start-git");
    let pid_file = scratch.path().join("roots.pid");
    let program = hanging_roots_git(&scratch, &pid_file, true);
    let cancel = AtomicBool::new(true);
    assert_eq!(
        root_commits_with_cancel(
            program.to_str().expect("the stand-in path is UTF-8"),
            &support::clock::System,
            WORKSPACE_IDENTITY_BOUND,
            home.path(),
            &cancel,
        ),
        None,
        "a scan cancelled before starting records no roots"
    );
    assert!(
        !pid_file.exists(),
        "a scan cancelled before starting spawns no git child"
    );
}
