use super::*;
use contract::commands::hub::{Configure, DeviceLogin, HubCommand, NoArgs, SearchFiles};
use std::io::{BufRead, BufReader};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use contract::HubEventKind;
use fakes::Deadline;
use serde_json::json;

fn answer(id: &str, kind: &str) -> Line {
    Line::Hub(contract::HubLine {
        kind: HubEventKind::from(kind.to_owned()),
        ts: 1,
        schema_version: 1,
        payload: serde_json::from_value(json!({"command_id":id,"result":{"ok":true}})).unwrap(),
    })
}

fn read(stream: UnixStream) -> mpsc::Receiver<Value> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            let value = serde_json::from_str(&line).unwrap();
            if tx.send(value).is_err() {
                break;
            }
        }
    });
    rx
}

fn wait(pending: Pending) -> mpsc::Receiver<Result<contract::HubLine, AskError>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        tx.send(pending.wait()).unwrap_or(());
    });
    rx
}

struct DetachOnDrop(Arc<Router>);

impl Drop for DetachOnDrop {
    fn drop(&mut self) {
        self.0.detach();
    }
}

/// A `configure` line for the settings read: the command the detached,
/// epoch and retry paths exercise when the line's bytes are not the
/// point of the test.
fn configure() -> HubCommand {
    HubCommand::Configure(Configure {
        operation: "settings".into(),
        arguments: serde_json::Map::new(),
    })
}

#[test]
fn cold_global_file_on_a_silent_open_hub_has_a_ten_second_deadline() {
    let clock = fakes::clock::FakeClock::new();
    let clock_for_router: Arc<dyn Clock> = clock.clone();
    let router = Router::with_clock(clock_for_router);
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    let remote = super::super::Remote::new(
        Arc::new(crate::configure_fake::Fake::new(vec![])),
        "/client".into(),
        Arc::clone(&router),
    );
    let (tx, rx) = mpsc::channel();
    let result = thread::scope(|scope| {
        let _detach = DetachOnDrop(Arc::clone(&router));
        scope.spawn(move || {
            tx.send(remote.hub_global()).unwrap_or(());
        });
        let line = Deadline::start().recv_or_fail(&lines, "cold global_file request");
        assert_eq!(line["command"], "configure");
        assert_eq!(line["args"], json!({"operation":"global_file"}));
        let until = clock.origin().checked_add(LOOP_ASK_TIMEOUT).unwrap();
        clock.advance_when_parked(Some(until), None, LOOP_ASK_TIMEOUT, &Deadline::start());
        Deadline::start().recv_or_fail(&rx, "global_file returns after ten seconds")
    });
    let error = result.expect_err("a silent hub must report connection lost");
    assert_eq!(error.message, "connection lost");
}

#[test]
fn loop_catalogue_reads_have_a_ten_second_deadline() {
    for (workspace, operation) in [(None, "global_file"), (Some("/hub"), "models")] {
        let clock = fakes::clock::FakeClock::new();
        let router = Router::with_clock(clock.clone());
        let (client, hub) = UnixStream::pair().unwrap();
        router.attach(client);
        let lines = read(hub);
        let remote = super::super::Remote::new(
            Arc::new(crate::configure_fake::Fake::new(vec![])),
            "/client".into(),
            Arc::clone(&router),
        );
        remote.set_workspace(workspace.map(Into::into));
        let (tx, rx) = mpsc::channel();
        thread::scope(|scope| {
            let _detach = DetachOnDrop(Arc::clone(&router));
            scope.spawn(move || {
                tx.send(remote.models_loop(crate::catalogue::Refresh::Stale))
                    .unwrap_or(());
            });
            let line = Deadline::start().recv_or_fail(&lines, "catalogue read");
            assert_eq!(line["args"]["operation"], operation);
            let until = clock.origin().checked_add(LOOP_ASK_TIMEOUT).unwrap();
            clock.advance_when_parked(
                Some(until),
                None,
                LOOP_ASK_TIMEOUT,
                &Deadline::after(Duration::from_secs(10)),
            );
            let error = Deadline::after(Duration::from_secs(10))
                .recv_or_fail(&rx, "catalogue deadline")
                .unwrap_err();
            assert_eq!(error.message, "connection lost");
            assert!(!router.route(&answer(line["id"].as_str().unwrap(), "command_accepted")));
        });
    }
}

