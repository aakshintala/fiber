//! The listing written straight to bytes holds the bytes its `Value` tree
//! wrote: the same keys, in the same order, and the same keys left out.

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]

use contract::events::SessionStatus;
use serde_json::{Value, json};

use super::*;

/// A status in `state` with that state's keys, and every other optional
/// key present.
fn full(state: Value) -> SessionStatus {
    let mut payload = json!({
        "name": "n \"quoted\"\n", "named": true, "workspace": "/w", "project": "-w",
        "project_path": "/p", "parent": "s_0123456789abcdef", "supervised": true,
        "model": "p/m", "thinking": "high", "closing": true, "since": 1,
        "output_at": 2, "tool_output_at": 3, "started": 4, "calls": 5, "repeats": 6,
        "turns": 7, "step": "read a", "git": {"branch": null},
        "context": {"tokens": 8, "window": 9}, "cache_expires": 10,
        "spend": {
            "tokens": {"input": 11, "cache_read": 12, "cache_write": {"b": 1, "a": 2}, "output": 13},
            "cost": 0.1, "subscription_cost": 1e300,
        },
        "delegates": 14, "jobs": 15, "clients": 16,
    });
    for (key, value) in state.as_object().unwrap() {
        payload[key] = value.clone();
    }
    serde_json::from_value(payload).unwrap()
}

/// A status with every optional key left out.
fn bare() -> SessionStatus {
    serde_json::from_value(json!({
        "name": "", "workspace": "/w", "project": "-w", "model": "p/m", "state": "idle",
        "since": 1, "started": 2, "calls": 0,
        "spend": {
            "tokens": {"input": 0, "cache_read": 0, "cache_write": {}, "output": 0},
            "cost": null, "subscription_cost": 0.0,
        },
        "delegates": 0, "jobs": 0, "clients": 0,
    }))
    .unwrap()
}

fn row(status: Option<SessionStatus>, archived: bool) -> RecentRow {
    RecentRow {
        session_id: SessionId::parse("s_aaaaaaaaaaaaaaaa").unwrap(),
        ts: 1,
        project: "-w".to_owned(),
        workspace: "/w".to_owned(),
        name: "n".to_owned(),
        how: Left::Crashed,
        status,
        archived,
    }
}

#[test]
fn a_listing_holds_the_bytes_its_tree_wrote() {
    let mut statuses: Vec<SessionStatus> = [
        json!({"state": "streaming"}),
        json!({"state": "tool", "tool": "bash"}),
        json!({"state": "retrying"}),
        json!({"state": "waiting", "waiting": {
            "request_id": "r_0123456789abcdef", "kind": "question", "summary": "which?"
        }}),
        json!({"state": "jobs"}),
        json!({"state": "idle"}),
    ]
    .map(full)
    .into();
    statuses.push(bare());
    let live: Vec<(String, SessionStatus)> = statuses
        .iter()
        .map(|status| ("s_bbbbbbbbbbbbbbbb".to_owned(), status.clone()))
        .collect();
    let mut exited: Vec<RecentRow> = statuses
        .into_iter()
        .map(|status| row(Some(status), false))
        .collect();
    exited.push(row(None, true));

    let entries: Vec<Value> = live
        .iter()
        .map(|(id, status)| json!({"session_id": id, "status": status}))
        .collect();
    let tree = json!({"live": entries, "exited": exited});
    let written = serde_json::to_string(&Listing { live, exited }).unwrap();
    assert_eq!(written, serde_json::to_string(&tree).unwrap());
}
