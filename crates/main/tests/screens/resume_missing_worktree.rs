//! Binary-level resume of a missing recorded worktree (`docs/tui.md`,
//! "The session list"): the log opens read-only with Fork to continue,
//! whether its branch survives or has been removed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use crate::support;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fakes::{ProviderServer, Response};
use serde_json::json;
use support::pty::{Grid, Run};
use support::{Setup, function_call, hello, run_to_exit, stream};

/// A repository with one commit on its initial branch.
fn init_repo(setup: &Setup) {
    let repository = setup.workspace();
    support::git(setup.deadline, &repository, &["init", "--quiet"]);
    fs::write(repository.join("base.txt"), "base\n").unwrap();
    support::git(setup.deadline, &repository, &["add", "."]);
    support::git(
        setup.deadline,
        &repository,
        &["commit", "--quiet", "-m", "initial"],
    );
}

/// An `openai-responses` stream that leaves a dirty file in the worktree.
fn write_call(path: &str, content: &str) -> Response {
    stream(&[function_call(
        "write-1",
        "write",
        &json!({"path": path, "content": content}),
    )])
}

/// Runs one `fiber` child with the test's Fiber home and provider key.
fn ask_command(setup: &Setup, args: &[&str]) -> Command {
    let mut command = setup.fiber(args);
    command.current_dir(setup.workspace());
    command
}

/// Whether the repository still has `branch`.
fn branch_exists(setup: &Setup, branch: &str) -> bool {
    !support::git(
        setup.deadline,
        &setup.workspace(),
        &["branch", "--list", branch],
    )
    .is_empty()
}

/// The read-only view and its missing-workspace action, including the
/// changed file that must remain visible from the session log.
fn read_only_screen(grid: &Grid) -> bool {
    grid.contents.contains("no longer exists. Read only.")
        && grid.contents.contains("Fork to continue ›")
        && grid.contents.contains("Changed files")
        && grid.contents.contains("note.txt")
}

/// Starts a changed `ask --worktree` session, removes its worktree, and
/// opens its log. The branch is deleted only in the absent-branch case.
fn resume_missing_worktree(branch_survives: bool) {
    let setup = Setup::new();
    let server = ProviderServer::start([write_call("note.txt", "changed\n"), hello()]).unwrap();
    setup.provider(&server);
    init_repo(&setup);

    let output = run_to_exit(
        setup.deadline,
        "`fiber ask --worktree` to exit",
        ask_command(&setup, &["ask", "--worktree", "hi"]),
    );
    let first = support::run_from(output);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let started = first.first("session_started");
    let id = started["session_id"].as_str().unwrap().to_owned();
    let worktree = PathBuf::from(started["payload"]["worktree"]["path"].as_str().unwrap());
    let branch = started["payload"]["worktree"]["branch"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(branch, format!("fiber/{id}"));
    assert!(
        worktree.join("note.txt").is_file(),
        "the session changed a file"
    );
    assert!(
        branch_exists(&setup, &branch),
        "the branch survives the exited session"
    );
    let branch_head = support::git(setup.deadline, &setup.workspace(), &["rev-parse", &branch]);

    fs::remove_dir_all(&worktree).unwrap();
    if !branch_survives {
        support::git(
            setup.deadline,
            &setup.workspace(),
            &["worktree", "prune", "--expire", "now"],
        );
        support::git(
            setup.deadline,
            &setup.workspace(),
            &["branch", "-D", &branch],
        );
    }
    assert_eq!(
        branch_exists(&setup, &branch),
        branch_survives,
        "the setup has the requested branch state"
    );

    let mut run = Run::spawn(
        &setup,
        160,
        48,
        &["resume", &id],
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    );
    let grid = run.wait_screen_any("the read-only view or a resume failure", |grid| {
        read_only_screen(grid)
            || grid.contents.contains("already exists")
            || (grid.contents.contains("note.txt") && grid.contents.contains("ok"))
    });
    assert!(
        read_only_screen(&grid),
        "a missing worktree opens read-only without changing its branch: {}",
        grid.contents
    );

    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the terminal's resume line", |grid| {
        !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
    });
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
    assert!(!worktree.exists(), "resume never rebuilds the worktree");
    assert_eq!(
        branch_exists(&setup, &branch),
        branch_survives,
        "resume never creates or deletes the branch"
    );
    if branch_survives {
        assert_eq!(
            support::git(setup.deadline, &setup.workspace(), &["rev-parse", &branch]),
            branch_head,
            "resume leaves the surviving branch at its original commit"
        );
    }
}

#[test]
fn a_missing_worktree_with_its_branch_opens_read_only() {
    resume_missing_worktree(true);
}

#[test]
fn a_missing_worktree_without_its_branch_opens_read_only() {
    resume_missing_worktree(false);
}
