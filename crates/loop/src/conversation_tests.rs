//! Tests for rendering `instruction_file` and `date_changed` lines: every
//! row of the change table, and the resume identity of the rendering.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code; a failure is the test's"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};

use contract::events::{
    ContextAdded, DelegateFinished, Environment, Event, EventKind, FiberStarted, InputItem,
    InstructionFile, InstructionReason, InstructionSent, JobCompleted, OpeningMessage, Outcome,
    ReviewerKept, SkillListed, SkillSource, SkillsChanged, ToolCallRequested, TurnStarted,
};
use contract::provider::Input;
use contract::shapes::{ContentPart, Origin, Sender};
use contract::{ActionId, Envelope, JobId, Seq, SessionId};
use serde_json::json;

use super::render;
use crate::opening;
use crate::prompt::PromptInputs;

fn line(kind: &str, event: &Event, action: Option<&str>) -> Envelope {
    Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
        ts: 1,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: action.map(|action| ActionId(action.into())),
        seq: Some(Seq(1)),
        payload: event.payload().unwrap(),
    }
}

fn file(
    path: &str,
    reason: InstructionReason,
    sent: InstructionSent,
    content: Option<&str>,
) -> Event {
    Event::InstructionFile(InstructionFile {
        path: path.into(),
        reason,
        extension: None,
        content: content.map(str::to_owned),
        sent,
        size: None,
    })
}

fn user_text(input: &Input) -> &str {
    let Input::User { text, .. } = input else {
        panic!("a User message, got {input:?}");
    };
    text
}

#[test]
fn changed_with_diff_renders_the_recomputed_diff() {
    let mut had = BTreeMap::from([("/w/AGENTS.md".to_owned(), "a\nb\n".to_owned())]);
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &file(
            "/w/AGENTS.md",
            InstructionReason::Changed,
            InstructionSent::Diff,
            Some("a\nc\n"),
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]);
    assert!(text.contains("Apply this diff"), "{text}");
    assert!(text.contains("--- /w/AGENTS.md"), "{text}");
    assert!(text.contains("-b\n"), "{text}");
    assert!(text.contains("+c\n"), "{text}");
    // What the model had moves on.
    assert_eq!(had.get("/w/AGENTS.md"), Some(&"a\nc\n".to_owned()));
}

#[test]
fn changed_with_full_text_renders_the_replacement() {
    let mut had = BTreeMap::from([("/w/AGENTS.md".to_owned(), "ab\n".to_owned())]);
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &file(
            "/w/AGENTS.md",
            InstructionReason::Changed,
            InstructionSent::Full,
            Some("cd\n"),
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]);
    assert!(text.contains("This full text replaces"), "{text}");
    assert!(text.contains("cd\n"), "{text}");
    assert_eq!(had.get("/w/AGENTS.md"), Some(&"cd\n".to_owned()));
}

#[test]
fn created_renders_the_new_file() {
    let mut had = BTreeMap::new();
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &file(
            "/w/AGENTS.md",
            InstructionReason::Created,
            InstructionSent::Full,
            Some("Leaf.\n"),
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]);
    assert!(text.contains("a new instruction file appeared"), "{text}");
    // `{dir}` is the file's parent directory, byte for byte: neither an
    // empty nor a wrong directory reads the same.
    assert!(
        text.contains("It applies to /w and everything below it."),
        "{text}"
    );
    assert!(text.contains("### /w/AGENTS.md"), "{text}");
    assert!(text.contains("Leaf.\n"), "{text}");
    assert_eq!(had.get("/w/AGENTS.md"), Some(&"Leaf.\n".to_owned()));
}

#[test]
fn created_section_file_names_the_section() {
    let mut had = BTreeMap::new();
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &Event::InstructionFile(InstructionFile {
            path: "/h/notes/a.md".into(),
            reason: InstructionReason::Created,
            extension: Some("fiber.test/notes".into()),
            content: Some("New notes.\n".into()),
            sent: InstructionSent::Full,
            size: None,
        }),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]);
    assert!(
        text.contains("a new file appeared in the fiber.test/notes extension's section."),
        "{text}"
    );
    assert!(!text.contains("applies to"), "{text}");
    assert!(text.contains("### /h/notes/a.md"), "{text}");
    assert!(text.contains("New notes.\n"), "{text}");
    assert_eq!(had.get("/h/notes/a.md"), Some(&"New notes.\n".to_owned()));
}

#[test]
fn subdirectory_renders_the_reached_file() {
    let mut had = BTreeMap::new();
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &file(
            "/w/sub/AGENTS.md",
            InstructionReason::Subdirectory,
            InstructionSent::Full,
            Some("Sub.\n"),
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]);
    assert!(text.contains("has its own instruction file"), "{text}");
    // Both `{dir}` slots name the reached directory, byte for byte.
    assert!(
        text.contains("you worked in /w/sub, which has its own instruction file."),
        "{text}"
    );
    assert!(
        text.contains("It applies to /w/sub and everything below it"),
        "{text}"
    );
    assert!(text.contains("### /w/sub/AGENTS.md"), "{text}");
    assert_eq!(had.get("/w/sub/AGENTS.md"), Some(&"Sub.\n".to_owned()));
}

fn stub_file(path: &str, reason: InstructionReason, content: &str, size: u64) -> Event {
    Event::InstructionFile(InstructionFile {
        path: path.into(),
        reason,
        extension: None,
        content: Some(content.to_owned()),
        sent: InstructionSent::Stub,
        size: Some(size),
    })
}

fn rendered_stub(event: &Event) -> (String, BTreeMap<String, String>) {
    let mut had = BTreeMap::new();
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        event,
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    (user_text(&conversation[0]).to_owned(), had)
}

#[test]
fn subdirectory_stub_renders_path_size_headings_and_read_instruction() {
    let content = "# Alpha\nBody line one.\n   ## Beta\nA # mid-line hash is prose.\n";
    let (text, had) = rendered_stub(&stub_file(
        "/w/sub/AGENTS.md",
        InstructionReason::Subdirectory,
        content,
        40_000,
    ));
    assert!(text.contains("### /w/sub/AGENTS.md"), "len {}", text.len());
    assert!(text.contains("40000 bytes"), "len {}", text.len());
    assert!(text.contains("# Alpha"), "len {}", text.len());
    assert!(text.contains("## Beta"), "len {}", text.len());
    assert!(
        text.contains("Read it before working in that directory."),
        "len {}",
        text.len()
    );
    assert!(!text.contains("Body line one."), "len {}", text.len());
    assert!(
        !text.contains("A # mid-line hash is prose."),
        "len {}",
        text.len()
    );
    // The log still holds the full content behind the stub.
    assert_eq!(had.get("/w/sub/AGENTS.md"), Some(&content.to_owned()));
}

#[test]
fn subdirectory_stub_without_headings_names_no_headings() {
    let (text, _) = rendered_stub(&stub_file(
        "/w/sub/AGENTS.md",
        InstructionReason::Subdirectory,
        "Just prose, no headings.\n",
        40_000,
    ));
    assert!(text.contains("(no headings)"), "len {}", text.len());
    assert!(text.contains("40000 bytes"), "len {}", text.len());
}

#[test]
fn subdirectory_changed_stub_rerenders_updated_headings_and_size() {
    let mut had = BTreeMap::from([(
        "/w/sub/AGENTS.md".to_owned(),
        "# Old\nOld body.\n".to_owned(),
    )]);
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &stub_file(
            "/w/sub/AGENTS.md",
            InstructionReason::Changed,
            "# New\nNew body.\n",
            40_001,
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]).to_owned();
    assert!(text.contains("# New"), "len {}", text.len());
    assert!(text.contains("40001 bytes"), "len {}", text.len());
    assert!(!text.contains("Old body."), "len {}", text.len());
    assert_eq!(
        had.get("/w/sub/AGENTS.md"),
        Some(&"# New\nNew body.\n".to_owned())
    );
}

#[test]
fn subdirectory_created_stub_rerenders_after_delete_recreate() {
    // A delete dropped the path, so the recreate carries reason `Created`.
    let (text, had) = rendered_stub(&stub_file(
        "/w/sub/AGENTS.md",
        InstructionReason::Created,
        "# Fresh\nFresh body.\n",
        40_002,
    ));
    assert!(text.contains("# Fresh"), "len {}", text.len());
    assert!(text.contains("40002 bytes"), "len {}", text.len());
    assert!(!text.contains("Fresh body."), "len {}", text.len());
    assert_eq!(
        had.get("/w/sub/AGENTS.md"),
        Some(&"# Fresh\nFresh body.\n".to_owned())
    );
}

#[test]
fn subdirectory_stub_invalid_utf8_size_is_raw_bytes_live_and_rebuild_equal() {
    // 32769 raw bytes holding one invalid byte: the logged content
    // decodes longer than the raw size, so the stub must show the raw
    // length, and the rebuild must render the identical bytes.
    let mut bytes = vec![b'x'; 32769];
    bytes[0] = b'#';
    bytes[100] = 0xFF;
    let content = String::from_utf8_lossy(&bytes).into_owned();
    assert_eq!(bytes.len(), 32769);
    assert_eq!(content.len(), 32771);
    let event = stub_file(
        "/w/sub/AGENTS.md",
        InstructionReason::Subdirectory,
        &content,
        bytes.len() as u64,
    );
    let mut live = Vec::new();
    let mut had = BTreeMap::new();
    render(
        &mut live,
        &event,
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(live.len(), 1);
    let text = user_text(&live[0]).to_owned();
    assert!(text.contains("32769 bytes"), "len {}", text.len());
    assert!(!text.contains("32771"), "len {}", text.len());
    let lines = vec![line("instruction_file", &event, None)];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(live, rebuilt);
}

#[test]
fn subdirectory_shrunk_stub_renders_small_size_without_over_limit_claim() {
    // A stubbed path stays a stub after shrinking below the limit: the
    // later send carries the new size, and the render must not claim a
    // 100-byte file is over the 32 KiB limit.
    let (text, had) = rendered_stub(&stub_file(
        "/w/sub/AGENTS.md",
        InstructionReason::Changed,
        "# Tiny\nBody prose that stays logged.\n",
        100,
    ));
    assert!(text.contains("100 bytes"), "len {}", text.len());
    assert!(text.contains("# Tiny"), "len {}", text.len());
    assert!(
        text.contains("Read it before working in that directory."),
        "len {}",
        text.len()
    );
    assert!(
        !text.contains("Body prose that stays logged."),
        "len {}",
        text.len()
    );
    assert!(
        !text.contains("over the 32 KiB limit"),
        "len {}",
        text.len()
    );
    assert_eq!(
        had.get("/w/sub/AGENTS.md"),
        Some(&"# Tiny\nBody prose that stays logged.\n".to_owned())
    );
}

#[test]
fn subdirectory_small_file_still_renders_full() {
    let mut had = BTreeMap::new();
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &file(
            "/w/sub/AGENTS.md",
            InstructionReason::Subdirectory,
            InstructionSent::Full,
            Some("Small body.\n"),
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]);
    assert!(text.contains("has its own instruction file"), "{text}");
    assert!(text.contains("Small body.\n"), "{text}");
}

#[test]
fn deleted_renders_one_line_and_forgets_the_path() {
    let mut had = BTreeMap::from([("/w/AGENTS.md".to_owned(), "Leaf.\n".to_owned())]);
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &file(
            "/w/AGENTS.md",
            InstructionReason::Deleted,
            InstructionSent::Deleted,
            None,
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]);
    assert!(text.contains("no longer apply"), "{text}");
    assert!(!had.contains_key("/w/AGENTS.md"));
}

#[test]
fn own_edit_and_sent_none_render_nothing_but_move_what_the_model_had() {
    let mut had = BTreeMap::from([("/w/AGENTS.md".to_owned(), "Leaf.\n".to_owned())]);
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &file(
            "/w/AGENTS.md",
            InstructionReason::OwnEdit,
            InstructionSent::None,
            Some("Revised.\n"),
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    render(
        &mut conversation,
        &file(
            "/w/AGENTS.md",
            InstructionReason::Changed,
            InstructionSent::None,
            Some("Revised again.\n"),
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert!(conversation.is_empty());
    assert_eq!(
        had.get("/w/AGENTS.md"),
        Some(&"Revised again.\n".to_owned())
    );
}

#[test]
fn date_changed_renders_the_new_date() {
    let mut had = BTreeMap::new();
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &Event::DateChanged(contract::events::DateChanged {
            date: "2023-11-15".into(),
        }),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    assert!(user_text(&conversation[0]).contains("2023-11-15"));
}

#[test]
fn live_rendering_equals_rebuild() {
    let held = fakes::TempDir::new("fiber-conversation");
    let home = held.path();
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("AGENTS.md"), "Leaf.\n").unwrap();
    let clock = fakes::clock::FakeClock::new();
    let owned = clock.clone();
    let clock: std::sync::Arc<dyn contract::clock::Clock> = owned;
    let inputs = PromptInputs::new(
        home.to_path_buf(),
        "/bin/sh".into(),
        home.join("events.jsonl").display().to_string(),
        clock,
        fakes::CONTEXT_WINDOW,
    );
    let message = opening::collect(&inputs, &workspace).message;
    let path = message.instruction_files[0].path.clone();
    let events = vec![
        Event::OpeningMessage(message),
        file(
            &path,
            InstructionReason::Changed,
            InstructionSent::Diff,
            Some("Leaf, revised.\n"),
        ),
        file(
            &path,
            InstructionReason::OwnEdit,
            InstructionSent::None,
            Some("Leaf, mine.\n"),
        ),
        Event::DateChanged(contract::events::DateChanged {
            date: "2023-11-15".into(),
        }),
        Event::SkillsChanged(SkillsChanged {
            added: vec![SkillListed {
                name: "late".into(),
                description: "Runs late.".into(),
                path: "/w/.agents/skills/late/SKILL.md".into(),
                source: SkillSource::Repository,
            }],
            removed: vec!["old".into()],
        }),
        file(
            &path,
            InstructionReason::Deleted,
            InstructionSent::Deleted,
            None,
        ),
    ];
    let mut live = Vec::new();
    let mut had = BTreeMap::new();
    for event in &events {
        render(
            &mut live,
            event,
            None,
            "fake/model-1",
            &mut had,
            &mut crate::compaction::Carry::default(),
            None,
        );
    }
    let lines: Vec<Envelope> = events
        .iter()
        .map(|event| {
            let kind = if matches!(event, Event::OpeningMessage(_)) {
                "opening_message"
            } else if matches!(event, Event::InstructionFile(_)) {
                "instruction_file"
            } else if matches!(event, Event::DateChanged(_)) {
                "date_changed"
            } else if matches!(event, Event::SkillsChanged(_)) {
                "skills_changed"
            } else {
                unreachable!("only change lines are rendered here");
            };
            line(kind, event, None)
        })
        .collect();
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(live, rebuilt);
}

#[test]
fn a_change_after_a_crash_follows_the_fixed_result() {
    // A call with no result, then a change written at the next turn start:
    // the fixed result flushes before the change message, so no message
    // separates the call from its result.
    let requested = Event::ToolCallRequested(ToolCallRequested {
        name: "read".into(),
        arguments: json!({"city": "Paris"}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    });
    let changed = file(
        "/w/AGENTS.md",
        InstructionReason::Changed,
        InstructionSent::Full,
        Some("Revised.\n"),
    );
    let lines = vec![
        line("tool_call_requested", &requested, Some("a_1")),
        line("instruction_file", &changed, None),
    ];
    let conversation = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(conversation.len(), 3);
    assert!(matches!(
        &conversation[0],
        Input::ToolCall { action_id, .. } if action_id.0 == "a_1"
    ));
    assert!(matches!(
        &conversation[1],
        Input::ToolResult { action_id, is_error, .. } if action_id.0 == "a_1" && *is_error
    ));
    assert!(matches!(&conversation[2], Input::User { .. }));
    assert!(user_text(&conversation[2]).contains("This full text replaces"));
}

#[test]
fn dir_of_falls_back_to_empty_without_a_parent() {
    let mut had = BTreeMap::new();
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &file(
            "AGENTS.md",
            InstructionReason::Created,
            InstructionSent::Full,
            Some("Leaf.\n"),
        ),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    assert!(user_text(&conversation[0]).contains("Leaf.\n"));
}

fn orphaned(id: &str) -> Event {
    Event::JobCompleted(contract::events::JobCompleted {
        job_id: contract::JobId(id.into()),
        status: contract::events::Outcome::Failed,
        error: Some(contract::shapes::Failure {
            code: contract::ErrorCode::Orphaned,
            message: "The process that ran this job died; it may still be running.".into(),
            retry_after_ms: None,
            provider: None,
        }),
        process: None,
        output_tail: None,

        notice: None,
        changed_by: None,
        protected_paths: None,
    })
}

#[test]
fn a_job_notice_after_a_crash_follows_the_fixed_result() {
    // A call that started a job, then a crash: the resume's orphan line
    // comes after the call's fixed result, as the live loop sends it.
    let requested = Event::ToolCallRequested(ToolCallRequested {
        name: "shell".into(),
        arguments: json!({"command": "npm test"}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    });
    let started = Event::ToolCallStarted(contract::events::ToolCallStarted {
        always_reviewed: false,
        declared: contract::shapes::DeclaredEffects {
            effects: Vec::new(),
            reversible: true,
            paths: None,
            confined: false,
        },
        arguments: None,
        changed_by: None,
    });
    let job = Event::JobStarted(contract::events::JobStarted {
        job_id: contract::JobId("j_1".into()),
        tool: Some("shell".into()),
        extension: None,
        description: "npm test".into(),
        output_path: "artifacts/j_1.log".into(),

        pgid: None,
        start_time: None,
        kind: None,
    });
    let cut = vec![
        line("tool_call_requested", &requested, Some("a_1")),
        line("tool_call_started", &started, Some("a_1")),
        line("job_started", &job, Some("a_1")),
    ];
    // Live: the rebuild of the cut log, then the orphan line rendered as
    // the resume writes it.
    let mut live = super::rebuild(&cut, "fake/model-1").unwrap();
    render(
        &mut live,
        &orphaned("j_1"),
        None,
        "fake/model-1",
        &mut BTreeMap::new(),
        &mut crate::compaction::Carry::default(),
        None,
    );
    let mut whole = cut.clone();
    whole.push(line("job_completed", &orphaned("j_1"), None));
    let rebuilt = super::rebuild(&whole, "fake/model-1").unwrap();
    assert_eq!(live, rebuilt);
    assert_eq!(rebuilt.len(), 3);
    assert!(matches!(
        &rebuilt[1],
        Input::ToolResult { action_id, text, is_error: true, .. } if action_id.0 == "a_1" && text.contains("may have run")
    ));
    assert_eq!(
        user_text(&rebuilt[2]),
        "Fiber: background job j_1 ended: failed.\nThe process that ran this job died; it may still be running."
    );
}

#[test]
fn a_job_completed_renders_a_notice_only_without_an_action() {
    let notice = line("job_completed", &orphaned("j_1"), None);
    let record = line("job_completed", &orphaned("j_2"), Some("a_1"));
    let jobs = Event::TurnStarted(contract::events::TurnStarted {
        input: vec![contract::events::InputItem::Jobs {
            job_ids: vec![contract::JobId("j_1".into())],
        }],
    });
    let lines = vec![
        line("turn_started", &jobs, None),
        record.clone(),
        notice.clone(),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    // The `jobs` item and the record under an action render nothing.
    assert_eq!(rebuilt.len(), 1);
    assert_eq!(
        user_text(&rebuilt[0]),
        "Fiber: background job j_1 ended: failed.\nThe process that ran this job died; it may still be running."
    );
    let mut live = Vec::new();
    for (event, action) in [
        (jobs, None),
        (orphaned("j_2"), Some(ActionId("a_1".into()))),
        (orphaned("j_1"), None),
    ] {
        render(
            &mut live,
            &event,
            action.as_ref(),
            "fake/model-1",
            &mut BTreeMap::new(),
            &mut crate::compaction::Carry::default(),
            None,
        );
    }
    assert_eq!(live, rebuilt);
}

#[test]
fn a_settled_delegate_renders_notice_and_final_text() {
    // A settled pair renders as a live finish does: the delegate's final
    // text plus the completed notice. The orphan rendering beside it is
    // unchanged.
    let finished = Event::DelegateFinished(DelegateFinished {
        job_id: JobId("j_settle".into()),
        text: "migrated 3 queries".into(),
        artifact: None,
        artifact_absolute: None,
        questions: None,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 0,
            },
            cost: Some(0.0),
            subscription_cost: 0.0,
        },
        worktree: None,
        changed_by: None,
        branches: None,
    });
    let settled = Event::JobCompleted(JobCompleted {
        job_id: JobId("j_settle".into()),
        status: Outcome::Completed,
        error: None,
        process: Some(contract::shapes::Process {
            exit_code: Some(0),
            signal: None,
            timed_out: false,
        }),
        output_tail: None,
        notice: None,
        changed_by: None,
        protected_paths: None,
    });
    let lines = vec![
        line("delegate_finished", &finished, None),
        line("job_completed", &settled, None),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 2);
    assert!(
        user_text(&rebuilt[0]).contains("migrated 3 queries"),
        "{}",
        user_text(&rebuilt[0])
    );
    assert_eq!(
        user_text(&rebuilt[1]),
        "Fiber: background job j_settle ended: completed.\nExit code 0."
    );
    // The orphan rendering is unchanged.
    let orphan = vec![line("job_completed", &orphaned("j_2"), None)];
    let rendered = super::rebuild(&orphan, "fake/model-1").unwrap();
    assert_eq!(rendered.len(), 1);
    assert_eq!(
        user_text(&rendered[0]),
        "Fiber: background job j_2 ended: failed.\nThe process that ran this job died; it may still be running."
    );
}

fn completed(id: &str) -> Event {
    Event::JobCompleted(JobCompleted {
        job_id: JobId(id.into()),
        status: Outcome::Completed,
        error: None,
        process: None,
        output_tail: None,

        notice: None,
        changed_by: None,
        protected_paths: None,
    })
}

#[test]
fn a_settled_pair_behind_a_suspended_batch_holds_notice_and_final_text() {
    // A loop with a suspended turn open: `mark_orphans` writes the settled
    // pair raw and holds both texts for the finishing turn, exactly as the
    // rebuild renders a live finish — the pair is constructed directly, so
    // this pins the held delivery, not the settle.
    let home = fakes::TempDir::new("fiber-settle-held");
    let workspace = home.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let log = Arc::new(
        log::Log::create(
            home.path(),
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&clock),
        )
        .unwrap(),
    );
    let (_inbox, rx) = mpsc::channel();
    let mut looped = crate::Loop::start(
        crate::Session {
            log: Arc::clone(&log),
            provider: Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: crate::Model {
                reference: "fake/model".into(),
                cost: None,
                subscription: false,
            },
            prompt: PromptInputs::new(
                home.path().to_path_buf(),
                "/bin/sh".into(),
                home.path()
                    .join("s_05c85dd431fb8428/events.jsonl")
                    .display()
                    .to_string(),
                clock,
                fakes::CONTEXT_WINDOW,
            ),
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: workspace.display().to_string(),
                credentials: home.path().join("credentials"),
                credential_files: Vec::new(),
                rules: Arc::new(fakes::NoRules),
            },
        },
        None,
    )
    .unwrap();
    looped.suspended = Some(crate::resume::Suspended {
        turn: contract::TurnId("t_1".into()),
        pending: crate::suspend::Pending::Approval(contract::events::PermissionRequested {
            request_id: contract::RequestId("r_1".into()),
            always_reviewed: false,
            declared: contract::shapes::DeclaredEffects {
                effects: vec![contract::shapes::Effect::Reads],
                reversible: true,
                paths: None,
                confined: false,
            },
            step: contract::events::AskStep::StandingAsk {
                standing_rule: contract::events::StandingRule {
                    scope: contract::events::RuleScope::Project,
                    prefix: "atlas".into(),
                },
            },
            arguments: None,
            changed_by: None,
        }),
        action: ActionId("a_1".into()),
        batch: Vec::new(),
        started: None,
        permission: None,
    });
    let finished = DelegateFinished {
        job_id: JobId("j_settle".into()),
        text: "migrated 3 queries".into(),
        artifact: None,
        artifact_absolute: None,
        questions: None,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 0,
            },
            cost: Some(0.0),
            subscription_cost: 0.0,
        },
        worktree: None,
        changed_by: None,
        branches: None,
    };
    let completed = JobCompleted {
        job_id: JobId("j_settle".into()),
        status: Outcome::Completed,
        error: None,
        process: Some(contract::shapes::Process {
            exit_code: Some(0),
            signal: None,
            timed_out: false,
        }),
        output_tail: None,
        notice: None,
        changed_by: None,
        protected_paths: None,
    };
    looped
        .mark_orphans(vec![crate::jobs::OrphanEnd::Settled(
            finished.clone(),
            Box::new(completed.clone()),
        )])
        .unwrap();
    // The pair writes `delegate_finished` immediately before its
    // `job_completed`, with no hook in between.
    let lines: Vec<contract::Envelope> = log::read(&home.path().join("s_05c85dd431fb8428"))
        .unwrap()
        .into_iter()
        .filter(contract::Envelope::is_durable)
        .collect();
    let lines = &lines[lines.len() - 2..];
    assert_eq!(
        lines[0].kind(),
        contract::events::EventKind::DelegateFinished
    );
    assert_eq!(lines[1].kind(), contract::events::EventKind::JobCompleted);
    assert_eq!(lines[0].payload["text"], "migrated 3 queries");
    assert_eq!(lines[1].payload["status"], "completed");
    // What the model sees once the batch completes: the final text
    // alongside the notice, in log order.
    assert_eq!(looped.held.len(), 2);
    assert_eq!(
        user_text(&looped.held[0]),
        crate::jobs::delegate_text(&finished)
    );
    assert_eq!(
        user_text(&looped.held[1]),
        crate::jobs::notice_text(&completed)
    );
}

