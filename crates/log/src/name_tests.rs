//! Tests for the sender-name lookup: the latest `session_named` in the
//! sender's log, read from the end backwards.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;

use contract::SessionId;
use serde_json::json;

use super::{clean_name, session_name, session_parent};

const SENDER: &str = "s_sender00000001";

fn id(text: &str) -> SessionId {
    if text.starts_with("s_") {
        crate::fixtures::fixture_id(text)
    } else {
        serde_json::from_value(serde_json::Value::String(text.to_owned()))
            .expect("SessionId keeps its transparent serde representation")
    }
}

/// Writes `lines` as the sender's log under project `project` of `home`.
fn plant(home: &std::path::Path, project: &str, sender: &str, lines: &[String]) {
    let sender = if sender.starts_with("s_") {
        id(sender).as_str().to_owned()
    } else {
        sender.to_owned()
    };
    let dir = home
        .join("projects")
        .join(project)
        .join("sessions")
        .join(sender);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
}

fn named(name: serde_json::Value) -> String {
    json!({"kind": "session_named", "payload": {"name": name, "by": "person"}}).to_string()
}

fn other() -> String {
    json!({"kind": "turn_started", "payload": {"name": "not a name"}}).to_string()
}

fn event(kind: &str, seq: u64, payload: serde_json::Value) -> String {
    json!({
        "kind": kind,
        "session_id": id(SENDER),
        "ts": seq,
        "schema_version": contract::SCHEMA_VERSION,
        "seq": seq,
        "payload": payload,
    })
    .to_string()
}

fn prompt(text: &str) -> serde_json::Value {
    json!({
        "input": [{"type": "message", "source": "driver", "content": [{"type": "text", "text": text}]}]
    })
}

fn display_dir(home: &std::path::Path, project: &str) -> std::path::PathBuf {
    home.join("projects")
        .join(project)
        .join("sessions")
        .join(id(SENDER).as_str())
}

#[test]
fn with_no_projects_there_is_no_name() {
    let home = fakes::TempDir::new("log-name-none");
    assert_eq!(session_name(home.path(), &id(SENDER)), None);
}

#[test]
fn display_name_uses_the_latest_session_named() {
    let home = fakes::TempDir::new("log-name-display-latest");
    plant(
        home.path(),
        "-a",
        SENDER,
        &[
            event("session_started", 0, json!({"workspace": "/w"})),
            event("turn_started", 1, prompt("first prompt")),
            event("session_named", 2, json!({"name": "old", "by": "person"})),
            event(
                "session_named",
                3,
                json!({"name": "latest", "by": "person"}),
            ),
        ],
    );
    assert_eq!(
        super::session_display_name(&display_dir(home.path(), "-a")),
        Some("latest".to_owned())
    );
}

#[test]
fn display_name_uses_the_first_prompt_when_name_is_absent_or_cleared() {
    let home = fakes::TempDir::new("log-name-display-prompt");
    let opening = event("session_started", 0, json!({"workspace": "/w"}));
    let first_turn = event("turn_started", 1, prompt("first prompt"));
    plant(
        home.path(),
        "-absent",
        SENDER,
        &[opening.clone(), first_turn.clone()],
    );
    plant(
        home.path(),
        "-cleared",
        SENDER,
        &[
            opening,
            first_turn,
            event("session_named", 2, json!({"name": "old", "by": "person"})),
            event("session_named", 3, json!({"name": null, "by": "person"})),
        ],
    );
    for project in ["-absent", "-cleared"] {
        assert_eq!(
            super::session_display_name(&display_dir(home.path(), project)),
            Some("first prompt".to_owned()),
            "{project}"
        );
    }
}

#[test]
fn display_name_keeps_an_explicit_empty_name() {
    let home = fakes::TempDir::new("log-name-display-empty");
    plant(
        home.path(),
        "-a",
        SENDER,
        &[
            event("session_started", 0, json!({"workspace": "/w"})),
            event("turn_started", 1, prompt("first prompt")),
            event("session_named", 2, json!({"name": "", "by": "person"})),
        ],
    );
    // A turn without a message, as after `/compact`, names nothing.
    plant(
        home.path(),
        "-b",
        SENDER,
        &[
            event(
                "turn_started",
                0,
                json!({"input": [{"type": "compaction"}]}),
            ),
            // An extension's message ahead of the person's prompt is not it.
            event(
                "turn_started",
                1,
                json!({"input": [
                    {"type": "message", "source": "extension", "extension": "e",
                     "content": [{"type": "text", "text": "context"}]},
                    {"type": "message", "source": "driver",
                     "content": [{"type": "text", "text": "later prompt"}]},
                ]}),
            ),
        ],
    );
    assert_eq!(
        super::session_display_name(&display_dir(home.path(), "-b")),
        Some("later prompt".to_owned())
    );
    assert_eq!(
        super::session_display_name(&display_dir(home.path(), "-a")),
        Some(String::new())
    );
}

