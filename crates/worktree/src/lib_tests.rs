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

/// A repository with two roots: an orphan branch merged with
/// `--allow-unrelated-histories`, so the merge's history starts twice.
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
fn normalize_roots_sorts_lowercases_dedups_and_drops_blanks() {
    assert_eq!(normalize_roots(Vec::<&str>::new()), Vec::<String>::new());
    assert_eq!(
        normalize_roots(["a", "b"]),
        vec!["a".to_owned(), "b".to_owned()]
    );
    assert_eq!(
        normalize_roots(["b", "A", "b", "", "a"]),
        vec!["a".to_owned(), "b".to_owned()]
    );
}

#[test]
fn batch_output_passes_on_any_commit_line() {
    assert!(batch_output_has_commit(["abc commit 123", "def missing"]));
    assert!(batch_output_has_commit(["def missing", "abc commit 123"]));
    assert!(!batch_output_has_commit(["abc missing", "def missing"]));
    assert!(!batch_output_has_commit(Vec::<&str>::new()));
    assert!(!batch_output_has_commit(["abc blob 12"]));
    assert!(!batch_output_has_commit(["garbage"]));
}

#[test]
fn root_commits_lists_sorted_lowercase_full_hex_roots() {
    let home = two_root_repo("worktree-roots-sorted");
    let roots = root_commits(home.path()).expect("two roots");
    assert_eq!(roots.len(), 2);
    let mut sorted = roots.clone();
    sorted.sort();
    assert_eq!(roots, sorted, "roots are sorted ascending");
    for root in &roots {
        assert_eq!(root.len(), 40, "full hex: {root}");
        assert!(root.chars().all(|c| c.is_ascii_hexdigit()), "hex: {root}");
        assert_eq!(&root.to_lowercase(), root, "lowercase: {root}");
    }
    assert_ne!(roots[0], roots[1]);
}

#[test]
fn root_commits_is_none_for_a_plain_directory_an_empty_repo_and_a_shallow_clone() {
    let plain_parent = fakes::TempDir::new("worktree-roots-plain");
    let plain = plain_parent.path().join("ws");
    fs::create_dir(&plain).unwrap();
    assert!(
        root_commits(&plain).is_none(),
        "a plain directory has no roots"
    );

    let empty = fakes::TempDir::new("worktree-roots-empty");
    git(empty.path(), &["init", "--quiet"]);
    assert!(
        root_commits(empty.path()).is_none(),
        "a repository with no commits has no roots"
    );

    let src = repo("worktree-roots-shallow-src");
    let dst_parent = fakes::TempDir::new("worktree-roots-shallow");
    let dst = dst_parent.path().join("dst");
    // A local path clone ignores `--depth`: the `file://` form keeps it.
    let src_url = format!("file://{}", src.path().display());
    let status = Command::new("git")
        .args([
            "-c",
            "protocol.file.allow=always",
            "clone",
            "--quiet",
            "--depth",
            "1",
        ])
        .arg(&src_url)
        .arg(&dst)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "the shallow fixture clones");
    assert_eq!(
        git(&dst, &["rev-parse", "--is-shallow-repository"]),
        "true",
        "the fixture is actually shallow"
    );
    assert!(
        root_commits(&dst).is_none(),
        "a shallow repository is skipped"
    );
}

#[test]
fn root_commits_skips_a_hanging_git_past_its_deadline() {
    let home = repo("worktree-roots-hang");
    let dir = fakes::TempDir::new("worktree-roots-hang-git");
    let script = dir.path().join("git");
    fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        root_commits_with(
            script.to_str().unwrap(),
            &support::clock::System,
            Duration::from_millis(200),
            home.path(),
        )
        .is_none(),
        "a read past its deadline writes nothing"
    );
}

/// A fake `git` that stalls past any test deadline: it writes its pid to
/// `pid_file`, moves into the probed directory (as `git -C` does, so a live
/// child pins it), and sleeps. `exec` keeps the pid, so killing the child
/// leaves no orphan behind. The directory is the one following `-C`, after
/// the `-c` flags the git command builder prepends.
fn stall_script(dir: &Path, pid_file: &Path) -> PathBuf {
    let script = dir.join("git");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > \"{}\"\ndir=\"\"\nprev=\"\"\nfor arg in \"$@\"; do\nif [ \"$prev\" = \"-C\" ]; then dir=\"$arg\"; fi\nprev=\"$arg\"\ndone\ncd \"$dir\" || exit 1\nexec sleep 30\n",
            pid_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// The pid the stalled fake git wrote on start: polled, since the spawn
/// races the test. Panics past ten seconds, which never happens: the write
/// is the script's first line.
fn stalled_pid(pid_file: &Path) -> u32 {
    let clock = &support::clock::System;
    let started = clock.now();
    loop {
        if let Ok(text) = fs::read_to_string(pid_file)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            return pid;
        }
        assert!(
            clock.now().saturating_duration_since(started) < Duration::from_secs(10),
            "the stalled git started"
        );
        clock.sleep(Duration::from_millis(10));
    }
}

