//! Tests for reporting a startup failure: a recorded signal's code wins
//! and prints nothing, and without one the failure is printed
//! (`docs/invocation.md`, "Shutdown").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use contract::ErrorCode;

use super::{combine_close_result, report, validate_fork_args};

#[test]
fn accepted_start_overrides_omit_ignored_extension_short_name() {
    let home = fakes::TempDir::new("main-start-extension-typo");
    let overrides = vec!["extensions.memory.typo=1".to_owned()];
    let config = config::Config::load(config::Sources {
        home: home.path().join("home"),
        workspace: home.path().join("workspace"),
        project: config::ProjectKey::new("test").unwrap(),
        overrides: overrides.clone(),
    })
    .unwrap();
    assert!(config.notices().iter().any(|notice| {
        notice.code == ErrorCode::ConfigKeyIgnored
            && notice.message.starts_with("-c: ignored `")
            && notice
                .message
                .contains("github.com/aakshintala/fiber/extensions/memory")
            && notice.message.contains("typo")
    }));
    // `docs/events.md`, "Session and turn": an ignored key is omitted.
    assert_eq!(
        super::accepted_start_overrides(&overrides, config.notices()),
        Vec::<String>::new()
    );
}

#[test]
fn accepted_start_overrides_drop_an_ignored_member_of_an_extension_object() {
    let home = fakes::TempDir::new("main-start-extension-object-typo");
    let overrides = vec![r#"extensions.memory={"enabled":true,"typo":1}"#.to_owned()];
    let config = config::Config::load(config::Sources {
        home: home.path().join("home"),
        workspace: home.path().join("workspace"),
        project: config::ProjectKey::new("test").unwrap(),
        overrides: overrides.clone(),
    })
    .unwrap();
    // The notice names the extension's full name, as config reports it.
    assert!(config.notices().iter().any(|notice| {
        notice.code == ErrorCode::ConfigKeyIgnored
            && notice.message.starts_with("-c: ignored `")
            && notice
                .message
                .contains("github.com/aakshintala/fiber/extensions/memory")
            && notice.message.contains("typo")
    }));
    // `docs/events.md`, "Session and turn": the ignored member is omitted,
    // and its accepted sibling in the same object stays, under the spelling
    // the person typed.
    assert_eq!(
        super::accepted_start_overrides(&overrides, config.notices()),
        [r#"extensions.memory={"enabled":true}"#]
    );
}

#[test]
fn accepted_start_overrides_drop_an_ignored_provider_key_as_typed() {
    // Only an extension's name expands (`config::full_name`); a provider's
    // short name is compared as typed, so its notice names `providers.opencode`.
    let home = fakes::TempDir::new("main-start-provider-typo");
    let overrides = vec!["providers.opencode.typo=1".to_owned()];
    let config = config::Config::load(config::Sources {
        home: home.path().join("home"),
        workspace: home.path().join("workspace"),
        project: config::ProjectKey::new("test").unwrap(),
        overrides: overrides.clone(),
    })
    .unwrap();
    assert!(config.notices().iter().any(|notice| {
        notice.code == ErrorCode::ConfigKeyIgnored
            && notice.message.starts_with("-c: ignored `")
            && notice.message.contains("providers.opencode.typo")
    }));
    // `docs/events.md`, "Session and turn": an ignored key is omitted.
    assert_eq!(
        super::accepted_start_overrides(&overrides, config.notices()),
        Vec::<String>::new()
    );
}

#[test]
fn accepted_start_overrides_drop_only_ignored_object_members() {
    let overrides = vec![
        r#"compaction={"tokens":150000,"typo":"startup-private-value"}"#.to_owned(),
        "layout.mode=compact".to_owned(),
    ];
    let notices = vec![
        contract::events::Notice {
            code: ErrorCode::ConfigKeyIgnored,
            message: "-c: ignored `compaction.typo`, which no setting recognizes.".to_owned(),
            extension: None,
        },
        contract::events::Notice {
            code: ErrorCode::ConfigKeyIgnored,
            message: "config.json: ignored `layout.mode`, which a file may not set.".to_owned(),
            extension: None,
        },
        contract::events::Notice {
            code: ErrorCode::ConfigInvalid,
            message: "-c: ignored `compaction.tokens`, which has an invalid value.".to_owned(),
            extension: None,
        },
    ];

    let accepted = super::accepted_start_overrides(&overrides, &notices);

    // `session_started.overrides` keeps accepted starting settings in received
    // order (`docs/events.md`, "Session and turn").
    assert_eq!(
        accepted,
        [r#"compaction={"tokens":150000}"#, "layout.mode=compact"]
    );
}

fn session_args(flags: &[&str]) -> crate::cli::SessionArgs {
    let delegate = flags.contains(&"--parent");
    crate::cli::SessionArgs {
        id: "s_0123456789abcdef".to_owned(),
        workspace: "/w".into(),
        model: None,
        overrides: Vec::new(),
        prompt: delegate.then(|| "hi".to_owned()),
        resume: false,
        credential: None,
        worktree: false,
        rewound_from: None,
        continues: None,
        forked_from: Some("s_aaaaaaaaaaaaaaaa".to_owned()),
        forked_seq: Some(41),
        parent: delegate.then(|| "s_aaaaaaaaaaaaaaaa".to_owned()),
        delegate_id: delegate.then(|| "j_bbbbbbbbbbbbbbbb".to_owned()),
        depth: delegate.then_some(1),
        added: Vec::new(),
        env: Vec::new(),
        login_shell: false,
        supervised: false,
    }
}

#[test]
fn hub_fork_accepts_a_parentless_point() {
    assert!(validate_fork_args(&session_args(&[])).is_ok());
}

#[test]
fn hub_fork_requires_its_sequence() {
    let mut args = session_args(&[]);
    args.forked_seq = None;
    assert!(validate_fork_args(&args).is_err());
}

#[test]
fn hub_fork_refuses_a_prompt_without_a_parent() {
    let mut args = session_args(&[]);
    args.prompt = Some("not a delegate prompt".to_owned());
    assert!(validate_fork_args(&args).is_err());
}

#[test]
fn hub_fork_refuses_a_delegate_id_without_a_parent() {
    let mut args = session_args(&[]);
    args.delegate_id = Some("j_bbbbbbbbbbbbbbbb".to_owned());
    assert!(validate_fork_args(&args).is_err());
}

#[test]
fn hub_fork_refuses_a_model_without_a_parent() {
    let mut args = session_args(&[]);
    args.model = Some("test/model".to_owned());
    assert!(validate_fork_args(&args).is_err());
}

#[test]
fn delegate_fork_still_requires_each_of_its_four_fields() {
    let full = [
        "--forked-from",
        "s_aaaaaaaaaaaaaaaa",
        "--forked-seq",
        "41",
        "--parent",
        "s_aaaaaaaaaaaaaaaa",
        "--delegate-id",
        "j_bbbbbbbbbbbbbbbb",
        "--prompt",
        "hi",
    ];
    let args = session_args(&full);
    assert!(validate_fork_args(&args).is_ok());
    for missing in ["--forked-seq", "--parent", "--delegate-id", "--prompt"] {
        let mut args = session_args(&full);
        match missing {
            "--forked-seq" => args.forked_seq = None,
            "--parent" => args.parent = None,
            "--delegate-id" => args.delegate_id = None,
            "--prompt" => args.prompt = None,
            _ => unreachable!(),
        }
        assert!(validate_fork_args(&args).is_err(), "missing {missing}");
    }
}

#[test]
fn hub_fork_source_lookup_preserves_cross_project_history_metadata() {
    use contract::SessionId;
    use contract::shapes::Point;

    let root = fakes::TempDir::new("main-hub-fork-project");
    let home = root.path();
    let target_sessions = home.join("projects/target/sessions");
    let source_sessions = home.join("projects/source/sessions");
    let foreign = SessionId("s_aaaaaaaaaaaaaaaa".to_owned());
    let local = SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    for (sessions, id) in [(&source_sessions, &foreign), (&target_sessions, &local)] {
        let dir = sessions.join(&id.0);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("events.jsonl"), "{}\n").unwrap();
    }

    let mut foreign_point = Point {
        session_id: foreign.clone(),
        seq: contract::Seq(7),
        project: None,
    };
    let foreign_dir = crate::rewind::fork_source_dir(home, &target_sessions, &mut foreign_point);
    assert_eq!(foreign_dir.path(), source_sessions.join(&foreign.0));
    assert_eq!(foreign_point.project.as_deref(), Some("source"));

    let mut local_point = Point {
        session_id: local.clone(),
        seq: contract::Seq(7),
        project: None,
    };
    let local_dir = crate::rewind::fork_source_dir(home, &target_sessions, &mut local_point);
    assert_eq!(local_dir.path(), target_sessions.join(&local.0));
    assert!(local_point.project.is_none());
}

#[test]
fn an_empty_handover_uses_the_merged_resume_arm() {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use contract::SessionId;
    use contract::events::{Event, SessionStarted, Variables, VariablesSource};

    let root = fakes::TempDir::under(std::path::Path::new("/tmp"), "main-empty-handover-assembly");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let sessions = root.path().join("sessions");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        home.join("config.json"),
        serde_json::json!({"model":"scripted/s.json"}).to_string(),
    )
    .unwrap();
    std::fs::write(workspace.join("s.json"), r#"{"steps":[{"text":"Ready."}]}"#).unwrap();

    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let reads = Arc::new(crate::switch::Reads::default());
    let mut parts = crate::parts_in(
        home,
        workspace.clone(),
        Vec::new(),
        Some("scripted/s.json"),
        crate::credential::Labels::default(),
        None,
        Arc::clone(&clock),
        None,
        None,
        Arc::clone(&reads),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        crate::session_extensions::RepositoryScope::default(),
    )
    .unwrap();
    let fiber_path = std::env::current_exe().unwrap();
    let fiber_binary = fiber_path.clone();
    let fiber_path = root.path().join("fiber");
    std::fs::copy(&fiber_binary, &fiber_path).unwrap();
    std::fs::copy(&fiber_path, fiber_path.with_file_name("fiber-keeper")).unwrap();
    let artifacts = root.path().join("artifacts");
    let images = crate::builtin::session_images(fiber_path.clone(), &artifacts, None);
    parts.pending_mcp = Some(
        crate::mcp_servers::start_session_tools(
            &parts.home,
            &parts.workspace,
            &artifacts,
            &clock,
            &parts.project,
            Ok((Vec::new(), Vec::new())),
            Vec::new(),
            images,
            None,
            None,
        )
        .unwrap(),
    );

    let id = SessionId("s_0123456789abcdef".to_owned());
    let log = Arc::new(log::Log::create(&sessions, id.clone(), Arc::clone(&clock)).unwrap());
    log.append(
        &Event::SessionStarted(SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                workspace.to_string_lossy().into_owned(),
                Variables {
                    path: "/usr/bin:/bin".to_owned(),
                    names: Vec::new(),
                    source: VariablesSource::Inherited,
                },
            )
        }),
        None,
        None,
    )
    .unwrap();
    let folded = r#loop::resumed(log.dir()).unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    let resume = super::ResumeStart::new(log::SessionDir::new(&sessions, &id), log, folded, None)
        .unwrap()
        .with_handover(Some(crate::keeper::Handover::empty_for_test(stream)));
    drop(peer);

    let process = crate::startup::Process {
        clock: Arc::clone(&clock),
        exe: Ok(fiber_path.clone()),
    };
    let signals = doors::Signals::install(Arc::clone(&clock), None).unwrap();
    let result = super::assemble_session(
        parts,
        super::SessionInputs {
            prompt: Some("resume without a running job".to_owned()),
            admission: super::StartupAdmission::Ask,
            start: super::Start::Resume(resume),
            fiber_path,
            reads,
            overrides: Vec::new(),
        },
        &signals,
        &process,
    )
    .expect("an empty handover follows the resume arm without restoring jobs");
    assert_eq!(result, 0);
}

