//! What a resume does with the jobs a keeper handed over.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code; a failure is the test's"
)]

use contract::events::{
    DelegateStarted, Event, FiberExited, FinalMessage, JobCompleted, JobStarted, Outcome, Parent,
    SessionStarted, UsageRecorded, Variables, VariablesSource,
};
use contract::provider::Provider;
use contract::shapes::{Failure, Tokens, Usage};
use contract::{ErrorCode, GenerationId, JobId, SessionId};

use super::{Resumed, completed_delegates, resumed};

/// A log with `j_run` and `j_kept` started and never ended, `j_done` started
/// and ended, and `j_again` ended and then started again.
fn folded() -> (fakes::TempDir, Resumed) {
    let root = fakes::TempDir::new("fiber-keep-jobs");
    let log = log::Log::create(
        root.path(),
        SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                "/w".into(),
                Variables {
                    path: String::new(),
                    names: Vec::new(),
                    source: VariablesSource::Inherited,
                },
            )
        }),
        None,
        None,
    )
    .unwrap();
    let start = |id: &str| {
        log.append(
            &Event::JobStarted(JobStarted {
                job_id: JobId(id.into()),
                tool: None,
                extension: None,
                description: format!("job {id}"),
                output_path: format!("artifacts/{id}.log"),

                pgid: None,
                start_time: None,
                kind: None,
            }),
            None,
            None,
        )
        .unwrap();
    };
    let end = |id: &str| {
        log.append(
            &Event::JobCompleted(JobCompleted {
                job_id: JobId(id.into()),
                status: Outcome::Completed,
                error: None,
                process: None,
                output_tail: None,

                notice: None,
                changed_by: None,
                protected_paths: None,
            }),
            None,
            None,
        )
        .unwrap();
    };
    start("j_run");
    start("j_kept");
    start("j_done");
    end("j_done");
    start("j_again");
    end("j_again");
    start("j_again");
    let folded = resumed(log.dir()).unwrap();
    (root, folded)
}

fn orphans(folded: &Resumed) -> std::collections::BTreeSet<&str> {
    folded
        .orphans
        .iter()
        .map(|orphan| orphan.job_id.0.as_str())
        .collect()
}

struct EmptyRules;
impl contract::rules::Rules for EmptyRules {
    fn read(&self) -> Result<contract::rules::StandingRules, contract::rules::RulesError> {
        Ok(contract::rules::StandingRules::default())
    }
    fn remember(&self, _: &str, _: &str, _: &SessionId) -> Result<(), contract::rules::RulesError> {
        Ok(())
    }
}

