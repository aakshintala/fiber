//! Admission, atomic preparation and fatal writes at the reload boundary.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]
use super::*;
use contract::events::{EventKind, PreambleReason};
use contract::inbox::Answer;
use contract::rules::{Rules, RulesError, StandingRules};
use contract::{ErrorCode, SessionId, TurnId};
use fakes::{Deadline, Scripted};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};

thread_local! { static FAIL_RELOAD_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
pub(super) fn fail_reload_write() -> bool {
    FAIL_RELOAD_WRITE.with(|fail| fail.replace(false))
}

#[test]
fn reload_invalidates_the_background_note_but_accounts_a_late_reply() {
    use crate::compaction::{
        BackgroundCoverage, BackgroundOutput, BackgroundPending, BackgroundUsage,
    };
    use contract::provider::{Input, InputSize};
    use contract::{GenerationId, Seq};

    let mut w = world();
    w.looped.ensure_preamble().unwrap();
    w.looped.conversation = vec![Input::User {
        text: "covered context".into(),
        images: Vec::new(),
    }];
    let turn = TurnId("t_reload_background".into());
    let coverage = BackgroundCoverage::new(
        Seq(w.looped.log.count().saturating_sub(1)),
        &w.looped.log.dir().display().to_string(),
        &w.looped.model.reference,
        &w.looped.cache_key,
        w.looped.conversation.clone(),
    );
    let usage = BackgroundUsage {
        turn: turn.clone(),
        model: w.looped.model.reference.clone(),
        prices: w.looped.model.cost.clone(),
        subscription: w.looped.model.subscription,
        lookup: w.looped.provider.cost_lookup(),
    };
    let (send, receive) = mpsc::channel();
    w.looped.compaction.background =
        Some(BackgroundPending::from_receiver(coverage, receive, usage));
    let (ack, rx) = ack();
    w.looped.apply_reload(prepared(), ack).unwrap();
    assert!(
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&rx, "the reload acknowledgement")
            .unwrap()
            .is_none()
    );
    assert!(w.looped.compaction.background.is_none());

    let mut reply = fakes::reply("late reloaded note");
    reply.generation_id = Some(GenerationId("g_reload_background".into()));
    reply.tokens.input = 7;
    reply.cost = Some(1.5);
    reply.input_size = InputSize {
        bytes: 12,
        media: false,
    };
    send.send(BackgroundOutput { reply: Ok(reply) }).unwrap();
    w.looped.compaction.trigger_at = None;
    w.looped.check_context(&turn).unwrap();

    let late_usage = log::read(w.looped.log.dir())
        .unwrap()
        .into_iter()
        .find(|line| {
            line.payload
                .get("generation_id")
                .is_some_and(|id| id == "g_reload_background")
        })
        .unwrap_or_else(|| panic!("the invalidated reply's usage was recorded"));
    assert_eq!(late_usage.payload["model"], "fake/model");
    assert_eq!(late_usage.payload["cost"], 1.5);
    assert!(
        w.looped.conversation.iter().all(
            |input| !matches!(input, Input::User { text, .. } if text == "late reloaded note")
        )
    );
}

#[test]
fn failed_reload_append_drops_the_ack_without_accepting_it() {
    let mut w = world();
    w.looped = w.looped.reloader(Arc::new(|_| Ok(prepared())));
    FAIL_RELOAD_WRITE.with(|fail| fail.set(true));
    let (ack, rx) = ack();
    assert!(w.looped.take_reload(ack).is_err());
    assert!(matches!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&rx),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    assert_eq!(
        kinds(&w.looped),
        ["session_started"].map(EventKind::from_name)
    );
}

#[test]
fn a_deferred_reload_runs_once_before_the_next_prompt() {
    let mut w = world();
    let calls = Arc::new(AtomicUsize::new(0));
    let called = calls.clone();
    w.looped = w.looped.reloader(Arc::new(move |_| {
        called.fetch_add(1, Ordering::SeqCst);
        Ok(prepared())
    }));
    let (ack, rx) = ack();
    let offer = contract::events::RepositoryCodeOffered {
        request_id: contract::RequestId("r_reload".into()),
        items: Vec::new(),
    };
    let mut folded = crate::offer::Folded::default();
    folded.fold(&contract::events::Event::RepositoryCodeOffered(
        offer.clone(),
    ));
    w.looped.repository = crate::offer::State::resumed(folded);
    w.looped
        .log
        .append(
            &contract::events::Event::Clients(contract::events::Clients { count: 1 }),
            None,
            None,
        )
        .unwrap();
    w.looped.answerable = true;
    w.looped = w.looped.repository_code(Arc::new(EmptyRepository));
    w.inbox
        .send(contract::inbox::Delivery::Reload(ack))
        .unwrap();
    w.inbox
        .send(contract::inbox::Delivery::Reply(
            contract::commands::Reply {
                request_id: offer.request_id,
                answer: contract::commands::ReplyAnswer::Decisions {
                    decisions: Vec::new(),
                },
            },
            Ack(Box::new(|_| {})),
        ))
        .unwrap();
    assert!(w.looped.reraise_offer().unwrap());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(matches!(
        w.looped.deferred.front(),
        Some(contract::inbox::Delivery::Reload(_))
    ));
    w.inbox
        .send(contract::inbox::Delivery::Close(Ack(Box::new(|_| {}))))
        .unwrap();
    assert!(w.looped.turn().unwrap().is_none());
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // `docs/events.md` promises `session_started` first, an offer before its
    // `repository_code_resolved`, and `extensions_loaded` and `preamble_built`
    // after `reloaded` ("Repository code", "`reloaded`", "`extensions_loaded`");
    // it leaves the rest open, so the rest is a set.
    let seen = kinds(&w.looped);
    let at = |name: &str| seen.iter().position(|kind| kind.name() == name).unwrap();
    assert_eq!(seen[0], EventKind::SessionStarted);
    assert!(at("repository_code_offered") < at("repository_code_resolved"));
    assert!(at("reloaded") < at("extensions_loaded"));
    assert!(at("reloaded") < at("preamble_built"));
    let mut set = seen.clone();
    set.sort_by(|a, b| a.name().cmp(b.name()));
    assert_eq!(
        set,
        [
            "extensions_loaded",
            "preamble_built",
            "reloaded",
            "repository_code_offered",
            "repository_code_resolved",
            "session_started"
        ]
        .map(EventKind::from_name)
    );
}
struct EmptyRepository;
impl contract::repository::RepositoryCode for EmptyRepository {
    fn file(&self, _: &str) -> Result<String, contract::shapes::Failure> {
        Err(contract::shapes::Failure {
            code: contract::ErrorCode::IoFailed,
            message: "This fake does not read offered files.".into(),
            retry_after_ms: None,
            provider: None,
        })
    }
    fn unapproved(&self) -> Result<Vec<contract::repository::Unapproved>, Failure> {
        Ok(Vec::new())
    }
    fn decide(
        &self,
        _: &contract::events::OfferedItem,
        _: contract::events::OfferDecision,
    ) -> Result<contract::repository::Decided, Failure> {
        unreachable!("the pending offer has no items")
    }
}
struct EmptyRules;
impl Rules for EmptyRules {
    fn read(&self) -> Result<StandingRules, RulesError> {
        Ok(StandingRules::default())
    }
    fn remember(&self, _: &str, _: &str, _: &SessionId) -> Result<(), RulesError> {
        Ok(())
    }
}