#[test]
fn startup_flights_clear_only_the_names_seeded_for_this_start() {
    let flights = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::from([
        "db".to_owned(),
        "other".to_owned(),
    ])));
    let startup = super::StartupFlights::seed(
        Arc::clone(&flights),
        std::collections::BTreeSet::from(["db".to_owned()]),
    );

    startup.clear();

    assert_eq!(
        *flights.lock().unwrap(),
        std::collections::BTreeSet::from(["other".to_owned()]),
    );
}

#[test]
fn nonzero_session_stdout_error_keeps_existing_exit_and_stderr() {
    for error in [
        std::io::Error::from(std::io::ErrorKind::BrokenPipe),
        std::io::Error::other("full disk"),
    ] {
        let result = combine_close_result(Ok(2), Err(error));
        assert_eq!(
            result.expect("the session's nonzero code takes precedence"),
            2
        );
    }

    assert_eq!(
        combine_close_result(
            Ok(0),
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        )
        .expect("BrokenPipe is quiet for a successful session"),
        0
    );
    let failure = combine_close_result(Ok(0), Err(std::io::Error::other("full disk")))
        .expect_err("another copy failure changes success to failure");
    assert_eq!(doors::exit_code(&failure), 1);
    assert_eq!(failure.message, "stdout could not be written: full disk");
    assert_eq!(combine_close_result(Ok(0), Ok(())).unwrap(), 0);
}
use fakes::Deadline;

