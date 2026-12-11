//! What the `log` tests share: a temporary directory and events built from
//! their JSON.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "each test file uses a different part; test code may unwrap, expect, panic and index (docs/code-quality.md, \"Lints\"), helpers outside a #[test] included"
)]

use std::fs;
use std::path::{Path, PathBuf};

use contract::SessionId;
use contract::events::{Event, EventKind};
use serde_json::{Value, json};

#[path = "../../src/fixtures.rs"]
mod fixtures;
pub(crate) use fixtures::*;

/// A temporary directory standing in for a project's `sessions/`, removed
/// when dropped.
pub(crate) struct TestDir(fakes::TempDir);

impl TestDir {
    pub(crate) fn new(name: &str) -> Self {
        let dir = fakes::TempDir::new(&format!("log-{name}"));
        // `Log::create` fsyncs each directory it makes, and a test counts
        // this path among them, so the name is claimed and then left absent.
        fs::remove_dir(dir.path()).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        self.0.path()
    }

    /// The session directory of `id` under this directory.
    pub(crate) fn session(&self, id: &SessionId) -> PathBuf {
        self.path().join(id.as_str())
    }
}

pub(crate) fn id(s: &str) -> SessionId {
    fixture_id(s)
}

/// The prefix a readable test label selects after [`fixture_id`] encodes it.
pub(crate) fn selector(label: &str) -> String {
    if label.is_empty() || label.contains('/') || label.contains('\\') || !label.starts_with("s_") {
        return label.to_owned();
    }
    let suffix = label.strip_prefix("s_").unwrap_or(label);
    if suffix
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return label.to_owned();
    }
    let mut hex = String::new();
    for byte in suffix.bytes().take(8) {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("s_{hex}")
}

pub(crate) fn empty(kind: &str) -> Event {
    event(kind, json!({}))
}

pub(crate) fn session_started() -> Event {
    event(
        "session_started",
        json!({"workspace": "/w",
            "variables": {"path": "/usr/bin", "names": [], "source": "inherited"}}),
    )
}

pub(crate) fn delta(text: &str) -> Event {
    event("assistant_message_delta", json!({"text": text}))
}

pub(crate) fn message_completed() -> Event {
    event(
        "assistant_message_completed",
        json!({"outcome": "completed", "text": "hi"}),
    )
}

pub(crate) fn tool_call_started() -> Event {
    event(
        "tool_call_started",
        json!({"effects": [], "reversible": true}),
    )
}

pub(crate) fn tool_call_completed() -> Event {
    event(
        "tool_call_completed",
        json!({"status": "completed", "content": []}),
    )
}

/// The lines of a session directory's `events.jsonl`, as JSON.
pub(crate) fn lines(dir: &Path) -> Vec<Value> {
    fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Each line's `kind` and `seq`.
pub(crate) fn kinds_and_seqs(dir: &Path) -> Vec<(EventKind, Option<u64>)> {
    lines(dir)
        .iter()
        .map(|l| {
            (
                EventKind::from_name(l["kind"].as_str().unwrap()),
                l["seq"].as_u64(),
            )
        })
        .collect()
}

/// How many lines a watcher's queue holds, and a catch-up page's size: the
/// log crate's `CAPACITY`.
pub(crate) const CAPACITY: usize = 1024;