struct World {
    looped: Loop,
    inbox: mpsc::Sender<contract::inbox::Delivery>,
    _home: fakes::TempDir,
}
fn world() -> World {
    let started = crate::test_world::Builder::new(vec![Scripted::text("done")])
        .session_id("s_dcf1efa7715a3af0")
        .events_path("events.jsonl")
        .workspace_at_home()
        .rules(Arc::new(EmptyRules))
        .build();
    World {
        looped: started.looped,
        inbox: started.inbox,
        _home: started.home,
    }
}
fn prepared() -> ReloadPrepared {
    ReloadPrepared {
        prompt: PromptPatch {
            system: Some("new system".into()),
            append: None,
            extensions: Vec::new(),
            extension_dirs: Vec::new(),
            extension_sections: Vec::new(),
            skills_disabled: Vec::new(),
            cache_lifetime: CacheLifetime::FiveMinutes,
            deferrals: Default::default(),
            modes: Default::default(),
        },
        tools: Vec::new(),
        extensions: Vec::new(),
        notices: Vec::new(),
        server_sync: ServerSync {
            servers: contract::events::ReloadedServers {
                kept: Vec::new(),
                restarted: Vec::new(),
                started: Vec::new(),
                stopped: Vec::new(),
            },
            server_records: Vec::new(),
            server_failures: Vec::new(),
            new_prompts: None,
        },
        extension_failures: Vec::new(),
        hooks: None,
        connection: None,
        reviewer: Err(Failure {
            code: ErrorCode::NoModel,
            message: "new reviewer failure".into(),
            retry_after_ms: None,
            provider: None,
        }),
        reviewer_observe: None,
        credential_files: vec![PathBuf::from("/read/credential")],
        settings: ReloadSettings {
            reviewer_notes: "new notes".into(),
            limits: BlockLimits::default(),
            retry: Retry::default(),
            compaction: CompactionSettings::default(),
            budget: Some(10.0),
            idle_exit: Some(Duration::from_secs(100)),
            warm_cap: Some(2),
        },
        installed: Box::new(|| {}),
    }
}
fn ack() -> (Ack, mpsc::Receiver<Answer>) {
    let (tx, rx) = mpsc::channel();
    (Ack(Box::new(move |answer| tx.send(answer).unwrap())), rx)
}
fn kinds(looped: &Loop) -> Vec<EventKind> {
    log::read(looped.log.dir())
        .unwrap()
        .into_iter()
        .map(|line| line.kind())
        .collect()
}

/// Hooks holding one recorded state line: `take_state_lines` hands it
/// out once, as the late preparation's fresh hooks would a turn that ran
/// while the await was queued.
struct StatefulHooks {
    state: Mutex<Vec<contract::events::Event>>,
}

impl contract::hook::Hooks for StatefulHooks {
    fn take_state_lines(&self) -> Vec<contract::events::Event> {
        std::mem::take(&mut *self.state.lock().unwrap())
    }
    fn after_tool(
        &self,
        _call: &contract::hook::AfterToolCall<'_>,
    ) -> contract::hook::AfterToolAnswer {
        contract::hook::AfterToolAnswer {
            outcome: contract::hook::AfterToolOutcome::Unchanged,
            changed_by: Vec::new(),
            notices: Vec::new(),
        }
    }
    fn before_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::BeforeToolAnswer {
        contract::hook::BeforeToolAnswer {
            outcome: contract::hook::BeforeToolOutcome::Unchanged,
            notices: Vec::new(),
        }
    }
    fn check_tool(
        &self,
        _call: &contract::hook::BeforeToolCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }
    fn before_message(
        &self,
        _message: &contract::hook::BeforeMessage<'_>,
    ) -> contract::hook::BeforeMessageAnswer {
        contract::hook::BeforeMessageAnswer {
            outcome: contract::hook::BeforeMessageOutcome::Passed {
                replaced: None,
                context: Vec::new(),
            },
            notices: Vec::new(),
        }
    }
    fn session_start(
        &self,
        _start: &contract::hook::SessionStart<'_>,
    ) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }
    fn turn_start(&self, _turn: &contract::hook::TurnStart<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }
    fn before_model_call(
        &self,
        _call: &contract::hook::BeforeModelCall<'_>,
    ) -> contract::hook::CheckAnswer {
        contract::hook::CheckAnswer {
            outcome: contract::hook::CheckOutcome::Passed,
            notices: Vec::new(),
        }
    }
    fn turn_end(&self, _end: &contract::hook::TurnEnd<'_>) -> contract::hook::ContextAnswer {
        contract::hook::ContextAnswer {
            outcome: contract::hook::ContextOutcome::Added(Vec::new()),
            notices: Vec::new(),
        }
    }
    fn before_compaction(
        &self,
        _compaction: &contract::hook::BeforeCompaction<'_>,
    ) -> contract::hook::BeforeCompactionAnswer {
        fakes::no_note()
    }
    fn deliver_to(&self, _inbox: std::sync::mpsc::Sender<contract::inbox::Delivery>) {}
}

