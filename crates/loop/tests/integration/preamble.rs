//! The first-turn preamble build (`docs/prompt-cache.md`, "The preamble"
//! and `docs/events.md`, "`preamble_built`"): written once per loop before
//! `turn_started`, with the request's bytes.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::sync::{Arc, mpsc};
use std::thread;

use contract::events::{CacheLifetime, EventKind, TurnOutcome};
use contract::provider::Input;
use contract::shapes::Point;
use fakes::{Deadline, Scripted, ScriptedProvider};
use log::Log;
use r#loop::{Continuation, Loop, Model, Permissions, PromptInputs, Rewound};
use serde_json::Value;

use support::{MODEL, Session, delivery, kinds};

#[test]
fn a_new_session_builds_the_preamble_before_its_first_turn() {
    let mut session = Session::new(vec![Scripted::text("Done.")], None);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds(&lines),
        ("preamble_built", "turn_started"),
        fakes::event_kinds::Relation::After,
        "Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens. (`docs/events.md`, \"Preamble\")",
    );
    let built = lines
        .iter()
        .find(|l| l.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(built.payload["reason"], "start");
    assert_eq!(built.payload["model"], MODEL);
    assert_eq!(built.payload["context_window"], fakes::CONTEXT_WINDOW);
    assert_ne!(built.payload["context_window"], 0);
    assert_eq!(built.payload["tool_choice"], "auto");
    assert_eq!(built.payload["cache_lifetime"], "1h");
    assert!(built.payload.get("effort").is_none());
    assert!(built.payload.get("thinking").is_none());
    assert_eq!(built.payload["credential"], "work");
    assert_eq!(built.payload["trigger_at"], 400_000);
    // The event's system prompt is the first request's, and its tool
    // choice and cache lifetime are what the request sends.
    let requests = session.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(built.payload["system_prompt"], requests[0].system_prompt);
    assert_eq!(
        built.payload["tool_choice"],
        serde_json::json!(requests[0].tool_choice)
    );
    assert_eq!(
        built.payload["cache_lifetime"],
        serde_json::to_value(requests[0].cache_lifetime).unwrap()
    );
    assert_eq!(built.payload["tools"], Value::Array(vec![]));
    assert!(built.payload.get("replaced").is_none());
    // The opening message follows the preamble build, and renders as the
    // conversation's first message.
    let opening = lines
        .iter()
        .find(|l| l.kind() == EventKind::OpeningMessage)
        .unwrap();
    assert_eq!(opening.payload["environment"]["date"], "2023-11-14");
    assert_eq!(opening.payload["environment"]["shell"], "/bin/sh");
    assert_eq!(opening.payload["instruction_files"], Value::Array(vec![]));
    assert_eq!(opening.payload["skills"], Value::Array(vec![]));
    let first = &requests[0].conversation[0];
    assert!(
        matches!(first, contract::provider::Input::User { text , ..} if text.starts_with("This message is from Fiber")),
        "{first:?}"
    );
}

#[test]
fn a_workspace_skill_is_logged_in_the_opening_message_listing() {
    let mut session = Session::new(vec![Scripted::text("Done.")], None);
    let skill = session.workspace.join(".agents/skills/review/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: review\ndescription: Reviews a diff.\n---\nBody\n",
    )
    .unwrap();
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    let opening = lines
        .iter()
        .find(|l| l.kind() == EventKind::OpeningMessage)
        .unwrap();
    let path = skill.canonicalize().unwrap().display().to_string();
    assert_eq!(
        opening.payload["skills"],
        serde_json::json!([{
            "name": "review",
            "description": "Reviews a diff.",
            "path": path,
            "source": "repository",
        }])
    );
    let requests = session.requests();
    let contract::provider::Input::User { text, .. } = &requests[0].conversation[0] else {
        panic!("{:?}", requests[0].conversation[0]);
    };
    assert!(
        text.ends_with(&format!("- review: Reviews a diff. ({path})\n")),
        "{text}"
    );
    // No notice: the skill is well formed.
    assert!(lines.iter().all(|l| l.kind() != EventKind::Notice));
}

