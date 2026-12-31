//! Tests for the rewind note: what the session's tools did after the point,
//! read from the logged effects only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs;
use std::path::Path;

use contract::events::{
    CompactionCompleted, CompactionStarted, CompactionTrigger, Empty, Environment, Event,
    EventKind, FiberStarted, InputItem, Note, OpeningMessage, Outcome, TextCompleted,
    ToolCallRequested, ToolCallStarted, TurnStarted, Variables, VariablesSource,
};
use contract::shapes::{ContentPart, DeclaredEffects, Effect, Origin, Sender};
use contract::{ActionId, Envelope, SCHEMA_VERSION, Seq, SessionId};
use fakes::NoRules;
use serde_json::{Value, json};

use super::*;

#[test]
fn fork_workspace_is_the_exact_paragraph_and_does_not_refill_paths() {
    assert_eq!(
        fork_workspace("/fork/{parent_workspace}", "/parent/{workspace}"),
        "Your workspace is /fork/{parent_workspace}, a worktree of /parent/{workspace}. Paths above under /parent/{workspace} are at the same place under yours; work only in yours."
    );
    let notice = fork_workspace("/fork", "/parent");
    let task = fork_task(
        &SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID"),
        1,
        "check it",
        &notice,
        true,
    );
    assert!(
        task.contains(&format!("\n\n{notice}\n\nNobody is present")),
        "{task}"
    );
    assert!(task.ends_with("Your task:\n\ncheck it"));
    assert_eq!(task.matches(&notice).count(), 1);
}

#[test]
fn fork_task_is_the_ruled_message_with_the_unattended_paragraph() {
    assert_eq!(
        fork_task(
            &SessionId::parse("s_1488584fef15f5d5").expect("canonical session ID"),
            1,
            "check it",
            "",
            true
        ),
        "Fiber: you are a fork of session s_1488584fef15f5d5, started at delegate depth 1. The conversation above is your parent's, up to the point where it called `delegate_fork`. From here you work alone, and your final message goes back to your parent. Jobs started above belong to your parent, not to you.\n\nNobody is present to answer questions in this session. Work through to the end on your own judgment, and state every assumption you made in your final reply. Ask with `ask_user` only when you cannot go on without an answer: asking ends the run, and the caller answers by resuming the session.\n\nYour task:\n\ncheck it"
    );
}

#[test]
fn fork_task_names_its_depth() {
    assert!(
        fork_task(
            &SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID"),
            2,
            "check it",
            "",
            true
        )
        .contains("started at delegate depth 2.")
    );
}

#[test]
fn fork_task_leaves_braces_in_the_prompt_alone() {
    let text = fork_task(
        &SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID"),
        1,
        "use {depth} and {unattended} and {prompt}",
        "",
        true,
    );
    assert!(text.ends_with("Your task:\n\nuse {depth} and {unattended} and {prompt}"));
    assert_eq!(text.matches("Your task:").count(), 1);
}

#[test]
fn fork_task_leaves_out_ask_user_when_it_is_off() {
    let task = fork_task(
        &SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID"),
        1,
        "check it",
        "",
        false,
    );
    assert!(
        task.contains("in your final reply.\n\nYour task:"),
        "{task}"
    );
    assert!(!task.contains("ask_user"), "{task}");
}

fn requested(name: &str, arguments: Value) -> Event {
    Event::ToolCallRequested(ToolCallRequested {
        name: name.to_owned(),
        arguments,
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    })
}

fn started(effects: Vec<Effect>, paths: Option<Vec<&str>>, arguments: Option<Value>) -> Event {
    Event::ToolCallStarted(ToolCallStarted {
        always_reviewed: false,
        declared: DeclaredEffects {
            effects,
            reversible: true,
            paths: paths.map(|paths| paths.into_iter().map(str::to_owned).collect()),
            confined: false,
        },
        arguments: arguments.and_then(|arguments| match arguments {
            Value::Object(map) => Some(map),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_) => None,
        }),
        changed_by: None,
    })
}

fn envelope(seq: u64, action: &str, event: &Event) -> Envelope {
    Envelope {
        kind: EventKind::from_name(event.kind()),
        session_id: SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
        ts: 1_759_150_000_000 + seq,
        schema_version: SCHEMA_VERSION,
        turn_id: None,
        action_id: Some(ActionId(action.to_owned())),
        seq: Some(Seq(seq)),
        payload: event.payload().unwrap(),
    }
}

fn write_log(dir: &Path, lines: &[Envelope]) {
    fs::create_dir_all(dir).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(&serde_json::to_string(line).unwrap());
        text.push('\n');
    }
    fs::write(dir.join("events.jsonl"), text).unwrap();
}

/// One call after the point: its action, the tool's name, the requested
/// arguments, its effects, its paths, and the arguments that ran, when a
/// hook rewrote them.
type Call<'a> = (
    &'a str,
    &'a str,
    Value,
    Vec<Effect>,
    Option<Vec<&'a str>>,
    Option<Value>,
);

/// `tool_call_requested` lines by action, with `started` lines after the
/// point in `calls`.
fn log_with(dir: &Path, calls: &[Call<'_>]) {
    let mut lines = vec![envelope(
        0,
        "a_0",
        &Event::SessionStarted(contract::events::SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                "/w".to_owned(),
                contract::events::Variables {
                    path: "/usr/bin".to_owned(),
                    names: Vec::new(),
                    source: contract::events::VariablesSource::Inherited,
                },
            )
        }),
    )];
    for (index, (action, name, arguments, effects, paths, ran)) in calls.iter().enumerate() {
        let seq = u64::try_from(index).unwrap() + 1;
        lines.push(envelope(seq, action, &requested(name, arguments.clone())));
        lines.push(envelope(
            seq + 100,
            action,
            &started(effects.clone(), paths.clone(), ran.clone()),
        ));
    }
    write_log(dir, &lines);
}

