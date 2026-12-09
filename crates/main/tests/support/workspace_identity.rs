use serde_json::{Value, json};

use super::{Socket, kinds, until};

const WORKSPACE_IDENTITY_ORDER_DOC: &str = r#"`docs/events.md`, "`workspace_identified`": Durable. A new session writes this event after `session_started` from a background thread."#;

#[track_caller]
fn assert_identity_order(lines: &[Value]) {
    let identities: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "workspace_identified")
        .collect();
    assert!(
        identities.len() <= 1,
        "at most one identity event: {lines:?}"
    );
    if !identities.is_empty() {
        fakes::event_kinds::assert_order(
            &kinds(lines),
            ("session_started", "workspace_identified"),
            fakes::event_kinds::Relation::After,
            WORKSPACE_IDENTITY_ORDER_DOC,
        );
    }
}

/// Keeps strict kind assertions compatible with the optional identity event.
#[track_caller]
pub(crate) fn without_optional_workspace_identity(lines: &[Value]) -> Vec<Value> {
    assert_identity_order(lines);
    lines
        .iter()
        .filter(|line| line["kind"] != "workspace_identified")
        .cloned()
        .collect()
}

/// Allows the optional identity event while keeping every other kind exact.
#[track_caller]
pub(crate) fn kinds_without_optional_workspace_identity(lines: &[Value]) -> Vec<&str> {
    assert_identity_order(lines);
    lines
        .iter()
        .filter(|line| line["kind"] != "workspace_identified")
        .map(|line| line["kind"].as_str().unwrap())
        .collect()
}

/// Waits for and verifies the new session's workspace identity.
pub(crate) fn await_workspace_identity(
    client: &Socket,
    session: &str,
    what: &str,
    roots: &[String],
    read_log: impl FnOnce() -> Vec<Value>,
) {
    let identified = until(client, what, |line| {
        line["session_id"] == session && line["kind"] == "workspace_identified"
    });
    assert_eq!(
        identified.last().unwrap()["payload"]["root_commits"],
        json!(roots),
        "the fresh session records its own repository roots"
    );

    let log = read_log();
    assert_identity_order(&log);
    let identities: Vec<_> = log
        .iter()
        .enumerate()
        .filter(|(_, line)| line["kind"] == "workspace_identified")
        .collect();
    assert_eq!(identities.len(), 1, "one identity event: {log:?}");
    let started = log
        .iter()
        .position(|line| line["kind"] == "session_started")
        .unwrap();
    assert!(
        started < identities[0].0,
        "identity follows session_started"
    );
    assert_eq!(identities[0].1["payload"]["root_commits"], json!(roots));
}