/// How long the child may run before the test kills it and fails: it fires
/// before the parent's wait, so the two no longer contradict.
const CHILD_DEADLINE: Duration = Duration::from_secs(20);

/// A parent's wait for a re-run child: inside half of nextest's per-test
/// timeout (`.config/nextest.toml`, `docs/testing.md`, "Waits and timeouts").
const RERUN_WITHIN: Duration = Duration::from_secs(30);

/// Re-run bounds keep their margins: the child's budget is below the
/// parent's wait, and the wait stays inside half of nextest's per-test
/// timeout.
const _: () =
    assert!(CHILD_DEADLINE.as_secs() < RERUN_WITHIN.as_secs() && RERUN_WITHIN.as_secs() <= 30);

/// The child's marker: set, the test installs the signals and reports a
/// failure, with a real SIGTERM sent to its own process or with none.
const CHILD: &str = "FIBER_MAIN_REPORT_CHILD";

/// This test's full path, for `fakes::rerun`: the crate name
/// `module_path!` carries is not part of a test's path.
fn this(test: &str) -> String {
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    format!("{module}::{test}")
}

#[test]
fn a_failure_after_a_recorded_signal_reports_only_the_signal() {
    if std::env::var(CHILD).is_ok() {
        report_child(true);
        return;
    }
    let out = fakes::rerun_within(
        &this("a_failure_after_a_recorded_signal_reports_only_the_signal"),
        &[(CHILD, "signal")],
        Deadline::after(RERUN_WITHIN),
    );
    assert_eq!(out.status.code(), Some(143), "the signal's code wins");
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("fiber_exited"),
        "a recorded signal writes nothing"
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("fiber:"),
        "a recorded signal writes nothing"
    );
}

#[test]
fn a_failure_with_no_signal_is_reported() {
    if std::env::var(CHILD).is_ok() {
        report_child(false);
        return;
    }
    let out = fakes::rerun_within(
        &this("a_failure_with_no_signal_is_reported"),
        &[(CHILD, "1")],
        Deadline::after(RERUN_WITHIN),
    );
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("fiber_exited"), "{stdout}");
    assert!(stdout.contains("io_failed"), "{stdout}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().count(), 1);
    assert!(stderr.contains("fiber: x"), "{stderr}");
}

#[test]
fn delegate_admission_startup_classification_keeps_asks_closed_and_delegates_open() {
    use super::StartupAdmission;

    for (one_turn, delegate, expected) in [
        (false, false, StartupAdmission::Serve),
        (false, true, StartupAdmission::Serve),
        (true, false, StartupAdmission::Ask),
        (true, true, StartupAdmission::Delegate),
    ] {
        assert_eq!(
            StartupAdmission::for_run(one_turn, delegate),
            expected,
            "one_turn={one_turn}, delegate={delegate}"
        );
    }
}

#[test]
fn effective_answerable_keeps_the_base_only_when_not_supervised() {
    use super::effective_answerable;
    // A fresh or resumed session a person may answer stays answerable.
    assert!(effective_answerable(true, false));
    // A supervised session never answers, new or resumed, even when the
    // base run would: `fiber ask` stays unanswerable either way.
    assert!(!effective_answerable(true, true));
    assert!(!effective_answerable(false, false));
    assert!(!effective_answerable(false, true));
}