#[test]
fn a_late_apply_drains_the_prepared_hooks_state() {
    let mut w = world();
    let hooks = Arc::new(StatefulHooks {
        state: Mutex::new(vec![contract::events::Event::Notice(
            contract::events::Notice {
                code: ErrorCode::IoFailed,
                message: "a turn that ran while the await was queued".into(),
                extension: None,
            },
        )]),
    });
    let mut prep = prepared();
    prep.hooks = Some(hooks.clone());
    w.looped.apply_late(prep).unwrap();
    assert!(
        hooks.state.lock().unwrap().is_empty(),
        "the drain takes the recorded state, as `apply_reload` does"
    );
    assert_eq!(
        kinds(&w.looped),
        ["session_started", "extensions_loaded"].map(EventKind::from_name)
    );
}

#[test]
fn closing_busy_and_rewound_refuse_without_preparing_or_writing() {
    for state in ["closing", "busy", "rewound"] {
        let mut w = world();
        let called = Arc::new(AtomicUsize::new(0));
        let calls = called.clone();
        w.looped = w.looped.reloader(Arc::new(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(prepared())
        }));
        let (ack, rx) = ack();
        match state {
            "closing" => {
                w.looped.closing = true;
                w.looped.take_reload(ack).unwrap();
            }
            "busy" => w
                .looped
                .admit_running(
                    contract::inbox::Delivery::Reload(ack),
                    &TurnId("t_busy".into()),
                )
                .unwrap(),
            _ => {
                w.looped.rewound = true;
                w.looped
                    .admit_idle(
                        contract::inbox::Delivery::Reload(ack),
                        &mut crate::inbox::TurnInput::of(Vec::new()),
                    )
                    .unwrap();
            }
        }
        let rejection = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap_err();
        if state == "busy" {
            assert_eq!(rejection.message, "A turn is running; reload once it ends.");
        }
        assert_eq!(
            rejection.code,
            if state == "busy" {
                ErrorCode::Busy
            } else {
                ErrorCode::Closing
            }
        );
        assert_eq!(called.load(Ordering::SeqCst), 0);
        assert_eq!(
            kinds(&w.looped),
            ["session_started"].map(EventKind::from_name)
        );
    }
}

#[test]
fn no_reloader_is_invalid_arguments() {
    let mut w = world();
    let (ack, rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap_err()
            .code,
        ErrorCode::InvalidArguments
    );
    assert_eq!(
        kinds(&w.looped),
        ["session_started"].map(EventKind::from_name)
    );
}

#[test]
fn applied_reload_swaps_settings_before_installation_and_accepts_after_the_event() {
    let mut w = world();
    let log = w.looped.log.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    w.looped = w.looped.reloader(Arc::new(move |_| {
        let mut next = prepared();
        let seen = recorded.clone();
        let log = log.clone();
        next.installed = Box::new(move || seen.lock().unwrap().push(log.count()));
        Ok(next)
    }));
    let (tx, rx) = mpsc::channel();
    let log = w.looped.log.clone();
    w.looped
        .take_reload(Ack(Box::new(move |answer| {
            assert_eq!(log.count(), 2);
            tx.send(answer).unwrap();
        })))
        .unwrap();
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(*seen.lock().unwrap(), [1]);
    assert_eq!(
        kinds(&w.looped),
        [
            "session_started",
            "reloaded",
            "extensions_loaded",
            "preamble_built"
        ]
        .map(EventKind::from_name)
    );
    assert_eq!(w.looped.preamble_reason, PreambleReason::Reload);
    assert_eq!(w.looped.prompt.system.as_deref(), Some("new system"));
    assert_eq!(w.looped.prompt.cache_lifetime, CacheLifetime::FiveMinutes);
    assert_eq!(w.looped.reviewer_notes, "new notes");
    assert_eq!(
        w.looped.reviewer.as_ref().err().unwrap().message,
        "new reviewer failure"
    );
    assert_eq!(w.looped.reviewer_sent, None);
    assert_eq!(
        w.looped.credential_files,
        [PathBuf::from("/read/credential")]
    );
    assert_eq!(w.looped.budget, Some(10.0));
    assert_eq!(w.looped.idle_exit, Some(Duration::from_secs(100)));
    assert!(!w.looped.opened);
}

#[test]
fn failed_preamble_append_ends_after_the_reload_ack_is_accepted() {
    let mut w = world();
    w.looped = w.looped.reloader(Arc::new(|_| Ok(prepared())));
    crate::timing_tests::arm_fail_preamble_write();
    let (ack, rx) = ack();
    assert!(w.looped.take_reload(ack).is_err());
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(
        kinds(&w.looped),
        ["session_started", "reloaded", "extensions_loaded"].map(EventKind::from_name)
    );
}