#[test]
fn stale_loss_does_not_disconnect_a_new_connection() {
    let router = Router::new();
    let (client, _hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let stale = router.send(configure()).unwrap().epoch();
    router.detach();

    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let _detach = DetachOnDrop(Arc::clone(&router));
    let lines = read(hub);
    let pending = router.send(configure()).unwrap();
    assert_ne!(pending.epoch(), stale);
    let line = Deadline::start().recv_or_fail(&lines, "current request");
    router.lose_on(stale);
    assert!(router.route(&answer(line["id"].as_str().unwrap(), "command_accepted")));
    assert!(
        Deadline::start()
            .recv_or_fail(&wait(pending), "current answer")
            .is_ok()
    );
    let pending = router.send(configure()).unwrap();
    let line = Deadline::start().recv_or_fail(&lines, "subsequent request");
    assert!(router.route(&answer(line["id"].as_str().unwrap(), "command_accepted")));
    assert!(
        Deadline::start()
            .recv_or_fail(&wait(pending), "subsequent answer")
            .is_ok()
    );
}

#[test]
fn losing_a_connection_stops_its_watched_reader() {
    use std::io::Read;

    let clock: Arc<dyn Clock> = fakes::clock::FakeClock::new();
    let retry = crate::retry::Retry::new(&clock);
    let router = Router::with_clock(clock);
    router.set_retry(Arc::clone(&retry));
    let (client, _hub) = UnixStream::pair().unwrap();
    let (mut reader, stop) = support::stoppable::reader(client.try_clone().unwrap()).unwrap();
    assert!(retry.track(&client, stop).unwrap());
    router.attach(client);
    let pending = router.send(configure()).unwrap();
    router.lose_on(pending.epoch());
    let error = reader.read(&mut [0; 1]).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionAborted);
    assert!(matches!(pending.wait(), Err(AskError::Lost)));
}

#[test]
fn routes_each_answer_once_and_forgets_it() {
    let router = Router::new();
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    for kind in [HubEventKind::CommandAccepted, HubEventKind::CommandRejected] {
        let pending = router.send(configure()).unwrap();
        let line = Deadline::start().recv_or_fail(&lines, "request");
        assert_eq!(line["command"], "configure");
        assert_eq!(line["args"], json!({"operation":"settings"}));
        assert_eq!(router.registered(), 1);
        let response = answer(line["id"].as_str().unwrap(), kind.name());
        assert!(router.route(&response));
        assert!(!router.route(&response));
        assert_eq!(router.registered(), 0);
        assert_eq!(
            Deadline::start()
                .recv_or_fail(&wait(pending), "answer")
                .unwrap()
                .kind(),
            kind
        );
    }
    assert!(!router.route(&answer("unknown", "command_accepted")));
    router.detach();
}

#[test]
fn global_cache_accepts_only_the_current_attached_connection() {
    let router = Router::new();
    let (client, _hub) = UnixStream::pair().unwrap();
    router.attach(client);
    router.cache_global(0, "/stale/config.json".into());
    assert_eq!(router.cached_global(), None);
    router.cache_global(1, "/current/config.json".into());
    assert_eq!(router.cached_global(), Some("/current/config.json".into()));
    router.detach();
    router.cache_global(1, "/detached/config.json".into());
    assert_eq!(router.cached_global(), None);
    router.cache_global(0, "/stale-detached/config.json".into());
    assert_eq!(router.cached_global(), None);
}

#[test]
fn epochs_reject_a_result_on_another_connection() {
    let router = Router::new();
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    let pending = router
        .send(HubCommand::DeviceLogin(DeviceLogin {
            name: "acme".into(),
        }))
        .unwrap();
    assert_eq!(pending.epoch(), 1);
    Deadline::start().recv_or_fail(&lines, "start");
    let result = wait(pending);
    router.detach();
    assert_eq!(
        Deadline::start().recv_or_fail(&result, "lost answer"),
        Err(AskError::Lost)
    );
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    assert!(matches!(
        router.send_on(1, HubCommand::DeviceLoginResult(NoArgs {})),
        Err(AskError::OtherConnection)
    ));
    assert_eq!(router.registered(), 0);
    let pending = router
        .send_on(
            2,
            HubCommand::SearchFiles(SearchFiles {
                workspace: "/w".into(),
                text: "current epoch".into(),
                fresh: None,
            }),
        )
        .unwrap();
    assert_eq!(pending.epoch(), 2);
    let line = Deadline::start().recv_or_fail(&lines, "new result");
    assert_eq!(
        line["args"],
        json!({"workspace": "/w", "text": "current epoch"})
    );
    assert!(router.route(&answer(line["id"].as_str().unwrap(), "command_accepted")));
    assert!(
        Deadline::start()
            .recv_or_fail(&wait(pending), "new answer")
            .is_ok()
    );
    router.detach();
}