fn note_for(calls: &[Call<'_>]) -> String {
    let home = fakes::TempDir::new("loop-rewind-note");
    let dir = home.path().join("s_77ceec1a9c3f6d4a");
    log_with(&dir, calls);
    rewind_note(&dir, Seq(100)).unwrap()
}

#[test]
fn no_tool_call_after_the_point_names_nothing() {
    let note = note_for(&[(
        "a_1",
        "read",
        json!({"city": "Paris"}),
        vec![Effect::Reads],
        None,
        None,
    )]);
    assert!(note.contains("No file was written and no command was run after this point."));
}

#[test]
fn paths_written_after_the_point_are_listed() {
    let note = note_for(&[(
        "a_1",
        "write",
        json!({"city": "Paris"}),
        vec![Effect::Writes],
        Some(vec!["/w/a.txt"]),
        None,
    )]);
    assert!(note.contains("Files written after this point:\n- /w/a.txt"));
    assert!(!note.contains("Commands run"));
}

#[test]
fn commands_run_after_the_point_are_listed_with_their_arguments() {
    let note = note_for(&[(
        "a_1",
        "shell",
        json!({"command": "make"}),
        vec![Effect::Executes],
        None,
        None,
    )]);
    assert!(note.contains("Commands run after this point that may have changed files:"));
    assert!(note.contains(r#"- shell: {"command":"make"}"#));
    assert!(!note.contains("Files written"));
}

#[test]
fn written_paths_and_commands_join_with_a_blank_line() {
    let note = note_for(&[
        (
            "a_1",
            "write",
            json!({"city": "Paris"}),
            vec![Effect::Writes],
            Some(vec!["/w/a.txt"]),
            None,
        ),
        (
            "a_2",
            "shell",
            json!({"command": "make"}),
            vec![Effect::Executes],
            None,
            None,
        ),
    ]);
    assert!(note.contains("- /w/a.txt\n\nCommands run after this point"));
}

#[test]
fn duplicate_paths_are_kept_once_in_first_seen_order() {
    let note = note_for(&[
        (
            "a_1",
            "write",
            json!({"city": "Paris"}),
            vec![Effect::Writes],
            Some(vec!["/w/b.txt", "/w/a.txt"]),
            None,
        ),
        (
            "a_2",
            "write",
            json!({"city": "Paris"}),
            vec![Effect::Writes],
            Some(vec!["/w/a.txt", "/w/c.txt"]),
            None,
        ),
    ]);
    assert!(note.contains("- /w/b.txt\n- /w/a.txt\n- /w/c.txt"));
}

#[test]
fn a_writes_call_with_no_paths_is_listed_with_the_commands() {
    let note = note_for(&[(
        "a_1",
        "write",
        json!({"city": "Paris"}),
        vec![Effect::Writes],
        None,
        None,
    )]);
    assert!(note.contains(r#"- write: {"city":"Paris"}"#));
    assert!(!note.contains("Files written"));
}

#[test]
fn a_writes_call_with_an_empty_path_list_is_listed_like_one_with_none() {
    // Empty `paths` names no file, so the call is listed with the commands,
    // as a call with no `paths` is. A non-empty list is listed by path.
    let call = |paths: Option<Vec<&str>>| {
        note_for(&[(
            "a_1",
            "write",
            json!({"city": "Paris"}),
            vec![Effect::Writes],
            paths,
            None,
        )])
    };
    let empty = call(Some(Vec::new()));
    assert_eq!(empty, call(None));
    assert!(empty.contains(r#"- write: {"city":"Paris"}"#));
    assert_ne!(empty, call(Some(vec!["/w/a.txt"])));
}

#[test]
fn hook_rewritten_arguments_win_over_the_requested_ones() {
    let note = note_for(&[(
        "a_1",
        "shell",
        json!({"command": "make check"}),
        vec![Effect::Executes],
        None,
        Some(json!({"command": "make"})),
    )]);
    assert!(note.contains(r#"- shell: {"command":"make"}"#));
    assert!(!note.contains("make check"));
}

#[test]
fn a_call_before_the_point_is_not_listed() {
    let home = fakes::TempDir::new("loop-rewind-note-point");
    let dir = home.path().join("s_77ceec1a9c3f6d4a");
    log_with(
        &dir,
        &[(
            "a_1",
            "shell",
            json!({"command": "make"}),
            vec![Effect::Executes],
            None,
            None,
        )],
    );
    let note = rewind_note(&dir, Seq(101)).unwrap();
    assert!(note.contains("No file was written and no command was run after this point."));
}

#[test]
fn a_rewound_loop_takes_its_thinking_and_its_trigger_from_the_logged_build() {
    // The build's thinking level is the session's own choice, and the
    // trigger is set without waiting for a preamble build that never
    // comes.
    use contract::events::{
        CacheLifetime, PreambleBuilt, PreambleReason, SessionStarted, Variables, VariablesSource,
    };
    let root = fakes::TempDir::new("loop-rewound-trigger");
    let home = root.path().to_path_buf();
    let parent = home.join("s_1488584fef15f5d5");
    std::fs::create_dir_all(&parent).unwrap();
    let line = |kind: &str, seq: u64, event: &Event| Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId::parse("s_1488584fef15f5d5").expect("canonical session ID"),
        ts: 1_759_150_000_000 + seq,
        schema_version: SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: Some(Seq(seq)),
        payload: event.payload().unwrap(),
    };
    let built = Event::PreambleBuilt(PreambleBuilt {
        built_in_off: false,
        script_only: Vec::new(),
        reason: PreambleReason::Start,
        model: "fake/model-1".to_owned(),
        context_window: 200_000,
        trigger_at: None,
        budget: None,
        thinking: Some("high".to_owned()),
        tool_choice: "auto".to_owned(),
        cache_lifetime: CacheLifetime::OneHour,
        credential: None,
        system_prompt: String::new(),
        tools: Vec::new(),
        replaced: Vec::new(),
    });
    let mut text = serde_json::to_string(&line(
        "session_started",
        0,
        &Event::SessionStarted(SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                "/w".to_owned(),
                Variables {
                    path: "/usr/bin".to_owned(),
                    names: Vec::new(),
                    source: VariablesSource::Inherited,
                },
            )
        }),
    ))
    .unwrap();
    text.push('\n');
    text.push_str(&serde_json::to_string(&line("preamble_built", 1, &built)).unwrap());
    text.push('\n');
    std::fs::write(parent.join("events.jsonl"), text).unwrap();
    let clock = fakes::clock::FakeClock::new();
    let log = std::sync::Arc::new(
        log::Log::create(
            &home,
            SessionId::parse("s_cb4c4235214a0fad").expect("canonical session ID"),
            clock.clone(),
        )
        .unwrap(),
    );
    let dir = log.dir().to_path_buf();
    let clock: std::sync::Arc<dyn contract::clock::Clock> = clock;
    let mut prompt = crate::PromptInputs::new(
        home.clone(),
        "/bin/sh".to_owned(),
        dir.join("events.jsonl").display().to_string(),
        clock,
        100_000,
    );
    prompt.credential = Some("work".to_owned());
    let (tx, rx) = std::sync::mpsc::channel();
    let _tx = tx;
    let rules: std::sync::Arc<dyn contract::rules::Rules> = std::sync::Arc::new(NoRules);
    let looped = Loop::rewound(
        crate::Session {
            log,
            provider: std::sync::Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: crate::Model {
                reference: "fake/model-1".to_owned(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: home.display().to_string(),
                credentials: home.clone(),
                credential_files: Vec::new(),
                rules,
            },
        },
        Rewound {
            factory: None,
            overrides: Vec::new(),
            from: contract::shapes::Point {
                session_id: SessionId::parse("s_1488584fef15f5d5").expect("canonical session ID"),
                seq: Seq(1),
                project: None,
            },
            worktree: None,
            how: Continuation::Rewind {
                note: String::new(),
                summary: None,
                name: None,
            },
        },
    )
    .unwrap();
    assert_eq!(looped.chosen, Some(contract::ThinkingLevel::High));
    // The default compaction settings against a 100,000-token window: the
    // window fraction loses to the token trigger.
    assert_eq!(looped.compaction.trigger_at, Some(70_000));
}

#[test]
fn a_rewound_loop_writes_no_model_changed_for_a_later_label_switch() {
    // The fold sees a credential `model_changed` after the point, but the
    // rewound session continues the logged build verbatim, so it writes no
    // `model_changed` (`docs/events.md`, "Rewind").
    use contract::events::{
        CacheLifetime, ModelChanged, ModelSettings, PreambleBuilt, PreambleReason, SessionStarted,
        SwitchSource, Variables, VariablesSource,
    };
    let root = fakes::TempDir::new("loop-rewound-credential");
    let home = root.path().to_path_buf();
    let parent = home.join("s_1488584fef15f5d5");
    std::fs::create_dir_all(&parent).unwrap();
    let line = |kind: &str, seq: u64, event: &Event| Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId::parse("s_1488584fef15f5d5").expect("canonical session ID"),
        ts: 1_759_150_000_000 + seq,
        schema_version: SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: Some(Seq(seq)),
        payload: event.payload().unwrap(),
    };
    let built = Event::PreambleBuilt(PreambleBuilt {
        built_in_off: false,
        script_only: Vec::new(),
        reason: PreambleReason::Start,
        model: "fake/model-1".to_owned(),
        context_window: 200_000,
        trigger_at: None,
        budget: None,
        thinking: None,
        tool_choice: "auto".to_owned(),
        cache_lifetime: CacheLifetime::OneHour,
        credential: Some("work".to_owned()),
        system_prompt: String::new(),
        tools: Vec::new(),
        replaced: Vec::new(),
    });
    let switched = Event::ModelChanged(ModelChanged {
        before: ModelSettings {
            model: "fake/model-1".to_owned(),
            thinking: None,
            cache_lifetime: CacheLifetime::OneHour,
            credential: Some("work".to_owned()),
        },
        after: ModelSettings {
            model: "fake/model-1".to_owned(),
            thinking: None,
            cache_lifetime: CacheLifetime::OneHour,
            credential: Some("home".to_owned()),
        },
        source: SwitchSource::Driver,
    });
    let mut text = serde_json::to_string(&line(
        "session_started",
        0,
        &Event::SessionStarted(SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                "/w".to_owned(),
                Variables {
                    path: "/usr/bin".to_owned(),
                    names: Vec::new(),
                    source: VariablesSource::Inherited,
                },
            )
        }),
    ))
    .unwrap();
    text.push('\n');
    text.push_str(&serde_json::to_string(&line("preamble_built", 1, &built)).unwrap());
    text.push('\n');
    text.push_str(&serde_json::to_string(&line("model_changed", 2, &switched)).unwrap());
    text.push('\n');
    std::fs::write(parent.join("events.jsonl"), text).unwrap();
    let clock = fakes::clock::FakeClock::new();
    let log = std::sync::Arc::new(
        log::Log::create(
            &home,
            SessionId::parse("s_cb4c4235214a0fad").expect("canonical session ID"),
            clock.clone(),
        )
        .unwrap(),
    );
    let dir = log.dir().to_path_buf();
    let clock: std::sync::Arc<dyn contract::clock::Clock> = clock;
    let mut prompt = crate::PromptInputs::new(
        home.clone(),
        "/bin/sh".to_owned(),
        dir.join("events.jsonl").display().to_string(),
        clock,
        100_000,
    );
    prompt.credential = Some("work".to_owned());
    let (tx, rx) = std::sync::mpsc::channel();
    let _tx = tx;
    let rules: std::sync::Arc<dyn contract::rules::Rules> = std::sync::Arc::new(NoRules);
    Loop::rewound(
        crate::Session {
            log,
            provider: std::sync::Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: crate::Model {
                reference: "fake/model-1".to_owned(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: home.display().to_string(),
                credentials: home.clone(),
                credential_files: Vec::new(),
                rules,
            },
        },
        Rewound {
            factory: None,
            overrides: Vec::new(),
            from: contract::shapes::Point {
                session_id: SessionId::parse("s_1488584fef15f5d5").expect("canonical session ID"),
                seq: Seq(2),
                project: None,
            },
            worktree: None,
            how: Continuation::Rewind {
                note: String::new(),
                summary: None,
                name: None,
            },
        },
    )
    .unwrap();
    let kinds: Vec<EventKind> = log::read(&dir)
        .unwrap()
        .iter()
        .map(|line| line.kind())
        .collect();
    // The fold ends on the switch's `after`, but the session continues
    // the build at the point, whose label is unchanged: no `model_changed`.
    assert_eq!(kinds, [EventKind::SessionStarted, EventKind::PreambleBuilt]);
}

fn parent_started() -> Event {
    use contract::events::{SessionStarted, Variables, VariablesSource};
    Event::SessionStarted(SessionStarted {
        parent: None,
        forked_from: None,
        rewind: None,
        worktree: None,
        supervised: false,
        ..SessionStarted::new(
            "/w".to_owned(),
            Variables {
                path: "/usr/bin".to_owned(),
                names: Vec::new(),
                source: VariablesSource::Inherited,
            },
        )
    })
}

fn parent_named(name: &str, by: contract::events::NamedBy) -> Event {
    Event::SessionNamed(contract::events::SessionNamed {
        name: Some(name.to_owned()),
        by,
    })
}

fn parent_built() -> Event {
    use contract::events::{CacheLifetime, PreambleBuilt, PreambleReason};
    Event::PreambleBuilt(PreambleBuilt {
        built_in_off: false,
        script_only: Vec::new(),
        reason: PreambleReason::Start,
        model: "fake/model-1".to_owned(),
        context_window: 200_000,
        trigger_at: None,
        budget: None,
        thinking: None,
        tool_choice: "auto".to_owned(),
        cache_lifetime: CacheLifetime::OneHour,
        credential: None,
        system_prompt: String::new(),
        tools: Vec::new(),
        replaced: Vec::new(),
    })
}

fn assert_rewound_child_settings_round_trip(
    how: Continuation,
    is_fork: bool,
    expected_summary: Option<&str>,
    overrides: Vec<String>,
    expected_overrides: Vec<String>,
) {
    use contract::events::{CacheLifetime, PreambleBuilt, PreambleReason};

    let root = fakes::TempDir::new("loop-rewound-child-settings");
    let home = root.path().to_path_buf();
    let parent_id = SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID");
    let child_id = SessionId::parse("s_cb4c4235214a0fad").expect("canonical session ID");
    let parent_dir = home.join(parent_id.as_str());
    let built = Event::PreambleBuilt(PreambleBuilt {
        built_in_off: false,
        script_only: Vec::new(),
        reason: PreambleReason::Start,
        model: "fake/model-1".to_owned(),
        context_window: 200_000,
        trigger_at: None,
        budget: None,
        thinking: Some("high".to_owned()),
        tool_choice: "auto".to_owned(),
        cache_lifetime: CacheLifetime::OneHour,
        credential: Some("work".to_owned()),
        system_prompt: String::new(),
        tools: Vec::new(),
        replaced: Vec::new(),
    });
    write_log(
        &parent_dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &built),
        ],
    );

    let clock = fakes::clock::FakeClock::new();
    let child_log =
        std::sync::Arc::new(log::Log::create(&home, child_id.clone(), clock.clone()).unwrap());
    let child_dir = child_log.dir().to_path_buf();
    let clock: std::sync::Arc<dyn contract::clock::Clock> = clock;
    let mut prompt = crate::PromptInputs::new(
        home.clone(),
        "/bin/sh".to_owned(),
        child_dir.join("events.jsonl").display().to_string(),
        clock.clone(),
        100_000,
    );
    prompt.credential = Some("work".to_owned());
    let (tx, rx) = std::sync::mpsc::channel();
    let _tx = tx;
    let rules: std::sync::Arc<dyn contract::rules::Rules> = std::sync::Arc::new(NoRules);
    let child = Loop::rewound(
        crate::Session {
            log: child_log,
            provider: std::sync::Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: crate::Model {
                reference: "fake/model-1".to_owned(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: home.display().to_string(),
                credentials: home.clone(),
                credential_files: Vec::new(),
                rules,
            },
        },
        Rewound {
            factory: None,
            overrides,
            from: contract::shapes::Point {
                session_id: parent_id,
                seq: Seq(1),
                project: None,
            },
            worktree: None,
            how,
        },
    )
    .unwrap();

    let child_lines = log::read(&child_dir).unwrap();
    let Some(Event::SessionStarted(started)) =
        Event::from_envelope(child_lines.first().unwrap()).unwrap()
    else {
        panic!("the child starts with session_started");
    };
    assert_eq!(started.overrides, expected_overrides);
    if is_fork {
        assert!(started.rewind.is_none());
    } else {
        let rewind = started.rewind.as_ref().unwrap();
        assert_eq!(rewind.summary.as_deref(), expected_summary);
    }

    let preambles: Vec<_> = child_lines
        .iter()
        .filter(|line| line.kind() == EventKind::PreambleBuilt)
        .collect();
    assert_eq!(
        preambles.len(),
        1,
        "the child log must hold exactly one inherited preamble"
    );
    let Some(Event::PreambleBuilt(recorded)) = Event::from_envelope(preambles[0]).unwrap() else {
        panic!("the child's inherited preamble is readable");
    };
    assert_eq!(recorded.model, "fake/model-1");
    assert_eq!(recorded.thinking.as_deref(), Some("high"));
    assert_eq!(recorded.credential.as_deref(), Some("work"));

    drop(child);
    let segments = log::history(&child_dir).unwrap();
    let folded = crate::history::fold(&segments).unwrap();
    assert_eq!(folded.model.as_deref(), Some("fake/model-1"));
    assert_eq!(folded.thinking.as_deref(), Some("high"));
    assert_eq!(folded.credential.as_deref(), Some("work"));

    let reopened_log = std::sync::Arc::new(log::Log::open(&home, child_id, clock.clone()).unwrap());
    let mut prompt = crate::PromptInputs::new(
        home.clone(),
        "/bin/sh".to_owned(),
        reopened_log
            .dir()
            .join("events.jsonl")
            .display()
            .to_string(),
        clock,
        100_000,
    );
    prompt.credential.clone_from(&folded.credential);
    let (tx, rx) = std::sync::mpsc::channel();
    let _tx = tx;
    let rules: std::sync::Arc<dyn contract::rules::Rules> = std::sync::Arc::new(NoRules);
    let reopened = Loop::resume(
        crate::Session {
            log: reopened_log,
            provider: std::sync::Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: crate::Model {
                reference: folded.model.clone().unwrap(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: home.display().to_string(),
                credentials: home,
                credential_files: Vec::new(),
                rules,
            },
        },
        folded,
    )
    .unwrap();
    assert_eq!(reopened.chosen, Some(contract::ThinkingLevel::High));
    assert_eq!(reopened.prompt.credential.as_deref(), Some("work"));
}

#[test]
fn rewound_child_fork_records_parent_model_thinking_and_credential() {
    assert_rewound_child_settings_round_trip(
        Continuation::Fork {
            parent: None,
            name: None,
        },
        true,
        None,
        Vec::new(),
        Vec::new(),
    );
}

#[test]
fn rewound_child_without_summary_records_parent_model_thinking_and_credential() {
    assert_rewound_child_settings_round_trip(
        Continuation::Rewind {
            note: String::new(),
            summary: None,
            name: None,
        },
        false,
        None,
        Vec::new(),
        Vec::new(),
    );
}

#[test]
fn rewound_child_with_summary_records_parent_model_thinking_and_credential() {
    assert_rewound_child_settings_round_trip(
        Continuation::Rewind {
            note: String::new(),
            summary: Some("summary before the point".to_owned()),
            name: None,
        },
        false,
        Some("summary before the point"),
        Vec::new(),
        Vec::new(),
    );
}

#[test]
fn continuation_records_starting_overrides_except_for_delegate_forks() {
    let overrides = vec!["layout.mode=compact".to_owned()];
    assert_rewound_child_settings_round_trip(
        Continuation::Rewind {
            note: String::new(),
            summary: None,
            name: None,
        },
        false,
        None,
        overrides.clone(),
        overrides.clone(),
    );
    assert_rewound_child_settings_round_trip(
        Continuation::Fork {
            parent: None,
            name: None,
        },
        true,
        None,
        overrides.clone(),
        overrides.clone(),
    );
    assert_rewound_child_settings_round_trip(
        Continuation::Fork {
            parent: Some(Parent {
                session_id: SessionId::parse("s_05c85dd431fb8428").expect("canonical session ID"),
                delegate_id: contract::JobId("j_delegate".to_owned()),
            }),
            name: None,
        },
        true,
        None,
        overrides,
        Vec::new(),
    );
}

#[test]
fn name_at_point_ignores_session_names_after_the_point() {
    use contract::events::NamedBy;
    let root = fakes::TempDir::new("loop-name-at-point-later");
    let dir = root.path().join("s_77ceec1a9c3f6d4a");
    write_log(
        &dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_named("At fork", NamedBy::Person)),
            envelope(2, "a_2", &parent_built()),
            envelope(3, "a_3", &parent_named("Later", NamedBy::Model)),
        ],
    );
    assert_eq!(
        name_at_point(&dir, Seq(2)),
        Some(contract::events::SessionNamed {
            name: Some("At fork".to_owned()),
            by: NamedBy::Person,
        }),
        "the later name is not part of the fork-point history"
    );
}

#[test]
fn name_at_point_returns_the_latest_name_at_or_before_the_point() {
    use contract::events::NamedBy;
    let root = fakes::TempDir::new("loop-name-at-point-inclusive");
    let dir = root.path().join("s_77ceec1a9c3f6d4a");
    write_log(
        &dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_named("At point", NamedBy::Person)),
            envelope(2, "a_2", &parent_built()),
        ],
    );
    let expected = Some(contract::events::SessionNamed {
        name: Some("At point".to_owned()),
        by: NamedBy::Person,
    });
    assert_eq!(name_at_point(&dir, Seq(1)), expected);
    assert_eq!(name_at_point(&dir, Seq(2)), expected);
}

#[test]
fn name_at_point_is_none_when_the_point_has_no_name() {
    let root = fakes::TempDir::new("loop-name-at-point-absent");
    let dir = root.path().join("s_77ceec1a9c3f6d4a");
    write_log(
        &dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_built()),
        ],
    );
    assert_eq!(name_at_point(&dir, Seq(1)), None);
}