#[test]
fn a_reload_with_a_connection_sends_later_requests_through_it() {
    let mut w = world();
    let restored = Arc::clone(&world().looped.provider);
    let next = Arc::clone(&restored);
    w.looped = w.looped.reloader(Arc::new(move |_| {
        let mut ready = prepared();
        ready.connection = Some(crate::reload::Connection {
            provider: Arc::clone(&next),
            observe: None,
        });
        Ok(ready)
    }));
    let (ack, _rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert!(Arc::ptr_eq(&w.looped.provider, &restored));
}

#[test]
fn a_reload_groups_the_prepared_notices_by_code() {
    // One reload pass's prepared notices reach the log as one notice per
    // code: the two `extension_shadowed` notices become one naming both
    // installs, in complete event order (`docs/errors.md`, "Registry":
    // one per code).
    let mut w = world();
    w.looped = w.looped.reloader(Arc::new(|_| {
        let mut ready = prepared();
        ready.notices = vec![
            contract::events::Notice {
                code: ErrorCode::ExtensionShadowed,
                message:
                    "The repository's approved copy of `a` loads in place of the personal install."
                        .into(),
                extension: Some("a".into()),
            },
            contract::events::Notice {
                code: ErrorCode::ExtensionShadowed,
                message:
                    "The repository's approved copy of `b` loads in place of the personal install."
                        .into(),
                extension: Some("b".into()),
            },
        ];
        Ok(ready)
    }));
    let mut watcher = w.looped.log.watch();
    let (ack, rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .is_ok()
    );
    // The notice is ephemeral, so the durable read skips it: the watcher
    // sees the reload's own writes in order.
    let streamed = fakes::within(
        "the reload's lines",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut streamed = Vec::new();
            while let Ok(Some(line)) = watcher.recv() {
                let done = line.kind() == EventKind::PreambleBuilt;
                streamed.push(line);
                if done {
                    break;
                }
            }
            streamed
        },
    );
    let seen: Vec<EventKind> = streamed.iter().map(|line| line.kind()).collect();
    assert_eq!(
        seen,
        [
            EventKind::Reloaded,
            EventKind::ExtensionsLoaded,
            EventKind::Notice,
            EventKind::PreambleBuilt
        ]
    );
    let notices: Vec<_> = streamed
        .iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].payload["code"], "extension_shadowed");
    assert_eq!(notices[0].payload.get("extension"), None);
    let message = notices[0].payload["message"].as_str().unwrap();
    assert!(
        message.starts_with("2 extensions are shadowed:"),
        "{message}"
    );
    assert!(message.contains("`a` loads in place"), "{message}");
    assert!(message.contains("`b` loads in place"), "{message}");
}

#[test]
fn a_preparer_cancel_rejects_without_applying() {
    let mut w = world();
    w.looped = w.looped.reloader(Arc::new(|_| {
        Err(Rejection {
            code: ErrorCode::Closing,
            message: "shutdown".into(),
        })
    }));
    let (ack, rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap_err()
            .code,
        ErrorCode::Closing
    );
    assert_eq!(
        kinds(&w.looped),
        ["session_started"].map(EventKind::from_name)
    );
}

/// A tool that only names itself: the reconnect merge test registers
/// and removes it without ever calling it.
struct NamedTool(&'static str);

impl contract::tool::Tool for NamedTool {
    fn definition(&self) -> contract::provider::ToolDefinition {
        contract::provider::ToolDefinition {
            name: self.0.into(),
            description: "reconnect test tool".into(),
            input_schema: serde_json::Value::Object(serde_json::Map::new()),
            deferred: false,
            hosted: None,
        }
    }
    fn runs_scripts(&self) -> bool {
        self.0 == "codemode"
    }
    fn effects(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<contract::tool::Effects, contract::tool::EffectsError> {
        panic!("never called")
    }
    fn run(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
        _: &dyn contract::tool::Cancel,
        _: &dyn contract::emit::Emit,
    ) -> contract::tool::Output {
        panic!("never called")
    }
}

#[test]
fn reload_keeps_script_only_skill_listing_and_reports_actual_changes() {
    let mut w = world();
    let place = w._home.path().join(".agents/skills/a");
    std::fs::create_dir_all(&place).unwrap();
    std::fs::write(
        place.join("SKILL.md"),
        "---\nname: a\ndescription: A skill.\n---\nBody.\n",
    )
    .unwrap();
    let collected = crate::opening::collect(&w.looped.prompt, w._home.path());
    assert_eq!(collected.message.skills.len(), 1);
    w.looped.skills.opened(
        collected.found,
        Vec::new(),
        &collected.message.skills,
        &collected.notices,
    );
    w.looped.opened = true;
    let added = w._home.path().join(".agents/skills/b");
    std::fs::create_dir_all(&added).unwrap();
    std::fs::write(
        added.join("SKILL.md"),
        "---\nname: b\ndescription: Another skill.\n---\nBody.\n",
    )
    .unwrap();
    let mut reload = prepared();
    reload
        .prompt
        .modes
        .tools
        .insert("skill".into(), crate::ToolMode::ScriptOnly);
    reload.tools = vec![
        ("builtin".into(), Arc::new(NamedTool("skill"))),
        ("extension".into(), Arc::new(NamedTool("codemode"))),
    ];
    let (ack, _rx) = ack();
    w.looped.apply_reload(reload, ack).unwrap();
    assert!(w.looped.skills.check().changed.is_none());
    let changes: Vec<_> = log::read(w.looped.log.dir())
        .unwrap()
        .into_iter()
        .filter(|line| line.kind() == EventKind::SkillsChanged)
        .collect();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].payload["added"][0]["name"], "b");
    assert_eq!(changes[0].payload["added"].as_array().unwrap().len(), 1);
}

#[test]
fn take_reconnect_without_a_reconnector_rejects_invalid_arguments() {
    let mut w = world();
    let (ack, rx) = ack();
    w.looped.take_reconnect("db".into(), ack).unwrap();
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap_err()
            .code,
        ErrorCode::InvalidArguments
    );
    assert_eq!(
        kinds(&w.looped),
        ["session_started"].map(EventKind::from_name)
    );
}

