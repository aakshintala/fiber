//! Resume command integration tests.

use crate::support;

fn session_id(stdout: &[u8]) -> String {
    let session = String::from_utf8(stdout.to_vec())
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| {
            line.get("kind").and_then(serde_json::Value::as_str) == Some("session_started")
        })
        .and_then(|line| {
            line.get("session_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    assert!(!session.is_empty(), "fiber ask emitted its session id");
    session
}

fn external_worktree(
    setup: &support::Setup,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let repository = setup.workspace();
    std::fs::create_dir_all(&repository).unwrap();
    support::git(setup.deadline, &repository, &["init", "--quiet"]);
    support::git(
        setup.deadline,
        &repository,
        &["config", "user.email", "test@example.com"],
    );
    support::git(
        setup.deadline,
        &repository,
        &["config", "user.name", "Fiber Test"],
    );
    std::fs::write(repository.join("tracked"), "fixture").unwrap();
    support::git(setup.deadline, &repository, &["add", "tracked"]);
    support::git(
        setup.deadline,
        &repository,
        &["commit", "--quiet", "-m", "fixture"],
    );
    let scratch = setup.root.path().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let workspace = scratch.join("wt");
    support::git(
        setup.deadline,
        &repository,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            workspace.to_str().unwrap(),
        ],
    );
    (repository, workspace, scratch)
}

#[test]
fn resume_deleted_workspace_from_project_reaches_hub_refusal() {
    let setup = support::Setup::new();
    let server = fakes::ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}}),
    );

    let repository = setup.workspace();
    support::git(setup.deadline, &repository, &["init", "--quiet"]);
    let workspace = repository.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    let session = session_id(&started.stdout);
    let workspace = std::fs::canonicalize(&workspace).unwrap();
    std::fs::remove_dir_all(&workspace).unwrap();

    let mut run = support::pty::Run::spawn(&setup, 240, 32, &["resume", &session], &[]);
    run.wait_screen_any("the hub's missing-workspace refusal", |grid| {
        let text = grid
            .contents
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        text.contains(&format!("`{}` no longer exists", workspace.display()))
    });
    let __pty_mark_1 = run.ready();
    let __pty_mark_2 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_2, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    let exited = run.wait();
    assert_eq!(exited.status.code(), Some(0));
}

#[test]
fn ask_resume_deleted_workspace_exits_nonzero_with_missing_workspace_error() {
    let setup = support::Setup::new();
    let server = fakes::ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}}),
    );

    let repository = setup.workspace();
    support::git(setup.deadline, &repository, &["init", "--quiet"]);
    let workspace = repository.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    let session = session_id(&started.stdout);
    let session_events =
        log::candidate_sessions_dirs(&setup.home(), &worktree::project(&repository))
            .into_iter()
            .map(|sessions| {
                log::SessionDir::new(&sessions, &contract::SessionId(session.clone())).events()
            })
            .find(|events| events.is_file())
            .unwrap();
    let log_before = std::fs::read(&session_events).unwrap();
    let workspace = std::fs::canonicalize(&workspace).unwrap();
    std::fs::remove_dir_all(&workspace).unwrap();

    let mut resume = setup.fiber(&["ask", "--resume", &session, "two"]);
    resume.current_dir(&repository);
    let refused = support::run_to_exit(setup.deadline, "fiber ask --resume", resume);
    assert_eq!(refused.status.code(), Some(1), "{:?}", refused.stderr);
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains(&format!("{} no longer exists", workspace.display())),
        "{:?}",
        refused.stderr
    );
    assert_eq!(std::fs::read(&session_events).unwrap(), log_before);
}

#[test]
fn resume_plain_directory_session_from_another_directory_says_no_session() {
    let setup = support::Setup::new();
    let server = fakes::ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}}),
    );
    let repository = setup.root.path().join("repository");
    std::fs::create_dir_all(&repository).unwrap();
    let workspace = repository.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    let session = session_id(&started.stdout);

    let run = support::pty::Run::spawn(&setup, 120, 32, &["resume", &session], &[]);
    let refused = run.wait();
    let output = String::from_utf8_lossy(&refused.terminal);
    assert_ne!(
        refused.status.code(),
        Some(0),
        "fiber resume result: status={:?}, output={output}",
        refused.status.code()
    );
    let expected = format!(
        "fiber: no session matching {session} in this project; it belongs to another project, so run the command from {}",
        std::fs::canonicalize(&repository)
            .unwrap()
            .join("workspace")
            .display()
    );
    assert_eq!(
        output.trim(),
        expected,
        "fiber resume result: status={:?}, output={output}",
        refused.status.code()
    );
}

#[test]
fn continue_finds_session_in_deleted_external_worktree() {
    let setup = support::Setup::new();
    let server = fakes::ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}}),
    );
    let (_, workspace, scratch) = external_worktree(&setup);
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    let workspace = std::fs::canonicalize(&workspace).unwrap();
    std::fs::remove_dir_all(&scratch).unwrap();

    let mut run = support::pty::Run::spawn(&setup, 240, 32, &["continue"], &[]);
    run.wait_screen_any("the hub's missing-workspace refusal", |grid| {
        grid.contents
            .contains(&format!("`{}` no longer exists", workspace.display()))
    });
    let __pty_mark_3 = run.ready();
    let __pty_mark_4 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_4, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}

#[test]
fn ask_resume_finds_session_in_deleted_external_worktree() {
    let setup = support::Setup::new();
    let server = fakes::ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}}),
    );
    let (repository, workspace, scratch) = external_worktree(&setup);
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    let session = session_id(&started.stdout);
    let workspace = std::fs::canonicalize(&workspace).unwrap();
    let session_events =
        log::candidate_sessions_dirs(&setup.home(), &worktree::project(&repository))
            .into_iter()
            .map(|sessions| {
                log::SessionDir::new(&sessions, &contract::SessionId(session.clone())).events()
            })
            .find(|events| events.is_file())
            .unwrap();
    let log_before = std::fs::read(&session_events).unwrap();
    std::fs::remove_dir_all(&scratch).unwrap();

    let mut resume = setup.fiber(&["ask", "--resume", &session, "two"]);
    resume.current_dir(&repository);
    let refused = support::run_to_exit(setup.deadline, "fiber ask --resume", resume);
    assert_eq!(refused.status.code(), Some(1), "{:?}", refused.stderr);
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains(&format!("{} no longer exists", workspace.display())),
        "{:?}",
        refused.stderr
    );
    assert_eq!(std::fs::read(&session_events).unwrap(), log_before);
}

#[test]
fn resume_finds_session_in_deleted_external_worktree() {
    let setup = support::Setup::new();
    let server = fakes::ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &serde_json::json!({"model": "fake/m", "hub": {"idle_exit_ms": 200}}),
    );
    let (_, workspace, scratch) = external_worktree(&setup);
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    let session = session_id(&started.stdout);
    let workspace = std::fs::canonicalize(&workspace).unwrap();
    std::fs::remove_dir_all(&scratch).unwrap();

    let mut run = support::pty::Run::spawn(&setup, 240, 32, &["resume", &session], &[]);
    run.wait_screen_any("the hub's missing-workspace refusal", |grid| {
        grid.contents
            .contains(&format!("`{}` no longer exists", workspace.display()))
    });
    let __pty_mark_5 = run.ready();
    let __pty_mark_6 = run.write(b"\x03\x03\r");
    run.wait_screen(__pty_mark_6, "the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}
