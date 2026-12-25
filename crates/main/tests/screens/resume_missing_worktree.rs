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

use fakes::wire::text_reply;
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
        fs::set_permissions(&self.path, self.original_permissions.clone()).unwrap_or(());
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
        let grid = run.wait_screen_any("the read-only resume result", |grid| {
            !grid.contents.contains("io_failed")
                && grid.contents.contains("no longer exists. Read only.")
                && grid.contents.contains("Fork to continue ›")
        });
        // settled: the read-only resume result checked the grid contents.
        let contents = &grid.contents;
        assert!(
            !contents.contains("io_failed")
                && contents.contains("no longer exists. Read only.")
                && contents.contains("Fork to continue ›"),
            "an unwritable worktrees directory opens read-only with Fork; screen:\n{contents}"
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

/// A terminal showing a plain-workspace session read-only: its workspace,
/// under the repository, is removed after `fiber ask` ran there.
struct ReadOnly {
    setup: Setup,
    server: ProviderServer,
    id: String,
    workspace: PathBuf,
    run: Run,
}

/// Starts that session, serving `replies` after the two it takes, and
/// waits for its read-only view.
fn open_missing_plain_workspace(replies: Vec<Response>) -> ReadOnly {
    let setup = Setup::new();
    let server = ProviderServer::start(
        [write_call("note.txt", "changed\n"), hello()]
            .into_iter()
            .chain(replies),
    )
    .unwrap();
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

    ReadOnly {
        setup,
        server,
        id,
        workspace,
        run,
    }
}

/// Quits the terminal and stops the hub it started.
fn quit_read_only(setup: &Setup, mut run: Run) {
    let quit = run.write(b"\x03\x03\r");
    run.wait_screen(quit, "the terminal's resume line", |grid| {
        !grid.alternate_screen && !grid.hide_cursor && grid.contents.contains("fiber resume")
    });
    drop(run);
    stop_resume_hub(setup);
}

/// Verifies that the unrecoverable session opens read-only.
fn missing_plain_workspace_opens_read_only() {
    let ReadOnly {
        setup,
        workspace,
        run,
        ..
    } = open_missing_plain_workspace(Vec::new());
    quit_read_only(&setup, run);
    assert!(
        !workspace.exists(),
        "the unrecoverable workspace stays absent"
    );
}

/// Forks the read-only session through the hub: the terminal opens the
/// child with the source's history, a prompt runs in it, and the source's
/// log does not change.
#[test]
fn forking_a_read_only_session_opens_the_child_and_runs_a_prompt_in_it() {
    let ReadOnly {
        setup,
        server,
        id,
        mut run,
        ..
    } = open_missing_plain_workspace(vec![text_reply("Carried on in the child.")]);
    let source_log = support::session_dir(&setup, &id).join("events.jsonl");
    let source_before = fs::read_to_string(&source_log).unwrap();

    run.click_where("the Fork action", |grid| grid.text_at("Fork to continue ›"));
    // The first row under the picker's recents heading is the repository.
    let picked = run.click_where("the picker's recent workspace", |grid| {
        let (x, y) = grid.text_at("── recents ──")?;
        Some((x + 3, y + 1))
    });
    run.wait_screen(picked, "the child with the source's history", |grid| {
        !grid.contents.contains("Read only.")
            && !grid.contents.contains("Fork to continue")
            && grid.contents.contains("Hello.")
    });
    let prompted = run.write(b"carry on\r");
    run.wait_screen(prompted, "the child's reply", |grid| {
        grid.contents.contains("Carried on in the child.")
    });

    let requests = server.requests();
    assert_eq!(requests.len(), 3, "one request for the child's prompt");
    let sent = String::from_utf8_lossy(&requests[2].body).into_owned();
    for inherited in ["\"hi\"", "write-1", "Hello.", "carry on"] {
        assert!(sent.contains(inherited), "missing {inherited}: {sent}");
    }
    assert_eq!(
        fs::read_to_string(&source_log).unwrap(),
        source_before,
        "the source stays unchanged"
    );
    let children = fs::read_dir(source_log.parent().unwrap().parent().unwrap())
        .unwrap()
        .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
        .filter(|name| *name != id)
        .count();
    assert_eq!(children, 1, "one pick makes one child");

    quit_read_only(&setup, run);
}

/// A clean `ask --worktree` run removes its worktree and lock file, so a
/// later unwritable `worktrees/` cannot hold the source's lock again. The
/// fork runs in a writable workspace and must not need that directory.
#[test]
fn forking_past_an_unwritable_worktrees_directory_opens_the_child() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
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
    assert!(!worktree.exists(), "the clean worktree is removed");
    assert!(
        !worktree.with_file_name(format!("{id}.lock")).exists(),
        "its lock file is removed with it"
    );
    let _unwritable = UnwritableWorktrees::new(worktree.parent().unwrap().to_path_buf());

    let mut run = Run::spawn(
        &setup,
        320,
        48,
        &["resume", &id],
        &[("FIBER_TEST_FAKE_KEY", "sk-test")],
    );
    let _grid = run.wait_screen_any("the read-only view with its Fork action", |grid| {
        grid.contents.contains("no longer exists. Read only.")
            && grid.contents.contains("Fork to continue ›")
    });
    run.click_where("the Fork action", |grid| grid.text_at("Fork to continue ›"));
    let picked = run.click_where("the picker's recent workspace", |grid| {
        let (x, y) = grid.text_at("── recents ──")?;
        Some((x + 3, y + 1))
    });
    let grid = run.wait_screen(picked, "the child or the fork's failure", |grid| {
        grid.contents.contains("io_failed")
            || (!grid.contents.contains("Read only.")
                && !grid.contents.contains("Fork to continue")
                && grid.contents.contains("Hello."))
    });
    // settled: the predicate waited for either outcome of the pick.
    let contents = &grid.contents;
    assert!(
        !contents.contains("io_failed"),
        "the fork starts the child; screen:\n{contents}"
    );
    quit_read_only(&setup, run);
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

/// A project whose only session is archived, its plain directory gone,
/// stays on every home opened from another project, not only on the one
/// whose listing archived it, and after a hub restart (`docs/tui.md`, "The session list").
#[test]
fn an_archived_project_with_a_gone_directory_stays_on_every_home() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let gone = setup.workspace().join("gone");
    fs::create_dir(&gone).unwrap();
    let mut command = setup.fiber(&["ask", "hi"]);
    command.current_dir(&gone);
    let output = run_to_exit(setup.deadline, "`fiber ask` to exit", command);
    let asked = support::run_from(output);
    assert_eq!(asked.code, Some(0), "stderr: {}", asked.stderr);
    fs::remove_dir_all(&gone).unwrap();

    let home = || Run::spawn(&setup, 160, 48, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    // The first home's listing archives the session.
    let mut first = home();
    first.wait_screen_any("the first home's archived line", |grid| {
        grid.contents.contains("archived · 1")
    });
    // The second home connects to the same hub.
    let mut second = home();
    second.wait_screen_any("the second home's archived line", |grid| {
        grid.contents.contains("archived · 1")
    });
    drop(second);
    drop(first);
    // `fiber stop` returns once the hub has closed, so the next home
    // starts a new one, which holds nothing from the first.
    let stopped = run_to_exit(setup.deadline, "`fiber stop`", setup.fiber(&["stop"]));
    assert_eq!(
        stopped.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    let mut third = home();
    third.wait_screen_any("the archived line after a hub restart", |grid| {
        grid.contents.contains("archived · 1")
    });
    drop(third);
    stop_resume_hub(&setup);
}

/// The archived session's row, opened from a home in another project,
/// shows it read only with the missing path named (`docs/tui.md`, "The
/// session list").
#[test]
fn an_archived_session_with_a_gone_directory_opens_read_only_from_home() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let gone = setup.workspace().join("gone");
    fs::create_dir(&gone).unwrap();
    let gone = fs::canonicalize(&gone).unwrap();
    let mut command = setup.fiber(&["ask", "hi"]);
    command.current_dir(&gone);
    let output = run_to_exit(setup.deadline, "`fiber ask` to exit", command);
    let asked = support::run_from(output);
    assert_eq!(asked.code, Some(0), "stderr: {}", asked.stderr);
    fs::remove_dir_all(&gone).unwrap();

    let mut run = Run::spawn(&setup, 240, 48, &[], &[("FIBER_TEST_FAKE_KEY", "sk-test")]);
    let folded = run.click_where("the archived line", |grid| grid.text_at("archived · 1"));
    run.wait_screen(folded, "the archived row", |grid| {
        grid.contents.contains("○ hi")
    });
    let opened = run.click_where("the archived row", |grid| grid.text_at("○ hi"));
    let banner = format!("`{}` no longer exists. Read only.", gone.display());
    run.wait_screen(opened, "the read-only view naming the path", |grid| {
        grid.contents.contains(&banner)
    });
    quit_read_only(&setup, run);
}
