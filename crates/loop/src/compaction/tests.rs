//! Tests for the trigger, the context size and the note request.

use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};

use crate::reviewer::{Reviewed, Shown};
use contract::events::{
    CallStatus, CompactionCompleted, CompactionStarted, CompactionTrigger, ContextNudged, Control,
    Event, EventKind, KeptMessage, Note, Outcome, SkillLoad, ToolCallCompleted, ToolCallRequested,
    TurnOutcome,
};
use contract::provider::Input;
use contract::shapes::{Question, Tokens};
use contract::{ActionId, Envelope, Seq, SessionId};
use serde_json::json;

use super::{
    BackgroundCoverage, Carry, CompactionSettings, background_eligible, context_tokens, estimate,
    note_request_text, prompt_tokens, trigger_at,
};

// Task 1 coverage: the skills sent again after a compaction (`docs/compaction.md`,
// item 7) ride in `Carry.resend`, render from `Event::SkillsResent`, and
// load through the one `admitted` predicate.

fn settings(enabled: bool, tokens: u64, window_fraction: f64) -> CompactionSettings {
    CompactionSettings {
        enabled,
        tokens,
        window_fraction,
        nudge: true,
    }
}

fn attach_background(
    looped: &mut crate::Loop,
    covered: Vec<Input>,
    turn: &contract::TurnId,
) -> mpsc::Sender<super::BackgroundOutput> {
    use super::note::{BackgroundPending, BackgroundUsage};

    let log = Arc::clone(&looped.log);
    let coverage = BackgroundCoverage::new(
        contract::Seq(log.count().saturating_sub(1)),
        &log.dir().display().to_string(),
        &looped.model.reference,
        &looped.cache_key,
        covered,
    );
    let usage = BackgroundUsage {
        turn: turn.clone(),
        model: looped.model.reference.clone(),
        prices: looped.model.cost.clone(),
        subscription: looped.model.subscription,
        lookup: looped.provider.cost_lookup(),
    };
    let (send, receive) = mpsc::channel();
    looped.compaction.background = Some(BackgroundPending::from_receiver(coverage, receive, usage));
    send
}

fn loop_with_ready_background(
    note: &str,
    finish: contract::provider::Finish,
    fallback: &str,
) -> (crate::Loop, contract::TurnId) {
    use super::note::BackgroundOutput;

    let started = crate::test_world::Builder::new(vec![fakes::Scripted::text(fallback)]).build();
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    looped.compaction.settings = settings(true, 100, 1.0);
    looped.compaction.trigger_at = Some(100);
    looped.conversation = vec![user("current context")];
    looped.compaction.measured = Some(super::Measured {
        tokens: 100,
        at: looped.conversation.len(),
    });
    let turn = contract::TurnId("t_background_finish".into());
    let covered = looped.conversation.clone();
    let send = attach_background(&mut looped, covered, &turn);
    let mut reply = fakes::reply(note);
    reply.finish = finish;
    send.send(BackgroundOutput { reply: Ok(reply) }).unwrap();
    (looped, turn)
}

#[test]
fn background_compaction_keeps_only_carried_inputs_inside_the_tail() {
    use super::note::BackgroundOutput;

    let started = crate::test_world::Builder::new(Vec::new()).build();
    let log = Arc::clone(&started.log);
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    looped.compaction.settings = settings(true, 100, 1.0);
    looped.compaction.trigger_at = Some(100);
    looped.conversation = vec![
        user("covered one"),
        user("covered two"),
        user("tail zero"),
        user("tail one"),
        user("tail two"),
    ];
    looped.compaction.measured = Some(super::Measured {
        tokens: 100,
        at: looped.conversation.len(),
    });
    // Offsets 0 and 2 are in the tail. 3 is its exact boundary, 4 is past
    // it, and position 0 is before coverage.
    looped.compaction.carry.input_positions = vec![0, 2, 4, 5, 6];
    let turn = contract::TurnId("t_background_tail_boundary".into());
    let covered = looped.conversation[..2].to_vec();
    let send = attach_background(&mut looped, covered, &turn);
    send.send(BackgroundOutput {
        reply: Ok(fakes::reply("prepared background note")),
    })
    .unwrap();

    looped.check_context(&turn).unwrap();

    let completed = log::read(log.dir())
        .unwrap()
        .into_iter()
        .find(|line| line.kind() == contract::events::EventKind::CompactionCompleted)
        .unwrap_or_else(|| panic!("the background compaction was recorded"));
    assert_eq!(completed.payload["tail"]["starts_at"], 2);
    assert_eq!(completed.payload["tail"]["carried_inputs"], json!([0, 2]));
}

#[test]
fn output_limited_background_note_uses_the_synchronous_fallback() {
    let (mut looped, turn) = loop_with_ready_background(
        "incomplete background note",
        contract::provider::Finish::OutputLimit,
        "synchronous fallback note",
    );

    looped.check_context(&turn).unwrap();

    assert!(looped.conversation.iter().any(
        |input| matches!(input, Input::User { text, .. } if text == "synchronous fallback note")
    ));
    assert!(looped.conversation.iter().all(
        |input| !matches!(input, Input::User { text, .. } if text == "incomplete background note")
    ));
}

#[test]
fn empty_background_note_uses_the_synchronous_fallback() {
    let (mut looped, turn) = loop_with_ready_background(
        "",
        contract::provider::Finish::Completed,
        "synchronous fallback note",
    );

    looped.check_context(&turn).unwrap();

    assert!(looped.conversation.iter().any(
        |input| matches!(input, Input::User { text, .. } if text == "synchronous fallback note")
    ));
}

#[test]
fn kept_messages_shift_positions_before_at_and_after_the_insertion() {
    let key = KeptMessage {
        seq: contract::Seq(7),
        item: 0,
    };
    let mut carry = Carry {
        input_positions: vec![0, 2, 4],
        input_at: Some(2),
        reviewed: vec![Reviewed {
            outcome: None,
            shown: Shown::Person(key),
            input: user("earlier message"),
        }],
        turn_from: 1,
        ..Carry::default()
    };
    let mut conversation = vec![
        user("first"),
        user("second"),
        user("third"),
        user("fourth"),
        user("fifth"),
    ];

    carry.keep(&[key], &mut conversation);

    assert_eq!(conversation.len(), 6);
    assert_eq!(carry.input_positions, vec![0, 3, 5]);
}

#[test]
fn closing_a_window_drops_the_input_at_its_exact_end() {
    let mut carry = Carry {
        window: Some(3),
        input_positions: vec![1, 3, 4],
        ..Carry::default()
    };
    let mut conversation = vec![user("kept"), user("kept"), user("kept"), user("end")];

    carry.close_window(&mut conversation);

    assert_eq!(conversation.len(), 3);
    assert_eq!(carry.input_positions, vec![1]);
}

#[test]
fn the_defaults_are_the_documented_ones() {
    let defaults = CompactionSettings::default();
    assert!(defaults.enabled);
    assert_eq!(defaults.tokens, 400_000);
    assert!((defaults.window_fraction - 0.7).abs() < f64::EPSILON);
    assert!(defaults.nudge);
}

#[test]
fn background_compaction_starts_at_four_fifths_but_not_at_the_trigger() {
    let trigger = Some(1_000);
    assert!(!background_eligible(trigger, 799));
    assert!(background_eligible(trigger, 800));
    assert!(background_eligible(trigger, 801));
    assert!(background_eligible(trigger, 999));
    assert!(!background_eligible(trigger, 1_000));
    assert!(!background_eligible(None, 800));

    // For a non-divisible trigger, the first whole token at four fifths is
    // the ceiling: ceil(4/5 * 1,001) = 801.
    assert!(!background_eligible(Some(1_001), 800));
    assert!(background_eligible(Some(1_001), 801));
    assert!(background_eligible(Some(1_001), 802));
}

#[test]
fn background_coverage_keeps_the_exact_ordered_tail_and_checks_identity() {
    let covered = vec![user("covered prefix")];
    let coverage = BackgroundCoverage::new(
        contract::Seq(41),
        "s_session",
        "fake/model",
        "cache-key",
        covered.clone(),
    );
    let current = [covered[0].clone(), user("step 42"), user("step 43")];

    assert_eq!(coverage.boundary(), contract::Seq(41));
    assert_eq!(
        coverage.tail_for("s_session", "fake/model", "cache-key", &current),
        Some(&current[1..])
    );
    assert_eq!(
        coverage.tail_for("other-session", "fake/model", "cache-key", &current),
        None
    );
    assert_eq!(
        coverage.tail_for("s_session", "other/model", "cache-key", &current),
        None
    );
    assert_eq!(
        coverage.tail_for("s_session", "fake/model", "other-key", &current),
        None
    );
    assert_eq!(
        coverage.tail_for(
            "s_session",
            "fake/model",
            "cache-key",
            &[user("changed prefix"), user("step 42")]
        ),
        None
    );
}

