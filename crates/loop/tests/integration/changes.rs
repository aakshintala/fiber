//! Instruction files changing mid-session (`docs/system-prompt.md`, "When
//! something changes", and "The date"): the turn-start check, the own-edit
//! tracking, the subdirectory files, the date line, and the resume fold,
//! through whole turns.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use contract::emit::Emit;
use contract::events::{EventKind, TurnOutcome};
use contract::inbox::Delivery;
use contract::provider::{Input, Provider};
use contract::rules::{Rule, RuleDecision, StandingRules};
use contract::shapes::{ContentPart, DeclaredEffects, Effect};
use contract::tool::{Cancel, Effects, EffectsError, Output, Tool};
use contract::{Envelope, SessionId};
use fakes::Deadline;
use fakes::{Scripted, ScriptedProvider};
use log::Log;
use r#loop::{Loop, Model};
use serde_json::{Map, Value, json};

use support::{Session, calls_reply, delivery, kinds};

/// A tool whose calls rewrite the workspace's `AGENTS.md`. The workspace
/// only exists once the session does, so it is set after `with_tools`.
struct WriteAgents {
    workspace: Mutex<PathBuf>,
}

impl Tool for WriteAgents {
    fn definition(&self) -> contract::provider::ToolDefinition {
        contract::provider::ToolDefinition {
            name: "write_agents".into(),
            description: "The test write tool.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"],
                "additionalProperties": false
            }),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            deny_paths: Vec::new(),
            declared: DeclaredEffects {
                effects: vec![Effect::Writes],
                reversible: true,
                paths: Some(vec!["AGENTS.md".into()]),
                confined: false,
            },
            subject: Some(String::new()),
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
        })
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        std::fs::write(
            self.workspace.lock().unwrap().join("AGENTS.md"),
            "Revised by the call.\n",
        )
        .unwrap();
        Output {
            content: vec![ContentPart::Text {
                text: "Wrote it.".into(),
            }],
            ..Output::default()
        }
    }
}

fn city() -> Value {
    json!({"city": "Paris"})
}

/// A tool whose calls rewrite `<home>/AGENTS.md`, outside the workspace.
/// The declared path is the absolute path the opening message records:
/// the canonical home joined with `AGENTS.md`.
struct WriteHome {
    home: Mutex<PathBuf>,
}

impl WriteHome {
    fn target(&self) -> PathBuf {
        self.home
            .lock()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join("AGENTS.md")
    }
}

impl Tool for WriteHome {
    fn definition(&self) -> contract::provider::ToolDefinition {
        contract::provider::ToolDefinition {
            name: "write_home".into(),
            description: "The test home write tool.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"],
                "additionalProperties": false
            }),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            deny_paths: Vec::new(),
            declared: DeclaredEffects {
                effects: vec![Effect::Writes],
                reversible: true,
                paths: Some(vec![self.target().display().to_string()]),
                confined: false,
            },
            subject: Some(String::new()),
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
        })
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        std::fs::write(self.target(), "Global, revised.\n").unwrap();
        Output {
            content: vec![ContentPart::Text {
                text: "Wrote it.".into(),
            }],
            ..Output::default()
        }
    }
}

fn users(conversation: &[Input]) -> usize {
    conversation
        .iter()
        .filter(|input| matches!(input, Input::User { .. }))
        .count()
}