#[test]
fn take_reconnect_merges_the_registry_and_writes_the_records_before_accepting() {
    let mut w = world();
    let stale = Arc::new(NamedTool("db__old"));
    w.looped.tools.insert(
        "db__old".into(),
        (
            "db".into(),
            Arc::clone(&stale) as Arc<dyn contract::tool::Tool>,
            stale.definition(),
        ),
    );
    w.looped = w.looped.reconnector(Arc::new(|server, _collect| {
        assert_eq!(server, "db");
        let fresh = Arc::new(NamedTool("db__list"));
        Ok(Reconnected {
            tools: vec![(
                "db".into(),
                Arc::clone(&fresh) as Arc<dyn contract::tool::Tool>,
            )],
            removed: vec!["db__old".into()],
            records: vec![contract::tool::ServerRecord::Ready(
                contract::events::McpServerReady {
                    server: "db".into(),
                },
            )],
        })
    }));
    let (ack, rx) = ack();
    w.looped.take_reconnect("db".into(), ack).unwrap();
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .is_ok()
    );
    assert!(w.looped.tools.contains_key("db__list"));
    assert!(!w.looped.tools.contains_key("db__old"));
    assert!(kinds(&w.looped).contains(&EventKind::McpServerReady));
}

#[test]
fn reconnects_in_one_idle_batch_start_one_failing_process() {
    fakes::within(
        "same-batch reconnects",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        || {
            for deferred in [false, true] {
                let mut w = world();
                // world injects FakeClock. No elapsed time drives this case and
                // no clock advance is needed: both requests precede admission.
                let spawns = w._home.path().join("spawns");
                let counter = spawns.clone();
                w.looped = w.looped.reconnector(Arc::new(move |server, collect| {
                    let status = std::process::Command::new("/bin/sh")
                        .args(["-c", "printf 'spawn\\n' >> \"$1\"; exit 1", "failed-start"])
                        .arg(&counter)
                        .status()
                        .expect("the failing child starts");
                    assert!(!status.success());
                    collect(server);
                    Ok(Reconnected {
                        tools: Vec::new(),
                        removed: Vec::new(),
                        records: vec![contract::tool::ServerRecord::Failed(
                            contract::events::McpServerFailed {
                                server: server.into(),
                                reason: contract::events::ServerFailure::StartFailed,
                                will_restart: false,
                                error: Failure {
                                    code: ErrorCode::McpServerUnavailable,
                                    message: "child exited 1".into(),
                                    retry_after_ms: None,
                                    provider: None,
                                },
                            },
                        )],
                    })
                }));
                let mut answers = Vec::new();
                // Enqueue both before wait_for_turn is called. With no hooks,
                // its first recv and snapshot necessarily take this same batch.
                for _ in 0..2 {
                    let (ack, answer) = ack();
                    let delivery = contract::inbox::Delivery::McpReconnect(
                        contract::commands::McpServerArgs {
                            server: "db".into(),
                        },
                        ack,
                    );
                    if deferred {
                        w.looped.deferred.push_back(delivery);
                    } else {
                        w.inbox.send(delivery).unwrap();
                    }
                    answers.push(answer);
                }
                w.inbox
                    .send(contract::inbox::Delivery::Close(Ack(Box::new(|_| {}))))
                    .unwrap();
                assert!(w.looped.wait_for_turn().unwrap().is_none());
                for answer in answers {
                    assert!(
                        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                            .recv_or_fail(&answer, "each reconnect is accepted")
                            .unwrap()
                            .is_none()
                    );
                }
                // `docs/mcp.md`, "Servers, their state and the per-server
                // commands": quick reconnects start the server once, failed too.
                assert_eq!(std::fs::read_to_string(&spawns).unwrap(), "spawn\n");
                let failed: Vec<_> = log::read(w.looped.log.dir())
                    .unwrap()
                    .into_iter()
                    .filter(|line| line.kind() == EventKind::McpServerFailed)
                    .collect();
                assert_eq!(failed.len(), 1);
                assert_eq!(failed[0].payload["server"], "db");
            }
        },
    );
}

#[test]
fn a_duplicate_behind_a_rejected_reconnect_keeps_its_own_verdict() {
    let mut w = world();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    w.looped = w.looped.reconnector(Arc::new(move |server, _collect| {
        assert_eq!(server, "unknown");
        counted.fetch_add(1, Ordering::SeqCst);
        Err(Rejection {
            code: ErrorCode::InvalidArguments,
            message: "nothing declares unknown".into(),
        })
    }));
    let (duplicate, duplicate_answer) = ack();
    w.inbox
        .send(contract::inbox::Delivery::McpReconnect(
            contract::commands::McpServerArgs {
                server: "unknown".into(),
            },
            duplicate,
        ))
        .unwrap();
    let (first, first_answer) = ack();
    w.looped.take_reconnect("unknown".into(), first).unwrap();
    let contract::inbox::Delivery::McpReconnect(args, second) = w.looped.inbox.try_recv().unwrap()
    else {
        panic!("a rejected attempt leaves the duplicate queued");
    };
    w.looped.take_reconnect(args.server, second).unwrap();
    for answer in [first_answer, duplicate_answer] {
        let failure = Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&answer, "each rejection")
            .unwrap_err();
        assert_eq!(failure.code, ErrorCode::InvalidArguments);
        assert_eq!(failure.message, "nothing declares unknown");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let mut recorded = kinds(&w.looped);
    recorded.sort_by(|a, b| a.name().cmp(b.name()));
    assert_eq!(recorded, ["session_started"].map(EventKind::from_name));
}