#[test]
fn background_note_completion_is_nonblocking_and_signal_controlled() {
    use super::note::{BackgroundOutput, BackgroundPending, PollBackground};
    use contract::TurnId;
    use contract::provider::{Finish, InputSize, Reply};
    use contract::shapes::Tokens;
    use std::sync::mpsc;

    let coverage = BackgroundCoverage::new(
        contract::Seq(9),
        "s_session",
        "fake/model",
        "cache-key",
        vec![user("covered")],
    );
    let (send, receive) = mpsc::channel();
    let usage = super::note::BackgroundUsage {
        turn: TurnId("t_background_signal".into()),
        model: "fake/model".into(),
        prices: None,
        subscription: false,
        lookup: None,
    };
    let mut pending = BackgroundPending::from_receiver(coverage, receive, usage);

    assert!(matches!(pending.poll(), PollBackground::Pending));
    send.send(BackgroundOutput {
        reply: Ok(Reply {
            actions: Vec::new(),
            finish: Finish::Completed,
            generation_id: None,
            tokens: Tokens {
                input: 1,
                cache_read: 0,
                cache_write: BTreeMap::new(),
                output: 1,
            },
            web_searches: None,
            cost: None,
            input_size: InputSize::default(),
        }),
    })
    .unwrap();
    assert!(matches!(pending.poll(), PollBackground::Ready(_)));
}

#[test]
fn an_early_note_request_reuses_the_session_request() {
    use contract::TurnId;
    use contract::provider::{CallError, Delta, ModelCall, ModelRequest, Provider, ToolDefinition};
    use serde_json::{Map, Value};

    struct Capture(mpsc::Sender<ModelRequest>);
    impl Provider for Capture {
        fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
            self.0.send(request.clone()).unwrap();
            Box::new(Immediate)
        }

        fn wire_tools(&self, tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
            fakes::wire_tools(tools)
        }
    }

    struct Immediate;
    impl ModelCall for Immediate {
        fn run(
            &self,
            _sink: &mut dyn FnMut(Delta),
        ) -> Result<contract::provider::Reply, CallError> {
            Ok(fakes::reply("prepared note"))
        }

        fn cancel(&self) {}
    }

    let (requests_tx, requests_rx) = mpsc::channel();
    let provider = Arc::new(Capture(requests_tx));
    let started = crate::test_world::Builder::new(Vec::new())
        .provider(provider as Arc<dyn Provider>)
        .build();
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    let mut early_settings = settings(true, 100, 1.0);
    early_settings.nudge = false;
    looped.compaction.settings = early_settings;
    looped.compaction.trigger_at = Some(100);
    looped.conversation = vec![user(&"x".repeat(320))];
    looped.compaction.measured = Some(super::Measured {
        tokens: 80,
        at: looped.conversation.len(),
    });
    let initial = looped.request_for(looped.conversation.clone()).unwrap();

    looped
        .check_context(&TurnId("t_background".into()))
        .unwrap();

    let background = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&requests_rx, "the early compaction-note request starts");
    let mut expected = looped
        .request_for(looped.conversation.clone())
        .unwrap_or_else(|| panic!("the session request is available"));
    expected.conversation = background.conversation.clone();
    assert_eq!(background, expected);
    assert!(background.conversation.starts_with(&initial.conversation));
    assert_eq!(
        background.conversation.len(),
        initial.conversation.len() + 1
    );
    assert!(matches!(
        background.conversation.last(),
        Some(Input::User { text, .. }) if text.contains("compaction")
    ));
    assert!(looped.compaction.background.is_some());
    assert_eq!(looped.compaction.trigger_at, Some(100));
    assert_eq!(looped.context_estimate(), 80);
    assert!(requests_rx.try_recv().is_err());
    looped
        .check_context(&TurnId("t_background".into()))
        .unwrap();
    assert!(requests_rx.try_recv().is_err());
}

#[test]
fn an_early_note_request_is_not_started_after_the_budget_is_spent() {
    let started = crate::test_world::Builder::new(Vec::new()).build();
    let requests = Arc::clone(&started.scripted_provider);
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    looped.compaction.settings = settings(true, 100, 1.0);
    looped.compaction.trigger_at = Some(100);
    looped.conversation = vec![user(&"x".repeat(320))];
    looped.budget = Some(0.0);

    looped
        .check_context(&contract::TurnId("t_budget_background".into()))
        .unwrap();

    assert!(requests.requests().is_empty());
    assert!(looped.compaction.background.is_none());
}

#[test]
fn a_completed_background_note_is_used_and_charged_to_spend_once() {
    use super::note::{BackgroundOutput, BackgroundPending, BackgroundUsage};
    use contract::provider::InputSize;
    use contract::{GenerationId, Seq, TurnId};

    let started = crate::test_world::Builder::new(Vec::new()).build();
    let log = Arc::clone(&started.log);
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    looped.compaction.settings = settings(true, 100, 1.0);
    looped.compaction.trigger_at = Some(100);
    looped.conversation = vec![user(&"x".repeat(320))];
    looped.compaction.measured = Some(super::Measured {
        tokens: 100,
        at: looped.conversation.len(),
    });
    let coverage = BackgroundCoverage::new(
        Seq(log.count().saturating_sub(1)),
        &log.dir().display().to_string(),
        &looped.model.reference,
        &looped.cache_key,
        looped.conversation.clone(),
    );
    let (send, receive) = mpsc::channel();
    let turn = TurnId("t_background_spend".into());
    let usage = BackgroundUsage {
        turn: turn.clone(),
        model: looped.model.reference.clone(),
        prices: looped.model.cost.clone(),
        subscription: looped.model.subscription,
        lookup: looped.provider.cost_lookup(),
    };
    looped.compaction.background = Some(BackgroundPending::from_receiver(coverage, receive, usage));
    let mut reply = fakes::reply("prepared background note");
    reply.generation_id = Some(GenerationId("g_background_note".into()));
    reply.tokens.input = 120;
    reply.tokens.output = 30;
    reply.cost = Some(2.5);
    reply.input_size = InputSize {
        bytes: 48,
        media: false,
    };
    send.send(BackgroundOutput { reply: Ok(reply) }).unwrap();

    looped.check_context(&turn).unwrap();

    assert!(looped.conversation.iter().any(
        |input| matches!(input, Input::User { text, .. } if text == "prepared background note")
    ));
    assert_eq!(looped.ledger.spend(), 2.5);
    let usage_lines = log::read(log.dir())
        .unwrap()
        .into_iter()
        .filter(|line| line.kind() == contract::events::EventKind::UsageRecorded)
        .count();
    assert_eq!(usage_lines, 1);
    assert_eq!(looped.ledger.usage().tokens.input, 120);
}

#[test]
fn background_usage_adds_no_fsync() {
    use super::note::{BackgroundOutput, BackgroundPending, BackgroundUsage};
    use contract::provider::InputSize;
    use contract::{GenerationId, Seq, TurnId};

    let started = crate::test_world::Builder::new(Vec::new()).build();
    let log = Arc::clone(&started.log);
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    looped.compaction.settings = settings(true, 100, 1.0);
    looped.compaction.trigger_at = Some(100);
    looped.conversation = vec![user(&"x".repeat(320))];
    looped.compaction.measured = Some(super::Measured {
        tokens: 90,
        at: looped.conversation.len(),
    });
    let coverage = BackgroundCoverage::new(
        Seq(log.count().saturating_sub(1)),
        &log.dir().display().to_string(),
        &looped.model.reference,
        &looped.cache_key,
        looped.conversation.clone(),
    );
    let (send, receive) = mpsc::channel();
    let turn = TurnId("t_background_no_fsync".into());
    let usage = BackgroundUsage {
        turn: turn.clone(),
        model: looped.model.reference.clone(),
        prices: looped.model.cost.clone(),
        subscription: looped.model.subscription,
        lookup: looped.provider.cost_lookup(),
    };
    looped.compaction.background = Some(BackgroundPending::from_receiver(coverage, receive, usage));
    let mut reply = fakes::reply("prepared background note");
    reply.generation_id = Some(GenerationId("g_background_no_fsync".into()));
    reply.tokens.input = 120;
    reply.tokens.output = 30;
    reply.cost = Some(2.5);
    reply.input_size = InputSize {
        bytes: 48,
        media: false,
    };
    send.send(BackgroundOutput { reply: Ok(reply) }).unwrap();
    let fsyncs_before = log.fsyncs();
    let usage_before = log::read(log.dir())
        .unwrap()
        .into_iter()
        .filter(|line| line.kind() == contract::events::EventKind::UsageRecorded)
        .count();

    looped.check_context(&turn).unwrap();

    let usage_after = log::read(log.dir())
        .unwrap()
        .into_iter()
        .filter(|line| line.kind() == contract::events::EventKind::UsageRecorded)
        .count();
    assert_eq!(usage_after, usage_before + 1);
    assert_eq!(looped.ledger.spend(), 2.5);
    assert_eq!(log.fsyncs() - fsyncs_before, 0);
}

