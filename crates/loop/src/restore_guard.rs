//! Refuses named working-tree restores with only unsuccessful shown edits.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use contract::ActionId;
use contract::events::{CallStatus, Event, Outcome};

/// Evidence folded from durable events, never from reviewer request text.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RestoreGuard {
    attempted: BTreeSet<String>,
    successful: BTreeSet<String>,
    edits: BTreeSet<ActionId>,
}

impl RestoreGuard {
    /// Records the calls and success lines that survive the compaction boundary.
    pub(crate) fn fold(&mut self, event: &Event, action: Option<&ActionId>) {
        if matches!(event, Event::CompactionCompleted(done) if done.outcome == Outcome::Completed) {
            *self = Self::default();
        }
        if let Event::ToolCallRequested(call) = event
            && matches!(call.name.as_str(), "write" | "edit")
            && let Some(action) = action
        {
            let path = call
                .repair
                .as_ref()
                .and_then(|repair| repair.repaired.get("path"))
                .or_else(|| call.arguments.get("path"))
                .and_then(serde_json::Value::as_str);
            if let Some(path) = path {
                self.attempted.insert(path.into());
                self.edits.insert(action.clone());
            }
        }
        if let Event::ToolCallCompleted(done) = event
            && let Some(action) = action
            && self.edits.remove(action)
            && done.status == CallStatus::Completed
            && let Some(changes) = &done.changes
        {
            self.successful
                .extend(changes.iter().map(|change| change.path.clone()));
        }
    }

    /// Returns the explicitly named file whose earlier work must not be discarded.
    pub(crate) fn refused(
        &self,
        command: &str,
        directory: &Path,
        workspace: &Path,
    ) -> Option<String> {
        for part in command_words(command) {
            let Some(git) = part
                .iter()
                .position(|word| word == "git" || word.ends_with("/git"))
            else {
                continue;
            };
            let mut cwd = directory.to_path_buf();
            let mut args = part.iter().skip(git + 1);
            let operation = loop {
                let Some(arg) = args.next() else { break None };
                if arg == "-C" {
                    if let Some(path) = args.next() {
                        cwd = cwd.join(path);
                    }
                } else if let Some(path) = arg.strip_prefix("-C") {
                    cwd = cwd.join(path);
                } else if arg == "--work-tree" {
                    if let Some(path) = args.next() {
                        cwd = directory.join(path);
                    }
                } else if let Some(path) = arg.strip_prefix("--work-tree=") {
                    cwd = directory.join(path);
                } else if arg == "-c" || arg == "--git-dir" {
                    args.next();
                } else if !arg.starts_with('-') {
                    break Some(arg.as_str());
                }
            };
            if !matches!(operation, Some("restore" | "checkout")) {
                continue;
            }
            let args: Vec<_> = args.collect();
            let staged = args
                .iter()
                .take_while(|arg| arg.as_str() != "--")
                .any(|arg| arg.as_str() == "--staged" || short_option(arg, 'S'));
            let worktree = args
                .iter()
                .take_while(|arg| arg.as_str() != "--")
                .any(|arg| arg.as_str() == "--worktree" || short_option(arg, 'W'));
            if operation == Some("restore") && staged && !worktree {
                continue;
            }
            let mut literal = false;
            let mut skip_value = false;
            for arg in args {
                if skip_value {
                    skip_value = false;
                    continue;
                }
                if !literal && arg == "--" {
                    literal = true;
                    continue;
                }
                if !literal
                    && matches!(
                        arg.as_str(),
                        "--source" | "-s" | "--conflict" | "--pathspec-from-file"
                    )
                {
                    skip_value = true;
                    continue;
                }
                if !literal && arg.starts_with('-') {
                    continue;
                }
                let target = normalize(&cwd.join(arg));
                for path in &self.attempted {
                    if normalize(&workspace.join(path)) == target
                        && !self
                            .successful
                            .iter()
                            .any(|success| normalize(&workspace.join(success)) == target)
                    {
                        return Some(path.clone());
                    }
                }
            }
        }
        None
    }
}

fn short_option(word: &str, option: char) -> bool {
    word.starts_with('-')
        && !word.starts_with("--")
        && word.chars().skip(1).all(|ch| matches!(ch, 'S' | 'W' | 'q'))
        && word.contains(option)
}

fn normalize(path: &Path) -> PathBuf {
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

// Only literal command words are needed: this is not a shell interpreter.
fn command_words(command: &str) -> Vec<Vec<String>> {
    let mut result = Vec::new();
    let mut part = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            if ch != '\n' {
                word.push(ch);
                started = true;
            }
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
            started = true;
        } else if quote.is_none() && (ch.is_whitespace() || matches!(ch, ';' | '&' | '|')) {
            if started {
                part.push(std::mem::take(&mut word));
                started = false;
            }
            if matches!(ch, ';' | '&' | '|' | '\n') && !part.is_empty() {
                result.push(std::mem::take(&mut part));
            }
        } else {
            word.push(ch);
            started = true;
        }
    }
    if started {
        part.push(word);
    }
    if !part.is_empty() {
        result.push(part);
    }
    result
}
