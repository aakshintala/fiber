//! The shared debug clock reaches a hub and its session through the real
//! environment boundary, wakes both, and reaches processes started later.
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use contract::clock::Clock;
use fakes::{ProviderServer, Response};
use serde_json::{Value, json};

use crate::support::{self, *};
use support::moved_clock::MovedClock;

fn connect(
    setup: &Setup,
    clock: &MovedClock,
    shell: &std::path::Path,
    hub: &Arc<Mutex<Option<HubProc>>>,
) -> Socket {
    let mut serve = setup.fiber_debug_build(&["hub", "serve"]);
    let (key, value) = clock.env();
    serve.env(key, value).env("SHELL", shell);
    connect_hub_started(
        setup,
        hub,
        HubConnect {
            serve,
            wait: setup.deadline.left(),
            bound: setup.deadline,
            name: "moved-clock hub",
            stretched: true,
            start: HubProc::spawn_command,
            report: |setup: &Setup, _: &Mutex<Option<HubProc>>| hub_log_tail(&setup.hub_log()),
            marker: std::marker::PhantomData,
        },
    )
    .0
}

fn events(setup: &Setup, session: &str) -> Vec<Value> {
    fs::read_to_string(session_dir(setup, session).join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[test]
fn remote_retry_exhaustion_and_cancel_during_backoff() {
    for cancel in [false, true] {
        let setup = Setup::new();
        let clock = MovedClock::new(setup.root.path());
        let shell_dir = setup.root.path().join("clock-shell");
        fs::create_dir(&shell_dir).unwrap();
        let shell = fakes::script(
            &shell_dir,
            "shell",
            "unset FIBER_TEST_CLOCK\nexport FIBER_TEST_FAKE_KEY=sk-test\nexec /bin/sh -c \"$4\"\n",
        );
        let shell_guard = fakes::Watchdog::matching(shell_dir.to_str().unwrap());
        let provider = ProviderServer::start((0..4).map(|_| Response::status(503, "{}"))).unwrap();
        setup.provider(&provider);
        write_json(
            &setup.home().join("config.json"),
            &json!({
                "model": "fake/m", "model_lists": {"models_dev": false},
                "retry": {"attempts": 3, "initial_delay_ms": 60000, "max_delay_ms": 60000}
            }),
        );
        let workspace = setup.workspace().to_string_lossy().into_owned();
        let sessions = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
        let hub = Arc::new(Mutex::new(None));
        let client = connect(&setup, &clock, &shell, &hub);
        let mark = clock.mark("session.retry");
        let id = start_session(&client, &workspace, "hello");
        let parked = clock.wait_parked(mark, setup.deadline);
        let _sub = subscribe(&client, &id);
        if cancel {
            client.send(
                &json!({"id": "c_cancel", "session_id": id, "command": "cancel"}).to_string(),
            );
            let ack = recv_answer(&client, "c_cancel", "cancel acknowledgement");
            assert_eq!(ack["kind"], "command_accepted", "{ack}");
        } else {
            let mut parked = parked;
            for n in 0..3 {
                let mark = clock.mark("session.retry");
                clock.advance(&[&parked], Duration::from_secs(60));
                if n < 2 {
                    parked = clock.wait_parked(mark, setup.deadline);
                }
            }
        }
        let lines = until(&client, "turn completion", |line| {
            line["kind"] == "turn_completed"
        });
        let mut expected = vec![
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "preamble_built",
            "opening_message",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
        ];
        if !cancel {
            for _ in 0..3 {
                expected.extend_from_slice(&[
                    "assistant_message_started",
                    "usage_recorded",
                    "assistant_message_completed",
                ]);
            }
            // The first retry was already parked when the subscription began;
            // ephemeral events are not replayed.
            expected.extend_from_slice(&["retry_scheduled", "retry_scheduled"]);
        }
        let session_lines: Vec<Value> = lines
            .iter()
            .filter(|line| line["kind"] != "attention")
            .cloned()
            .collect();
        assert_kinds_multiset(&session_lines, &expected, &[], None, COUNT_DOC);
        let ended = lines.last().unwrap();
        if cancel {
            assert_eq!(ended["payload"]["outcome"], "interrupted", "{ended}");
            assert_eq!(provider.requests().len(), 1);
        } else {
            assert_eq!(ended["payload"]["outcome"], "failed", "{ended}");
            assert_eq!(ended["payload"]["error"]["code"], "provider_unavailable");
            assert_eq!(provider.requests().len(), 4);
        }
        let direct = Socket::connect(setup.deadline, &setup.session_socket(&id));
        close_session(&direct);
        hub.lock().unwrap().take().unwrap().kill_and_wait();
        sessions.wait_gone();
        shell_guard.stand_down(setup.deadline.cleanup_phase());
    }
}

#[test]
fn one_move_wakes_two_fiber_processes_and_a_later_process_sees_it() {
    let setup = Setup::new();
    let clock = MovedClock::new(setup.root.path());
    let shell_dir = setup.root.path().join("clock-shell");
    fs::create_dir(&shell_dir).unwrap();
    let shell = fakes::script(
        &shell_dir,
        "shell",
        "unset FIBER_TEST_CLOCK\nexport FIBER_TEST_FAKE_KEY=sk-test\nexec /bin/sh -c \"$4\"\n",
    );
    let shell_guard = fakes::Watchdog::matching(shell_dir.to_str().unwrap());
    let began_ms = u64::try_from(
        fakes::clock::SystemClock
            .wall()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let provider = ProviderServer::start([
        Response::status(429, "{}").header("retry-after", "1800"),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider(&provider);
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m", "model_lists": {"models_dev": false},
            "retry": {"max_delay_ms": 1800000}
        }),
    );
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let sessions = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    let hub = Arc::new(Mutex::new(None));
    let retry = clock.mark("session.retry");
    let client = connect(&setup, &clock, &shell, &hub);
    let pid = hub.lock().unwrap().as_ref().unwrap().group;
    let first = start_session(&client, &workspace, "first");
    let retry = clock.wait_parked(retry, setup.deadline);
    assert_ne!(retry.pid, pid);
    let idle = clock.mark("hub.idle");
    drop(client);
    let idle = clock.wait_parked(idle, setup.deadline);
    assert_eq!(idle.pid, pid);
    assert_eq!((retry.offset, idle.offset), (0, 0));
    let requests = provider.mark();
    clock.advance(&[&retry, &idle], Duration::from_secs(1800));
    assert_eq!(hub.lock().unwrap().take().unwrap().wait().code(), Some(0));
    assert!(
        provider
            .await_request(&requests, |_| true, setup.deadline)
            .is_some(),
        "the resumed retry request"
    );
    let log = session_dir(&setup, &first).join("events.jsonl");
    fakes::wait_until(
        "the first session's moved-time turn completion",
        setup.deadline,
        move || {
            fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .any(|line| line["kind"] == "turn_completed")
        },
    );
    let completed = events(&setup, &first)
        .into_iter()
        .find(|line| line["kind"] == "turn_completed")
        .unwrap();
    assert!(
        completed["ts"].as_u64().unwrap() >= began_ms + 1_800_000,
        "{completed}"
    );

    let client = connect(&setup, &clock, &shell, &hub);
    let second = start_session(&client, &workspace, "second");
    let first_event = events(&setup, &second).into_iter().next().unwrap();
    assert!(
        first_event["ts"].as_u64().unwrap() >= began_ms + 1_800_000,
        "{first_event}"
    );
    let idle = clock.mark("hub.idle");
    drop(client);
    let idle = clock.wait_parked(idle, setup.deadline);
    assert_eq!(idle.offset, 1_800_000_000_000);
    assert_eq!(idle.pid, hub.lock().unwrap().as_ref().unwrap().group);
    for session in [&first, &second] {
        let direct = Socket::connect(setup.deadline, &setup.session_socket(session));
        close_session(&direct);
    }
    hub.lock().unwrap().take().unwrap().kill_and_wait();
    sessions.wait_gone();
    shell_guard.stand_down(setup.deadline.cleanup_phase());
}
