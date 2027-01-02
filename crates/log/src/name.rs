//! The name a session was given (`docs/tools.md`, "Messaging other sessions"):
//! the latest `session_named` in its log, read from the end backwards.

use std::io::BufRead as _;
use std::path::{Component, Path, PathBuf};

use contract::SessionId;
use serde_json::{Map, Value};

/// The stored-name limit, in Unicode scalar values.
const NAME_LIMIT: usize = 80;

/// Removes formatting and controls and caps a stored name without splitting
/// a word when a boundary is available.
pub fn clean_name(text: &str) -> String {
    let mut source = text.chars().peekable();
    let mut cleaned = String::with_capacity(text.len());
    while let Some(ch) = source.next() {
        if ch == '\u{001b}' && source.peek() == Some(&'[') {
            source.next();
            for ch in source.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
            continue;
        }
        match ch {
            '\n' | '\t' => cleaned.push(' '),
            ch if ch.is_control() || is_name_formatting(ch) => {}
            ch => cleaned.push(ch),
        }
    }
    let mut chars = cleaned.trim_start().chars();
    let first: String = chars.by_ref().take(NAME_LIMIT).collect();
    if chars.next().is_none() {
        return first;
    }

    // The 80th character tells whether the 79-character prefix ends on a
    // boundary; otherwise retreat to the last boundary before the cap.
    let mut clipped: String = first.chars().take(NAME_LIMIT - 1).collect();
    let boundary_after_prefix = first
        .chars()
        .nth(NAME_LIMIT - 1)
        .is_some_and(char::is_whitespace);
    if !boundary_after_prefix
        && let Some((byte, _)) = clipped
            .char_indices()
            .rev()
            .find(|(_, ch)| ch.is_whitespace())
    {
        clipped.truncate(byte);
    }
    let end = clipped.trim_end().len();
    clipped.truncate(end);
    clipped.push('…');
    clipped
}

/// Whether a character is a zero-width or bidirectional formatting mark.
fn is_name_formatting(ch: char) -> bool {
    matches!(
        ch,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
    )
}

fn is_session_named(event: &Value) -> bool {
    event
        .get("kind")
        .and_then(Value::as_str)
        .is_some_and(|kind| {
            contract::events::EventKind::from_name(kind)
                == contract::events::EventKind::SessionNamed
        })
}

/// The latest `session_named` name in session `id`'s log under `home`,
/// read from the end backwards (`docs/tools.md`, "Messaging other
/// sessions"). `None` when the id is not one normal path component, the
/// directory is missing or a symlink, the log has no `session_named`, the
/// latest one cleared the name, or the log cannot be read.
pub fn session_name(home: &Path, id: &SessionId) -> Option<String> {
    // Checked before any path is built from it, so a path never leaves
    // `sessions/`.
    let mut parts = Path::new(id.as_str()).components();
    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
        return None;
    }
    let Ok(projects) = std::fs::read_dir(home.join("projects")) else {
        return None;
    };
    for project in projects.flatten() {
        let dir = project.path().join("sessions").join(id.as_str());
        // `symlink_metadata` does not follow a link: a linked directory is
        // not a session.
        if !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.file_type().is_dir()) {
            continue;
        }
        if let found @ Some(_) = crate::scan::last_line_where(&dir, |line| {
            let event: Value = serde_json::from_slice(line).ok()?;
            if !is_session_named(&event) {
                return None;
            }
            match event.get("payload")?.get("name") {
                // Cleared: the sender goes by its id alone.
                Some(Value::Null) => Some(None),
                Some(Value::String(name)) => Some(Some(name.clone())),
                // Missing or another type: not a name, read on.
                Some(_) | None => None,
            }
        }) {
            return found.flatten();
        }
    }
    None
}