#[test]
fn reconnect_duplicates_accept_after_the_shared_outcome_and_a_later_retry_runs() {
    use contract::events::{McpServerFailed, McpServerReady, ServerFailure};
    for ready in [false, true] {
        let mut w = world();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let (joined, answer) = ack();
        let (observed, publication) = mpsc::channel();
        let log = Arc::clone(&w.looped.log);
        let expected = if ready {
            "mcp_server_ready"
        } else {
            "mcp_server_failed"
        };
        w.inbox
            .send(contract::inbox::Delivery::McpReconnect(
                contract::commands::McpServerArgs {
                    server: "db".into(),
                },
                Ack(Box::new(move |outcome| {
                    // An accepted join cannot precede the durable server outcome
                    // (`docs/mcp.md`, "Servers, their state and the per-server commands").
                    assert_eq!(
                        log::read(log.dir()).unwrap().last().unwrap().kind(),
                        EventKind::from_name(expected)
                    );
                    observed.send(()).unwrap();
                    (joined.0)(outcome);
                })),
            ))
            .unwrap();
        let pending = Arc::new(Mutex::new(answer));
        let before = Arc::clone(&pending);
        w.looped = w.looped.reconnector(Arc::new(move |server, collect| {
            assert_eq!(server, "db");
            let attempt = counted.fetch_add(1, Ordering::SeqCst);
            collect(server);
            let expected = if attempt == 0 {
                mpsc::TryRecvError::Empty
            } else {
                mpsc::TryRecvError::Disconnected
            };
            assert_eq!(before.lock().unwrap().try_recv().unwrap_err(), expected);
            let record = if ready {
                contract::tool::ServerRecord::Ready(McpServerReady {
                    server: server.into(),
                })
            } else {
                contract::tool::ServerRecord::Failed(McpServerFailed {
                    server: server.into(),
                    reason: ServerFailure::StartFailed,
                    will_restart: false,
                    error: Failure {
                        code: ErrorCode::McpServerUnavailable,
                        message: "start failed".into(),
                        retry_after_ms: None,
                        provider: None,
                    },
                })
            };
            Ok(Reconnected {
                tools: Vec::new(),
                removed: Vec::new(),
                records: vec![record],
            })
        }));
        let (first, first_answer) = ack();
        w.looped.take_reconnect("db".into(), first).unwrap();
        assert!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv_or_fail(&first_answer, "first reconnect")
                .is_ok()
        );
        assert!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv_or_fail(&pending.lock().unwrap(), "joined reconnect")
                .is_ok()
        );
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv_or_fail(&publication, "published before accepting the join");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The completed join is not a cached answer: a subsequent command
        // reaches the start entry point again, even after a failed start.
        let (retry, retry_answer) = ack();
        w.looped.take_reconnect("db".into(), retry).unwrap();
        assert!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv_or_fail(&retry_answer, "later reconnect")
                .is_ok()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // Count outcomes without pinning incidental event order; the ack
        // callback above checks the required publication-before-accept edge.
        let mut recorded = kinds(&w.looped);
        recorded.sort_by(|a, b| a.name().cmp(b.name()));
        assert_eq!(
            recorded.iter().map(|kind| kind.name()).collect::<Vec<_>>(),
            [expected, expected, "session_started"]
        );
    }
}

#[test]
fn applied_reload_writes_server_records_before_reloaded_with_the_grouping() {
    use contract::events::{
        EventKind, McpServerFailed, McpServerReady, ReloadFailure, ServerFailure,
    };
    let mut w = world();
    w.looped = w.looped.reloader(Arc::new(|_| {
        let mut next = prepared();
        next.server_sync.servers.kept = vec!["keep".into()];
        next.server_sync.servers.restarted = vec!["changed".into()];
        next.server_sync.servers.started = vec!["new".into()];
        next.server_sync.servers.stopped = vec!["gone".into()];
        next.server_sync.server_records = vec![
            contract::tool::ServerRecord::Ready(McpServerReady {
                server: "changed".into(),
            }),
            contract::tool::ServerRecord::Failed(McpServerFailed {
                server: "flaky".into(),
                reason: ServerFailure::StartFailed,
                will_restart: false,
                error: Failure {
                    code: ErrorCode::McpServerUnavailable,
                    message: "the start failed".into(),
                    retry_after_ms: None,
                    provider: None,
                },
            }),
        ];
        next.server_sync.server_failures = vec![ReloadFailure {
            server: "flaky".into(),
            reason: ServerFailure::StartFailed,
            error: Failure {
                code: ErrorCode::McpServerUnavailable,
                message: "the start failed".into(),
                retry_after_ms: None,
                provider: None,
            },
        }];
        Ok(next)
    }));
    let (ack, rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .is_ok()
    );
    assert_eq!(
        kinds(&w.looped),
        [
            "session_started",
            "mcp_server_ready",
            "mcp_server_failed",
            "reloaded",
            "extensions_loaded",
            "preamble_built"
        ]
        .map(EventKind::from_name)
    );
    let lines: Vec<_> = log::read(w.looped.log.dir())
        .unwrap()
        .into_iter()
        .map(|line| {
            contract::events::Event::from_envelope(&line)
                .unwrap()
                .unwrap()
        })
        .collect();
    let mut found = None;
    for event in &lines {
        if let contract::events::Event::Reloaded(reloaded) = event {
            found = Some(reloaded);
            break;
        }
    }
    let reloaded = found.unwrap();
    assert_eq!(
        reloaded.servers,
        contract::events::ReloadedServers {
            kept: vec!["keep".into()],
            restarted: vec!["changed".into()],
            started: vec!["new".into()],
            stopped: vec!["gone".into()],
        }
    );
    let failed = reloaded.failed.as_ref().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].server, "flaky");
    assert_eq!(failed[0].reason, ServerFailure::StartFailed);
}