#[test]
fn manual_compaction_discards_a_ready_background_note_for_the_requested_note() {
    use super::note::{BackgroundOutput, BackgroundPending, BackgroundUsage};
    use contract::Seq;
    use contract::TurnId;

    let started =
        crate::test_world::Builder::new(vec![fakes::Scripted::text("manual fallback note")])
            .build();
    let log = Arc::clone(&started.log);
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    looped.conversation = vec![user("current context")];
    let turn = TurnId("t_manual_background".into());
    let coverage = BackgroundCoverage::new(
        Seq(log.count().saturating_sub(1)),
        &log.dir().display().to_string(),
        &looped.model.reference,
        &looped.cache_key,
        looped.conversation.clone(),
    );
    let usage = BackgroundUsage {
        turn: turn.clone(),
        model: looped.model.reference.clone(),
        prices: looped.model.cost.clone(),
        subscription: looped.model.subscription,
        lookup: looped.provider.cost_lookup(),
    };
    let (send, receive) = mpsc::channel();
    looped.compaction.background = Some(BackgroundPending::from_receiver(coverage, receive, usage));
    send.send(BackgroundOutput {
        reply: Ok(fakes::reply("stale prepared note")),
    })
    .unwrap();
    looped.compaction.held.push(None);

    looped.check_context(&turn).unwrap();

    assert!(
        looped.conversation.iter().any(
            |input| matches!(input, Input::User { text, .. } if text == "manual fallback note")
        )
    );
    assert!(
        looped.conversation.iter().all(
            |input| !matches!(input, Input::User { text, .. } if text == "stale prepared note")
        )
    );
    assert!(looped.compaction.background.is_none());
}

#[test]
fn a_compaction_leaves_an_omitted_global_file_out() {
    let started = crate::test_world::Builder::new(vec![fakes::Scripted::text("note")])
        .prepare(|workspace| {
            std::fs::write(workspace.join("AGENTS.md"), "Repository rule.\n").unwrap();
        })
        .build();
    std::fs::write(started.home.path().join("AGENTS.md"), "Global rule.\n").unwrap();
    let mut looped = started.looped;
    looped.prompt.global_instructions = false;
    looped.ensure_preamble().unwrap();
    looped.conversation = vec![user("current context")];
    looped.compaction.held.push(None);

    looped
        .check_context(&contract::TurnId("t_omitted_global".into()))
        .unwrap();

    let sent = format!("{:?}", looped.conversation);
    assert!(sent.contains("Repository rule."), "{sent}");
    assert!(!sent.contains("Global rule."), "{sent}");
}

#[test]
fn an_uncovered_context_boundary_rejects_the_background_note() {
    use super::note::{BackgroundOutput, BackgroundPending, BackgroundUsage};
    use contract::Seq;
    use contract::TurnId;

    let started =
        crate::test_world::Builder::new(vec![fakes::Scripted::text("fresh fallback note")]).build();
    let log = Arc::clone(&started.log);
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    looped.compaction.settings = settings(true, 100, 1.0);
    looped.compaction.trigger_at = Some(100);
    looped.conversation = vec![user("covered context")];
    let covered = looped.conversation.clone();
    let turn = TurnId("t_uncovered_background".into());
    let coverage = BackgroundCoverage::new(
        Seq(log.count().saturating_sub(1)),
        &log.dir().display().to_string(),
        &looped.model.reference,
        &looped.cache_key,
        covered,
    );
    let usage = BackgroundUsage {
        turn: turn.clone(),
        model: looped.model.reference.clone(),
        prices: looped.model.cost.clone(),
        subscription: looped.model.subscription,
        lookup: looped.provider.cost_lookup(),
    };
    let (send, receive) = mpsc::channel();
    looped.compaction.background = Some(BackgroundPending::from_receiver(coverage, receive, usage));
    let mut stale_reply = fakes::reply("stale prepared note");
    stale_reply.generation_id = Some(contract::GenerationId("g_uncovered_background".into()));
    stale_reply.tokens.input = 37;
    send.send(BackgroundOutput {
        reply: Ok(stale_reply),
    })
    .unwrap();
    looped.conversation = vec![user(&"uncovered context ".repeat(20))];
    looped.compaction.measured = Some(super::Measured {
        tokens: 100,
        at: looped.conversation.len(),
    });

    looped.check_context(&turn).unwrap();

    assert!(
        looped.conversation.iter().any(
            |input| matches!(input, Input::User { text, .. } if text == "fresh fallback note")
        )
    );
    assert!(
        looped.conversation.iter().all(
            |input| !matches!(input, Input::User { text, .. } if text == "stale prepared note")
        )
    );
    let background_usage = log::read(looped.log.dir())
        .unwrap()
        .into_iter()
        .find(|line| {
            line.payload
                .get("generation_id")
                .is_some_and(|id| id == "g_uncovered_background")
        })
        .unwrap_or_else(|| panic!("the invalidated background request's usage was recorded"));
    assert_eq!(background_usage.payload["tokens"]["input"], 37);
    assert!(looped.compaction.background.is_none());
}

#[test]
fn a_pending_background_note_is_cancelled_for_the_synchronous_fallback() {
    use contract::TurnId;
    use contract::provider::{CallError, Delta, ModelCall, ModelRequest, Provider, ToolDefinition};
    use serde_json::{Map, Value};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PendingProvider {
        entered: mpsc::Sender<()>,
        release: Arc<Mutex<mpsc::Receiver<()>>>,
        cancelled: Arc<AtomicUsize>,
        calls: AtomicUsize,
    }

    struct PendingCall {
        entered: mpsc::Sender<()>,
        release: Arc<Mutex<mpsc::Receiver<()>>>,
        cancelled: Arc<AtomicUsize>,
    }

    impl ModelCall for PendingCall {
        fn run(
            &self,
            _sink: &mut dyn FnMut(Delta),
        ) -> Result<contract::provider::Reply, CallError> {
            let _sent = self.entered.send(());
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv_or_fail(
                &self.release.lock().unwrap(),
                "the test releases the background call",
            );
            let mut reply = fakes::reply("late background note");
            reply.generation_id = Some(contract::GenerationId("g_late_background".into()));
            reply.tokens.input = 1_000_000;
            Ok(reply)
        }

        fn cancel(&self) {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct ImmediateCall;
    impl ModelCall for ImmediateCall {
        fn run(
            &self,
            _sink: &mut dyn FnMut(Delta),
        ) -> Result<contract::provider::Reply, CallError> {
            Ok(fakes::reply("synchronous fallback"))
        }

        fn cancel(&self) {}
    }

    impl Provider for PendingProvider {
        fn call(&self, _request: &ModelRequest) -> Box<dyn ModelCall> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Box::new(PendingCall {
                    entered: self.entered.clone(),
                    release: Arc::clone(&self.release),
                    cancelled: Arc::clone(&self.cancelled),
                })
            } else {
                Box::new(ImmediateCall)
            }
        }

        fn wire_tools(&self, tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
            fakes::wire_tools(tools)
        }
    }

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let cancelled = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(PendingProvider {
        entered: entered_tx,
        release: Arc::new(Mutex::new(release_rx)),
        cancelled: Arc::clone(&cancelled),
        calls: AtomicUsize::new(0),
    });
    let started = crate::test_world::Builder::new(Vec::new())
        .provider(provider as Arc<dyn Provider>)
        .build();
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    looped.compaction.settings = settings(true, 100, 1.0);
    looped.compaction.trigger_at = Some(100);
    looped.model.cost = Some(contract::provider::Cost {
        input: 3.0,
        output: 1.0,
        cache_read: Some(0.0),
        cache_write: Some(0.0),
        tiers: Vec::new(),
    });
    looped.conversation = vec![user(&"x".repeat(320))];
    looped.compaction.measured = Some(super::Measured {
        tokens: 80,
        at: looped.conversation.len(),
    });
    let turn = TurnId("t_background_fallback".into());
    assert_eq!(looped.context_size(), Some(80));
    assert!(looped.budget_failure().is_none());
    looped.check_context(&turn).unwrap();
    fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&entered_rx, "the background note call reaches its gate");

    looped.compaction.measured = Some(super::Measured {
        tokens: 100,
        at: looped.conversation.len(),
    });
    looped.check_context(&turn).unwrap();

    assert_eq!(cancelled.load(Ordering::SeqCst), 1);
    assert!(matches!(
        looped.conversation.last(),
        Some(Input::User { text, .. }) if text == "synchronous fallback"
    ));
    looped.compaction.trigger_at = None;
    looped.model.reference = "fake/new-model".into();
    looped.model.cost = Some(contract::provider::Cost {
        input: 9.0,
        output: 2.0,
        cache_read: Some(0.0),
        cache_write: Some(0.0),
        tiers: Vec::new(),
    });
    let log_dir = looped.log.dir().to_owned();
    release_tx.send(()).unwrap();
    let looped = Arc::new(Mutex::new(looped));
    let polling = Arc::clone(&looped);
    let turn = turn.clone();
    fakes::wait_until(
        "late background usage to be written after invalidation",
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut looped = polling.lock().unwrap();
            looped.check_context(&turn).unwrap();
            log::read(&log_dir).unwrap().iter().any(|line| {
                line.kind() == contract::events::EventKind::UsageRecorded
                    && line.payload["generation_id"] == "g_late_background"
            })
        },
    );
    let looped = Arc::try_unwrap(looped)
        .unwrap_or_else(|_| panic!("the completion poll no longer holds the loop"))
        .into_inner()
        .unwrap_or_else(|_| panic!("the loop mutex is not poisoned"));
    let events = log::read(looped.log.dir()).unwrap();
    let late_usage = events
        .iter()
        .find(|line| {
            line.payload
                .get("generation_id")
                .is_some_and(|id| id == "g_late_background")
        })
        .unwrap_or_else(|| panic!("the late request's usage was recorded"));
    assert_eq!(late_usage.payload["model"], "fake/model");
    assert_eq!(late_usage.payload["cost"], 3.000003);
    assert!(
        looped.conversation.iter().all(
            |input| !matches!(input, Input::User { text, .. } if text == "late background note")
        )
    );
}