#[test]
fn fresh_loop_dispatch_preserves_supervised_mode_and_environment() {
    use std::sync::mpsc;

    use contract::SessionId;
    use contract::events::{EventKind, SessionStarted};
    use fakes::clock::FakeClock;

    for supervised in [false, true] {
        let home = fakes::TempDir::new("main-fresh-loop-dispatch");
        let workspace = home.path().join("workspace");
        let credentials = home.path().join("credentials");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&credentials).unwrap();
        let clock: Arc<dyn contract::clock::Clock> = FakeClock::new();
        let id = SessionId::parse("s_05c85dd431fb8428").unwrap();
        let log = Arc::new(log::Log::create(home.path(), id, Arc::clone(&clock)).unwrap());
        let (_inbox, inbox_rx) = mpsc::channel();
        let session = r#loop::Session {
            log: Arc::clone(&log),
            provider: Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: r#loop::Model {
                reference: "fake/model".into(),
                cost: None,
                subscription: false,
            },
            prompt: r#loop::PromptInputs::new(
                home.path().to_path_buf(),
                "/bin/sh".into(),
                log.dir().join("events.jsonl").display().to_string(),
                Arc::clone(&clock),
                fakes::CONTEXT_WINDOW,
            ),
            inbox: inbox_rx,
            tools: Vec::new(),
            permissions: r#loop::Permissions {
                workspace: workspace.display().to_string(),
                credentials,
                credential_files: Vec::new(),
                rules: Arc::new(fakes::NoRules),
            },
        };

        let overrides = vec!["compaction.tokens=150000".to_owned()];
        let _looped = super::start_fresh_loop(
            session,
            None,
            vec!["CLIENT_MODE=worker".into()],
            overrides.clone(),
            supervised,
        )
        .unwrap();

        let lines = log::read(log.dir()).unwrap();
        assert_eq!(lines[0].kind(), EventKind::SessionStarted);
        let started: SessionStarted =
            serde_json::from_value(serde_json::Value::Object(lines[0].payload.clone())).unwrap();
        assert_eq!(started.supervised, supervised);
        assert_eq!(started.env, ["CLIENT_MODE=worker"]);
        assert_eq!(started.overrides, overrides);
    }
}

#[test]
fn an_isolated_fork_adopts_before_reading_its_point() {
    if let Ok(workspace) = std::env::var(CHILD) {
        let args = crate::cli::SessionArgs {
            id: "s_0123456789abcdef".into(),
            workspace: workspace.into(),
            model: None,
            overrides: Vec::new(),
            prompt: Some("check it".into()),
            resume: false,
            credential: None,
            worktree: true,
            rewound_from: None,
            continues: None,
            forked_from: Some("s_aaaaaaaaaaaaaaaa".into()),
            forked_seq: Some(41),
            parent: Some("s_aaaaaaaaaaaaaaaa".into()),
            delegate_id: Some("j_bbbbbbbbbbbbbbbb".into()),
            depth: Some(1),
            added: Vec::new(),
            env: Vec::new(),
            login_shell: false,
            supervised: false,
        };
        let process = crate::startup::Process {
            clock: fakes::clock::FakeClock::new(),
            exe: Err(crate::failed(ErrorCode::IoFailed, "not needed")),
        };
        std::process::exit(super::run(args, &process));
    }
    let root = fakes::TempDir::new("fiber-fork-adoption");
    let workspace = root.path().join("fork");
    std::fs::create_dir(&workspace).unwrap();
    // Opening the lock must fail before the missing fork point is read.
    std::fs::create_dir(root.path().join("fork.lock")).unwrap();
    let output = fakes::rerun_within(
        &this("an_isolated_fork_adopts_before_reading_its_point"),
        &[(CHILD, workspace.to_str().unwrap())],
        Deadline::after(RERUN_WITHIN),
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("io_failed"), "{stdout}");
    assert!(stdout.contains("fork.lock"), "{stdout}");
    assert!(!stdout.contains("session_not_found"), "{stdout}");
}

/// The lock is free by the time the closed session reaches the Hub's
/// `session_left` boundary, and its exited row is already visible.
#[test]
fn provisional_close_removes_the_log_and_writes_no_exited_row() {
    use super::provisional_close;
    use contract::SessionId;
    use doors::Session;

    let home = fakes::TempDir::under(std::path::Path::new("/tmp"), "fiber-provisional-close");
    let sessions = home.path().join("projects/-p/sessions");
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let id = SessionId("s_0123456789abcdef".to_owned());
    let socket = home.path().join("run").join(&id.0);
    assert!(
        socket.as_os_str().as_encoded_bytes().len() <= 103,
        "session socket path exceeds macOS's 103-byte limit: {} ({} bytes)",
        socket.display(),
        socket.as_os_str().as_encoded_bytes().len()
    );
    let log = Arc::new(log::Log::create(&sessions, id.clone(), Arc::clone(&clock)).unwrap());
    let dir = sessions.join(&id.0);
    let session = Session::open(
        home.path(),
        &dir,
        &log,
        Arc::clone(&clock),
        Vec::new(),
        Box::new(std::io::sink()),
    )
    .unwrap();
    let keeper = crate::keeper::Host::idle(Arc::clone(&clock));

    provisional_close(session, log, &dir, &keeper);

    assert!(
        !dir.exists(),
        "the provisional session directory is removed"
    );
    assert!(
        !home.path().join("recent.jsonl").exists(),
        "a failed pre-request session writes no exited row"
    );
}

