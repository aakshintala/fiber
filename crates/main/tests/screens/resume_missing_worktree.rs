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
use support::pty::Run;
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

fn stop_resume_hub(setup: &Setup) {
    let home = setup.home();
    let home = home.to_string_lossy();
    let processes = support::pty::list_processes(setup.deadline.left());
    for pid in support::pty::hub_pids(&processes, &home) {
        fakes::kill_pid(pid, "KILL").unwrap();
    }
}

struct UnwritableWorktrees {
    path: PathBuf,
    original_permissions: fs::Permissions,
}

impl UnwritableWorktrees {
    fn new(path: PathBuf) -> Self {
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut permissions = original_permissions.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();

        let probe = path.join("write-probe");
        match fs::create_dir(&probe) {
            Err(error) => assert_eq!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied,
                "the worktrees directory rejects writes"
            ),
            Ok(()) => {
                fs::remove_dir(&probe).unwrap();
                panic!("the worktrees directory is writable");
            }
        }

        Self {
            path,
            original_permissions,
        }
    }
}

impl Drop for UnwritableWorktrees {
    fn drop(&mut self) {
        if let Err(error) = fs::set_permissions(&self.path, self.original_permissions.clone()) {
            eprintln!("could not restore worktrees directory permissions: {error}");
        }
    }
}

/// Starts a changed `ask --worktree` session, commits its file on the
/// session branch, removes the worktree, then resumes on the same branch.
fn resume_missing_worktree_on_surviving_branch(unwritable_worktrees: bool) {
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
    let _unwritable = unwritable_worktrees.then(|| {
        UnwritableWorktrees::new(
            worktree
                .parent()
                .expect("the recorded worktree has a parent directory")
                .to_path_buf(),
        )
    });

    let mut run = Run::spawn(
        &setup,
        320,
        48,
        &["resume", &id],
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    );
    if unwritable_worktrees {
        let grid = run.wait_screen_any("read-only or io_failed resume result", |grid| {
            grid.contents.contains("io_failed")
                || (grid.contents.contains("no longer exists. Read only.")
                    && grid.contents.contains("Fork to continue ›"))
        });
        assert!(
            !grid.contents.contains("io_failed")
                && grid.contents.contains("no longer exists. Read only.")
                && grid.contents.contains("Fork to continue ›"),
            "an unwritable worktrees directory opens read-only with Fork; screen:\n{}",
            grid.contents
        );
    } else {
        let _grid = run.wait_screen_any("the restored worktree", |grid| {
            !grid.contents.contains("already exists")
                && !grid.contents.contains("no longer exists. Read only.")
                && grid.contents.contains("note.txt")
        });
    }
    assert_eq!(
        worktree.is_dir(),
        !unwritable_worktrees,
        "resume recreates only a worktree whose parent is writable"
    );
    assert_eq!(
        support::git(setup.deadline, &setup.workspace(), &["rev-parse", &branch]),
        branch_head,
        "resume leaves the surviving branch at its original commit"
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
    let workspace = fs::canonicalize(&workspace).unwrap();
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
    let _grid = run.wait_screen_any("the read-only view with its Fork action", |grid| {
        grid.contents.contains("no longer exists. Read only.")
            && grid.contents.contains("Fork to continue ›")
            && grid.contents.contains("Changed files")
            && grid.contents.contains("note.txt")
    });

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
    resume_missing_worktree_on_surviving_branch(false);
}

#[test]
fn a_missing_worktree_with_an_unwritable_parent_opens_read_only() {
    resume_missing_worktree_on_surviving_branch(true);
}

#[test]
fn a_missing_plain_workspace_opens_read_only() {
    missing_plain_workspace_opens_read_only();
}