#[test]
fn latest_name_reads_the_latest_session_named_past_other_lines() {
    use contract::events::NamedBy;
    let root = fakes::TempDir::new("loop-latest-name");
    let dir = root.path().join("s_77ceec1a9c3f6d4a");
    write_log(
        &dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_named("First", NamedBy::Person)),
            envelope(2, "a_2", &parent_built()),
            envelope(3, "a_3", &parent_named("Second", NamedBy::Model)),
            envelope(4, "a_4", &parent_built()),
        ],
    );
    assert_eq!(
        latest_name(&dir),
        Some(contract::events::SessionNamed {
            name: Some("Second".to_owned()),
            by: NamedBy::Model,
        })
    );
}

/// `latest_name` is `None` when the log holds no `session_named`, or no
/// lines at all.
#[test]
fn latest_name_is_none_without_a_session_named() {
    let root = fakes::TempDir::new("loop-latest-no-name");
    let dir = root.path().join("s_77ceec1a9c3f6d4a");
    write_log(
        &dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_built()),
        ],
    );
    assert!(latest_name(&dir).is_none());
    let empty = root.path().join("s_empty");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::write(empty.join("events.jsonl"), "").unwrap();
    assert!(latest_name(&empty).is_none());
}

#[test]
fn effective_name_prefers_the_selected_point_name() {
    use contract::events::NamedBy;
    let root = fakes::TempDir::new("loop-effective-name-point");
    let dir = root.path().join("s_77ceec1a9c3f6d4a");
    write_log(
        &dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_named("At point", NamedBy::Person)),
            envelope(2, "a_2", &parent_built()),
            envelope(3, "a_3", &parent_named("Later", NamedBy::Model)),
            envelope(4, "a_4", &compaction_turn("first prompt")),
        ],
    );
    assert_eq!(
        Rewound::effective_name(&dir, Seq(2), &dir),
        Some(contract::events::SessionNamed {
            name: Some("At point".to_owned()),
            by: NamedBy::Person,
        })
    );
}