#[test]
fn detached_send_and_loop_ask_return_without_registering() {
    let router = Router::new();
    let (tx, rx) = mpsc::channel();
    let worker = Arc::clone(&router);
    thread::spawn(move || {
        let lock = Mutex::new(());
        let guard = support::lock(&lock);
        let sent = worker.send(configure()).err();
        drop(guard);
        let asked = worker.ask(configure(), Caller::Loop).err();
        tx.send((sent, asked)).unwrap();
    });
    assert_eq!(
        Deadline::start().recv_or_fail(&rx, "detached calls"),
        (Some(AskError::Detached), Some(AskError::Detached))
    );
    assert_eq!(router.registered(), 0);
}

#[test]
fn loop_ask_accepts_a_reply_just_before_its_deadline() {
    let clock = fakes::clock::FakeClock::new();
    let clock_for_router: Arc<dyn Clock> = clock.clone();
    let router = Router::with_clock(clock_for_router);
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    let (tx, rx) = mpsc::channel();
    let (line, result, routed, registered) = thread::scope(|scope| {
        let _detach = DetachOnDrop(Arc::clone(&router));
        let worker = Arc::clone(&router);
        scope.spawn(move || {
            tx.send(worker.ask(configure(), Caller::Loop)).unwrap_or(());
        });
        let line = Deadline::start().recv(&lines);
        let (result, routed) = if let Ok(line) = &line {
            let until = clock.origin().checked_add(LOOP_ASK_TIMEOUT).unwrap();
            clock.advance_when_parked(
                Some(until),
                None,
                LOOP_ASK_TIMEOUT
                    .checked_sub(Duration::from_nanos(1))
                    .unwrap(),
                &Deadline::start(),
            );
            let routed = router.route(&answer(line["id"].as_str().unwrap(), "command_accepted"));
            (Deadline::start().recv(&rx), routed)
        } else {
            (Err(mpsc::RecvTimeoutError::Timeout), false)
        };
        (line, result, routed, router.registered())
    });
    assert!(line.is_ok(), "the loop ask reached the hub: {line:?}");
    assert!(routed, "the answer routes before the deadline");
    assert_eq!(registered, 0);
    assert!(
        matches!(result, Ok(Ok(_))),
        "Caller::Loop ask did not accept its pre-deadline answer: {result:?}"
    );
}

#[test]
fn loop_ask_times_out_at_the_deadline_and_drops_a_late_reply() {
    let clock = fakes::clock::FakeClock::new();
    let clock_for_router: Arc<dyn Clock> = clock.clone();
    let router = Router::with_clock(clock_for_router);
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    let (tx, rx) = mpsc::channel();
    let (line, result, registered, routed_late) = thread::scope(|scope| {
        let _detach = DetachOnDrop(Arc::clone(&router));
        let worker = Arc::clone(&router);
        scope.spawn(move || {
            tx.send(worker.ask(configure(), Caller::Loop)).unwrap_or(());
        });
        let line = Deadline::start().recv(&lines);
        let result = if line.is_ok() {
            let until = clock.origin().checked_add(LOOP_ASK_TIMEOUT).unwrap();
            clock.advance_when_parked(Some(until), None, LOOP_ASK_TIMEOUT, &Deadline::start());
            Deadline::start().recv(&rx)
        } else {
            Err(mpsc::RecvTimeoutError::Timeout)
        };
        let routed_late = if let Ok(line) = &line {
            router.route(&answer(line["id"].as_str().unwrap(), "command_accepted"))
        } else {
            false
        };
        (line, result, router.registered(), routed_late)
    });
    line.expect("the loop ask reached the hub");
    assert_eq!(registered, 0, "the timed-out request is removed");
    assert_eq!(
        result,
        Ok(Err(AskError::Lost)),
        "Caller::Loop timeout retains the AskError contract"
    );
    assert!(
        !routed_late,
        "a reply after the deadline has no registered request"
    );
}