#[test]
fn close_releases_the_session_lock_before_session_left() {
    use super::{close, combine_close_result, pause_after_close_arm};
    use contract::SessionId;
    use doors::Session;

    let home = fakes::TempDir::new("fiber-close-row");
    let sessions = home.path().join("projects/-p/sessions");
    let clock = fakes::clock::FakeClock::new();
    let timed: Arc<dyn contract::clock::Clock> = Arc::clone(&clock) as _;
    let id = SessionId("s_0123456789abcdef".to_owned());
    let log = Arc::new(log::Log::create(&sessions, id.clone(), Arc::clone(&timed)).unwrap());
    // A turn keeps the directory past the door close: an unprompted
    // session leaves nothing behind, row included.
    log.append(
        &contract::events::Event::TurnStarted(contract::events::TurnStarted { input: Vec::new() }),
        None,
        None,
    )
    .unwrap();
    let dir = sessions.join(&id.0);
    let session = Session::open(
        home.path(),
        &dir,
        &log,
        Arc::clone(&timed),
        Vec::new(),
        Box::new(std::io::sink()),
    )
    .unwrap();
    let keeper = crate::keeper::Host::idle(Arc::clone(&timed));
    let (paused_tx, paused_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    pause_after_close_arm(move || {
        paused_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    let workspace = std::path::PathBuf::from("/w");
    let closer = std::thread::spawn({
        let home = home.path().to_path_buf();
        let dir = dir.clone();
        move || {
            combine_close_result(
                Ok(0),
                close(session, log, &home, &dir, &workspace, &*clock, &keeper),
            )
            .expect("closing the session succeeds");
            home
        }
    });
    fakes::Deadline::after(Duration::from_secs(10))
        .recv(&paused_rx)
        .expect("the close reaches the post-close pause");
    // The session lock is the archive/row ordering boundary: an archive can
    // acquire it only after the exited row has been published. At this
    // post-socket seam, both the row and the free lock must be visible.
    let lock_free = matches!(
        ::log::try_hold(&dir).expect("probe the session lock after close"),
        ::log::Hold::Held(_)
    );
    let row_published = std::fs::read_to_string(home.path().join("recent.jsonl"))
        .is_ok_and(|rows| rows.lines().count() == 1);
    release_tx.send(()).unwrap();
    let home = closer.join().expect("the close returns");
    assert!(
        lock_free && row_published,
        "`docs/state.md`, \"Sockets\": At exit, `Session::close` in the same file runs the caller's step under `session.lock`, then releases the lock, stops readers, unlinks the socket path and drops its listener. The lock is free and the exited row is visible before the Hub's `session_left` boundary",
    );
    // The row is published exactly once, and the lock is free after it.
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(home.join("recent.jsonl"))
        .unwrap()
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["session_id"], "s_0123456789abcdef");
    assert!(matches!(
        ::log::try_hold(&dir).expect("probe the session lock after close"),
        ::log::Hold::Held(_)
    ));
}

#[test]
fn close_leaves_no_row_for_an_unprompted_session() {
    use super::close;
    use contract::SessionId;
    use doors::Session;

    let home = fakes::TempDir::new("fiber-close-unprompted");
    let sessions = home.path().join("projects/-p/sessions");
    let clock = fakes::clock::FakeClock::new();
    let timed: Arc<dyn contract::clock::Clock> = Arc::clone(&clock) as _;
    let id = SessionId("s_0123456789abcdef".to_owned());
    let log = Arc::new(log::Log::create(&sessions, id.clone(), Arc::clone(&timed)).unwrap());
    let dir = sessions.join(&id.0);
    let session = Session::open(
        home.path(),
        &dir,
        &log,
        Arc::clone(&timed),
        Vec::new(),
        Box::new(std::io::sink()),
    )
    .unwrap();
    let keeper = crate::keeper::Host::idle(Arc::clone(&timed));
    let workspace = std::path::PathBuf::from("/w");

    close(
        session,
        log,
        home.path(),
        &dir,
        &workspace,
        &*clock,
        &keeper,
    )
    .expect("closing the unprompted session succeeds");

    assert!(!dir.exists(), "the unprompted session directory is removed");
    assert!(
        !home.path().join("recent.jsonl").exists(),
        "the removed session leaves no recent row"
    );
}

/// Installs the signals, records a real SIGTERM to this process when
/// `signalled`, then reports an `io_failed` failure and exits with what
/// `report` returns.
#[track_caller]
fn report_child(signalled: bool) {
    fakes::within("report_child", Deadline::after(CHILD_DEADLINE), move || {
        let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
        let signals = doors::Signals::install(clock, None).unwrap();
        let (tx, rx) = mpsc::channel();
        signals.arm(Box::new(move || tx.send(()).unwrap()), Box::new(|| {}));
        if signalled {
            fakes::kill_pid(std::process::id(), "TERM").unwrap();
            Deadline::after(CHILD_DEADLINE)
                .recv(&rx)
                .expect("the signal was recorded before reporting");
        }
        let code = report(&signals, crate::failed(ErrorCode::IoFailed, "x"));
        std::process::exit(code);
    });
}

/// Drives the fake clock for a `finish` under test and rescues it when the
/// code under test diverges, so a mutant fails the test instead of hanging
/// the suite. The driver advances the clock to exactly `until` once `finish`
/// parks (settling the write first when `settle` holds), then resends the
/// post-advance wake until `finish` returns. Clock park registration precedes
/// entry into the condvar wait, leaving a registration-to-wait window where
/// the wake can be lost; the resend closes that window. Any divergence — no
/// park, a wrong park, a bound the advance overshoots, or a `finish` that
/// never returns — marks `rescued` and releases `finish` through the shared flag,
/// and the test fails on `rescued`.
///
/// No wall-clock bound decides a pass: the advance moves on `finish`'s park
/// signal and the watch ends on the test's return signal. The patience
/// bounds only how long a diverged run takes to fail (`docs/testing.md`,
/// "Waits and timeouts").
#[allow(
    clippy::disallowed_methods,
    reason = "the driver observes process time where a fake clock passes vacuously: every wait ends on the code under test (park, return), and the patience bounds only cap how long a diverged run takes to fail"
)]
fn drive_identity_finish(
    clock: Arc<fakes::clock::FakeClock>,
    test_thread: std::thread::ThreadId,
    until: std::time::Instant,
    done: Arc<(Mutex<bool>, Condvar)>,
    rescued: Arc<AtomicBool>,
    returned: mpsc::Receiver<()>,
    settle: bool,
) {
    // Bounded patience for the park: a slow runner only delays the advance,
    // which moves on the first park whatever the wall clock reads.
    const ADVANCE_PAUSE: Duration = Duration::from_secs(10);
    const ADVANCE_PATIENCE: Duration = Duration::from_secs(30);
    const WATCH_RESEND: Duration = Duration::from_millis(10);
    const RESCUE_ROUND: Duration = Duration::from_secs(10);
    let patience = std::time::Instant::now();
    let advanced = loop {
        // The test may return without `finish` ever parking (a wait the
        // mutant removed): leaving then keeps no thread behind.
        if returned.try_recv().is_ok() {
            return;
        }
        let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            clock.try_advance_when_parked(
                Some(until),
                Some(test_thread),
                Duration::from_secs(1),
                ADVANCE_PAUSE,
            )
        }));
        match attempt {
            Ok(Ok(_)) => break true,
            Ok(Err(fakes::clock::Miss::NoPark)) if patience.elapsed() < ADVANCE_PATIENCE => {}
            _ => break false,
        }
    };
    if advanced {
        if settle {
            *support::lock(&done.0) = true;
        }
        let watch = fakes::Deadline::after(Duration::from_secs(25));
        loop {
            done.1.notify_all();
            match watch.within(WATCH_RESEND).recv(&returned) {
                Ok(()) => return,
                Err(mpsc::RecvTimeoutError::Timeout) if watch.left().is_zero() => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    // Releases a diverged `finish` whatever sense its wait uses: most waits
    // release on the set flag, an inverted one on the cleared flag. The test
    // fails on `rescued`, so the rounds only bound a failure's duration.
    for settled in [true, false, true] {
        rescued.store(true, Ordering::SeqCst);
        *support::lock(&done.0) = settled;
        done.1.notify_all();
        if returned.recv_timeout(RESCUE_ROUND).is_ok() {
            return;
        }
    }
}

/// The identity write under test: a log, a workspace nothing reads, and a
/// frozen clock. The returned guard keeps the directories alive; the worker
/// is each test's to assemble, past the `finish` seam under test.
fn identity_write_for_test(
    name: &str,
) -> (
    Arc<super::WorkspaceIdentityWrite>,
    Arc<fakes::clock::FakeClock>,
    fakes::TempDir,
) {
    use contract::SessionId;

    let home = fakes::TempDir::new(name);
    let sessions = home.path().join("projects/-p/sessions");
    let clock = fakes::clock::FakeClock::new();
    let timed: Arc<dyn contract::clock::Clock> = Arc::clone(&clock) as _;
    let id = SessionId("s_0123456789abcdef".to_owned());
    let log = Arc::new(log::Log::create(&sessions, id, Arc::clone(&timed)).unwrap());
    let workspace = home.path().join("workspace");
    (
        Arc::new(super::WorkspaceIdentityWrite::new(log, workspace, timed)),
        clock,
        home,
    )
}

#[test]
fn identity_write_finish_waits_for_a_late_worker_instead_of_cancelling_it() {
    use contract::clock::Clock as _;

    let (write, clock, _home) = identity_write_for_test("main-identity-finish-late");

    // The fake clock is frozen, so this is the same instant `finish`
    // computes its deadline from below.
    let until = clock.now() + Duration::from_secs(1);
    // The driver completes the write only after `finish` parks its
    // one-second wait, so the wait path runs on every run: replacing the
    // wait with an immediate cancel leaves the write unfinished. The joined
    // worker is already done; the driver only moves the fake clock.
    let worker_clock = Arc::clone(&clock);
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let thread_done = Arc::clone(&done);
    let rescued = Arc::new(AtomicBool::new(false));
    let thread_rescued = Arc::clone(&rescued);
    let (returned_tx, returned_rx) = mpsc::channel();
    let test_thread = std::thread::current().id();
    let cancel = Arc::new(AtomicBool::new(false));
    let parked = std::thread::Builder::new()
        .name("fiber-test-identity-parked-worker".to_owned())
        .spawn(|| {})
        .unwrap();
    std::thread::Builder::new()
        .name("fiber-test-identity-driver".to_owned())
        .spawn(move || {
            drive_identity_finish(
                worker_clock,
                test_thread,
                until,
                thread_done,
                thread_rescued,
                returned_rx,
                true,
            );
        })
        .unwrap();
    *support::lock(&write.worker) = Some(super::IdentityWorker {
        cancel: Arc::clone(&cancel),
        done,
        join: parked,
    });

    // `finish` returns once the driver settles it: the return itself ends
    // the test, so no wall-clock wait guards the join and a loaded runner
    // cannot cut it short.
    write.finish();
    // The driver may have left on a diverged run; its exit is recorded in
    // `rescued`, asserted below.
    match returned_tx.send(()) {
        Ok(()) => {}
        Err(_) => {
            // The driver already left: `rescued` says whether it diverged.
        }
    }
    assert!(
        !rescued.load(Ordering::SeqCst),
        "the late write settled without a rescue"
    );
    assert!(
        !cancel.load(Ordering::SeqCst),
        "a worker that finishes inside the one-second wait is not cancelled"
    );
    assert!(
        support::lock(&write.worker).is_none(),
        "finish takes the worker"
    );
}

#[test]
fn identity_write_finish_at_the_exact_second_bound_cancels_without_waiting_again() {
    use contract::clock::Clock as _;

    let (write, clock, _home) = identity_write_for_test("main-identity-finish-bound");

    // The fake clock is frozen, so this is the same instant `finish`
    // computes its deadline from below.
    let until = clock.now() + Duration::from_secs(1);
    // The driver moves the clock to exactly the deadline while `finish`
    // parks it, then wakes it with the write still unfinished: `<` leaves
    // at once, while `<=` waits again. The joined worker is already done;
    // the driver only moves the fake clock.
    let worker_clock = Arc::clone(&clock);
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let thread_done = Arc::clone(&done);
    let rescued = Arc::new(AtomicBool::new(false));
    let thread_rescued = Arc::clone(&rescued);
    let (returned_tx, returned_rx) = mpsc::channel();
    let test_thread = std::thread::current().id();
    let cancel = Arc::new(AtomicBool::new(false));
    let parked = std::thread::Builder::new()
        .name("fiber-test-identity-parked-worker".to_owned())
        .spawn(|| {})
        .unwrap();
    std::thread::Builder::new()
        .name("fiber-test-identity-driver".to_owned())
        .spawn(move || {
            drive_identity_finish(
                worker_clock,
                test_thread,
                until,
                thread_done,
                thread_rescued,
                returned_rx,
                false,
            );
        })
        .unwrap();
    *support::lock(&write.worker) = Some(super::IdentityWorker {
        cancel: Arc::clone(&cancel),
        done: Arc::clone(&done),
        join: parked,
    });

    // `finish` returns without a second wait: the clock reads exactly the
    // deadline with the write still unfinished, so the return itself ends
    // the test and a loaded runner cannot cut it short.
    write.finish();
    // The driver may have left on a diverged run; its exit is recorded in
    // `rescued`, asserted below.
    match returned_tx.send(()) {
        Ok(()) => {}
        Err(_) => {
            // The driver already left: `rescued` says whether it diverged.
        }
    }
    assert!(
        !rescued.load(Ordering::SeqCst),
        "the bound settled without a rescue"
    );
    assert_eq!(
        clock.now(),
        until,
        "the bound cancels at exactly the deadline, moving no further time"
    );
    assert!(
        !*support::lock(&done.0),
        "the write is still unfinished when the bound cancels it"
    );
    assert!(
        cancel.load(Ordering::SeqCst),
        "reaching the one-second bound with no write cancels the worker"
    );
    assert!(
        support::lock(&write.worker).is_none(),
        "finish takes the worker"
    );
}

/// A clean close must never be recorded as a crash when the hub's summary
/// connection arrives after the readers stop and before `fiber_exited`.
#[test]
fn a_hub_connection_ended_before_fiber_exited_is_not_a_crash() {
    use super::close;
    use contract::SessionId;
    use doors::Session;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    let home = fakes::TempDir::new("fiber-hub-early-eof");
    let sessions = home.path().join("projects/-p/sessions");
    let clock = fakes::clock::FakeClock::new();
    let timed: Arc<dyn contract::clock::Clock> = Arc::clone(&clock) as _;

    // A hub on a clock that never moves scans `run/` once, before the
    // session exists, so it first follows the session at the `close`.
    let hub_home = home.path().to_path_buf();
    let hub_clock = Arc::clone(&timed);
    std::thread::spawn(move || {
        let environments =
            hub::Environments::new(vec![("SHELL".into(), "/bin/sh".into())], &hub_home);
        let seam = Arc::new(crate::configure::Seam::new(hub_home.clone()));
        hub::serve(
            &hub_home,
            config::normalize_startup_tree,
            hub::Mode::OnDemand,
            || {
                Ok(hub::Settings {
                    idle_exit: Duration::from_secs(3600),
                    keep_exited: 10,
                    level: ::log::diag::Level::Info,
                    port: None,
                })
            },
            "test",
            None,
            Arc::new(hub::SpawnStarter::new(
                std::path::PathBuf::from("/bin/false"),
                Arc::clone(&environments),
            )),
            hub_clock,
            environments,
            seam as Arc<dyn hub::Machine>,
            None,
        )
    });
    let socket = home.path().join("run/hub");
    let bind = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let mut client = loop {
        if let Ok(stream) = UnixStream::connect(&socket) {
            break stream;
        }
        assert!(!bind.left().is_zero(), "the hub binds run/hub");
        std::thread::yield_now();
    };
    let reader = client.try_clone().unwrap();
    let (line_tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                return;
            }
        }
    });
    let read_until = |wanted: &dyn Fn(&serde_json::Value) -> bool| {
        let deadline = fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN);
        loop {
            let line = deadline.recv(&lines).expect("the wanted hub line");
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            if wanted(&value) {
                return value;
            }
        }
    };
    // `sessions` answers only after the first scan of `run/`.
    writeln!(client, r#"{{"id":"c_feed","command":"feed"}}"#).unwrap();
    writeln!(client, r#"{{"id":"c_list","command":"sessions"}}"#).unwrap();
    read_until(&|line| line.to_string().contains("c_list"));

    let id = SessionId("s_0123456789abcdef".to_owned());
    let log = Arc::new(::log::Log::create(&sessions, id.clone(), Arc::clone(&timed)).unwrap());
    log.append(
        &contract::events::Event::TurnStarted(contract::events::TurnStarted { input: Vec::new() }),
        None,
        None,
    )
    .unwrap();
    let dir = sessions.join(&id.0);
    let session = Session::open(
        home.path(),
        &dir,
        &log,
        Arc::clone(&timed),
        Vec::new(),
        Box::new(std::io::sink()),
    )
    .unwrap();

    let mut forwarding = None;
    session
        .run(Vec::new(), Arc::new(|| false), |_inbox| {
            // Establish the relay before quiescing, but not the hub's summary
            // follower: the frozen scanner cannot discover this session.
            writeln!(client, r#"{{"id":"c_probe","command":"subscribe","session_id":"{}","args":{{"level":"summary"}}}}"#, id.0).unwrap();
            read_until(&|line| line.to_string().contains("c_probe"));

            session.quiesce();
            // Observe the summary subscription on a one-connection socket
            // proxy. Reading its line proves the hub has already captured the
            // log offset from which it will classify this run's exit. No
            // elapsed time decides when the exit marker may be appended.
            let socket = home.path().join("run").join(&id.0);
            let backing = home.path().join("run/backing");
            std::fs::rename(&socket, &backing).unwrap();
            let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            let (connected_tx, connected) = std::sync::mpsc::channel();
            forwarding = Some(std::thread::spawn(move || {
                let (mut hub, _) = listener.accept().unwrap();
                hub.set_read_timeout(Some(fakes::MUST_SUCCEED_WITHIN)).unwrap();
                let mut line = String::new();
                BufReader::new(hub.try_clone().unwrap()).read_line(&mut line).unwrap();
                assert!(line.contains("c_hub_feed_"), "the summary connection: {line}");
                let mut target = UnixStream::connect(backing).unwrap();
                target.set_read_timeout(Some(fakes::MUST_SUCCEED_WITHIN)).unwrap();
                target.write_all(line.as_bytes()).unwrap();
                connected_tx.send(()).unwrap();
                match std::io::copy(&mut target, &mut hub) {
                    Ok(_) => {}
                    // An unread subscription may be reset when close drops
                    // the held socket. Either EOF or reset ends the proxy;
                    // the hub must still classify from the durable log.
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
                    Err(error) => panic!("forwarding the summary: {error}"),
                }
                hub.shutdown(std::net::Shutdown::Both).unwrap();
            }));
            writeln!(
                client,
                r#"{{"id":"c_close","command":"close","session_id":"{}"}}"#,
                id.0
            )
            .unwrap();
            // Twice the floor: this wait contains the proxy's socket waits.
            fakes::Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN)
                .recv(&connected)
                .expect("the hub connected after quiesce");
            Ok(())
        })
        .expect("the session serves");

    log.append(
        &contract::events::Event::FiberExited(contract::events::FiberExited {
            exit_code: 0,
            usage: Default::default(),
            final_message: None,
            error: None,
            suspended_on: None,
            questions: None,
        }),
        None,
        None,
    )
    .unwrap();
    let keeper = crate::keeper::Host::idle(Arc::clone(&timed));
    let workspace = std::path::PathBuf::from("/w");
    close(
        session,
        log,
        home.path(),
        &dir,
        &workspace,
        &*clock,
        &keeper,
    )
    .expect("closing the session succeeds");

    forwarding.unwrap().join().unwrap();
    let left = read_until(&|line| line["kind"] == "session_left");
    assert_eq!(left["payload"]["how"], "exited", "{left}");
    let rows = std::fs::read_to_string(home.path().join("recent.jsonl")).unwrap();
    let newest: serde_json::Value = serde_json::from_str(rows.lines().last().unwrap()).unwrap();
    assert_eq!(newest["session_id"], id.0);
    assert_eq!(newest["how"], "exited", "{rows}");
    assert!(
        !left.to_string().contains("crashed") && !rows.contains("crashed"),
        "a cleanly closed session is recorded as crashed:\nsession_left: {left}\nrecent.jsonl:\n{rows}"
    );
}

#[test]
fn a_rewinds_early_tools_list_is_its_parents() {
    let info = |name: &str| contract::events::ToolInfo {
        name: name.to_owned(),
        source: contract::events::ToolSource::Builtin,
        state: contract::events::ToolState::Full,
        bytes: 1,
        tokens: None,
    };
    let listed = |modes: &r#loop::ToolModes, parent| {
        let (infos, built_in_off) =
            super::early_tools(vec![info("read"), info("write")], modes, parent);
        let names: Vec<_> = infos.into_iter().map(|info| info.name).collect();
        (names, built_in_off)
    };
    let off = r#loop::ToolModes {
        tools: [("read".to_owned(), r#loop::ToolMode::Off)].into(),
        ..Default::default()
    };
    let on = r#loop::ToolModes::default();
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    let both = (false, names(&["read", "write"]));
    assert_eq!(
        listed(&off, Some(&both)),
        (vec!["read".into(), "write".into()], false)
    );
    let without = (true, names(&["write"]));
    assert_eq!(listed(&on, Some(&without)), (vec!["write".into()], true));
    assert_eq!(listed(&off, None), (vec!["write".into()], true));
}