/// A first turn answering with text: session setup, the opening message,
/// one step with a two-delta reply, and the turn's end.
fn first_text_turn() -> Vec<EventKind> {
    [
        support::OPENING,
        support::STEP,
        support::REPLY,
        support::ENDED,
    ]
    .concat()
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

/// A later turn answering with text and no changes.
fn later_text_turn() -> Vec<EventKind> {
    [
        "turn_started",
        "step_started",
        "assistant_message_started",
        "assistant_message_delta",
        "assistant_message_delta",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
    ]
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

/// A first turn answering with text through the resumed harness, whose
/// lines are read from the log file: the ephemeral deltas never reach
/// it.
fn resumed_first_text_turn() -> Vec<EventKind> {
    [
        "session_started",
        "preamble_built",
        "opening_message",
        "turn_started",
        "step_started",
        "assistant_message_started",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
    ]
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

/// A later turn answering with text through the resumed harness: as
/// [`later_text_turn`], without the ephemeral deltas.
fn resumed_later_text_turn() -> Vec<EventKind> {
    [
        "turn_started",
        "step_started",
        "assistant_message_started",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
    ]
    .into_iter()
    .map(EventKind::from_name)
    .collect()
}

#[test]
fn a_first_turn_has_no_change() {
    let mut session = Session::new(vec![Scripted::text("Done.")], None);
    // In the opening message: sent, not a change.
    std::fs::write(session.workspace.join("AGENTS.md"), "Leaf.\n").unwrap();
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let event_lines = session.lines();
    let event_kinds = kinds(&event_lines);
    // The turn records no instruction-file change or date change.
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
}

#[test]
fn a_new_instruction_file_is_created_at_the_next_turn_start() {
    let mut session = Session::new(vec![Scripted::text("One."), Scripted::text("Two.")], None);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let opening_lines = session.lines();
    let opening_kinds = kinds(&opening_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &opening_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    std::fs::write(session.workspace.join("AGENTS.md"), "Leaf.\n").unwrap();
    session.inbox.send(delivery("again")).unwrap();
    session.turn();
    let lines = session.lines();
    // The complete turn-start set includes the new instruction file.
    let mut created: Vec<EventKind> = ["instruction_file"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    created.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &created,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds(&lines),
        ("instruction_file", "turn_started"),
        fakes::event_kinds::Relation::After,
        "Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens. (`docs/events.md`, \"Preamble\")",
    );
    let created = lines
        .iter()
        .find(|line| line.kind() == EventKind::InstructionFile)
        .unwrap();
    assert_eq!(created.payload["reason"], "created");
    assert_eq!(created.payload["sent"], "full");
    assert_eq!(created.payload["content"], "Leaf.\n");
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].conversation.iter().any(
            |input| matches!(input, Input::User { text , ..} if text.contains("a new instruction file appeared"))
        ),
        "{:?}",
        requests[1].conversation
    );
}

#[test]
fn two_new_shadowed_skills_group_at_the_next_turn_start() {
    // Two repository skills are shadowed by same-name Personal skills:
    // the next turn-start check raises one grouped `skill_shadowed`
    // notice naming both, before `skills_changed` (`docs/errors.md`,
    // "Registry": one per code; `docs/system-prompt.md`, "Added and
    // removed skills": the turn-start check raises `skill_shadowed`
    // naming both paths: `docs/system-prompt.md`, "Skills". The workspace
    // differs from both homes.
    let mut session = Resumed::new(vec![Scripted::text("One."), Scripted::text("Two.")]);
    let agents_home = session.root.path().join("person");
    std::fs::create_dir_all(&agents_home).unwrap();
    session.agents_home = Some(agents_home.clone());
    let (tx, rx) = mpsc::channel();
    let looped = session.start(rx);
    let (looped, outcome) = session.drive_loop(looped, &tx, "hi");
    assert!(matches!(outcome, TurnOutcome::Completed));
    let event_lines = session.lines();
    let event_kinds = kinds(&event_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &(resumed_first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    for name in ["alpha", "beta"] {
        let body = format!("---\nname: {name}\ndescription: {name} skill.\n---\n{name} body.\n");
        let winner = session.workspace.join(".agents/skills").join(name);
        std::fs::create_dir_all(&winner).unwrap();
        std::fs::write(winner.join("SKILL.md"), &body).unwrap();
        let loser = agents_home.join(".agents/skills").join(name);
        std::fs::create_dir_all(&loser).unwrap();
        std::fs::write(loser.join("SKILL.md"), &body).unwrap();
    }
    assert_eq!(
        session.prompt().agents_home.as_deref(),
        Some(agents_home.as_path())
    );
    let rows = r#loop::skills(&session.prompt(), &session.workspace);
    assert_eq!(
        rows.iter()
            .filter(|skill| skill.shadowed_by.is_some())
            .count(),
        2,
        "{rows:?}"
    );
    let watcher = session.log.watch();
    let (_, outcome) = session.drive_loop(looped, &tx, "again");
    assert!(matches!(outcome, TurnOutcome::Completed));
    let (_, lines) = support::read_until(watcher, "the second turn completed", |line| {
        line.kind() == EventKind::TurnCompleted
    });
    let mut expected: Vec<EventKind> = ["notice", "skills_changed"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    expected.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(expected),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let notices: Vec<_> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].payload["code"], "skill_shadowed");
    let message = notices[0].payload["message"].as_str().unwrap();
    assert!(message.starts_with("2 skills are shadowed: "), "{message}");
    assert!(message.contains("- Skill alpha at "), "{message}");
    assert!(message.contains("- Skill beta at "), "{message}");
}

#[test]
fn a_changed_file_sends_a_diff_then_a_deletion() {
    let old = (0..100).map(|n| format!("line {n}\n")).collect::<String>();
    let mut session = Session::new(
        vec![
            Scripted::text("One."),
            Scripted::text("Two."),
            Scripted::text("Three."),
        ],
        None,
    );
    std::fs::write(session.workspace.join("AGENTS.md"), &old).unwrap();
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let event_lines = session.lines();
    let event_kinds = kinds(&event_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let new = old.replace("line 50\n", "line fifty\n");
    std::fs::write(session.workspace.join("AGENTS.md"), &new).unwrap();
    session.inbox.send(delivery("again")).unwrap();
    session.turn();
    let lines = session.lines();
    let mut changed: Vec<EventKind> = ["instruction_file"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    changed.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(changed),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[0].payload["reason"], "changed");
    assert_eq!(lines[0].payload["sent"], "diff");
    assert_eq!(lines[0].payload["content"], new);
    let requests = session.requests();
    assert!(
        requests[1].conversation.iter().any(
            |input| matches!(input, Input::User { text , ..} if text.contains("Apply this diff"))
        ),
        "{:?}",
        requests[1].conversation
    );
    std::fs::remove_file(session.workspace.join("AGENTS.md")).unwrap();
    session.inbox.send(delivery("once more")).unwrap();
    session.turn();
    let lines = session.lines();
    let mut deleted: Vec<EventKind> = ["instruction_file"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    deleted.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(deleted),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[0].payload["reason"], "deleted");
    assert_eq!(lines[0].payload["sent"], "deleted");
    assert!(lines[0].payload.get("content").is_none());
}

#[test]
fn an_own_edit_is_recorded_and_sends_nothing() {
    let writer = Arc::new(WriteAgents {
        workspace: Mutex::new(PathBuf::new()),
    });
    let mut session = Session::with_tools(
        vec![
            calls_reply("Working.", &[("write_agents", city())]),
            Scripted::text("Done."),
        ],
        None,
        vec![Arc::clone(&writer) as Arc<dyn Tool>],
    );
    std::fs::write(session.workspace.join("AGENTS.md"), "Leaf.\n").unwrap();
    *writer.workspace.lock().unwrap() = session.workspace.clone();
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The multiset includes the own-edit line; its fields and the request
    // conversation below show that no content was sent.
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_started",
                "tool_call_completed",
                "instruction_file",
            ],
            support::STEP,
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let own = lines
        .iter()
        .find(|line| line.kind() == EventKind::InstructionFile)
        .unwrap();
    assert_eq!(own.payload["reason"], "own_edit");
    assert_eq!(own.payload["sent"], "none");
    assert_eq!(own.payload["content"], "Revised by the call.\n");
    // Nothing was sent: both requests hold the opening and the prompt only.
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(users(&requests[0].conversation), 2);
    assert_eq!(users(&requests[1].conversation), 2);
}

#[test]
fn an_own_edit_outside_the_workspace_is_recorded_and_sends_nothing() {
    let writer = Arc::new(WriteHome {
        home: Mutex::new(PathBuf::new()),
    });
    let mut session = Session::with_tools(
        vec![
            calls_reply("Working.", &[("write_home", city())]),
            Scripted::text("Done."),
        ],
        None,
        vec![Arc::clone(&writer) as Arc<dyn Tool>],
    );
    let home = session.dir.parent().unwrap().to_path_buf();
    std::fs::write(home.join("AGENTS.md"), "Global.\n").unwrap();
    *writer.home.lock().unwrap() = home;
    // Outside the workspace the call takes no fast path: a standing
    // allow lets it run without asking a person.
    session.rules.set(allow("write_home"));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The turn records the own edit without sending its content to the model.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            &["instruction_file"],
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
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let own = lines
        .iter()
        .find(|line| line.kind() == EventKind::InstructionFile)
        .unwrap();
    assert_eq!(own.payload["reason"], "own_edit");
    assert_eq!(own.payload["sent"], "none");
    assert_eq!(own.payload["content"], "Global, revised.\n");
    // Nothing was sent: both requests hold the opening and the prompt only.
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(users(&requests[0].conversation), 2);
    assert_eq!(users(&requests[1].conversation), 2);
}

/// A standing allow for `tool`, so its calls run without asking a person.
fn allow(tool: &str) -> StandingRules {
    StandingRules {
        global: vec![Rule {
            decision: RuleDecision::Allow,
            tool: tool.into(),
            prefix: String::new(),
            added: None,
            session_id: None,
        }],
        project: Vec::new(),
    }
}

/// The prompt's extension sections: each extension's name, its files'
/// paths, and its budget.
type Sections = Vec<(String, Vec<PathBuf>, Option<u64>)>;

/// A section file outside every temporary home, and the manifest entry
/// naming it: the tests own the directory, so its path is known before
/// the session is built.
fn section(content: &str) -> (fakes::TempDir, PathBuf, Sections) {
    let held = fakes::TempDir::new("fiber-section-file");
    let path = held.path().join("a.md");
    std::fs::write(&path, content).unwrap();
    let sections = vec![("fiber.test/notes".to_owned(), vec![path.clone()], None)];
    (held, path, sections)
}

#[test]
fn an_own_write_to_a_section_file_sends_nothing_at_the_next_turn() {
    let (_held, path, sections) = section("Notes.\n");
    let writer = Arc::new(support::WriteFile {
        name: "write",
        target: path,
        content: "Revised by the call.\n".into(),
        effect: Effect::Writes,
    });
    let mut session = Session::with_tools_sectioned(
        vec![
            calls_reply("Working.", &[("write", city())]),
            Scripted::text("Done."),
            Scripted::text("After."),
        ],
        vec![writer as Arc<dyn Tool>],
        sections,
    );
    session.rules.set(allow("write"));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The call's own write is recorded without adding it to the result.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            &["instruction_file"],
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
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let own = lines
        .iter()
        .find(|line| line.kind() == EventKind::InstructionFile)
        .unwrap();
    assert_eq!(own.payload["reason"], "own_edit");
    assert_eq!(own.payload["extension"], "fiber.test/notes");
    assert_eq!(own.payload["sent"], "none");
    assert_eq!(own.payload["content"], "Revised by the call.\n");
    // Nothing was sent: both requests hold the opening and the prompt only.
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(users(&requests[0].conversation), 2);
    assert_eq!(users(&requests[1].conversation), 2);
    // The next turn starts with no change.
    session.inbox.send(delivery("again")).unwrap();
    session.turn();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.lines())),
        &(later_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
}

#[test]
fn an_outside_edit_to_a_section_file_sends_a_diff_at_the_next_turn() {
    let old = (0..100).map(|n| format!("line {n}\n")).collect::<String>();
    let (_held, path, sections) = section(&old);
    let mut session = Session::sectioned(
        vec![Scripted::text("One."), Scripted::text("Two.")],
        sections,
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let event_lines = session.lines();
    let event_kinds = kinds(&event_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let new = old.replace("line 50\n", "line fifty\n");
    std::fs::write(&path, &new).unwrap();
    session.inbox.send(delivery("again")).unwrap();
    session.turn();
    let lines = session.lines();
    let mut changed: Vec<EventKind> = ["instruction_file"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    changed.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(changed),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[0].payload["reason"], "changed");
    assert_eq!(lines[0].payload["extension"], "fiber.test/notes");
    assert_eq!(lines[0].payload["sent"], "diff");
    assert_eq!(lines[0].payload["content"], new);
    let requests = session.requests();
    assert!(
        requests[1].conversation.iter().any(
            |input| matches!(input, Input::User { text , ..} if text.contains("Apply this diff"))
        ),
        "{:?}",
        requests[1].conversation
    );
}

#[test]
fn an_outside_deletion_of_a_section_file_sends_one_line() {
    let (_held, path, sections) = section("Notes.\n");
    let mut session = Session::sectioned(
        vec![Scripted::text("One."), Scripted::text("Two.")],
        sections,
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let event_lines = session.lines();
    let event_kinds = kinds(&event_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    std::fs::remove_file(&path).unwrap();
    session.inbox.send(delivery("again")).unwrap();
    session.turn();
    let lines = session.lines();
    let mut deleted: Vec<EventKind> = ["instruction_file"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    deleted.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(deleted),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[0].payload["reason"], "deleted");
    assert_eq!(lines[0].payload["extension"], "fiber.test/notes");
    assert_eq!(lines[0].payload["sent"], "deleted");
    assert!(lines[0].payload.get("content").is_none());
}

#[test]
fn an_outside_creation_of_a_section_file_sends_its_full_text() {
    let held = fakes::TempDir::new("fiber-section-file");
    let path = held.path().join("a.md");
    // The manifest names a path that does not exist yet.
    let sections = vec![("fiber.test/notes".to_owned(), vec![path.clone()], None)];
    let mut session = Session::sectioned(
        vec![Scripted::text("One."), Scripted::text("Two.")],
        sections,
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let event_lines = session.lines();
    let event_kinds = kinds(&event_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    std::fs::write(&path, "New notes.\n").unwrap();
    session.inbox.send(delivery("again")).unwrap();
    session.turn();
    let lines = session.lines();
    let mut created: Vec<EventKind> = ["instruction_file"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    created.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(created),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[0].payload["reason"], "created");
    assert_eq!(lines[0].payload["extension"], "fiber.test/notes");
    assert_eq!(lines[0].payload["sent"], "full");
    assert_eq!(lines[0].payload["content"], "New notes.\n");
    let requests = session.requests();
    assert!(
        requests[1].conversation.iter().any(
            |input| matches!(input, Input::User { text , ..} if text.contains("a new file appeared in the fiber.test/notes extension's section"))
        ),
        "{:?}",
        requests[1].conversation
    );
    drop(held);
}

/// A section file budgeted at `budget`, holding `content`: the manifest
/// entry naming it.
fn budgeted(path: &std::path::Path, budget: u64, content: &str) -> Sections {
    std::fs::write(path, content).unwrap();
    vec![(
        "fiber.test/notes".to_owned(),
        vec![path.to_path_buf()],
        Some(budget),
    )]
}

/// The text parts of a `tool_call_completed` line's content.
fn texts(line: &Envelope) -> Vec<&str> {
    line.payload["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part.get("text").and_then(|text| text.as_str()))
        .collect()
}

#[test]
fn an_over_budget_write_ends_its_result_with_the_prune_line() {
    let held = fakes::TempDir::new("fiber-section-file");
    let path = held.path().join("a.md");
    let sections = budgeted(&path, 5, "1234");
    let writer = Arc::new(support::WriteFile {
        name: "write",
        target: path,
        content: "123456".into(),
        effect: Effect::Writes,
    });
    let mut session = Session::with_tools_sectioned(
        vec![
            calls_reply("Working.", &[("write", city())]),
            Scripted::text("Done."),
        ],
        vec![writer as Arc<dyn Tool>],
        sections,
    );
    session.rules.set(allow("write"));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The write's result ends with the prune line, and the own edit is recorded.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            &["instruction_file"],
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
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let done = lines
        .iter()
        .find(|line| line.kind() == EventKind::ToolCallCompleted)
        .unwrap();
    assert_eq!(done.payload["status"], "completed");
    let parts = texts(done);
    assert_eq!(
        *parts.last().unwrap(),
        "Fiber: these files are 6 bytes, over their budget of 5 bytes. Prune them."
    );
    // The own edit is recorded too, with nothing sent.
    let own = lines
        .iter()
        .find(|line| line.kind() == EventKind::InstructionFile)
        .unwrap();
    assert_eq!(own.payload["reason"], "own_edit");
    assert_eq!(own.payload["sent"], "none");
    drop(held);
}

#[test]
fn a_tool_declaring_a_write_gets_the_prune_line_whatever_its_name() {
    let held = fakes::TempDir::new("fiber-section-file");
    let path = held.path().join("a.md");
    let sections = budgeted(&path, 5, "1234");
    let writer = Arc::new(support::WriteFile {
        name: "notes_writer",
        target: path,
        content: "123456".into(),
        effect: Effect::Writes,
    });
    let mut session = Session::with_tools_sectioned(
        vec![
            calls_reply("Working.", &[("notes_writer", city())]),
            Scripted::text("Done."),
        ],
        vec![writer as Arc<dyn Tool>],
        sections,
    );
    session.rules.set(allow("notes_writer"));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The write result and own-edit event match the write-declaring case; only the tool name differs.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            &["instruction_file"],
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
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let done = lines
        .iter()
        .find(|line| line.kind() == EventKind::ToolCallCompleted)
        .unwrap();
    let parts = texts(done);
    assert_eq!(
        *parts.last().unwrap(),
        "Fiber: these files are 6 bytes, over their budget of 5 bytes. Prune them."
    );
    drop(held);
}

#[test]
fn a_tool_named_write_declaring_only_a_read_gets_no_prune_line() {
    let held = fakes::TempDir::new("fiber-section-file");
    let path = held.path().join("a.md");
    let sections = budgeted(&path, 5, "1234");
    let writer = Arc::new(support::WriteFile {
        name: "write",
        target: path,
        content: "123456".into(),
        effect: Effect::Reads,
    });
    let mut session = Session::with_tools_sectioned(
        vec![
            calls_reply("Working.", &[("write", city())]),
            Scripted::text("Done."),
        ],
        vec![writer as Arc<dyn Tool>],
        sections,
    );
    session.rules.set(allow("write"));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The read-only declaration takes the permission fast path, yet the changed file still records its own edit.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_started",
                "tool_call_completed",
                "instruction_file",
            ],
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
    let done = lines
        .iter()
        .find(|line| line.kind() == EventKind::ToolCallCompleted)
        .unwrap();
    assert!(
        texts(done)
            .iter()
            .all(|text| !text.starts_with("Fiber: these files are")),
        "{}",
        done.payload["content"]
    );
    drop(held);
}

#[test]
fn an_under_budget_write_has_no_prune_line() {
    let held = fakes::TempDir::new("fiber-section-file");
    let path = held.path().join("a.md");
    let sections = budgeted(&path, 5, "1234");
    let writer = Arc::new(support::WriteFile {
        name: "edit",
        target: path,
        content: "12".into(),
        effect: Effect::Writes,
    });
    let mut session = Session::with_tools_sectioned(
        vec![
            calls_reply("Working.", &[("edit", city())]),
            Scripted::text("Done."),
        ],
        vec![writer as Arc<dyn Tool>],
        sections,
    );
    session.rules.set(allow("edit"));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // An under-budget own edit is recorded without a prune line.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
            &["instruction_file"],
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
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let done = lines
        .iter()
        .find(|line| line.kind() == EventKind::ToolCallCompleted)
        .unwrap();
    assert!(
        texts(done).iter().all(|text| !text.contains("Prune them")),
        "{}",
        done.payload["content"]
    );
    drop(held);
}

#[test]
fn a_write_touching_no_section_file_has_no_prune_line() {
    let held = fakes::TempDir::new("fiber-section-file");
    let path = held.path().join("a.md");
    // Over budget, but the call touches another file.
    let sections = budgeted(&path, 5, "123456");
    let writer = Arc::new(support::WriteFile {
        name: "write",
        target: held.path().join("b.md"),
        content: "Elsewhere.\n".into(),
        effect: Effect::Writes,
    });
    let mut session = Session::with_tools_sectioned(
        vec![
            calls_reply("Working.", &[("write", city())]),
            Scripted::text("Done."),
        ],
        vec![writer as Arc<dyn Tool>],
        sections,
    );
    session.rules.set(allow("write"));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // A write that changes no section file records no own edit or prune line.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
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
    let done = lines
        .iter()
        .find(|line| line.kind() == EventKind::ToolCallCompleted)
        .unwrap();
    assert!(
        texts(done).iter().all(|text| !text.contains("Prune them")),
        "{}",
        done.payload["content"]
    );
    drop(held);
}

#[test]
fn a_failed_write_over_budget_has_no_prune_line() {
    let held = fakes::TempDir::new("fiber-section-file");
    let path = held.path().join("a.md");
    // Over budget on disk, but the call fails.
    let sections = budgeted(&path, 5, "123456");
    let mut failing = support::TestTool::failing("write", contract::ErrorCode::ToolError);
    failing.effects = Ok(DeclaredEffects {
        effects: vec![Effect::Writes],
        reversible: true,
        paths: Some(vec![path.display().to_string()]),
        confined: false,
    });
    let mut session = Session::with_tools_sectioned(
        vec![
            calls_reply("Working.", &[("write", city())]),
            Scripted::text("Done."),
        ],
        vec![Arc::new(failing) as Arc<dyn Tool>],
        sections,
    );
    session.rules.set(allow("write"));
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // A failed write records neither an own edit nor a prune line.
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "permission_resolved",
                "tool_call_started",
                "tool_call_completed",
            ],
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
    let done = lines
        .iter()
        .find(|line| line.kind() == EventKind::ToolCallCompleted)
        .unwrap();
    assert_eq!(done.payload["status"], "failed");
    assert!(
        texts(done).iter().all(|text| !text.contains("Prune them")),
        "{}",
        done.payload["content"]
    );
    drop(held);
}

#[test]
fn a_subdirectory_file_is_queued_for_the_next_step() {
    let scan = Arc::new(support::TestTool::declaring(
        "scan",
        "Scanned.",
        vec![Effect::Reads],
        Some(vec!["sub/notes.txt".into()]),
    ));
    let mut session = Session::with_tools(
        vec![
            calls_reply("Working.", &[("scan", city())]),
            Scripted::text("Done."),
        ],
        None,
        vec![scan as Arc<dyn Tool>],
    );
    // Below the workspace: the opening message never reads it.
    std::fs::create_dir_all(session.workspace.join("sub")).unwrap();
    std::fs::write(session.workspace.join("sub/AGENTS.md"), "Sub rules.\n").unwrap();
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The subdirectory instruction file is recorded and included in the next request.
    let event_kinds = support::kinds(&lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &[
            support::OPENING,
            support::STEP,
            &[
                "assistant_message_started",
                "assistant_message_delta",
                "tool_call_arguments_delta",
                "text_completed",
                "tool_call_requested",
                "usage_recorded",
                "assistant_message_completed",
                "tool_call_started",
                "tool_call_completed",
            ],
            support::STEP,
            &["instruction_file"],
            support::REPLY,
            support::ENDED,
        ]
        .concat(),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let opening = lines
        .iter()
        .find(|line| line.kind() == EventKind::OpeningMessage)
        .unwrap();
    assert_eq!(
        opening.payload["instruction_files"],
        serde_json::Value::Array(Vec::new())
    );
    let sub = lines
        .iter()
        .find(|line| line.kind() == EventKind::InstructionFile)
        .unwrap();
    assert_eq!(sub.payload["reason"], "subdirectory");
    assert_eq!(sub.payload["sent"], "full");
    assert_eq!(sub.payload["content"], "Sub rules.\n");
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].conversation.iter().any(
            |input| matches!(input, Input::User { text , ..} if text.contains("has its own instruction file"))
        ),
        "{:?}",
        requests[1].conversation
    );
}

#[test]
fn a_large_subdirectory_file_is_sent_as_a_stub() {
    let scan = Arc::new(support::TestTool::declaring(
        "scan",
        "Scanned.",
        vec![Effect::Reads],
        Some(vec!["sub/notes.txt".into()]),
    ));
    let mut session = Session::with_tools(
        vec![
            calls_reply("Working.", &[("scan", city())]),
            Scripted::text("Done."),
        ],
        None,
        vec![scan as Arc<dyn Tool>],
    );
    // Below the workspace: the opening message never reads it.
    std::fs::create_dir_all(session.workspace.join("sub")).unwrap();
    // 40 KiB: one heading plus padding.
    let mut content = String::from("# Sub rules.\n");
    content.push_str(&"x".repeat(40 * 1024 - content.len()));
    assert_eq!(content.len(), 40 * 1024);
    std::fs::write(session.workspace.join("sub/AGENTS.md"), &content).unwrap();
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let lines = session.lines();
    // The log holds the full content with `sent: stub` and the size.
    let sub = lines
        .iter()
        .find(|line| line.kind() == EventKind::InstructionFile)
        .unwrap();
    assert_eq!(sub.payload["reason"], "subdirectory");
    assert_eq!(sub.payload["sent"], "stub");
    assert_eq!(sub.payload["size"], 40 * 1024);
    let logged = sub.payload["content"].as_str().unwrap();
    assert_eq!(logged.len(), 40 * 1024);
    assert!(logged.contains("# Sub rules."), "len {}", logged.len());
    // The stub-time notice names the path and size.
    let notices: Vec<_> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].payload["code"], "instructions_large");
    let message = notices[0].payload["message"].as_str().unwrap();
    assert!(message.contains("40960 bytes"), "{message}");
    assert!(message.contains("stub"), "{message}");
    // The next request carries the stub text, not the full content.
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    let texts: Vec<&str> = requests[1]
        .conversation
        .iter()
        .filter_map(|input| {
            if let Input::User { text, .. } = input {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect();
    let stub = texts
        .iter()
        .find(|text| text.contains("this stub instead of the full text"))
        .copied();
    let stub = stub.unwrap_or_else(|| {
        panic!(
            "second request holds {} user texts, {} chars",
            texts.len(),
            texts.iter().map(|text| text.len()).sum::<usize>()
        )
    });
    assert!(stub.contains("### "), "len {}", stub.len());
    assert!(stub.contains("# Sub rules."), "len {}", stub.len());
    assert!(stub.contains("40960 bytes"), "len {}", stub.len());
    assert!(!stub.contains(&"x".repeat(64)), "len {}", stub.len());
}

#[test]
fn a_created_subdirectory_instruction_file_uses_the_32_kib_cap() {
    let names = ["sub-32767", "sub-32768", "sub-32769"];
    let sizes = [32767usize, 32768, 32769];
    let paths = names.iter().map(|name| format!("{name}/touched")).collect();
    let scan = Arc::new(support::TestTool::declaring(
        "scan",
        "Scanned.",
        vec![Effect::Reads],
        Some(paths),
    ));
    let mut session = Session::with_tools(
        vec![
            calls_reply("Working.", &[("scan", city())]),
            Scripted::text("First turn."),
            Scripted::text("Second turn."),
        ],
        None,
        vec![scan as Arc<dyn Tool>],
    );
    for name in names {
        std::fs::create_dir_all(session.workspace.join(name)).unwrap();
    }
    session
        .inbox
        .send(delivery("touch the subdirectories"))
        .unwrap();
    session.turn();
    let mut lines = session.lines();

    for (name, size) in names.into_iter().zip(sizes) {
        let mut content = b"# Subdirectory rules\n".to_vec();
        content.resize(size, b'x');
        std::fs::write(session.workspace.join(name).join("AGENTS.md"), content).unwrap();
    }
    session
        .inbox
        .send(delivery("check the new instructions"))
        .unwrap();
    session.turn();
    lines.extend(session.lines());

    let mut expected: Vec<&str> = support::OPENING.to_vec();
    expected.extend(support::STEP);
    expected.extend([
        "assistant_message_started",
        "assistant_message_delta",
        "tool_call_arguments_delta",
        "text_completed",
        "tool_call_requested",
        "usage_recorded",
        "assistant_message_completed",
        "tool_call_started",
        "tool_call_completed",
    ]);
    expected.extend(support::STEP);
    expected.extend(support::REPLY);
    expected.extend(support::ENDED);
    expected.extend(["instruction_file"; 3]);
    expected.extend(["notice", "turn_started"]);
    expected.extend(support::STEP);
    expected.extend(support::REPLY);
    expected.extend(support::ENDED);
    fakes::event_kinds::assert_kinds_multiset(
        &support::kinds(&lines),
        &expected,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );

    let instructions: Vec<_> = lines
        .iter()
        .filter(|line| line.kind() == EventKind::InstructionFile)
        .collect();
    assert_eq!(instructions.len(), 3);
    for (name, size) in names.into_iter().zip(sizes) {
        let path = session
            .workspace
            .join(name)
            .join("AGENTS.md")
            .canonicalize()
            .unwrap()
            .display()
            .to_string();
        let file = instructions
            .iter()
            .find(|line| line.payload["path"].as_str() == Some(path.as_str()))
            .unwrap();
        assert_eq!(file.payload["reason"], "created");
        let content = file.payload["content"].as_str().unwrap();
        assert_eq!(content.len(), size);
        assert!(content.starts_with("# Subdirectory rules\n"));
        if size <= 32768 {
            assert_eq!(file.payload["sent"], "full");
            assert!(file.payload.get("size").is_none());
        } else {
            assert_eq!(file.payload["sent"], "stub");
            assert_eq!(file.payload["size"], size);
        }
    }

    let notices: Vec<_> = lines
        .iter()
        .filter(|line| {
            line.kind() == EventKind::Notice && line.payload["code"] == "instructions_large"
        })
        .collect();
    assert_eq!(notices.len(), 1);
    let large_path = session
        .workspace
        .join("sub-32769/AGENTS.md")
        .canonicalize()
        .unwrap()
        .display()
        .to_string();
    let message = notices[0].payload["message"].as_str().unwrap();
    assert!(message.contains(&large_path), "{message}");
    assert!(message.contains("32769 bytes"), "{message}");
    let stub_index = lines
        .iter()
        .position(|line| {
            line.kind() == EventKind::InstructionFile
                && line.payload["path"].as_str() == Some(large_path.as_str())
        })
        .unwrap();
    let notice_index = lines
        .iter()
        .position(|line| line.kind() == EventKind::Notice)
        .unwrap();
    assert_eq!(notice_index, stub_index + 1);

    let requests = session.requests();
    assert_eq!(requests.len(), 3);
    let user_messages: Vec<&str> = requests[2]
        .conversation
        .iter()
        .filter_map(|input| match input {
            Input::User { text, .. } => Some(text.as_str()),
            Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .collect();
    let stub = user_messages
        .iter()
        .find(|text| text.contains("this stub instead of the full text"))
        .unwrap();
    assert!(stub.contains(&large_path), "{stub}");
    assert!(stub.contains("32769 bytes"), "{stub}");
    assert!(stub.contains("# Subdirectory rules"), "{stub}");
    assert!(!stub.contains(&"x".repeat(64)), "{stub}");
}

#[test]
fn a_later_date_appends_one_line() {
    let mut session = Session::new(vec![Scripted::text("One."), Scripted::text("Two.")], None);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let event_lines = session.lines();
    let event_kinds = kinds(&event_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // The fake clock reads 2023-11-14T22:13:20Z: two hours on is the 15th.
    // No code under test waits on the clock here: the first turn's thread joined, so nothing runs; the advance moves the date the next turn stamps (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    session.clock.advance(Duration::from_secs(2 * 3_600));
    session.inbox.send(delivery("again")).unwrap();
    session.turn();
    let lines = session.lines();
    let mut dated: Vec<EventKind> = ["date_changed"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    dated.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(dated),
        &["date_changed"],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(lines[0].payload["date"], "2023-11-15");
    let requests = session.requests();
    assert!(
        requests[1].conversation.iter().any(
            |input| matches!(input, Input::User { text , ..} if text.contains("the date is now 2023-11-15"))
        ),
        "{:?}",
        requests[1].conversation
    );
}

/// A session run for real through one loop, then resumed on another: the
/// fold between them.
struct Resumed {
    root: fakes::TempDir,
    dir: PathBuf,
    log: Arc<Log>,
    clock: Arc<fakes::clock::FakeClock>,
    workspace: PathBuf,
    agents_home: Option<PathBuf>,
    credentials: PathBuf,
    rules: Arc<support::FakeRules>,
    provider: Arc<ScriptedProvider>,
    history_len: usize,
    reader: Option<r#loop::DisabledReader>,
}

impl Resumed {
    fn new(script: Vec<Scripted>) -> Self {
        let root = fakes::TempDir::new("fiber-changes");
        let workspace = root.path().join("w");
        std::fs::create_dir_all(&workspace).unwrap();
        let credentials = root.path().join("credentials");
        std::fs::create_dir_all(&credentials).unwrap();
        let clock = fakes::clock::FakeClock::new();
        let log = Arc::new(
            Log::create(
                root.path(),
                SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
                clock.clone(),
            )
            .unwrap(),
        );
        Self {
            dir: log.dir().to_path_buf(),
            root,
            log,
            clock,
            workspace,
            agents_home: None,
            credentials,
            rules: Arc::new(support::FakeRules::empty()),
            provider: Arc::new(ScriptedProvider::new(script)),
            history_len: 0,
            reader: None,
        }
    }

    /// With `reader` as the prompt's `skills.disabled` re-read.
    fn reading(mut self, reader: r#loop::DisabledReader) -> Self {
        self.reader = Some(reader);
        self
    }

    fn start(&self, inbox: mpsc::Receiver<Delivery>) -> Loop {
        Loop::start(
            r#loop::Session {
                log: Arc::clone(&self.log),
                provider: Arc::clone(&self.provider) as Arc<dyn Provider>,
                model: Self::model(),
                prompt: self.prompt(),
                inbox,
                tools: Vec::new(),
                permissions: self.permissions(),
            },
            None,
        )
        .unwrap()
    }

    fn resume(&mut self, inbox: mpsc::Receiver<Delivery>) -> Loop {
        self.history_len = self.lines().len();
        Loop::resume(
            r#loop::Session {
                log: Arc::clone(&self.log),
                provider: Arc::clone(&self.provider) as Arc<dyn Provider>,
                model: Self::model(),
                prompt: self.prompt(),
                inbox,
                tools: Vec::new(),
                permissions: self.permissions(),
            },
            r#loop::resumed(&self.dir).unwrap(),
        )
        .unwrap()
    }

    /// Sends `prompt`, then runs one turn to completion.
    #[track_caller]
    fn drive(&self, looped: Loop, tx: &mpsc::Sender<Delivery>, prompt: &str) -> TurnOutcome {
        tx.send(Delivery::Prompt(
            support::message(prompt),
            support::ignore(),
        ))
        .unwrap();
        let mut looped = looped;
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let outcome = looped.turn().unwrap().unwrap();
            done.send(outcome).unwrap();
        });
        Deadline::after(support::DEADLINE)
            .recv(&finished)
            .expect("turn ended")
    }

    /// Sends `prompt`, runs one turn, and returns the loop for another turn.
    #[track_caller]
    fn drive_loop(
        &self,
        looped: Loop,
        tx: &mpsc::Sender<Delivery>,
        prompt: &str,
    ) -> (Loop, TurnOutcome) {
        tx.send(Delivery::Prompt(
            support::message(prompt),
            support::ignore(),
        ))
        .unwrap();
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let mut looped = looped;
            let outcome = looped.turn().unwrap().unwrap();
            done.send((looped, outcome)).unwrap();
        });
        Deadline::after(support::DEADLINE)
            .recv(&finished)
            .expect("turn ended")
    }

    /// The lines written since the resume.
    fn new_lines(&self) -> Vec<Envelope> {
        self.lines()[self.history_len..].to_vec()
    }

    fn prompt(&self) -> r#loop::PromptInputs {
        let owned: Arc<fakes::clock::FakeClock> = Arc::clone(&self.clock);
        let clock: Arc<dyn contract::clock::Clock> = owned;
        let mut prompt = r#loop::PromptInputs::new(
            self.root.path().to_path_buf(),
            "/bin/sh".into(),
            self.dir.join("events.jsonl").display().to_string(),
            clock,
            fakes::CONTEXT_WINDOW,
        );
        prompt.skills_disabled_now = self.reader.clone();
        prompt.agents_home = self.agents_home.clone();
        prompt
    }

    fn model() -> Model {
        Model {
            reference: support::MODEL.into(),
            cost: None,
            subscription: false,
        }
    }

    fn permissions(&self) -> r#loop::Permissions {
        r#loop::Permissions {
            workspace: self.workspace.display().to_string(),
            credentials: self.credentials.clone(),
            credential_files: Vec::new(),
            rules: self.rules.clone(),
        }
    }

    fn lines(&self) -> Vec<Envelope> {
        log::read(&self.dir).unwrap()
    }
}

#[test]
fn a_resume_detects_an_outside_change_with_a_diff() {
    let old = (0..100).map(|n| format!("line {n}\n")).collect::<String>();
    let mut session = Resumed::new(vec![Scripted::text("One."), Scripted::text("Two.")]);
    std::fs::write(session.workspace.join("AGENTS.md"), &old).unwrap();
    let (tx1, rx1) = mpsc::channel();
    let looped = session.start(rx1);
    let outcome = session.drive(looped, &tx1, "hi");
    assert!(matches!(outcome, TurnOutcome::Completed));
    // Edited outside while the session was away.
    let new = old.replace("line 50\n", "line fifty\n");
    std::fs::write(session.workspace.join("AGENTS.md"), &new).unwrap();
    let (tx2, rx2) = mpsc::channel();
    let looped = session.resume(rx2);
    let outcome = session.drive(looped, &tx2, "again");
    assert!(matches!(outcome, TurnOutcome::Completed));
    let lines = session.new_lines();
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &[
            "preamble_built",
            "instruction_file",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "text_completed",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ]
        .map(EventKind::from_name),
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
    fakes::event_kinds::assert_order(
        &kinds(&lines),
        ("instruction_file", "turn_started"),
        fakes::event_kinds::Relation::After,
        "Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens. (`docs/events.md`, \"Preamble\")",
    );
    let preamble = lines
        .iter()
        .find(|line| line.kind() == EventKind::PreambleBuilt)
        .unwrap();
    assert_eq!(preamble.payload["reason"], "resume");
    let changed = lines
        .iter()
        .find(|line| line.kind() == EventKind::InstructionFile)
        .unwrap();
    assert_eq!(changed.payload["reason"], "changed");
    assert_eq!(changed.payload["sent"], "diff");
    assert_eq!(changed.payload["content"], new);
    let requests = session.provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].conversation.iter().any(
            |input| matches!(input, Input::User { text , ..} if text.contains("Apply this diff"))
        ),
        "{:?}",
        requests[1].conversation
    );
}