#[test]
fn cancellable_identity_skips_a_hanging_git_past_its_deadline() {
    let home = repo("worktree-identity-cancel-deadline");
    let dir = fakes::TempDir::new("worktree-identity-cancel-deadline-git");
    let pid_file = dir.path().join("git.pid");
    let script = stall_script(dir.path(), &pid_file);
    let clock = &support::clock::System;
    let started = clock.now();
    assert!(
        root_commits_with_cancel(
            script.to_str().unwrap(),
            &support::clock::System,
            Duration::from_secs(2),
            home.path(),
            &AtomicBool::new(false),
        )
        .is_none(),
        "a read past its deadline writes nothing"
    );
    // The deadline, not an instant return, decided: a flipped bound check
    // answers at once.
    assert!(
        clock.now().saturating_duration_since(started) >= Duration::from_secs(1),
        "the read waited out its deadline"
    );
    assert!(
        !support::group::pid_alive(stalled_pid(&pid_file)),
        "no child is left"
    );
}

#[test]
fn cancelled_identity_with_a_set_flag_reads_nothing() {
    let home = repo("worktree-identity-cancelled");
    assert!(
        !root_commits(home.path()).expect("roots").is_empty(),
        "the fixture has roots to skip"
    );
    assert!(
        root_commits_with_cancel(
            "git",
            &support::clock::System,
            WORKSPACE_IDENTITY_BOUND,
            home.path(),
            &AtomicBool::new(true),
        )
        .is_none(),
        "a set flag reads nothing, without spawning git"
    );
}

#[test]
fn cancelled_identity_kills_a_stalled_git_and_joins_promptly() {
    let home = fakes::TempDir::new("worktree-identity-cancel");
    let dir = fakes::TempDir::new("worktree-identity-cancel-git");
    let pid_file = dir.path().join("git.pid");
    let script = stall_script(dir.path(), &pid_file);
    let script = script.to_str().unwrap().to_owned();
    let bound = Duration::from_secs(2);
    let cancel = AtomicBool::new(false);
    let clock = &support::clock::System;
    let started = clock.now();
    let roots = thread::scope(|scope| {
        let worker = scope.spawn(|| {
            root_commits_with_cancel(
                &script,
                &support::clock::System,
                bound,
                home.path(),
                &cancel,
            )
        });
        // The pid file is the pause point: the fake git started its stall,
        // so the cancel below lands mid-read rather than before the spawn.
        let pid = stalled_pid(&pid_file);
        assert!(
            support::group::pid_alive(pid),
            "the read was still running at cancel"
        );
        cancel.store(true, Ordering::SeqCst);
        let roots = match worker.join() {
            Ok(roots) => roots,
            Err(_) => panic!("the worker joins"),
        };
        assert!(!support::group::pid_alive(pid), "no child is left");
        roots
    });
    assert!(roots.is_none(), "a cancelled read writes nothing");
    // Prompt means far inside the bound: without the kill the join waits
    // the whole two seconds out.
    assert!(
        clock.now().saturating_duration_since(started) < Duration::from_secs(1),
        "the join is prompt, not the bound"
    );
    fs::remove_dir_all(home.path()).unwrap();
    assert!(!home.path().exists(), "the worktree is removed");
}

#[test]
fn check_identity_times_out_as_a_failed_command_not_an_io_error() {
    let home = repo("worktree-identity-timeout");
    let roots = root_commits(home.path()).expect("roots");
    let dir = fakes::TempDir::new("worktree-identity-timeout-git");
    let pid_file = dir.path().join("git.pid");
    let script = stall_script(dir.path(), &pid_file);
    match check_identity_with(
        script.to_str().unwrap(),
        &support::clock::System,
        Duration::from_millis(200),
        home.path(),
        &roots,
    )
    .expect_err("a stalled git fails the check")
    {
        IdentityError::Failed(Error::Git {
            path,
            command,
            stderr,
        }) => {
            assert_eq!(path, home.path());
            assert_eq!(command, "cat-file --batch-check");
            assert!(!stderr.is_empty(), "the timeout names the failed command");
        }
        IdentityError::Failed(other) => {
            panic!("a timeout is a failed command, not {other:?}")
        }
        IdentityError::DifferentRepository { .. } => {
            panic!("a timeout is a failed command, not a different repository")
        }
    }
}