#[test]
fn off_has_no_trigger() {
    assert_eq!(trigger_at(&settings(false, 400_000, 0.7), 1_000_000), None);
}

#[test]
fn the_token_trigger_wins_on_a_big_window() {
    assert_eq!(
        trigger_at(&settings(true, 400_000, 0.7), 1_000_000),
        Some(400_000)
    );
}

#[test]
fn the_window_fraction_wins_on_a_small_window() {
    assert_eq!(
        trigger_at(&settings(true, 400_000, 0.7), 200_000),
        Some(140_000)
    );
}

#[test]
fn the_fraction_of_the_window_is_floored() {
    // 0.7 of 1,001 is 700.7.
    assert_eq!(trigger_at(&settings(true, 400_000, 0.7), 1_001), Some(700));
    // 0.5 of 1,001 is 500.5.
    assert_eq!(trigger_at(&settings(true, 400_000, 0.5), 1_001), Some(500));
}

#[test]
fn a_token_trigger_below_the_fraction_is_kept() {
    assert_eq!(
        trigger_at(&settings(true, 1_000, 0.7), 200_000),
        Some(1_000)
    );
}

#[test]
fn context_tokens_sum_the_prompt_and_the_output() {
    let tokens = Tokens {
        input: 1,
        cache_read: 10,
        cache_write: BTreeMap::from([("5m".to_owned(), 100), ("1h".to_owned(), 1_000)]),
        output: 10_000,
    };
    assert_eq!(context_tokens(&tokens), 11_111);
    assert_eq!(prompt_tokens(&tokens), 1_111);
}

fn call(name: &str, arguments: serde_json::Value) -> Input {
    Input::ToolCall {
        action_id: ActionId("a_1".into()),
        call: ToolCallRequested {
            name: name.into(),
            arguments,
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        },
        model: "m".into(),
    }
}

#[test]
fn sparse_inputs_estimate_a_quarter_of_their_bytes_rounded_up() {
    let user = |text: &str| Input::User {
        text: text.into(),
        images: Vec::new(),
    };
    assert_eq!(estimate(&user("")), 0);
    assert_eq!(estimate(&user("abcd")), 1);
    assert_eq!(estimate(&user("abcde")), 2);
    assert_eq!(
        estimate(&Input::Assistant {
            model: "m".into(),
            text: "abcdefgh".into(),
            provider_item: None,
        }),
        2
    );
    assert_eq!(
        estimate(&Input::Reasoning {
            model: "m".into(),
            text: "abcdefghi".into(),
            provider_item: None,
        }),
        3
    );
    assert_eq!(
        estimate(&Input::ToolResult {
            pdfs: Vec::new(),
            action_id: ActionId("a_1".into()),
            text: "abcd".into(),
            is_error: false,
            images: Vec::new(),
        }),
        1
    );
}

#[test]
fn dense_base64_spans_use_one_token_per_byte_at_and_above_256() {
    let span = base64_span(257);
    assert_eq!(estimate(&user(&span[..255])), 64);
    assert_eq!(estimate(&user(&span[..256])), 256);
    assert_eq!(estimate(&user(&span)), 257);
}

#[test]
fn dense_base64_spans_need_twelve_distinct_symbols() {
    let eleven_symbols = "ABCDEFGHIJK".repeat(24);
    // The two digits must count as different base64 symbols.
    let twelve_symbols = "ABCDEFGHIJ01".repeat(22);
    let thirteen_symbols = "ABCDEFGHIJKLM".repeat(20);
    assert_eq!(estimate(&user(&eleven_symbols[..256])), 64);
    assert_eq!(estimate(&user(&twelve_symbols[..256])), 256);
    assert_eq!(estimate(&user(&thirteen_symbols[..256])), 256);
}

#[test]
fn dense_base64_spans_count_twelve_distinct_lowercase_symbols() {
    let lowercase_symbols = "abcdefghijkl".repeat(22);
    assert_eq!(estimate(&user(&lowercase_symbols[..256])), 256);
}

#[test]
fn wrapped_base64_spans_are_dense() {
    let payload = base64_span(256);
    let wrapped = payload
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n");
    let line_breaks = wrapped.len() - payload.len();
    assert_eq!(
        estimate(&user(&wrapped)),
        256 + line_breaks.div_ceil(4) as u64
    );
}

#[test]
fn low_diversity_urls_and_sparse_surroundings_keep_the_quarter_byte_estimate() {
    let repeated = "x".repeat(256);
    assert_eq!(estimate(&user(&repeated)), 64);

    let url = "https://example.com/path?q=base64".repeat(10);
    assert_eq!(estimate(&user(&url)), url.len().div_ceil(4) as u64);

    let payload = base64_span(256);
    let url_safe_and_padded = format!("{}==", "ABCDEFGHIJKL-_".repeat(20));
    assert_eq!(
        estimate(&user(&url_safe_and_padded)),
        url_safe_and_padded.len() as u64
    );

    let mixed = format!("ordinary text {payload} ordinary text");
    let sparse = mixed.len() - payload.len();
    assert_eq!(
        estimate(&user(&mixed)),
        payload.len() as u64 + sparse.div_ceil(4) as u64
    );
}

#[test]
fn serialized_tool_arguments_count_matching_base64_as_dense() {
    let payload = base64_span(256);
    let arguments = json!({"payload": payload});
    let serialized = arguments.to_string();
    let sparse = "read".len() + serialized.len() - payload.len();
    assert_eq!(
        estimate(&call("read", arguments)),
        payload.len() as u64 + sparse.div_ceil(4) as u64
    );
}

#[test]
fn estimate_parts_round_sparse_bytes_up_and_saturate() {
    assert_eq!(super::estimate_parts(0, 0), 0);
    assert_eq!(super::estimate_parts(3, 0), 1);
    assert_eq!(super::estimate_parts(4, 0), 1);
    assert_eq!(super::estimate_parts(5, 0), 2);
    assert_eq!(super::estimate_parts(0, 5), 5);
    assert_eq!(super::estimate_parts(u64::MAX, 1), u64::MAX.div_ceil(4) + 1);
    assert_eq!(super::estimate_parts(u64::MAX, u64::MAX), u64::MAX);
}

fn base64_span(length: usize) -> String {
    const BASE64: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    BASE64
        .bytes()
        .cycle()
        .take(length)
        .map(char::from)
        .collect()
}

#[test]
fn a_tool_search_result_estimates_its_rendered_text() {
    assert_eq!(
        estimate(&Input::ToolSearchResult {
            action_id: ActionId("a_1".into()),
            loaded: vec!["a".into(), "b".into()],
        }),
        4
    );
}

#[test]
fn a_tool_call_estimates_its_name_and_arguments() {
    // `read` is 4 bytes and `{"a":1}` is 7.
    assert_eq!(estimate(&call("read", json!({"a": 1}))), 3);
}

#[test]
fn the_note_request_is_the_note_section_alone_without_instructions() {
    let text = note_request_text("/log/events.jsonl", None);
    assert!(text.starts_with("Fiber is about to restart your context."));
    assert!(text.contains("The session log is at /log/events.jsonl."));
    assert!(text.ends_with("make no tool calls."));
}

#[test]
fn the_note_request_asks_for_the_standing_orders() {
    let text = note_request_text("/log", None);
    assert!(text.contains(
        "- Quote the person's standing orders and limits, such as \"read-only\" or \"don't touch X\", and say which of the person's messages each one came from."
    ));
    assert!(text.contains(
        "the person's latest message and, when the session keeps them, the person's earlier messages that still bind, besides."
    ));
}

#[test]
fn instructions_follow_the_note_section_after_a_blank_line() {
    let plain = note_request_text("/log", None);
    let text = note_request_text("/log", Some("focus on tests"));
    assert_eq!(
        text,
        format!(
            "{plain}\n\nThe person asked that the next stretch of work focus on:\n\nfocus on tests"
        )
    );
}

fn completed(note: Option<Note>) -> CompactionCompleted {
    CompactionCompleted {
        outcome: Outcome::Completed,
        error: None,
        note,
        tokens_before: 0,
        instructions: None,
    }
}

