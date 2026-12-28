//! Tests for the resume helpers: which recorded worktree a resume enters,
//! whether it is recreated, and that a startup failure ends the isolation
//! before it is reported.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::cell::RefCell;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use contract::SessionId;
use contract::events::{
    Empty, Event, ExtensionStateSet, FiberExited, FiberStarted, OnFork, Parent, Rewind,
    SessionStarted, Variables, VariablesSource,
};
use contract::shapes::{Point, Worktree};
use contract::{ErrorCode, JobId, Seq, clock::Clock, shapes::Failure};
use log::Log;
use serde_json::{Value, json};

use super::{
    chain_seed, enter, enter_worktree, finish, fork_seed, recorded_env, recorded_worktree,
    recreatable, remove_explicitly_replaced, remove_ignored_notice_paths,
    remove_ignored_saved_paths, remove_nested_path, remove_saved_path, reviewer_mode_overrides,
};
use crate::failed;
use crate::session_command::ResumeStart;

#[test]
fn remove_ignored_notice_paths_reports_dotted_and_object_paths_only_for_run_notices() {
    let dotted_notice = contract::events::Notice {
        code: ErrorCode::ConfigKeyIgnored,
        message: "-c: ignored `compaction.typo`, which this Fiber does not know.".to_owned(),
        extension: None,
    };
    let mut dotted = vec![
        "compaction.tokens=200000".to_owned(),
        "compaction.typo=true".to_owned(),
    ];
    assert_eq!(
        remove_ignored_notice_paths(&mut dotted, &dotted_notice),
        vec![vec!["compaction".to_owned(), "typo".to_owned()]]
    );
    assert_eq!(dotted, ["compaction.tokens=200000"]);

    let object_notice = contract::events::Notice {
        code: ErrorCode::ConfigKeyIgnored,
        message: "-c: ignored `compaction.typo`, which this Fiber does not know.".to_owned(),
        extension: None,
    };
    let mut object = vec![r#"compaction={"tokens":200000,"typo":"ignored"}"#.to_owned()];
    assert_eq!(
        remove_ignored_notice_paths(&mut object, &object_notice),
        vec![vec!["compaction".to_owned(), "typo".to_owned()]]
    );
    assert_eq!(object, [r#"compaction={"tokens":200000}"#]);

    let other_notice = contract::events::Notice {
        code: ErrorCode::ConfigKeyIgnored,
        message: "config.json: ignored `future`, which this Fiber does not know.".to_owned(),
        extension: None,
    };
    let mut unchanged = vec!["compaction.tokens=200000".to_owned()];
    assert!(remove_ignored_notice_paths(&mut unchanged, &other_notice).is_empty());
    assert_eq!(unchanged, ["compaction.tokens=200000"]);
}

#[test]
fn remove_explicit_object_override_replaces_saved_children() {
    let mut saved = vec![
        "sandbox.enabled=true".to_owned(),
        "compaction.tokens=200000".to_owned(),
    ];

    remove_explicitly_replaced(
        &mut saved,
        &[r#"sandbox={"enabled":false,"strict":true}"#.to_owned()],
    );

    assert_eq!(saved, ["compaction.tokens=200000"]);
}

#[test]
fn remove_ignored_saved_paths_reports_matches_in_saved_order() {
    let mut saved = vec![
        "sandbox.enabled=true".to_owned(),
        "sandbox.strict=false".to_owned(),
        "compaction.tokens=200000".to_owned(),
    ];

    assert_eq!(
        remove_ignored_saved_paths(&mut saved, &["sandbox".to_owned()]),
        vec![
            vec!["sandbox".to_owned(), "enabled".to_owned()],
            vec!["sandbox".to_owned(), "strict".to_owned()],
        ]
    );
    assert_eq!(saved, ["compaction.tokens=200000"]);
}

#[test]
fn resume_restores_recorded_overrides_before_resume_overrides() {
    let home = fakes::TempDir::new("main-resume-start-overrides");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let log = Log::create(&sessions, id, clock).unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted {
            overrides: vec!["compaction.tokens=200000".to_owned()],
            ..SessionStarted::new(
                "/workspace".to_owned(),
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

    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };
    let (overrides, notices) = super::restore_run_overrides(
        &dir,
        vec!["compaction.tokens=100000".to_owned()],
        sources.clone(),
    )
    .unwrap();

    // Lifecycle restores recorded settings before applying explicit resume-time values
    // (`docs/invocation.md`, "Lifecycle").
    assert_eq!(
        overrides,
        ["compaction.tokens=200000", "compaction.tokens=100000"]
    );
    assert!(notices.is_empty());
    let config = config::Config::load(config::Sources {
        overrides,
        ..sources
    })
    .unwrap();
    assert_eq!(
        config.get("compaction.tokens", None).unwrap().0,
        json!(100000)
    );
}

#[test]
fn resume_refuses_invalid_recorded_sandbox_but_explicit_value_replaces_it() {
    let home = fakes::TempDir::new("main-resume-refused-sandbox-override");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with_start_overrides(
        &dir,
        vec![r#"sandbox={"enabled":"resume-private-value"}"#.to_owned()],
    );
    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };

    let failure = super::restore_run_overrides(&dir, Vec::new(), sources.clone()).unwrap_err();
    assert_eq!(failure.code, ErrorCode::ConfigInvalid);
    assert!(failure.message.contains("sandbox.enabled"));
    assert!(
        !failure.message.contains("resume-private-value"),
        "the refusal names the key, never its value: {}",
        failure.message
    );

    let (overrides, notices) = super::restore_run_overrides(
        &dir,
        vec!["sandbox.enabled=true".to_owned()],
        sources.clone(),
    )
    .unwrap();
    assert!(notices.is_empty());
    let config = config::Config::load(config::Sources {
        overrides,
        ..sources
    })
    .unwrap();
    assert_eq!(config.get("sandbox.enabled", None).unwrap().0, json!(true));
}

#[test]
fn resume_handles_a_legacy_start_without_override_data() {
    let home = fakes::TempDir::new("main-resume-legacy-start-overrides");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    let _log = session_with_start_overrides(&dir, Vec::new());
    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };

    let (overrides, notices) =
        super::restore_run_overrides(&dir, vec!["compaction.tokens=100000".to_owned()], sources)
            .unwrap();

    assert_eq!(overrides, ["compaction.tokens=100000"]);
    assert!(notices.is_empty());
}

#[test]
fn resume_skips_refused_non_sandbox_override_without_leaking_its_value() {
    let home = fakes::TempDir::new("main-resume-refused-run-override");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with_start_overrides(
        &dir,
        vec![r#"compaction={"tokens":"resume-private-value","enabled":false}"#.to_owned()],
    );
    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };

    let (overrides, notices) =
        super::restore_run_overrides(&dir, Vec::new(), sources.clone()).unwrap();

    assert_eq!(overrides, [r#"compaction={"enabled":false}"#]);
    // Lifecycle says a skipped saved value writes a `config_invalid` notice
    // (`docs/invocation.md`, "Lifecycle").
    assert_eq!(notices.len(), 1, "one refusal creates one notice");
    assert_eq!(notices[0].code, ErrorCode::ConfigInvalid);
    assert!(notices[0].message.contains("compaction.tokens"));
    assert!(
        !notices[0].message.contains("resume-private-value"),
        "a refusal notice never contains its value: {}",
        notices[0].message
    );
    let config = config::Config::load(config::Sources {
        overrides,
        ..sources
    })
    .unwrap();
    assert_eq!(
        config.get("compaction.enabled", None).unwrap().0,
        json!(false)
    );
}

#[test]
fn resume_rejects_an_ignored_recorded_sandbox_key() {
    let home = fakes::TempDir::new("main-resume-ignored-sandbox-override");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with_start_overrides(
        &dir,
        vec![r#"sandbox={"enabled":true,"typo":"resume-private-value"}"#.to_owned()],
    );
    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };

    let failure = super::restore_run_overrides(&dir, Vec::new(), sources).unwrap_err();

    assert_eq!(failure.code, ErrorCode::ConfigInvalid);
    assert!(failure.message.contains("sandbox.typo"));
    assert!(
        !failure.message.contains("resume-private-value"),
        "the refusal names the key, never its value: {}",
        failure.message
    );
}

#[test]
fn an_explicit_same_key_replaces_an_ignored_recorded_sandbox_key() {
    let home = fakes::TempDir::new("main-resume-replaced-ignored-sandbox-override");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with_start_overrides(
        &dir,
        vec![r#"sandbox={"enabled":true,"typo":"recorded-private-value"}"#.to_owned()],
    );
    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };

    let (overrides, notices) = super::restore_run_overrides(
        &dir,
        vec!["sandbox.typo=explicit-private-value".to_owned()],
        sources,
    )
    .unwrap();

    assert_eq!(
        overrides,
        [
            r#"sandbox={"enabled":true}"#,
            "sandbox.typo=explicit-private-value"
        ]
    );
    assert!(notices.is_empty());
}

#[test]
fn resume_skips_ignored_non_sandbox_key_inside_an_object_override() {
    let home = fakes::TempDir::new("main-resume-ignored-object-override");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with_start_overrides(
        &dir,
        vec![r#"compaction={"tokens":200000,"typo":"resume-private-value"}"#.to_owned()],
    );
    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };

    let (overrides, notices) =
        super::restore_run_overrides(&dir, Vec::new(), sources.clone()).unwrap();

    assert_eq!(overrides, [r#"compaction={"tokens":200000}"#]);
    // Lifecycle says a skipped saved value writes a `config_invalid` notice
    // (`docs/invocation.md`, "Lifecycle").
    assert_eq!(notices.len(), 1, "one ignored saved key creates one notice");
    assert_eq!(notices[0].code, ErrorCode::ConfigInvalid);
    assert!(notices[0].message.contains("compaction.typo"));
    assert!(
        !notices[0].message.contains("resume-private-value"),
        "a skipped-setting notice never contains its value: {}",
        notices[0].message
    );
    let config = config::Config::load(config::Sources {
        overrides,
        ..sources
    })
    .unwrap();
    assert_eq!(
        config.get("compaction.tokens", None).unwrap().0,
        json!(200000)
    );
}

#[test]
fn resume_skips_ignored_key_whose_name_only_begins_with_sandbox() {
    let home = fakes::TempDir::new("main-resume-sandbox-prefix-override");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log =
        session_with_start_overrides(&dir, vec!["sandboxer.typo=resume-private-value".to_owned()]);
    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };

    let (overrides, notices) = super::restore_run_overrides(&dir, Vec::new(), sources).unwrap();

    assert!(overrides.is_empty());
    // Lifecycle says a skipped saved value writes a `config_invalid` notice
    // (`docs/invocation.md`, "Lifecycle").
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ConfigInvalid);
    assert!(notices[0].message.contains("sandboxer.typo"));
    assert!(!notices[0].message.contains("resume-private-value"));
}

#[test]
fn resume_drops_tracked_leaves_inside_object_overrides() {
    let home = fakes::TempDir::new("main-resume-tracked-object-overrides");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with_start_overrides(
        &dir,
        vec![
            "model=acme/start".to_owned(),
            "thinking=high".to_owned(),
            "reviewer.enabled=false".to_owned(),
            r#"reviewer={"enabled":false,"model":"acme/reviewer"}"#.to_owned(),
            r#"providers={"x":{"credential":"work","reviewer_model":"acme/reviewer"}}"#.to_owned(),
            r#"models={"acme/model":{"thinking":"high","compaction":{"tokens":12}}}"#.to_owned(),
            "compaction.tokens=200000".to_owned(),
        ],
    );

    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };
    let overrides = super::filtered_saved_overrides(&dir, &[], sources)
        .unwrap()
        .0;

    assert_eq!(
        overrides,
        [
            r#"reviewer={"model":"acme/reviewer"}"#,
            r#"providers={"x":{"reviewer_model":"acme/reviewer"}}"#,
            r#"models={"acme/model":{"compaction":{"tokens":12}}}"#,
            "compaction.tokens=200000",
        ]
    );

    let explicit = vec![
        "model=acme/resume".to_owned(),
        "thinking=low".to_owned(),
        "providers.x.credential=resume".to_owned(),
        "reviewer.enabled=false".to_owned(),
    ];
    let sources = config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("resume-overrides").unwrap(),
        overrides: Vec::new(),
    };
    let (resumed, notices) =
        super::restore_run_overrides(&dir, explicit.clone(), sources.clone()).unwrap();
    assert!(notices.is_empty());
    assert_eq!(&resumed[resumed.len() - explicit.len()..], explicit);
    let config = config::Config::load(config::Sources {
        overrides: resumed.clone(),
        ..sources
    })
    .unwrap();
    assert_eq!(config.get("model", None).unwrap().0, json!("acme/resume"));
    assert_eq!(config.get("thinking", None).unwrap().0, json!("low"));
    assert_eq!(
        config.get("providers.x.credential", None).unwrap().0,
        json!("resume")
    );
    let reviewer = super::reviewer_mode_overrides(&dir, resumed).unwrap();
    assert_eq!(
        reviewer.last().map(String::as_str),
        Some("reviewer.enabled=true")
    );
}

#[test]
fn resume_reviewer_mode_comes_from_the_initial_process_not_resume_flags() {
    for (initially_enabled, resume_flag) in [(true, false), (false, true)] {
        let home = fakes::TempDir::new("main-resume-reviewer-mode");
        let sessions = home.path().join("sessions");
        let dir = sessions.join("s_0123456789abcdef");
        let log = reviewer_mode_session(&dir);
        if !initially_enabled {
            log.append(&Event::ReviewerDisabled(Empty {}), None, None)
                .unwrap();
        }
        append_reviewer_mode_preamble(&log);
        log.append(
            &Event::FiberExited(FiberExited {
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
        if initially_enabled {
            // An older resume could have written this from its own config;
            // it must not replace the mode set at session creation.
            log.append(&Event::ReviewerDisabled(Empty {}), None, None)
                .unwrap();
        }

        let overrides =
            reviewer_mode_overrides(&dir, vec![format!("reviewer.enabled={resume_flag}")]).unwrap();
        assert_eq!(
            overrides.last().map(String::as_str),
            Some(if initially_enabled {
                "reviewer.enabled=true"
            } else {
                "reviewer.enabled=false"
            }),
            "resume configuration cannot replace the initial mode"
        );
    }
}

#[test]
fn resume_reviewer_mode_ignores_disabled_marker_after_initial_preamble() {
    let home = fakes::TempDir::new("main-resume-reviewer-preamble");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    let log = reviewer_mode_session(&dir);
    append_reviewer_mode_preamble(&log);
    log.append(&Event::ReviewerDisabled(Empty {}), None, None)
        .unwrap();

    let overrides = reviewer_mode_overrides(&dir, Vec::new()).unwrap();
    assert_eq!(
        overrides.last().map(String::as_str),
        Some("reviewer.enabled=true")
    );
}

#[test]
fn resume_reviewer_mode_ignores_a_marker_after_a_resumed_start() {
    let home = fakes::TempDir::new("main-resume-reviewer-generation");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    let log = reviewer_mode_session(&dir);
    log.append(
        &Event::FiberStarted(FiberStarted {
            version: "test".to_owned(),
            resumed: true,
            gone: Vec::new(),
        }),
        None,
        None,
    )
    .unwrap();
    log.append(&Event::ReviewerDisabled(Empty {}), None, None)
        .unwrap();

    let overrides = reviewer_mode_overrides(&dir, Vec::new()).unwrap();
    assert_eq!(
        overrides.last().map(String::as_str),
        Some("reviewer.enabled=true")
    );
}

fn append_reviewer_mode_preamble(log: &Log) {
    log.append(
        &Event::PreambleBuilt(contract::events::PreambleBuilt {
            built_in_off: false,
            script_only: Vec::new(),
            reason: contract::events::PreambleReason::Start,
            model: "scripted/test".to_owned(),
            context_window: 1,
            trigger_at: None,
            budget: None,
            thinking: None,
            tool_choice: "auto".to_owned(),
            cache_lifetime: contract::events::CacheLifetime::FiveMinutes,
            credential: None,
            system_prompt: String::new(),
            tools: Vec::new(),
            replaced: Vec::new(),
        }),
        None,
        None,
    )
    .unwrap();
}

fn reviewer_mode_session(dir: &Path) -> Log {
    let sessions = dir.parent().unwrap().to_path_buf();
    let id = SessionId(dir.file_name().unwrap().to_string_lossy().into_owned());
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let log = Log::create(&sessions, id, Arc::clone(&clock)).unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted::new(
            "/nowhere".to_owned(),
            Variables {
                path: "/usr/bin:/bin".to_owned(),
                names: Vec::new(),
                source: VariablesSource::Inherited,
            },
        )),
        None,
        None,
    )
    .unwrap();
    log.append(
        &Event::FiberStarted(FiberStarted {
            version: "test".to_owned(),
            resumed: false,
            gone: Vec::new(),
        }),
        None,
        None,
    )
    .unwrap();
    log
}

#[test]
fn keeper_acquiring_the_lock_after_precheck_is_refused_without_attach() {
    use std::sync::mpsc;
    use std::time::Duration;
    let home = fakes::TempDir::new("main-keeper-resume-race");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    drop(session_with(&dir, None));
    let clock = fakes::clock::FakeClock::new();
    let (observed, early) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (send, result) = mpsc::channel();
    let worker_sessions = sessions.clone();
    let worker_clock = clock.clone();
    let worker_home = home.path().to_path_buf();
    std::thread::spawn(move || {
        super::before_resume_open(move || {
            observed.send(()).unwrap();
            fakes::Deadline::after(Duration::from_secs(10))
                .recv(&released)
                .unwrap();
        });
        let mut attached = 0;
        let result = super::open_or_attach(
            &worker_home,
            &worker_sessions,
            SessionId("s_0123456789abcdef".into()),
            worker_clock,
            |_| {
                attached += 1;
                7
            },
        );
        send.send((result.err(), attached)).unwrap();
    });
    fakes::Deadline::after(Duration::from_secs(10))
        .recv(&early)
        .unwrap();
    let (published, held) = mpsc::channel();
    std::thread::spawn(move || {
        published
            .send(
                Log::open_as(
                    &sessions,
                    SessionId("s_0123456789abcdef".into()),
                    clock,
                    "keeper 4242",
                )
                .unwrap(),
            )
            .unwrap();
    });
    let _keeper = fakes::Deadline::after(Duration::from_secs(10))
        .recv(&held)
        .unwrap();
    release.send(()).unwrap();
    let (code, attached) = fakes::Deadline::after(Duration::from_secs(10))
        .recv(&result)
        .unwrap();
    assert_eq!(code, Some(1));
    assert_eq!(
        attached, 0,
        "the Held branch must recheck the live keeper label"
    );
}

#[test]
fn keeper_precheck_allows_pid_attach_and_stale_unlocked_recovery() {
    use std::time::Duration;
    let home = fakes::TempDir::new("main-keeper-resume-controls");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    let held = session_with(&dir, None);
    let (send, result) = std::sync::mpsc::channel();
    let worker_sessions = sessions.clone();
    let worker_home = home.path().to_path_buf();
    std::thread::spawn(move || {
        let mut attached = 0;
        let result = super::open_or_attach(
            &worker_home,
            &worker_sessions,
            SessionId("s_0123456789abcdef".into()),
            fakes::clock::FakeClock::new(),
            |_| {
                attached += 1;
                7
            },
        );
        send.send((result.err(), attached)).unwrap();
    });
    let (code, attached) = fakes::Deadline::after(Duration::from_secs(10))
        .recv(&result)
        .unwrap();
    assert_eq!((code, attached), (Some(7), 1));
    drop(held);
    std::fs::write(dir.join("session.lock"), "keeper 4242\n").unwrap();
    let (send, result) = std::sync::mpsc::channel();
    let worker_home = home.path().to_path_buf();
    std::thread::spawn(move || {
        let mut attached = 0;
        let result = super::open_or_attach(
            &worker_home,
            &sessions,
            SessionId("s_0123456789abcdef".into()),
            fakes::clock::FakeClock::new(),
            |_| {
                attached += 1;
                7
            },
        );
        send.send((result.is_ok(), attached)).unwrap();
    });
    assert_eq!(
        fakes::Deadline::after(Duration::from_secs(10))
            .recv(&result)
            .unwrap(),
        (true, 0)
    );
}

fn session_with_start_overrides(dir: &Path, overrides: Vec<String>) -> Log {
    let sessions = dir.parent().unwrap().to_path_buf();
    let id = SessionId(dir.file_name().unwrap().to_string_lossy().into_owned());
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let log = Log::create(&sessions, id, clock).unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted {
            overrides,
            ..SessionStarted::new(
                "/workspace".to_owned(),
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
    log
}

/// A session directory whose first line is `session_started` with
/// `worktree`, holding its lock as a live session would.
fn session_with(dir: &Path, worktree: Option<Worktree>) -> Log {
    let sessions = dir.parent().unwrap().to_path_buf();
    let id = SessionId(dir.file_name().unwrap().to_string_lossy().into_owned());
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let log = Log::create(&sessions, id, Arc::clone(&clock)).unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree,
            supervised: false,
            ..SessionStarted::new(
                "/nowhere".to_owned(),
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
    // One `fiber_started` per simulated process generation, as the original
    // session and one resume each write (`docs/invocation.md`, "Lifecycle"):
    // the log under test has the envelopes the version reader reads.
    for _ in 0..2 {
        log.append(
            &Event::FiberStarted(FiberStarted {
                version: "test".to_owned(),
                resumed: true,
                gone: Vec::new(),
            }),
            None,
            None,
        )
        .unwrap();
    }
    log
}

/// Rewrites the `occurrence`th `fiber_started` line's (0-based)
/// `schema_version` token from `from` to `to` (e.g. `"1"` to `"x"`) with
/// one equal-length `replacen`, so the file length never moves and the
/// log stays a mixed-version history. A non-JSON token such as a bare
/// `x` fails the line parse, which is exactly the reader's `Err` arm.
fn forge_fiber_started_version(dir: &Path, occurrence: usize, from: &str, to: &str) {
    assert_eq!(from.len(), to.len(), "the forge keeps the file length");
    let current = format!("\"schema_version\":{from}");
    let forged = format!("\"schema_version\":{to}");
    let path = dir.join("events.jsonl");
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(before.ends_with('\n'), "the log ends on a complete line");
    let mut lines: Vec<String> = before.lines().map(str::to_owned).collect();
    let targets: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            serde_json::from_str::<Value>(line).is_ok_and(|line| line["kind"] == "fiber_started")
        })
        .map(|(index, _)| index)
        .collect();
    assert_eq!(targets.len(), 2, "the log holds two `fiber_started` lines");
    assert!(
        occurrence < targets.len(),
        "the forged occurrence exists: {occurrence} of {}",
        targets.len()
    );
    let at = targets[occurrence];
    let replaced = lines[at].replacen(&current, &forged, 1);
    assert_ne!(lines[at], replaced, "the forged line carries {current}");
    lines[at] = replaced;
    let after = lines.join("\n") + "\n";
    assert_eq!(after.len(), before.len(), "the forge changes no length");
    std::fs::write(&path, after).unwrap();
}

/// A rebuilt worktree names the changed files it lacks, and no file it
/// holds or one outside it.
#[test]
fn gone_changes_names_the_workspace_files_that_are_missing() {
    let home = fakes::TempDir::new("main-resume-gone");
    let workspace = home.path().join("tree");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("kept.txt"), "x").unwrap();
    let dir = home.path().join("sessions").join("s_0123456789abcdef");
    let log = session_with(&dir, None);
    let change = |path: std::path::PathBuf| json!({"path": path, "added": 1, "removed": 0});
    let done: contract::events::ToolCallCompleted = serde_json::from_value(json!({
        "status": "completed", "content": [], "changes": [
            change(workspace.join("kept.txt")),
            change(workspace.join("lost.txt")),
            change(home.path().join("elsewhere.txt")),
        ],
    }))
    .unwrap();
    log.append(
        &Event::ToolCallCompleted(done),
        Some(contract::TurnId("t_1".to_owned())),
        Some(contract::ActionId("a_1".to_owned())),
    )
    .unwrap();
    assert_eq!(
        super::gone_changes(&dir, &workspace),
        [workspace.join("lost.txt").to_string_lossy()]
    );
}

#[test]
fn keeper_schema_version_names_the_latest_in_a_mixed_history() {
    let home = fakes::TempDir::new("main-resume-version-mixed");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    let _log = session_with(&dir, None);
    let next = u64::from(contract::SCHEMA_VERSION) + 1;
    forge_fiber_started_version(
        &dir,
        1,
        &contract::SCHEMA_VERSION.to_string(),
        &next.to_string(),
    );
    assert_eq!(
        super::keeper_schema_version(&dir),
        Some(next),
        "a `[v1, v2]` history declines naming the latest"
    );
}

#[test]
fn keeper_schema_version_refusal_names_the_keepers_version() {
    let mut fixture = Fixture::spawn("main-resume-version-refusal", Keeper::HoldOnly);
    fixture.wait_bound();
    let next = u64::from(contract::SCHEMA_VERSION) + 1;
    forge_fiber_started_version(
        &fixture.dir,
        1,
        &contract::SCHEMA_VERSION.to_string(),
        &next.to_string(),
    );
    // A keeper-held lock at an unreadable version declines instead of
    // attaching: the lock is held through the resume's failed open.
    let (result, attached) = fixture.spawn_open();
    assert_eq!(result.err(), Some(1), "a refused resume exits 1");
    assert_eq!(attached, 0, "a keeper-held lock never attaches");
    // The refusal built from that version names the keeper's version.
    let keeper = log::Error::Held {
        session: fixture.id.0.clone(),
        holder: "keeper 4242".to_owned(),
    };
    let failure = super::keeper_refusal(&fixture.dir, &fixture.id, keeper);
    let mismatch = doors::SessionError::VersionMismatch {
        id: fixture.id.clone(),
        version: next,
    };
    assert_eq!(failure.code, ErrorCode::SessionHeld);
    assert_eq!(failure.code, mismatch.code());
    assert_eq!(failure.message, mismatch.to_string());
    fixture.release_hold();
    let (_seen, held) = fixture.keeper_out();
    assert!(held.is_some(), "the returned lock outlives the keeper");
    assert_eq!(
        log::lock_label(&fixture.dir).as_deref(),
        Some("keeper 4242"),
        "the keeper still holds the lock past its completion"
    );
}

#[test]
fn keeper_schema_version_ignores_a_forged_first_line() {
    let home = fakes::TempDir::new("main-resume-version-reverse");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with(&dir, None);
    forge_fiber_started_version(
        &dir,
        0,
        &contract::SCHEMA_VERSION.to_string(),
        &(u64::from(contract::SCHEMA_VERSION) + 1).to_string(),
    );
    assert_eq!(
        super::keeper_schema_version(&dir),
        Some(u64::from(contract::SCHEMA_VERSION)),
        "a `[v2, v1]` history reports the latest readable version"
    );
    // The refusal stays the bare `Held` and never names the forged first.
    let keeper = log::Error::Held {
        session: id.0.clone(),
        holder: "keeper 4242".to_owned(),
    };
    let failure = super::keeper_refusal(&dir, &id, keeper);
    assert_eq!(failure.code, ErrorCode::SessionHeld);
    assert_eq!(
        failure.message,
        log::Error::Held {
            session: id.0.clone(),
            holder: "keeper 4242".to_owned(),
        }
        .to_string(),
        "a readable latest keeps today's bare refusal"
    );
}

#[test]
fn keeper_schema_version_falls_back_without_a_parseable_version() {
    let home = fakes::TempDir::new("main-resume-version-unparseable");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with(&dir, None);
    // The earlier `fiber_started` line still parses at this build's
    // version while the latest carries a bare `x`: invalid JSON fails
    // the line parse, which is exactly the reader's `Err` arm, so no
    // keeper version can be named even though an earlier line parsed.
    forge_fiber_started_version(&dir, 1, &contract::SCHEMA_VERSION.to_string(), "x");
    assert_eq!(
        super::keeper_schema_version(&dir),
        None,
        "an unparseable latest clears an earlier version"
    );
    let keeper = log::Error::Held {
        session: id.0.clone(),
        holder: "keeper 4242".to_owned(),
    };
    let failure = super::keeper_refusal(&dir, &id, keeper);
    assert_eq!(failure.code, ErrorCode::SessionHeld);
    assert_eq!(
        failure.message,
        log::Error::Held {
            session: id.0.clone(),
            holder: "keeper 4242".to_owned(),
        }
        .to_string(),
        "no version to name keeps today's bare refusal"
    );
}

/// The hub path's `Held` decision beside the ask path's keeper decision
/// on one log: readable and forged-latest. Both call sites share the
/// helper, so a keeper-held lock declines identically through either.
fn parity_failures(sessions: &Path, id: &SessionId, dir: &Path) -> (Failure, Failure) {
    let held = || log::Error::Held {
        session: id.0.clone(),
        holder: "keeper 4242".to_owned(),
    };
    let hub = super::session_held_failure(sessions, id, held());
    let ask = super::keeper_refusal(dir, id, held());
    (hub, ask)
}

#[test]
fn keeper_schema_version_parity_across_call_sites() {
    let home = fakes::TempDir::new("main-resume-version-parity");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    drop(session_with(&dir, None));
    // A keeper-held lock, as the resume's failed `Log::open` finds it.
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let _keeper = Log::open_as(&sessions, id.clone(), Arc::clone(&clock), "keeper 4242").unwrap();
    // Readable: both decline with today's bare refusal.
    let (hub, ask) = parity_failures(&sessions, &id, &dir);
    assert_eq!(hub, ask, "the call sites share the readable decision");
    assert_eq!(hub.code, ErrorCode::SessionHeld);
    // Forged latest: both decline naming the keeper's version.
    let next = u64::from(contract::SCHEMA_VERSION) + 1;
    forge_fiber_started_version(
        &dir,
        1,
        &contract::SCHEMA_VERSION.to_string(),
        &next.to_string(),
    );
    let (hub, ask) = parity_failures(&sessions, &id, &dir);
    assert_eq!(hub, ask, "the call sites share the forged-latest decision");
    assert_eq!(hub.code, ErrorCode::SessionHeld);
    assert!(
        hub.message.contains(&format!("runs schema version {next}")),
        "both name the keeper's version: {}",
        hub.message
    );
}

#[test]
fn keeper_schema_version_treats_zero_as_unreadable() {
    let home = fakes::TempDir::new("main-resume-version-zero");
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    let _log = session_with(&dir, None);
    forge_fiber_started_version(&dir, 1, &contract::SCHEMA_VERSION.to_string(), "0");
    assert_eq!(
        super::keeper_schema_version(&dir),
        Some(0),
        "the edge just below this build's version still reads"
    );
    let keeper = log::Error::Held {
        session: id.0.clone(),
        holder: "keeper 4242".to_owned(),
    };
    let failure = super::keeper_refusal(&dir, &id, keeper);
    assert_eq!(failure.code, ErrorCode::SessionHeld);
    assert!(
        failure.message.contains("runs schema version 0"),
        "version 0 declines naming 0: {}",
        failure.message
    );
}

#[test]
fn resume_start_rejects_a_log_from_another_session_directory() {
    let home = fakes::TempDir::new("main-resume-start-mismatch");
    let sessions = home.path().join("sessions");
    let log_dir = sessions.join("s_0123456789abcdef");
    let other_id = SessionId("s_0123456789abcde0".to_owned());
    let log = Arc::new(session_with(&log_dir, None));
    let folded = r#loop::resumed(log.dir()).unwrap();
    let dir = log::SessionDir::new(&sessions, &other_id);

    let result = ResumeStart::new(dir, log, folded, None);

    assert!(result.is_err());
}

#[test]
fn finish_ends_before_it_reports() {
    let order = RefCell::new(Vec::new());
    let code = finish(
        || order.borrow_mut().push("end"),
        Err(failed(ErrorCode::IoFailed, "gone")),
        |failure| {
            order.borrow_mut().push("report");
            assert_eq!(failure.code, ErrorCode::IoFailed);
            3
        },
    );
    assert_eq!(code, 3);
    assert_eq!(*order.borrow(), vec!["end", "report"]);
    // Success ends and returns the code, reporting nothing.
    let order = RefCell::new(Vec::new());
    let code = finish(
        || order.borrow_mut().push("end"),
        Ok(7),
        |_| panic!("success reports nothing"),
    );
    assert_eq!(code, 7);
    assert_eq!(*order.borrow(), vec!["end"]);
}

#[test]
fn a_missing_recorded_worktree_with_a_repository_is_recreatable() {
    let home = fakes::TempDir::new("main-resume-recreatable");
    let missing = home.path().join("wt");
    assert!(
        recreatable(Some(&Worktree {
            path: missing.to_string_lossy().into_owned(),
            branch: "fiber/x".to_owned(),
            repository: Some("/repo/.git".to_owned()),
        })),
        "a recorded repository makes a missing path a recreation candidate"
    );
    let present = home.path().join("present");
    std::fs::create_dir(&present).unwrap();
    assert!(
        !recreatable(Some(&Worktree {
            path: present.to_string_lossy().into_owned(),
            branch: "fiber/x".to_owned(),
            repository: Some("/repo/.git".to_owned()),
        })),
        "a present path resumes where it is"
    );
    let dangling = home.path().join("dangling");
    std::os::unix::fs::symlink(home.path().join("no-such-target"), &dangling).unwrap();
    assert!(
        !recreatable(Some(&Worktree {
            path: dangling.to_string_lossy().into_owned(),
            branch: "fiber/x".to_owned(),
            repository: Some("/repo/.git".to_owned()),
        })),
        "a dangling symlink exists"
    );
    assert!(
        !recreatable(Some(&Worktree {
            path: missing.to_string_lossy().into_owned(),
            branch: "fiber/x".to_owned(),
            repository: None,
        })),
        "no recorded repository cannot recreate the path"
    );
    assert!(!recreatable(None), "no recorded worktree recreates nothing");
}

#[test]
fn recorded_worktree_reads_the_first_line() {
    let home = fakes::TempDir::new("main-resume-recorded");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    let worktree = Worktree {
        path: "/wt".to_owned(),
        branch: "fiber/x".to_owned(),
        repository: Some("/repo/.git".to_owned()),
    };
    let _log = session_with(&dir, Some(worktree.clone()));
    assert_eq!(recorded_worktree(&dir), Some(worktree));
    // No recorded worktree, an empty log, an unreadable directory and a
    // first line that is no `session_started` all read as none.
    let bare = sessions.join("s_0123456789abcde0");
    let _log = session_with(&bare, None);
    assert_eq!(recorded_worktree(&bare), None);
    let empty = sessions.join("s_0123456789abcde1");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::write(empty.join("events.jsonl"), "").unwrap();
    assert_eq!(recorded_worktree(&empty), None);
    // A first line that is no `session_started` reads as none.
    let other = sessions.join("s_0123456789abcde3");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join("events.jsonl"),
        r#"{"kind":"nope","session_id":"s_0123456789abcde3","ts":1,"schema_version":1,"payload":{}}"#,
    )
    .unwrap();
    assert_eq!(recorded_worktree(&other), None);
    assert_eq!(
        recorded_worktree(&sessions.join("s_0123456789abcde2")),
        None,
        "an unreadable directory reads as none"
    );
}

#[test]
fn remove_saved_path_only_removes_a_set_leaf() {
    let tokens = vec!["compaction".to_owned(), "tokens".to_owned()];
    let mut saved = vec![
        "compaction.enabled=false".to_owned(),
        "thinking=high".to_owned(),
    ];
    let unchanged = saved.clone();
    assert!(!remove_saved_path(&mut saved, &tokens));
    assert_eq!(saved, unchanged);

    let mut saved = vec![r#"compaction={"tokens":200000,"enabled":false}"#.to_owned()];
    assert!(remove_saved_path(&mut saved, &tokens));
    assert_eq!(saved, [r#"compaction={"enabled":false}"#]);
}

#[test]
fn remove_nested_path_keeps_an_object_without_the_leaf_unchanged() {
    let mut value = json!({"enabled": false});
    let unchanged = value.clone();

    assert!(!remove_nested_path(&mut value, &["tokens".to_owned()]));
    assert_eq!(value, unchanged);
}

#[test]
fn recorded_env_reads_the_session_started_entries() {
    let home = fakes::TempDir::new("main-resume-recorded-env-values");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    let id = SessionId("s_0123456789abcdef".into());
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let log = Log::create(&sessions, id, clock).unwrap();
    let expected = vec!["MODE=local".to_owned(), "SAFE_FLAG=enabled".to_owned()];
    log.append(
        &Event::SessionStarted(SessionStarted {
            env: expected.clone(),
            ..SessionStarted::new(
                "/workspace".to_owned(),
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

    assert_eq!(recorded_env(&dir), expected);
}

#[test]
fn recorded_env_defaults_when_absent() {
    let home = fakes::TempDir::new("main-resume-recorded-env");
    let sessions = home.path().join("sessions");
    let dir = sessions.join("s_0123456789abcdef");
    let log = session_with(&dir, None);
    drop(log);

    let path = dir.join("events.jsonl");
    let contents = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = contents.lines().map(str::to_owned).collect();
    let mut first: Value = serde_json::from_str(&lines[0]).unwrap();
    first["payload"].as_object_mut().unwrap().remove("env");
    lines[0] = serde_json::to_string(&first).unwrap();
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();

    assert_eq!(recorded_env(&dir), Vec::<String>::new());
}

#[test]
fn enter_worktree_recreates_a_missing_recorded_worktree_on_its_branch() {
    let home = fakes::TempDir::new("main-resume-enter-missing");
    let worktree = home.path().join("wt");
    let repository = fakes::git::repo("main-resume-enter-missing-repository");
    let repository_path = repository.path().join(".git");
    let branch = "fiber/s_0123456789abcdef";
    fakes::git::git(repository.path(), &["branch", branch]);
    fakes::git::git(
        repository.path(),
        &[
            "worktree",
            "add",
            "--quiet",
            worktree.to_str().unwrap(),
            branch,
        ],
    );
    let branch_head = fakes::git::git(repository.path(), &["rev-parse", branch]);
    let registered_path = std::fs::canonicalize(&worktree).unwrap();
    let worktree = registered_path.clone();
    std::fs::remove_dir_all(&worktree).unwrap();
    let registrations = fakes::git::git(repository.path(), &["worktree", "list", "--porcelain"]);
    assert!(
        registrations.contains(registered_path.to_str().unwrap()),
        "the deleted worktree directory remains registered with Git"
    );
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let signals = doors::Signals::install(Arc::clone(&clock), None).unwrap();
    let reads = Arc::new(crate::switch::Reads::default());
    let isolation = match enter_worktree(
        Some(Worktree {
            path: worktree.to_string_lossy().into_owned(),
            branch: branch.to_owned(),
            repository: Some(repository_path.to_string_lossy().into_owned()),
        }),
        home.path(),
        &SessionId("s_0123456789abcdef".into()),
        &clock,
        &signals,
        &reads,
        false,
    ) {
        Ok(super::Held::Made(isolation)) => isolation,
        Ok(_) => panic!("a missing worktree is recreated"),
        Err(error) => panic!("the recorded repository restores the worktree: {error:?}"),
    };

    assert!(worktree.join("file.txt").is_file());
    assert_eq!(
        fakes::git::git(repository.path(), &["rev-parse", branch]),
        branch_head
    );
    isolation.end();
    assert!(
        !worktree.exists(),
        "a clean recreated worktree is removed at end"
    );
}

#[test]
fn enter_worktree_reports_a_lock_it_cannot_open() {
    let home = fakes::TempDir::new("main-resume-enter");
    let worktree = home.path().join("wt");
    std::fs::create_dir(&worktree).unwrap();
    // A directory at the lock path: the share's open fails.
    let name = worktree.file_name().unwrap().to_string_lossy().into_owned();
    std::fs::create_dir(worktree.with_file_name(format!("{name}.lock"))).unwrap();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let signals = doors::Signals::install(Arc::clone(&clock), None).unwrap();
    let reads = Arc::new(crate::switch::Reads::default());
    match enter_worktree(
        Some(Worktree {
            path: worktree.to_string_lossy().into_owned(),
            branch: "fiber/x".to_owned(),
            repository: Some(home.path().join("repo").to_string_lossy().into_owned()),
        }),
        home.path(),
        &SessionId("s_0123456789abcdef".into()),
        &clock,
        &signals,
        &reads,
        false,
    ) {
        Err(error) => {
            assert!(
                matches!(&error.failure, doors::SessionError::SharedIo { .. }),
                "a lock that cannot open fails: {error:?}"
            );
            assert_eq!(error.failure.code(), ErrorCode::IoFailed);
            assert!(error.isolation.is_none(), "nothing was made");
        }
        Ok(_) => panic!("a lock that cannot open fails"),
    }
}

#[test]
fn a_hub_present_recreation_enters_the_worktree() {
    let home = fakes::TempDir::new("main-resume-present-hub");
    let worktree = home.path().join("wt");
    std::fs::create_dir(&worktree).unwrap();
    let shared = doors::share(&worktree).unwrap();
    match enter(&worktree, shared, true) {
        Ok(super::Held::Shared { .. }) => {}
        Ok(_) | Err(_) => panic!("a hub Present enters the worktree"),
    }
    // Canonical on both sides for macOS `/var` versus `/private/var`.
    assert_eq!(
        std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap(),
        std::fs::canonicalize(&worktree).unwrap()
    );
}

#[test]
fn an_ask_present_recreation_keeps_the_launch_directory() {
    let before = std::env::current_dir().unwrap();
    let home = fakes::TempDir::new("main-resume-present-ask");
    let worktree = home.path().join("wt");
    std::fs::create_dir(&worktree).unwrap();
    let shared = doors::share(&worktree).unwrap();
    match enter(&worktree, shared, false) {
        Ok(super::Held::Shared { .. }) => {}
        Ok(_) | Err(_) => panic!("an ask Present keeps the launch directory"),
    }
    assert_eq!(std::env::current_dir().unwrap(), before);
}

#[test]
fn a_hub_present_recreation_whose_path_vanished_fails_io_failed() {
    let before = std::env::current_dir().unwrap();
    let home = fakes::TempDir::new("main-resume-present-gone");
    let worktree = home.path().join("wt");
    std::fs::create_dir(&worktree).unwrap();
    let shared = doors::share(&worktree).unwrap();
    std::fs::remove_dir_all(&worktree).unwrap();
    match enter(&worktree, shared, true) {
        Err(error) => {
            assert!(
                matches!(
                    &error.failure,
                    doors::SessionError::Forwarded(failure)
                    if failure.code == ErrorCode::IoFailed
                        && failure
                            .message
                            .contains(worktree.to_string_lossy().as_ref())
                ),
                "a vanished path fails entering: {error:?}"
            );
            assert_eq!(error.failure.code(), ErrorCode::IoFailed);
            assert!(error.isolation.is_none(), "nothing was made");
        }
        Ok(_) => panic!("a vanished path fails"),
    }
    assert_eq!(std::env::current_dir().unwrap(), before);
}

#[test]
fn a_present_workspace_at_the_metadata_check_enters_on_the_hub_path() {
    let before = std::env::current_dir().unwrap();
    let home = fakes::TempDir::new("main-resume-hub-present");
    let worktree = home.path().join("wt");
    std::fs::create_dir(&worktree).unwrap();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let signals = doors::Signals::install(Arc::clone(&clock), None).unwrap();
    let reads = Arc::new(crate::switch::Reads::default());
    match enter_worktree(
        Some(Worktree {
            path: worktree.to_string_lossy().into_owned(),
            branch: "fiber/x".to_owned(),
            repository: Some(home.path().join("repo").to_string_lossy().into_owned()),
        }),
        home.path(),
        &SessionId("s_0123456789abcdef".into()),
        &clock,
        &signals,
        &reads,
        true,
    ) {
        Ok(super::Held::Shared { .. }) => {}
        Ok(_) | Err(_) => panic!("a present workspace enters on the hub path"),
    }
    // Canonical on both sides for macOS `/var` versus `/private/var`.
    assert_eq!(
        std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap(),
        std::fs::canonicalize(&worktree).unwrap()
    );
    std::env::set_current_dir(&before).unwrap();
}

#[test]
fn a_present_workspace_at_the_metadata_check_keeps_the_launch_directory_for_ask_resume() {
    let before = std::env::current_dir().unwrap();
    let home = fakes::TempDir::new("main-resume-ask-present");
    let worktree = home.path().join("wt");
    std::fs::create_dir(&worktree).unwrap();
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let signals = doors::Signals::install(Arc::clone(&clock), None).unwrap();
    let reads = Arc::new(crate::switch::Reads::default());
    match enter_worktree(
        Some(Worktree {
            path: worktree.to_string_lossy().into_owned(),
            branch: "fiber/x".to_owned(),
            repository: Some(home.path().join("repo").to_string_lossy().into_owned()),
        }),
        home.path(),
        &SessionId("s_0123456789abcdef".into()),
        &clock,
        &signals,
        &reads,
        false,
    ) {
        Ok(super::Held::Shared { .. }) => {}
        Ok(_) | Err(_) => panic!("a present workspace keeps the launch directory"),
    }
    assert_eq!(std::env::current_dir().unwrap(), before);
}

/// A parent log holding two `Latest` writes for one key: the first exactly
/// at the fork's point, the second after it. The value at the point differs
/// from the end value, so a fold that reads past the point fails.
fn latest_parent(home: &fakes::TempDir) -> (PathBuf, SessionId, Seq) {
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let log = Log::create(&sessions, id.clone(), Arc::clone(&clock)).unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                "/nowhere".to_owned(),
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
    let point = log
        .append(
            &Event::ExtensionStateSet(ExtensionStateSet {
                extension: "fiber.test/goal".into(),
                key: "goal".into(),
                value: json!("at point"),
                on_fork: OnFork::Latest,
            }),
            None,
            None,
        )
        .unwrap()
        .seq
        .unwrap();
    log.append(
        &Event::ExtensionStateSet(ExtensionStateSet {
            extension: "fiber.test/goal".into(),
            key: "goal".into(),
            value: json!("later"),
            on_fork: OnFork::Latest,
        }),
        None,
        None,
    )
    .unwrap();
    (sessions, id, point)
}

/// A child continuing `parent` at `point`: a fork when it carries `parent`,
/// a rewind otherwise, both with a workspace-carrying first line.
fn continuing_child(
    sessions: &Path,
    id: &str,
    parent: &SessionId,
    point: Seq,
    delegate: bool,
) -> SessionId {
    let id = SessionId(id.into());
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let log = Log::create(sessions, id.clone(), Arc::clone(&clock)).unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted {
            parent: delegate.then(|| Parent {
                session_id: parent.clone(),
                delegate_id: JobId("j_0123456789abcdef".into()),
            }),
            forked_from: Some(Point {
                session_id: parent.clone(),
                seq: point,
                project: None,
            }),
            rewind: (!delegate).then(|| Rewind {
                summary: None,
                note: "cut here".to_owned(),
            }),
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                "/nowhere".to_owned(),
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
    id
}

/// The `goal` value the seed carries: the rule rides beside it, but the
/// value is what the tests pin.
fn seed_goal(seed: &extensions::StateSeed) -> Value {
    seed.get("fiber.test/goal")
        .and_then(|keys| keys.get("goal"))
        .map(|(value, _)| value.clone())
        .unwrap()
}

#[test]
fn fork_boundaries_fold_latest_at_the_point() {
    let home = fakes::TempDir::new("main-resume-fork-latest");
    let (sessions, parent, point) = latest_parent(&home);
    let child = continuing_child(&sessions, "s_1111111111111111", &parent, point, true);
    // The resume path classifies the boundary by the following child: a
    // child carrying `parent` folds `Latest` as of the point, excluding
    // the write after it.
    let seed = chain_seed(&sessions, &log::history(&sessions.join(&child.0)).unwrap()).unwrap();
    assert_eq!(seed_goal(&seed), json!("at point"));
    // The fresh-fork path folds the bounded terminal as a fork too.
    let seed = fork_seed(
        &sessions,
        &log::history_to(&sessions.join(&parent.0), point).unwrap(),
    )
    .unwrap();
    assert_eq!(seed_goal(&seed), json!("at point"));
}

#[test]
fn rewind_boundaries_fold_latest_at_the_end() {
    let home = fakes::TempDir::new("main-resume-rewind-latest");
    let (sessions, parent, point) = latest_parent(&home);
    let child = continuing_child(&sessions, "s_1111111111111111", &parent, point, false);
    // A child without `parent` is a rewind: it keeps today's full-log
    // fold, reading `Latest` at the end.
    let seed = chain_seed(&sessions, &log::history(&sessions.join(&child.0)).unwrap()).unwrap();
    assert_eq!(seed_goal(&seed), json!("later"));
    // The fresh-rewind terminal, a bounded segment with no follower,
    // folds as a rewind too.
    let seed = chain_seed(
        &sessions,
        &log::history_to(&sessions.join(&parent.0), point).unwrap(),
    )
    .unwrap();
    assert_eq!(seed_goal(&seed), json!("later"));
}

#[test]
fn a_following_child_without_a_workspace_fails_the_seed_as_corrupt() {
    let home = fakes::TempDir::new("main-resume-fork-corrupt");
    let (sessions, parent, point) = latest_parent(&home);
    let child = continuing_child(&sessions, "s_1111111111111111", &parent, point, true);
    // Strip the workspace: the history walk still reads the chain, but
    // the first-line read the seed classifies by no longer parses.
    let path = sessions.join(&child.0).join("events.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines = text.lines();
    let mut first: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    first
        .as_object_mut()
        .unwrap()
        .get_mut("payload")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("workspace");
    let mut rewritten = serde_json::to_string(&first).unwrap();
    rewritten.push('\n');
    for line in lines {
        rewritten.push_str(line);
        rewritten.push('\n');
    }
    std::fs::write(&path, rewritten).unwrap();
    let segments = log::history(&sessions.join(&child.0)).unwrap();
    let error = chain_seed(&sessions, &segments).unwrap_err();
    assert!(
        matches!(error, log::Error::Pointer { .. }),
        "a corrupt following-child header fails closed, not as a full-log fold: {error:?}"
    );
}

#[test]
fn a_vanished_following_child_fails_the_seed_as_missing() {
    let home = fakes::TempDir::new("main-resume-fork-missing");
    let (sessions, parent, point) = latest_parent(&home);
    let child = continuing_child(&sessions, "s_1111111111111111", &parent, point, true);
    let child_dir = sessions.join(&child.0);
    let segments = log::history(&child_dir).unwrap();
    std::fs::remove_dir_all(&child_dir).unwrap();
    let error = chain_seed(&sessions, &segments).unwrap_err();
    assert!(
        matches!(error, log::Error::NotFound(_)),
        "a missing following-child header fails as missing: {error:?}"
    );
}

// ---- one teardown owner for a scripted keeper and its open worker ----
// (`docs/tools.md`, "The keeper": a resume takes the log back.)

/// How a scripted keeper behaves once the resume contacts it.
#[derive(Clone, Copy)]
enum Keeper {
    /// Answers as the session's keeper and hands its one job over.
    Hands,
    /// Answers for another session.
    Mistaken,
    /// Hands over, but another writer takes the released lock first.
    Beaten,
    /// Binds and waits for a connection without answering: the test
    /// cancels while the keeper is still waiting, before any connection.
    Silent,
    /// Answers as the session, then waits: the test cancels after that
    /// partial request, before any handover.
    Partial,
    /// Holds the lock without binding: the open refuses before connecting.
    HoldOnly,
}

/// A scripted keeper's progress the test waits for before cancelling it.
enum Step {
    /// The keeper holds the lock and bound its socket, at `0`.
    Bound(PathBuf),
    /// The keeper answered the resume's first line as the session.
    Partial,
}

/// The cancel state: one small mutex guards the flag and the accepted
/// socket's shutdown clone. A socket registered after cancellation is shut
/// down too, so a cancel that lands between accept and registration still
/// releases both ends.
struct CancelState {
    cancelled: bool,
    socket: Option<UnixStream>,
}

type KeeperOut = (Vec<String>, Option<Log>);
type OpenOut = (Result<(Log, Option<crate::keeper::Handover>), i32>, usize);

/// One scripted keeper and one open worker under a single teardown owner.
/// Cancelling wakes a keeper still blocked in accept with a local
/// self-connection and shuts down an accepted socket, before any worker is
/// collected. Workers hold only path clones; the temporary home outlives
/// them: every collected worker is joined before it is dropped. Cleanup
/// never panics: a worker that never finishes is detached rather than
/// joined forever, after cancellation released what it could.
struct Fixture {
    home: fakes::TempDir,
    sessions: PathBuf,
    id: SessionId,
    dir: PathBuf,
    clock: Arc<dyn Clock>,
    state: Arc<Mutex<CancelState>>,
    socket_path: Arc<Mutex<Option<PathBuf>>>,
    steps: mpsc::Receiver<Step>,
    keeper_done: mpsc::Receiver<std::thread::Result<KeeperOut>>,
    keeper_handle: Option<std::thread::JoinHandle<()>>,
    keeper_reaped: bool,
    open_result: Option<mpsc::Receiver<OpenOut>>,
    open_handle: Option<std::thread::JoinHandle<()>>,
    open_reaped: bool,
    hold_release: Option<mpsc::Sender<()>>,
    bind_release: Option<mpsc::Sender<()>>,
    /// Self-connection client ends, held open so a woken accept reads a
    /// silent peer rather than an end of file.
    wake: Vec<UnixStream>,
}

fn lock<T>(state: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn open_deadline() -> fakes::Deadline {
    fakes::Deadline::after(Duration::from_secs(10))
}

/// Sends a keeper outcome to a test that may have left: a keeper panic
/// still fails loudly instead of vanishing with the receiver.
fn send_keeper_outcome(
    send: mpsc::Sender<std::thread::Result<KeeperOut>>,
    outcome: std::thread::Result<KeeperOut>,
) {
    match send.send(outcome) {
        Ok(()) => {}
        Err(failed) => {
            if let Err(payload) = failed.0 {
                std::panic::resume_unwind(payload);
            }
        }
    }
}

/// Registers an accepted socket for cancellation: when cancellation already
/// ran, the socket is shut down at once instead of being stored.
fn register(state: &Mutex<CancelState>, stream: &UnixStream) {
    let clone = stream.try_clone().unwrap();
    let mut state = lock(state);
    if state.cancelled {
        // Already cancelled: shut the just-accepted socket down now, so
        // both ends see the end instead of waiting for a first line.
        match stream.shutdown(std::net::Shutdown::Both) {
            Ok(()) | Err(_) => {}
        }
        match clone.shutdown(std::net::Shutdown::Both) {
            Ok(()) | Err(_) => {}
        }
    } else {
        state.socket = Some(clone);
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "a scripted keeper needs its home, id, behaviour, clock and teardown handles"
)]
fn keeper_thread(
    home: PathBuf,
    sessions: PathBuf,
    id: SessionId,
    behaviour: Keeper,
    clock: Arc<dyn Clock>,
    state: Arc<Mutex<CancelState>>,
    socket_path: Arc<Mutex<Option<PathBuf>>>,
    progress: mpsc::Sender<Step>,
    bind_gate: Option<mpsc::Receiver<()>>,
    hold_release: mpsc::Receiver<()>,
    done: mpsc::Sender<std::thread::Result<KeeperOut>>,
) {
    use std::io::{BufRead as _, BufReader, Write as _};
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut held =
            Some(Log::open_as(&sessions, id.clone(), Arc::clone(&clock), "keeper 4242").unwrap());
        if matches!(behaviour, Keeper::HoldOnly) {
            // No socket: the open refuses before connecting. The test
            // releases the hold, and the test ending drops the sender,
            // which releases it too.
            match progress.send(Step::Bound(PathBuf::new())) {
                Ok(()) | Err(_) => {}
            }
            match hold_release.recv() {
                Ok(()) | Err(_) => {}
            }
            return (Vec::new(), held);
        }
        if let Some(gate) = bind_gate {
            // Held before binding until the test releases it: cancelling
            // first leaves the keeper waiting before any connection.
            match gate.recv() {
                Ok(()) | Err(_) => {}
            }
            if lock(&state).cancelled {
                return (Vec::new(), held);
            }
        }
        let (path, listener) = doors::bind(&home, &sessions.join(&id.0)).unwrap();
        *lock(&socket_path) = Some(path.clone());
        match progress.send(Step::Bound(path)) {
            Ok(()) | Err(_) => {}
        }
        let (stream, _) = listener.accept().unwrap();
        register(&state, &stream);
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let mut seen = Vec::new();
        let mut line = String::new();
        // A cancelled accept leaves a shut socket: the read ends at once.
        match reader.read_line(&mut line) {
            Ok(_) | Err(_) => {}
        }
        if line.is_empty() {
            return (seen, held);
        }
        seen.push(line.trim().to_owned());
        let answered = if matches!(behaviour, Keeper::Mistaken) {
            "s_ffffffffffffffff".to_owned()
        } else {
            id.0.clone()
        };
        writeln!(writer, r#"{{"identity":{{"session_id":"{answered}"}}}}"#).unwrap();
        if matches!(behaviour, Keeper::Partial) {
            match progress.send(Step::Partial) {
                Ok(()) | Err(_) => {}
            }
            // Past the partial request, read until the connection ends: a
            // cancelled handover ends through the shutdown, and without it
            // this waits, so removing the shutdown fails this wait.
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            return (seen, held);
        }
        line.clear();
        if reader.read_line(&mut line).unwrap() > 0 {
            seen.push(line.trim().to_owned());
            // Released before the acknowledgement, as the keeper does.
            drop(held.take());
            held = matches!(behaviour, Keeper::Beaten)
                .then(|| Log::open_as(&sessions, id.clone(), clock, "other 1").unwrap());
            writeln!(
                writer,
                r#"{{"handover":{{"running":[{{"id":"call_0","job_id":"j_one","output_path":"/x","errors_path":null,"tty":false,"lines":false}}]}}}}"#
            )
            .unwrap();
            // The connection ends when the resume is done with it.
            line.clear();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                seen.push(line.trim().to_owned());
                line.clear();
            }
        }
        // Returned so the lock outlives the join: the test reads who holds it.
        (seen, held)
    }));
    send_keeper_outcome(done, outcome);
}

impl Fixture {
    /// A fixture whose keeper runs `behaviour` from a fresh session home.
    fn spawn(name: &str, behaviour: Keeper) -> Self {
        Self::spawn_inner(name, behaviour, false)
    }

    /// A fixture whose keeper waits before binding until released: for a
    /// cancel that lands before any connection.
    fn spawn_gated(name: &str, behaviour: Keeper) -> Self {
        Self::spawn_inner(name, behaviour, true)
    }

    fn spawn_inner(name: &str, behaviour: Keeper, gated: bool) -> Self {
        let home = fakes::TempDir::under(Path::new("/tmp"), name);
        let sessions = home.path().join("sessions");
        let id = SessionId("s_0123456789abcdef".into());
        let dir = sessions.join(&id.0);
        drop(session_with(&dir, None));
        let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
        let state = Arc::new(Mutex::new(CancelState {
            cancelled: false,
            socket: None,
        }));
        let (progress_send, steps) = mpsc::channel();
        let (done_send, keeper_done) = mpsc::channel();
        let (hold_send, hold_release) = mpsc::channel();
        let (bind_send, bind_gate) = mpsc::channel();
        let socket_path = Arc::new(Mutex::new(None));
        let thread_state = Arc::clone(&state);
        let thread_path = Arc::clone(&socket_path);
        let thread_home = home.path().to_path_buf();
        let thread_sessions = sessions.clone();
        let thread_id = id.clone();
        let thread_clock = Arc::clone(&clock);
        let keeper_handle = std::thread::spawn(move || {
            keeper_thread(
                thread_home,
                thread_sessions,
                thread_id,
                behaviour,
                thread_clock,
                thread_state,
                thread_path,
                progress_send,
                gated.then_some(bind_gate),
                hold_release,
                done_send,
            );
        });
        Self {
            home,
            sessions,
            id,
            dir,
            clock,
            state,
            socket_path,
            steps,
            keeper_done,
            keeper_handle: Some(keeper_handle),
            keeper_reaped: false,
            open_result: None,
            open_handle: None,
            open_reaped: false,
            hold_release: Some(hold_send),
            bind_release: if gated { Some(bind_send) } else { None },
            wake: Vec::new(),
        }
    }

    /// The keeper's bound socket path, waited for with a deadline.
    fn wait_bound(&self) -> PathBuf {
        match open_deadline().recv(&self.steps) {
            Ok(Step::Bound(path)) => path,
            Ok(Step::Partial) => panic!("the keeper bound before any partial request"),
            Err(_) => panic!("the keeper binds before its deadline"),
        }
    }

    /// The keeper's partial request, waited for with a deadline.
    fn wait_partial(&self) {
        match open_deadline().recv(&self.steps) {
            Ok(Step::Partial) => {}
            Ok(Step::Bound(_)) => panic!("a partial request follows the bind"),
            Err(_) => panic!("the keeper answers before its deadline"),
        }
    }

    /// Starts the open worker and collects its result with a deadline: the
    /// worker finishes on success and on cancellation, never past it.
    fn spawn_open(&mut self) -> OpenOut {
        self.start_open();
        self.open_out()
    }

    /// Starts the open worker; the test collects it with [`Fixture::open_out`]
    /// once the keeper reached the rendezvous the test waits for.
    fn start_open(&mut self) {
        let (send, result) = mpsc::channel();
        let home = self.home.path().to_path_buf();
        let sessions = self.sessions.clone();
        let id = self.id.clone();
        let clock = Arc::clone(&self.clock);
        self.open_handle = Some(std::thread::spawn(move || {
            let mut attached = 0;
            let opened = super::open_or_attach(&home, &sessions, id, clock, |_| {
                attached += 1;
                7
            });
            // The test may have left: delivering the open result is best
            // effort, and dropping it then is the documented outcome.
            match send.send((opened, attached)) {
                Ok(()) | Err(_) => {}
            }
        }));
        self.open_result = Some(result);
    }

    /// The open worker's result, collected with a deadline.
    fn open_out(&mut self) -> OpenOut {
        let result = self
            .open_result
            .take()
            .expect("the open worker started before its result is collected");
        let outcome = open_deadline()
            .recv(&result)
            .expect("open_or_attach completes before its deadline");
        self.open_reaped = true;
        outcome
    }

    /// The keeper's outcome, collected with a deadline.
    fn keeper_out(&mut self) -> KeeperOut {
        let outcome = open_deadline()
            .recv(&self.keeper_done)
            .expect("scripted keeper exits before its deadline");
        self.keeper_reaped = true;
        outcome.expect("scripted keeper does not panic")
    }

    /// Releases a holding keeper.
    fn release_hold(&mut self) {
        if let Some(send) = self.hold_release.take() {
            match send.send(()) {
                Ok(()) | Err(_) => {}
            }
        }
    }

    /// Cancels keeper and worker: flags first, shuts down the accepted
    /// socket, then wakes a still-blocked accept with a local
    /// self-connection. The waker stays open so the woken accept reads a
    /// silent peer. Shutdown, wake and joins never hold the state lock.
    fn cancel(&mut self) {
        let socket = {
            let mut state = lock(&self.state);
            state.cancelled = true;
            state.socket.take()
        };
        if let Some(socket) = socket {
            match socket.shutdown(std::net::Shutdown::Both) {
                Ok(()) | Err(_) => {}
            }
        }
        self.hold_release.take();
        self.bind_release.take();
        let path = lock(&self.socket_path)
            .clone()
            .unwrap_or_else(|| config::run_dir(self.home.path()).join(&self.id.0));
        if let Ok(waker) = UnixStream::connect(&path) {
            self.wake.push(waker);
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Release first: a worker blocked in accept, on a gate, or in a
        // read ends through cancellation, so the joins below are prompt.
        // None of this holds the state lock, and none of it panics, so a
        // test failure still releases every resource.
        self.cancel();
        if self.keeper_reaped
            && let Some(handle) = self.keeper_handle.take()
        {
            match handle.join() {
                Ok(()) | Err(_) => {}
            }
        }
        if self.open_reaped
            && let Some(handle) = self.open_handle.take()
        {
            match handle.join() {
                Ok(()) | Err(_) => {}
            }
        }
    }
}

#[test]
fn a_readable_keeper_hands_over_instead_of_refusing() {
    let mut fixture = Fixture::spawn("main-resume-handover", Keeper::Hands);
    fixture.wait_bound();
    let (opened, attached) = fixture.spawn_open();
    let Ok((log, Some(handover))) = opened else {
        panic!("a keeper that answers as the session hands the log over")
    };
    assert_eq!(attached, 0, "a keeper is not a live session to attach to");
    // The session holds the lock now, and the keeper's job comes with it.
    assert!(!log::lock_label(&fixture.dir).is_some_and(|label| label.starts_with("keeper ")));
    assert_eq!(handover.running().len(), 1);
    assert_eq!(handover.running()[0].job_id, JobId("j_one".into()));
    // The kernel names the keeper's process: here, the scripted one in-process.
    assert_eq!(handover.pid(), support::peer::Pid(std::process::id()));
    drop((log, handover));
    let (seen, _held) = fixture.keeper_out();
    assert_eq!(
        seen,
        [
            r#"{"identify":"s_0123456789abcdef"}"#,
            r#"{"handover":true}"#
        ]
    );
}

#[test]
fn a_keeper_that_answers_for_another_session_is_refused_and_keeps_the_lock() {
    let mut fixture = Fixture::spawn("main-resume-mistaken", Keeper::Mistaken);
    fixture.wait_bound();
    let before = log::read(&fixture.dir).unwrap().len();
    let (result, attached) = fixture.spawn_open();
    assert_eq!(result.err(), Some(1));
    assert_eq!(attached, 0);
    // Only the identity was asked for: no handover was requested, so the
    // keeper released nothing and still holds the log.
    let (seen, _held) = fixture.keeper_out();
    assert_eq!(seen, [r#"{"identify":"s_0123456789abcdef"}"#]);
    assert_eq!(
        log::lock_label(&fixture.dir).as_deref(),
        Some("keeper 4242")
    );
    assert_eq!(
        log::read(&fixture.dir).unwrap().len(),
        before,
        "nothing appended"
    );
}

#[test]
fn a_lock_another_writer_takes_first_is_refused_held_and_the_connection_ends() {
    let mut fixture = Fixture::spawn("main-resume-beaten", Keeper::Beaten);
    fixture.wait_bound();
    let before = log::read(&fixture.dir).unwrap().len();
    let (result, attached) = fixture.spawn_open();
    assert_eq!(result.err(), Some(1));
    assert_eq!(attached, 0, "no attach to a lock only a keeper released");
    // The keeper saw both requests and then the end of the connection.
    let (seen, _held) = fixture.keeper_out();
    assert_eq!(seen.len(), 2);
    assert_eq!(log::lock_label(&fixture.dir).as_deref(), Some("other 1"));
    assert_eq!(
        log::read(&fixture.dir).unwrap().len(),
        before,
        "nothing appended"
    );
}

/// A session home with no keeper thread: for tests that never open
/// through a scripted keeper.
fn session_home(name: &str) -> (fakes::TempDir, PathBuf, SessionId, PathBuf) {
    let home = fakes::TempDir::under(Path::new("/tmp"), name);
    let sessions = home.path().join("sessions");
    let id = SessionId("s_0123456789abcdef".into());
    let dir = sessions.join(&id.0);
    drop(session_with(&dir, None));
    (home, sessions, id, dir)
}

#[test]
fn cancelling_before_the_keeper_binds_leaves_nothing_waiting() {
    // The keeper is gated before binding; cancelling first means no socket
    // ever exists. The keeper leaves while still waiting, and the open that
    // follows refuses without connecting.
    let mut fixture = Fixture::spawn_gated("main-resume-cancel-before-bind", Keeper::Silent);
    fixture.cancel();
    let (seen, held) = fixture.keeper_out();
    assert!(seen.is_empty(), "no connection ever reached the keeper");
    assert!(held.is_some(), "the returned lock outlives the keeper");
    assert_eq!(
        log::lock_label(&fixture.dir).as_deref(),
        Some("keeper 4242"),
        "the keeper still holds the lock past its completion"
    );
    let (result, attached) = fixture.spawn_open();
    assert_eq!(result.err(), Some(1), "a refused resume exits 1");
    assert_eq!(attached, 0, "a keeper-held lock never attaches");
}

#[test]
fn cancelling_while_the_keeper_waits_for_a_connection_wakes_it() {
    // The keeper is blocked in accept; cancelling connects a waker the
    // keeper shuts down at once instead of answering. Both sides finish,
    // and the open that follows refuses without connecting.
    let mut fixture = Fixture::spawn("main-resume-cancel-in-accept", Keeper::Silent);
    fixture.wait_bound();
    fixture.cancel();
    let (seen, held) = fixture.keeper_out();
    assert!(seen.is_empty(), "the waker is not a request");
    assert!(held.is_some(), "the returned lock outlives the keeper");
    assert_eq!(
        log::lock_label(&fixture.dir).as_deref(),
        Some("keeper 4242"),
        "the keeper still holds the lock past its completion"
    );
    let (result, attached) = fixture.spawn_open();
    assert_eq!(result.err(), Some(1), "a refused resume exits 1");
    assert_eq!(attached, 0, "a keeper-held lock never attaches");
}

#[test]
fn cancelling_after_a_partial_request_ends_both_sides() {
    // The keeper answered the first line and waits past it; cancelling
    // shuts the accepted socket down, so the keeper's read and the open's
    // handover wait both end instead of hanging.
    let mut fixture = Fixture::spawn("main-resume-cancel-partial", Keeper::Partial);
    fixture.wait_bound();
    fixture.start_open();
    fixture.wait_partial();
    fixture.cancel();
    let (result, attached) = fixture.open_out();
    assert_eq!(result.err(), Some(1), "a refused resume exits 1");
    assert_eq!(attached, 0, "a keeper-held lock never attaches");
    let (seen, held) = fixture.keeper_out();
    assert_eq!(seen, [r#"{"identify":"s_0123456789abcdef"}"#]);
    assert!(held.is_some(), "the returned lock outlives the keeper");
    assert_eq!(
        log::lock_label(&fixture.dir).as_deref(),
        Some("keeper 4242"),
        "the keeper still holds the lock past its completion"
    );
}

#[test]
fn an_unreadable_keeper_version_is_declined_without_contacting_the_keeper() {
    let (home, sessions, id, dir) = session_home("main-resume-unreadable");
    let next = u64::from(contract::SCHEMA_VERSION) + 1;
    forge_fiber_started_version(
        &dir,
        1,
        &contract::SCHEMA_VERSION.to_string(),
        &next.to_string(),
    );
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let _held = Log::open_as(&sessions, id.clone(), Arc::clone(&clock), "keeper 4242").unwrap();
    let (_, listener) = doors::bind(home.path(), &dir).unwrap();
    listener.set_nonblocking(true).unwrap();
    let result = super::open_or_attach(home.path(), &sessions, id.clone(), clock, |_| 7);
    assert_eq!(result.err(), Some(1));
    // Nobody connected: the keeper was not asked to release anything.
    assert_eq!(
        listener.accept().err().map(|error| error.kind()),
        Some(std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn a_resume_start_carries_a_handover_without_changing_its_construction() {
    let (_home, sessions, id, dir) = session_home("main-resume-start");
    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let log = Arc::new(Log::open(&sessions, id.clone(), clock).unwrap());
    let folded = r#loop::resumed(&dir).unwrap();
    let start = ResumeStart::new(log::SessionDir::new(&sessions, &id), log, folded, None)
        .unwrap()
        .with_handover(None);
    assert!(start.handover.is_none());
}
