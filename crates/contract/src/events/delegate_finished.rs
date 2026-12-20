//! The `delegate_finished` a resumed parent settles from the delegate's
//! own log (`docs/delegates.md`, "Lifetime": "it writes the
//! `delegate_finished` from the delegate's own log"): the moved arm of the
//! live `outcome()` fold, called by `outcome()` and by loop's orphan
//! settle, the one `DelegateFinished` builder either reaches.

use std::collections::{BTreeMap, BTreeSet};

use super::{CallStatus, DelegateFinished, Event, FiberExited};
use crate::{ActionId, Envelope, JobId};
use serde_json::Value;

/// A Fiber delegate's final message file, relative to the delegate's own
/// session directory (`docs/delegates.md`, "Results").
pub const FINAL_MESSAGE: &str = "artifacts/final.md";

/// Projects branch names from successful, completed shell calls in a delegate's structured log.
///
/// A rewritten call contributes only when its request and executed arguments
/// both carry the same branch-creation command.
pub fn branches_from_log(lines: &[Envelope]) -> Vec<String> {
    let mut indices = BTreeMap::<ActionId, usize>::new();
    let mut calls = Vec::<BranchEvidence>::new();

    for line in lines {
        let Some(action_id) = line.action_id.as_ref() else {
            continue;
        };
        let Ok(Some(event)) = Event::from_envelope(line) else {
            continue;
        };

        if let Event::ToolCallRequested(requested) = &event {
            if requested.name == "shell" {
                let index = calls.len();
                indices.insert(action_id.clone(), index);
                calls.push(BranchEvidence {
                    requested_branch: branch_from_arguments(&requested.arguments),
                    executed_arguments_match: true,
                    completed_successfully: false,
                });
            }
            continue;
        }

        if let Event::ToolCallStarted(started) = &event {
            if let (Some(arguments), Some(index)) =
                (started.arguments.as_ref(), indices.get(action_id).copied())
            {
                if let Some(call) = calls.get_mut(index) {
                    let executed = branch_from_arguments(&Value::Object(arguments.clone()));
                    let matches_request = call
                        .requested_branch
                        .as_ref()
                        .is_some_and(|branch| executed.as_ref() == Some(branch));
                    call.executed_arguments_match &= matches_request;
                }
            }
            continue;
        }

        if let Event::ToolCallCompleted(completed) = &event {
            if let Some(index) = indices.get(action_id).copied() {
                if let Some(call) = calls.get_mut(index) {
                    call.completed_successfully = completed.status == CallStatus::Completed;
                }
            }
        }
    }

    let mut seen = BTreeSet::new();
    let mut branches = Vec::new();
    for call in calls {
        if call.completed_successfully && call.executed_arguments_match {
            if let Some(branch) = call.requested_branch {
                if seen.insert(branch.clone()) {
                    branches.push(branch);
                }
            }
        }
    }
    branches
}

#[derive(Debug)]
struct BranchEvidence {
    requested_branch: Option<String>,
    executed_arguments_match: bool,
    completed_successfully: bool,
}

fn branch_from_arguments(arguments: &Value) -> Option<String> {
    branch_from_command(arguments.get("command")?.as_str()?)
}

fn branch_from_command(command: &str) -> Option<String> {
    let words = command.split_whitespace().collect::<Vec<_>>();
    let branch = match words.as_slice() {
        ["git", "switch", "-c", branch]
        | ["git", "checkout", "-b", branch]
        | ["git", "branch", branch] => *branch,
        ["git", "worktree", "add", "-b", branch, _path] => *branch,
        _ => return None,
    };
    let branch = if let Some(quoted) = branch
        .strip_prefix('\'')
        .and_then(|word| word.strip_suffix('\''))
    {
        quoted
    } else if let Some(quoted) = branch
        .strip_prefix('"')
        .and_then(|word| word.strip_suffix('"'))
    {
        quoted
    } else if branch.starts_with(['\'', '"']) || branch.ends_with(['\'', '"']) {
        return None;
    } else {
        branch
    };
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.chars().any(|character| {
            matches!(
                character,
                '\'' | '"' | '\\' | ';' | '&' | '|' | '<' | '>' | '`' | '$' | '(' | ')'
            )
        })
    {
        return None;
    }
    Some(branch.to_owned())
}

impl FiberExited {
    /// The finish the exit line carries: the final message's text, the
    /// questions and usage copied through, no worktree and no artifact.
    /// The live drive bounds the text and assigns the worktree after the
    /// fold; a resumed settle bounds it at its own write and assigns the
    /// recorded worktree after, through the injected inspection.
    pub fn delegate_finished(&self, job_id: &JobId) -> DelegateFinished {
        DelegateFinished {
            job_id: job_id.clone(),
            text: self
                .final_message
                .as_ref()
                .map(|message| message.text.clone())
                .unwrap_or_default(),
            artifact: None,
            artifact_absolute: None,
            questions: self.questions.clone(),
            usage: self.usage.clone(),
            worktree: None,
            changed_by: None,
            branches: None,
        }
    }
}

#[cfg(test)]
#[path = "delegate_finished_tests.rs"]
mod tests;
