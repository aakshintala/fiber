//! The `commands` test binary: one module per file in this directory, so a
//! test's name is `<file>::<test>`. A flaky test files its issue under
//! the file (`docs/testing/running.md`, "Flaky tests").

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

#[path = "../extension_harness/mod.rs"]
mod extension_harness;
#[path = "../support/hub_start.rs"]
mod hub_start;
#[path = "../support/mod.rs"]
mod support;

mod archive;
mod change_workspace;
mod changed_files_editor;
mod clear;
mod completion;
mod config;
mod delete;
mod diagnostics;
mod doctor;
mod doctor_command;
mod exit_alias;
mod feedback;
mod import;
mod install_script;
mod name_session;
mod prune;
mod pwd;
mod release_install;
mod release_notes;
mod release_pack;
mod setup;
mod slash_aliases;
mod startup_log;
mod stdout_errors;
mod tui_silent_exit;
mod tui_startup_failure;
mod update;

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
    let session = String::from_utf8(started.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line["session_id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    assert!(!session.is_empty(), "fiber ask emitted its session id");
    let workspace = std::fs::canonicalize(&workspace).unwrap();
    std::fs::remove_dir_all(&workspace).unwrap();

    let mut run = support::pty::Run::spawn(&setup, 120, 32, &["resume", &session], &[]);
    run.wait_screen("the hub's missing-workspace refusal", |grid| {
        let text = grid
            .contents
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        text.contains(&format!("`{}` no longer exists", workspace.display()))
    });
    run.ready();
    run.write(b"\x03\x03\r");
    run.wait_screen("the restored primary screen", |grid| {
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
    let session = String::from_utf8(started.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line["session_id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    assert!(!session.is_empty(), "fiber ask emitted its session id");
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
    let session = String::from_utf8(started.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line["session_id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    assert!(!session.is_empty(), "fiber ask emitted its session id");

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
        "fiber: no session at {}",
        log::candidate_sessions_dirs(&setup.home(), &worktree::project(&setup.workspace()))[0]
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
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    std::fs::remove_dir_all(&scratch).unwrap();

    let mut run = support::pty::Run::spawn(&setup, 120, 32, &["continue"], &[]);
    run.wait_screen("the hub's missing-workspace refusal", |grid| {
        grid.contents
            .contains(&format!("`{}` no longer exists", workspace.display()))
    });
    run.ready();
    run.write(b"\x03\x03\r");
    run.wait_screen("the restored primary screen", |grid| {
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
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    let session = String::from_utf8(started.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line["session_id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    assert!(!session.is_empty(), "fiber ask emitted its session id");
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
    let mut ask = setup.fiber(&["ask", "one"]);
    ask.current_dir(&workspace);
    let started = support::run_to_exit(setup.deadline, "fiber ask", ask);
    assert_eq!(started.status.code(), Some(0), "{:?}", started.stderr);
    let session = String::from_utf8(started.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line["session_id"].as_str().map(str::to_owned))
        .unwrap_or_default();
    assert!(!session.is_empty(), "fiber ask emitted its session id");
    std::fs::remove_dir_all(&scratch).unwrap();

    let mut run = support::pty::Run::spawn(&setup, 120, 32, &["resume", &session], &[]);
    run.wait_screen("the hub's missing-workspace refusal", |grid| {
        grid.contents
            .contains(&format!("`{}` no longer exists", workspace.display()))
    });
    run.ready();
    run.write(b"\x03\x03\r");
    run.wait_screen("the restored primary screen", |grid| {
        !grid.alternate_screen && !grid.hide_cursor
    });
    assert_eq!(run.wait().status.code(), Some(0));
}
