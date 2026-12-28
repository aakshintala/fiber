//! The credential deny step a switch's read files pass through.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::path::PathBuf;

use super::deny_also;

#[test]
fn a_model_switch_invalidates_a_background_note_and_keeps_its_original_pricing() {
    use contract::provider::{
        CallError, Cost, Delta, ModelCall, ModelRequest, Provider, ToolDefinition,
    };
    use contract::shapes::{Failure, Tokens};
    use contract::{ErrorCode, TurnId};
    use serde_json::{Map, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};

    struct GatedProvider {
        entered: mpsc::Sender<()>,
        release: Arc<Mutex<mpsc::Receiver<()>>>,
        cancelled: Arc<AtomicUsize>,
    }

    struct GatedCall {
        entered: mpsc::Sender<()>,
        release: Arc<Mutex<mpsc::Receiver<()>>>,
        cancelled: Arc<AtomicUsize>,
    }

    impl ModelCall for GatedCall {
        fn run(
            &self,
            _sink: &mut dyn FnMut(Delta),
        ) -> Result<contract::provider::Reply, CallError> {
            let _sent = self.entered.send(());
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv_or_fail(
                &self.release.lock().unwrap(),
                "the test releases the model-switch call",
            );
            let mut reply = fakes::reply("stale switched note");
            reply.generation_id = Some(contract::GenerationId("g_switch_background".into()));
            reply.tokens.input = 1_000_000;
            Ok(reply)
        }

        fn cancel(&self) {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Provider for GatedProvider {
        fn call(&self, _request: &ModelRequest) -> Box<dyn ModelCall> {
            Box::new(GatedCall {
                entered: self.entered.clone(),
                release: Arc::clone(&self.release),
                cancelled: Arc::clone(&self.cancelled),
            })
        }

        fn wire_tools(&self, tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
            fakes::wire_tools(tools)
        }
    }

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let cancelled = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(GatedProvider {
        entered: entered_tx,
        release: Arc::new(Mutex::new(release_rx)),
        cancelled: Arc::clone(&cancelled),
    });
    let started = crate::test_world::Builder::new(Vec::new())
        .provider(provider as Arc<dyn Provider>)
        .build();
    let log_dir = started.log.dir().to_owned();
    let mut looped = started.looped;
    looped.ensure_preamble().unwrap();
    let old_model = looped.model.reference.clone();
    looped.model.cost = Some(Cost {
        input: 2.5,
        output: 1.0,
        cache_read: Some(0.0),
        cache_write: Some(0.0),
        tiers: Vec::new(),
    });
    looped.compaction.settings = crate::CompactionSettings {
        enabled: true,
        tokens: 100,
        window_fraction: 1.0,
        nudge: false,
    };
    looped.compaction.trigger_at = Some(100);
    looped.conversation = vec![contract::provider::Input::User {
        text: "x".repeat(320),
        images: Vec::new(),
    }];
    looped.measure(&Tokens {
        input: 80,
        cache_read: 0,
        cache_write: Default::default(),
        output: 0,
    });
    let turn = TurnId("t_model_switch_background".into());
    looped.check_context(&turn).unwrap();
    fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv_or_fail(&entered_rx, "the early note request reaches its gate");

    let new_cost = Cost {
        input: 9.0,
        output: 2.0,
        cache_read: Some(0.0),
        cache_write: Some(0.0),
        tiers: Vec::new(),
    };
    looped.pending.push(crate::Prepared {
        provider: Arc::new(fakes::ScriptedProvider::new(Vec::new())),
        model: crate::Model::from_resolved("fake/new-model".into(), Some(new_cost), false),
        observe: None,
        reviewer_observe: None,
        thinking: None,
        chosen: None,
        credential: None,
        cache_lifetime: looped.prompt.cache_lifetime,
        context_window: looped.prompt.context_window,
        addendum: None,
        compaction: looped.compaction.settings.clone(),
        reviewer: Err(Failure {
            code: ErrorCode::NoModel,
            message: "no reviewer".into(),
            retry_after_ms: None,
            provider: None,
        }),
        web_search: crate::Hosted::Keep,
        notices: Vec::new(),
        applied: None,
        credential_files: Vec::new(),
    });
    looped.apply_switches().unwrap();
    assert_eq!(cancelled.load(Ordering::SeqCst), 1);
    assert!(looped.compaction.background.is_none());
    looped.compaction.trigger_at = None;
    release_tx.send(()).unwrap();

    let looped = Arc::new(Mutex::new(looped));
    let polling = Arc::clone(&looped);
    let wait_turn = turn.clone();
    fakes::wait_until(
        "the invalidated switch result's usage to be written",
        fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut looped = polling.lock().unwrap();
            looped.check_context(&wait_turn).unwrap();
            log::read(&log_dir).unwrap().iter().any(|line| {
                line.kind() == contract::events::EventKind::UsageRecorded
                    && line.payload["generation_id"] == "g_switch_background"
            })
        },
    );
    let looped = Arc::try_unwrap(looped)
        .unwrap_or_else(|_| panic!("the completion poll no longer holds the loop"))
        .into_inner()
        .unwrap_or_else(|_| panic!("the loop mutex is not poisoned"));
    let late_usage = log::read(looped.log.dir())
        .unwrap()
        .into_iter()
        .find(|line| {
            line.payload
                .get("generation_id")
                .is_some_and(|id| id == "g_switch_background")
        })
        .unwrap_or_else(|| panic!("the late model call's usage was recorded"));
    assert_eq!(late_usage.payload["model"], old_model);
    assert_eq!(late_usage.payload["cost"], 2.500003);
    assert!(looped.conversation.iter().all(
        |input| !matches!(input, contract::provider::Input::User { text, .. } if text == "stale switched note")
    ));
}

#[test]
fn a_path_two_switches_read_is_added_once() {
    let root = fakes::TempDir::new("fiber-switch-deny");
    let key = root.path().join("key");
    std::fs::write(&key, "sk").unwrap();
    let key = key.canonicalize().unwrap();
    let started = PathBuf::from("/started/elsewhere");
    let mut denied = vec![started.clone()];
    deny_also(&mut denied, vec![key.clone()]);
    deny_also(&mut denied, vec![key.clone(), key.clone()]);
    assert_eq!(denied, vec![started, key]);
}

#[test]
fn a_symlink_is_denied_as_read_not_as_its_target() {
    let root = fakes::TempDir::new("fiber-switch-deny-link");
    let target = root.path().join("target");
    std::fs::write(&target, "sk").unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    // The read hands over the canonical file it read; the deny keeps
    // it verbatim even while it names a link, so a link moved after the
    // read cannot redirect the deny onto another file.
    let mut denied = Vec::new();
    deny_also(&mut denied, vec![link.clone()]);
    assert_eq!(denied, vec![link]);
    assert!(!denied.contains(&target.canonicalize().unwrap()));
}