/// Writes the `late` skill into `workspace`'s `.agents/skills/`.
fn late_skill(workspace: &Path) {
    let dir = workspace.join(".agents/skills/late");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: late\ndescription: Runs late.\n---\nRuns late.\n",
    )
    .unwrap();
}

fn turn_input(lines: &[Envelope]) -> String {
    lines
        .iter()
        .find(|line| line.kind() == EventKind::TurnStarted)
        .unwrap()
        .payload["input"][0]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_skill_added_between_turns_is_announced_before_turn_started() {
    let mut session = Session::new(vec![Scripted::text("One."), Scripted::text("Two.")], None);
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let opening_lines = session.lines();
    let opening_kinds = kinds(&opening_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &opening_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    late_skill(&session.workspace);
    session.inbox.send(delivery("again")).unwrap();
    session.turn();
    let lines = session.lines();
    // The check writes a `skills_changed` line for this turn.
    let mut announced: Vec<EventKind> = ["skills_changed"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    announced.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &kinds(&lines),
        &announced,
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds(&lines),
        ("skills_changed", "turn_started"),
        fakes::event_kinds::Relation::After,
        "Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens. (`docs/events.md`, \"Preamble\")",
    );
    let changed = lines
        .iter()
        .find(|line| line.kind() == EventKind::SkillsChanged)
        .unwrap();
    assert_eq!(changed.payload["added"][0]["name"], "late");
    assert_eq!(changed.payload["added"][0]["description"], "Runs late.");
    // The log holds one opening message: the turn did not rebuild it.
    let log = log::read(&session.dir).unwrap();
    assert_eq!(
        log.iter()
            .filter(|line| line.kind() == EventKind::OpeningMessage)
            .count(),
        1
    );
    // The second request starts where the first did, byte for byte, with
    // the added line after the first turn's messages.
    let requests = session.requests();
    assert_eq!(requests.len(), 2);
    let first: Vec<String> = requests[0]
        .conversation
        .iter()
        .map(|input| serde_json::to_string(input).unwrap())
        .collect();
    let prefix: Vec<String> = requests[1].conversation[..first.len()]
        .iter()
        .map(|input| serde_json::to_string(input).unwrap())
        .collect();
    assert_eq!(prefix, first);
    // After the first turn's reply: the opening, its input, its answer,
    // then the added line.
    let at = requests[1]
        .conversation
        .iter()
        .position(|input| {
            matches!(input, Input::User { text, .. } if text.contains("skill late can now be loaded"))
        })
        .unwrap();
    assert_eq!(at, requests[0].conversation.len() + 1);
}

#[test]
fn switching_a_skill_off_and_on_is_removed_then_added() {
    let disabled = Arc::new(Mutex::new(Vec::new()));
    let reader: r#loop::DisabledReader = Arc::new({
        let disabled = Arc::clone(&disabled);
        move || Ok(disabled.lock().unwrap().clone())
    });
    let mut session = Resumed::new(vec![
        Scripted::text("One."),
        Scripted::text("Two."),
        Scripted::text("Three."),
        Scripted::text("Four."),
    ])
    .reading(reader);
    late_skill(&session.workspace);
    let (tx1, rx1) = mpsc::channel();
    let looped = session.start(rx1);
    session.drive(looped, &tx1, "hi");
    let first = session.new_lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&first)),
        &(resumed_first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &(kinds(&first)),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    let (tx2, rx2) = mpsc::channel();
    let looped = session.resume(rx2);
    session.drive(looped, &tx2, "again");
    let second = session.new_lines();
    let mut resumed: Vec<EventKind> = ["preamble_built"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    resumed.extend(resumed_later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&second)),
        &(resumed),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    // Switched off: one removed line at the next turn start.
    *disabled.lock().unwrap() = vec!["late".into()];
    let (tx3, rx3) = mpsc::channel();
    let looped = session.resume(rx3);
    session.drive(looped, &tx3, "third");
    let third = session.new_lines();
    let mut removed: Vec<EventKind> = ["preamble_built", "skills_changed"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    removed.extend(resumed_later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&third)),
        &(removed),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    // Switched back on: one added line.
    *disabled.lock().unwrap() = Vec::new();
    let (tx4, rx4) = mpsc::channel();
    let looped = session.resume(rx4);
    session.drive(looped, &tx4, "fourth");
    let fourth = session.new_lines();
    let mut added: Vec<EventKind> = ["preamble_built", "skills_changed"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    added.extend(resumed_later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&fourth)),
        &(added),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let lines = session.lines();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.kind() == EventKind::OpeningMessage)
            .count(),
        1
    );
    // Every preamble build is the harness's own: a start, then resumes.
    // The check builds none.
    for line in lines
        .iter()
        .filter(|line| line.kind() == EventKind::PreambleBuilt)
    {
        assert!(
            line.payload["reason"] == "start" || line.payload["reason"] == "resume",
            "{}",
            line.payload["reason"]
        );
    }
    let removed = third
        .iter()
        .find(|line| line.kind() == EventKind::SkillsChanged)
        .unwrap();
    assert!(removed.payload["added"].as_array().unwrap().is_empty());
    assert_eq!(removed.payload["removed"], json!(["late"]));
    let added = fourth
        .iter()
        .find(|line| line.kind() == EventKind::SkillsChanged)
        .unwrap();
    assert_eq!(added.payload["added"][0]["name"], "late");
    assert!(added.payload["removed"].as_array().unwrap().is_empty());
    // Each request carries its turn's line.
    let requests = session.provider.requests();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[2].conversation.iter().any(
            |input| matches!(input, Input::User { text, ..} if text.contains("skill late was removed"))
        ),
        "{:?}",
        requests[2].conversation
    );
    assert!(
        requests[3].conversation.iter().any(
            |input| matches!(input, Input::User { text, ..} if text.contains("skill late can now be loaded"))
        ),
        "{:?}",
        requests[3].conversation
    );
}