#[test]
fn applied_reload_publishes_extension_failures_without_server_failures() {
    use contract::events::ExtensionFailure;
    let mut w = world();
    w.looped = w.looped.reloader(Arc::new(|_| {
        let mut next = prepared();
        next.extension_failures = vec![ExtensionFailure {
            provider: "acme".into(),
            extension: Some("acme-ext".into()),
            error: Failure {
                code: ErrorCode::ExtensionFailed,
                message: "boom".into(),
                retry_after_ms: None,
                provider: None,
            },
        }];
        Ok(next)
    }));
    let (ack, rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .is_ok()
    );
    let lines: Vec<_> = log::read(w.looped.log.dir())
        .unwrap()
        .into_iter()
        .map(|line| {
            contract::events::Event::from_envelope(&line)
                .unwrap()
                .unwrap()
        })
        .collect();
    let mut found = None;
    for event in &lines {
        if let contract::events::Event::Reloaded(reloaded) = event {
            found = Some(reloaded);
            break;
        }
    }
    let reloaded = found.unwrap();
    // No server failed, so the server field stays as it is today.
    assert_eq!(reloaded.failed, None);
    let failures = reloaded.extension_failures.as_ref().unwrap();
    // One prepared failing registration is one entry (`docs/events.md`,
    // "`reloaded`"), so the count is promised (`docs/testing.md`,
    // "Event streams").
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].provider, "acme");
    assert_eq!(failures[0].extension.as_deref(), Some("acme-ext"));
    assert_eq!(failures[0].error.code, ErrorCode::ExtensionFailed);
    assert_eq!(failures[0].error.message, "boom");
}

#[test]
fn applied_reload_publishes_extension_failures_beside_server_failures() {
    use contract::events::{ExtensionFailure, ReloadFailure, ServerFailure};
    let mut w = world();
    w.looped = w.looped.reloader(Arc::new(|_| {
        let mut next = prepared();
        next.server_sync.server_failures = vec![ReloadFailure {
            server: "flaky".into(),
            reason: ServerFailure::StartFailed,
            error: Failure {
                code: ErrorCode::McpServerUnavailable,
                message: "the start failed".into(),
                retry_after_ms: None,
                provider: None,
            },
        }];
        // One entry naming its extension, one without: the publish
        // keeps each entry as prepared, never null.
        next.extension_failures = vec![
            ExtensionFailure {
                provider: "acme".into(),
                extension: Some("acme-ext".into()),
                error: Failure {
                    code: ErrorCode::ExtensionFailed,
                    message: "boom".into(),
                    retry_after_ms: None,
                    provider: None,
                },
            },
            ExtensionFailure {
                provider: "bare".into(),
                extension: None,
                error: Failure {
                    code: ErrorCode::ExtensionFailed,
                    message: "refresh missed".into(),
                    retry_after_ms: None,
                    provider: None,
                },
            },
        ];
        Ok(next)
    }));
    let (ack, rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .is_ok()
    );
    let lines: Vec<_> = log::read(w.looped.log.dir())
        .unwrap()
        .into_iter()
        .map(|line| {
            contract::events::Event::from_envelope(&line)
                .unwrap()
                .unwrap()
        })
        .collect();
    let mut found = None;
    for event in &lines {
        if let contract::events::Event::Reloaded(reloaded) = event {
            found = Some(reloaded);
            break;
        }
    }
    let reloaded = found.unwrap();
    let failed = reloaded.failed.as_ref().unwrap();
    // The single prepared server failure is one `failed` entry
    // (`docs/events.md`, "`reloaded`"), so the count is promised
    // (`docs/testing.md`, "Event streams").
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].server, "flaky");
    let failures = reloaded.extension_failures.as_ref().unwrap();
    // Two prepared failing registrations are two entries (`docs/events.md`,
    // "`reloaded`"), so the count is promised (`docs/testing.md`,
    // "Event streams"); the doc promises no order, so the entries are
    // asserted as a set.
    assert_eq!(failures.len(), 2);
    let acme = failures.iter().find(|f| f.provider == "acme").unwrap();
    assert_eq!(acme.extension.as_deref(), Some("acme-ext"));
    let bare = failures.iter().find(|f| f.provider == "bare").unwrap();
    assert_eq!(bare.extension, None);
}

#[test]
fn an_appended_prompt_row_fetches_through_the_carried_sources() {
    use contract::events::CommandInfo;
    use contract::shapes::ContentPart;
    fn row(tag: &str, name: &str) -> CommandInfo {
        CommandInfo {
            name: name.into(),
            description: "A prompt.".into(),
            argument_hint: None,
            tag: tag.into(),
            extension: false,
        }
    }
    let old: crate::FetchPrompt = Arc::new(|_, _, _, _| contract::tool::Output {
        error: Some(Failure {
            code: ErrorCode::InvalidArguments,
            message: "the startup fetch".into(),
            retry_after_ms: None,
            provider: None,
        }),
        ..contract::tool::Output::default()
    });
    let extra: crate::FetchPrompt = Arc::new(|server, prompt, _, _| {
        assert_eq!(server, "new");
        assert_eq!(prompt, "greet");
        contract::tool::Output {
            content: vec![ContentPart::Text { text: "hi".into() }],
            ..contract::tool::Output::default()
        }
    });
    let mut w = world();
    w.looped = w.looped.server_prompts(crate::ServerPrompts {
        rows: vec![row("old", "before")],
        fetch: old,
    });
    w.looped = w.looped.reloader(Arc::new(move |_| {
        let mut p = prepared();
        // Rows and fetch travel as one value: new rows without their
        // fetch cannot be represented, so appended rows always answer
        // through the carried sources.
        p.server_sync.new_prompts = Some((vec![row("new", "greet")], Arc::clone(&extra)));
        Ok(p)
    }));
    let (ack, rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap()
            .is_none()
    );
    let prompts = w
        .looped
        .server_prompts
        .as_ref()
        .expect("prompts stay installed");
    assert_eq!(
        prompts.rows.len(),
        2,
        "the appended row joins, every startup row stays"
    );
    let cancel = crate::TurnCancel::default();
    let fetched = (prompts.fetch)("new", "greet", "", &cancel);
    assert!(fetched.error.is_none());
    assert!(matches!(&fetched.content[..], [ContentPart::Text { text }] if text == "hi"));
    let kept = (prompts.fetch)("old", "before", "", &cancel);
    assert_eq!(
        kept.error.map(|error| error.code),
        Some(ErrorCode::InvalidArguments)
    );
}