/// Builds a resumed parent with the requested job-to-session mappings.
/// Each tuple's final flag records whether the keeper already completed it.
fn resume_fixture(
    mappings: &[(&str, &str, bool)],
    child_exists: bool,
    child_exit: bool,
) -> (fakes::TempDir, crate::Loop) {
    let root = fakes::TempDir::new("fiber-resume-delegate-edge");
    let workspace = root.path().join("workspace");
    let credentials = root.path().join("credentials");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&credentials).unwrap();
    let clock = fakes::clock::FakeClock::new();
    let parent_id = SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID");
    let parent_log = std::sync::Arc::new(
        log::Log::create(
            root.path(),
            parent_id.clone(),
            std::sync::Arc::clone(&clock) as std::sync::Arc<dyn contract::clock::Clock>,
        )
        .unwrap(),
    );
    parent_log
        .append(
            &Event::SessionStarted(SessionStarted {
                parent: None,
                forked_from: None,
                rewind: None,
                worktree: None,
                supervised: false,
                ..SessionStarted::new(
                    workspace.display().to_string(),
                    Variables {
                        path: String::new(),
                        names: Vec::new(),
                        source: VariablesSource::Inherited,
                    },
                )
            }),
            None,
            None,
        )
        .unwrap();
    for (job, child, completed) in mappings {
        parent_log
            .append(
                &Event::JobStarted(JobStarted {
                    job_id: JobId((*job).into()),
                    tool: Some("delegate_spawn".into()),
                    extension: None,
                    description: "delegate".into(),
                    output_path: format!("artifacts/{job}.log"),
                    pgid: None,
                    start_time: None,
                    kind: None,
                }),
                None,
                None,
            )
            .unwrap();
        parent_log
            .append(
                &Event::DelegateStarted(DelegateStarted {
                    job_id: JobId((*job).into()),
                    delegate_session_id: crate::test_world::fixture_id(child),
                    model: "pb/m".into(),
                    workspace: workspace.display().to_string(),
                    worktree: None,
                    forked_from: None,
                }),
                None,
                None,
            )
            .unwrap();
        if *completed {
            parent_log
                .append(
                    &Event::JobCompleted(JobCompleted {
                        job_id: JobId((*job).into()),
                        status: Outcome::Completed,
                        error: None,
                        process: None,
                        output_tail: None,
                        notice: None,
                        changed_by: None,
                        protected_paths: None,
                    }),
                    None,
                    None,
                )
                .unwrap();
        }
    }

    if child_exists {
        let child = mappings.first().expect("a child mapping");
        let child_id = crate::test_world::fixture_id(child.1);
        let child_log = log::Log::create(
            root.path(),
            child_id.clone(),
            std::sync::Arc::clone(&clock) as std::sync::Arc<dyn contract::clock::Clock>,
        )
        .unwrap();
        child_log
            .append(
                &Event::SessionStarted(SessionStarted {
                    parent: Some(Parent {
                        session_id: parent_id.clone(),
                        delegate_id: JobId(child.0.into()),
                    }),
                    forked_from: None,
                    rewind: None,
                    worktree: None,
                    supervised: false,
                    ..SessionStarted::new(
                        workspace.display().to_string(),
                        Variables {
                            path: String::new(),
                            names: Vec::new(),
                            source: VariablesSource::Inherited,
                        },
                    )
                }),
                None,
                None,
            )
            .unwrap();
        child_log
            .append(
                &Event::UsageRecorded(UsageRecorded {
                    generation_id: GenerationId("g_resume_edge".into()),
                    model: "pb/m".into(),
                    tokens: Tokens {
                        input: 1,
                        cache_read: 0,
                        cache_write: Default::default(),
                        output: 1,
                    },
                    input_bytes: 1,
                    input_media: None,
                    web_searches: None,
                    cost: Some(0.01),
                    subscription: None,
                    extension: None,
                    origin_session_id: None,
                    warming: None,
                    reviewer: None,
                }),
                None,
                None,
            )
            .unwrap();
        if child_exit {
            child_log
                .append(
                    &Event::FiberExited(FiberExited {
                        exit_code: 0,
                        usage: Usage::default(),
                        final_message: Some(FinalMessage {
                            final_action_id: contract::ActionId("a_final".into()),
                            text: "finished".into(),
                        }),
                        error: None,
                        suspended_on: None,
                        questions: None,
                    }),
                    None,
                    None,
                )
                .unwrap();
        }
    }

    let resumed = super::resumed(&root.path().join(parent_id.as_str())).unwrap();
    let (inbox, inbox_rx) = std::sync::mpsc::channel();
    drop(inbox);
    let session = crate::Session {
        log: parent_log,
        provider: std::sync::Arc::new(fakes::ScriptedProvider::new(Vec::new()))
            as std::sync::Arc<dyn Provider>,
        model: crate::Model {
            reference: "pa/m".into(),
            cost: None,
            subscription: false,
        },
        prompt: crate::prompt::PromptInputs::new(
            root.path().to_path_buf(),
            "/bin/sh".into(),
            root.path()
                .join(parent_id.as_str())
                .join("events.jsonl")
                .display()
                .to_string(),
            std::sync::Arc::clone(&clock) as std::sync::Arc<dyn contract::clock::Clock>,
            fakes::CONTEXT_WINDOW,
        ),
        inbox: inbox_rx,
        tools: Vec::new(),
        permissions: crate::Permissions {
            workspace: workspace.display().to_string(),
            credentials,
            credential_files: Vec::new(),
            rules: std::sync::Arc::new(EmptyRules),
        },
    };
    (root, crate::Loop::resume(session, resumed).unwrap())
}