#[test]
fn check_identity_passes_when_any_recorded_root_is_present() {
    let home = two_root_repo("worktree-identity-any");
    let roots = root_commits(home.path()).expect("two roots");
    assert_eq!(roots.len(), 2);
    let fake = "f".repeat(40);
    check_identity(home.path(), &roots).expect("all recorded roots present");
    check_identity(home.path(), &[roots[0].clone(), fake.clone()])
        .expect("the first recorded root present");
    check_identity(home.path(), &[fake.clone(), roots[1].clone()])
        .expect("the last recorded root present");
}

#[test]
fn check_identity_refuses_a_different_repository() {
    let home = repo("worktree-identity-same");
    let roots = root_commits(home.path()).expect("roots");
    let other_parent = fakes::TempDir::new("worktree-identity-other");
    git(other_parent.path(), &["init", "--quiet"]);
    fs::write(other_parent.path().join("file.txt"), "different").unwrap();
    git(other_parent.path(), &["add", "."]);
    git(other_parent.path(), &["commit", "--quiet", "-m", "first"]);
    let other_roots = root_commits(other_parent.path()).expect("other roots");
    assert_ne!(other_roots, roots, "the fixture holds different roots");
    match check_identity(other_parent.path(), &roots).expect_err("no common roots") {
        IdentityError::DifferentRepository { path } => {
            assert_eq!(path, other_parent.path());
        }
        IdentityError::Failed(error) => {
            panic!("expected DifferentRepository, found {error:?}")
        }
    }
}

#[test]
fn check_identity_refuses_a_path_that_is_no_longer_a_git_repository() {
    let home = repo("worktree-identity-was-git");
    let roots = root_commits(home.path()).expect("roots");
    let plain_parent = fakes::TempDir::new("worktree-identity-plain");
    let workspace = plain_parent.path().join("ws");
    fs::create_dir(&workspace).unwrap();
    match check_identity(&workspace, &roots).expect_err("no git repository") {
        IdentityError::DifferentRepository { path } => assert_eq!(path, workspace),
        IdentityError::Failed(error) => {
            panic!("expected DifferentRepository, found {error:?}")
        }
    }
}

#[test]
fn check_identity_passes_without_running_git_when_nothing_is_recorded() {
    let plain = fakes::TempDir::new("worktree-identity-unrecorded");
    check_identity_with(
        "fiber-no-such-git",
        &support::clock::System,
        WORKSPACE_IDENTITY_BOUND,
        plain.path(),
        &[],
    )
    .expect("an empty record skips the check");
}

#[test]
fn check_identity_without_git_is_a_failed_git_missing() {
    let home = repo("worktree-identity-no-git");
    let roots = root_commits(home.path()).expect("roots");
    match check_identity_with(
        "fiber-no-such-git",
        &support::clock::System,
        WORKSPACE_IDENTITY_BOUND,
        home.path(),
        &roots,
    )
    .expect_err("git is missing")
    {
        IdentityError::Failed(error) => {
            assert!(matches!(error, Error::GitMissing), "{error:?}");
            assert_eq!(error.code(), ErrorCode::Usage);
        }
        IdentityError::DifferentRepository { .. } => {
            panic!("expected a git-missing failure")
        }
    }
}

#[test]
fn check_identity_passes_for_a_fresh_clone_with_the_same_roots() {
    let src = two_root_repo("worktree-identity-clone-src");
    let roots = root_commits(src.path()).expect("roots");
    let dst_parent = fakes::TempDir::new("worktree-identity-clone");
    let dst = dst_parent.path().join("dst");
    let status = Command::new("git")
        .args(["-c", "protocol.file.allow=always", "clone", "--quiet"])
        .arg(src.path())
        .arg(&dst)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "the clone fixture clones");
    assert_eq!(root_commits(&dst).expect("clone roots"), roots);
    check_identity(&dst, &roots).expect("a fresh clone agrees");
}

#[test]
fn check_identity_passes_inside_a_linked_worktree_of_the_same_project() {
    let home = repo("worktree-identity-linked");
    let roots = root_commits(home.path()).expect("roots");
    let path = add(home.path(), "fiber/x", "wt");
    check_identity(&path, &roots).expect("a linked worktree shares its project roots");
}

#[test]
fn identity_errors_carry_their_codes_and_message() {
    let refused = IdentityError::DifferentRepository {
        path: PathBuf::from("/w"),
    };
    assert_eq!(refused.code(), ErrorCode::IoFailed);
    assert_eq!(refused.to_string(), "/w now holds a different repository");
    let failed = IdentityError::Failed(Error::GitMissing);
    assert_eq!(failed.code(), ErrorCode::Usage);
}