#[test]
fn an_owned_settled_pair_behind_a_suspended_batch_still_logs_its_finish() {
    // An extension-owned settled pair behind a suspended turn: the log still
    // gets `delegate_finished` immediately before its `job_completed`
    // (`docs/delegates.md`, "Events"), while neither text joins `held` —
    // the extension owns the end, as a live extension finish does. The pair
    // is constructed directly, so this pins the write, not the settle.
    let home = fakes::TempDir::new("fiber-settle-held-owned");
    let workspace = home.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    let log = Arc::new(
        log::Log::create(
            home.path(),
            SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
            Arc::clone(&clock),
        )
        .unwrap(),
    );
    let (_inbox, rx) = mpsc::channel();
    let mut looped = crate::Loop::start(
        crate::Session {
            log: Arc::clone(&log),
            provider: Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: crate::Model {
                reference: "fake/model".into(),
                cost: None,
                subscription: false,
            },
            prompt: PromptInputs::new(
                home.path().to_path_buf(),
                "/bin/sh".into(),
                home.path()
                    .join("s_05c85dd431fb8428/events.jsonl")
                    .display()
                    .to_string(),
                clock,
                fakes::CONTEXT_WINDOW,
            ),
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: workspace.display().to_string(),
                credentials: home.path().join("credentials"),
                credential_files: Vec::new(),
                rules: Arc::new(fakes::NoRules),
            },
        },
        None,
    )
    .unwrap();
    looped.suspended = Some(crate::resume::Suspended {
        turn: contract::TurnId("t_1".into()),
        pending: crate::suspend::Pending::Approval(contract::events::PermissionRequested {
            request_id: contract::RequestId("r_1".into()),
            always_reviewed: false,
            declared: contract::shapes::DeclaredEffects {
                effects: vec![contract::shapes::Effect::Reads],
                reversible: true,
                paths: None,
                confined: false,
            },
            step: contract::events::AskStep::StandingAsk {
                standing_rule: contract::events::StandingRule {
                    scope: contract::events::RuleScope::Project,
                    prefix: "atlas".into(),
                },
            },
            arguments: None,
            changed_by: None,
        }),
        action: ActionId("a_1".into()),
        batch: Vec::new(),
        started: None,
        permission: None,
    });
    looped
        .compaction
        .carry
        .extension_jobs
        .insert("j_owned_settle".into());
    let finished = DelegateFinished {
        job_id: JobId("j_owned_settle".into()),
        text: "migrated 3 queries".into(),
        artifact: None,
        artifact_absolute: None,
        questions: None,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 0,
            },
            cost: Some(0.0),
            subscription_cost: 0.0,
        },
        worktree: None,
        changed_by: None,
        branches: None,
    };
    let completed = JobCompleted {
        job_id: JobId("j_owned_settle".into()),
        status: Outcome::Completed,
        error: None,
        process: Some(contract::shapes::Process {
            exit_code: Some(0),
            signal: None,
            timed_out: false,
        }),
        output_tail: None,
        notice: None,
        changed_by: None,
        protected_paths: None,
    };
    looped
        .mark_orphans(vec![crate::jobs::OrphanEnd::Settled(
            finished.clone(),
            Box::new(completed.clone()),
        )])
        .unwrap();
    // The pair writes `delegate_finished` immediately before its
    // `job_completed`, even though the extension owns the end.
    let lines: Vec<contract::Envelope> = log::read(&home.path().join("s_05c85dd431fb8428"))
        .unwrap()
        .into_iter()
        .filter(contract::Envelope::is_durable)
        .collect();
    let lines = &lines[lines.len() - 2..];
    assert_eq!(
        lines[0].kind(),
        contract::events::EventKind::DelegateFinished
    );
    assert_eq!(lines[1].kind(), contract::events::EventKind::JobCompleted);
    assert_eq!(lines[0].payload["text"], "migrated 3 queries");
    assert_eq!(lines[1].payload["status"], "completed");
    // The extension owns the end, so nothing joins `held`.
    assert!(looped.held.is_empty());
}

/// A failed end a hook rewrote: `notice` holds what the model was sent
/// and `output_tail` is absent, carrying the raw tail it replaced.
fn noticed(id: &str, notice: &str) -> Event {
    Event::JobCompleted(JobCompleted {
        job_id: JobId(id.into()),
        status: Outcome::Failed,
        error: None,
        process: None,
        output_tail: Some("raw tail".into()),
        notice: Some(notice.into()),
        changed_by: Some(vec!["redactor".into()]),
        protected_paths: None,
    })
}

#[test]
fn a_rewritten_notice_rebuilds_as_the_model_saw_it() {
    let event = noticed("j_1", "redacted notice");
    let lines = vec![line("job_completed", &event, None)];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 1);
    assert_eq!(user_text(&rebuilt[0]), "redacted notice");
    let mut live = Vec::new();
    render(
        &mut live,
        &event,
        None,
        "fake/model-1",
        &mut BTreeMap::new(),
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(live, rebuilt);
}

#[test]
fn an_empty_notice_renders_nothing_and_holds_nothing() {
    let event = noticed("j_1", "");
    let lines = vec![line("job_completed", &event, None)];
    assert!(super::rebuild(&lines, "fake/model-1").unwrap().is_empty());
    let mut live = Vec::new();
    render(
        &mut live,
        &event,
        None,
        "fake/model-1",
        &mut BTreeMap::new(),
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert!(live.is_empty());
    // Behind an open batch the empty notice waits as nothing.
    let waiting = vec![
        line("tool_call_requested", &call("a"), Some("a_1")),
        line("job_completed", &event, None),
    ];
    let open = std::collections::HashSet::from([ActionId("a_1".into())]);
    let (rebuilt, _, held, _) = super::rebuild_and_sent(
        &waiting,
        "fake/model-1",
        &open,
        crate::compaction::Carry::default(),
    )
    .unwrap();
    assert_eq!(shape(&rebuilt), ["call a_1"]);
    assert!(held.is_empty());
}

fn finished(id: &str, text: &str, questions: Option<Vec<contract::shapes::Question>>) -> Event {
    Event::DelegateFinished(DelegateFinished {
        job_id: JobId(id.into()),
        text: text.into(),
        artifact: None,
        artifact_absolute: None,
        questions,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: std::collections::BTreeMap::new(),
                output: 0,
            },
            cost: Some(0.0),
            subscription_cost: 0.0,
        },
        worktree: None,

        changed_by: None,
        branches: None,
    })
}

fn ask_about(id: &str) -> Vec<contract::shapes::Question> {
    vec![contract::shapes::Question {
        header: format!("{id} header"),
        question: format!("What should {id} do?"),
        options: Vec::new(),
        multi_select: None,
    }]
}

#[test]
fn extension_job_ends_never_render_or_flush_batches_live_or_rebuilt() {
    for extension in [false, true] {
        for batch in [false, true] {
            for orphan in [false, true] {
                let started = Event::JobStarted(contract::events::JobStarted {
                    job_id: JobId("j_owned".into()),
                    tool: None,
                    extension: extension.then(|| "test/scan".into()),
                    description: "scan".into(),
                    output_path: "/child/events.jsonl".into(),

                    pgid: None,
                    start_time: None,
                    kind: None,
                });
                let mut lines = vec![line("job_started", &started, None)];
                if batch {
                    lines.push(line("tool_call_requested", &call("a"), Some("a_1")));
                }
                lines.push(line(
                    "delegate_finished",
                    &finished("j_owned", "PRIVATE SENTINEL", None),
                    None,
                ));
                lines.push(line(
                    "job_completed",
                    &if orphan {
                        orphaned("j_owned")
                    } else {
                        completed("j_owned")
                    },
                    None,
                ));
                if batch {
                    lines.push(line(
                        "tool_call_completed",
                        &result("logged result"),
                        Some("a_1"),
                    ));
                }
                let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
                let text = format!("{rebuilt:?}");
                assert_eq!(text.contains("PRIVATE SENTINEL"), !extension);
                assert_eq!(text.contains("background job j_owned ended"), !extension);
                if batch {
                    assert!(
                        matches!(&rebuilt[1], Input::ToolResult { text, is_error: false, .. } if text == "logged result")
                    );
                }
                let mut carry = crate::compaction::Carry::default();
                let mut live = Vec::new();
                let mut had = BTreeMap::new();
                for entry in &lines {
                    let event = Event::from_envelope(entry).unwrap().unwrap();
                    render(
                        &mut live,
                        &event,
                        entry.action_id.as_ref(),
                        "fake/model-1",
                        &mut had,
                        &mut carry,
                        None,
                    );
                }
                // Only an extension end is written live inside a batch;
                // model notices wait until its results have been written.
                if extension || !batch {
                    assert_eq!(live, rebuilt);
                }
                assert!(carry.jobs.is_empty());
                assert_eq!(
                    carry.owned("j_owned"),
                    extension,
                    "ownership survives the end"
                );
                // A still-outstanding batch holds no private notice either.
                if batch {
                    lines.pop();
                    let (_, _, held, _) = super::rebuild_and_sent(
                        &lines,
                        "fake/model-1",
                        &std::collections::HashSet::from([ActionId("a_1".into())]),
                        crate::compaction::Carry::default(),
                    )
                    .unwrap();
                    assert_eq!(held.is_empty(), extension);
                }
            }
        }
    }
}

#[test]
fn extension_ownership_survives_compaction_and_seeded_rebuilds() {
    let started = Event::JobStarted(contract::events::JobStarted {
        job_id: JobId("j_owned".into()),
        tool: None,
        extension: Some("test/scan".into()),
        description: "scan".into(),
        output_path: "/child/events.jsonl".into(),

        pgid: None,
        start_time: None,
        kind: None,
    });
    let starts = vec![line("job_started", &started, None)];
    let (_, _, _, seed) = super::rebuild_and_sent(
        &starts,
        "fake/model-1",
        &Default::default(),
        Default::default(),
    )
    .unwrap();
    assert!(seed.owned("j_owned"));
    let ends = vec![
        line(
            "delegate_finished",
            &finished("j_owned", "PRIVATE SENTINEL", None),
            None,
        ),
        line("job_completed", &completed("j_owned"), None),
    ];
    let (rebuilt, _, held, carry) =
        super::rebuild_and_sent(&ends, "fake/model-1", &Default::default(), seed).unwrap();
    assert!(rebuilt.is_empty());
    assert!(held.is_empty());
    assert!(carry.owned("j_owned"));
    let mut lines = starts;
    lines.push(line("compaction_completed", &compaction_over(true), None));
    let before = super::rebuild(&lines, "fake/model-1").unwrap();
    lines.extend(ends);
    assert_eq!(super::rebuild(&lines, "fake/model-1").unwrap(), before);
}

#[test]
fn a_delegate_finish_then_its_end_renders_two_messages_in_log_order() {
    let jobs = Event::TurnStarted(contract::events::TurnStarted {
        input: vec![contract::events::InputItem::Jobs {
            job_ids: vec![JobId("j_1".into())],
        }],
    });
    let lines = vec![
        line("turn_started", &jobs, None),
        line(
            "delegate_finished",
            &finished("j_1", "Done.", Some(ask_about("j_1"))),
            None,
        ),
        line("job_completed", &completed("j_1"), None),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 2);
    let first = user_text(&rebuilt[0]);
    assert!(first.contains("Fiber: delegate j_1 finished. Its final message:"));
    assert!(first.contains("Done."));
    assert!(first.contains("j_1 header: What should j_1 do?"));
    assert_eq!(
        user_text(&rebuilt[1]),
        "Fiber: background job j_1 ended: completed."
    );
    // Live renders the same bytes.
    let mut live = Vec::new();
    for (event, action) in [
        (jobs, None),
        (finished("j_1", "Done.", Some(ask_about("j_1"))), None),
        (completed("j_1"), None),
    ] {
        render(
            &mut live,
            &event,
            action.as_ref(),
            "fake/model-1",
            &mut BTreeMap::new(),
            &mut crate::compaction::Carry::default(),
            None,
        );
    }
    assert_eq!(live, rebuilt);
}