#[test]
fn effective_name_uses_the_latest_non_null_name_after_an_unnamed_point() {
    use contract::events::{NamedBy, SessionNamed};
    let root = fakes::TempDir::new("loop-effective-name-latest");
    let point_dir = root.path().join("s_point");
    let continuation_dir = root.path().join("s_continuation");
    write_log(
        &point_dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_built()),
        ],
    );
    write_log(
        &continuation_dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_named("Latest", NamedBy::Model)),
            envelope(
                2,
                "a_2",
                &Event::SessionNamed(SessionNamed {
                    name: None,
                    by: NamedBy::Person,
                }),
            ),
            envelope(3, "a_3", &compaction_turn("first prompt")),
        ],
    );
    assert_eq!(
        Rewound::effective_name(&point_dir, Seq(1), &continuation_dir),
        Some(SessionNamed {
            name: Some("Latest".to_owned()),
            by: NamedBy::Model,
        })
    );
}

#[test]
fn effective_name_uses_the_cleaned_first_prompt_when_no_name_exists() {
    use contract::events::{NamedBy, SessionNamed};
    let root = fakes::TempDir::new("loop-effective-name-prompt");
    let dir = root.path().join("s_77ceec1a9c3f6d4a");
    write_log(
        &dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_built()),
            envelope(2, "a_2", &compaction_turn("first\n\tprompt\u{202e}")),
        ],
    );
    assert_eq!(
        Rewound::effective_name(&dir, Seq(1), &dir),
        Some(SessionNamed {
            name: Some("first  prompt".to_owned()),
            by: NamedBy::Model,
        })
    );
}

#[test]
fn effective_name_ignores_an_empty_first_prompt() {
    let root = fakes::TempDir::new("loop-effective-name-empty-prompt");
    let dir = root.path().join("s_77ceec1a9c3f6d4a");
    write_log(
        &dir,
        &[
            envelope(0, "a_0", &parent_started()),
            envelope(1, "a_1", &parent_built()),
            envelope(2, "a_2", &compaction_turn("")),
        ],
    );
    assert_eq!(Rewound::effective_name(&dir, Seq(1), &dir), None);
}

/// `latest_name` is `None` when the log cannot be read: no directory, or
/// a file where the directory should be.
#[test]
fn latest_name_is_none_when_the_log_cannot_be_read() {
    let root = fakes::TempDir::new("loop-latest-unreadable");
    assert!(latest_name(&root.path().join("s_missing")).is_none());
    let file = root.path().join("s_file");
    std::fs::write(&file, "not a directory").unwrap();
    assert!(latest_name(&file).is_none());
}

use super::command::Target;
use crate::compaction::Carry;
/// Fold tests for a compaction inherited by position (`docs/events.md`,
/// "Rewind"): a compaction completed in the old session at or before the
/// point applies to the new session, and one after it does not. The logs
/// below are hand-written in the shape a live compaction writes: a turn's
/// input, `compaction_started`, the note's text, `compaction_completed` naming
/// the note's action, then the `opening_message`.
use contract::{ErrorCode, TurnId};

const HA: &str = "s_aaaaaaaaaaaaaaaa";
const HB: &str = "s_bbbbbbbbbbbbbbbb";

fn compaction_envelope(
    session: &str,
    seq: u64,
    turn: Option<&str>,
    action: Option<&str>,
    event: &Event,
) -> Envelope {
    Envelope {
        kind: EventKind::from_name(event.kind()),
        session_id: SessionId::parse((session.to_owned()).as_str()).expect("canonical session ID"),
        ts: 1_759_150_000_000 + seq,
        schema_version: SCHEMA_VERSION,
        turn_id: turn.map(|turn| TurnId(turn.to_owned())),
        action_id: action.map(|action| ActionId(action.to_owned())),
        seq: Some(Seq(seq)),
        payload: event.payload().unwrap(),
    }
}

fn compaction_session_started(from: Option<(&str, u64)>) -> Event {
    Event::SessionStarted(contract::events::SessionStarted {
        parent: None,
        forked_from: from.map(|(session, seq)| Point {
            session_id: SessionId::parse((session.to_owned()).as_str())
                .expect("canonical session ID"),
            seq: Seq(seq),
            project: None,
        }),
        rewind: None,
        worktree: None,
        supervised: false,
        ..SessionStarted::new(
            "/w".to_owned(),
            Variables {
                path: "/usr/bin".to_owned(),
                names: Vec::new(),
                source: VariablesSource::Inherited,
            },
        )
    })
}

fn compaction_turn(text: &str) -> Event {
    Event::TurnStarted(TurnStarted {
        input: vec![InputItem::Message {
            content: vec![ContentPart::Text {
                text: text.to_owned(),
            }],
            sender: Sender {
                origin: Origin::Driver,
                command_id: None,
            },
            git: None,
            changed_by: None,
        }],
    })
}

fn compaction_step() -> Event {
    Event::StepStarted(Empty {})
}

