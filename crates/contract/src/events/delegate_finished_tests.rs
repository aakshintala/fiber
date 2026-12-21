//! Tests first for the extracted settle fold: the finish mirrors the live
//! arm on every exit shape, with the usage copied through and no worktree.

use super::super::{DelegateFinished, FiberExited, FinalMessage};
use crate::events::EventKind;
use crate::shapes::Failure;
use crate::shapes::{Tokens, Usage};
use crate::{ActionId, Envelope, ErrorCode, JobId, SessionId, TurnId};
use serde_json::{Value, json};

#[test]
fn extracts_the_four_documented_branch_creation_forms() {
    for (command, branch) in [
        ("git switch -c feat", "feat"),
        ("git checkout -b feat", "feat"),
        ("git branch feat", "feat"),
        ("git worktree add -b feat /tmp/feat", "feat"),
    ] {
        let lines = call_events("a_1", command, None, "completed");
        assert_eq!(super::branches_from_log(&lines), vec![branch], "{command}");
    }
}

#[test]
fn requires_a_successful_completed_shell_call() {
    for status in ["failed", "denied", "cancelled"] {
        let lines = call_events("a_1", "git switch -c feat", None, status);
        assert!(super::branches_from_log(&lines).is_empty(), "{status}");
    }

    let mut unfinished = call_events("a_1", "git switch -c feat", None, "completed");
    unfinished.pop();
    assert!(super::branches_from_log(&unfinished).is_empty());

    let mut mismatched = call_events("a_1", "git switch -c feat", None, "completed");
    mismatched[2].action_id = Some(ActionId("a_2".into()));
    assert!(super::branches_from_log(&mismatched).is_empty());

    let mut wrong_tool = call_events("a_1", "git switch -c feat", None, "completed");
    wrong_tool[0]
        .payload
        .insert("name".into(), json!("not-shell"));
    assert!(super::branches_from_log(&wrong_tool).is_empty());
}

#[test]
fn request_and_executed_arguments_must_agree_on_branch_creation() {
    let rewritten_to_branch =
        call_events("a_1", "git status", Some("git switch -c feat"), "completed");
    assert!(super::branches_from_log(&rewritten_to_branch).is_empty());

    let rewritten_away = call_events("a_1", "git switch -c feat", Some("git status"), "completed");
    assert!(super::branches_from_log(&rewritten_away).is_empty());

    let unchanged = call_events(
        "a_1",
        "git switch -c feat",
        Some("git switch -c feat"),
        "completed",
    );
    assert_eq!(super::branches_from_log(&unchanged), vec!["feat"]);
}

#[test]
fn branch_creation_names_are_deduplicated_in_log_order() {
    let mut lines = call_events("a_1", "git switch -c feat", None, "completed");
    lines.extend(call_events(
        "a_2",
        "git checkout -b topic",
        None,
        "completed",
    ));
    lines.extend(call_events("a_3", "git branch feat", None, "completed"));
    assert_eq!(super::branches_from_log(&lines), vec!["feat", "topic"]);
}

#[test]
fn non_creating_git_branch_flags_add_no_branch_evidence() {
    for command in [
        "git branch -d",
        "git branch -d feat",
        "git branch -D feat",
        "git branch -m feat topic",
        "git branch -M feat topic",
        "git branch --list feat",
        "git branch -a",
        "git branch -r",
    ] {
        let lines = call_events("a_1", command, None, "completed");
        assert!(super::branches_from_log(&lines).is_empty(), "{command}");
    }
}

#[test]
fn unmatched_leading_or_trailing_quotes_are_rejected() {
    for command in [
        "git switch -c 'feat",
        "git switch -c feat'",
        r#"git switch -c "feat"#,
        r#"git switch -c feat""#,
    ] {
        let lines = call_events("a_1", command, None, "completed");
        assert!(super::branches_from_log(&lines).is_empty(), "{command}");
    }
}

#[test]
fn unrelated_git_commands_add_no_branch_evidence() {
    for command in [
        "git status",
        "git switch feat",
        "git checkout feat",
        "git worktree add /tmp/feat feat",
        "git branch",
        "echo git switch -c feat",
    ] {
        let lines = call_events("a_1", command, None, "completed");
        assert!(super::branches_from_log(&lines).is_empty(), "{command}");
    }
}