#[test]
fn a_delegate_wake_flushes_a_batch_that_never_completes() {
    // No result ever comes for the call: its fixed result still precedes
    // the wake, as the live loop sends it.
    let lines = vec![
        line("tool_call_requested", &call("a"), Some("a_1")),
        line("delegate_finished", &finished("j_1", "Done.", None), None),
        line("job_completed", &completed("j_1"), None),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(shape(&rebuilt), ["call a_1", "result a_1", "user", "user"]);
    assert!(matches!(
        &rebuilt[1],
        Input::ToolResult { text, is_error: true, .. } if text.contains("never ran")
    ));
    assert!(user_text(&rebuilt[2]).contains("Done."));
}

#[test]
fn a_delegate_wake_logged_inside_a_batch_renders_after_its_last_result() {
    let lines = vec![
        line("tool_call_requested", &call("a"), Some("a_1")),
        line("delegate_finished", &finished("j_1", "Done.", None), None),
        line("job_completed", &completed("j_1"), None),
        line("tool_call_completed", &result("one"), Some("a_1")),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(shape(&rebuilt), ["call a_1", "result a_1", "user", "user"]);
    assert!(user_text(&rebuilt[2]).contains("Done."));
    assert!(user_text(&rebuilt[3]).contains("j_1 ended: completed."));
}

#[test]
fn a_delegate_finish_under_an_action_renders_nothing() {
    let jobs = Event::TurnStarted(contract::events::TurnStarted {
        input: vec![contract::events::InputItem::Jobs {
            job_ids: vec![JobId("j_2".into())],
        }],
    });
    let lines = vec![
        line("turn_started", &jobs, None),
        line(
            "delegate_finished",
            &finished("j_1", "Done.", None),
            Some("a_1"),
        ),
        line("job_completed", &orphaned("j_2"), None),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    // The `jobs` item and the record under an action render nothing.
    assert_eq!(rebuilt.len(), 1);
    assert!(user_text(&rebuilt[0]).contains("j_2"));
}

#[test]
fn a_job_record_under_an_action_does_not_flush_its_call() {
    // A `wait` record continues its call's batch: the call's result, not a
    // fixed one, follows it.
    let requested = Event::ToolCallRequested(ToolCallRequested {
        name: "jobs".into(),
        arguments: json!({"action": "wait"}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    });
    let completed = Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status: contract::events::CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: vec![contract::shapes::ContentPart::Text {
            text: "Job j_1 failed.\n".into(),
        }],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: None,
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    });
    let lines = vec![
        line("tool_call_requested", &requested, Some("a_1")),
        line("job_completed", &orphaned("j_1"), Some("a_1")),
        line("tool_call_completed", &completed, Some("a_1")),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 2);
    assert!(matches!(
        &rebuilt[1],
        Input::ToolResult { text, is_error: false, .. } if text == "Job j_1 failed.\n"
    ));
}

fn call(name: &str) -> Event {
    Event::ToolCallRequested(ToolCallRequested {
        name: name.into(),
        arguments: json!({}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    })
}

fn result(text: &str) -> Event {
    Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status: contract::events::CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: vec![contract::shapes::ContentPart::Text { text: text.into() }],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: None,
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    })
}

/// The kinds of input `conversation` holds, with each result's action.
fn shape(conversation: &[Input]) -> Vec<String> {
    conversation
        .iter()
        .map(|input| match input {
            Input::User { .. } => "user".to_owned(),
            Input::ToolCall { action_id, .. } => format!("call {}", action_id.0),
            Input::ToolResult { action_id, .. } => format!("result {}", action_id.0),
            Input::ToolSearchResult { action_id, .. } => format!("search result {}", action_id.0),
            Input::Assistant { .. } => "assistant".to_owned(),
            Input::Reasoning { .. } => "reasoning".to_owned(),
        })
        .collect()
}

#[test]
fn a_notice_logged_inside_a_batch_renders_after_its_last_result() {
    // A resume finishing a suspended turn logs its orphan notice before
    // the open batch's results: the notice renders after them.
    let lines = vec![
        line("tool_call_requested", &call("a"), Some("a_1")),
        line("tool_call_requested", &call("b"), Some("a_2")),
        line("job_completed", &orphaned("j_1"), None),
        line("tool_call_completed", &result("one"), Some("a_1")),
        line("tool_call_completed", &result("two"), Some("a_2")),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(
        shape(&rebuilt),
        ["call a_1", "call a_2", "result a_1", "result a_2", "user"]
    );
    assert!(user_text(&rebuilt[4]).contains("j_1"));
}

#[test]
fn a_notice_behind_an_open_batch_renders_at_the_end() {
    // Rebuilt on resume with the batch still open: no fixed result, and the
    // notice waits behind the call.
    let lines = vec![
        line("tool_call_requested", &call("a"), Some("a_1")),
        line("job_completed", &orphaned("j_1"), None),
    ];
    // `rebuild` has no turn to finish: a notice still held at the end of
    // the log ends the conversation. A result logged before its call
    // leaves the call outstanding to the end.
    let mut misordered = vec![line("tool_call_completed", &result("one"), Some("a_1"))];
    misordered.extend(lines.clone());
    assert_eq!(
        shape(&super::rebuild(&misordered, "fake/model-1").unwrap()),
        ["result a_1", "call a_1", "user"]
    );
    let open = std::collections::HashSet::from([ActionId("a_1".into())]);
    let (rebuilt, _, held, _) = super::rebuild_and_sent(
        &lines,
        "fake/model-1",
        &open,
        crate::compaction::Carry::default(),
    )
    .unwrap();
    // Held apart for the finishing turn to release after the results.
    assert_eq!(shape(&rebuilt), ["call a_1"]);
    assert_eq!(shape(&held), ["user"]);
}

fn image_result() -> Event {
    Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status: contract::events::CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: vec![
            contract::shapes::ContentPart::Text {
                text: "Image: 8x4 image/png.\n".into(),
            },
            contract::shapes::ContentPart::Image {
                path: "artifacts/i_1.png".into(),
                mime_type: "image/png".into(),
                width: 8,
                height: 4,
            },
        ],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: None,
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    })
}

fn expected_image_result() -> Input {
    Input::ToolResult {
        pdfs: Vec::new(),
        action_id: ActionId("a_1".into()),
        text: "Image: 8x4 image/png.\n".into(),
        is_error: false,
        images: vec![contract::provider::ImageRef {
            path: "artifacts/i_1.png".into(),
            mime_type: "image/png".into(),
            width: 8,
            height: 4,
        }],
    }
}

#[test]
fn an_image_part_becomes_an_image_ref_on_the_result() {
    let lines = vec![
        line("tool_call_requested", &call("read"), Some("a_1")),
        line("tool_call_completed", &image_result(), Some("a_1")),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 2);
    assert_eq!(rebuilt[1], expected_image_result());
}

#[test]
fn the_free_renderer_carries_image_refs_too() {
    let mut out = Vec::new();
    render(
        &mut out,
        &image_result(),
        Some(&ActionId("a_1".into())),
        "fake/model-1",
        &mut BTreeMap::new(),
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(out, vec![expected_image_result()]);
}

fn pdf_result() -> Event {
    Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status: contract::events::CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: vec![
            contract::shapes::ContentPart::Text {
                text: "PDF: 2 pages.\n".into(),
            },
            contract::shapes::ContentPart::Pdf(
                contract::shapes::PdfPart::new(
                    "artifacts/p_3f2a9c0d1e4b5a67.pdf".into(),
                    2,
                    Some(vec![
                        contract::shapes::ImagePart {
                            path: "artifacts/i_0a1b2c3d4e5f6071.png".into(),
                            mime_type: "image/png".into(),
                            width: 1545,
                            height: 2000,
                        },
                        contract::shapes::ImagePart {
                            path: "artifacts/i_8090a0b0c0d0e0f0.png".into(),
                            mime_type: "image/png".into(),
                            width: 1545,
                            height: 2000,
                        },
                    ]),
                )
                .unwrap(),
            ),
        ],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: None,
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    })
}

fn expected_pdf_result() -> Input {
    Input::ToolResult {
        action_id: ActionId("a_1".into()),
        text: "PDF: 2 pages.\n".into(),
        is_error: false,
        images: Vec::new(),
        pdfs: vec![contract::provider::PdfRef {
            path: "artifacts/p_3f2a9c0d1e4b5a67.pdf".into(),
            page_count: 2,
            pages: Some(vec![
                contract::provider::ImageRef {
                    path: "artifacts/i_0a1b2c3d4e5f6071.png".into(),
                    mime_type: "image/png".into(),
                    width: 1545,
                    height: 2000,
                },
                contract::provider::ImageRef {
                    path: "artifacts/i_8090a0b0c0d0e0f0.png".into(),
                    mime_type: "image/png".into(),
                    width: 1545,
                    height: 2000,
                },
            ]),
        }],
    }
}

#[test]
fn a_pdf_part_becomes_a_pdf_ref_on_the_result() {
    let lines = vec![
        line("tool_call_requested", &call("read"), Some("a_1")),
        line("tool_call_completed", &pdf_result(), Some("a_1")),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 2);
    assert_eq!(rebuilt[1], expected_pdf_result());
}

