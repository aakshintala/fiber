//! What the `log` tests share: a temporary directory and events built from
//! their JSON.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "each test file uses a different part; test code may unwrap, panic and index (docs/code-quality.md, \"Lints\"), helpers outside a #[test] included"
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
        fs::remove_file(dir.path().join(".fiber-owner-pid")).unwrap();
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
        self.path().join(&id.0)
    }
}

pub(crate) fn id(s: &str) -> SessionId {
    SessionId(s.to_owned())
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