#[test]
fn an_unreadable_instruction_file_is_a_notice_before_the_first_turn() {
    let mut session = Session::new(vec![Scripted::text("Done.")], None);
    // A directory where the workspace file should be cannot be read as
    // one: the file is left out and a notice names it.
    std::fs::create_dir_all(session.workspace.join("AGENTS.md")).unwrap();
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            support::OPENING,
            &["notice"],
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds(&lines),
        ("notice", "turn_started"),
        fakes::event_kinds::Relation::After,
        "Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens. (`docs/events.md`, \"Preamble\")",
    );
    let notice = lines
        .iter()
        .find(|l| l.kind() == EventKind::Notice)
        .unwrap();
    assert_eq!(notice.payload["code"], "io_failed");
    assert!(
        notice.payload["message"]
            .as_str()
            .unwrap()
            .contains(&session.workspace.join("AGENTS.md").display().to_string()),
        "{}",
        notice.payload["message"]
    );
    let opening = lines
        .iter()
        .find(|l| l.kind() == EventKind::OpeningMessage)
        .unwrap();
    assert_eq!(opening.payload["instruction_files"], Value::Array(vec![]));
}

#[test]
fn a_tool_registered_twice_records_what_it_replaced() {
    let first: std::sync::Arc<dyn contract::tool::Tool> =
        std::sync::Arc::new(support::TestTool::reads("get_weather", "Sunny."));
    let second: std::sync::Arc<dyn contract::tool::Tool> =
        std::sync::Arc::new(support::TestTool::reads("get_weather", "Rain."));
    // Both register as `builtin`; a later tool of a taken name replaces
    // the earlier one.
    let mut session = Session::open(
        vec![Scripted::text("Done.")],
        Vec::new(),
        vec![first, second],
        r#loop::Model {
            reference: MODEL.into(),
            cost: None,
            subscription: false,
        },
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let built = session
        .lines()
        .into_iter()
        .find(|line| line.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(
        built.payload["replaced"],
        serde_json::json!([{"name": "get_weather", "from": "builtin", "to": "builtin"}])
    );
    let tools = built.payload["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "get_weather");
    assert_eq!(tools[0]["registered_by"], "builtin");
    assert_eq!(tools[0]["deferred"], false);
    assert!(tools[0].get("definition").is_some());
}

#[test]
fn a_loop_that_takes_no_turn_writes_no_preamble() {
    let session = Session::new(vec![Scripted::text("Done.")], None);
    let lines: Vec<contract::Envelope> = log::read(&session.dir).unwrap();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(["session_started"].map(EventKind::from_name)),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn an_unattended_loop_carries_the_unattended_line() {
    let mut session = Session::new(vec![Scripted::text("Done.")], None).answerable(false);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    assert!(
        session.requests()[0]
            .system_prompt
            .contains("Nobody is present"),
        "{}",
        session.requests()[0].system_prompt
    );
}

#[test]
fn the_preamble_is_built_once_per_loop_not_per_turn() {
    let mut session = Session::new(
        vec![Scripted::text("First."), Scripted::text("Second.")],
        None,
    );
    session.inbox.send(delivery("one")).unwrap();
    session.turn();
    session.inbox.send(delivery("two")).unwrap();
    session.turn();
    let lines = log::read(&session.dir).unwrap();
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.kind() == EventKind::PreambleBuilt)
            .count(),
        1
    );
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].system_prompt, requests[1].system_prompt);
    for request in &requests {
        assert_eq!(request.tool_choice, "auto");
        assert_eq!(request.cache_lifetime, CacheLifetime::OneHour);
    }
}

#[test]
fn trigger_at_is_absent_when_automatic_compaction_is_off() {
    let mut session =
        Session::new(vec![Scripted::text("Done.")], None).compaction(r#loop::CompactionSettings {
            enabled: false,
            ..r#loop::CompactionSettings::default()
        });
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let built = lines
        .iter()
        .find(|l| l.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert!(built.payload.get("trigger_at").is_none());
}