#[test]
fn a_pdf_part_without_pages_becomes_a_pdf_ref_without_pages() {
    let Event::ToolCallCompleted(mut done) = pdf_result() else {
        panic!("not a result");
    };
    done.content = vec![
        contract::shapes::ContentPart::Text {
            text: "PDF: 2 pages.\n".into(),
        },
        contract::shapes::ContentPart::Pdf(
            contract::shapes::PdfPart::new("artifacts/p_3f2a9c0d1e4b5a67.pdf".into(), 2, None)
                .unwrap(),
        ),
    ];
    let completed = Event::ToolCallCompleted(done);
    let lines = vec![
        line("tool_call_requested", &call("read"), Some("a_1")),
        line("tool_call_completed", &completed, Some("a_1")),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    let Input::ToolResult { text, pdfs, .. } = &rebuilt[1] else {
        panic!("{rebuilt:?}");
    };
    // The text excludes the part, as it does an image part.
    assert_eq!(text, "PDF: 2 pages.\n");
    assert_eq!(
        pdfs,
        &vec![contract::provider::PdfRef {
            path: "artifacts/p_3f2a9c0d1e4b5a67.pdf".into(),
            page_count: 2,
            pages: None,
        }]
    );
}

#[test]
fn a_fixed_result_for_a_call_that_never_completed_holds_no_image() {
    let lines = vec![line("tool_call_requested", &call("read"), Some("a_1"))];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert!(matches!(
        &rebuilt[1],
        Input::ToolResult { images, is_error: true, .. } if images.is_empty()
    ));
}

#[test]
fn rebuild_stamps_a_tool_call_with_the_model_in_force() {
    // The push path: a call the log completes.
    let lines = vec![
        line("tool_call_requested", &call("read"), Some("a_1")),
        line("tool_call_completed", &result("hello"), Some("a_1")),
    ];
    let rebuilt = super::rebuild(&lines, "p/m").unwrap();
    let Input::ToolCall {
        model, call: made, ..
    } = &rebuilt[0]
    else {
        panic!("{rebuilt:?}");
    };
    assert_eq!(model, "p/m");
    assert_eq!(made.name, "read");
    // The crash-open path: a call with no result gets its fixed result,
    // and the call still carries the model.
    let open = vec![line("tool_call_requested", &call("read"), Some("a_1"))];
    let rebuilt = super::rebuild(&open, "p/m").unwrap();
    let Input::ToolCall { model, .. } = &rebuilt[0] else {
        panic!("{rebuilt:?}");
    };
    assert_eq!(model, "p/m");
    // The live path renders the same model.
    let mut live = Vec::new();
    render(
        &mut live,
        &call("read"),
        Some(&ActionId("a_1".into())),
        "p/m",
        &mut BTreeMap::new(),
        &mut crate::compaction::Carry::default(),
        None,
    );
    let Input::ToolCall { model, .. } = &live[0] else {
        panic!("{live:?}");
    };
    assert_eq!(model, "p/m");
}

// The resume window (`docs/events.md`, "Resume"; `docs/compaction.md`,
// "Resume"): one pass folds the session-wide facts and finds the window, and
// the window's rebuild equals the whole log's.

mod window {
    use std::collections::{BTreeMap, HashSet};
    use std::path::PathBuf;

    use contract::events::{
        AskStep, CacheLifetime, CompactionCompleted, CompactionStarted, CompactionTrigger,
        DecidedBy, Decision, Empty, Environment, Event, EventKind, FiberExited, FiberStarted,
        Grant, InputItem, JobCompleted, JobStarted, Note, OpeningMessage, Outcome,
        PermissionRequested, PermissionResolved, PreambleBuilt, PreambleReason, ReasoningCompleted,
        ReviewerRef, RuleScope, SessionStarted, StandingRule, TextCompleted, TurnStarted,
        UsageRecorded, Variables, VariablesSource,
    };
    use contract::provider::Input;
    use contract::shapes::{ContentPart, DeclaredEffects, Effect, Origin, Sender, Tokens, Usage};
    use contract::{ActionId, Envelope, ErrorCode, GenerationId, JobId, RequestId, SessionId};

    use serde_json::json;

    use crate::compaction::Carry;
    use crate::conversation::rebuild_and_sent;
    use crate::resume::{Resumed, resumed, suspended};
    use crate::reviewer::{PendingAsks, render_reviewed};

    const MODEL: &str = "fake/model-1";

    /// A session log in a temporary directory, written through the log so
    /// every line has its `seq`.
    struct Session {
        root: fakes::TempDir,
        log: log::Log,
    }

    impl Session {
        fn new() -> Self {
            let root = fakes::TempDir::new("fiber-window");
            let log = log::Log::create(
                root.path(),
                SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
                fakes::clock::FakeClock::new(),
            )
            .unwrap();
            let session = Self { root, log };
            session.write(
                &Event::SessionStarted(SessionStarted {
                    parent: None,
                    forked_from: None,
                    rewind: None,
                    worktree: None,
                    supervised: false,
                    ..SessionStarted::new(
                        "/w".into(),
                        Variables {
                            path: String::new(),
                            names: Vec::new(),
                            source: VariablesSource::Inherited,
                        },
                    )
                }),
                None,
                None,
            );
            session
        }

        fn dir(&self) -> PathBuf {
            self.log.dir().to_path_buf()
        }

        /// Appends `event` under `turn` and `action`; returns its `seq`.
        fn write(&self, event: &Event, turn: Option<&str>, action: Option<&str>) -> u64 {
            self.log
                .append(
                    event,
                    turn.map(|turn| contract::TurnId(turn.into())),
                    action.map(|action| ActionId(action.into())),
                )
                .unwrap()
                .seq
                .unwrap()
                .0
        }

        /// Appends a raw line past the writer.
        fn raw(&self, line: &str) {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(self.dir().join("events.jsonl"))
                .unwrap();
            writeln!(file, "{line}").unwrap();
        }

        fn lines(&self) -> Vec<Envelope> {
            log::read(&self.dir()).unwrap()
        }
    }

    fn turn(text: &str) -> Event {
        Event::TurnStarted(TurnStarted {
            input: vec![InputItem::Message {
                content: vec![ContentPart::Text { text: text.into() }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: None,
                },
                git: None,
                changed_by: None,
            }],
        })
    }

    fn reply() -> Event {
        Event::AssistantMessageStarted(Empty {})
    }

    fn text(text: &str) -> Event {
        Event::TextCompleted(TextCompleted {
            text: text.into(),
            provider_item: None,
        })
    }

    fn opening(session_log: &str) -> Event {
        Event::OpeningMessage(OpeningMessage {
            global_instructions_omitted: false,
            environment: Environment {
                date: "2023-11-14".into(),
                os: "test-os".into(),
                arch: "test-arch".into(),
                shell: "/bin/sh".into(),
                workspace: "/w".into(),
                git: None,
                session_log: session_log.into(),
            },
            instruction_files: Vec::new(),
            extension_sections: Vec::new(),
            skills: Vec::new(),
            added_directories: Vec::new(),
        })
    }

    fn compaction_started() -> Event {
        Event::CompactionStarted(CompactionStarted {
            trigger: CompactionTrigger::Auto,
        })
    }

    fn compaction_done(outcome: Outcome, note: &str) -> Event {
        Event::CompactionCompleted(CompactionCompleted {
            outcome,
            error: None,
            note: (outcome == Outcome::Completed).then(|| Note::Actions {
                note: vec![ActionId(note.into())],
            }),
            tokens_before: 1000,
            instructions: None,
        })
    }

    /// One compaction in `turn`: its window, the note under `note`, and its
    /// end with `outcome`.
    fn compaction(session: &Session, turn: &str, note: &str, outcome: Outcome) {
        session.write(&compaction_started(), Some(turn), None);
        session.write(&reply(), Some(turn), Some(note));
        session.write(&text(note), Some(turn), Some(note));
        session.write(&compaction_done(outcome, note), Some(turn), None);
    }

    fn job_started(id: &str) -> Event {
        Event::JobStarted(JobStarted {
            job_id: JobId(id.into()),
            tool: None,
            extension: None,
            description: format!("job {id}"),
            output_path: format!("artifacts/{id}"),

            pgid: None,
            start_time: None,
            kind: None,
        })
    }

    fn job_completed(id: &str) -> Event {
        Event::JobCompleted(JobCompleted {
            job_id: JobId(id.into()),
            status: Outcome::Completed,
            error: None,
            process: None,
            output_tail: None,

            notice: None,
            changed_by: None,
            protected_paths: None,
        })
    }

    fn call() -> Event {
        Event::ToolCallRequested(contract::events::ToolCallRequested {
            name: "read".into(),
            arguments: serde_json::json!({"path": "a"}),
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        })
    }

    fn result(artifact: Option<&str>) -> Event {
        Event::ToolCallCompleted(contract::events::ToolCallCompleted {
            status: contract::events::CallStatus::Completed,
            reason: None,
            error: None,
            process: None,
            content: vec![ContentPart::Text { text: "ok".into() }],
            details: None,
            artifact: artifact.map(str::to_owned),
            kept: None,
            changes: None,
            control: None,
            changed_by: None,
            protected_paths: None,
            provider_item: None,
            hosts_surfaced: Vec::new(),
            loaded: None,
        })
    }

    fn request(id: &str) -> Event {
        Event::PermissionRequested(PermissionRequested {
            always_reviewed: false,
            request_id: RequestId(id.into()),
            declared: DeclaredEffects {
                effects: vec![Effect::Executes],
                reversible: true,
                paths: None,
                confined: false,
            },
            step: AskStep::StandingAsk {
                standing_rule: StandingRule {
                    scope: RuleScope::Project,
                    prefix: "run".into(),
                },
            },
            arguments: None,
            changed_by: None,
        })
    }

    fn resolved(decided_by: DecidedBy, grant: Option<&str>, reviewer: bool) -> Event {
        Event::PermissionResolved(PermissionResolved {
            call: None,
            request_id: None,
            decision: if grant.is_some() {
                Decision::Allow
            } else {
                Decision::Deny
            },
            decided_by,
            reason: None,
            feedback: None,
            grant: grant.map(|prefix| Grant {
                tool: "shell".into(),
                prefix: prefix.into(),
            }),
            rule: None,
            reviewer: reviewer.then(|| ReviewerRef {
                model: MODEL.into(),
                stage: 1,
            }),
            error: None,
            hosts: None,
        })
    }

    fn usage(id: &str, model: &str) -> Event {
        Event::UsageRecorded(UsageRecorded {
            generation_id: GenerationId(id.into()),
            model: model.into(),
            tokens: Tokens {
                input: 10,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 3,
            },
            web_searches: None,
            cost: Some(1.0),
            subscription: None,
            extension: None,
            origin_session_id: None,
            reviewer: None,
            warming: None,
            input_bytes: 1,
            input_media: None,
        })
    }

    fn fiber_started() -> Event {
        Event::FiberStarted(FiberStarted {
            version: "0.0.0".into(),
            resumed: true,
            gone: Vec::new(),
        })
    }

    fn fiber_exited(suspended_on: Option<&str>) -> Event {
        Event::FiberExited(FiberExited {
            exit_code: 0,
            usage: Usage {
                tokens: Tokens {
                    input: 0,
                    cache_read: 0,
                    cache_write: BTreeMap::new(),
                    output: 0,
                },
                cost: Some(0.0),
                subscription_cost: 0.0,
            },
            final_message: None,
            error: None,
            suspended_on: suspended_on.map(|id| RequestId(id.into())),
            questions: None,
        })
    }

    fn nudged() -> Event {
        Event::ContextNudged(contract::events::ContextNudged {
            tokens: 900,
            trigger_at: 1000,
        })
    }

    /// The first context: an opening message, a job still running, one
    /// ended, one that ends in a later context; a turn with a call whose
    /// result has an artifact; a grant, a reviewer block and two refusals
    /// that are not blocks; usage; and a nudge. Every fact the pass folds
    /// is set before any later window.
    fn first_context(session: &Session) {
        session.write(&opening("old-log"), Some("t_1"), None);
        session.write(&job_started("j_run"), None, None);
        session.write(&job_started("j_done"), None, None);
        session.write(&job_completed("j_done"), None, None);
        session.write(&job_started("j_late"), None, None);
        session.write(&turn("one"), Some("t_1"), None);
        session.write(&reply(), Some("t_1"), Some("a_0"));
        session.write(&call(), Some("t_1"), Some("a_1"));
        session.write(
            &resolved(DecidedBy::Person, Some("cargo"), false),
            Some("t_1"),
            Some("a_1"),
        );
        session.write(
            &resolved(DecidedBy::Reviewer, None, true),
            Some("t_1"),
            Some("a_1"),
        );
        session.write(
            &resolved(DecidedBy::Reviewer, None, false),
            Some("t_1"),
            Some("a_1"),
        );
        session.write(
            &resolved(DecidedBy::StandingRule, None, true),
            Some("t_1"),
            Some("a_1"),
        );
        session.write(&result(Some("artifacts/a_1")), Some("t_1"), Some("a_1"));
        session.write(&usage("g_1", "fake/first"), Some("t_1"), Some("a_0"));
        session.write(&nudged(), Some("t_1"), None);
        session.write(&reply(), Some("t_1"), Some("a_2"));
        session.write(&text("answer"), Some("t_1"), Some("a_2"));
        session.write(&usage("g_2", "fake/second"), Some("t_1"), Some("a_2"));
    }

    /// What the whole log rebuilds, and what `resumed`'s window rebuilds,
    /// asserted equal; returns the pass.
    fn same_as_whole(session: &Session) -> Resumed {
        let folded = resumed(&session.dir()).unwrap();
        let all = session.lines();
        assert_eq!(folded.end, u64::try_from(all.len()).unwrap());
        let start = usize::try_from(folded.window.1).unwrap();
        let window = &all[start..];

        let whole_halt = suspended(&all).unwrap();
        let window_halt = suspended(window).unwrap();
        let halt = |halted: &Option<crate::resume::Suspended>| {
            halted.as_ref().map(|halted| {
                (
                    halted.turn.clone(),
                    halted.action.clone(),
                    halted.batch.clone(),
                    halted.pending.request_id().clone(),
                )
            })
        };
        assert_eq!(halt(&window_halt), halt(&whole_halt));
        let open: HashSet<ActionId> = whole_halt
            .map(|halted| halted.batch.into_iter().map(|(id, _)| id).collect())
            .unwrap_or_default();

        let whole = super::super::rebuild_and_sent(&all, MODEL, &open, Carry::default()).unwrap();
        let rebuilt =
            super::super::rebuild_and_sent(window, MODEL, &open, folded.seed.clone()).unwrap();
        assert_eq!(rebuilt, whole);

        // The session-wide folds equal today's fold over the whole log.
        let mut reviewed = Vec::new();
        for line in &all {
            if let Some(event) = Event::from_envelope(line).unwrap() {
                render_reviewed(
                    &mut reviewed,
                    &event,
                    line.action_id.as_ref(),
                    line.seq,
                    &mut PendingAsks::default(),
                );
            }
        }
        assert_eq!(folded.reviewed, reviewed);
        folded
    }

    fn preamble(system_prompt: &str, reason: PreambleReason) -> Event {
        Event::PreambleBuilt(PreambleBuilt {
            built_in_off: false,
            script_only: Vec::new(),
            reason,
            model: MODEL.into(),
            context_window: 200_000,
            trigger_at: None,
            budget: None,
            thinking: Some("high".into()),
            tool_choice: "auto".into(),
            cache_lifetime: CacheLifetime::OneHour,
            credential: Some("work".into()),
            system_prompt: system_prompt.into(),
            tools: Vec::new(),
            replaced: Vec::new(),
        })
    }

    fn signed_reasoning() -> Event {
        Event::ReasoningCompleted(ReasoningCompleted {
            text: "private thought".into(),
            provider_item: Some(json!({
                "type": "thinking",
                "thinking": "private thought",
                "signature": "opaque"
            })),
        })
    }

    /// Replays the window selected by compaction, whose seed owns the
    /// preamble built before its first `turn_started` line.
    fn compaction_seeded_conversation(next_system_prompt: &str) -> Vec<Input> {
        let session = Session::new();
        session.write(&preamble("system A", PreambleReason::Start), None, None);
        let start = session.write(&turn("compact"), Some("t_compact"), None);
        compaction(&session, "t_compact", "a_note", Outcome::Completed);
        session.write(&reply(), Some("t_compact"), Some("a_reasoning"));
        session.write(&signed_reasoning(), Some("t_compact"), Some("a_reasoning"));
        session.write(
            &text("assistant words"),
            Some("t_compact"),
            Some("a_reasoning"),
        );
        session.write(
            &preamble(next_system_prompt, PreambleReason::Resume),
            None,
            None,
        );

        let folded = resumed(&session.dir()).unwrap();
        assert_eq!(folded.window, (0, start));
        let lines = session.lines();
        let window_start = usize::try_from(folded.window.1).unwrap();
        assert_eq!(lines[window_start].kind(), EventKind::TurnStarted);
        assert!(
            lines[..window_start]
                .iter()
                .any(|line| line.kind() == EventKind::PreambleBuilt)
        );

        rebuild_and_sent(&lines[window_start..], MODEL, &HashSet::new(), folded.seed)
            .unwrap()
            .0
    }

    #[test]
    fn a_compaction_seed_drops_reasoning_when_the_next_preamble_changes() {
        let conversation = compaction_seeded_conversation("system B");

        assert!(
            conversation
                .iter()
                .all(|input| !matches!(input, Input::Reasoning { .. })),
            "{conversation:?}"
        );
        assert!(conversation.iter().any(
            |input| matches!(input, Input::Assistant { text, .. } if text == "assistant words")
        ));
    }

    #[test]
    fn a_compaction_seed_keeps_reasoning_when_the_next_preamble_is_identical() {
        let conversation = compaction_seeded_conversation("system A");
        let expected = json!({
            "type": "thinking",
            "thinking": "private thought",
            "signature": "opaque"
        });

        assert!(
            conversation.iter().any(|input| matches!(
                input,
                Input::Reasoning {
                    model,
                    text,
                    provider_item: Some(provider_item)
                } if model == MODEL && text == "private thought" && provider_item == &expected
            )),
            "{conversation:?}"
        );
    }

    #[test]
    fn with_no_compaction_the_window_is_the_whole_log() {
        let session = Session::new();
        first_context(&session);
        session.write(&job_completed("j_late"), None, None);

        let folded = same_as_whole(&session);

        assert_eq!(folded.window, (0, 0));
        assert_eq!(folded.session, "s_77ceec1a9c3f6d4a");
        assert_eq!(folded.workspace, "/w");
        // A `usage_recorded` names the call's model, not the session's.
        assert_eq!(folded.model, None);
    }

    #[test]
    fn the_window_starts_at_the_completed_compactions_turn() {
        let session = Session::new();
        first_context(&session);
        let start = session.write(&turn("two"), Some("t_2"), None);
        // A call requested before the window and completed in it, and a
        // job started before it and ended in it.
        session.write(&job_completed("j_late"), None, None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);
        session.write(&turn("three"), Some("t_3"), None);
        session.write(&reply(), Some("t_3"), Some("a_3"));
        session.write(&text("after"), Some("t_3"), Some("a_3"));

        let folded = same_as_whole(&session);

        assert_eq!(folded.window, (0, start));
        // The jobs running at the window start, and the path before it.
        assert_eq!(
            folded.seed.jobs,
            [
                ("j_run".to_owned(), "job j_run".to_owned()),
                ("j_late".to_owned(), "job j_late".to_owned()),
            ]
        );
        assert_eq!(folded.seed.session_log, "old-log");
        // The session-wide facts from before the window are kept.
        assert_eq!(
            folded.grants,
            [Grant {
                tool: "shell".into(),
                prefix: "cargo".into(),
            }]
        );
        // Both reviewer-decided denies count, as they did live: the one
        // with no `reviewer` object is a reviewer failure from before the
        // log named its stage, and failures always counted.
        assert_eq!(folded.session_blocks, 2);
        assert_eq!(folded.ledger.usage().tokens.input, 20);
        // A `usage_recorded` names the call's model, not the session's.
        assert_eq!(folded.model, None);
        // Only the job never ended is orphaned.
        let orphans: Vec<&str> = folded
            .orphans
            .iter()
            .map(|job| job.job_id.0.as_str())
            .collect();
        assert_eq!(orphans, ["j_run"]);
        assert!(folded.orphans.iter().all(|job| {
            job.status == Outcome::Failed
                && job.error.as_ref().map(|error| &error.code) == Some(&ErrorCode::Orphaned)
        }));
    }

    #[test]
    fn a_call_requested_before_the_window_and_completed_in_it_rebuilds_the_same() {
        let session = Session::new();
        first_context(&session);
        session.write(&reply(), Some("t_1"), Some("a_8"));
        session.write(&call(), Some("t_1"), Some("a_9"));
        let start = session.write(&turn("two"), Some("t_2"), None);
        session.write(&result(Some("artifacts/a_9")), Some("t_2"), Some("a_9"));
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);

        assert_eq!(same_as_whole(&session).window, (0, start));
    }

    #[test]
    fn a_failed_compaction_after_a_completed_one_keeps_the_completed_window() {
        let session = Session::new();
        first_context(&session);
        let start = session.write(&turn("two"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);
        session.write(&turn("three"), Some("t_3"), None);
        compaction(&session, "t_3", "a_note2", Outcome::Failed);
        // A compaction that never completed changes nothing either.
        session.write(&turn("four"), Some("t_4"), None);
        session.write(&compaction_started(), Some("t_4"), None);
        session.write(&reply(), Some("t_4"), Some("a_note3"));

        assert_eq!(same_as_whole(&session).window, (0, start));
    }

    #[test]
    fn only_a_failed_compaction_leaves_the_whole_log() {
        let session = Session::new();
        first_context(&session);
        session.write(&turn("two"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note", Outcome::Failed);

        assert_eq!(same_as_whole(&session).window, (0, 0));
    }

    #[test]
    fn the_latest_of_two_completed_compactions_starts_the_window() {
        let session = Session::new();
        first_context(&session);
        session.write(&turn("two"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("mid-log"), Some("t_2"), None);
        session.write(&job_started("j_mid"), None, None);
        let start = session.write(&turn("three"), Some("t_3"), None);
        compaction(&session, "t_3", "a_note2", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_3"), None);

        let folded = same_as_whole(&session);

        assert_eq!(folded.window, (0, start));
        assert_eq!(folded.seed.session_log, "mid-log");
        assert_eq!(folded.seed.jobs.len(), 3);
    }

    #[test]
    fn a_second_compaction_in_the_same_turn_starts_at_that_turn() {
        let session = Session::new();
        first_context(&session);
        let start = session.write(&turn("two"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("mid-log"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note2", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);

        assert_eq!(same_as_whole(&session).window, (0, start));
    }

    #[test]
    fn the_latest_turn_started_of_the_compactions_turn_wins() {
        let session = Session::new();
        first_context(&session);
        session.write(&turn("two"), Some("t_2"), None);
        session.write(&turn("three"), Some("t_3"), None);
        let start = session.write(&turn("two again"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);

        assert_eq!(same_as_whole(&session).window, (0, start));
    }

    #[test]
    fn an_earlier_turn_named_by_the_compaction_still_starts_the_window() {
        // Not the latest `turn_started`: the one whose turn the compaction names.
        let session = Session::new();
        first_context(&session);
        let start = session.write(&turn("two"), Some("t_2"), None);
        session.write(&turn("three"), Some("t_3"), None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);

        assert_eq!(same_as_whole(&session).window, (0, start));
    }

    #[test]
    fn a_completed_compaction_with_no_turn_started_reads_the_whole_log() {
        let session = Session::new();
        first_context(&session);
        compaction(&session, "t_x", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_x"), None);

        let folded = same_as_whole(&session);

        assert_eq!(folded.window, (0, 0));
        assert_eq!(folded.seed, Carry::default());
    }

    #[test]
    fn a_compaction_turn_finished_in_a_later_process_starts_at_its_turn() {
        let session = Session::new();
        first_context(&session);
        let start = session.write(&turn("two"), Some("t_2"), None);
        session.write(&reply(), Some("t_2"), Some("a_5"));
        session.write(&call(), Some("t_2"), Some("a_6"));
        session.write(&request("r_1"), Some("t_2"), Some("a_6"));
        session.write(&fiber_exited(Some("r_1")), None, None);
        session.write(&fiber_started(), None, None);
        session.write(&request("r_1"), Some("t_2"), Some("a_6"));
        session.write(
            &resolved(DecidedBy::Person, Some("make"), false),
            Some("t_2"),
            Some("a_6"),
        );
        session.write(&result(None), Some("t_2"), Some("a_6"));
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);

        let folded = same_as_whole(&session);

        assert_eq!(folded.window, (0, start));
        assert_eq!(folded.grants.len(), 2);
    }

    #[test]
    fn a_turn_suspended_after_a_completed_compaction_suspends_the_same() {
        let session = Session::new();
        first_context(&session);
        session.write(&turn("two"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);
        session.write(&turn("three"), Some("t_3"), None);
        session.write(&reply(), Some("t_3"), Some("a_5"));
        session.write(&call(), Some("t_3"), Some("a_6"));
        session.write(&call(), Some("t_3"), Some("a_7"));
        session.write(&request("r_9"), Some("t_3"), Some("a_6"));
        session.write(&fiber_exited(Some("r_9")), None, None);

        same_as_whole(&session);
        assert!(suspended(&session.lines()).unwrap().is_some());
    }

    #[test]
    fn a_turn_suspended_in_its_own_compaction_turn_suspends_the_same() {
        let session = Session::new();
        first_context(&session);
        session.write(&turn("two"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);
        session.write(&opening("new-log"), Some("t_2"), None);
        session.write(&reply(), Some("t_2"), Some("a_5"));
        session.write(&call(), Some("t_2"), Some("a_6"));
        session.write(&request("r_9"), Some("t_2"), Some("a_6"));
        session.write(&fiber_exited(Some("r_9")), None, None);

        same_as_whole(&session);
        assert!(suspended(&session.lines()).unwrap().is_some());
    }

    #[test]
    fn a_log_ending_at_a_completed_compaction_keeps_the_old_path() {
        let session = Session::new();
        first_context(&session);
        session.write(&turn("two"), Some("t_2"), None);
        compaction(&session, "t_2", "a_note", Outcome::Completed);

        let folded = same_as_whole(&session);

        assert_eq!(folded.seed.session_log, "old-log");
    }

    #[test]
    fn a_job_started_twice_is_orphaned_at_most_once() {
        let session = Session::new();
        session.write(&job_started("j_1"), None, None);
        session.write(&job_started("j_1"), None, None);
        session.write(&job_started("j_2"), None, None);
        session.write(
            &Event::Rewound(contract::events::Rewound {
                new_session_id: SessionId::parse("s_549ae8b0f114acc4")
                    .expect("canonical session ID"),
                seq: contract::Seq(0),
                from_session_id: None,
                summary: None,
            }),
            None,
            None,
        );

        let folded = resumed(&session.dir()).unwrap();

        // A `rewound` settles no job: both jobs are still owed their
        // orphaned ends.
        let orphans: Vec<&str> = folded
            .orphans
            .iter()
            .map(|job| job.job_id.0.as_str())
            .collect();
        assert_eq!(orphans, ["j_1", "j_2"]);
    }

    /// A line whose envelope reads and whose payload does not.
    fn unreadable(kind: &str, seq: u64) -> String {
        format!(
            r#"{{"kind":"{kind}","session_id":"s_1","ts":1,"schema_version":{},"seq":{seq},"payload":{{"text":7}}}}"#,
            contract::SCHEMA_VERSION
        )
    }

    #[test]
    fn an_unreadable_payload_the_pass_does_not_use_is_never_parsed() {
        let session = Session::new();
        first_context(&session);
        let bad = session.lines().len();
        session.raw(&unreadable(
            "reasoning_completed",
            u64::try_from(bad).unwrap(),
        ));
        drop(session.log);
        let log = log::Log::open(
            session.root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap();
        let after = Session {
            root: session.root,
            log,
        };
        let start = after.write(&turn("two"), Some("t_2"), None);
        compaction(&after, "t_2", "a_note", Outcome::Completed);

        let folded = resumed(&after.dir()).unwrap();

        assert_eq!(folded.window, (0, start));
        assert!(start > u64::try_from(bad).unwrap());
    }

    #[test]
    fn an_unreadable_payload_the_pass_uses_fails_log_corrupt() {
        let session = Session::new();
        session.raw(&unreadable("turn_started", 1));

        let error = match resumed(&session.dir()) {
            Ok(_) => panic!("an unreadable turn_started resumes"),
            Err(error) => error,
        };
        assert_eq!(error.code(), ErrorCode::LogCorrupt);
    }

    #[test]
    fn a_line_that_is_not_an_envelope_fails_log_corrupt() {
        let session = Session::new();
        first_context(&session);
        session.raw("not an envelope");

        let error = match resumed(&session.dir()) {
            Ok(_) => panic!("a bad envelope resumes"),
            Err(error) => error,
        };
        assert_eq!(error.code(), ErrorCode::LogCorrupt);
    }

    #[test]
    fn a_log_with_no_session_started_fails_log_corrupt() {
        let root = fakes::TempDir::new("fiber-window");
        let log = log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap();
        log.append(&turn("one"), None, None).unwrap();

        let error = match resumed(log.dir()) {
            Ok(_) => panic!("a log with no session_started resumes"),
            Err(error) => error,
        };
        assert_eq!(error.code(), ErrorCode::LogCorrupt);
    }
}

#[test]
fn a_prompt_image_renders_on_the_user_message_and_the_carry() {
    let content = vec![
        contract::shapes::ContentPart::Text {
            text: "look".into(),
        },
        contract::shapes::ContentPart::Image {
            path: "artifacts/i_1.png".into(),
            mime_type: "image/png".into(),
            width: 1,
            height: 1,
        },
    ];
    let started = contract::events::Event::TurnStarted(contract::events::TurnStarted {
        input: vec![contract::events::InputItem::Message {
            content: content.clone(),
            sender: contract::shapes::Sender {
                origin: contract::shapes::Origin::Driver,
                command_id: None,
            },
            git: None,
            changed_by: None,
        }],
    });
    let mut conversation = Vec::new();
    let mut carry = crate::compaction::Carry::default();
    render(
        &mut conversation,
        &started,
        None,
        "fake/model-1",
        &mut BTreeMap::new(),
        &mut carry,
        None,
    );
    let expected = Input::User {
        text: "look".into(),
        images: vec![contract::provider::ImageRef {
            path: "artifacts/i_1.png".into(),
            mime_type: "image/png".into(),
            width: 1,
            height: 1,
        }],
    };
    assert_eq!(conversation, vec![expected.clone()]);
    assert_eq!(carry.input, vec![expected]);
}

#[test]
fn a_steered_image_renders_on_the_user_message_and_the_carry() {
    let content = vec![contract::shapes::ContentPart::Image {
        path: "artifacts/i_2.png".into(),
        mime_type: "image/png".into(),
        width: 2,
        height: 2,
    }];
    let steering = contract::events::Event::SteeringApplied(contract::events::SteeringApplied {
        content: content.clone(),
        sender: contract::shapes::Sender {
            origin: contract::shapes::Origin::Driver,
            command_id: None,
        },
        git: None,
        changed_by: None,
    });
    let mut conversation = Vec::new();
    let mut carry = crate::compaction::Carry::default();
    render(
        &mut conversation,
        &steering,
        None,
        "fake/model-1",
        &mut BTreeMap::new(),
        &mut carry,
        None,
    );
    let expected = Input::User {
        text: String::new(),
        images: vec![contract::provider::ImageRef {
            path: "artifacts/i_2.png".into(),
            mime_type: "image/png".into(),
            width: 2,
            height: 2,
        }],
    };
    assert_eq!(conversation, vec![expected.clone()]);
    assert_eq!(carry.input, vec![expected]);
}

#[test]
fn rebuild_stamps_each_side_of_a_switch_with_the_model_in_force() {
    use contract::events::{ModelChanged, ModelSettings, ReasoningCompleted, SwitchSource};
    let reasoning = |text: &str| {
        Event::ReasoningCompleted(ReasoningCompleted {
            text: text.into(),
            provider_item: None,
        })
    };
    let switched = |before: &str, after: &str| {
        Event::ModelChanged(ModelChanged {
            before: ModelSettings {
                model: before.into(),
                thinking: None,
                cache_lifetime: contract::events::CacheLifetime::OneHour,
                credential: Some("work".into()),
            },
            after: ModelSettings {
                model: after.into(),
                thinking: None,
                cache_lifetime: contract::events::CacheLifetime::OneHour,
                credential: Some("work".into()),
            },
            source: SwitchSource::Driver,
        })
    };
    let lines = vec![
        line("reasoning_completed", &reasoning("first"), Some("a_1")),
        line("model_changed", &switched("fake/old", "fake/new"), None),
        line("reasoning_completed", &reasoning("second"), Some("a_2")),
    ];
    // The rebuild starts from the first switch's `before`, not the passed model.
    let rebuilt = super::rebuild(&lines, "fake/ignored").unwrap();
    let models: Vec<&str> = rebuilt
        .iter()
        .filter_map(|input| match input {
            Input::Reasoning { model, .. } => Some(model.as_str()),
            Input::User { .. }
            | Input::Assistant { .. }
            | Input::ToolCall { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .collect();
    assert_eq!(models, vec!["fake/old", "fake/new"]);
}

#[test]
fn rebuild_without_a_switch_stamps_with_the_session_model() {
    use contract::events::ReasoningCompleted;
    let lines = vec![line(
        "reasoning_completed",
        &Event::ReasoningCompleted(ReasoningCompleted {
            text: "only".into(),
            provider_item: None,
        }),
        Some("a_1"),
    )];
    let rebuilt = super::rebuild(&lines, "fake/only").unwrap();
    assert!(matches!(
        &rebuilt[0],
        Input::Reasoning { model, .. } if model == "fake/only"
    ));
}

fn skilled_result(status: contract::events::CallStatus, name: &str, path: &str) -> Event {
    Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status,
        reason: None,
        error: None,
        process: None,
        content: vec![contract::shapes::ContentPart::Text { text: "ok".into() }],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: Some(contract::events::Control {
            compact: None,
            questions: None,
            skill: Some(contract::events::SkillLoad {
                name: name.into(),
                path: path.into(),
            }),
            name: None,
        }),
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    })
}

fn compaction_over(completed: bool) -> Event {
    Event::CompactionCompleted(contract::events::CompactionCompleted {
        outcome: if completed {
            Outcome::Completed
        } else {
            Outcome::Failed
        },
        error: None,
        note: None,
        tokens_before: 0,
        instructions: None,
    })
}

#[test]
fn a_failed_or_cancelled_call_with_control_skill_is_not_folded() {
    use contract::events::CallStatus;
    for status in [CallStatus::Failed, CallStatus::Cancelled] {
        let lines = vec![
            line("tool_call_requested", &call("skill"), Some("a_1")),
            line(
                "tool_call_completed",
                &skilled_result(status, "tdd", "/w/tdd/SKILL.md"),
                Some("a_1"),
            ),
        ];
        let open = std::collections::HashSet::new();
        let (_, _, _, carry) = super::rebuild_and_sent(
            &lines,
            "fake/model-1",
            &open,
            crate::compaction::Carry::default(),
        )
        .unwrap();
        assert!(carry.skills.is_empty(), "{status:?}");
    }
}

#[test]
fn a_completed_compaction_rebuilds_to_empty_skills_and_a_failed_one_keeps_them() {
    let loads = || {
        vec![
            line("tool_call_requested", &call("skill"), Some("a_1")),
            line(
                "tool_call_completed",
                &skilled_result(
                    contract::events::CallStatus::Completed,
                    "a",
                    "/w/a/SKILL.md",
                ),
                Some("a_1"),
            ),
            line("tool_call_requested", &call("skill"), Some("a_2")),
            line(
                "tool_call_completed",
                &skilled_result(
                    contract::events::CallStatus::Completed,
                    "b",
                    "/w/b/SKILL.md",
                ),
                Some("a_2"),
            ),
        ]
    };
    let open = std::collections::HashSet::new();
    let mut done_lines = loads();
    done_lines.push(line("compaction_completed", &compaction_over(true), None));
    let (_, _, _, carry) = super::rebuild_and_sent(
        &done_lines,
        "fake/model-1",
        &open,
        crate::compaction::Carry::default(),
    )
    .unwrap();
    assert!(carry.skills.is_empty());
    let mut failed_lines = loads();
    failed_lines.push(line("compaction_completed", &compaction_over(false), None));
    let (_, _, _, carry) = super::rebuild_and_sent(
        &failed_lines,
        "fake/model-1",
        &open,
        crate::compaction::Carry::default(),
    )
    .unwrap();
    assert_eq!(
        carry.skills,
        vec![
            contract::events::SkillLoad {
                name: "a".into(),
                path: "/w/a/SKILL.md".into(),
            },
            contract::events::SkillLoad {
                name: "b".into(),
                path: "/w/b/SKILL.md".into(),
            },
        ]
    );
}

#[test]
fn rendering_line_by_line_and_rebuilding_agree_on_skills() {
    let lines = vec![
        line("tool_call_requested", &call("skill"), Some("a_1")),
        line(
            "tool_call_completed",
            &skilled_result(
                contract::events::CallStatus::Completed,
                "a",
                "/w/a/SKILL.md",
            ),
            Some("a_1"),
        ),
        line("tool_call_requested", &call("skill"), Some("a_2")),
        line(
            "tool_call_completed",
            &skilled_result(
                contract::events::CallStatus::Completed,
                "b",
                "/w/b/SKILL.md",
            ),
            Some("a_2"),
        ),
    ];
    let mut conversation = Vec::new();
    let mut had = BTreeMap::new();
    let mut live = crate::compaction::Carry::default();
    for envelope in &lines {
        let event = Event::from_envelope(envelope).unwrap().unwrap();
        render(
            &mut conversation,
            &event,
            envelope.action_id.as_ref(),
            "fake/model-1",
            &mut had,
            &mut live,
            None,
        );
    }
    let open = std::collections::HashSet::new();
    let (_, _, _, rebuilt) = super::rebuild_and_sent(
        &lines,
        "fake/model-1",
        &open,
        crate::compaction::Carry::default(),
    )
    .unwrap();
    assert_eq!(live.skills, rebuilt.skills);
    assert_eq!(live.skills.len(), 2);
}

#[test]
fn a_skills_change_renders_the_added_then_the_removed_line() {
    let mut conversation = Vec::new();
    let mut had = BTreeMap::new();
    render(
        &mut conversation,
        &Event::SkillsChanged(SkillsChanged {
            added: vec![SkillListed {
                name: "late".into(),
                description: "Runs late.".into(),
                path: "/w/.agents/skills/late/SKILL.md".into(),
                source: SkillSource::Repository,
            }],
            removed: vec!["old".into()],
        }),
        None,
        "fake/model-1",
        &mut had,
        &mut crate::compaction::Carry::default(),
        None,
    );
    assert_eq!(conversation.len(), 1);
    assert_eq!(
        user_text(&conversation[0]),
        "Fiber: skill late can now be loaded: Runs late.\nFiber: skill old was removed and can no longer be loaded."
    );
}

#[test]
fn a_skills_change_after_a_crash_follows_the_fixed_result() {
    // A call with no result, then a skills change written at the next turn
    // start: the fixed result flushes before the change message, so no
    // message separates the call from its result.
    let requested = Event::ToolCallRequested(ToolCallRequested {
        name: "read".into(),
        arguments: json!({"city": "Paris"}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    });
    let changed = Event::SkillsChanged(SkillsChanged {
        added: Vec::new(),
        removed: vec!["old".into()],
    });
    let lines = vec![
        line("tool_call_requested", &requested, Some("a_1")),
        line("skills_changed", &changed, None),
    ];
    let conversation = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(conversation.len(), 3);
    assert!(matches!(
        &conversation[0],
        Input::ToolCall { action_id, .. } if action_id.0 == "a_1"
    ));
    assert!(matches!(
        &conversation[1],
        Input::ToolResult { action_id, is_error, .. } if action_id.0 == "a_1" && *is_error
    ));
    assert!(matches!(&conversation[2], Input::User { .. }));
    assert!(user_text(&conversation[2]).contains("was removed"));
}

#[path = "../tests/support/events.rs"]
mod events;

// Pure `rebuild` cases over whole logs (`docs/events.md`, "Resume"),
// moved from the resume binary: every behaviour the crate exposes is also
// tested through its public API, and these pin the branches.
mod from_log {
    #![allow(
        clippy::indexing_slicing,
        reason = "test code; a failure is the test's"
    )]

    use contract::events::{
        AssistantMessageCompleted, CacheLifetime, ContextAdded, Event, EventKind, InputItem,
        MessageOutcome, PreambleBuilt, PreambleReason, ReasoningCompleted, SentTool, TextCompleted,
        ToolCallCompleted, ToolCallRequested, TurnStarted,
    };
    use contract::provider::Input;
    use contract::shapes::{ContentPart, Origin, Sender};
    use contract::{ActionId, CommandId, Envelope, ProviderCallId, SessionId};
    use log::Log;

    use super::events::{
        assistant, compaction_done, compaction_started, completed_event, fiber_started,
        hosted_requested, job_completed, job_started, kinds_of, message_started, opening_of,
        requested, result_of, started, steering, text_of, texts, user_turn,
    };
    use super::line;
    use serde_json::json;

    const MODEL: &str = "fake/model-1";

    /// A log in a temporary directory, with helpers appending lines under fixed
    /// turn and action ids.
    struct LogLines {
        _root: fakes::TempDir,
        dir: std::path::PathBuf,
        log: Log,
    }

    impl LogLines {
        fn new() -> Self {
            let root = fakes::TempDir::new("fiber-resume");
            let log = Log::create(
                root.path(),
                SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
                fakes::clock::FakeClock::new(),
            )
            .unwrap();
            let dir = log.dir().to_path_buf();
            Self {
                dir,
                _root: root,
                log,
            }
        }

        fn append(&self, event: Event, action: Option<&str>) {
            self.log
                .append(
                    &event,
                    Some(contract::TurnId("t_1".into())),
                    action.map(|a| ActionId(a.into())),
                )
                .unwrap();
        }

        fn lines(&self) -> Vec<Envelope> {
            log::read(&self.dir).unwrap()
        }
    }

    fn reasoning(text: &str) -> Event {
        Event::ReasoningCompleted(ReasoningCompleted {
            text: text.into(),
            provider_item: None,
        })
    }

    fn built(reason: PreambleReason, system_prompt: &str, tools: Vec<SentTool>) -> Event {
        Event::PreambleBuilt(PreambleBuilt {
            built_in_off: false,
            script_only: Vec::new(),
            reason,
            model: MODEL.into(),
            context_window: 200_000,
            trigger_at: None,
            budget: None,
            thinking: Some("high".into()),
            tool_choice: "auto".into(),
            cache_lifetime: CacheLifetime::OneHour,
            credential: Some("work".into()),
            system_prompt: system_prompt.into(),
            tools,
            replaced: Vec::new(),
        })
    }

    fn sent_tool(name: &str) -> SentTool {
        SentTool {
            name: name.into(),
            registered_by: "mcp".into(),
            deferred: false,
            definition: serde_json::Map::new(),
        }
    }

    fn signed_reasoning() -> Event {
        Event::ReasoningCompleted(ReasoningCompleted {
            text: "private thought".into(),
            provider_item: Some(
                json!({"type": "thinking", "thinking": "private thought", "signature": "opaque"}),
            ),
        })
    }

    fn signed_text() -> Event {
        Event::TextCompleted(TextCompleted {
            text: "visible words".into(),
            provider_item: Some(
                json!({"type": "text", "text": "visible words", "signature": "opaque"}),
            ),
        })
    }

    fn rebuilt(lines: &[Envelope]) -> Vec<Input> {
        super::super::rebuild_and_sent(
            lines,
            MODEL,
            &Default::default(),
            crate::compaction::Carry::default(),
        )
        .unwrap()
        .0
    }

    #[test]
    fn a_system_prompt_change_drops_reasoning_from_the_rebuilt_request() {
        let tools = vec![sent_tool("lookup")];
        let lines = vec![
            line(
                "preamble_built",
                &built(PreambleReason::Start, "system A", tools.clone()),
                None,
            ),
            line("reasoning_completed", &signed_reasoning(), Some("a_1")),
            line("text_completed", &signed_text(), Some("a_1")),
            line(
                "preamble_built",
                &built(
                    PreambleReason::Resume,
                    "system A plus the door paragraph",
                    tools,
                ),
                None,
            ),
        ];

        let conversation = rebuilt(&lines);

        assert!(
            conversation
                .iter()
                .all(|input| !matches!(input, Input::Reasoning { .. })),
            "{conversation:?}"
        );
        assert!(conversation.iter().any(
            |input| matches!(input, Input::Assistant { text, .. } if text == "visible words")
        ));
    }

    #[test]
    fn a_tool_list_change_drops_reasoning_from_the_rebuilt_request() {
        let tools = vec![sent_tool("lookup")];
        let mut reloaded_tools = tools.clone();
        reloaded_tools.push(sent_tool("extra"));
        let lines = vec![
            line(
                "preamble_built",
                &built(PreambleReason::Start, "system A", tools),
                None,
            ),
            line("reasoning_completed", &signed_reasoning(), Some("a_1")),
            line("text_completed", &signed_text(), Some("a_1")),
            line(
                "preamble_built",
                &built(PreambleReason::Reload, "system A", reloaded_tools),
                None,
            ),
        ];

        let conversation = rebuilt(&lines);

        assert!(
            conversation
                .iter()
                .all(|input| !matches!(input, Input::Reasoning { .. })),
            "{conversation:?}"
        );
        assert!(conversation.iter().any(
            |input| matches!(input, Input::Assistant { text, .. } if text == "visible words")
        ));
    }

    #[test]
    fn removing_a_tool_drops_reasoning_from_the_rebuilt_request() {
        let tools = vec![sent_tool("lookup"), sent_tool("extra")];
        let reloaded_tools = vec![sent_tool("lookup")];
        let lines = vec![
            line(
                "preamble_built",
                &built(PreambleReason::Start, "system A", tools),
                None,
            ),
            line("reasoning_completed", &signed_reasoning(), Some("a_1")),
            line("text_completed", &signed_text(), Some("a_1")),
            line(
                "preamble_built",
                &built(PreambleReason::Reload, "system A", reloaded_tools),
                None,
            ),
        ];

        let conversation = rebuilt(&lines);

        assert!(
            conversation
                .iter()
                .all(|input| !matches!(input, Input::Reasoning { .. })),
            "{conversation:?}"
        );
        assert!(conversation.iter().any(
            |input| matches!(input, Input::Assistant { text, .. } if text == "visible words")
        ));
    }

    #[test]
    fn an_identical_preamble_build_keeps_reasoning_in_the_rebuilt_request() {
        let tools = vec![sent_tool("lookup")];
        let item =
            json!({"type": "thinking", "thinking": "private thought", "signature": "opaque"});
        let lines = vec![
            line(
                "preamble_built",
                &built(PreambleReason::Start, "system A", tools.clone()),
                None,
            ),
            line("reasoning_completed", &signed_reasoning(), Some("a_1")),
            line(
                "preamble_built",
                &built(PreambleReason::Reload, "system A", tools),
                None,
            ),
        ];

        let conversation = rebuilt(&lines);

        assert!(matches!(
            conversation.as_slice(),
            [Input::Reasoning { model, text, provider_item: Some(provider_item) }]
                if model == MODEL && text == "private thought" && provider_item == &item
        ));
    }

    #[test]
    fn registering_a_tool_without_a_preamble_build_keeps_reasoning() {
        let item =
            json!({"type": "thinking", "thinking": "private thought", "signature": "opaque"});
        let lines = vec![
            line(
                "preamble_built",
                &built(PreambleReason::Start, "system A", vec![sent_tool("lookup")]),
                None,
            ),
            line("reasoning_completed", &signed_reasoning(), Some("a_1")),
            line(
                "tool_call_requested",
                &requested("extra", "value"),
                Some("a_2"),
            ),
            line(
                "tool_call_completed",
                &completed_event("new tool result"),
                Some("a_2"),
            ),
        ];

        let conversation = rebuilt(&lines);

        assert!(matches!(
            conversation.first(),
            Some(Input::Reasoning { model, text, provider_item: Some(provider_item) })
                if model == MODEL && text == "private thought" && provider_item == &item
        ));
        assert!(
            conversation
                .iter()
                .any(|input| matches!(input, Input::ToolCall { call, .. } if call.name == "extra"))
        );
    }

    #[test]
    fn a_preamble_change_strips_assistant_opaque_data_but_keeps_words_and_tool_io() {
        let hosted_call = Event::ToolCallRequested(ToolCallRequested {
            name: "web_search".into(),
            arguments: json!({"query": "fiber"}),
            provider_id: Some(ProviderCallId("srvtoolu_01".into())),
            repair: None,
            ran_by: None,
            provider_item: Some(json!({"type": "server_tool_use", "id": "srvtoolu_01"})),
        });
        let Event::ToolCallCompleted(completed) = completed_event("search results") else {
            panic!("completed_event builds a tool_call_completed");
        };
        let hosted_result = Event::ToolCallCompleted(ToolCallCompleted {
            provider_item: Some(
                json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_01"}),
            ),
            ..completed
        });
        let lines = vec![
            line(
                "preamble_built",
                &built(PreambleReason::Start, "system A", Vec::new()),
                None,
            ),
            line("text_completed", &signed_text(), Some("a_0")),
            line("reasoning_completed", &signed_reasoning(), Some("a_0")),
            line(
                "tool_call_requested",
                &requested("read", "Paris"),
                Some("a_1"),
            ),
            line(
                "tool_call_completed",
                &completed_event("Paris."),
                Some("a_1"),
            ),
            line("tool_call_requested", &hosted_call, Some("a_2")),
            line("tool_call_completed", &hosted_result, Some("a_2")),
            line(
                "preamble_built",
                &built(PreambleReason::Resume, "system B", Vec::new()),
                None,
            ),
        ];

        let conversation = rebuilt(&lines);

        assert!(conversation.iter().any(
            |input| matches!(input, Input::Assistant { text, provider_item: None, .. } if text == "visible words")
        ));
        assert!(
            conversation.iter().all(|input| !matches!(
                input,
                Input::Assistant {
                    provider_item: Some(_),
                    ..
                } | Input::Reasoning { .. }
            )),
            "{conversation:?}"
        );
        assert!(
            conversation
                .iter()
                .any(|input| matches!(input, Input::ToolCall { .. }))
        );
        assert!(
            conversation
                .iter()
                .any(|input| matches!(input, Input::ToolResult { .. }))
        );
    }

    #[test]
    fn a_completed_call_is_unchanged() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(started(), Some("a_1"));
        log.append(completed_event("Paris."), Some("a_1"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            [
                "turn_started",
                "tool_call_requested",
                "tool_call_started",
                "tool_call_completed"
            ]
            .map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 3);
        assert!(matches!(conversation[0], Input::User { .. }));
        assert!(matches!(conversation[1], Input::ToolCall { .. }));
        let (id, text, is_error) = result_of(&conversation[2]);
        assert_eq!(id.0, "a_1");
        assert_eq!(text, "Paris.");
        assert!(!is_error);
    }

    #[test]
    fn a_requested_only_call_is_sent_as_never_ran() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            ["turn_started", "tool_call_requested"].map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 3);
        let (id, text, is_error) = result_of(&conversation[2]);
        assert_eq!(id.0, "a_1");
        assert_eq!(text, "It never ran.");
        assert!(is_error);
    }

    #[test]
    fn a_started_call_without_a_result_is_sent_as_outcome_unknown() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(started(), Some("a_1"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            ["turn_started", "tool_call_requested", "tool_call_started"].map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 3);
        let (id, text, is_error) = result_of(&conversation[2]);
        assert_eq!(id.0, "a_1");
        assert_eq!(
            text,
            "Its outcome is unknown: it may have run. Check for its effects in the workspace, in git and in any outside service it reaches before making it again."
        );
        assert!(is_error);
    }

    #[test]
    fn one_completed_and_one_cut_short_call_share_a_batch() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(requested("search", "Paris"), Some("a_2"));
        log.append(started(), Some("a_1"));
        log.append(completed_event("Paris."), Some("a_1"));
        log.append(started(), Some("a_2"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            [
                "turn_started",
                "tool_call_requested",
                "tool_call_requested",
                "tool_call_started",
                "tool_call_completed",
                "tool_call_started",
            ]
            .map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        // The real result stays where the log put it; the fixed one follows the
        // batch.
        assert_eq!(conversation.len(), 5);
        let (_, text, is_error) = result_of(&conversation[3]);
        assert_eq!(text, "Paris.");
        assert!(!is_error);
        let (id, text, is_error) = result_of(&conversation[4]);
        assert_eq!(id.0, "a_2");
        assert_eq!(
            text,
            "Its outcome is unknown: it may have run. Check for its effects in the workspace, in git and in any outside service it reaches before making it again."
        );
        assert!(is_error);
    }

    #[test]
    fn a_fixed_result_sits_before_the_next_user_message() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(user_turn("two"), None);

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            ["turn_started", "tool_call_requested", "turn_started"].map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 4);
        let (id, text, _) = result_of(&conversation[2]);
        assert_eq!(id.0, "a_1");
        assert_eq!(text, "It never ran.");
        assert!(matches!(&conversation[3], Input::User { text , ..} if text == "two"));
    }

    #[test]
    fn a_text_between_request_and_start_does_not_flush_early() {
        // The reply's text sits between the request and the start in log
        // order. The batch is the whole reply plus its result lines, so the
        // start is still seen before the flush decides.
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(assistant("Looking."), Some("a_0"));
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(assistant("Found it."), Some("a_0"));
        log.append(started(), Some("a_1"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            [
                "turn_started",
                "text_completed",
                "tool_call_requested",
                "text_completed",
                "tool_call_started",
            ]
            .map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 5);
        assert!(matches!(&conversation[1], Input::Assistant { .. }));
        assert!(matches!(&conversation[2], Input::ToolCall { .. }));
        assert!(matches!(&conversation[3], Input::Assistant { .. }));
        let (id, text, is_error) = result_of(&conversation[4]);
        assert_eq!(id.0, "a_1");
        assert_eq!(
            text,
            "Its outcome is unknown: it may have run. Check for its effects in the workspace, in git and in any outside service it reaches before making it again."
        );
        assert!(is_error);
    }

    #[test]
    fn a_later_text_does_not_flush_a_pending_call() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(reasoning("Hmm."), Some("a_0"));
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(requested("search", "Paris"), Some("a_2"));
        log.append(assistant("One down."), Some("a_0"));
        log.append(completed_event("Paris."), Some("a_1"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            [
                "turn_started",
                "reasoning_completed",
                "tool_call_requested",
                "tool_call_requested",
                "text_completed",
                "tool_call_completed",
            ]
            .map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        // The real result stays where the log put it; the text ends no batch.
        assert_eq!(conversation.len(), 7);
        assert!(matches!(&conversation[1], Input::Reasoning { .. }));
        assert!(matches!(&conversation[4], Input::Assistant { .. }));
        let (_, text, is_error) = result_of(&conversation[5]);
        assert_eq!(text, "Paris.");
        assert!(!is_error);
        let (id, text, is_error) = result_of(&conversation[6]);
        assert_eq!(id.0, "a_2");
        assert_eq!(text, "It never ran.");
        assert!(is_error);
    }

    #[test]
    fn a_completion_after_a_flush_leaves_exactly_one_result() {
        // The completion sits after a `turn_started` that already flushed the
        // batch. The pre-scan sees it, so the call gets no fixed result: the
        // real one stays where the log put it, the only result the call has.
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(user_turn("two"), None);
        log.append(completed_event("Paris."), Some("a_1"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            [
                "turn_started",
                "tool_call_requested",
                "turn_started",
                "tool_call_completed",
            ]
            .map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 4);
        assert!(matches!(&conversation[1], Input::ToolCall { .. }));
        assert!(matches!(&conversation[2], Input::User { .. }));
        let (id, text, is_error) = result_of(&conversation[3]);
        assert_eq!(id.0, "a_1");
        assert_eq!(text, "Paris.");
        assert!(!is_error);
        for input in &conversation {
            if let Input::ToolResult { text, .. } = input {
                assert!(
                    !text.contains("never ran") && !text.contains("unknown"),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn two_pending_calls_get_fixed_results_in_request_order() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(assistant("Two calls."), Some("a_0"));
        log.append(requested("search", "Paris"), Some("a_2"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            [
                "turn_started",
                "tool_call_requested",
                "text_completed",
                "tool_call_requested",
            ]
            .map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 6);
        let (first, _, _) = result_of(&conversation[4]);
        let (second, _, _) = result_of(&conversation[5]);
        assert_eq!(first.0, "a_1");
        assert_eq!(second.0, "a_2");
    }

    #[test]
    fn steering_starts_a_new_batch() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(steering("wait"), Some("a_9"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            ["turn_started", "tool_call_requested", "steering_applied"].map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 4);
        let (id, text, _) = result_of(&conversation[2]);
        assert_eq!(id.0, "a_1");
        assert_eq!(text, "It never ran.");
        assert!(matches!(&conversation[3], Input::User { .. }));
    }

    /// A hook's added context, as `context_added` carries it.
    fn context_added(text: &str) -> Event {
        Event::ContextAdded(ContextAdded {
            text: text.into(),
            extension: "fiber.test/redact".into(),
            hook: "before_message".into(),
        })
    }

    #[test]
    fn context_added_renders_as_its_own_user_message_like_the_live_loop() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(context_added("ctx"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(completed_event("Sunny."), Some("a_1"));
        log.append(steering("wait"), Some("a_9"));
        log.append(context_added("later"), Some("a_9"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            [
                "turn_started",
                "context_added",
                "tool_call_requested",
                "tool_call_completed",
                "steering_applied",
                "context_added",
            ]
            .map(EventKind::from_name)
        );
        let rebuilt = crate::conversation::rebuild(&lines, MODEL).unwrap();
        // The same lines through `render`, as the live loop builds them.
        let mut live = Vec::new();
        let mut had = std::collections::BTreeMap::new();
        let mut carry = crate::compaction::Carry::default();
        for line in &lines {
            let Some(event) = Event::from_envelope(line).unwrap() else {
                panic!("a known kind: {}", line.kind().name());
            };
            crate::conversation::render(
                &mut live,
                &event,
                line.action_id.as_ref(),
                MODEL,
                &mut had,
                &mut carry,
                None,
            );
        }
        assert_eq!(live, rebuilt);
        assert_eq!(rebuilt.len(), 6);
        assert_eq!([text_of(&rebuilt[0]), text_of(&rebuilt[1])], ["one", "ctx"]);
        assert_eq!(
            [text_of(&rebuilt[4]), text_of(&rebuilt[5])],
            ["wait", "later"]
        );
    }

    #[test]
    fn a_call_without_a_result_is_fixed_before_a_context_as_before_a_steer() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(context_added("ctx"), None);

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            ["turn_started", "tool_call_requested", "context_added"].map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();
        assert_eq!(conversation.len(), 4);
        let (id, text, is_error) = result_of(&conversation[2]);
        assert_eq!(id.0, "a_1");
        assert_eq!(text, "It never ran.");
        assert!(is_error);
        assert_eq!(text_of(&conversation[3]), "ctx");
    }

    #[test]
    fn an_assistant_message_start_starts_a_new_batch() {
        // The log continues after the flush point: without the
        // `assistant_message_started` flush, the fixed result would sit after
        // the text at the end of the log.
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), Some("a_1"));
        log.append(message_started(), Some("a_9"));
        log.append(assistant("On it."), Some("a_9"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            [
                "turn_started",
                "tool_call_requested",
                "assistant_message_started",
                "text_completed",
            ]
            .map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 4);
        let (id, text, _) = result_of(&conversation[2]);
        assert_eq!(id.0, "a_1");
        assert_eq!(text, "It never ran.");
        assert!(matches!(&conversation[3], Input::Assistant { .. }));
    }

    #[test]
    fn a_fixed_result_at_the_end_of_the_log_ends_the_conversation() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(assistant("Looking."), Some("a_0"));
        log.append(requested("read", "Paris"), Some("a_1"));

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            ["turn_started", "text_completed", "tool_call_requested"].map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 4);
        let (id, text, _) = result_of(&conversation[3]);
        assert_eq!(id.0, "a_1");
        assert_eq!(text, "It never ran.");
    }

    #[test]
    fn a_call_with_no_action_id_is_skipped() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(requested("read", "Paris"), None);
        log.append(completed_event("Paris."), None);

        let lines = log.lines();
        assert_eq!(
            kinds_of(&lines),
            ["turn_started", "tool_call_requested", "tool_call_completed"]
                .map(EventKind::from_name)
        );
        let conversation = crate::conversation::rebuild(&lines, MODEL).unwrap();

        assert_eq!(conversation.len(), 1);
    }

    // `Loop::resume`: the first request, the folds, and the state.

    /// A log: an opening message, the turn's input and a steer, then (when
    /// `jobs`) a job still running and one that ended.
    fn before_compaction(log: &LogLines, jobs: bool) {
        log.append(opening_of("old-os"), None);
        if jobs {
            log.append(job_started("j_1"), None);
            log.append(job_started("j_2"), None);
            log.append(job_completed("j_2"), None);
        }
        log.append(user_turn("one"), None);
        log.append(steering("steer"), None);
    }

    /// The note request's lines under the message action `a_note`.
    fn note_lines(log: &LogLines) {
        log.append(compaction_started(), None);
        log.append(message_started(), Some("a_note"));
        log.append(assistant("the note"), Some("a_note"));
    }

    const JOBS_LINE: &str = "Fiber: these background jobs are still running. Each one's end is reported when it happens.\n\n- j_1: npm test";

    #[test]
    fn a_completed_compaction_is_the_opening_the_turn_input_the_note_and_the_jobs_line() {
        let log = LogLines::new();
        before_compaction(&log, true);
        note_lines(&log);
        log.append(
            compaction_done(contract::events::Outcome::Completed, &["a_note"]),
            None,
        );
        log.append(opening_of("new-os"), None);

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        let seen = texts(&conversation);
        assert_eq!(seen.len(), 5, "{seen:?}");
        assert!(seen[0].contains("new-os"), "{seen:?}");
        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — input and steer in new-message blocks (item 5), the note (item 6: "The compaction note"), then the jobs line (item 7).
        assert_eq!(
            seen[1..],
            [
                "The person's new message:\none",
                "The person's new message:\nsteer",
                "the note",
                JOBS_LINE
            ]
        );
    }

    #[test]
    fn a_completed_compaction_with_no_job_running_has_no_jobs_line() {
        let log = LogLines::new();
        before_compaction(&log, false);
        log.append(job_started("j_3"), None);
        log.append(job_completed("j_3"), None);
        note_lines(&log);
        log.append(
            compaction_done(contract::events::Outcome::Completed, &["a_note"]),
            None,
        );
        log.append(opening_of("new-os"), None);

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — input and steer in new-message blocks (item 5), then the note (item 6).
        assert_eq!(
            texts(&conversation)[1..],
            [
                "The person's new message:\none",
                "The person's new message:\nsteer",
                "the note"
            ]
        );
    }

    #[test]
    fn a_compaction_carries_only_the_latest_turns_input() {
        let log = LogLines::new();
        before_compaction(&log, false);
        log.append(assistant("answer"), Some("a_1"));
        log.append(user_turn("two"), None);
        note_lines(&log);
        log.append(
            compaction_done(contract::events::Outcome::Completed, &["a_note"]),
            None,
        );
        log.append(opening_of("new-os"), None);

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        // The first turn's "one" and its steer stay behind in the log.
        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5), then the note (item 6).
        assert_eq!(
            texts(&conversation)[1..],
            ["The person's new message:\ntwo", "the note"]
        );
    }

    /// The conversation before `compaction_started`.
    fn before(jobs: bool) -> Vec<Input> {
        let log = LogLines::new();
        before_compaction(&log, jobs);
        crate::conversation::rebuild(&log.lines(), MODEL).unwrap()
    }

    #[test]
    fn a_failed_compaction_leaves_the_conversation_as_it_was() {
        let log = LogLines::new();
        before_compaction(&log, true);
        note_lines(&log);
        log.append(
            compaction_done(contract::events::Outcome::Failed, &[]),
            None,
        );

        assert_eq!(
            crate::conversation::rebuild(&log.lines(), MODEL).unwrap(),
            before(true)
        );
    }

    #[test]
    fn a_cancelled_compaction_leaves_the_conversation_as_it_was() {
        let log = LogLines::new();
        before_compaction(&log, true);
        note_lines(&log);
        log.append(
            compaction_done(contract::events::Outcome::Cancelled, &[]),
            None,
        );

        assert_eq!(
            crate::conversation::rebuild(&log.lines(), MODEL).unwrap(),
            before(true)
        );
    }

    #[test]
    fn a_compaction_that_never_completed_leaves_the_conversation_as_it_was() {
        let log = LogLines::new();
        before_compaction(&log, true);
        note_lines(&log);

        assert_eq!(
            crate::conversation::rebuild(&log.lines(), MODEL).unwrap(),
            before(true)
        );
    }

    #[test]
    fn a_turn_resumed_after_an_unfinished_compaction_is_never_discarded() {
        let log = LogLines::new();
        before_compaction(&log, false);
        note_lines(&log);
        log.append(fiber_started(), None);
        log.append(user_turn("three"), None);
        log.append(assistant("answer"), Some("a_9"));

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        let mut expected = before(false);
        expected.push(Input::User {
            text: "three".into(),
            images: Vec::new(),
        });
        expected.push(Input::Assistant {
            model: MODEL.into(),
            text: "answer".into(),
            provider_item: None,
        });
        assert_eq!(conversation, expected);
    }

    #[test]
    fn a_compaction_window_closes_at_each_completion_even_in_a_later_window() {
        let log = LogLines::new();
        before_compaction(&log, false);
        note_lines(&log);
        log.append(
            compaction_done(contract::events::Outcome::Failed, &[]),
            None,
        );
        log.append(user_turn("two"), None);
        log.append(compaction_started(), None);
        log.append(message_started(), Some("a_note2"));
        log.append(assistant("second note"), Some("a_note2"));
        log.append(
            compaction_done(contract::events::Outcome::Completed, &["a_note2"]),
            None,
        );
        log.append(opening_of("new-os"), None);

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        // The first note's text never reaches the second window's note.
        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5), then the note (item 6).
        assert_eq!(
            texts(&conversation)[1..],
            ["The person's new message:\ntwo", "second note"]
        );
    }

    #[test]
    fn a_note_call_cut_short_by_a_crash_leaves_no_result_behind() {
        let log = LogLines::new();
        before_compaction(&log, false);
        note_lines(&log);
        // The process died after logging the note reply's call, before its
        // completion; a new process resumed and took a turn.
        log.append(requested("read", "Paris"), Some("a_call"));
        log.append(fiber_started(), None);
        log.append(user_turn("two"), None);

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        let mut expected = before(false);
        expected.push(Input::User {
            text: "two".into(),
            images: Vec::new(),
        });
        assert_eq!(conversation, expected);
    }

    #[test]
    fn the_nudge_renders_with_the_openings_session_log_path() {
        let log = LogLines::new();
        log.append(opening_of("old-os"), None);
        log.append(user_turn("one"), None);
        log.append(
            Event::ContextNudged(contract::events::ContextNudged {
                tokens: 266_700,
                trigger_at: 400_000,
            }),
            None,
        );

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        assert_eq!(
            text_of(conversation.last().unwrap()),
            "Fiber: your context holds 266700 tokens. At 400000 tokens Fiber will ask you for a compaction note and continue this work from it in a fresh context, so carry on as normal. The whole session stays in the session log at /log/events.jsonl."
        );
    }

    #[test]
    fn a_second_opening_message_sits_at_the_front() {
        let log = LogLines::new();
        before_compaction(&log, false);
        note_lines(&log);
        log.append(
            compaction_done(contract::events::Outcome::Completed, &["a_note"]),
            None,
        );
        log.append(opening_of("new-os"), None);
        log.append(user_turn("two"), None);

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        let seen = texts(&conversation);
        assert!(seen[0].contains("new-os"), "{seen:?}");
        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — input and steer in new-message blocks (item 5), the note (item 6); what follows is ordinary context ("Everything after that boundary in the log follows as usual.").
        assert_eq!(
            seen[1..],
            [
                "The person's new message:\none",
                "The person's new message:\nsteer",
                "the note",
                "two"
            ]
        );
        assert_eq!(
            seen.iter().filter(|text| text.contains("old-os")).count(),
            0
        );
    }

    // A person's and a tool's compaction render as every compaction does.

    fn compaction_turn(items: Vec<InputItem>) -> Event {
        Event::TurnStarted(TurnStarted { input: items })
    }

    fn message_item(text: &str) -> InputItem {
        InputItem::Message {
            content: vec![ContentPart::Text { text: text.into() }],
            sender: Sender {
                origin: Origin::Driver,
                command_id: Some(CommandId("c_1".into())),
            },
            git: None,
            changed_by: None,
        }
    }

    fn compaction_item(id: &str) -> InputItem {
        InputItem::Compaction {
            command_id: CommandId(id.into()),
        }
    }

    #[test]
    fn a_compaction_item_renders_nothing_and_a_turn_of_only_one_carries_no_input() {
        let log = LogLines::new();
        log.append(opening_of("old-os"), None);
        log.append(
            compaction_turn(vec![compaction_item("c_h"), message_item("one")]),
            None,
        );
        note_lines(&log);
        log.append(
            compaction_done(contract::events::Outcome::Completed, &["a_note"]),
            None,
        );
        log.append(opening_of("new-os"), None);
        log.append(compaction_turn(vec![compaction_item("c_h2")]), None);
        note_lines(&log);

        // The first compaction carries the message beside the command's item.
        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();
        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5), then the note (item 6).
        assert_eq!(
            texts(&conversation)[1..],
            ["The person's new message:\none", "the note"]
        );

        log.append(
            compaction_done(contract::events::Outcome::Completed, &["a_note"]),
            None,
        );
        log.append(opening_of("newer-os"), None);

        // A turn of only the command has no input to carry.
        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();
        let seen = texts(&conversation);
        assert!(seen[0].contains("newer-os"), "{seen:?}");
        assert_eq!(seen[1..], ["the note"]);
    }

    fn completed_with_note(text: &str, note: Option<&str>) -> Event {
        let Event::ToolCallCompleted(mut done) = completed_event(text) else {
            panic!("a completion");
        };
        done.control = note.map(|compaction| contract::events::Control {
            compact: Some(compaction.into()),
            ..Default::default()
        });
        Event::ToolCallCompleted(done)
    }

    /// A turn whose reply made the calls `a_w1` (`get_weather`), `a_h1`
    /// (`wrapup`, which set `control.compact`) and `a_w2` (`get_weather`) and
    /// whose results were all written, then the tool compaction and the new
    /// opening message.
    fn tool_compaction(log: &LogLines, notes: &[(&str, &str)]) {
        log.append(opening_of("old-os"), None);
        log.append(user_turn("one"), None);
        log.append(message_started(), Some("a_m"));
        for (id, name) in [
            ("a_w1", "get_weather"),
            ("a_h1", "wrapup"),
            ("a_w2", "get_weather"),
        ] {
            log.append(requested(name, "Paris"), Some(id));
        }
        for id in ["a_w1", "a_h1", "a_w2"] {
            log.append(started(), Some(id));
        }
        for id in ["a_w1", "a_h1", "a_w2"] {
            let note = notes
                .iter()
                .find(|(call, _)| *call == id)
                .map(|(_, note)| *note);
            log.append(
                completed_with_note(&format!("result of {id}"), note),
                Some(id),
            );
        }
        let ids: Vec<&str> = notes.iter().map(|(call, _)| *call).collect();
        log.append(
            Event::CompactionCompleted(contract::events::CompactionCompleted {
                outcome: contract::events::Outcome::Completed,
                error: None,
                note: Some(contract::events::Note::Actions {
                    note: ids.iter().map(|id| ActionId((*id).into())).collect(),
                }),
                tokens_before: 500,
                instructions: None,
            }),
            None,
        );
        log.append(opening_of("new-os"), None);
    }

    fn call_ids(conversation: &[Input]) -> Vec<(&'static str, String)> {
        conversation
            .iter()
            .map(|input| match input {
                Input::ToolCall { action_id, .. } => ("call", action_id.0.clone()),
                Input::ToolSearchResult { action_id, .. } => ("search result", action_id.0.clone()),
                Input::ToolResult {
                    action_id, text, ..
                } => {
                    assert_eq!(*text, format!("result of {}", action_id.0));
                    ("result", action_id.0.clone())
                }
                Input::User { .. } | Input::Assistant { .. } | Input::Reasoning { .. } => {
                    ("text", text_of(input).to_owned())
                }
            })
            .collect()
    }

    #[test]
    fn a_tool_compaction_renders_the_note_then_the_other_calls_and_their_results() {
        let log = LogLines::new();
        tool_compaction(&log, &[("a_h1", "Tool note.")]);

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        let seen = call_ids(&conversation);
        assert!(seen[0].1.contains("new-os"), "{seen:?}");
        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — new-message input (item 5), the note (item 6), then the other calls and their results "as one message holding those calls in call order, then one message holding their results in the same order".
        assert_eq!(
            seen[1..],
            [
                ("text", "The person's new message:\none".to_owned()),
                ("text", "Tool note.".to_owned()),
                ("call", "a_w1".to_owned()),
                ("call", "a_w2".to_owned()),
                ("result", "a_w1".to_owned()),
                ("result", "a_w2".to_owned()),
            ]
        );
    }

    #[test]
    fn two_tool_notes_join_in_the_order_the_line_lists_the_calls() {
        let log = LogLines::new();
        tool_compaction(&log, &[("a_w1", "First."), ("a_h1", "Second.")]);

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        let seen = call_ids(&conversation);
        // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — new-message input (item 5), then the joined notes (item 6; "their notes are joined in call order").
        assert_eq!(
            seen[1..],
            [
                ("text", "The person's new message:\none".to_owned()),
                ("text", "First.\n\nSecond.".to_owned()),
                ("call", "a_w2".to_owned()),
                ("result", "a_w2".to_owned()),
            ]
        );
    }

    #[test]
    fn a_tool_compaction_survives_a_crash_and_a_second_resume() {
        let log = LogLines::new();
        tool_compaction(&log, &[("a_h1", "Tool note.")]);
        let after_compaction =
            call_ids(&crate::conversation::rebuild(&log.lines(), MODEL).unwrap());
        for _ in 0..2 {
            log.append(fiber_started(), None);
            log.append(user_turn("again"), None);
            log.append(assistant("answer"), Some("a_9"));
        }

        let seen = call_ids(&crate::conversation::rebuild(&log.lines(), MODEL).unwrap());

        // The context from the compaction on is intact, with each resumed turn
        // after it.
        assert_eq!(seen[..after_compaction.len()], after_compaction[..]);
        assert_eq!(
            seen[after_compaction.len()..],
            [
                ("text", "again".to_owned()),
                ("text", "answer".to_owned()),
                ("text", "again".to_owned()),
                ("text", "answer".to_owned()),
            ]
        );
    }

    // Resuming over compactions (`docs/compaction.md`, "Resume").

    fn hosted_completed() -> Event {
        let Event::ToolCallCompleted(done) = completed_event("https://blog.rust-lang.org/") else {
            panic!("completed builds a tool_call_completed");
        };
        Event::ToolCallCompleted(ToolCallCompleted {
            provider_item: Some(json!({"type": "web_search_tool_result"})),
            ..done
        })
    }

    fn raw(item: serde_json::Value) -> Input {
        Input::Assistant {
            model: MODEL.into(),
            text: String::new(),
            provider_item: Some(item),
        }
    }

    #[test]
    fn a_hosted_pair_rebuilds_as_its_two_raw_blocks_and_no_result() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(message_started(), Some("a_0"));
        log.append(hosted_requested(), Some("a_1"));
        log.append(started(), Some("a_1"));
        log.append(hosted_completed(), Some("a_1"));
        log.append(assistant("Done."), Some("a_0"));

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        assert_eq!(
            conversation[1..],
            [
                raw(json!({"type": "server_tool_use", "id": "srvtoolu_01"})),
                raw(json!({"type": "web_search_tool_result"})),
                Input::Assistant {
                    model: MODEL.into(),
                    text: "Done.".into(),
                    provider_item: None
                }
            ]
        );
        assert!(
            conversation
                .iter()
                .all(|i| !matches!(i, Input::ToolCall { .. } | Input::ToolResult { .. }))
        );
    }

    #[test]
    fn a_hosted_pair_whose_two_halves_follow_two_assistant_messages_rebuilds_in_order() {
        let text_a = json!({"type": "text", "text": "A"});
        let call = json!({"type": "server_tool_use", "id": "srvtoolu_01",
            "name": "web_search", "input": {"query": "fiber"}});
        let result = json!({"type": "web_search_tool_result",
            "tool_use_id": "srvtoolu_01", "content": []});
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(message_started(), Some("a_0"));
        log.append(
            Event::TextCompleted(TextCompleted {
                text: "A".into(),
                provider_item: Some(text_a.clone()),
            }),
            Some("a_0"),
        );
        log.append(
            Event::AssistantMessageCompleted(AssistantMessageCompleted {
                outcome: MessageOutcome::Completed,
                error: None,
            }),
            Some("a_0"),
        );
        log.append(message_started(), Some("a_2"));
        log.append(
            Event::ToolCallRequested(ToolCallRequested {
                name: "web_search".into(),
                arguments: json!({"query": "fiber"}),
                provider_id: Some(ProviderCallId("srvtoolu_01".into())),
                repair: None,
                ran_by: None,
                provider_item: Some(call.clone()),
            }),
            Some("a_3"),
        );
        log.append(started(), Some("a_3"));
        let Event::ToolCallCompleted(done) = completed_event("") else {
            panic!("completed builds a tool_call_completed");
        };
        log.append(
            Event::ToolCallCompleted(ToolCallCompleted {
                provider_item: Some(result.clone()),
                ..done
            }),
            Some("a_3"),
        );
        log.append(assistant("B"), Some("a_2"));

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        assert_eq!(
            conversation[1..],
            [
                Input::Assistant {
                    model: MODEL.into(),
                    text: "A".into(),
                    provider_item: Some(text_a)
                },
                raw(call),
                raw(result),
                Input::Assistant {
                    model: MODEL.into(),
                    text: "B".into(),
                    provider_item: None
                }
            ]
        );
        assert!(
            conversation
                .iter()
                .all(|i| !matches!(i, Input::ToolCall { .. } | Input::ToolResult { .. }))
        );
    }

    #[test]
    fn a_hosted_call_cut_from_its_result_by_a_crash_renders_nothing_and_gets_no_fixed_result() {
        let log = LogLines::new();
        log.append(user_turn("one"), None);
        log.append(message_started(), Some("a_0"));
        log.append(hosted_requested(), Some("a_1"));
        log.append(started(), Some("a_1"));

        let conversation = crate::conversation::rebuild(&log.lines(), MODEL).unwrap();

        assert_eq!(conversation.len(), 1, "{conversation:?}");
        assert!(matches!(conversation[0], Input::User { .. }));
    }

    #[test]
    fn rebuild_reads_only_durable_lines_and_refuses_a_bad_one() {
        let mut ghost = line("text_completed", &assistant("Nobody."), None);
        ghost.seq = None;
        let mut lines = vec![
            line("opening_message", &opening_of("test-os"), None),
            line("turn_started", &user_turn("one"), None),
            line("text_completed", &assistant("Hi."), None),
            ghost,
        ];
        assert_eq!(
            crate::conversation::rebuild(&lines, MODEL).unwrap()[1..],
            [
                Input::User {
                    text: "one".into(),
                    images: Vec::new(),
                },
                Input::Assistant {
                    model: MODEL.into(),
                    text: "Hi.".into(),
                    provider_item: None,
                },
            ]
        );
        let turn = lines
            .iter()
            .position(|l| l.kind() == EventKind::TurnStarted)
            .unwrap();
        lines[turn].payload.insert("input".into(), json!(3));
        let error = crate::conversation::rebuild(&lines, MODEL).unwrap_err();
        assert_eq!(error.code(), contract::ErrorCode::LogCorrupt);
    }
}

fn inner_requested(inner: bool) -> Event {
    Event::ToolCallRequested(ToolCallRequested {
        name: "fake".into(),
        arguments: json!({}),
        provider_id: None,
        repair: None,
        provider_item: None,
        ran_by: inner.then(|| contract::events::RanBy {
            extension: "ext".into(),
            anchor: contract::events::Anchor::OuterCall(ActionId("a_outer".into())),
        }),
    })
}

fn inner_lines(crash: bool) -> Vec<Envelope> {
    let requested = inner_requested(false);
    let inner = inner_requested(true);
    let started = Event::ToolCallStarted(contract::events::ToolCallStarted {
        always_reviewed: false,
        declared: contract::shapes::DeclaredEffects {
            effects: vec![],
            reversible: true,
            paths: None,
            confined: false,
        },
        arguments: None,
        changed_by: None,
    });
    let done = Event::ToolCallCompleted(crate::completion::completed("outer result".into(), None));
    let inner_done = Event::ToolCallCompleted(crate::completion::completed(
        "secret inner result".into(),
        None,
    ));
    let mut lines = vec![
        line("tool_call_requested", &requested, Some("a_outer")),
        line("tool_call_requested", &inner, Some("a_inner")),
        line("tool_call_started", &started, Some("a_inner")),
    ];
    if !crash {
        lines.push(line("tool_call_completed", &inner_done, Some("a_inner")));
        lines.push(line("tool_call_completed", &done, Some("a_outer")));
    }
    lines
}

#[test]
fn live_and_rebuilt_conversations_exclude_inner_calls_and_their_results() {
    let lines = inner_lines(false);
    let mut live = Vec::new();
    let mut carry = crate::compaction::Carry::default();
    for line in &lines {
        render(
            &mut live,
            &Event::from_envelope(line).unwrap().unwrap(),
            line.action_id.as_ref(),
            "fake",
            &mut BTreeMap::new(),
            &mut carry,
            None,
        );
    }
    assert_eq!(live, super::rebuild(&lines, "fake").unwrap());
    assert_eq!(live.len(), 2);
    assert!(matches!(&live[0], Input::ToolCall { action_id, .. } if action_id.0 == "a_outer"));
    assert!(
        matches!(&live[1], Input::ToolResult { action_id, text, .. } if action_id.0 == "a_outer" && text == "outer result")
    );
    assert_eq!(carry.step.len(), 1);
    assert!(carry.inner.contains(&ActionId("a_inner".into())));
}

#[test]
fn a_crash_left_inner_call_gets_no_fixed_result() {
    let rebuilt = super::rebuild(&inner_lines(true), "fake").unwrap();
    assert_eq!(rebuilt.len(), 2);
    assert!(
        matches!(&rebuilt[1], Input::ToolResult { action_id, text, .. } if action_id.0 == "a_outer" && text == "It never ran.")
    );
}

#[test]
fn a_completion_not_requested_in_this_window_still_renders() {
    let done = Event::ToolCallCompleted(crate::completion::completed("standalone".into(), None));
    let rebuilt =
        super::rebuild(&[line("tool_call_completed", &done, Some("a_old"))], "fake").unwrap();
    assert_eq!(rebuilt.len(), 1);
    assert!(matches!(&rebuilt[0], Input::ToolResult { text, .. } if text == "standalone"));
}

#[test]
fn the_suspended_batch_excludes_inner_requests() {
    let mut lines = inner_lines(true);
    let permission = Event::PermissionRequested(contract::events::PermissionRequested {
        always_reviewed: false,
        request_id: contract::RequestId("r_1".into()),
        declared: contract::shapes::DeclaredEffects {
            effects: vec![],
            reversible: true,
            paths: None,
            confined: false,
        },
        step: contract::events::AskStep::StandingAsk {
            standing_rule: contract::events::StandingRule {
                scope: contract::events::RuleScope::Project,
                prefix: "".into(),
            },
        },
        arguments: None,
        changed_by: None,
    });
    lines.push(line("permission_requested", &permission, Some("a_outer")));
    for line in &mut lines {
        line.turn_id = Some(contract::TurnId("t_1".into()));
    }
    let exited = Event::FiberExited(contract::events::FiberExited {
        exit_code: 0,
        usage: Default::default(),
        final_message: None,
        error: None,
        suspended_on: Some(contract::RequestId("r_1".into())),
        questions: None,
    });
    lines.push(line("fiber_exited", &exited, None));
    let suspended = crate::resume::suspended(&lines).unwrap().unwrap();
    assert_eq!(suspended.batch.len(), 1);
    assert_eq!(suspended.batch[0].0.0, "a_outer");
}

#[test]
fn inner_control_never_changes_the_skills_or_compaction_step() {
    let mut lines = inner_lines(false);
    let mut done = crate::completion::completed("inner control".into(), None);
    done.control = Some(contract::events::Control {
        skill: Some(contract::events::SkillLoad {
            name: "inner".into(),
            path: "inner/SKILL.md".into(),
        }),
        compact: Some("inner note".into()),
        ..Default::default()
    });
    lines[3] = line(
        "tool_call_completed",
        &Event::ToolCallCompleted(done),
        Some("a_inner"),
    );
    let mut conversation = Vec::new();
    let mut carry = crate::compaction::Carry::default();
    let kept = contract::events::SkillLoad {
        name: "kept".into(),
        path: "kept/SKILL.md".into(),
    };
    carry.skills.push(kept.clone());
    let mut had = BTreeMap::new();
    for line in &lines {
        render(
            &mut conversation,
            &Event::from_envelope(line).unwrap().unwrap(),
            line.action_id.as_ref(),
            "fake",
            &mut had,
            &mut carry,
            None,
        );
    }
    assert_eq!(carry.skills, [kept]);
    assert!(carry.noted().is_empty());
    assert_eq!(carry.step.len(), 1);
    assert_eq!(carry.step[0].action.0, "a_outer");
}

#[test]
fn an_unfinished_inner_call_holds_no_job_notice_and_gets_no_fixed_result() {
    let mut lines = inner_lines(true);
    lines.push(line(
        "tool_call_completed",
        &Event::ToolCallCompleted(crate::completion::completed("outer done".into(), None)),
        Some("a_outer"),
    ));
    lines.push(line("job_completed", &completed("j_done"), None));
    let rebuilt = super::rebuild(&lines, "fake").unwrap();
    assert_eq!(rebuilt.len(), 3);
    assert!(
        matches!(&rebuilt[1], Input::ToolResult { action_id, text, .. } if action_id.0 == "a_outer" && text == "outer done")
    );
    assert!(matches!(&rebuilt[2], Input::User { text, .. } if text.contains("j_done")));
}

/// A `session_start` test opening message, rendered from its logged
/// fields only.
fn start_opening() -> Event {
    Event::OpeningMessage(OpeningMessage {
        global_instructions_omitted: false,
        environment: Environment {
            date: "2023-11-14".into(),
            os: "test-os".into(),
            arch: "test-arch".into(),
            shell: "/bin/sh".into(),
            workspace: "/w".into(),
            git: None,
            session_log: "/w/s_05c85dd431fb8428/events.jsonl".into(),
        },
        instruction_files: Vec::new(),
        extension_sections: Vec::new(),
        skills: Vec::new(),
        added_directories: Vec::new(),
    })
}

fn start_context(hook: &str, text: &str) -> Event {
    Event::ContextAdded(ContextAdded {
        text: text.into(),
        extension: "fiber.test/inbox".into(),
        hook: hook.into(),
    })
}

fn start_turn(text: &str) -> Event {
    Event::TurnStarted(TurnStarted {
        input: vec![InputItem::Message {
            content: vec![ContentPart::Text { text: text.into() }],
            sender: Sender {
                origin: Origin::Driver,
                command_id: None,
            },
            git: None,
            changed_by: None,
        }],
    })
}

/// Renders `events` live in order and rebuilds their lines: the two
/// agree, and the caller pins where each message landed.
fn live_and_rebuilt(staged: &[(&str, Event)]) -> Vec<Input> {
    let mut live = Vec::new();
    let mut had = BTreeMap::new();
    let mut carry = crate::compaction::Carry::default();
    for (_, event) in staged {
        render(
            &mut live,
            event,
            None,
            "fake/model-1",
            &mut had,
            &mut carry,
            None,
        );
    }
    let lines: Vec<Envelope> = staged
        .iter()
        .map(|(kind, event)| line(kind, event, None))
        .collect();
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(live, rebuilt, "live equals rebuild");
    rebuilt
}

#[test]
fn two_session_start_contexts_render_after_the_opening_in_order() {
    let conversation = live_and_rebuilt(&[
        ("turn_started", start_turn("early")),
        ("opening_message", start_opening()),
        ("context_added", start_context("session_start", "one")),
        ("context_added", start_context("session_start", "two")),
    ]);
    assert_eq!(conversation.len(), 4);
    assert!(matches!(&conversation[0], Input::User { .. }));
    assert_eq!(user_text(&conversation[1]), "one");
    assert_eq!(user_text(&conversation[2]), "two");
    assert_eq!(user_text(&conversation[3]), "early");
}

#[test]
fn a_turn_start_context_after_turn_started_appends() {
    let conversation = live_and_rebuilt(&[
        ("opening_message", start_opening()),
        ("turn_started", start_turn("early")),
        ("context_added", start_context("turn_start", "late")),
    ]);
    assert_eq!(conversation.len(), 3);
    assert_eq!(user_text(&conversation[1]), "early");
    assert_eq!(user_text(&conversation[2]), "late");
}

#[test]
fn a_session_start_context_after_fiber_started_appends() {
    let conversation = live_and_rebuilt(&[
        ("opening_message", start_opening()),
        ("turn_started", start_turn("early")),
        (
            "fiber_started",
            Event::FiberStarted(FiberStarted {
                version: "0.0.1".into(),
                resumed: true,
                gone: Vec::new(),
            }),
        ),
        ("context_added", start_context("session_start", "late")),
    ]);
    assert_eq!(conversation.len(), 3);
    assert_eq!(user_text(&conversation[1]), "early");
    assert_eq!(user_text(&conversation[2]), "late");
}

#[test]
fn a_before_message_context_after_an_opening_message_appends() {
    let conversation = live_and_rebuilt(&[
        ("turn_started", start_turn("early")),
        ("opening_message", start_opening()),
        ("context_added", start_context("before_message", "hooked")),
    ]);
    assert_eq!(conversation.len(), 3);
    assert_eq!(user_text(&conversation[1]), "early");
    assert_eq!(user_text(&conversation[2]), "hooked");
}

#[test]
fn a_durable_event_between_the_opening_and_a_context_clears_the_slot() {
    let conversation = live_and_rebuilt(&[
        ("turn_started", start_turn("early")),
        ("opening_message", start_opening()),
        (
            "reviewer_kept",
            Event::ReviewerKept(ReviewerKept {
                kept: Vec::new(),
                failed: None,
            }),
        ),
        ("context_added", start_context("session_start", "late")),
    ]);
    assert_eq!(conversation.len(), 3);
    assert_eq!(user_text(&conversation[1]), "early");
    assert_eq!(user_text(&conversation[2]), "late");
}

fn sent_line(seq: u64, kind: &str, event: &Event) -> Envelope {
    Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
        ts: 1,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: Some(Seq(seq)),
        payload: event.payload().unwrap(),
    }
}

fn sent_message_turn(text: &str) -> Event {
    Event::TurnStarted(TurnStarted {
        input: vec![InputItem::Message {
            content: vec![ContentPart::Text { text: text.into() }],
            sender: Sender {
                origin: Origin::Driver,
                command_id: None,
            },
            git: None,
            changed_by: None,
        }],
    })
}

fn sent_shell(command: &str, output: &str, process: contract::shapes::Process) -> Event {
    Event::ShellCommand(contract::events::ShellCommand {
        command_id: None,
        command: command.into(),
        output: output.into(),
        artifact: None,
        process,
    })
}

fn exited(code: Option<i32>, signal: Option<&str>) -> contract::shapes::Process {
    contract::shapes::Process {
        exit_code: code,
        signal: signal.map(str::to_owned),
        timed_out: false,
    }
}

fn shell_turn(seqs: &[u64]) -> Event {
    Event::TurnStarted(TurnStarted {
        input: seqs
            .iter()
            .map(|seq| InputItem::ShellCommand { seq: Seq(*seq) })
            .collect(),
    })
}

#[test]
fn a_sent_shell_renders_in_the_turn_that_names_it_and_not_before() {
    let lines = vec![
        sent_line(1, "turn_started", &sent_message_turn("first")),
        sent_line(
            2,
            "shell_command",
            &sent_shell("echo hi", "hi\n", exited(Some(0), None)),
        ),
        sent_line(3, "turn_started", &shell_turn(&[2])),
    ];
    let (conversation, _, _, carry) = super::rebuild_and_sent(
        &lines,
        "fake/model-1",
        &Default::default(),
        Default::default(),
    )
    .unwrap();
    assert_eq!(conversation.len(), 2);
    assert_eq!(user_text(&conversation[0]), "first");
    assert_eq!(user_text(&conversation[1]), "! echo hi\nhi");
    assert!(
        carry.pending().is_empty(),
        "a named line is released, never held twice"
    );
}

#[test]
fn a_sent_shell_between_turns_is_absent_from_the_first_turn() {
    let lines = vec![
        sent_line(1, "turn_started", &sent_message_turn("first")),
        sent_line(
            2,
            "assistant_message_started",
            &Event::AssistantMessageStarted(contract::events::Empty {}),
        ),
        sent_line(
            3,
            "text_completed",
            &Event::TextCompleted(contract::events::TextCompleted {
                text: "working".into(),
                provider_item: None,
            }),
        ),
        sent_line(
            4,
            "shell_command",
            &sent_shell("echo hi", "hi\n", exited(Some(0), None)),
        ),
        sent_line(5, "turn_started", &shell_turn(&[4])),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 3);
    assert_eq!(user_text(&rebuilt[0]), "first");
    assert!(
        matches!(&rebuilt[1], Input::Assistant { text, .. } if text == "working"),
        "the first turn's reply reads as before: {:?}",
        rebuilt[1]
    );
    assert_eq!(user_text(&rebuilt[2]), "! echo hi\nhi");
}

#[test]
fn two_sent_shells_render_in_seq_order() {
    let lines = vec![
        sent_line(1, "turn_started", &sent_message_turn("first")),
        sent_line(
            2,
            "shell_command",
            &sent_shell("echo b", "b\n", exited(Some(0), None)),
        ),
        sent_line(
            3,
            "shell_command",
            &sent_shell("echo a", "a\n", exited(Some(0), None)),
        ),
        sent_line(4, "turn_started", &shell_turn(&[2, 3])),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 3);
    assert_eq!(user_text(&rebuilt[1]), "! echo b\nb");
    assert_eq!(user_text(&rebuilt[2]), "! echo a\na");
}

#[test]
fn a_shell_item_naming_a_missing_seq_renders_nothing() {
    let lines = vec![
        sent_line(1, "turn_started", &sent_message_turn("first")),
        sent_line(2, "turn_started", &shell_turn(&[99])),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 1);
    assert_eq!(user_text(&rebuilt[0]), "first");
}

#[test]
fn a_sent_shell_shows_how_its_process_ended() {
    let lines = vec![
        sent_line(1, "turn_started", &sent_message_turn("first")),
        sent_line(
            2,
            "shell_command",
            &sent_shell("false", "no", exited(Some(2), None)),
        ),
        sent_line(
            3,
            "shell_command",
            &sent_shell("killed", "", exited(None, Some("SIGKILL"))),
        ),
        sent_line(
            4,
            "shell_command",
            &sent_shell("quiet", "", exited(Some(0), None)),
        ),
        sent_line(5, "turn_started", &shell_turn(&[2, 3, 4])),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(rebuilt.len(), 4);
    assert_eq!(user_text(&rebuilt[1]), "! false\nno\nexit 2");
    assert_eq!(user_text(&rebuilt[2]), "! killed\nsignal SIGKILL");
    assert_eq!(user_text(&rebuilt[3]), "! quiet");
}

#[test]
fn a_sent_shell_never_named_stays_held() {
    let lines = vec![
        sent_line(1, "turn_started", &sent_message_turn("first")),
        sent_line(
            2,
            "shell_command",
            &sent_shell("echo hi", "hi\n", exited(Some(0), None)),
        ),
    ];
    let (conversation, _, _, carry) = super::rebuild_and_sent(
        &lines,
        "fake/model-1",
        &Default::default(),
        Default::default(),
    )
    .unwrap();
    assert_eq!(conversation.len(), 1);
    assert_eq!(user_text(&conversation[0]), "first");
    assert_eq!(carry.pending(), vec![2]);
}

/// A compaction turn between turns: its `turn_started` holds only the
/// `compact` command.
fn kept_compaction_turn() -> Event {
    Event::TurnStarted(TurnStarted {
        input: vec![InputItem::Compaction {
            command_id: contract::CommandId("c_h".into()),
        }],
    })
}

fn kept_compaction_done(note: &str) -> Event {
    Event::CompactionCompleted(contract::events::CompactionCompleted {
        outcome: Outcome::Completed,
        error: None,
        note: Some(contract::events::Note::Hook {
            note_text: note.into(),
            extension: "fiber.test/note".into(),
        }),
        tokens_before: 1000,
        instructions: None,
    })
}

fn kept_of(keys: &[(u64, u64)]) -> Event {
    Event::ReviewerKept(ReviewerKept {
        kept: keys
            .iter()
            .map(|&(seq, item)| contract::events::KeptMessage {
                seq: Seq(seq),
                item,
            })
            .collect(),
        failed: None,
    })
}

/// Renders the `(seq, kind, event)` lines live, each under its own `seq`,
/// and rebuilds them: the conversation and the render state agree, and the
/// caller pins what the conversation holds.
fn kept_run(staged: &[(u64, &str, Event)]) -> (Vec<Input>, crate::compaction::Carry) {
    let mut live = Vec::new();
    let mut had = BTreeMap::new();
    let mut carry = crate::compaction::Carry::default();
    for (seq, _, event) in staged {
        let was_summary = carry.in_summary();
        carry.observe_reviewed(event, None, Some(Seq(*seq)), was_summary);
        render(
            &mut live,
            event,
            None,
            "fake/model-1",
            &mut had,
            &mut carry,
            Some(Seq(*seq)),
        );
    }
    let lines: Vec<Envelope> = staged
        .iter()
        .map(|(seq, kind, event)| sent_line(*seq, kind, event))
        .collect();
    let (rebuilt, _, held, rebuilt_carry) = super::rebuild_and_sent(
        &lines,
        "fake/model-1",
        &Default::default(),
        Default::default(),
    )
    .unwrap();
    assert!(held.is_empty());
    assert_eq!(live, rebuilt, "live equals rebuild");
    assert_eq!(carry, rebuilt_carry, "live carry equals rebuilt carry");
    (rebuilt, carry)
}

fn texts(conversation: &[Input]) -> Vec<&str> {
    conversation.iter().map(user_text).collect()
}

/// The texts after the opening message, which must come first.
fn after_opening(conversation: &[Input]) -> Vec<&str> {
    let texts = texts(conversation);
    assert!(texts[0].starts_with("This message is from Fiber"));
    texts[1..].to_vec()
}

#[test]
fn a_kept_message_sits_between_the_opening_and_the_carried_input() {
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("read-only")),
        (7, "turn_started", kept_compaction_turn()),
        (8, "compaction_completed", kept_compaction_done("NOTE")),
        (9, "opening_message", start_opening()),
        (10, "reviewer_kept", kept_of(&[(6, 0)])),
    ]);
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — kept message in its earlier block (item 4: "each in its own labelled block"), then the note (item 6: "The compaction note").
    assert_eq!(
        after_opening(&conversation),
        [
            "The person's earlier message:\nThe person: read-only",
            "NOTE"
        ]
    );
}

#[test]
fn kept_messages_go_in_oldest_first_order() {
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("A")),
        (12, "turn_started", start_turn("B")),
        (13, "turn_started", kept_compaction_turn()),
        (14, "compaction_completed", kept_compaction_done("NOTE")),
        (15, "opening_message", start_opening()),
        (16, "reviewer_kept", kept_of(&[(6, 0), (12, 0)])),
    ]);
    // `docs/compaction.md`, "What the model sees after a compaction", item 4: "The person's earlier messages that still bind, oldest first, each in its own labelled block"; then the note (item 6: "The compaction note").
    assert_eq!(
        after_opening(&conversation),
        [
            "The person's earlier message:\nThe person: A",
            "The person's earlier message:\nThe person: B",
            "NOTE"
        ]
    );
}

#[test]
fn a_session_opening_arms_no_kept_slot() {
    let (conversation, carry) = kept_run(&[
        (5, "opening_message", start_opening()),
        (6, "turn_started", start_turn("read-only")),
        (7, "reviewer_kept", kept_of(&[(6, 0)])),
    ]);
    assert_eq!(after_opening(&conversation), ["read-only"]);
    assert_eq!(carry.input_at, None);
}

#[test]
fn a_kept_message_follows_the_session_start_context() {
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("read-only")),
        (7, "turn_started", kept_compaction_turn()),
        (8, "compaction_completed", kept_compaction_done("NOTE")),
        (9, "opening_message", start_opening()),
        (10, "context_added", start_context("session_start", "ctx")),
        (11, "reviewer_kept", kept_of(&[(6, 0)])),
    ]);
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — session_start context (item 3), kept message in its earlier block (item 4), then the note (item 6).
    assert_eq!(
        after_opening(&conversation),
        [
            "ctx",
            "The person's earlier message:\nThe person: read-only",
            "NOTE"
        ]
    );
}

