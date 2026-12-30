//! Refuses declared working-tree restores using durable call evidence.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use contract::ActionId;
use contract::events::{CallStatus, Event, Outcome, ToolCallRequested};

/// Calls and success lines since compaction, independent of reviewer rendering.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RestoreGuard {
    calls: BTreeMap<ActionId, (ToolCallRequested, Vec<String>)>,
}

impl RestoreGuard {
    /// Retains only requested calls and their successful file-change paths.
    pub(crate) fn fold(&mut self, event: &Event, action: Option<&ActionId>) {
        if matches!(event, Event::CompactionCompleted(done) if done.outcome == Outcome::Completed) {
            *self = Self::default();
        }
        if let Event::ToolCallRequested(call) = event
            && let Some(action) = action
        {
            self.calls
                .insert(action.clone(), (call.clone(), Vec::new()));
        }
        if let Event::ToolCallCompleted(done) = event
            && done.status == CallStatus::Completed
            && let Some(action) = action
            && let Some((_, successful)) = self.calls.get_mut(action)
            && let Some(changes) = &done.changes
        {
            successful.extend(changes.iter().map(|change| change.path.clone()));
        }
    }

    /// Matches tool-declared restore targets against tool-declared edit attempts.
    pub(crate) fn refused(
        &self,
        targets: &[PathBuf],
        workspace: &Path,
        edit_path: impl Fn(&ToolCallRequested) -> Option<String>,
    ) -> Option<String> {
        if targets.is_empty() {
            return None;
        }
        let edits: Vec<_> = self
            .calls
            .values()
            .filter_map(|(call, successful)| edit_path(call).map(|path| (path, successful)))
            .collect();
        for target in targets {
            let target = identity(target);
            let success = edits.iter().any(|(_, paths)| {
                paths
                    .iter()
                    .any(|path| identity(&workspace.join(path)) == target)
            });
            if !success
                && let Some((path, _)) = edits
                    .iter()
                    .find(|(path, _)| identity(&workspace.join(path)) == target)
            {
                return Some(path.clone());
            }
        }
        None
    }
}

// Resolve existing prefixes before lexical cleanup: an alias followed by `..`
// must follow the filesystem, not its spelling. Missing leaves still match.
fn identity(path: &Path) -> PathBuf {
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        return identity(parent).join(name);
    }
    let mut result = PathBuf::new();
    for component in path.components() {
        if component == Component::ParentDir {
            result.pop();
        } else if component != Component::CurDir {
            result.push(component);
        }
    }
    result
}