#[test]
fn keeper_resume_removes_only_the_named_orphan_candidates() {
    let (_root, mut folded) = folded();
    assert_eq!(
        orphans(&folded),
        ["j_run", "j_kept", "j_again"].into_iter().collect()
    );
    folded.keep_jobs(&[JobId("j_kept".into())]);
    // The unaccounted job is still orphaned, in its place.
    assert_eq!(orphans(&folded), ["j_run", "j_again"].into_iter().collect());
}

#[test]
fn keeper_resume_ignores_jobs_that_are_not_candidates() {
    let (_root, mut folded) = folded();
    // An ended job, and one the log never had: nothing to remove, nothing
    // invented.
    folded.keep_jobs(&[JobId("j_done".into()), JobId("j_unknown".into())]);
    assert_eq!(
        orphans(&folded),
        ["j_run", "j_kept", "j_again"].into_iter().collect()
    );
    folded.keep_jobs(&[]);
    assert_eq!(
        orphans(&folded),
        ["j_run", "j_kept", "j_again"].into_iter().collect()
    );
}

#[test]
fn keeper_completion_selects_only_unfinished_delegate_results_in_start_order() {
    let starts = vec![
        (
            JobId("j_pending".into()),
            SessionId::parse("s_b43f3ad37ce7872b").expect("canonical session ID"),
        ),
        (
            JobId("j_delivered".into()),
            SessionId::parse("s_0522b97f3e9cc619").expect("canonical session ID"),
        ),
        (
            JobId("j_orphan".into()),
            SessionId::parse("s_c41480fe39165722").expect("canonical session ID"),
        ),
        (
            JobId("j_active".into()),
            SessionId::parse("s_f21cb0a65be522a7").expect("canonical session ID"),
        ),
    ];
    let completed: std::collections::HashSet<_> = [
        JobId("j_pending".into()),
        JobId("j_delivered".into()),
        JobId("j_orphan".into()),
    ]
    .into_iter()
    .collect();
    let finished = [JobId("j_delivered".into())].into_iter().collect();
    let orphans = [JobCompleted {
        job_id: JobId("j_orphan".into()),
        status: Outcome::Failed,
        error: None,
        process: None,
        output_tail: None,
        notice: None,
        changed_by: None,
        protected_paths: None,
    }];
    assert_eq!(
        completed_delegates(&starts, &completed, &finished, &orphans),
        vec![(
            JobId("j_pending".into()),
            SessionId::parse("s_b43f3ad37ce7872b").expect("canonical session ID")
        )]
    );
}

#[test]
fn prepare_backfill_deduplicates_orphan_and_completed_delegate() {
    let (_root, looped) = resume_fixture(
        &[
            ("j_orphan", "s_delegate", false),
            ("j_done", "s_delegate", true),
        ],
        true,
        true,
    );
    assert_eq!(
        looped.staged_orphans.backfill.len(),
        1,
        "the same ended delegate contributes one backfill"
    );
    assert_eq!(looped.staged_orphans.backfill[0].1.len(), 1);
}

#[test]
fn prepare_backfill_keeps_usage_from_an_unended_orphan_delegate() {
    let (_root, looped) = resume_fixture(&[("j_orphan", "s_delegate", false)], true, false);
    assert_eq!(looped.staged_orphans.backfill.len(), 1);
    assert_eq!(
        looped.staged_orphans.backfill[0].1[0].generation_id,
        GenerationId("g_resume_edge".into()),
        "orphan backfill does not require a final fiber_exited"
    );
}