#[test]
fn trigger_at_follows_the_configured_tokens() {
    let mut session =
        Session::new(vec![Scripted::text("Done.")], None).compaction(r#loop::CompactionSettings {
            tokens: 1_234,
            ..r#loop::CompactionSettings::default()
        });
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let built = lines
        .iter()
        .find(|l| l.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(built.payload["trigger_at"], 1_234);
}

fn opening_text(session: &Session) -> String {
    let requests = session.requests();
    let [request] = requests.as_slice() else {
        panic!("one request, got {}", requests.len());
    };
    let [contract::provider::Input::User { text, .. }, ..] = &request.conversation[..] else {
        panic!("{:?}", request.conversation);
    };
    text.clone()
}

#[test]
fn an_extension_section_is_logged_and_sent_after_the_instruction_files() {
    let held = fakes::TempDir::new("fiber-preamble-sections");
    let a = held.path().join("a.md");
    let b = held.path().join("b.md");
    std::fs::write(&a, "First.\n").unwrap();
    std::fs::write(&b, "Second.\n").unwrap();
    let mut session = Session::sectioned(
        vec![Scripted::text("Done.")],
        vec![("fiber.test/notes".into(), vec![a.clone(), b.clone()], None)],
    );
    std::fs::write(session.workspace.join("AGENTS.md"), "Leaf rules.\n").unwrap();
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let opening = lines
        .iter()
        .find(|l| l.kind() == EventKind::OpeningMessage)
        .unwrap();
    assert_eq!(
        opening.payload["extension_sections"],
        serde_json::json!([{
            "extension": "fiber.test/notes",
            "files": [
                {"path": a.display().to_string(), "content": "First.\n"},
                {"path": b.display().to_string(), "content": "Second.\n"},
            ],
        }])
    );
    // No budget: the key is absent, not null.
    assert!(
        opening.payload["extension_sections"][0]
            .get("budget_bytes")
            .is_none()
    );
    let text = opening_text(&session);
    let leaf_at = text.find("Leaf rules.").unwrap();
    let heading = text.find("# From the fiber.test/notes extension").unwrap();
    assert!(leaf_at < heading, "{text}");
    assert!(
        text.contains(&format!("### {}\n\nFirst.\n", a.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("### {}\n\nSecond.\n", b.display())),
        "{text}"
    );
}

#[test]
fn a_section_whose_files_are_all_missing_has_no_entry() {
    let held = fakes::TempDir::new("fiber-preamble-sections");
    let present = held.path().join("present.md");
    std::fs::write(&present, "Here.\n").unwrap();
    let mut session = Session::sectioned(
        vec![Scripted::text("Done.")],
        vec![
            (
                "fiber.test/gone".into(),
                vec![held.path().join("absent.md")],
                None,
            ),
            (
                "fiber.test/notes".into(),
                vec![held.path().join("absent.md"), present.clone()],
                None,
            ),
        ],
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let opening = lines
        .iter()
        .find(|l| l.kind() == EventKind::OpeningMessage)
        .unwrap();
    // The missing file sends nothing, and the all-missing extension has
    // no section: only the present file is recorded.
    assert_eq!(
        opening.payload["extension_sections"],
        serde_json::json!([{
            "extension": "fiber.test/notes",
            "files": [{"path": present.display().to_string(), "content": "Here.\n"}],
        }])
    );
    assert!(lines.iter().all(|l| l.kind() != EventKind::Notice));
}

#[test]
fn over_budget_ends_the_section_with_the_prune_line_and_under_does_not() {
    let held = fakes::TempDir::new("fiber-preamble-sections");
    let file = held.path().join("index.md");
    std::fs::write(&file, "123456").unwrap();
    for (budget, over) in [(Some(5), true), (Some(6), false)] {
        let mut session = Session::sectioned(
            vec![Scripted::text("Done.")],
            vec![("fiber.test/notes".into(), vec![file.clone()], budget)],
        );
        session.inbox.send(delivery("hi")).unwrap();
        session.turn();
        let lines = session.lines();
        fakes::event_kinds::assert_kinds_multiset(
            &support::kinds(&lines),
            &[
                support::OPENING,
                support::STEP,
                support::REPLY,
                support::ENDED,
            ]
            .concat(),
            &[],
            None,
            fakes::event_kinds::COUNT_DOC,
        );
        fakes::event_kinds::assert_order(
            &support::kinds(&lines),
            ("session_started", "preamble_built"),
            fakes::event_kinds::Relation::After,
            "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
        );
        let text = opening_text(&session);
        if over {
            assert!(
                text.contains(
                    "Fiber: these files are 6 bytes, over their budget of 5 bytes. Prune them."
                ),
                "{text}"
            );
        } else {
            assert!(!text.contains("Prune"), "{text}");
        }
    }
}

#[test]
fn a_five_minute_input_reaches_the_preamble_and_the_requests() {
    let mut session =
        Session::with_cache_lifetime(vec![Scripted::text("Done.")], CacheLifetime::FiveMinutes);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let built = lines
        .iter()
        .find(|l| l.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(built.payload["cache_lifetime"], "5m");
    // Every request sends the input's lifetime, and `preamble_built`
    // records it.
    let requests = session.requests();
    assert!(!requests.is_empty());
    for request in &requests {
        assert_eq!(request.cache_lifetime, CacheLifetime::FiveMinutes);
    }
}

#[test]
fn a_thinking_level_is_recorded_and_sent_on_every_request() {
    let mut session = Session::with_thinking(
        vec![Scripted::text("Done.")],
        Some(contract::ThinkingLevel::High),
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let built = lines
        .iter()
        .find(|l| l.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(built.payload["thinking"], "high");
    let requests = session.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].thinking, Some(contract::ThinkingLevel::High));
}

/// Bytes of the definitions a probe session sent in full.
fn definition_bytes(tools: Vec<std::sync::Arc<dyn contract::tool::Tool>>) -> u64 {
    let mut session = Session::windowed(vec![Scripted::text("Done.")], tools, 1_000_000);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let built = session
        .lines()
        .into_iter()
        .find(|line| line.kind() == EventKind::PreambleBuilt)
        .unwrap();
    built
        .payload
        .get("tools")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| serde_json::to_string(&tool["definition"]).unwrap().len() as u64)
        .sum()
}

fn two_tools() -> Vec<std::sync::Arc<dyn contract::tool::Tool>> {
    vec![
        std::sync::Arc::new(support::TestTool::reads("get_weather", "Sunny.")),
        std::sync::Arc::new(support::TestTool::reads("get_news", "Quiet.")),
    ]
}

const TURN_KINDS: &[&[&str]] = &[
    support::OPENING,
    support::STEP,
    support::REPLY,
    support::ENDED,
];

/// The turn's event kinds and its notices' payloads, for a window of
/// `window` tokens.
fn tool_turn(window: u64) -> (Vec<String>, Vec<Value>) {
    let mut session = Session::windowed(vec![Scripted::text("Done.")], two_tools(), window);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    let kinds: Vec<String> = kinds(&lines)
        .into_iter()
        .map(|kind| kind.name().to_owned())
        .collect();
    let notices = lines
        .into_iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .map(|line| Value::Object(line.payload))
        .collect();
    (kinds, notices)
}

#[test]
fn definitions_over_ten_percent_of_the_window_write_tool_definitions_large() {
    let bytes = definition_bytes(two_tools());
    // Four bytes a token: a window one token under 2.5 x bytes puts the
    // definitions just over 10%.
    let (kinds, notices) = tool_turn((bytes * 10).div_ceil(4) - 1);
    let mut expected: Vec<String> = TURN_KINDS
        .iter()
        .flat_map(|segment| segment.iter())
        .copied()
        .map(str::to_owned)
        .collect();
    expected.insert(3, "notice".to_owned());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds),
        &(expected),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(notices.len(), 1);
    let notice = notices.first().unwrap();
    assert_eq!(notice["code"], "tool_definitions_large");
    let text = notice["message"].as_str().unwrap();
    assert!(text.contains("builtin"), "{text}");
    assert!(text.contains("tools.disabled"), "{text}");
    assert!(
        text.contains("Deferral is off for this model, so every tool is declared in full."),
        "{text}"
    );
}

#[test]
fn an_oversize_notice_on_a_deferring_model_without_a_search_factory_says_deferral_is_off() {
    // The provider defers but the loop holds no search factory, so nothing
    // is deferred and the notice says deferral is off (`docs/tools.md`,
    // "Size warning"). The window is one token under 2.5 x the definitions'
    // bytes, as above, so the notice fires.
    let bytes = definition_bytes(two_tools());
    let mut session = Session::deferring_windowed_without_search(
        vec![Scripted::text("Done.")],
        two_tools(),
        (bytes * 10).div_ceil(4) - 1,
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The full stream as a multiset, so a missing or duplicated
    // non-notice event fails (`docs/testing.md`, "Event streams").
    let stream: Vec<String> = kinds(&lines)
        .into_iter()
        .map(|kind| kind.name().to_owned())
        .collect();
    let mut expected: Vec<String> = TURN_KINDS
        .iter()
        .flat_map(|segment| segment.iter())
        .copied()
        .map(str::to_owned)
        .collect();
    expected.push("notice".to_owned());
    fakes::event_kinds::assert_kinds_multiset(
        &(stream),
        &(expected),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let notices: Vec<Value> = lines
        .into_iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .map(|line| Value::Object(line.payload))
        .collect();
    assert_eq!(notices.len(), 1);
    let notice = notices.first().unwrap();
    assert_eq!(notice["code"], "tool_definitions_large");
    let text = notice["message"].as_str().unwrap();
    assert!(
        text.ends_with("Deferral is off for this model, so every tool is declared in full."),
        "{text}"
    );
}

#[test]
fn definitions_at_exactly_ten_percent_of_the_window_write_no_notice() {
    let bytes = definition_bytes(two_tools());
    let (kinds, notices) = tool_turn((bytes * 10).div_ceil(4));
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds),
        &(TURN_KINDS
            .iter()
            .flat_map(|segment| segment.iter())
            .copied()
            .map(str::to_owned)
            .collect::<Vec<_>>()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &(kinds),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    assert!(notices.is_empty());
}

#[test]
fn a_budget_reaches_preamble_built() {
    let mut session = Session::new(vec![Scripted::text("Done.")], None).budget(Some(2.5));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &(TURN_KINDS).concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let built = lines
        .into_iter()
        .find(|line| line.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(built.payload["budget"], 2.5);
}

#[test]
fn budget_is_absent_when_none_is_set() {
    let mut session = Session::new(vec![Scripted::text("Done.")], None);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &(TURN_KINDS).concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &support::kinds(&lines),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let built = lines
        .into_iter()
        .find(|line| line.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert!(built.payload.get("budget").is_none());
}

fn assert_resume_drops_reasoning_and_keeps_words(
    request: &contract::provider::ModelRequest,
    expected_words: &str,
) {
    assert!(
        request
            .conversation
            .iter()
            .all(|input| !matches!(input, Input::Reasoning { .. })),
        "resumed request included reasoning: {:?}",
        request.conversation
    );
    assert!(
        request
            .conversation
            .iter()
            .any(|input| matches!(input, Input::Assistant { text, .. } if text == expected_words)),
        "resumed request lost assistant words: {:?}",
        request.conversation
    );
}

#[test]
fn resume_from_tui_to_unattended_drops_reasoning_when_the_preamble_changes() {
    const THOUGHT: &str = "TUI-side thought";
    const WORDS: &str = "The assistant's words survive.";
    let mut session = Session::new(
        vec![
            support::reasoning_reply(THOUGHT, WORDS),
            Scripted::text("Done."),
        ],
        None,
    )
    .answerable(true);
    session.inbox.send(delivery("first turn")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));

    session.resume(Vec::new());
    session.looped = session.looped.take().map(|looped| looped.answerable(false));
    session.inbox.send(delivery("after resume")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));

    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].system_prompt, requests[1].system_prompt);
    assert_resume_drops_reasoning_and_keeps_words(&requests[1], WORDS);
}

#[test]
fn resume_from_unattended_to_tui_drops_reasoning_when_the_preamble_changes() {
    const THOUGHT: &str = "Unattended-side thought";
    const WORDS: &str = "The assistant's words survive.";
    let mut session = Session::new(
        vec![
            support::reasoning_reply(THOUGHT, WORDS),
            Scripted::text("Done."),
        ],
        None,
    )
    .answerable(false);
    session.inbox.send(delivery("first turn")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));

    session.resume(Vec::new());
    session.inbox.send(delivery("after resume")).unwrap();
    assert_eq!(session.turn(), Some(TurnOutcome::Completed));

    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].system_prompt, requests[1].system_prompt);
    assert_resume_drops_reasoning_and_keeps_words(&requests[1], WORDS);
}

