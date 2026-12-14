//! Binary-level resume of a missing recorded worktree (`docs/tui.md`,
//! "The session list"): restore it at its recorded path and surviving
//! branch when its repository exists; open read-only only when it cannot
//! be restored.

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

fn stop_resume_hub(setup: &Setup) {
    let home = setup.home();
    let home = home.to_string_lossy();
    let processes = support::pty::list_processes(setup.deadline.left());
    for pid in support::pty::hub_pids(&processes, &home) {
        fakes::kill_pid(pid, "KILL").unwrap();
    }
}

/// Starts a changed `ask --worktree` session, commits its file on the
/// session branch, removes the worktree, then resumes on the same branch.
fn resume_missing_worktree_on_surviving_branch() {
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
    let id = started
        .get("session_id")
        .and_then(|value| value.as_str())
        .expect("session_started has a session id")
        .to_owned();
    let worktree_record = started
        .get("payload")
        .and_then(|payload| payload.get("worktree"))
        .expect("session_started records its worktree");
    let worktree = PathBuf::from(
        worktree_record
            .get("path")
            .and_then(|value| value.as_str())
            .expect("the worktree has a path"),
    );
    let branch = worktree_record
        .get("branch")
        .and_then(|value| value.as_str())
        .expect("the worktree has a branch")
        .to_owned();
    assert_eq!(branch, format!("fiber/{id}"));
    assert!(
        worktree.join("note.txt").is_file(),
        "the session changed a file"
    );
    support::git(setup.deadline, &worktree, &["add", "note.txt"]);
    support::git(
        setup.deadline,
        &worktree,
        &["commit", "--quiet", "-m", "preserve the session file"],
    );
    assert!(
        branch_exists(&setup, &branch),
        "the branch survives the session"
    );
    let branch_head = support::git(setup.deadline, &setup.workspace(), &["rev-parse", &branch]);

    fs::remove_dir_all(&worktree).unwrap();
    assert!(!worktree.exists(), "the recorded worktree is gone");
    let registrations = support::git(
        setup.deadline,
        &setup.workspace(),
        &["worktree", "list", "--porcelain"],
    );
    assert!(
        registrations.contains(worktree.to_string_lossy().as_ref()),
        "the deleted directory still has a Git worktree registration"
    );
    assert!(branch_exists(&setup, &branch), "the branch still exists");

    let mut run = Run::spawn(
        &setup,
        160,
        48,
        &["resume", &id],
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    );
    let grid = run.wait_screen_any("the restored worktree or existing-branch refusal", |grid| {
        grid.contents.contains("already exists")
            || (!grid.contents.contains("Read only.") && grid.contents.contains("note.txt"))
    });
    assert!(
        !grid.contents.contains("already exists"),
        "the surviving branch can be resumed without an existing-branch refusal: {}",
        grid.contents
    );
    assert!(
        !grid.contents.contains("Read only."),
        "a worktree with an available repository is restored, not read-only: {}",
        grid.contents
    );
    assert!(
        worktree.is_dir(),
        "resume recreates the worktree at its recorded path"
    );
    assert_eq!(
        support::git(setup.deadline, &setup.workspace(), &["rev-parse", &branch]),
        branch_head,
        "resume leaves the surviving branch at its original commit"
    );
    assert!(
        grid.contents.contains("note.txt"),
        "the resumed screen shows the recorded file: {}",
        grid.contents
    );

    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the terminal's resume line", |grid| {
        !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
    });
    // This resume hub persists after the terminal child exits. Stop the
    // test-owned process and unlink its stale socket so `Run::wait` can
    // report the child's exit without waiting for that hub.
    stop_resume_hub(&setup);
    let hub_socket = setup.home().join("run").join("hub");
    if let Err(error) = fs::remove_file(&hub_socket) {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "the stopped hub socket can be cleaned up: {error}"
        );
    }
    let output = run.wait();
    assert_eq!(output.status.code(), Some(0));
}

/// Starts a plain-workspace session under the repository, removes that
/// workspace, and verifies that the unrecoverable session opens read-only.
fn missing_plain_workspace_opens_read_only() {
    let setup = Setup::new();
    let server = ProviderServer::start([write_call("note.txt", "changed\n"), hello()]).unwrap();
    setup.provider(&server);
    init_repo(&setup);
    let workspace = setup.workspace().join("plain");
    fs::create_dir(&workspace).unwrap();
    let mut command = setup.fiber(&["ask", "hi"]);
    command.current_dir(&workspace);

    let output = run_to_exit(setup.deadline, "`fiber ask` to exit", command);
    let first = support::run_from(output);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let started = first.first("session_started");
    let id = started
        .get("session_id")
        .and_then(|value| value.as_str())
        .expect("session_started has a session id")
        .to_owned();
    let recorded_workspace = started
        .get("payload")
        .and_then(|payload| payload.get("workspace"))
        .and_then(|value| value.as_str())
        .expect("session_started has a workspace");
    assert_eq!(recorded_workspace, workspace.to_string_lossy());
    fs::remove_dir_all(&workspace).unwrap();

    let mut run = Run::spawn(
        &setup,
        240,
        48,
        &["resume", &id],
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    );
    let grid = run.wait_screen_any("the read-only view", read_only_screen);
    assert!(read_only_screen(&grid), "{}", grid.contents);

    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the terminal's resume line", |grid| {
        !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
    });
    drop(run);
    stop_resume_hub(&setup);
    assert!(
        !workspace.exists(),
        "the unrecoverable workspace stays absent"
    );
}

#[test]
fn a_missing_worktree_with_its_surviving_branch_resumes_on_that_branch() {
    resume_missing_worktree_on_surviving_branch();
}

#[test]
fn a_missing_plain_workspace_opens_read_only() {
    missing_plain_workspace_opens_read_only();
}