#[test]
fn prepare_backfill_does_not_read_usage_from_an_unended_completed_delegate() {
    let (_root, looped) = resume_fixture(&[("j_done", "s_delegate", true)], true, false);
    assert!(
        looped.staged_orphans.backfill.is_empty(),
        "a completed job without a final fiber_exited is not backfilled"
    );
}

#[test]
fn delegate_ended_detects_final_fiber_exited() {
    let (_root, looped) = resume_fixture(&[("j_done", "s_delegate", true)], true, true);
    assert_eq!(looped.staged_orphans.backfill.len(), 1);
    assert_eq!(
        looped.staged_orphans.backfill[0].1[0].generation_id,
        GenerationId("g_resume_edge".into())
    );
}

#[test]
fn delegate_ended_rejects_log_without_fiber_exited() {
    let (_root, looped) = resume_fixture(&[("j_done", "s_delegate", true)], true, false);
    assert!(looped.staged_orphans.backfill.is_empty());
}

#[test]
fn resumed_finish_reports_a_branch_from_its_loaded_delegate_lines() {
    let (_root, looped) = resume_fixture(&[], false, false);
    let lines = branch_call_lines();
    let finish = looped.settled_finish(
        &JobId("j_resume_branch".into()),
        std::path::Path::new("/delegate"),
        &lines,
        &finish_exit(),
        None,
    );
    assert_eq!(finish.branches, Some(vec!["feat".into()]));
}

#[test]
fn resumed_finish_without_readable_branch_lines_still_completes() {
    let (_root, looped) = resume_fixture(&[], false, false);
    let finish = looped.settled_finish(
        &JobId("j_resume_missing_log".into()),
        std::path::Path::new("/delegate"),
        &[],
        &finish_exit(),
        None,
    );
    assert_eq!(finish.text, "finished");
    assert_eq!(finish.branches, None);
}

fn finish_exit() -> FiberExited {
    FiberExited {
        exit_code: 0,
        usage: Usage::default(),
        final_message: Some(FinalMessage {
            final_action_id: contract::ActionId("a_final".into()),
            text: "finished".into(),
        }),
        error: None,
        suspended_on: None,
        questions: None,
    }
}

fn branch_call_lines() -> Vec<contract::Envelope> {
    let action = "a_resume_branch";
    let line = |kind: &str, payload: serde_json::Value| contract::Envelope {
        kind: contract::events::EventKind::from_name(kind),
        session_id: SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
        ts: 1,
        schema_version: 1,
        turn_id: None,
        action_id: Some(contract::ActionId(action.into())),
        seq: None,
        payload: payload.as_object().unwrap().clone(),
    };
    vec![
        line(
            "tool_call_requested",
            serde_json::json!({
                "name": "shell",
                "arguments": {"command": "git switch -c feat"}
            }),
        ),
        line(
            "tool_call_started",
            serde_json::json!({
                "effects": [],
                "reversible": false,
                "arguments": {"command": "git switch -c feat"}
            }),
        ),
        line(
            "tool_call_completed",
            serde_json::json!({"status": "completed", "content": []}),
        ),
    ]
}

#[test]
fn settle_orphans_keeps_missing_delegate_orphaned() {
    let (_root, looped) = resume_fixture(&[("j_orphan", "s_missing", false)], false, false);
    assert_eq!(looped.staged_orphans.settled.len(), 1);
    assert!(
        matches!(
            looped.staged_orphans.settled.first(),
            Some(super::OrphanEnd::Orphaned(_))
        ),
        "a missing delegate log leaves the keeper's orphan completion intact"
    );
}

#[test]
fn delegate_ended_returns_false_when_the_delegate_directory_is_missing() {
    let (_root, looped) = resume_fixture(&[("j_done", "s_missing", true)], false, false);
    assert!(looped.staged_orphans.backfill.is_empty());
    assert!(
        looped.staged_orphans.settled.is_empty(),
        "a missing delegate directory is neither settled nor backfilled"
    );
}