#[test]
fn loop_ask_rejects_a_reply_routed_exactly_at_its_deadline() {
    let clock = fakes::clock::FakeClock::new();
    let clock_for_router: Arc<dyn Clock> = clock.clone();
    let router = Router::with_clock(clock_for_router);
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    let (tx, rx) = mpsc::channel();
    let (line, result, registered, routed) = thread::scope(|scope| {
        let _detach = DetachOnDrop(Arc::clone(&router));
        let worker = Arc::clone(&router);
        scope.spawn(move || {
            tx.send(worker.ask(configure(), Caller::Loop)).unwrap_or(());
        });
        let line = Deadline::start().recv(&lines);
        let routed = if let Ok(line) = &line {
            let until = clock.origin().checked_add(LOOP_ASK_TIMEOUT).unwrap();
            // Queue the reply before fake time moves; the waiter checks its
            // receipt time at the deadline.
            clock.advance_when_parked_then(
                Some(until),
                None,
                LOOP_ASK_TIMEOUT,
                &Deadline::start(),
                || {
                    assert!(
                        router.route(&answer(line["id"].as_str().unwrap(), "command_accepted"))
                    );
                },
            );
            true
        } else {
            false
        };
        (
            line,
            Deadline::start().recv(&rx),
            router.registered(),
            routed,
        )
    });
    line.expect("the loop ask reached the hub");
    assert!(routed, "the reply was routed at the deadline boundary");
    assert_eq!(registered, 0, "the request is removed after the answer");
    assert_eq!(
        result,
        Ok(Err(AskError::Lost)),
        "Caller::Loop rejects a reply when its deadline has been reached"
    );
}

#[test]
fn detach_under_an_outer_lock_returns_before_retrying_outside_it() {
    let router = Router::new();
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let old_lines = read(hub);
    let (held, acquired) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let (sent, sent_rx) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let worker = Arc::clone(&router);
    thread::spawn(move || {
        let lock = Mutex::new(());
        let guard = support::lock(&lock);
        held.send(()).unwrap();
        resume.recv().unwrap_or(());
        sent.send(worker.send(configure()).err()).unwrap();
        drop(guard);
        worker.wait_link(&Cancel::default()).unwrap();
        done.send(worker.send(configure()).unwrap().wait()).unwrap();
    });
    Deadline::start().recv_or_fail(&acquired, "outer lock acquired");
    router.detach();
    release.send(()).unwrap();
    assert_eq!(
        Deadline::start().recv_or_fail(&sent_rx, "detached send under outer lock"),
        Some(AskError::Detached)
    );
    assert_eq!(router.registered(), 0);
    assert!(old_lines.try_recv().is_err());
    await_link(&router, &Deadline::start());
    let (client, hub) = UnixStream::pair().unwrap();
    let lines = read(hub);
    router.attach(client);
    let line = Deadline::start().recv_or_fail(&lines, "retry outside outer lock");
    assert!(router.route(&answer(line["id"].as_str().unwrap(), "command_accepted")));
    assert!(
        Deadline::start()
            .recv_or_fail(&finished, "retried answer")
            .is_ok()
    );
    router.detach();
}

fn await_link(router: &Router, deadline: &Deadline) {
    while router.link_waiters() != 1 {
        assert!(
            !deadline.left().is_zero(),
            "worker did not park waiting for the link"
        );
        thread::yield_now();
    }
}

#[test]
fn detached_worker_waits_for_attach_and_can_be_cancelled() {
    let router = Router::new();
    let cancel = Cancel::default();
    let (tx, rx) = mpsc::channel();
    let worker = Arc::clone(&router);
    let token = cancel.clone();
    thread::spawn(move || {
        tx.send(worker.ask(configure(), Caller::Worker(&token)))
            .unwrap();
    });
    await_link(&router, &Deadline::start());
    cancel.set();
    router.wake();
    assert_eq!(
        Deadline::start().recv_or_fail(&rx, "cancelled link wait"),
        Err(AskError::Cancelled)
    );
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    let (tx, rx) = mpsc::channel();
    let worker = Arc::clone(&router);
    thread::spawn(move || {
        tx.send(worker.ask(configure(), Caller::Worker(&Cancel::default())))
            .unwrap();
    });
    let line = Deadline::start().recv_or_fail(&lines, "worker request");
    router.route(&answer(line["id"].as_str().unwrap(), "command_accepted"));
    assert!(Deadline::start().recv_or_fail(&rx, "worker answer").is_ok());
    router.detach();
}