fn compaction_begun() -> Event {
    Event::CompactionStarted(CompactionStarted {
        trigger: CompactionTrigger::Auto,
    })
}

fn compaction_note_text(text: &str) -> Event {
    Event::TextCompleted(TextCompleted {
        text: text.to_owned(),
        provider_item: None,
    })
}

fn compaction_done(outcome: Outcome, note: Option<&str>) -> Event {
    Event::CompactionCompleted(CompactionCompleted {
        outcome,
        error: None,
        note: note.map(|action| Note::Actions {
            note: vec![ActionId(action.to_owned())],
        }),
        tokens_before: 101,
        instructions: None,
    })
}

fn compaction_opening() -> Event {
    Event::OpeningMessage(OpeningMessage {
        global_instructions_omitted: false,
        environment: Environment {
            date: "2023-11-14".to_owned(),
            os: "test-os".to_owned(),
            arch: "test-arch".to_owned(),
            shell: "/bin/sh".to_owned(),
            workspace: "/w".to_owned(),
            git: None,
            session_log: "/w/sessions/s_aaaaaaaaaaaaaaaa/events.jsonl".to_owned(),
        },
        instruction_files: Vec::new(),
        extension_sections: Vec::new(),
        skills: Vec::new(),
        added_directories: Vec::new(),
    })
}

/// The old session: turn 1, a compaction turn 2 carrying "the compaction note",
/// then turn 3. The compaction turn's `turn_started` is seq 3, its completion
/// seq 6, the opening seq 7.
fn compaction_log() -> Vec<Envelope> {
    vec![
        compaction_envelope(HA, 0, None, None, &compaction_session_started(None)),
        compaction_envelope(HA, 1, Some("t_1"), None, &compaction_turn("one")),
        compaction_envelope(HA, 2, Some("t_1"), None, &compaction_step()),
        compaction_envelope(HA, 3, Some("t_2"), None, &compaction_turn("two")),
        compaction_envelope(HA, 4, Some("t_2"), None, &compaction_begun()),
        compaction_envelope(
            HA,
            5,
            Some("t_2"),
            Some("a_note"),
            &compaction_note_text("the compaction note"),
        ),
        compaction_envelope(
            HA,
            6,
            Some("t_2"),
            None,
            &compaction_done(Outcome::Completed, Some("a_note")),
        ),
        compaction_envelope(HA, 7, None, None, &compaction_opening()),
        compaction_envelope(HA, 8, Some("t_2"), None, &compaction_step()),
        compaction_envelope(HA, 9, Some("t_3"), None, &compaction_turn("three")),
        compaction_envelope(HA, 10, Some("t_3"), None, &compaction_step()),
    ]
}

fn write_chain(sessions: &Path, session: &str, lines: &[Envelope]) {
    let dir = sessions.join(session);
    fs::create_dir_all(&dir).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(&serde_json::to_string(line).unwrap());
        text.push('\n');
    }
    fs::write(dir.join("events.jsonl"), text).unwrap();
}

/// Parent A holding the compaction log, child B forked from A at `at`: the
/// fold of B to its first line, and the window's rendered conversation.
fn folded_at(sessions: &Path, at: u64) -> (crate::resume::Resumed, Vec<contract::provider::Input>) {
    write_chain(sessions, HA, &compaction_log());
    write_chain(
        sessions,
        HB,
        &[compaction_envelope(
            HB,
            0,
            None,
            None,
            &compaction_session_started(Some((HA, at))),
        )],
    );
    let folded = crate::history::forked(&sessions.join(HB), Seq(0)).unwrap();
    let log = log::Log::open(
        sessions,
        SessionId::parse((HB.to_owned()).as_str()).expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let lines = crate::history::read_window(&log, folded.window, folded.end).unwrap();
    let conversation = crate::conversation::rebuild(&lines, "fake/model-1").unwrap();
    (folded, conversation)
}

/// The session log a continuing chain's seed names: the own session's
/// `events.jsonl`, built the one way the log crate allows (`SessionDir`),
/// never a hardcoded string.
fn own_log(sessions: &Path, session: &str) -> String {
    log::SessionDir::new(
        sessions,
        &SessionId::parse((session.to_owned()).as_str()).expect("canonical session ID"),
    )
    .events()
    .display()
    .to_string()
}

/// The seed a resume window starts from when the parent segments held the
/// person's messages `texts`, each the first line of its segment: the
/// reviewer's index of them, the continuing chain's own session log pinned,
/// and nothing else.
fn seeded(texts: &[&str], session_log: &str) -> Carry {
    Carry {
        reviewed: texts
            .iter()
            .map(|text| {
                let key = contract::events::KeptMessage {
                    seq: Seq(1),
                    item: 0,
                };
                crate::reviewer::Reviewed {
                    outcome: None,
                    shown: crate::reviewer::Shown::Person(key),
                    input: user_input(&format!("The person: {text}")),
                }
            })
            .collect(),
        session_log: session_log.to_owned(),
        session_log_pinned: true,
        ..Carry::default()
    }
}

fn user_input(text: &str) -> contract::provider::Input {
    contract::provider::Input::User {
        text: text.to_owned(),
        images: Vec::new(),
    }
}

#[test]
fn a_compaction_before_the_point_applies_to_the_fork() {
    let home = fakes::TempDir::new("loop-compaction-before");
    let sessions = home.path().join("sessions");
    // Past the opening message, at a step boundary: the compaction is at or
    // before the point, so the fork inherits it.
    let (folded, conversation) = folded_at(&sessions, 8);
    // The window is turn 2's `turn_started` in the parent segment, and no
    // job preceded it, so the seed names the pinned own log.
    assert_eq!(folded.window, (0, 3));
    assert_eq!(folded.seed, seeded(&["one"], &own_log(&sessions, HB)));
    // The carried input, then the note, under the new opening message.
    assert_eq!(conversation.len(), 3);
    assert!(
        matches!(&conversation[0], contract::provider::Input::User { text, .. } if text.starts_with("This message is from Fiber")),
        "the opening message renders first: {conversation:?}"
    );
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(
        conversation[1],
        user_input("The person's new message:\ntwo")
    );
    assert_eq!(conversation[2], user_input("the compaction note"));
}

#[test]
fn a_compaction_after_the_point_does_not_apply_to_the_fork() {
    let home = fakes::TempDir::new("loop-compaction-after");
    let sessions = home.path().join("sessions");
    // At turn 1's closing step, before the compaction turn: the compaction is
    // after the point, so the fork keeps the earlier context.
    let (folded, conversation) = folded_at(&sessions, 2);
    assert_eq!(folded.window, (0, 0));
    assert_eq!(
        folded.seed,
        Carry {
            session_log: own_log(&sessions, HB),
            session_log_pinned: true,
            ..Carry::default()
        }
    );
    // The conversation the same lines render with the compaction lines past
    // the point deleted: turn 1's input alone, with no note anywhere.
    let kept: Vec<Envelope> = compaction_log()
        .into_iter()
        .filter(|line| line.seq.is_some_and(|seq| seq.0 <= 2))
        .collect();
    assert_eq!(
        conversation,
        crate::conversation::rebuild(&kept, "fake/model-1").unwrap()
    );
    assert_eq!(conversation, [user_input("one")]);
}

#[test]
fn a_point_on_the_compactions_completion_applies_it() {
    let home = fakes::TempDir::new("loop-compaction-point");
    let sessions = home.path().join("sessions");
    // The point is inclusive: folded at the `compaction_completed` line
    // itself, the compaction applies.
    let (folded, conversation) = folded_at(&sessions, 6);
    assert_eq!(folded.window, (0, 3));
    assert_eq!(folded.seed, seeded(&["one"], &own_log(&sessions, HB)));
    // The carried input and the note, with no opening message: that line
    // is past the point.
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(
        conversation,
        [
            user_input("The person's new message:\ntwo"),
            user_input("the compaction note")
        ]
    );
    // One line earlier, on the note's own line, it does not: the
    // completion is past the point, so the window stays at the chain's
    // start and the note line is truncated back off it.
    let (earlier, before) = folded_at(&sessions, 5);
    assert_eq!(earlier.window, (0, 0));
    assert_eq!(
        earlier.seed,
        Carry {
            session_log: own_log(&sessions, HB),
            session_log_pinned: true,
            ..Carry::default()
        }
    );
    assert_eq!(before, [user_input("one"), user_input("two")]);
}

#[test]
fn the_command_door_refuses_the_compactions_completion_line() {
    let home = fakes::TempDir::new("loop-compaction-door");
    let sessions = home.path().join("sessions");
    write_chain(&sessions, HA, &compaction_log());
    let dir = sessions.join(HA);
    let lines = log::read(&dir).unwrap();
    let target = Target {
        session: SessionId::parse((HA.to_owned()).as_str()).expect("canonical session ID"),
        dir: dir.clone(),
        bound: None,
    };
    // The line after the completion is the opening message, so the
    // completion names no step boundary.
    let refused = super::command::point_for(&lines, &target, Some(Seq(6)), false).unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotStepBoundary);
    // Neither does the note's own line: a compaction's lines are next.
    let refused = super::command::point_for(&lines, &target, Some(Seq(5)), false).unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotStepBoundary);
    // A real boundary still opens: the step the compaction turn started.
    assert_eq!(
        super::command::point_for(&lines, &target, Some(Seq(2)), false).unwrap(),
        2
    );
}