#[test]
fn session_ended_settles_cancelled_but_bare_129_stays_failed() {
    let cause = Failure {
        code: ErrorCode::SessionEnded,
        message: "The session that started this delegate ended.".into(),
        retry_after_ms: None,
        provider: None,
    };
    let ended = FiberExited {
        exit_code: 129,
        usage: Usage::default(),
        final_message: None,
        error: Some(cause.clone()),
        suspended_on: None,
        questions: None,
    };
    let completed = super::settle_completed(&JobId("j_session_ended".into()), &ended);
    assert_eq!(completed.status, Outcome::Cancelled);
    assert_eq!(completed.error, Some(cause));
    assert_eq!(
        completed
            .process
            .as_ref()
            .and_then(|process| process.exit_code),
        Some(129)
    );

    let ordinary = FiberExited {
        exit_code: 129,
        usage: Usage::default(),
        final_message: None,
        error: None,
        suspended_on: None,
        questions: None,
    };
    let completed = super::settle_completed(&JobId("j_ordinary_129".into()), &ordinary);
    assert_eq!(completed.status, Outcome::Failed);
    assert_eq!(
        completed.error.as_ref().map(|error| error.code.name()),
        Some("nonzero_exit")
    );
}

#[test]
fn keeper_resume_removes_a_reopened_job_once_and_keeps_the_rest_of_the_fold() {
    let (_root, mut folded) = folded();
    let end = folded.end;
    let window = folded.window;
    let workspace = folded.workspace.clone();
    folded.keep_jobs(&[JobId("j_again".into()), JobId("j_run".into())]);
    assert_eq!(orphans(&folded), ["j_kept"].into_iter().collect());
    // The replay, the delegate sessions and the window are untouched.
    assert_eq!(folded.end, end);
    assert_eq!(folded.window, window);
    assert_eq!(folded.workspace, workspace);
    assert!(folded.delegate_sessions.is_empty());
    // Keeping a job twice is the same as once.
    folded.keep_jobs(&[JobId("j_again".into())]);
    assert_eq!(orphans(&folded), ["j_kept"].into_iter().collect());
}

#[test]
fn listed_tools_answers_the_latest_builds_flag_and_names() {
    let root = fakes::TempDir::new("fiber-listed-tools");
    let log = log::Log::create(
        root.path(),
        SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    log.append(
        &Event::SessionStarted(SessionStarted::new(
            "/w".into(),
            Variables {
                path: String::new(),
                names: Vec::new(),
                source: VariablesSource::Inherited,
            },
        )),
        None,
        None,
    )
    .unwrap();
    assert_eq!(resumed(log.dir()).unwrap().listed_tools(), None);
    let build = |built_in_off, names: &[&str]| {
        let event = Event::PreambleBuilt(contract::events::PreambleBuilt {
            built_in_off,
            reason: contract::events::PreambleReason::Start,
            model: "m".into(),
            context_window: 100,
            trigger_at: None,
            budget: None,
            thinking: None,
            tool_choice: "auto".into(),
            cache_lifetime: contract::events::CacheLifetime::OneHour,
            credential: None,
            system_prompt: String::new(),
            tools: names
                .iter()
                .map(|name| contract::events::SentTool {
                    name: (*name).to_owned(),
                    registered_by: "builtin".to_owned(),
                    deferred: false,
                    definition: serde_json::Map::new(),
                })
                .collect(),
            replaced: Vec::new(),
            script_only: Vec::new(),
        });
        log.append(&event, None, None).unwrap();
    };
    build(false, &["read", "write"]);
    build(true, &["write"]);
    assert_eq!(
        resumed(log.dir()).unwrap().listed_tools(),
        Some((true, ["write".to_owned()].into()))
    );
}