#[test]
fn a_context_that_is_not_session_start_leaves_the_kept_spot_alone() {
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("read-only")),
        (7, "turn_started", kept_compaction_turn()),
        (8, "compaction_completed", kept_compaction_done("NOTE")),
        (9, "opening_message", start_opening()),
        (10, "context_added", start_context("before_message", "late")),
        (11, "reviewer_kept", kept_of(&[(6, 0)])),
    ]);
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — kept message in its earlier block (item 4), the note (item 6); what follows is ordinary context ("Everything after that boundary in the log follows as usual.").
    assert_eq!(
        after_opening(&conversation),
        [
            "The person's earlier message:\nThe person: read-only",
            "NOTE",
            "late"
        ]
    );
}

#[test]
fn a_kept_message_of_this_turn_is_not_repeated() {
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("read-only")),
        (29, "turn_started", start_turn("this turn")),
        (30, "compaction_completed", kept_compaction_done("NOTE")),
        (31, "opening_message", start_opening()),
        (32, "reviewer_kept", kept_of(&[(6, 0), (29, 0)])),
    ]);
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — kept earlier message (item 4), this turn's input in a new-message block (item 5: a kept message from this turn "appears once, as part of this turn's input"), then the note (item 6).
    assert_eq!(
        after_opening(&conversation),
        [
            "The person's earlier message:\nThe person: read-only",
            "The person's new message:\nthis turn",
            "NOTE"
        ]
    );
}