#[test]
fn a_forked_child_keeps_reasoning_with_its_inherited_preamble() {
    const THOUGHT: &str = "Parent-side thought";
    const WORDS: &str = "The assistant's words survive.";
    let mut parent = Session::new(vec![support::reasoning_reply(THOUGHT, WORDS)], None);
    parent.inbox.send(delivery("parent turn")).unwrap();
    assert_eq!(parent.turn(), Some(TurnOutcome::Completed));
    let parent_request = parent.requests().pop().unwrap();
    let parent_lines = log::read(&parent.dir).unwrap();
    let at = parent_lines.last().unwrap().seq.unwrap();
    let parent_id = parent_lines.last().unwrap().session_id.clone();

    let home = parent.dir.parent().unwrap().to_path_buf();
    let child_log = Arc::new(
        Log::create(
            &home,
            support::fixture_id("preamble-fork-child"),
            parent.clock.clone(),
        )
        .unwrap(),
    );
    let child_dir = child_log.dir().to_path_buf();
    let child_provider = Arc::new(ScriptedProvider::new(vec![Scripted::text("Child done.")]));
    let (inbox, rx) = mpsc::channel();
    let mut prompt = PromptInputs::new(
        home,
        "/bin/sh".into(),
        child_dir.join("events.jsonl").display().to_string(),
        parent.clock.clone(),
        fakes::CONTEXT_WINDOW,
    );
    prompt.credential = Some("work".into());
    let child = Loop::rewound(
        r#loop::Session {
            log: child_log,
            provider: child_provider.clone(),
            model: Model {
                reference: MODEL.into(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: rx,
            tools: Vec::new(),
            permissions: Permissions {
                workspace: parent.workspace.display().to_string(),
                credentials: parent.credentials.clone(),
                credential_files: Vec::new(),
                rules: parent.rules.clone(),
            },
        },
        Rewound {
            overrides: Vec::new(),
            from: Point {
                session_id: parent_id,
                seq: at,
                project: None,
            },
            worktree: None,
            how: Continuation::Fork {
                parent: None,
                name: None,
            },
            factory: None,
        },
    )
    .unwrap();
    inbox.send(delivery("child turn")).unwrap();
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let mut child = child;
        let outcome = child.turn().unwrap();
        done.send((child, outcome)).unwrap();
    });
    let (_child, outcome) = Deadline::after(support::DEADLINE)
        .recv(&finished)
        .expect("the forked child's turn completed before its deadline");
    assert_eq!(outcome, Some(TurnOutcome::Completed));

    let child_requests = child_provider.requests();
    assert_eq!(child_requests.len(), 1);
    let child_request = &child_requests[0];
    assert_eq!(child_request.system_prompt, parent_request.system_prompt);
    assert!(
        child_request.conversation.iter().any(|input| matches!(
            input,
            Input::Reasoning {
                text,
                provider_item: Some(_),
                ..
            } if text == THOUGHT
        )),
        "forked request lost reasoning: {:?}",
        child_request.conversation
    );
    assert!(
        child_request
            .conversation
            .iter()
            .any(|input| matches!(input, Input::Assistant { text, .. } if text == WORDS))
    );
}