fn call_request(name: &str) -> Event {
    Event::ToolCallRequested(ToolCallRequested {
        name: name.into(),
        arguments: json!({}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    })
}

fn call_result(note: &str, question_text: &str) -> Event {
    Event::ToolCallCompleted(ToolCallCompleted {
        status: CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: Vec::new(),
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: Some(Control {
            compact: Some(note.into()),
            questions: Some(vec![question(question_text)]),
            skill: None,
            name: None,
        }),
        changed_by: None,
        hosts_surfaced: Vec::new(),
        provider_item: None,
        loaded: None,
        protected_paths: None,
    })
}

fn event_line(seq: u64, event: Event, action: Option<&ActionId>) -> Envelope {
    Envelope {
        kind: EventKind::from_name(event.kind()),
        session_id: SessionId::parse("s_05c85dd431fb8428").unwrap(),
        ts: 1,
        schema_version: contract::SCHEMA_VERSION,
        turn_id: None,
        action_id: action.cloned(),
        seq: Some(Seq(seq)),
        payload: event.payload().unwrap(),
    }
}

fn carried_after_compaction(outcome: Option<Outcome>) -> Carry {
    let before = ActionId("a_before_window".into());
    let note = ActionId("a_note_reply".into());
    let mut lines = vec![
        event_line(1, call_request("before"), Some(&before)),
        event_line(
            2,
            call_result("prior note", "prior question"),
            Some(&before),
        ),
        event_line(
            3,
            Event::CompactionStarted(CompactionStarted {
                trigger: CompactionTrigger::Auto,
            }),
            None,
        ),
        event_line(4, call_request("note reply"), Some(&note)),
        event_line(
            5,
            call_result("discarded note", "discarded question"),
            Some(&note),
        ),
    ];
    if let Some(outcome) = outcome {
        lines.push(event_line(
            6,
            Event::CompactionCompleted(CompactionCompleted {
                outcome,
                error: None,
                note: None,
                tokens_before: 100,
                instructions: None,
            }),
            None,
        ));
    }
    let (_, _, _, carry) = crate::conversation::rebuild_and_sent(
        &lines,
        "fake/model-1",
        &Default::default(),
        Carry::default(),
    )
    .unwrap();
    carry
}

fn user(text: &str) -> Input {
    Input::User {
        text: text.into(),
        images: Vec::new(),
    }
}

#[test]
fn a_restart_is_the_carried_input_then_the_note() {
    let mut carry = Carry {
        input: vec![user("one"), user("two")],
        texts: vec![
            (ActionId("a_other".into()), "not it".into()),
            (ActionId("a_note".into()), "first".into()),
            (ActionId("a_note".into()), "second".into()),
        ],
        nudged: true,
        ..Carry::default()
    };
    let done = completed(Some(Note::Actions {
        note: vec![ActionId("a_note".into())],
    }));
    let restarted = carry.restart(&done);
    // `docs/compaction.md`, "What the model sees after a compaction": "In order:" — carried input in new-message blocks (item 5: "verbatim, in a block labelled as the person's new message"), then the note (item 6).
    assert_eq!(
        restarted,
        [
            user("The person's new message:\none"),
            user("The person's new message:\ntwo"),
            user("first\nsecond")
        ]
    );
    // No doc promises the source input's exact contents; what matters is the
    // label lands on the copy, so the source stays free of it for ordinary
    // rendering.
    assert!(
        carry.input.iter().all(
            |input| !matches!(input, Input::User { text, .. } if text.contains("The person's new message:"))
        ),
        "{carry:?}"
    );
    // A new context: not nudged, and the window's texts are spent.
    assert!(!carry.nudged);
    assert!(carry.texts.is_empty());
}

#[test]
fn a_restart_labels_a_copy_and_preserves_current_input_media() {
    let image = contract::provider::ImageRef {
        path: "images/in.png".into(),
        mime_type: "image/png".into(),
        width: 8,
        height: 6,
    };
    let original = Input::User {
        text: "look".into(),
        images: vec![image.clone()],
    };
    let mut carry = Carry {
        input: vec![original.clone()],
        ..Carry::default()
    };

    let restarted = carry.restart(&completed(Some(Note::Hook {
        note_text: "note".into(),
        extension: "ext".into(),
    })));

    assert_eq!(
        restarted,
        [
            Input::User {
                text: "The person's new message:\nlook".into(),
                images: vec![image],
            },
            user("note")
        ]
    );
    // No doc promises the source input's exact contents; what matters is the
    // label lands on the copy: the source text stays unlabelled and its
    // media stays attached.
    let [Input::User { text, images }] = &carry.input[..] else {
        panic!("restart must leave the source input in place");
    };
    assert_eq!(text.as_str(), "look");
    assert!(
        images
            .iter()
            .any(|image| image.path.as_str() == "images/in.png"),
        "{carry:?}"
    );
}

#[test]
fn a_restart_lists_the_jobs_still_running_in_start_order() {
    let mut carry = Carry {
        jobs: vec![
            ("j_2".into(), "second job".into()),
            ("j_1".into(), "first job".into()),
        ],
        texts: vec![(ActionId("a_note".into()), "note".into())],
        ..Carry::default()
    };
    let done = completed(Some(Note::Actions {
        note: vec![ActionId("a_note".into())],
    }));
    let restarted = carry.restart(&done);
    assert_eq!(restarted.len(), 2);
    assert_eq!(restarted[0], user("note"));
    let Input::User { text, .. } = &restarted[1] else {
        panic!("{restarted:?}");
    };
    assert!(
        text.ends_with("\n\n- j_2: second job\n- j_1: first job"),
        "{text}"
    );
}

#[test]
fn a_restart_without_jobs_has_no_jobs_line() {
    let mut carry = Carry {
        texts: vec![(ActionId("a_note".into()), "note".into())],
        ..Carry::default()
    };
    let restarted = carry.restart(&completed(Some(Note::Actions {
        note: vec![ActionId("a_note".into())],
    })));
    assert_eq!(restarted, [user("note")]);
}

#[test]
fn a_restart_forgets_the_artifacts_of_results_left_behind() {
    let mut carry = Carry {
        texts: vec![(ActionId("a_note".into()), "note".into())],
        artifacts: vec![(ActionId("a_old".into()), "artifacts/a_old.txt".into())],
        ..Carry::default()
    };
    carry.restart(&completed(Some(Note::Actions {
        note: vec![ActionId("a_note".into())],
    })));
    // Memory follows the context: the old result is not in the new one.
    assert!(carry.artifacts.is_empty());
}

#[test]
fn a_hooks_note_text_is_the_note() {
    let mut carry = Carry::default();
    let restarted = carry.restart(&completed(Some(Note::Hook {
        note_text: "from a hook".into(),
        extension: "ext".into(),
    })));
    assert_eq!(restarted, [user("from a hook")]);
}

#[test]
fn the_nudge_names_its_numbers_and_the_log() {
    let carry = Carry {
        session_log: "/log/events.jsonl".into(),
        ..Carry::default()
    };
    let text = carry.nudge_text(&ContextNudged {
        tokens: 266_700,
        trigger_at: 400_000,
    });
    assert!(text.contains("holds 266700 tokens"), "{text}");
    assert!(text.contains("At 400000 tokens"), "{text}");
    assert!(text.contains("/log/events.jsonl"), "{text}");
}

fn question(text: &str) -> Question {
    Question {
        header: "h".into(),
        question: text.into(),
        options: Vec::new(),
        multi_select: None,
    }
}

fn asking(texts: &[&str]) -> Control {
    Control {
        compact: None,
        questions: Some(texts.iter().map(|text| question(text)).collect()),
        skill: None,
        name: None,
    }
}

/// A carry whose last reply requested `a_1`, `a_2` and `a_3`, in that order.
fn three_calls() -> (Carry, [ActionId; 3]) {
    let mut carry = Carry::default();
    let ids = [1, 2, 3].map(|n| ActionId(format!("a_{n}")));
    for id in &ids {
        carry.call_requested(id, &call("ask_user", json!({})));
    }
    (carry, ids)
}

#[test]
fn the_questions_asked_follow_call_order_not_completion_order() {
    let (mut carry, [first, second, third]) = three_calls();
    carry.call_completed(&third, &user("r3"), None, Some(&asking(&["c"])));
    carry.call_completed(&second, &user("r2"), None, None);
    carry.call_completed(&first, &user("r1"), None, Some(&asking(&["a", "b"])));
    assert_eq!(carry.asked(), [question("a"), question("b"), question("c")]);
    assert!(carry.noted().is_empty());
}

#[test]
fn a_compaction_note_alone_asks_nothing() {
    let (mut carry, [first, second, _]) = three_calls();
    let note = Control {
        compact: Some("the note".into()),
        questions: None,
        skill: None,
        name: None,
    };
    carry.call_completed(&first, &user("r1"), None, Some(&note));
    carry.call_completed(&second, &user("r2"), None, None);
    assert!(carry.asked().is_empty());
    assert_eq!(carry.noted(), [first]);
    assert_eq!(carry.step[0].note.as_deref(), Some("the note"));
}

#[test]
fn failed_compaction_discards_only_calls_added_in_its_window_after_resume() {
    let carry = carried_after_compaction(Some(Outcome::Failed));

    assert_eq!(carry.noted(), [ActionId("a_before_window".into())]);
    assert_eq!(carry.asked(), [question("prior question")]);
}

#[test]
fn cancelled_compaction_discards_only_calls_added_in_its_window_after_resume() {
    let carry = carried_after_compaction(Some(Outcome::Cancelled));

    assert_eq!(carry.noted(), [ActionId("a_before_window".into())]);
    assert_eq!(carry.asked(), [question("prior question")]);
}

#[test]
fn resume_without_compaction_completion_discards_only_calls_added_in_its_window() {
    let carry = carried_after_compaction(None);

    assert_eq!(carry.noted(), [ActionId("a_before_window".into())]);
    assert_eq!(carry.asked(), [question("prior question")]);
}

fn skilled(name: &str, path: &str) -> Control {
    Control {
        compact: None,
        questions: None,
        skill: Some(SkillLoad {
            name: name.into(),
            path: path.into(),
        }),
        name: None,
    }
}

#[test]
fn a_completed_call_with_control_skill_appends_its_load() {
    let (mut carry, [first, ..]) = three_calls();
    carry.call_completed(
        &first,
        &user("r1"),
        None,
        Some(&skilled("tdd", "/w/tdd/SKILL.md")),
    );
    assert_eq!(
        carry.skills,
        [SkillLoad {
            name: "tdd".into(),
            path: "/w/tdd/SKILL.md".into(),
        }]
    );
}

#[test]
fn reloading_a_skill_keeps_its_position_and_takes_the_new_path() {
    let (mut carry, [first, second, _]) = three_calls();
    carry.call_completed(
        &first,
        &user("r1"),
        None,
        Some(&skilled("a", "/old/a/SKILL.md")),
    );
    carry.call_completed(
        &second,
        &user("r2"),
        None,
        Some(&skilled("b", "/w/b/SKILL.md")),
    );
    carry.call_completed(
        &first,
        &user("r3"),
        None,
        Some(&skilled("a", "/new/a/SKILL.md")),
    );
    assert_eq!(
        carry.skills,
        [
            SkillLoad {
                name: "a".into(),
                path: "/new/a/SKILL.md".into(),
            },
            SkillLoad {
                name: "b".into(),
                path: "/w/b/SKILL.md".into(),
            },
        ]
    );
}

#[test]
fn a_control_without_a_skill_and_no_control_leave_the_list_unchanged() {
    let (mut carry, [first, second, _]) = three_calls();
    carry.call_completed(&first, &user("r1"), None, Some(&asking(&["q"])));
    carry.call_completed(&second, &user("r2"), None, None);
    assert!(carry.skills.is_empty());
}

#[test]
fn a_restart_on_a_completed_compaction_leaves_skills_empty() {
    let (mut carry, [first, ..]) = three_calls();
    carry.call_completed(
        &first,
        &user("r1"),
        None,
        Some(&skilled("tdd", "/w/tdd/SKILL.md")),
    );
    carry.restart(&completed(Some(Note::Actions {
        note: vec![first.clone()],
    })));
    assert!(carry.skills.is_empty());
    // The load moves into the resend the next opening sends again.
    assert_eq!(carry.resend, [load("tdd", "/w/tdd/SKILL.md")]);
}

#[test]
fn only_a_cancelled_compaction_ends_the_turn_interrupted() {
    // A person cancelled the turn: the compaction ends it interrupted.
    assert_eq!(
        super::cancelled(Outcome::Cancelled),
        Some(crate::ended(TurnOutcome::Interrupted, None)),
    );
    // Every other ending leaves the turn to the compaction's own outcome.
    assert_eq!(super::cancelled(Outcome::Completed), None);
    assert_eq!(super::cancelled(Outcome::Failed), None);
}

#[test]
fn two_session_start_contexts_take_the_opening_slot_in_order() {
    let mut carry = Carry::default();
    assert_eq!(carry.take_after_opening(), None);
    carry.opened();
    assert_eq!(carry.take_after_opening(), Some(1));
    // Every take clears: the second take finds nothing.
    assert_eq!(carry.take_after_opening(), None);
    carry.opened();
    // The first context takes index 1 and advances the slot past itself.
    assert_eq!(carry.place_context(Some(1), "session_start"), Some(1));
    // The second takes index 2, in run order.
    assert_eq!(carry.place_context(Some(2), "session_start"), Some(2));
    assert_eq!(carry.take_after_opening(), Some(3));
}

#[test]
fn the_kept_spot_moves_on_for_the_opening_and_each_session_start_context() {
    let mut carry = Carry::default();
    // Nothing armed it: the opening and a context leave it unset.
    carry.opened();
    assert_eq!(carry.place_context(Some(1), "session_start"), Some(1));
    assert_eq!(carry.input_at, None);
    // A completed compaction arms it at 0; the opening, then each
    // `session_start` context, move it on by one.
    carry.input_at = Some(0);
    carry.opened();
    assert_eq!(carry.input_at, Some(1));
    assert_eq!(carry.place_context(Some(1), "session_start"), Some(1));
    assert_eq!(carry.input_at, Some(2));
    assert_eq!(carry.place_context(Some(2), "session_start"), Some(2));
    assert_eq!(carry.input_at, Some(3));
    // Any other hook leaves it where it is.
    assert_eq!(carry.place_context(Some(3), "turn_start"), None);
    assert_eq!(carry.input_at, Some(3));
}

#[test]
fn only_a_session_start_context_honours_the_opening_slot() {
    let mut carry = Carry::default();
    carry.opened();
    let slot = carry.take_after_opening();
    // Any other hook appends and leaves the slot cleared.
    assert_eq!(carry.place_context(slot, "turn_start"), None);
    assert_eq!(carry.take_after_opening(), None);
    carry.opened();
    let slot = carry.take_after_opening();
    assert_eq!(carry.place_context(slot, "before_message"), None);
    assert_eq!(carry.take_after_opening(), None);
}

fn load(name: &str, path: &str) -> contract::events::SkillLoad {
    contract::events::SkillLoad {
        name: name.into(),
        path: path.into(),
    }
}

fn resent(skills: &[(&str, &str, &str)]) -> contract::events::Event {
    contract::events::Event::SkillsResent(contract::events::SkillsResent {
        skills: skills
            .iter()
            .map(|(name, path, content)| contract::events::SkillSent {
                name: (*name).into(),
                path: (*path).into(),
                content: (*content).into(),
            })
            .collect(),
    })
}

fn opening() -> contract::events::Event {
    contract::events::Event::OpeningMessage(contract::events::OpeningMessage {
        global_instructions_omitted: false,
        environment: contract::events::Environment {
            date: "2023-11-14".into(),
            os: "test-os".into(),
            arch: "test-arch".into(),
            shell: "/bin/sh".into(),
            workspace: "/w".into(),
            git: None,
            session_log: "/w/s_test/events.jsonl".into(),
        },
        instruction_files: Vec::new(),
        extension_sections: Vec::new(),
        skills: Vec::new(),
        added_directories: Vec::new(),
    })
}

fn session_start_context(text: &str) -> contract::events::Event {
    contract::events::Event::ContextAdded(contract::events::ContextAdded {
        text: text.into(),
        extension: "fiber.test/inbox".into(),
        hook: "session_start".into(),
    })
}

fn render_into(
    carry: &mut Carry,
    conversation: &mut Vec<Input>,
    event: &contract::events::Event,
    action: Option<&ActionId>,
) {
    crate::conversation::render(
        conversation,
        event,
        action,
        "fake/model-1",
        &mut std::collections::BTreeMap::new(),
        carry,
        None,
    );
}

#[test]
fn a_restart_on_a_completed_compaction_moves_the_loads_into_resend() {
    let (mut carry, [first, second, _]) = three_calls();
    carry.call_completed(
        &first,
        &user("r1"),
        None,
        Some(&skilled("alpha", "/w/alpha/SKILL.md")),
    );
    carry.call_completed(
        &second,
        &user("r2"),
        None,
        Some(&skilled("beta", "/w/beta/SKILL.md")),
    );
    // A reload keeps its first-load position and takes the later path.
    carry.call_completed(
        &first,
        &user("r3"),
        None,
        Some(&skilled("alpha", "/w/new-alpha/SKILL.md")),
    );
    carry.restart(&completed(None));
    assert!(carry.skills.is_empty());
    assert_eq!(
        carry.resend,
        [
            load("alpha", "/w/new-alpha/SKILL.md"),
            load("beta", "/w/beta/SKILL.md"),
        ]
    );
    // A second restart replaces the resend, never appends to it.
    carry.call_completed(
        &first,
        &user("r4"),
        None,
        Some(&skilled("gamma", "/w/gamma/SKILL.md")),
    );
    carry.restart(&completed(None));
    assert_eq!(carry.resend, [load("gamma", "/w/gamma/SKILL.md")]);
}

#[test]
fn the_opening_message_and_a_resend_clear_the_armed_resend() {
    let mut carry = Carry {
        resend: vec![load("alpha", "/w/alpha/SKILL.md")],
        ..Carry::default()
    };
    let mut conversation = Vec::new();
    render_into(&mut carry, &mut conversation, &opening(), None);
    assert!(carry.resend.is_empty());
    carry.resend = vec![load("alpha", "/w/alpha/SKILL.md")];
    render_into(
        &mut carry,
        &mut conversation,
        &resent(&[("alpha", "/w/alpha/SKILL.md", "Alpha.")]),
        None,
    );
    assert!(carry.resend.is_empty());
}

#[test]
fn a_resend_appends_each_skill_after_the_note_in_event_order() {
    let mut carry = Carry {
        input: vec![user("ask")],
        ..Carry::default()
    };
    let mut conversation = vec![user("ask"), user("the note")];
    render_into(
        &mut carry,
        &mut conversation,
        &resent(&[
            ("alpha", "/w/alpha/SKILL.md", "Alpha body."),
            ("beta", "/w/beta/SKILL.md", "Beta body."),
        ]),
        None,
    );
    // `docs/compaction.md`, "What the model sees after a compaction", item 8: "in the order they were first loaded, once each".
    assert_eq!(
        conversation,
        [
            user("ask"),
            user("the note"),
            user(
                "Skills reloaded from the previous context:\nalpha — /w/alpha/SKILL.md\n\nAlpha body."
            ),
            user(
                "Skills reloaded from the previous context:\nbeta — /w/beta/SKILL.md\n\nBeta body."
            ),
        ]
    );
    // The render records the loads but never touches the turn's input.
    assert_eq!(carry.input, [user("ask")]);
    assert_eq!(
        carry.skills,
        [
            load("alpha", "/w/alpha/SKILL.md"),
            load("beta", "/w/beta/SKILL.md"),
        ]
    );
}

#[test]
fn a_full_compaction_renders_the_opening_then_the_context_then_the_skills() {
    let (mut carry, [first, second]) = (
        Carry::default(),
        [ActionId("a_1".into()), ActionId("a_2".into())],
    );
    carry.input = vec![user("ask")];
    carry.jobs = vec![("j_1".into(), "job one".into())];
    carry.call_completed(
        &first,
        &user("r1"),
        None,
        Some(&skilled("alpha", "/w/alpha/SKILL.md")),
    );
    carry.call_completed(
        &second,
        &user("r2"),
        None,
        Some(&skilled("beta", "/w/beta/SKILL.md")),
    );
    let mut conversation = carry.restart(&completed(None));
    render_into(
        &mut carry,
        &mut conversation,
        &resent(&[
            ("alpha", "/w/alpha/SKILL.md", "Alpha body."),
            ("beta", "/w/beta/SKILL.md", "Beta body."),
        ]),
        None,
    );
    render_into(&mut carry, &mut conversation, &opening(), None);
    render_into(
        &mut carry,
        &mut conversation,
        &session_start_context("hook context"),
        None,
    );
    assert_eq!(conversation.len(), 7);
    assert!(matches!(&conversation[1], Input::User { text, .. } if text == "hook context"));
    // `docs/compaction.md`, "What the model sees after a compaction", item 8: "in the order they were first loaded, once each".
    assert_eq!(
        conversation[5],
        user(
            "Skills reloaded from the previous context:\nalpha — /w/alpha/SKILL.md\n\nAlpha body."
        )
    );
    // `docs/compaction.md`, "What the model sees after a compaction", item 8: "in the order they were first loaded, once each".
    assert_eq!(
        conversation[6],
        user("Skills reloaded from the previous context:\nbeta — /w/beta/SKILL.md\n\nBeta body.")
    );
    assert!(matches!(&conversation[0], Input::User { text, .. } if text.contains("2023-11-14")));
}

#[test]
fn an_empty_resend_appends_nothing() {
    let mut carry = Carry::default();
    let mut conversation = vec![user("ask")];
    render_into(&mut carry, &mut conversation, &resent(&[]), None);
    assert_eq!(conversation, [user("ask")]);
    assert!(carry.skills.is_empty());
}

#[test]
fn a_skill_sent_again_is_loaded_in_the_new_context() {
    let mut carry = Carry::default();
    let mut conversation = Vec::new();
    render_into(
        &mut carry,
        &mut conversation,
        &resent(&[
            ("alpha", "/w/alpha/SKILL.md", "Alpha body."),
            ("beta", "/w/beta/SKILL.md", "Beta body."),
        ]),
        None,
    );
    // The next compaction arms the resend from the skills sent again.
    carry.restart(&completed(None));
    assert_eq!(
        carry.resend,
        [
            load("alpha", "/w/alpha/SKILL.md"),
            load("beta", "/w/beta/SKILL.md"),
        ]
    );
    // A skill the next resend leaves out is not carried afterwards.
    let mut conversation = Vec::new();
    render_into(
        &mut carry,
        &mut conversation,
        &resent(&[("alpha", "/w/alpha/SKILL.md", "Alpha body.")]),
        None,
    );
    carry.restart(&completed(None));
    assert_eq!(carry.resend, [load("alpha", "/w/alpha/SKILL.md")]);
}

#[test]
fn admitted_only_passes_a_fiber_run_completion() {
    use contract::events::CallStatus;
    let control = skilled("alpha", "/w/alpha/SKILL.md");
    assert!(crate::conversation::admitted(CallStatus::Completed, false, Some(&control)).is_some());
    assert!(crate::conversation::admitted(CallStatus::Failed, false, Some(&control)).is_none());
    assert!(crate::conversation::admitted(CallStatus::Denied, false, Some(&control)).is_none());
    assert!(crate::conversation::admitted(CallStatus::Cancelled, false, Some(&control)).is_none());
    // A provider-run record never counts, even carrying a skill.
    assert!(crate::conversation::admitted(CallStatus::Completed, true, Some(&control)).is_none());
    assert!(crate::conversation::admitted(CallStatus::Completed, false, None).is_none());
}

#[test]
fn a_provider_run_record_carrying_a_skill_renders_raw_and_loads_nothing() {
    use contract::events::{CallStatus, ToolCallCompleted};
    use contract::shapes::ContentPart;
    let mut carry = Carry::default();
    let mut conversation = Vec::new();
    let done = contract::events::Event::ToolCallCompleted(ToolCallCompleted {
        status: CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: vec![ContentPart::Text { text: "ok".into() }],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: Some(skilled("alpha", "/w/alpha/SKILL.md")),
        changed_by: None,
        protected_paths: None,
        provider_item: Some(json!({"type": "hosted_tool_call"})),
        hosts_surfaced: Vec::new(),
        loaded: None,
    });
    render_into(
        &mut carry,
        &mut conversation,
        &done,
        Some(&ActionId("a_1".into())),
    );
    assert!(carry.skills.is_empty());
    assert_eq!(conversation.len(), 1);
    assert!(matches!(
        &conversation[0],
        Input::Assistant { text, provider_item: Some(_), .. } if text.is_empty()
    ));
}

#[test]
fn an_inner_calls_completion_loads_no_skill() {
    use contract::events::{RanBy, ToolCallRequested};
    let inner = ActionId("a_inner".into());
    let mut carry = Carry::default();
    let mut conversation = Vec::new();
    let requested = contract::events::Event::ToolCallRequested(ToolCallRequested {
        name: "inner".into(),
        arguments: json!({}),
        provider_id: None,
        repair: None,
        ran_by: Some(RanBy {
            extension: "ext".into(),
            anchor: contract::events::Anchor::OuterCall(ActionId("a_0".into())),
        }),
        provider_item: None,
    });
    render_into(&mut carry, &mut conversation, &requested, Some(&inner));
    assert!(carry.is_inner(&inner));
    let done = contract::events::Event::ToolCallCompleted(contract::events::ToolCallCompleted {
        status: contract::events::CallStatus::Completed,
        reason: None,
        error: None,
        process: None,
        content: vec![contract::shapes::ContentPart::Text { text: "ok".into() }],
        details: None,
        artifact: None,
        kept: None,
        changes: None,
        control: Some(skilled("alpha", "/w/alpha/SKILL.md")),
        changed_by: None,
        protected_paths: None,
        provider_item: None,
        hosts_surfaced: Vec::new(),
        loaded: None,
    });
    render_into(&mut carry, &mut conversation, &done, Some(&inner));
    assert!(carry.skills.is_empty());
}

#[test]
fn loaded_keeps_first_load_order_and_the_latest_path() {
    let mut carry = Carry::default();
    carry.loaded(load("alpha", "/old/alpha/SKILL.md"));
    carry.loaded(load("beta", "/w/beta/SKILL.md"));
    carry.loaded(load("alpha", "/new/alpha/SKILL.md"));
    assert_eq!(
        carry.skills,
        [
            load("alpha", "/new/alpha/SKILL.md"),
            load("beta", "/w/beta/SKILL.md"),
        ]
    );
}
use std::collections::BTreeMap as SkillMap;
use std::path::{Path, PathBuf};

use contract::skills::{SkillRead, Skills};

/// A `Skills` seam over a fixed map, with real temp files for the
/// canonical-target steps: `file` names the file the listing holds, and
/// `body` answers without touching it.
struct FakeSkills {
    files: SkillMap<String, PathBuf>,
    bodies: SkillMap<String, Result<String, SkillRead>>,
    _home: fakes::TempDir,
}

impl FakeSkills {
    fn new() -> Self {
        Self {
            files: SkillMap::new(),
            bodies: SkillMap::new(),
            _home: fakes::TempDir::new("loop-compaction-resent"),
        }
    }

    fn dir(&self) -> PathBuf {
        self._home.path().to_path_buf()
    }

    /// Writes `name`'s file with `text` and lists it, answering `body`.
    fn list(&mut self, name: &str, text: &str, body: &str) {
        let dir = self.dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("SKILL.md");
        std::fs::write(&file, text).unwrap();
        self.files.insert(name.into(), file);
        self.bodies.insert(name.into(), Ok(body.into()));
    }
}

impl Skills for FakeSkills {
    fn file(&self, name: &str) -> Option<PathBuf> {
        self.files.get(name).cloned()
    }

    fn body(&self, asked: &str, _file: &Path) -> Result<String, SkillRead> {
        self.bodies
            .get(asked)
            .cloned()
            .unwrap_or(Err(SkillRead::Invalid))
    }
}

fn allow(_: &Path) -> Option<String> {
    None
}

fn sent_of(sent: &[contract::events::SkillSent]) -> Vec<(&str, &str, &str)> {
    sent.iter()
        .map(|skill| {
            (
                skill.name.as_str(),
                skill.path.as_str(),
                skill.content.as_str(),
            )
        })
        .collect()
}

fn notices_of(notices: &[contract::events::Notice]) -> Vec<(contract::ErrorCode, &str)> {
    notices
        .iter()
        .map(|notice| (notice.code.clone(), notice.message.as_str()))
        .collect()
}

#[test]
fn listed_skills_are_sent_in_load_order_with_the_listed_path() {
    let mut skills = FakeSkills::new();
    skills.list("alpha", "header\n", "Alpha body.");
    skills.list("beta", "header\n", "Beta body.");
    let alpha_path = skills.files["alpha"].to_string_lossy().into_owned();
    let beta_path = skills.files["beta"].to_string_lossy().into_owned();
    let (sent, left_out) = super::resent_skills(
        &skills,
        &allow,
        &[load("alpha", "/old/alpha"), load("beta", "/old/beta")],
    );
    assert_eq!(
        sent_of(&sent),
        [
            ("alpha", alpha_path.as_str(), "Alpha body."),
            ("beta", beta_path.as_str(), "Beta body."),
        ]
    );
    assert!(left_out.is_empty());
}

#[test]
fn a_skill_missing_from_the_listing_is_left_out_with_a_notice() {
    let mut skills = FakeSkills::new();
    skills.list("alpha", "header\n", "Alpha body.");
    let alpha_path = skills.files["alpha"].to_string_lossy().into_owned();
    let (sent, left_out) = super::resent_skills(
        &skills,
        &allow,
        &[load("gone", "/old/gone"), load("alpha", "/old/alpha")],
    );
    assert_eq!(
        sent_of(&sent),
        [("alpha", alpha_path.as_str(), "Alpha body.")]
    );
    assert_eq!(
        notices_of(&left_out),
        [(
            contract::ErrorCode::InvalidArguments,
            "Skill gone was not sent again after the compaction: it is not in the skills listing now, or it is switched off."
        )],
    );
}

#[test]
fn a_skill_the_deny_steps_refuse_is_left_out_with_the_verdicts_reason() {
    let mut skills = FakeSkills::new();
    skills.list("alpha", "header\n", "Alpha body.");
    skills.list("beta", "header\n", "Beta body.");
    let beta_path = skills.files["beta"].to_string_lossy().into_owned();
    let alpha_target = skills.files["alpha"].canonicalize().unwrap();
    let refuse = |target: &Path| {
        (target == alpha_target).then(|| "A standing rule refuses this call.".to_owned())
    };
    let (sent, left_out) = super::resent_skills(
        &skills,
        &refuse,
        &[load("alpha", "/old/alpha"), load("beta", "/old/beta")],
    );
    assert_eq!(sent_of(&sent), [("beta", beta_path.as_str(), "Beta body.")]);
    assert_eq!(
        notices_of(&left_out),
        [(
            contract::ErrorCode::InvalidArguments,
            "Skill alpha was not sent again after the compaction: A standing rule refuses this call."
        )],
    );
}

#[test]
fn an_unreadable_body_is_left_out_with_its_message() {
    let mut skills = FakeSkills::new();
    skills.list("alpha", "header\n", "Alpha body.");
    skills.bodies.insert(
        "alpha".into(),
        Err(SkillRead::Io(
            "Could not read skill /w/alpha/SKILL.md: gone.".into(),
        )),
    );
    let (sent, left_out) = super::resent_skills(&skills, &allow, &[load("alpha", "/old/alpha")]);
    assert!(sent.is_empty());
    assert_eq!(
        notices_of(&left_out),
        [(
            contract::ErrorCode::IoFailed,
            "Skill alpha was not sent again after the compaction: Could not read skill /w/alpha/SKILL.md: gone."
        )],
    );
}

#[test]
fn an_invalid_body_is_left_out_with_the_header_clause() {
    let mut skills = FakeSkills::new();
    skills.list("alpha", "header\n", "Alpha body.");
    skills
        .bodies
        .insert("alpha".into(), Err(SkillRead::Invalid));
    let (sent, left_out) = super::resent_skills(&skills, &allow, &[load("alpha", "/old/alpha")]);
    assert!(sent.is_empty());
    assert_eq!(
        notices_of(&left_out),
        [(
            contract::ErrorCode::InvalidArguments,
            "Skill alpha was not sent again after the compaction: its header no longer parses, names another skill, or turns off model invocation."
        )],
    );
}

#[test]
fn a_file_that_does_not_resolve_is_left_out_as_unreadable() {
    let skills = FakeSkills::new();
    let missing = skills.dir().join("gone").join("SKILL.md");
    let mut listing = FakeSkills::new();
    listing.files.insert("gone".into(), missing.clone());
    let (sent, left_out) = super::resent_skills(&listing, &allow, &[load("gone", "/old/gone")]);
    assert!(sent.is_empty());
    assert_eq!(left_out.len(), 1);
    assert_eq!(left_out[0].code, contract::ErrorCode::IoFailed);
    assert!(
        left_out[0].message.starts_with(&format!(
            "Skill gone was not sent again after the compaction: Could not read skill {}:",
            missing.display()
        )),
        "{}",
        left_out[0].message
    );
}

#[test]
#[cfg(target_os = "linux")]
fn a_target_outside_utf8_is_left_out_as_invalid() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let home = fakes::TempDir::new("loop-compaction-non-utf8");
    let raw = home.path().join("bytes");
    std::fs::create_dir_all(&raw).unwrap();
    let mut bytes = raw.into_os_string().into_vec();
    bytes.push(0xff);
    let odd_dir = PathBuf::from(OsString::from_vec(bytes));
    std::fs::create_dir_all(&odd_dir).unwrap();
    let file = odd_dir.join("SKILL.md");
    std::fs::write(&file, "body\n").unwrap();
    let mut skills = FakeSkills::new();
    skills.files.insert("odd".into(), file);
    skills.bodies.insert("odd".into(), Ok("Odd body.".into()));
    let (sent, left_out) = super::resent_skills(&skills, &allow, &[load("odd", "/old/odd")]);
    assert!(sent.is_empty());
    assert_eq!(
        notices_of(&left_out),
        [(
            contract::ErrorCode::InvalidArguments,
            "Skill odd was not sent again after the compaction: its path is not valid UTF-8."
        )],
    );
}