#[test]
fn a_parent_message_sharing_a_key_with_this_turn_is_still_kept() {
    // A fork's log counts `seq` from its own start, so a parent's message
    // and this turn's can share `{seq, item}`; the reviewer keeps both.
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("parent: read-only")),
        (6, "turn_started", start_turn("child")),
        (7, "compaction_completed", kept_compaction_done("NOTE")),
        (8, "opening_message", start_opening()),
        (9, "reviewer_kept", kept_of(&[(6, 0)])),
    ]);
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — kept earlier message (item 4), this turn's input in a new-message block (item 5: a kept message from this turn "appears once, as part of this turn's input"), then the note (item 6).
    assert_eq!(
        after_opening(&conversation),
        [
            "The person's earlier message:\nThe person: parent: read-only",
            "The person's new message:\nchild",
            "NOTE"
        ]
    );
}

#[test]
fn a_second_compaction_in_the_same_turn_does_not_repeat_this_turns_message() {
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("A")),
        (12, "turn_started", start_turn("B")),
        (13, "compaction_completed", kept_compaction_done("NOTE 1")),
        (14, "opening_message", start_opening()),
        (15, "reviewer_kept", kept_of(&[(12, 0)])),
        (16, "compaction_completed", kept_compaction_done("NOTE 2")),
        (17, "opening_message", start_opening()),
        (18, "reviewer_kept", kept_of(&[(12, 0)])),
    ]);
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5), then the note (item 6).
    assert_eq!(
        after_opening(&conversation),
        ["The person's new message:\nB", "NOTE 2"]
    );
}