#[test]
fn branch_list_is_optional_and_old_event_lines_replay() {
    let mut finished = exited(0, Some("Done."), None).delegate_finished(&job_id());
    assert_eq!(finished.branches, None);
    let line = serde_json::to_value(&finished).unwrap();
    assert!(line.get("branches").is_none(), "{line}");

    finished.branches = Some(vec!["feat".into()]);
    let line = serde_json::to_value(&finished).unwrap();
    assert_eq!(line["branches"], json!(["feat"]));
    assert_eq!(
        serde_json::from_value::<DelegateFinished>(line).unwrap(),
        finished
    );

    let old: DelegateFinished = serde_json::from_value(json!({
        "job_id": job_id(),
        "text": "Done.",
        "usage": usage(),
    }))
    .unwrap();
    assert_eq!(old.branches, None);
}

fn call_events(
    action_id: &str,
    requested_command: &str,
    started_command: Option<&str>,
    status: &str,
) -> Vec<Envelope> {
    let mut started = json!({"effects": ["executes"], "reversible": false});
    if let Some(command) = started_command {
        started["arguments"] = json!({"command": command});
    }
    vec![
        envelope(
            "tool_call_requested",
            action_id,
            json!({"name": "shell", "arguments": {"command": requested_command}}),
        ),
        envelope("tool_call_started", action_id, started),
        envelope(
            "tool_call_completed",
            action_id,
            json!({"status": status, "content": []}),
        ),
    ]
}

fn envelope(kind: &str, action_id: &str, payload: Value) -> Envelope {
    Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId("s_0123456789abcdef".into()),
        ts: 1,
        schema_version: 1,
        turn_id: Some(TurnId("t_1".into())),
        action_id: Some(ActionId(action_id.into())),
        seq: None,
        payload: payload.as_object().unwrap().clone(),
    }
}

fn job_id() -> JobId {
    JobId("j_0123456789abcdef".into())
}

fn usage() -> Usage {
    Usage {
        tokens: Tokens {
            input: 7,
            cache_read: 1,
            cache_write: std::collections::BTreeMap::new(),
            output: 3,
        },
        cost: Some(0.02),
        subscription_cost: 0.0,
    }
}

fn exited(code: i32, text: Option<&str>, error: Option<Failure>) -> FiberExited {
    FiberExited {
        exit_code: code,
        usage: usage(),
        final_message: text.map(|text| FinalMessage {
            final_action_id: ActionId("a_9".into()),
            text: text.to_owned(),
        }),
        error,
        suspended_on: None,
        questions: None,
    }
}

fn failed(message: &str) -> Failure {
    Failure {
        code: ErrorCode::InvalidArguments,
        message: message.to_owned(),
        retry_after_ms: None,
        provider: None,
    }
}

#[test]
fn a_finished_mirrors_the_live_arm_on_three_exits() {
    // A clean exit, a nonzero exit carrying its error, and a bare nonzero
    // exit: the text follows the final message in every row.
    for (line, text) in [
        (exited(0, Some("Done."), None), "Done."),
        (
            exited(1, Some("almost"), Some(failed("Bad model."))),
            "almost",
        ),
        (exited(1, None, None), ""),
    ] {
        let finished = line.delegate_finished(&job_id());
        assert_eq!(finished.job_id, job_id());
        assert_eq!(finished.text, text);
        assert_eq!(finished.artifact, None);
        assert_eq!(finished.worktree, None);
        assert_eq!(finished.changed_by, None);
    }
}

#[test]
fn usage_is_copied_from_the_exit_line() {
    // No aggregate is computed: the settle carries exactly what the exit
    // line reported.
    let line = exited(0, Some("Done."), None);
    let finished = line.delegate_finished(&job_id());
    assert_eq!(finished.usage, usage());
}

#[test]
fn the_final_message_file_is_artifacts_final_md() {
    assert_eq!(super::FINAL_MESSAGE, "artifacts/final.md");
}

#[test]
fn a_settled_finish_names_no_file_and_an_old_line_replays_without_one() {
    let mut finished = exited(0, Some("Done."), None).delegate_finished(&job_id());
    assert_eq!(finished.artifact_absolute, None);
    // An absent path is not written.
    let line = serde_json::to_value(&finished).unwrap();
    assert!(line.get("artifact_absolute").is_none(), "{line}");
    // A present path round-trips, and a line without the field replays as
    // none.
    finished.artifact_absolute = Some("/s/artifacts/final.md".into());
    let mut line = serde_json::to_value(&finished).unwrap();
    assert_eq!(line["artifact_absolute"], "/s/artifacts/final.md");
    let back: super::super::DelegateFinished = serde_json::from_value(line.clone()).unwrap();
    assert_eq!(back, finished);
    line.as_object_mut().unwrap().remove("artifact_absolute");
    let old: super::super::DelegateFinished = serde_json::from_value(line).unwrap();
    assert_eq!(old.artifact_absolute, None);
}