// Reload, round 23: every comparison of the prompt-row merge is
// independently decisive — the first of each tag-and-name wins, and any
// other combination appends.

#[test]
fn merge_command_rows_keeps_the_first_of_each_tag_and_name() {
    // Bites the three merge-predicate mutants (`tag ==`→`!=`, `&&`→`||`,
    // `name ==`→`!=`): an identical row appends nothing, while a row
    // differing in either comparison appends. Each mutation misfiles at
    // least one row below.
    use contract::events::CommandInfo;
    fn row(tag: &str, name: &str) -> CommandInfo {
        CommandInfo {
            name: name.into(),
            description: "A prompt.".into(),
            argument_hint: None,
            tag: tag.into(),
            extension: false,
        }
    }
    let mut rows = vec![row("old", "before")];
    ServerSync::merge_command_rows(&mut rows, &[row("old", "before")]);
    assert_eq!(rows.len(), 1, "an identical row appends nothing");
    let mut rows = vec![row("old", "before")];
    ServerSync::merge_command_rows(&mut rows, &[row("old", "after")]);
    assert_eq!(rows.len(), 2, "the same tag with a new name appends");
    let mut rows = vec![row("old", "before")];
    ServerSync::merge_command_rows(&mut rows, &[row("new", "before")]);
    assert_eq!(rows.len(), 2, "a new tag with the same name appends");
    let mut rows = vec![row("old", "before")];
    ServerSync::merge_command_rows(&mut rows, &[row("new", "after")]);
    assert_eq!(rows.len(), 2, "a new tag with a new name appends");
}

/// A shell-like tool whose definition reflects a shared flag, mirroring the
/// real shell's availability-qualified sentence for the reload seam test.
struct ReloadShell {
    enabled: Arc<std::sync::Mutex<bool>>,
}

impl contract::tool::Tool for ReloadShell {
    fn definition(&self) -> contract::provider::ToolDefinition {
        let enabled = *self.enabled.lock().unwrap();
        let mut description =
            "Runs a command in a new process session. `command` is the command.".to_owned();
        if enabled {
            description.push_str(
                " When the session sandbox is on and available, the call runs confined \
                 with no sockets and writes limited to the workspace, temp and granted paths; \
                 a call with `unconfined: true` or `detach` set runs outside the sandbox \
                 and is reviewed as with the sandbox off.",
            );
        }
        contract::provider::ToolDefinition {
            name: "shell".to_owned(),
            description,
            input_schema: serde_json::json!({"type": "object"}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<contract::tool::Effects, contract::tool::EffectsError> {
        panic!("effects not used in reload seam test")
    }

    fn run(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
        _: &dyn contract::tool::Cancel,
        _: &dyn contract::emit::Emit,
    ) -> contract::tool::Output {
        panic!("run not used in reload seam test")
    }
}

#[test]
fn a_reload_rebuilds_through_the_seam_with_reason_reload() {
    let enabled = Arc::new(std::sync::Mutex::new(false));
    let mut w = world();
    // Hold a warming request so the seam must drop it.
    w.looped.warming.set_cap(Some(1));
    let request = contract::provider::ModelRequest {
        system_prompt: String::new(),
        tools: Vec::new(),
        thinking: None,
        tool_choice: "auto".to_owned(),
        cache_lifetime: contract::events::CacheLifetime::FiveMinutes,
        cache_key: String::new(),
        conversation: Vec::new().into(),
        previous_end: None,
        sent_tools: None,
        max_output_tokens: None,
        media: Default::default(),
    };
    let now = w.looped.log.clock().now();
    w.looped.warming.record(&request, now);
    assert!(w.looped.warming.held().is_some());
    let shell: Arc<dyn contract::tool::Tool> = Arc::new(ReloadShell {
        enabled: Arc::clone(&enabled),
    });
    let flag = Arc::clone(&enabled);
    w.looped = w.looped.reloader(Arc::new(move |_| {
        let mut next = prepared();
        // The registry starts stale (off) while the install flips the shared
        // flag on, mirroring `refresh_sandbox` running inside the install
        // after the registration: the seam must publish the fresh bytes.
        next.tools = vec![("builtin".to_owned(), Arc::clone(&shell))];
        next.notices = vec![contract::events::Notice {
            code: contract::ErrorCode::Sandbox,
            message: "Sandbox on after /reload.".to_owned(),
            extension: None,
        }];
        let flag = Arc::clone(&flag);
        next.installed = Box::new(move || {
            *flag.lock().unwrap() = true;
        });
        Ok(next)
    }));
    let (ack, rx) = ack();
    w.looped.take_reload(ack).unwrap();
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&rx)
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(w.looped.preamble_reason, PreambleReason::Reload);
    assert!(w.looped.warming.held().is_none(), "the seam stops warming");
    let registered = w
        .looped
        .tools
        .get("shell")
        .expect("the shell stays registered")
        .2
        .description
        .clone();
    assert!(
        registered.contains("confined"),
        "the registered bytes are fresh after reload"
    );
    let lines = log::read(w.looped.log.dir()).unwrap();
    assert!(
        lines.iter().any(|line| {
            line.kind() == EventKind::PreambleBuilt && line.payload["reason"] == "reload"
        }),
        "the rebuild carries reason reload"
    );
}