#[test]
fn a_message_in_a_rewind_summary_turn_is_not_kept() {
    let summary = Event::TurnStarted(TurnStarted {
        input: vec![
            InputItem::Rewind {
                command_id: contract::CommandId("c_r".into()),
            },
            InputItem::Message {
                content: vec![ContentPart::Text {
                    text: "summarise".into(),
                }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: None,
                },
                git: None,
                changed_by: None,
            },
        ],
    });
    let steering = Event::SteeringApplied(contract::events::SteeringApplied {
        content: vec![ContentPart::Text {
            text: "steered".into(),
        }],
        sender: Sender {
            origin: Origin::Driver,
            command_id: None,
        },
        git: None,
        changed_by: None,
    });
    let completed = Event::TurnCompleted(contract::events::TurnCompleted {
        outcome: contract::events::TurnOutcome::Completed,
        error: None,
        questions: None,
    });
    let (conversation, carry) = kept_run(&[
        (6, "turn_started", summary),
        (7, "steering_applied", steering),
        (8, "turn_completed", completed),
        (9, "turn_started", kept_compaction_turn()),
        (10, "compaction_completed", kept_compaction_done("NOTE")),
        (11, "opening_message", start_opening()),
        (12, "reviewer_kept", kept_of(&[(6, 1), (7, 0)])),
    ]);
    assert_eq!(after_opening(&conversation), ["NOTE"]);
    // `docs/compaction.md`, "What the model sees after a compaction", item 4 holds "The person's earlier messages that still bind": the summary turn's message is none of them, so the index stays empty.
    assert!(carry.reviewed.is_empty());
}