#[test]
fn the_latest_session_named_wins() {
    let home = fakes::TempDir::new("log-name-latest");
    plant(
        home.path(),
        "-a",
        SENDER,
        &[named(json!("a")), other(), named(json!("b"))],
    );
    assert_eq!(session_name(home.path(), &id(SENDER)), Some("b".to_owned()));
}

#[test]
fn a_cleared_name_goes_by_the_id_alone() {
    let home = fakes::TempDir::new("log-name-cleared");
    plant(
        home.path(),
        "-a",
        SENDER,
        &[named(json!("a")), named(serde_json::Value::Null)],
    );
    assert_eq!(session_name(home.path(), &id(SENDER)), None);
}

#[test]
fn a_session_never_named_goes_by_its_id_alone() {
    let home = fakes::TempDir::new("log-name-never");
    plant(home.path(), "-a", SENDER, &[other()]);
    assert_eq!(session_name(home.path(), &id(SENDER)), None);
}

#[test]
fn a_line_without_a_kind_does_not_supply_a_name() {
    let home = fakes::TempDir::new("log-name-no-kind");
    plant(
        home.path(),
        "-a",
        SENDER,
        &[
            event("session_started", 0, json!({"workspace": "/w"})),
            event("turn_started", 1, prompt("first prompt")),
            json!({"payload": {"name": "not a session name"}}).to_string(),
        ],
    );
    assert_eq!(session_name(home.path(), &id(SENDER)), None);
    assert_eq!(
        super::session_display_name(&display_dir(home.path(), "-a")),
        Some("first prompt".to_owned())
    );
}

#[test]
fn a_torn_trailing_name_is_skipped() {
    let home = fakes::TempDir::new("log-name-torn");
    let dir = home
        .path()
        .join("projects/-a/sessions")
        .join(id(SENDER).as_str());
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("events.jsonl"),
        format!("{}\n{}", named(json!("a")), named(json!("b"))),
    )
    .unwrap();
    assert_eq!(session_name(home.path(), &id(SENDER)), Some("a".to_owned()));
}

#[test]
fn a_malformed_line_is_skipped_going_back() {
    let home = fakes::TempDir::new("log-name-bad");
    plant(
        home.path(),
        "-a",
        SENDER,
        &[named(json!("a")), "not json".to_owned()],
    );
    assert_eq!(session_name(home.path(), &id(SENDER)), Some("a".to_owned()));
}

#[test]
fn a_name_before_more_than_one_step_of_other_lines_is_found() {
    let home = fakes::TempDir::new("log-name-far");
    let mut lines = vec![named(json!("a"))];
    lines.extend(vec![other(); 6000]);
    plant(home.path(), "-a", SENDER, &lines);
    assert_eq!(session_name(home.path(), &id(SENDER)), Some("a".to_owned()));
}

#[test]
fn the_sender_is_found_in_the_second_of_two_projects() {
    let home = fakes::TempDir::new("log-name-second");
    plant(home.path(), "-a", "s_other00000002", &[named(json!("x"))]);
    plant(home.path(), "-b", SENDER, &[named(json!("b"))]);
    assert_eq!(session_name(home.path(), &id(SENDER)), Some("b".to_owned()));
}

#[test]
fn an_id_that_is_not_one_normal_component_reaches_no_log() {
    let home = fakes::TempDir::new("log-name-traversal");
    // Planted where the joined paths would reach, proving they are never
    // read.
    plant(home.path(), "-a", "a/b", &[named(json!("nested"))]);
    plant(home.path(), "-a", "..", &[named(json!("dotdot"))]);
    for odd in ["..", "a/b", "/abs", ""] {
        assert_eq!(session_name(home.path(), &id(odd)), None, "{odd}");
    }
}

#[test]
fn a_line_of_another_kind_with_a_string_name_is_no_name() {
    let home = fakes::TempDir::new("log-name-other");
    plant(home.path(), "-a", SENDER, &[other(), other()]);
    assert_eq!(session_name(home.path(), &id(SENDER)), None);
}

fn started(parent: Option<serde_json::Value>) -> String {
    let mut payload = json!({"workspace": "/w"});
    if let Some(parent) = parent {
        payload["parent"] = parent;
    }
    json!({"kind": "session_started", "payload": payload}).to_string()
}

fn delegated(parent: &str) -> serde_json::Value {
    let session_id = if parent.starts_with("s_") {
        id(parent).as_str().to_owned()
    } else {
        parent.to_owned()
    };
    json!({"session_id": session_id, "delegate_id": "j_1"})
}

#[test]
fn a_delegate_reports_its_parent() {
    let home = fakes::TempDir::new("log-parent-delegate");
    plant(
        home.path(),
        "-a",
        SENDER,
        &[started(Some(delegated("s_parent00000001"))), other()],
    );
    assert_eq!(
        session_parent(home.path(), &id(SENDER)),
        Some(id("s_parent00000001"))
    );
}