#[test]
fn failed_write_removes_registration_and_detach_ends_all_waits() {
    let router = Router::new();
    let (client, hub) = UnixStream::pair().unwrap();
    drop(hub);
    router.attach(client);
    assert!(matches!(router.send(configure()), Err(AskError::Lost)));
    assert_eq!(router.registered(), 0);
    router.detach();
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    let first = wait(router.send(HubCommand::Status(NoArgs {})).unwrap());
    let second = wait(router.send(HubCommand::Refresh(NoArgs {})).unwrap());
    let stream_deadline = Deadline::start();
    stream_deadline.recv_or_fail(&lines, "first request");
    stream_deadline.recv_or_fail(&lines, "second request");
    router.detach();
    let detach_deadline = Deadline::start();
    assert_eq!(
        detach_deadline.recv_or_fail(&first, "first lost wait"),
        Err(AskError::Lost)
    );
    assert_eq!(
        detach_deadline.recv_or_fail(&second, "second lost wait"),
        Err(AskError::Lost)
    );
    assert_eq!(router.registered(), 0);
}

#[test]
fn worker_rechecks_after_a_link_wait_and_detach() {
    let router = Router::new();
    let (arrived, at_pause) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    *support::lock(&router.pause_before_send) = Some((arrived, resume));
    let (tx, rx) = mpsc::channel();
    let worker = Arc::clone(&router);
    thread::spawn(move || {
        tx.send(worker.ask(configure(), Caller::Worker(&Cancel::default())))
            .unwrap();
    });
    await_link(&router, &Deadline::start());
    let (client, hub) = UnixStream::pair().unwrap();
    let old_lines = read(hub);
    router.attach(client);
    Deadline::start().recv_or_fail(&at_pause, "worker after link wait");
    router.detach();
    release.send(()).unwrap();
    await_link(&router, &Deadline::start());
    assert!(old_lines.try_recv().is_err());
    let (client, hub) = UnixStream::pair().unwrap();
    let lines = read(hub);
    router.attach(client);
    let line = Deadline::start().recv_or_fail(&lines, "request on replacement link");
    router.route(&answer(line["id"].as_str().unwrap(), "command_accepted"));
    assert!(
        Deadline::start()
            .recv_or_fail(&rx, "replacement answer")
            .is_ok()
    );
    router.detach();
}

#[test]
fn mapped_answers_use_the_feed_without_credits() {
    let router = Router::new();
    let (tx, rx) = mpsc::channel();
    router.set_feed(tx, crate::link::Credits::new(0));
    let (client, hub) = UnixStream::pair().unwrap();
    router.attach(client);
    let lines = read(hub);
    router
        .ask_into(
            HubCommand::SearchFiles(SearchFiles {
                workspace: "/w".into(),
                text: "t".into(),
                fresh: None,
            }),
            Box::new(|_| {
                Some(Input::Files {
                    generation: 7,
                    result: Ok(vec!["src/".into()]),
                })
            }),
        )
        .unwrap();
    let line = Deadline::start().recv_or_fail(&lines, "mapped request");
    router.route(&answer(line["id"].as_str().unwrap(), "command_accepted"));
    assert!(
        matches!(Deadline::start().recv_or_fail(&rx, "mapped input"), Input::Files { generation: 7, result: Ok(rows) } if rows == ["src/"])
    );
    router
        .ask_into(
            HubCommand::SearchFiles(SearchFiles {
                workspace: "/w".into(),
                text: "t".into(),
                fresh: None,
            }),
            Box::new(|_| None),
        )
        .unwrap();
    let line = Deadline::start().recv_or_fail(&lines, "ignored request");
    router.route(&answer(line["id"].as_str().unwrap(), "command_rejected"));
    assert!(rx.try_recv().is_err());
    router.detach();
    assert_eq!(
        router.ask_into(
            HubCommand::SearchFiles(SearchFiles {
                workspace: "/w".into(),
                text: "t".into(),
                fresh: None,
            }),
            Box::new(|_| None)
        ),
        Err(AskError::Detached)
    );
}