#[test]
fn a_steering_message_outside_a_rewind_summary_is_kept_and_carried() {
    let steer = |origin, text: &str| {
        Event::SteeringApplied(contract::events::SteeringApplied {
            content: vec![ContentPart::Text { text: text.into() }],
            sender: Sender {
                origin,
                command_id: None,
            },
            git: None,
            changed_by: None,
        })
    };
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("A")),
        (7, "steering_applied", steer(Origin::Driver, "steered")),
        (
            8,
            "steering_applied",
            steer(
                Origin::Extension {
                    extension: "fiber.test/ext".into(),
                },
                "from an extension",
            ),
        ),
        (9, "turn_started", kept_compaction_turn()),
        (10, "compaction_completed", kept_compaction_done("NOTE")),
        (11, "opening_message", start_opening()),
        (12, "reviewer_kept", kept_of(&[(7, 0), (8, 0)])),
    ]);
    // The driver's steering is carried; the extension's is not the
    // person's, so naming it keeps nothing.
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — kept steering message in its earlier block (item 4), then the note (item 6).
    assert_eq!(
        after_opening(&conversation),
        ["The person's earlier message:\nThe person: steered", "NOTE"]
    );
}

#[test]
fn a_second_compaction_keeps_only_what_the_first_kept() {
    let (conversation, carry) = kept_run(&[
        (6, "turn_started", start_turn("A")),
        (12, "turn_started", start_turn("B")),
        (13, "turn_started", kept_compaction_turn()),
        (14, "compaction_completed", kept_compaction_done("NOTE 1")),
        (15, "opening_message", start_opening()),
        (16, "reviewer_kept", kept_of(&[(6, 0)])),
        (17, "turn_started", kept_compaction_turn()),
        (18, "compaction_completed", kept_compaction_done("NOTE 2")),
        (19, "opening_message", start_opening()),
        (20, "reviewer_kept", kept_of(&[(12, 0)])),
    ]);
    // B was dropped at the first selection: the second names a message the
    // index no longer holds, and carries nothing.
    assert_eq!(after_opening(&conversation), ["NOTE 2"]);
    // `docs/compaction.md`, "What the model sees after a compaction", item 4: "They are the `reviewer_kept` selection unchanged" — the second selection names only the dropped message, so the index keeps nothing.
    assert!(carry.reviewed.is_empty());
}

#[test]
fn a_kept_key_naming_no_message_inserts_nothing() {
    let (conversation, _) = kept_run(&[
        (6, "turn_started", start_turn("A")),
        (7, "turn_started", kept_compaction_turn()),
        (8, "compaction_completed", kept_compaction_done("NOTE")),
        (9, "opening_message", start_opening()),
        (10, "reviewer_kept", kept_of(&[(99, 0), (6, 3)])),
    ]);
    assert_eq!(after_opening(&conversation), ["NOTE"]);
}

fn completed_line(action: &str) -> Envelope {
    let event = Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status: contract::events::CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: Vec::new(),
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: None,
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    });
    line("tool_call_completed", &event, Some(action))
}

/// A line of `kind` whose payload reads as no event.
fn unreadable_line(kind: &str) -> Envelope {
    let mut broken = line(
        kind,
        &Event::TurnStarted(TurnStarted { input: Vec::new() }),
        None,
    );
    broken.kind = EventKind::from_name(kind);
    broken.payload = serde_json::Map::from_iter([("input".to_owned(), json!("not a list"))]);
    broken
}

#[test]
fn completed_actions_collects_the_completions_and_parses_no_other_kind() {
    let lines = [
        unreadable_line("turn_started"),
        completed_line("a_1"),
        unreadable_line("usage_recorded"),
        completed_line("a_2"),
    ];
    let completed = super::completed_actions(&lines).unwrap();
    assert_eq!(
        completed,
        std::collections::HashSet::from([ActionId("a_1".into()), ActionId("a_2".into())])
    );
}

#[test]
fn completed_actions_fails_a_completion_that_does_not_read() {
    let lines = [
        completed_line("a_1"),
        unreadable_line("tool_call_completed"),
    ];
    assert!(matches!(
        super::completed_actions(&lines),
        Err(crate::Error::Unreadable(_))
    ));
}

#[test]
fn completed_actions_skips_a_completion_with_no_action() {
    let mut anonymous = completed_line("a_1");
    anonymous.action_id = None;
    let completed = super::completed_actions(&[anonymous]).unwrap();
    assert!(completed.is_empty());
}

#[test]
fn directory_added_renders_the_add_message_and_rebuilds_it_from_the_log() {
    let event = Event::DirectoryAdded(contract::events::DirectoryAdded {
        path: "/shared".into(),
        inherited: false,
    });
    let mut conversation = Vec::new();
    render(
        &mut conversation,
        &event,
        None,
        "fake/model-1",
        &mut BTreeMap::new(),
        &mut crate::compaction::Carry::default(),
        Some(Seq(3)),
    );
    assert_eq!(conversation.len(), 1);
    let text = user_text(&conversation[0]);
    assert!(text.contains("/shared"), "{text}");
    // A resume replays the message from the event alone, so a crash
    // before the acknowledgement loses nothing.
    let rebuilt = super::rebuild(&[line("directory_added", &event, None)], "fake/model-1").unwrap();
    assert_eq!(rebuilt, conversation);
}

#[test]
fn inherited_directory_added_is_not_a_separate_user_message() {
    let event = Event::DirectoryAdded(contract::events::DirectoryAdded {
        path: "/shared".into(),
        inherited: true,
    });
    let rebuilt = super::rebuild(&[line("directory_added", &event, None)], "fake/model-1").unwrap();
    assert!(
        rebuilt.is_empty(),
        "the opening already lists this inherited root"
    );
}

#[test]
fn a_rebuilt_conversation_lists_the_added_folders_and_keeps_the_add_message() {
    let opening = Event::OpeningMessage(OpeningMessage {
        global_instructions_omitted: false,
        environment: Environment {
            date: "2023-11-14".into(),
            os: "test-os".into(),
            arch: "test-arch".into(),
            shell: "/bin/sh".into(),
            workspace: "/w".into(),
            git: None,
            session_log: "/w/s_05c85dd431fb8428/events.jsonl".into(),
        },
        instruction_files: Vec::new(),
        extension_sections: Vec::new(),
        skills: Vec::new(),
        added_directories: vec!["/shared".into()],
    });
    let added = Event::DirectoryAdded(contract::events::DirectoryAdded {
        path: "/shared".into(),
        inherited: false,
    });
    let rebuilt = super::rebuild(
        &[
            line("opening_message", &opening, None),
            line("directory_added", &added, None),
        ],
        "fake/model-1",
    )
    .unwrap();
    assert_eq!(rebuilt.len(), 2);
    // The compaction's opening message lists the folded folders.
    let text = user_text(&rebuilt[0]);
    assert!(text.contains("- /shared"), "{text}");
    // The event-derived add message stays visible to the consumer.
    let added_text = user_text(&rebuilt[1]);
    assert!(added_text.contains("/shared"), "{added_text}");
}

#[test]
fn a_failed_result_with_text_keeps_its_own_text() {
    let requested = Event::ToolCallRequested(ToolCallRequested {
        name: "mcp__fx__echo".into(),
        arguments: json!({}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    });
    let completed = Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status: contract::events::CallStatus::Failed,
        reason: None,
        error: Some(contract::shapes::Failure {
            code: contract::ErrorCode::ToolError,
            message: "tool failed".into(),
            retry_after_ms: None,
            provider: None,
        }),
        process: None,
        content: vec![contract::shapes::ContentPart::Text {
            text: "no such thing".into(),
        }],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: None,
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    });
    let lines = vec![
        line("tool_call_requested", &requested, Some("a_1")),
        line("tool_call_completed", &completed, Some("a_1")),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    let result = rebuilt
        .iter()
        .find_map(|input| match input {
            Input::ToolResult {
                action_id,
                text,
                is_error,
                ..
            } => (action_id.0 == "a_1").then(|| (text.clone(), *is_error)),
            Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .expect("the rebuilt conversation holds the failed result");
    assert!(result.1);
    assert_eq!(result.0, "no such thing");
}

#[test]
fn a_resumed_log_holding_a_failed_empty_result_sends_its_error_message() {
    let requested = Event::ToolCallRequested(ToolCallRequested {
        name: "mcp__fx__hang".into(),
        arguments: json!({}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    });
    let completed = Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status: contract::events::CallStatus::Failed,
        reason: None,
        error: Some(contract::shapes::Failure {
            code: contract::ErrorCode::Timeout,
            message: "The MCP server `fx` did not answer `hang` within 200 ms.".into(),
            retry_after_ms: None,
            provider: None,
        }),
        process: None,
        content: Vec::new(),
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: None,
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    });
    let lines = vec![
        line("tool_call_requested", &requested, Some("a_1")),
        line("tool_call_completed", &completed, Some("a_1")),
        line(
            "fiber_started",
            &Event::FiberStarted(FiberStarted {
                version: "0.0.0".into(),
                resumed: true,
                gone: Vec::new(),
            }),
            None,
        ),
    ];
    let rebuilt = super::rebuild(&lines, "fake/model-1").unwrap();
    let result = rebuilt
        .iter()
        .find_map(|input| match input {
            Input::ToolResult {
                action_id,
                text,
                is_error,
                ..
            } => (action_id.0 == "a_1").then(|| (text.clone(), *is_error)),
            Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolCall { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .expect("the rebuilt conversation holds the failed result");
    assert!(result.1);
    assert_eq!(
        result.0,
        "The MCP server `fx` did not answer `hang` within 200 ms."
    );
}