#[test]
fn a_compaction_started_with_no_completion_does_not_apply() {
    // The process died mid-compaction: `compaction_started` and the note's text
    // are logged, then a new process's `fiber_started`, and the turn went
    // on. With no `compaction_completed` before the point, the compaction did
    // not take effect.
    let home = fakes::TempDir::new("loop-compaction-unfinished");
    let sessions = home.path().join("sessions");
    let died = Event::FiberStarted(FiberStarted {
        version: "0.0.1".to_owned(),
        resumed: false,
        gone: Vec::new(),
    });
    write_chain(
        &sessions,
        HA,
        &[
            compaction_envelope(HA, 0, None, None, &compaction_session_started(None)),
            compaction_envelope(HA, 1, Some("t_1"), None, &compaction_turn("one")),
            compaction_envelope(HA, 2, Some("t_1"), None, &compaction_step()),
            compaction_envelope(HA, 3, Some("t_2"), None, &compaction_turn("two")),
            compaction_envelope(HA, 4, Some("t_2"), None, &compaction_begun()),
            compaction_envelope(
                HA,
                5,
                Some("t_2"),
                Some("a_note"),
                &compaction_note_text("the lost note"),
            ),
            compaction_envelope(HA, 6, None, None, &died),
            compaction_envelope(HA, 7, Some("t_2"), None, &compaction_step()),
            compaction_envelope(HA, 8, Some("t_3"), None, &compaction_turn("three")),
        ],
    );
    write_chain(
        &sessions,
        HB,
        &[compaction_envelope(
            HB,
            0,
            None,
            None,
            &compaction_session_started(Some((HA, 8))),
        )],
    );
    let folded = crate::history::forked(&sessions.join(HB), Seq(0)).unwrap();
    assert_eq!(folded.window, (0, 0));
    assert_eq!(
        folded.seed,
        Carry {
            session_log: own_log(&sessions, HB),
            session_log_pinned: true,
            ..Carry::default()
        }
    );
    let log = log::Log::open(
        &sessions,
        SessionId::parse((HB.to_owned()).as_str()).expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let lines = crate::history::read_window(&log, folded.window, folded.end).unwrap();
    let conversation = crate::conversation::rebuild(&lines, "fake/model-1").unwrap();
    // The open window closes at the new process: the note lines never
    // stay, and the context is what it was before the compaction.
    assert_eq!(
        conversation,
        [user_input("one"), user_input("two"), user_input("three")]
    );
}

#[test]
fn a_compaction_with_another_outcome_does_not_apply() {
    // The compaction failed: its completion names the note's action, but the
    // outcome is not `completed`, so the fork keeps the earlier context.
    let home = fakes::TempDir::new("loop-compaction-failed");
    let sessions = home.path().join("sessions");
    write_chain(
        &sessions,
        HA,
        &[
            compaction_envelope(HA, 0, None, None, &compaction_session_started(None)),
            compaction_envelope(HA, 1, Some("t_1"), None, &compaction_turn("one")),
            compaction_envelope(HA, 2, Some("t_1"), None, &compaction_step()),
            compaction_envelope(HA, 3, Some("t_2"), None, &compaction_turn("two")),
            compaction_envelope(HA, 4, Some("t_2"), None, &compaction_begun()),
            compaction_envelope(
                HA,
                5,
                Some("t_2"),
                Some("a_note"),
                &compaction_note_text("the failed note"),
            ),
            compaction_envelope(
                HA,
                6,
                Some("t_2"),
                None,
                &compaction_done(Outcome::Failed, Some("a_note")),
            ),
            compaction_envelope(HA, 7, Some("t_2"), None, &compaction_step()),
            compaction_envelope(HA, 8, Some("t_3"), None, &compaction_turn("three")),
        ],
    );
    write_chain(
        &sessions,
        HB,
        &[compaction_envelope(
            HB,
            0,
            None,
            None,
            &compaction_session_started(Some((HA, 8))),
        )],
    );
    let folded = crate::history::forked(&sessions.join(HB), Seq(0)).unwrap();
    assert_eq!(folded.window, (0, 0));
    assert_eq!(
        folded.seed,
        Carry {
            session_log: own_log(&sessions, HB),
            session_log_pinned: true,
            ..Carry::default()
        }
    );
    let log = log::Log::open(
        &sessions,
        SessionId::parse((HB.to_owned()).as_str()).expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let lines = crate::history::read_window(&log, folded.window, folded.end).unwrap();
    let conversation = crate::conversation::rebuild(&lines, "fake/model-1").unwrap();
    assert_eq!(
        conversation,
        [user_input("one"), user_input("two"), user_input("three")]
    );
    assert!(
        conversation.iter().all(|input| !matches!(input, contract::provider::Input::User { text, .. } if text.contains("the failed note"))),
        "no note reaches the fork: {conversation:?}"
    );
}

const HC: &str = "s_cccccccccccccccc";

/// A chain A -> B -> C with the compaction in the middle segment B: the fold
/// of C to its first line, and the window's rendered conversation. B is
/// forked from A at 1; C is forked from B at `at`.
fn folded_chain(
    sessions: &Path,
    at: u64,
) -> (crate::resume::Resumed, Vec<contract::provider::Input>) {
    write_chain(
        sessions,
        HA,
        &[
            compaction_envelope(HA, 0, None, None, &compaction_session_started(None)),
            compaction_envelope(HA, 1, Some("t_a1"), None, &compaction_turn("a-one")),
        ],
    );
    write_chain(
        sessions,
        HB,
        &[
            compaction_envelope(
                HB,
                0,
                None,
                None,
                &compaction_session_started(Some((HA, 1))),
            ),
            compaction_envelope(HB, 1, Some("t_b1"), None, &compaction_turn("b-one")),
            compaction_envelope(HB, 2, Some("t_b1"), None, &compaction_step()),
            compaction_envelope(HB, 3, Some("t_b2"), None, &compaction_turn("b-two")),
            compaction_envelope(HB, 4, Some("t_b2"), None, &compaction_begun()),
            compaction_envelope(
                HB,
                5,
                Some("t_b2"),
                Some("a_mid"),
                &compaction_note_text("the middle note"),
            ),
            compaction_envelope(
                HB,
                6,
                Some("t_b2"),
                None,
                &compaction_done(Outcome::Completed, Some("a_mid")),
            ),
            compaction_envelope(HB, 7, None, None, &compaction_opening()),
            compaction_envelope(HB, 8, Some("t_b2"), None, &compaction_step()),
            compaction_envelope(HB, 9, Some("t_b3"), None, &compaction_turn("b-three")),
        ],
    );
    write_chain(
        sessions,
        HC,
        &[compaction_envelope(
            HC,
            0,
            None,
            None,
            &compaction_session_started(Some((HB, at))),
        )],
    );
    let folded = crate::history::forked(&sessions.join(HC), Seq(0)).unwrap();
    let log = log::Log::open(
        sessions,
        SessionId::parse((HC.to_owned()).as_str()).expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let lines = crate::history::read_window(&log, folded.window, folded.end).unwrap();
    let conversation = crate::conversation::rebuild(&lines, "fake/model-1").unwrap();
    (folded, conversation)
}

#[test]
fn a_compaction_in_a_middle_segment_applies_to_the_grandchild() {
    let home = fakes::TempDir::new("loop-compaction-middle");
    let sessions = home.path().join("sessions");
    // C continues B past the compaction: the window names B's segment and the
    // compaction turn's start there.
    let (folded, conversation) = folded_chain(&sessions, 8);
    assert_eq!(folded.window, (1, 3));
    assert_eq!(
        folded.seed,
        seeded(&["a-one", "b-one"], &own_log(&sessions, HC))
    );
    assert_eq!(conversation.len(), 3);
    assert!(
        matches!(&conversation[0], contract::provider::Input::User { text, .. } if text.starts_with("This message is from Fiber")),
        "the opening message renders first: {conversation:?}"
    );
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(
        conversation[1],
        user_input("The person's new message:\nb-two")
    );
    assert_eq!(conversation[2], user_input("the middle note"));
    // C continued before the compaction instead: the compaction is after the
    // point, so the window stays at the chain's start.
    let (earlier, before) = folded_chain(&sessions, 2);
    assert_eq!(earlier.window, (0, 0));
    assert_eq!(
        earlier.seed,
        Carry {
            session_log: own_log(&sessions, HC),
            session_log_pinned: true,
            ..Carry::default()
        }
    );
    assert_eq!(before, [user_input("a-one"), user_input("b-one")]);
}

#[test]
fn of_two_compactions_only_the_one_at_or_before_the_point_applies() {
    // Two completed compactions with the fork between them: the first moves
    // the window, the second is past the point and changes nothing.
    let home = fakes::TempDir::new("loop-two-compactions");
    let sessions = home.path().join("sessions");
    write_chain(
        &sessions,
        HA,
        &[
            compaction_envelope(HA, 0, None, None, &compaction_session_started(None)),
            compaction_envelope(HA, 1, Some("t_1"), None, &compaction_turn("one")),
            compaction_envelope(HA, 2, Some("t_1"), None, &compaction_step()),
            compaction_envelope(HA, 3, Some("t_2"), None, &compaction_turn("two")),
            compaction_envelope(HA, 4, Some("t_2"), None, &compaction_begun()),
            compaction_envelope(
                HA,
                5,
                Some("t_2"),
                Some("a_first"),
                &compaction_note_text("the first note"),
            ),
            compaction_envelope(
                HA,
                6,
                Some("t_2"),
                None,
                &compaction_done(Outcome::Completed, Some("a_first")),
            ),
            compaction_envelope(HA, 7, None, None, &compaction_opening()),
            compaction_envelope(HA, 8, Some("t_2"), None, &compaction_step()),
            compaction_envelope(HA, 9, Some("t_3"), None, &compaction_turn("three")),
            compaction_envelope(HA, 10, Some("t_3"), None, &compaction_begun()),
            compaction_envelope(
                HA,
                11,
                Some("t_3"),
                Some("a_second"),
                &compaction_note_text("the second note"),
            ),
            compaction_envelope(
                HA,
                12,
                Some("t_3"),
                None,
                &compaction_done(Outcome::Completed, Some("a_second")),
            ),
            compaction_envelope(HA, 13, None, None, &compaction_opening()),
            compaction_envelope(HA, 14, Some("t_3"), None, &compaction_step()),
            compaction_envelope(HA, 15, Some("t_4"), None, &compaction_turn("four")),
        ],
    );
    write_chain(
        &sessions,
        HB,
        &[compaction_envelope(
            HB,
            0,
            None,
            None,
            &compaction_session_started(Some((HA, 8))),
        )],
    );
    let folded = crate::history::forked(&sessions.join(HB), Seq(0)).unwrap();
    assert_eq!(folded.window, (0, 3));
    assert_eq!(folded.seed, seeded(&["one"], &own_log(&sessions, HB)));
    let log = log::Log::open(
        &sessions,
        SessionId::parse((HB.to_owned()).as_str()).expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let lines = crate::history::read_window(&log, folded.window, folded.end).unwrap();
    let conversation = crate::conversation::rebuild(&lines, "fake/model-1").unwrap();
    // The first compaction's context only: its opening, the carried input
    // and its note, with no line of the second.
    assert_eq!(conversation.len(), 3);
    assert!(
        matches!(&conversation[0], contract::provider::Input::User { text, .. } if text.starts_with("This message is from Fiber")),
        "the first opening renders first: {conversation:?}"
    );
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(
        conversation[1],
        user_input("The person's new message:\ntwo")
    );
    assert_eq!(conversation[2], user_input("the first note"));
    assert!(
        conversation.iter().all(|input| !matches!(input, contract::provider::Input::User { text, .. } if text.contains("the second note") || text.contains("three"))),
        "nothing past the point reaches the fork: {conversation:?}"
    );
}

fn compaction_hook_context(text: &str) -> Event {
    Event::ContextAdded(contract::events::ContextAdded {
        text: text.to_owned(),
        extension: "fiber.test/session-start".to_owned(),
        hook: "session_start".to_owned(),
    })
}

/// The old session with a `session_start` hook context after the compaction's
/// opening message, then a third turn. The opening is seq 7, the context
/// seq 8.
fn hook_context_log() -> Vec<Envelope> {
    vec![
        compaction_envelope(HA, 0, None, None, &compaction_session_started(None)),
        compaction_envelope(HA, 1, Some("t_1"), None, &compaction_turn("one")),
        compaction_envelope(HA, 2, Some("t_1"), None, &compaction_step()),
        compaction_envelope(HA, 3, Some("t_2"), None, &compaction_turn("two")),
        compaction_envelope(HA, 4, Some("t_2"), None, &compaction_begun()),
        compaction_envelope(
            HA,
            5,
            Some("t_2"),
            Some("a_note"),
            &compaction_note_text("the compaction note"),
        ),
        compaction_envelope(
            HA,
            6,
            Some("t_2"),
            None,
            &compaction_done(Outcome::Completed, Some("a_note")),
        ),
        compaction_envelope(HA, 7, None, None, &compaction_opening()),
        compaction_envelope(
            HA,
            8,
            None,
            None,
            &compaction_hook_context("the hook context"),
        ),
        compaction_envelope(HA, 9, Some("t_2"), None, &compaction_step()),
        compaction_envelope(HA, 10, Some("t_3"), None, &compaction_turn("three")),
    ]
}

fn folded_hook_context(sessions: &Path, at: u64) -> Vec<contract::provider::Input> {
    write_chain(sessions, HA, &hook_context_log());
    write_chain(
        sessions,
        HB,
        &[compaction_envelope(
            HB,
            0,
            None,
            None,
            &compaction_session_started(Some((HA, at))),
        )],
    );
    let folded = crate::history::forked(&sessions.join(HB), Seq(0)).unwrap();
    assert_eq!(folded.window, (0, 3));
    assert_eq!(folded.seed, seeded(&["one"], &own_log(sessions, HB)));
    let log = log::Log::open(
        sessions,
        SessionId::parse((HB.to_owned()).as_str()).expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let lines = crate::history::read_window(&log, folded.window, folded.end).unwrap();
    crate::conversation::rebuild(&lines, "fake/model-1").unwrap()
}

#[test]
fn a_hook_context_after_the_compactions_opening_is_inherited() {
    let home = fakes::TempDir::new("loop-hook-context");
    let sessions = home.path().join("sessions");
    // Past the hook context: it sits between the opening message and the
    // carried input, as a live rebuild of the old log renders it.
    let conversation = folded_hook_context(&sessions, 9);
    assert_eq!(conversation.len(), 4);
    assert!(
        matches!(&conversation[0], contract::provider::Input::User { text, .. } if text.starts_with("This message is from Fiber")),
        "the opening message renders first: {conversation:?}"
    );
    assert_eq!(conversation[1], user_input("the hook context"));
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(
        conversation[2],
        user_input("The person's new message:\ntwo")
    );
    assert_eq!(conversation[3], user_input("the compaction note"));
    // On the opening message's own line: the compaction applies but the
    // context after it does not.
    let earlier = folded_hook_context(&sessions, 7);
    assert_eq!(earlier.len(), 3);
    assert!(
        matches!(&earlier[0], contract::provider::Input::User { text, .. } if text.starts_with("This message is from Fiber")),
        "the opening message still renders first: {earlier:?}"
    );
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in a new-message block (item 5: "verbatim, in a block labelled as the person's new message").
    assert_eq!(earlier[1], user_input("The person's new message:\ntwo"));
    assert_eq!(earlier[2], user_input("the compaction note"));
    assert!(
        earlier.iter().all(|input| !matches!(input, contract::provider::Input::User { text, .. } if text.contains("the hook context"))),
        "the context past the point stays out: {earlier:?}"
    );
}

#[test]
fn a_forked_loop_writes_no_model_changed_for_a_later_label_switch() {
    // The fold sees a credential `model_changed` after the point, but the
    // rewound session continues the logged build verbatim, so it writes no
    // `model_changed` (`docs/events.md`, "Rewind").
    use contract::events::{
        CacheLifetime, ModelChanged, ModelSettings, PreambleBuilt, PreambleReason, SessionStarted,
        SwitchSource, Variables, VariablesSource,
    };
    let root = fakes::TempDir::new("loop-rewound-credential");
    let home = root.path().to_path_buf();
    let parent = home.join("s_1488584fef15f5d5");
    std::fs::create_dir_all(&parent).unwrap();
    let line = |kind: &str, seq: u64, event: &Event| Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId::parse("s_1488584fef15f5d5").expect("canonical session ID"),
        ts: 1_759_150_000_000 + seq,
        schema_version: SCHEMA_VERSION,
        turn_id: None,
        action_id: None,
        seq: Some(Seq(seq)),
        payload: event.payload().unwrap(),
    };
    let built = Event::PreambleBuilt(PreambleBuilt {
        built_in_off: false,
        script_only: Vec::new(),
        reason: PreambleReason::Start,
        model: "fake/model-1".to_owned(),
        context_window: 200_000,
        trigger_at: None,
        budget: None,
        thinking: None,
        tool_choice: "auto".to_owned(),
        cache_lifetime: CacheLifetime::OneHour,
        credential: Some("work".to_owned()),
        system_prompt: String::new(),
        tools: Vec::new(),
        replaced: Vec::new(),
    });
    let switched = Event::ModelChanged(ModelChanged {
        before: ModelSettings {
            model: "fake/model-1".to_owned(),
            thinking: None,
            cache_lifetime: CacheLifetime::OneHour,
            credential: Some("work".to_owned()),
        },
        after: ModelSettings {
            model: "fake/model-1".to_owned(),
            thinking: Some("high".to_owned()),
            cache_lifetime: CacheLifetime::OneHour,
            credential: Some("home".to_owned()),
        },
        source: SwitchSource::Driver,
    });
    let mut text = serde_json::to_string(&line(
        "session_started",
        0,
        &Event::SessionStarted(SessionStarted {
            parent: None,
            forked_from: None,
            rewind: None,
            worktree: None,
            supervised: false,
            ..SessionStarted::new(
                "/w".to_owned(),
                Variables {
                    path: "/usr/bin".to_owned(),
                    names: Vec::new(),
                    source: VariablesSource::Inherited,
                },
            )
        }),
    ))
    .unwrap();
    text.push('\n');
    text.push_str(&serde_json::to_string(&line("preamble_built", 1, &built)).unwrap());
    text.push('\n');
    text.push_str(&serde_json::to_string(&line("model_changed", 2, &switched)).unwrap());
    text.push('\n');
    std::fs::write(parent.join("events.jsonl"), text).unwrap();
    let clock = fakes::clock::FakeClock::new();
    let log = std::sync::Arc::new(
        log::Log::create(
            &home,
            SessionId::parse("s_cb4c4235214a0fad").expect("canonical session ID"),
            clock.clone(),
        )
        .unwrap(),
    );
    let dir = log.dir().to_path_buf();
    let clock: std::sync::Arc<dyn contract::clock::Clock> = clock;
    let mut prompt = crate::PromptInputs::new(
        home.clone(),
        "/bin/sh".to_owned(),
        dir.join("events.jsonl").display().to_string(),
        clock,
        100_000,
    );
    prompt.credential = Some("work".to_owned());
    let (tx, rx) = std::sync::mpsc::channel();
    let _tx = tx;
    let rules: std::sync::Arc<dyn contract::rules::Rules> = std::sync::Arc::new(NoRules);
    let forked = Loop::rewound(
        crate::Session {
            log,
            provider: std::sync::Arc::new(fakes::ScriptedProvider::new(Vec::new())),
            model: crate::Model {
                reference: "fake/model-1".to_owned(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: rx,
            tools: Vec::new(),
            permissions: crate::Permissions {
                workspace: home.display().to_string(),
                credentials: home.clone(),
                credential_files: Vec::new(),
                rules,
            },
        },
        Rewound {
            factory: None,
            overrides: Vec::new(),
            from: contract::shapes::Point {
                session_id: SessionId::parse("s_1488584fef15f5d5").expect("canonical session ID"),
                seq: Seq(2),
                project: None,
            },
            worktree: None,
            how: Continuation::Fork {
                parent: Some(contract::events::Parent {
                    session_id: SessionId::parse("s_1488584fef15f5d5")
                        .expect("canonical session ID"),
                    delegate_id: contract::JobId("j_fork".into()),
                }),
                name: Some(contract::events::SessionNamed {
                    name: Some("fork of fork of root".to_owned()),
                    by: contract::events::NamedBy::Fork,
                }),
            },
        },
    )
    .unwrap();
    assert_eq!(forked.chosen, Some(contract::ThinkingLevel::High));
    let kinds: Vec<EventKind> = log::read(&dir)
        .unwrap()
        .iter()
        .map(|line| line.kind())
        .collect();
    // The fold ends on the switch's `after`, but the session continues
    // the build at the point, whose label is unchanged: no `model_changed`.
    fakes::event_kinds::assert_kinds_multiset(
        &kinds,
        &[
            EventKind::SessionStarted,
            EventKind::SessionNamed,
            EventKind::PreambleBuilt,
        ],
        &[],
        None,
        fakes::event_kinds::COUNT_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("session_started", "session_named"),
        fakes::event_kinds::Relation::After,
        "The child's first lines after `session_started` include the source name with a provisional `fork of ` prefix when there is one.",
    );
    let lines = log::read(&dir).unwrap();
    assert_eq!(lines[0].payload["parent"]["delegate_id"], "j_fork");
    assert!(lines[0].payload.get("rewind").is_none());
    assert_eq!(lines[1].payload["name"], "fork of root");
    assert_eq!(lines[1].payload["by"], "fork");
    // The level set after the build is kept; the label is the build's.
    assert_eq!(lines[2].payload["thinking"], "high");
    assert_eq!(lines[2].payload["credential"], "work");
}

/// The old log's last line for a rewound session: its kind with a payload.
fn last_line_of(kind: &str, payload: serde_json::Value) -> Envelope {
    serde_json::from_value(json!({
        "kind": kind, "session_id": "s_aaaaaaaaaaaaaaaa",
        "ts": 2, "schema_version": 1, "seq": 5, "payload": payload,
    }))
    .unwrap()
}

/// A `rewound` payload naming `new`, at `seq` 3, with no jobs.
fn rewound_payload(new: &str, from: Option<&str>) -> serde_json::Value {
    let mut payload = json!({"new_session_id": new, "seq": 3, "jobs": []});
    if let Some(from) = from {
        payload["from_session_id"] = from.into();
    }
    payload
}

#[test]
fn rewound_from_reads_the_old_session_and_its_seq() {
    let old =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let new =
        SessionId::parse(("s_bbbbbbbbbbbbbbbb".to_owned()).as_str()).expect("canonical session ID");
    assert_eq!(
        rewound_from(
            Some(last_line_of("rewound", rewound_payload(new.as_str(), None))),
            &new,
            &old
        )
        .unwrap(),
        (
            Point {
                session_id: old.clone(),
                seq: contract::Seq(3),
                project: None,
            },
            None
        )
    );
}

#[test]
fn rewound_from_reads_the_ancestor_an_ancestor_point_names() {
    let old =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let ancestor =
        SessionId::parse(("s_cccccccccccccccc".to_owned()).as_str()).expect("canonical session ID");
    let new =
        SessionId::parse(("s_bbbbbbbbbbbbbbbb".to_owned()).as_str()).expect("canonical session ID");
    assert_eq!(
        rewound_from(
            Some(last_line_of(
                "rewound",
                rewound_payload(new.as_str(), Some(ancestor.as_str()))
            )),
            &new,
            &old
        )
        .unwrap(),
        (
            Point {
                session_id: ancestor,
                seq: contract::Seq(3),
                project: None,
            },
            None
        )
    );
}

#[test]
fn rewound_from_reads_the_summary_for_the_restarted_process() {
    let old =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let new =
        SessionId::parse(("s_bbbbbbbbbbbbbbbb".to_owned()).as_str()).expect("canonical session ID");
    let mut payload = rewound_payload(new.as_str(), None);
    payload["summary"] = "Tried X.\nReverted it.".into();
    assert_eq!(
        rewound_from(Some(last_line_of("rewound", payload)), &new, &old).unwrap(),
        (
            Point {
                session_id: old,
                project: None,
                seq: contract::Seq(3)
            },
            Some("Tried X.\nReverted it.".into())
        )
    );
}

#[test]
fn rewound_from_refuses_anything_but_a_rewound_naming_this_session() {
    let old =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let new =
        SessionId::parse(("s_bbbbbbbbbbbbbbbb".to_owned()).as_str()).expect("canonical session ID");
    let other =
        SessionId::parse(("s_dddddddddddddddd".to_owned()).as_str()).expect("canonical session ID");
    let cases: Vec<(&str, Option<Envelope>)> = vec![
        ("an empty log", None),
        (
            "a last line that is not rewound",
            Some(last_line_of("fiber_exited", json!({}))),
        ),
        (
            "a rewound naming another session",
            Some(last_line_of(
                "rewound",
                rewound_payload(other.as_str(), None),
            )),
        ),
        (
            "a rewound whose payload does not parse",
            Some(last_line_of(
                "rewound",
                json!({"new_session_id": new.as_str()}),
            )),
        ),
    ];
    for (what, last) in cases {
        match rewound_from(last, &new, &old) {
            Err(error) => {
                assert_eq!(error.code(), ErrorCode::InvalidArguments, "{what}");
                let message = error.to_string();
                assert!(
                    message.contains(old.as_str()) && message.contains(new.as_str()),
                    "{what}: {message}"
                );
            }
            Ok(point) => panic!("{what} gives a point: {point:?}"),
        }
    }
}