#[test]
fn no_loads_send_nothing() {
    let skills = FakeSkills::new();
    let (sent, left_out) = super::resent_skills(&skills, &allow, &[]);
    assert!(sent.is_empty());
    assert!(left_out.is_empty());
}

/// `docs/permissions.md`, "What it is shown": a reported branch, "like a
/// tool call", is shown to break the reply link and is not carried on, so
/// the carry holds none after it observes the finish.
#[test]
fn the_carry_does_not_hold_a_reported_branch() {
    use contract::events::{DelegateFinished, Event, FinishedWorktree};
    use contract::shapes::{Usage, Worktree};

    let mut carry = Carry::default();
    carry.observe_reviewed(
        &Event::DelegateFinished(DelegateFinished {
            job_id: contract::JobId("j_1".into()),
            text: String::new(),
            artifact: None,
            artifact_absolute: None,
            questions: None,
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
            changed_by: None,
            branches: None,
            worktree: Some(FinishedWorktree {
                worktree: Worktree {
                    path: "/w/j_1".into(),
                    branch: "fix/x".into(),
                    repository: None,
                },
                dirty: false,
            }),
        }),
        None,
        Some(contract::Seq(7)),
        false,
    );
    assert!(carry.reviewed.is_empty(), "{:?}", carry.reviewed);
}
