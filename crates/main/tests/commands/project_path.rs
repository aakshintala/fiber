//! The project's identity path on `session_status`, read back from each
//! session's `recent.jsonl` row (`docs/state.md`, "Projects").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::path::{Path, PathBuf};

use fakes::ProviderServer;
use fakes::git::git;
use serde_json::Value;
use support::hello_item_done as hello;
use support::*;

/// Runs one `fiber ask` in `launch` and gives its `status.project_path`,
/// absent or not, and workspace from `recent.jsonl`.
fn recorded(setup: &Setup, launch: &Path, flags: &[&str]) -> (Option<PathBuf>, String) {
    let mut args = vec!["ask"];
    args.extend_from_slice(flags);
    args.push("hi");
    let mut ask = setup.fiber(&args);
    ask.current_dir(launch);
    let asked = support::run_from(support::run_to_exit(
        setup.deadline,
        "`fiber ask` to exit",
        ask,
    ));
    assert_eq!(asked.code, Some(0), "stderr: {}", asked.stderr);
    let id = asked.first("session_started")["session_id"].clone();
    let text = fs::read_to_string(setup.home().join("recent.jsonl")).unwrap();
    let row: Value = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .find(|row: &Value| row["session_id"] == id)
        .expect("the session's recent row");
    (
        row["status"]["project_path"].as_str().map(PathBuf::from),
        row["workspace"].as_str().unwrap().to_owned(),
    )
}

fn commit(repository: &Path) {
    git(repository, &["init", "--quiet"]);
    fs::write(repository.join("file.txt"), "hi\n").unwrap();
    git(repository, &["add", "."]);
    git(repository, &["commit", "--quiet", "-m", "first"]);
}

#[test]
fn a_session_records_its_projects_identity_path() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello(), hello(), hello(), hello()]).unwrap();
    setup.provider(&server);
    let workspace = setup.workspace();
    fs::create_dir_all(&workspace).unwrap();
    let root = workspace.canonicalize().unwrap();

    let outside = root.join("plain");
    fs::create_dir_all(&outside).unwrap();
    assert_eq!(recorded(&setup, &outside, &[]).0, Some(outside));

    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    commit(&app);

    // A worktree Fiber makes.
    let (path, made) = recorded(&setup, &app, &["--worktree"]);
    assert_eq!(path, Some(app.join(".git")));
    assert!(made.contains("/worktrees/s_"), "{made}");

    // A worktree made with `git worktree add`.
    let linked = root.join("linked");
    git(
        &app,
        &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
    );
    assert_eq!(recorded(&setup, &linked, &[]).0, Some(app.join(".git")));

    // A linked worktree of a bare repository.
    let bare = root.join("app.git");
    git(
        &root,
        &["clone", "--quiet", "--bare", "app", bare.to_str().unwrap()],
    );
    let of_bare = root.join("of-bare");
    git(
        &bare,
        &[
            "worktree",
            "add",
            "-b",
            "of-bare",
            of_bare.to_str().unwrap(),
        ],
    );
    assert_eq!(recorded(&setup, &of_bare, &[]).0, Some(bare));
}

/// Outside git, a directory named `.git` is not sent as an identity path: the
/// workspace names it, as `.git` and not its parent. The home is fresh, since
/// a session there does not start once the home holds project state.
#[test]
fn a_directory_named_dot_git_outside_git_sends_no_identity_path() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let workspace = setup.workspace();
    fs::create_dir_all(&workspace).unwrap();
    let unversioned = workspace
        .canonicalize()
        .unwrap()
        .join("example")
        .join(".git");
    fs::create_dir_all(&unversioned).unwrap();
    let (path, recorded_workspace) = recorded(&setup, &unversioned, &[]);
    assert_eq!(path, None);
    assert_eq!(Path::new(&recorded_workspace), unversioned);
}