#[test]
fn a_resumed_turn_replays_the_live_conversation_and_checks_silently() {
    let mut session = Resumed::new(vec![
        Scripted::text("One."),
        Scripted::text("Two."),
        Scripted::text("Three."),
    ]);
    let (tx1, rx1) = mpsc::channel();
    let looped = session.start(rx1);
    session.drive(looped, &tx1, "hi");
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.new_lines())),
        &(resumed_first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &(kinds(&session.new_lines())),
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    late_skill(&session.workspace);
    let (tx2, rx2) = mpsc::channel();
    let looped = session.resume(rx2);
    session.drive(looped, &tx2, "again");
    // Turn 2 announces the added skill, directly before its own input.
    let mut announced: Vec<EventKind> = ["preamble_built", "skills_changed"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    announced.extend(resumed_later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&session.new_lines())),
        &(announced),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let live = session.provider.requests();
    assert_eq!(live.len(), 2);
    // Away, then back: the resumed turn's request starts with the live
    // request's conversation, and its check writes no `skills_changed`.
    let (tx3, rx3) = mpsc::channel();
    let looped = session.resume(rx3);
    session.drive(looped, &tx3, "third");
    let lines = session.new_lines();
    // The resumed turn replays the same shape, with no `skills_changed`:
    // the resume folded the live baseline, so the check stays silent.
    let mut silent: Vec<EventKind> = ["preamble_built"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    silent.extend(resumed_later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(silent),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    let requests = session.provider.requests();
    assert_eq!(requests.len(), 3);
    let live: Vec<String> = live[1]
        .conversation
        .iter()
        .map(|input| serde_json::to_string(input).unwrap())
        .collect();
    let prefix: Vec<String> = requests[2].conversation[..live.len()]
        .iter()
        .map(|input| serde_json::to_string(input).unwrap())
        .collect();
    assert_eq!(prefix, live);
}

#[test]
fn a_prompt_naming_a_skill_added_this_turn_is_sent_as_written_then_expands() {
    let mut session = Session::new(
        vec![
            Scripted::text("One."),
            Scripted::text("Two."),
            Scripted::text("Three."),
        ],
        None,
    );
    session.inbox.send(delivery("hi")).unwrap();
    session.turn();
    let event_lines = session.lines();
    let event_kinds = kinds(&event_lines);
    fakes::event_kinds::assert_kinds_multiset(
        &event_kinds,
        &(first_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &event_kinds,
        ("session_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        "`preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request. (`docs/events.md`, \"Preamble\")",
    );
    // Admitted before the turn's check, `/late` is sent as written; the
    // check then appends the skill's added line.
    late_skill(&session.workspace);
    session.inbox.send(delivery("/late 1")).unwrap();
    session.turn();
    let lines = session.lines();
    let mut announced: Vec<EventKind> = ["skills_changed"]
        .into_iter()
        .map(EventKind::from_name)
        .collect();
    announced.extend(later_text_turn());
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(announced),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(turn_input(&lines), "/late 1");
    // The next turn's `/late` expands from the maintained set.
    session.inbox.send(delivery("/late 1")).unwrap();
    session.turn();
    let lines = session.lines();
    fakes::event_kinds::assert_kinds_multiset(
        &(kinds(&lines)),
        &(later_text_turn()),
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    assert_eq!(turn_input(&lines), "Runs late.\n\n1");
}