#[test]
fn a_top_level_session_has_no_parent() {
    let home = fakes::TempDir::new("log-parent-top");
    plant(home.path(), "-a", SENDER, &[started(None), other()]);
    assert_eq!(session_parent(home.path(), &id(SENDER)), None);
}

#[test]
fn a_first_line_without_a_parent_reads_as_no_parent() {
    let home = fakes::TempDir::new("log-parent-absent");
    plant(home.path(), "-a", SENDER, &[named(json!("a"))]);
    assert_eq!(session_parent(home.path(), &id(SENDER)), None);
}

#[test]
fn a_missing_log_has_no_parent() {
    let home = fakes::TempDir::new("log-parent-missing");
    assert_eq!(session_parent(home.path(), &id(SENDER)), None);
}

#[test]
fn a_torn_first_line_reads_as_no_parent() {
    let home = fakes::TempDir::new("log-parent-torn-first");
    let dir = home
        .path()
        .join("projects/-a/sessions")
        .join(id(SENDER).as_str());
    fs::create_dir_all(&dir).unwrap();
    // No closing newline: a torn write reads as nothing, so the parent
    // it names is not read.
    fs::write(
        dir.join("events.jsonl"),
        started(Some(delegated("s_parent00000001"))),
    )
    .unwrap();
    assert_eq!(session_parent(home.path(), &id(SENDER)), None);
}

#[test]
fn an_unreadable_first_line_has_no_parent() {
    let home = fakes::TempDir::new("log-parent-unreadable");
    plant(home.path(), "-a", SENDER, &["not json".to_owned()]);
    assert_eq!(session_parent(home.path(), &id(SENDER)), None);
}

#[test]
fn a_non_normal_id_reaches_no_parent() {
    let home = fakes::TempDir::new("log-parent-traversal");
    plant(home.path(), "-a", "a/b", &[started(Some(delegated("s_p")))]);
    for odd in ["..", "a/b", "/abs", ""] {
        assert_eq!(session_parent(home.path(), &id(odd)), None, "{odd}");
    }
}

#[test]
fn a_symlinked_session_directory_is_no_session() {
    let home = fakes::TempDir::new("log-name-link");
    let outside = home.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("events.jsonl"),
        format!("{}\n", named(json!("linked"))),
    )
    .unwrap();
    fs::create_dir_all(home.path().join("projects/-a/sessions")).unwrap();
    std::os::unix::fs::symlink(
        &outside,
        home.path()
            .join("projects/-a/sessions")
            .join(id(SENDER).as_str()),
    )
    .unwrap();
    assert_eq!(session_name(home.path(), &id(SENDER)), None);
}

#[test]
fn cleaning_removes_controls_and_formatting_marks_and_keeps_adjacent_text() {
    for (raw, expected) in [
        (" \t\n one\n\ttwo\u{0007}end", "one  twoend"),
        (
            "\u{200a}a\u{200b}b\u{200f}\u{2010}c\u{2029}d\u{202a}e\u{202e}\u{202f}f\u{205f}g\u{2060}h\u{206f}\u{2070}",
            "ab\u{2010}c\u{2029}de\u{202f}f\u{205f}gh\u{2070}",
        ),
    ] {
        assert_eq!(clean_name(raw), expected);
    }
}

#[test]
fn cleaning_removes_whole_csi_sequences_and_nothing_else_after_an_escape() {
    for (raw, expected) in [
        ("before\u{001b}[@after[ci]", "beforeafter[ci]"),
        ("before\u{001b}[~after[ci]", "beforeafter[ci]"),
        ("before\u{001b}[31mafter", "beforeafter"),
        ("before\u{001b}[?mafter[ci]", "beforeafter[ci]"),
        ("before\u{001b}[\u{007f}mafter[ci]", "beforeafter[ci]"),
        ("before\u{001b}Xafter", "beforeXafter"),
        ("fix [ci] flake", "fix [ci] flake"),
    ] {
        assert_eq!(clean_name(raw), expected);
    }
}

#[test]
fn a_name_over_80_scalars_is_cut_at_a_word_boundary_within_the_limit() {
    let first_word = "é".repeat(74);
    let name_79 = format!("{first_word} aaaa");
    let name_80 = format!("{first_word} aaaaa");
    assert_eq!(clean_name(&name_79), name_79);
    assert_eq!(clean_name(&name_80), name_80);
    // The last word does not fit whole, so it is dropped.
    assert_eq!(
        clean_name(&format!("{first_word} aaaaaa")),
        format!("{first_word}…")
    );
    // The last word ends exactly at 79, so it stays.
    assert_eq!(
        clean_name(&format!("{first_word} aaaa tail")),
        format!("{first_word} aaaa…")
    );
    // One long word is cut to fit.
    assert_eq!(clean_name(&"x".repeat(81)), format!("{}…", "x".repeat(79)));
}