/// The display name shown for the session in `dir`: the latest
/// `session_named` value, or the first prompt after a cleared or absent
/// name. A provisional `by: fork` name yields to the first prompt, as in
/// `session_status`. An explicit empty name stays empty.
pub fn session_display_name(dir: &Path) -> Option<String> {
    let (name, fork) = crate::scan::last_line_where(dir, |line| {
        let event: Value = serde_json::from_slice(line).ok()?;
        if !is_session_named(&event) {
            return None;
        }
        let payload = event.get("payload");
        let field = |key| {
            payload
                .and_then(|payload| payload.get(key))
                .and_then(Value::as_str)
        };
        Some((
            field("name").map(str::to_owned),
            field("by") == Some("fork"),
        ))
    })
    .unwrap_or_default();
    if name.is_some() && !fork {
        return name;
    }

    let prompt = crate::lines(dir).ok().and_then(|lines| {
        lines
            .flatten()
            .filter(|line| line.kind() == contract::events::EventKind::TurnStarted)
            .find_map(|line| first_prompt(&line.payload))
    });
    prompt.or(name)
}

/// The joined text parts of a `turn_started`'s first driver message; `None`
/// when the turn has none, as after `/compact`. Shared with session search so
/// its naming rule stays aligned with the status fold's.
pub(crate) fn first_prompt(payload: &Map<String, Value>) -> Option<String> {
    let items = payload.get("input").and_then(Value::as_array);
    let message = items.into_iter().flatten().find(|item| {
        item.get("type").and_then(Value::as_str) == Some("message")
            && item.get("source").and_then(Value::as_str) == Some("driver")
    });
    Some(
        message?
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect(),
    )
}

/// The session directories for `id` under `home`: one per project, in
/// `read_dir` order, keeping only real directories. `None` when the id
/// is not one normal path component, so a path never leaves `sessions/`,
/// or when the projects directory cannot be read.
fn session_dirs<'a>(
    home: &'a Path,
    id: &'a SessionId,
) -> Option<impl Iterator<Item = PathBuf> + 'a> {
    // Checked before any path is built from it, so a path never leaves
    // `sessions/`.
    let mut parts = Path::new(id.as_str()).components();
    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some() {
        return None;
    }
    let projects = std::fs::read_dir(home.join("projects")).ok()?;
    Some(
        projects
            .flatten()
            .map(|project| project.path().join("sessions").join(id.as_str()))
            .filter(|dir| {
                // `symlink_metadata` does not follow a link: a linked directory is
                // not a session.
                std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir())
            }),
    )
}

/// The sender's parent session in session `id`'s log under `home`: the
/// first `session_started`'s `parent.session_id` (`docs/delegates.md`).
/// `None` under the same unreadable-log conditions as [`session_name`],
/// and when the session is top-level or its first line names no parent.
/// The log is the only authority for what happened in a session
/// (`docs/adr/0001-session-log-is-the-only-state-of-record.md`), which
/// covers fresh delegates, resumed delegates and top-level sessions
/// uniformly.
pub fn session_parent(home: &Path, id: &SessionId) -> Option<SessionId> {
    for dir in session_dirs(home, id)? {
        if let found @ Some(_) = first_parent(&dir) {
            return found.flatten();
        }
    }
    None
}

/// The `parent.session_id` of the first `session_started` line in `dir`'s
/// log: `Some(None)` when the first line starts a session with no parent,
/// `None` when the log cannot be read or starts with anything else. Bytes
/// without a closing newline are a torn write and read as nothing, as the
/// backwards scan treats them.
fn first_parent(dir: &Path) -> Option<Option<SessionId>> {
    let file = crate::open_log(dir).ok()?;
    let mut first = Vec::new();
    std::io::BufReader::new(file)
        .read_until(b'\n', &mut first)
        .ok()?;
    if first.is_empty() || first.last() != Some(&b'\n') {
        return None;
    }
    let view = crate::scan::SessionStarted::parse(&first)?;
    Some(view.parent())
}

#[cfg(test)]
#[path = "name_tests.rs"]
mod tests;
