//! Tests for starting the session a `rewound` line names: reading the
//! pointer, starting it from the relay before the acknowledgement, the
//! redirect after the old socket closes, the per-session start lock, and a
//! failed start's diagnostic.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers; a failure is the test's"
)]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use contract::clock::Clock;
use contract::{CommandId, ErrorCode};
use serde_json::{Map, Value, json};

use super::*;
use crate::Started;
use crate::Starter;
use crate::connection::{Accept, serve_counted};
use crate::fake::{FakeStarter, Handshake, failure};
use crate::start::START_DEADLINE;
use crate::testkit::{id, write_log};
use fakes::Deadline;

/// One named deadline per wait: every start and acknowledgement lands
/// before it.
const DEADLINE: Duration = Duration::from_secs(10);

struct Temp {
    dir: PathBuf,
    #[expect(dead_code, reason = "Drop removes the directory")]
    held: fakes::TempDir,
    clock: Arc<fakes::clock::FakeClock>,
}

impl Temp {
    fn new() -> Self {
        let (held, dir) = crate::testkit::home("hr");
        support::private_fs::normalize_private_dir(&dir).unwrap();
        Self {
            dir,
            held,
            clock: fakes::clock::FakeClock::new(),
        }
    }

    fn hub(&self, starter: impl Starter + 'static) -> Arc<Hub> {
        let clock = Arc::clone(&self.clock);
        let timed: Arc<dyn contract::clock::Clock> = clock;
        Arc::new(crate::testkit::hub(&self.dir, Arc::new(starter), timed))
    }

    fn workspace(&self) -> String {
        let workspace = self.dir.join("w");
        fs::create_dir_all(&workspace).unwrap();
        workspace.to_string_lossy().into_owned()
    }

    fn hub_log(&self) -> String {
        fs::read_to_string(self.dir.join("logs").join("hub.log")).unwrap_or_default()
    }
}

fn rewound_line(old: &str, next: &str) -> Value {
    json!({
        "kind": "rewound", "session_id": old, "ts": 2, "schema_version": 1, "seq": 5,
        "payload": {"new_session_id": next, "seq": 3, "jobs": []},
    })
}

fn exited_line(old: &str) -> Value {
    json!({
        "kind": "fiber_exited", "session_id": old, "ts": 2, "schema_version": 1, "seq": 5,
        "payload": {},
    })
}

#[test]
fn a_next_session_has_one_start_lock_and_each_session_its_own() {
    let temp = Temp::new();
    let hub = temp.hub(FakeStarter::bind_and_hold(&temp.dir));
    let first = SessionId::parse((id(2)).as_str()).expect("canonical session ID");
    let other = SessionId::parse((id(3)).as_str()).expect("canonical session ID");
    let lock = guard_for(&hub, &first);
    assert!(Arc::ptr_eq(&lock, &guard_for(&hub, &first)));
    assert!(!Arc::ptr_eq(&lock, &guard_for(&hub, &other)));
}

#[test]
fn continued_names_the_rewound_session() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    assert_eq!(
        continued(
            &temp.dir,
            &SessionId::parse((old).as_str()).expect("canonical session ID")
        ),
        Some(SessionId::parse((next).as_str()).expect("canonical session ID"))
    );
}

#[test]
fn continued_ignores_anything_but_a_well_formed_rewound() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    // An exit starts nothing.
    let exited = id(1);
    write_log(
        &temp.dir,
        &exited,
        &workspace,
        None,
        &[exited_line(&exited)],
    );
    assert_eq!(
        continued(
            &temp.dir,
            &SessionId::parse((exited).as_str()).expect("canonical session ID")
        ),
        None
    );
    // A missing log starts nothing.
    assert_eq!(
        continued(
            &temp.dir,
            &SessionId::parse((id(2)).as_str()).expect("canonical session ID")
        ),
        None
    );
    // A `rewound` naming no minted session starts nothing.
    let odd = id(3);
    write_log(
        &temp.dir,
        &odd,
        &workspace,
        None,
        &[json!({
            "kind": "rewound", "session_id": odd.clone(), "ts": 2, "schema_version": 1, "seq": 5,
            "payload": {"new_session_id": "nope", "seq": 3, "jobs": []},
        })],
    );
    assert_eq!(
        continued(
            &temp.dir,
            &SessionId::parse((odd).as_str()).expect("canonical session ID")
        ),
        None
    );
}

#[test]
fn start_connects_when_the_next_session_runs() {
    let temp = Temp::new();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let next = id(2);
    let bound = crate::fake::FakeSession::bind(&temp.dir, &next);
    assert!(
        reach(
            &hub,
            &SessionId::parse((id(1)).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID")
        )
        .is_ok()
    );
    assert!(
        starter.rewound().is_empty(),
        "a running session is attached to"
    );
    assert!(
        starter.resumed().is_empty(),
        "no resume for a running session"
    );
    assert!(
        UnixStream::connect(temp.dir.join("run").join(&next)).is_ok(),
        "the socket accepts"
    );
    bound.close();
}

#[test]
fn start_resumes_a_next_session_with_a_log() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    write_log(&temp.dir, &next, &workspace, None, &[exited_line(&next)]);
    assert!(
        reach(
            &hub,
            &SessionId::parse((from).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID")
        )
        .is_ok()
    );
    assert!(starter.rewound().is_empty(), "a logged session is resumed");
    assert_eq!(
        starter.resumed(),
        vec![(
            SessionId::parse((next).as_str()).expect("canonical session ID"),
            PathBuf::from(workspace)
        )],
        "resumed in the workspace its own log recorded"
    );
}

#[test]
fn start_starts_a_next_session_without_a_log() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    assert!(
        reach(
            &hub,
            &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID")
        )
        .is_ok()
    );
    assert_eq!(
        starter.rewound(),
        vec![(
            SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
            PathBuf::from(workspace),
            SessionId::parse((from).as_str()).expect("canonical session ID")
        )],
        "started in the old session's workspace, for its rewind"
    );
    assert!(
        UnixStream::connect(temp.dir.join("run").join(&next)).is_ok(),
        "the new session's socket accepts"
    );
}

#[test]
fn two_starts_of_one_session_start_once() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let other = thread::Builder::new()
        .name("second-start".to_owned())
        .spawn({
            let hub = Arc::clone(&hub);
            let (from, next) = (from.clone(), next.clone());
            move || {
                reach(
                    &hub,
                    &SessionId::parse((from).as_str()).expect("canonical session ID"),
                    &SessionId::parse((next).as_str()).expect("canonical session ID"),
                )
            }
        })
        .unwrap();
    assert!(
        reach(
            &hub,
            &SessionId::parse((from).as_str()).expect("canonical session ID"),
            &SessionId::parse((next).as_str()).expect("canonical session ID")
        )
        .is_ok()
    );
    assert!(other.join().unwrap().is_ok());
    assert_eq!(starter.rewound().len(), 1, "one starter call");
}

/// A starter whose `rewind` of one session waits for a release: every
/// other session still starts.
struct GateStarter {
    inner: FakeStarter,
    held: SessionId,
    entered: mpsc::Sender<()>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl Starter for GateStarter {
    fn start(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        model: Option<&str>,
        overrides: &[&str],
        env: &[&str],
        worktree: bool,
        continues: Option<&SessionId>,
        supervised: bool,
    ) -> std::io::Result<Box<dyn crate::Started>> {
        self.inner.start(
            id, workspace, model, overrides, env, worktree, continues, supervised,
        )
    }

    fn resume(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        credential: Option<&str>,
    ) -> std::io::Result<Box<dyn Started>> {
        self.inner.resume(id, workspace, credential)
    }

    fn rewind(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        from: &SessionId,
    ) -> std::io::Result<Box<dyn Started>> {
        if *id == self.held {
            self.entered.send(()).unwrap_or(());
            if let Some(release) = lock(&self.release).take() {
                release.recv().unwrap_or(());
            }
        }
        self.inner.rewind(id, workspace, from)
    }
}

#[test]
fn a_slow_start_of_one_session_does_not_block_another() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let held = id(2);
    let other = id(3);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let (entered_tx, entered) = mpsc::channel();
    let (release_tx, release) = mpsc::channel::<()>();
    let starter = GateStarter {
        inner: FakeStarter::bind_and_hold(&temp.dir),
        held: SessionId::parse((held.clone()).as_str()).expect("canonical session ID"),
        entered: entered_tx,
        release: Mutex::new(Some(release)),
    };
    let hub = temp.hub(starter);
    let slow = thread::Builder::new()
        .name("slow-rewind".to_owned())
        .spawn({
            let hub = Arc::clone(&hub);
            let from = from.clone();
            move || {
                drop(reach(
                    &hub,
                    &SessionId::parse((from).as_str()).expect("canonical session ID"),
                    &SessionId::parse((held).as_str()).expect("canonical session ID"),
                ))
            }
        })
        .unwrap();
    // The slow start is inside `rewind`, holding only its own session's
    // lock: no sleep, the channel says so.
    assert!(
        Deadline::after(DEADLINE).recv(&entered).is_ok(),
        "the slow start reached the starter"
    );
    // On a thread with a named deadline: a shared-lock regression would
    // block it past the deadline instead of hanging the test.
    let (done_tx, done) = mpsc::channel();
    thread::Builder::new()
        .name("rival-start".to_owned())
        .spawn({
            let hub = Arc::clone(&hub);
            let (from, other) = (from.clone(), other.clone());
            move || {
                done_tx
                    .send(reach(
                        &hub,
                        &SessionId::parse((from).as_str()).expect("canonical session ID"),
                        &SessionId::parse((other).as_str()).expect("canonical session ID"),
                    ))
                    .unwrap_or(());
            }
        })
        .unwrap();
    let stream = Deadline::after(DEADLINE)
        .recv(&done)
        .expect("the other session starts while the slow one waits");
    assert!(stream.is_ok());
    assert!(
        UnixStream::connect(temp.dir.join("run").join(&other)).is_ok(),
        "the other session's socket accepts"
    );
    drop(release_tx);
    slow.join().unwrap();
}

#[test]
fn a_rewind_in_flight_is_stopped_and_refused_when_the_store_lands() {
    // The sessions stop lands while the new session's start is held at
    // the starter: the refuse kills the started session, exactly once.
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let (entered_tx, entered) = mpsc::channel();
    let (release_tx, release) = mpsc::channel::<()>();
    let inner = FakeStarter::hang(&temp.dir);
    let starter = GateStarter {
        inner: inner.clone(),
        held: SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
        entered: entered_tx,
        release: Mutex::new(Some(release)),
    };
    let hub = temp.hub(starter);
    let finished = thread::Builder::new()
        .name("hub-test-rewind-stop".to_owned())
        .spawn({
            let hub = Arc::clone(&hub);
            let (from, next) = (from.clone(), next.clone());
            move || {
                reach(
                    &hub,
                    &SessionId::parse((from).as_str()).expect("canonical session ID"),
                    &SessionId::parse((next).as_str()).expect("canonical session ID"),
                )
            }
        })
        .unwrap();
    assert!(
        Deadline::after(DEADLINE).recv(&entered).is_ok(),
        "the rewind reaches the starter"
    );
    assert_eq!(hub.inflight_binds.load(Ordering::SeqCst), 1);
    hub.sessions_stopping.store(true, Ordering::SeqCst);
    drop(release_tx);
    let Err(refused) = finished.join().expect("the rewind answers") else {
        panic!("the rewind in flight is refused");
    };
    assert_eq!(refused, crate::connection::stopping());
    assert_eq!(hub.inflight_binds.load(Ordering::SeqCst), 0);
    assert_eq!(temp.clock.now(), temp.clock.origin());
    // The refused bind kills the session it started.
    assert_eq!(
        inner.kills(),
        [SessionId::parse((next).as_str()).expect("canonical session ID")]
    );
}

#[test]
fn a_rewind_after_the_store_is_refused_at_entry() {
    let temp = Temp::new();
    let inner = FakeStarter::hang(&temp.dir);
    let hub = temp.hub(inner.clone());
    hub.sessions_stopping.store(true, Ordering::SeqCst);
    // Admitted after the store: refused at once, the starter never run.
    let Err(refused) = reach(
        &hub,
        &SessionId::parse((id(1)).as_str()).expect("canonical session ID"),
        &SessionId::parse((id(2)).as_str()).expect("canonical session ID"),
    ) else {
        panic!("the rewind after the store is refused");
    };
    assert_eq!(refused, crate::connection::stopping());
    assert_eq!(hub.inflight_binds.load(Ordering::SeqCst), 0);
    assert!(inner.rewound().is_empty(), "the starter never ran");
    assert_eq!(temp.clock.now(), temp.clock.origin());
}

#[test]
fn a_rewind_passes_the_nested_stopping_refusal_through() {
    // The new session is logged, so the reach resumes it: the nested
    // resume admits while the test holds the resume gate, then refuses
    // once the store lands, and the refusal passes through unchanged.
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &next, &workspace, None, &[]);
    let inner = FakeStarter::hang(&temp.dir);
    let hub = temp.hub(inner.clone());
    let _gate = support::lock(&hub.resume_gate);
    let finished = thread::Builder::new()
        .name("hub-test-rewind-nested".to_owned())
        .spawn({
            let hub = Arc::clone(&hub);
            let (from, next) = (from.clone(), next.clone());
            move || {
                reach(
                    &hub,
                    &SessionId::parse((from).as_str()).expect("canonical session ID"),
                    &SessionId::parse((next).as_str()).expect("canonical session ID"),
                )
            }
        })
        .unwrap();
    // The nested resume admitted behind the reach: two binds in flight.
    crate::testkit::await_true("the nested resume admits", {
        let hub = Arc::clone(&hub);
        move || hub.inflight_binds.load(Ordering::SeqCst) == 2
    });
    hub.sessions_stopping.store(true, Ordering::SeqCst);
    drop(_gate);
    let Err(refused) = finished.join().expect("the rewind answers") else {
        panic!("the nested refusal passes through");
    };
    assert_eq!(refused, crate::connection::stopping());
    // The nested resume refused on its loop re-check, before any
    // starter call: neither resume nor rewind ran, and the base
    // wording never appears.
    assert!(inner.resumed().is_empty(), "the nested resume never binds");
    assert!(inner.rewound().is_empty(), "the reach resumed, not rewound");
    assert!(inner.kills().is_empty(), "nothing started, nothing killed");
    assert_eq!(hub.inflight_binds.load(Ordering::SeqCst), 0);
}

/// A starter that fails every `rewind` with `message` as its io error text.
struct FailRewind {
    message: String,
}

impl Starter for FailRewind {
    fn start(
        &self,
        _id: &SessionId,
        _workspace: &std::path::Path,
        _model: Option<&str>,
        _overrides: &[&str],
        _env: &[&str],
        _worktree: bool,
        _continues: Option<&SessionId>,
        _supervised: bool,
    ) -> std::io::Result<Box<dyn crate::Started>> {
        Err(std::io::Error::other("unused"))
    }

    fn resume(
        &self,
        _id: &SessionId,
        _workspace: &std::path::Path,
        _credential: Option<&str>,
    ) -> std::io::Result<Box<dyn Started>> {
        Err(std::io::Error::other("unused"))
    }

    fn rewind(
        &self,
        _id: &SessionId,
        _workspace: &std::path::Path,
        _from: &SessionId,
    ) -> std::io::Result<Box<dyn Started>> {
        Err(std::io::Error::other(self.message.clone()))
    }
}

#[test]
fn a_rewind_lookup_failure_logs_lookup_cause() {
    const DETAIL: &str = "private lookup detail";
    let temp = Temp::new();
    let hub = temp.hub(FakeStarter::hang(&temp.dir));
    let refused = reach(
        &hub,
        &SessionId::parse((id(1)).as_str()).expect("canonical session ID"),
        &SessionId::parse((id(2)).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    let log = temp.hub_log();
    assert!(log.contains("cause=lookup."), "{log}");
    assert!(!log.contains(DETAIL), "no lookup detail in the log: {log}");
}

#[test]
fn a_rewind_spawn_failure_logs_spawn_cause() {
    const DETAIL: &str = "private starter detail";
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let _held = hold_old_lock(&temp, &from);
    let hub = temp.hub(FailRewind {
        message: DETAIL.to_owned(),
    });
    let refused = reach(
        &hub,
        &SessionId::parse((from).as_str()).expect("canonical session ID"),
        &SessionId::parse((next).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    let log = temp.hub_log();
    assert!(log.contains("cause=spawn."), "{log}");
    assert!(!log.contains(DETAIL), "no starter detail in the log: {log}");
}

#[test]
fn a_failed_start_writes_a_diagnostic_without_the_detail() {
    const SECRET: &str = "the-volume-of-the-meeting-room";
    let temp = Temp::new();
    let workspace = temp.workspace();
    let hub = temp.hub(FailRewind {
        message: format!("starter blew up on {SECRET}."),
    });
    let from = id(1);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let refused = reach(
        &hub,
        &SessionId::parse((from).as_str()).expect("canonical session ID"),
        &SessionId::parse((id(2)).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    let log = temp.hub_log();
    assert!(log.contains("\"code\":\"io_failed\""), "{log}");
    assert!(log.contains("could not start."), "{log}");
    assert!(!log.contains(SECRET), "no starter text in the log: {log}");
}

/// Holds `from`'s session lock, as its running process does: the test
/// first creates the file, because `write_log` creates only
/// `events.jsonl`, then locks it and keeps the guard to the end.
fn hold_old_lock(temp: &Temp, from: &str) -> File {
    let dir = temp
        .dir
        .join("projects")
        .join("-w")
        .join("sessions")
        .join(from);
    fs::write(dir.join("session.lock"), b"").unwrap();
    let file = File::open(dir.join("session.lock")).unwrap();
    file.try_lock().unwrap();
    file
}

#[test]
fn a_start_the_new_process_refuses_is_refused_with_its_own_code() {
    let codes = [
        ErrorCode::SessionHeld,
        ErrorCode::ExtensionRequiredFailed,
        ErrorCode::McpRequiredServerFailed,
        ErrorCode::AuthenticationFailed,
        ErrorCode::ConnectionFailed,
    ];
    for code in codes {
        let temp = Temp::new();
        let workspace = temp.workspace();
        let from = id(1);
        let next = id(2);
        write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
        let _held = hold_old_lock(&temp, &from);
        let origin = temp.clock.origin();
        let starter = FakeStarter::exit_with(&temp.dir, failure(code.clone(), "msg"));
        let hub = temp.hub(starter.clone());
        let refused = reach(
            &hub,
            &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
        )
        .unwrap_err();
        assert_eq!(refused.code, code);
        assert_eq!(refused.message, "msg");
        assert_eq!(starter.rewound().len(), 1, "the start was attempted once");
        assert_eq!(temp.clock.now(), origin, "the refusal waits for nothing");
        let dir = temp
            .dir
            .join("projects")
            .join("-w")
            .join("sessions")
            .join(&from);
        let probe = File::open(dir.join("session.lock")).unwrap();
        assert!(
            probe.try_lock().is_err(),
            "the refusal neither reads nor releases the old lock"
        );
    }
}

#[test]
fn a_start_message_that_names_the_new_session_is_not_forwarded() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let _held = hold_old_lock(&temp, &from);
    let message = format!("Session `{from}` was not rewound for session `{next}`.");
    let starter = FakeStarter::exit_with(&temp.dir, failure(ErrorCode::InvalidArguments, &message));
    let hub = temp.hub(starter.clone());
    let refused = reach(
        &hub,
        &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::InvalidArguments);
    assert_eq!(refused.message, "The new session could not start.");
    assert!(
        !refused.message.contains(&next),
        "no new session id reaches the client"
    );
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let _held = hold_old_lock(&temp, &from);
    let starter = FakeStarter::exit_with(
        &temp.dir,
        failure(ErrorCode::NoModel, "No model is configured."),
    );
    let hub = temp.hub(starter.clone());
    let refused = reach(
        &hub,
        &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::NoModel);
    assert_eq!(refused.message, "No model is configured.");
}

#[test]
fn a_start_that_exits_io_failed_is_refused_with_the_fixed_sentence() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let _held = hold_old_lock(&temp, &from);
    let starter = FakeStarter::exit_with(&temp.dir, failure(ErrorCode::IoFailed, "detail text"));
    let hub = temp.hub(starter.clone());
    let refused = reach(
        &hub,
        &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    assert!(temp.hub_log().contains("cause=child_io_failed."));
}

#[test]
fn a_rewind_that_exits_without_a_report_logs_ack_cause() {
    const DETAIL: &str = "private starter detail";
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let _held = hold_old_lock(&temp, &from);
    let hub = temp.hub(FakeStarter::exit_unreported(&temp.dir));
    let refused = reach(
        &hub,
        &SessionId::parse((from).as_str()).expect("canonical session ID"),
        &SessionId::parse((next).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    let log = temp.hub_log();
    assert!(log.contains("cause=ack."), "{log}");
    assert!(!log.contains(DETAIL), "no starter detail in the log: {log}");
}

#[test]
fn a_start_that_never_binds_is_refused_io_failed() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let _held = hold_old_lock(&temp, &from);
    let hub = temp.hub(FakeStarter::hang(&temp.dir));
    let refused = reach(
        &hub,
        &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    assert!(
        temp.hub_log()
            .contains("cause=timed_out child_alive=true elapsed_ms=30000."),
        "{}",
        temp.hub_log()
    );
    assert!(
        temp.clock.now() >= temp.clock.origin() + START_DEADLINE,
        "the wait lasts the whole deadline"
    );
}

#[test]
fn an_unreachable_run_directory_is_refused_io_failed() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    let _held = hold_old_lock(&temp, &from);
    fs::write(temp.dir.join("run"), b"x").unwrap();
    let hub = temp.hub(FakeStarter::hang(&temp.dir));
    let refused = reach(
        &hub,
        &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    assert!(temp.hub_log().contains("cause=bind_failed."));
}

#[test]
fn a_refused_resume_of_the_new_session_keeps_its_code() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    write_log(&temp.dir, &from, &workspace, None, &[exited_line(&from)]);
    write_log(&temp.dir, &next, &workspace, None, &[]);
    let _held = hold_old_lock(&temp, &from);
    let origin = temp.clock.origin();
    let starter = FakeStarter::held_then_bind(&temp.dir, usize::MAX);
    let hub = temp.hub(starter.clone());
    let refused = reach(
        &hub,
        &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::SessionHeld);
    assert_eq!(refused.message, "The new session could not be resumed.");
    assert!(
        !refused.message.contains(&next) && !refused.message.contains(&from),
        "no session id reaches the client"
    );
    assert!(starter.rewound().is_empty(), "a logged session is resumed");
    assert_eq!(starter.resumed().len(), 1, "resumed once");
    assert_eq!(temp.clock.now(), origin, "the refusal waits for nothing");
}

/// One side of a client connection: the hub serves the other end.
struct Client {
    write: UnixStream,
    read: BufReader<UnixStream>,
}

impl Client {
    fn connect(hub: &Arc<Hub>) -> Self {
        let (a, b) = UnixStream::pair().unwrap();
        let hub = Arc::clone(hub);
        thread::Builder::new()
            .name("hub-conn".to_owned())
            .spawn(move || match hub.poll_accept(&a, &AtomicBool::new(false)) {
                Accept::Counted(n) => serve_counted(a, hub, n),
                Accept::Dropped => panic!("test connection stream could not be cloned"),
                Accept::Exiting => panic!("fresh test hub unexpectedly exiting"),
            })
            .unwrap();
        b.set_read_timeout(Some(DEADLINE)).unwrap();
        let reader = b.try_clone().unwrap();
        Self {
            write: b,
            read: BufReader::new(reader),
        }
    }

    fn send(&mut self, line: &Value) {
        let mut bytes = serde_json::to_vec(line).unwrap();
        bytes.push(b'\n');
        self.write.write_all(&bytes).unwrap();
        self.write.flush().unwrap();
    }

    fn next(&mut self, what: &str) -> Value {
        let mut text = String::new();
        self.read
            .read_line(&mut text)
            .unwrap_or_else(|_| panic!("never received {what}"));
        assert!(!text.is_empty(), "the hub closed before {what}");
        serde_json::from_str(&text).unwrap()
    }
}

/// Serves one old session: answers `subscribe`, writes the `rewound`
/// line naming `next`, then answers `rewind` naming `next`, then holds
/// the socket open until `release` before closing, as a session closing
/// with `rewound` does. The listener binds before the thread starts, so
/// a client routing first always finds it.
fn serve_old(
    listener: UnixListener,
    old: String,
    next: String,
    release: mpsc::Receiver<()>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("old-session".to_owned())
        .spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut read = BufReader::new(stream.try_clone().unwrap());
            let mut write = stream;
            let mut buf = String::new();
            read.read_line(&mut buf).unwrap();
            let id: Value = serde_json::from_str(&buf).unwrap();
            accept(&mut write, &id);
            buf.clear();
            read.read_line(&mut buf).unwrap();
            let rewind: Value = serde_json::from_str(&buf).unwrap();
            let id = rewind.get("id").cloned().unwrap();
            let event = rewound_line(&old, &next);
            let mut bytes = serde_json::to_vec(&event).unwrap();
            bytes.push(b'\n');
            write.write_all(&bytes).unwrap();
            write.flush().unwrap();
            let ack = json!({
                "kind": "command_accepted", "ts": 1, "schema_version": 1,
                "payload": {"command_id": id, "result": {"new_session_id": next}},
            });
            let mut bytes = serde_json::to_vec(&ack).unwrap();
            bytes.push(b'\n');
            write.write_all(&bytes).unwrap();
            write.flush().unwrap();
            // Hold the socket open: the client commands the new session
            // while this relay still waits for EOF.
            release.recv().unwrap_or(());
        })
        .unwrap()
}

fn accept(write: &mut UnixStream, command: &Value) {
    let id = command.get("id").cloned().unwrap();
    let ack = json!({
        "kind": "command_accepted", "ts": 1, "schema_version": 1,
        "payload": {"command_id": id},
    });
    let mut bytes = serde_json::to_vec(&ack).unwrap();
    bytes.push(b'\n');
    write.write_all(&bytes).unwrap();
    write.flush().unwrap();
}

fn write_session_line(write: &mut UnixStream, line: &Value) {
    let mut bytes = serde_json::to_vec(line).unwrap();
    bytes.push(b'\n');
    write.write_all(&bytes).unwrap();
    write.flush().unwrap();
}

fn read_session_command(read: &mut BufReader<UnixStream>, what: &str) -> Value {
    let mut text = String::new();
    let got = read
        .read_line(&mut text)
        .unwrap_or_else(|error| panic!("could not read {what}: {error}"));
    assert!(got > 0, "the session socket closed before {what}");
    serde_json::from_str(&text).unwrap()
}

/// Serves the child side of the real-hub opening race. `reach` first probes
/// the bound socket and closes it without a command, so skip empty probe
/// connections. The child accepts the client's summary, then the old
/// relay's transferred full subscribe, and replays one opening line. It
/// rejects the client's later full raise because the transfer already
/// established full.
fn serve_rewind_child(
    listener: UnixListener,
    child: String,
    summary_seen: mpsc::Sender<Value>,
    transfer_seen: mpsc::Sender<Value>,
    replay_written: mpsc::Sender<Value>,
    full_seen: mpsc::Sender<Value>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("rewind-child-session".to_owned())
        .spawn(move || {
            let (mut write, mut read, summary) = loop {
                let (stream, _) = listener.accept().unwrap();
                // macOS refuses a timeout on a socket whose peer has closed, as a finished probe's has.
                if stream.set_read_timeout(Some(DEADLINE)).is_err() {
                    continue;
                }
                let mut read = BufReader::new(stream.try_clone().unwrap());
                let mut text = String::new();
                let got = read.read_line(&mut text).unwrap_or(0);
                if got == 0 {
                    continue;
                }
                let summary: Value = serde_json::from_str(&text).unwrap();
                break (stream, read, summary);
            };
            summary_seen.send(summary.clone()).unwrap_or(());
            accept(&mut write, &summary);

            let transfer = read_session_command(&mut read, "the transferred full subscribe");
            transfer_seen.send(transfer.clone()).unwrap_or(());
            accept(&mut write, &transfer);
            let replay = json!({
                "kind": "reviewer_disabled", "session_id": child,
                "ts": 2, "schema_version": 1, "seq": 1, "payload": {},
            });
            write_session_line(&mut write, &replay);
            replay_written.send(replay).unwrap_or(());

            loop {
                let command = read_session_command(&mut read, "the next child command");
                match command.get("command").and_then(Value::as_str) {
                    Some("commands") => accept(&mut write, &command),
                    Some("subscribe") => {
                        full_seen.send(command.clone()).unwrap_or(());
                        let refused = json!({
                            "kind": "command_rejected", "ts": 2, "schema_version": 1,
                            "payload": {
                                "command_id": command["id"],
                                "code": "invalid_arguments",
                                "message": "This connection is already subscribed at this level.",
                            },
                        });
                        write_session_line(&mut write, &refused);
                        return;
                    }
                    other => panic!("unexpected child command: {other:?}"),
                }
            }
        })
        .unwrap()
}

#[test]
fn a_relayed_rewind_starts_and_redirects_before_the_next_command() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::with_handshake(
        &temp.dir,
        Handshake {
            accept: true,
            code: String::new(),
            message: String::new(),
        },
    );
    let hub = temp.hub(starter.clone());
    *crate::connection::lock(&hub.test_read) =
        Some(Arc::new(fakes::process_read::ProcessReadScript::default()));
    let old = id(1);
    let next = id(2);
    // The old session's log already ends `rewound`: the redirect reads it
    // once the old socket closes.
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let listener = UnixListener::bind(temp.dir.join("run").join(&old)).unwrap();
    let (release_tx, release) = mpsc::channel::<()>();
    let old_session = serve_old(listener, old.clone(), next.clone(), release);
    let mut client = Client::connect(&hub);
    assert_eq!(client.next("hub_hello")["kind"], "hub_hello");
    client.send(&json!({
        "id": "c_sub1", "session_id": old, "command": "subscribe", "args": {"level": "full"},
    }));
    let subscribed = client.next("the subscribe acknowledgement");
    assert_eq!(subscribed["kind"], "command_accepted");
    client.send(&json!({
        "id": "c_rw1", "session_id": old, "command": "rewind", "args": {},
    }));
    let event = client.next("the old session's rewound event");
    assert_eq!(event["kind"], "rewound");
    assert_eq!(event["payload"]["new_session_id"], next);
    let accepted = client.next("the rewind acknowledgement");
    assert_eq!(accepted["kind"], "command_accepted");
    assert_eq!(
        accepted["payload"]["result"]["new_session_id"], next,
        "the client learns the new session"
    );
    assert_eq!(
        starter.rewound(),
        vec![(
            SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
            PathBuf::from(workspace),
            SessionId::parse((old.clone()).as_str()).expect("canonical session ID")
        )],
        "started once, in the old workspace, for its rewind"
    );
    drop(release_tx);
    old_session.join().unwrap();
    // The old socket closed: the connection is subscribed to the new
    // session at its kept level, under a hub-minted id it never sees.
    client.send(&json!({
        "id": "c_p1", "session_id": next, "command": "prompt",
        "args": {"content": [{"type": "text", "text": "three"}]},
    }));
    let prompted = client.next("the prompt acknowledgement");
    assert_eq!(prompted["kind"], "command_accepted");
    assert_eq!(prompted["payload"]["command_id"], "c_p1");
}

#[test]
fn a_rewind_transfers_full_after_child_summary_reaches_the_session() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let old = id(1);
    let child = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &child)],
    );
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let old_listener = UnixListener::bind(temp.dir.join("run").join(&old)).unwrap();
    let child_listener = UnixListener::bind(temp.dir.join("run").join(&child)).unwrap();
    let hub = temp.hub(FakeStarter::bind_and_hold(&temp.dir));

    let (summary_seen_tx, summary_seen) = mpsc::channel();
    let (transfer_seen_tx, transfer_seen) = mpsc::channel();
    let (replay_written_tx, replay_written) = mpsc::channel();
    let (full_seen_tx, full_seen) = mpsc::channel();
    let child_session = serve_rewind_child(
        child_listener,
        child.clone(),
        summary_seen_tx,
        transfer_seen_tx,
        replay_written_tx,
        full_seen_tx,
    );
    let (release_old_tx, release_old) = mpsc::channel();
    let old_session = serve_old(old_listener, old.clone(), child.clone(), release_old);
    let mut client = Client::connect(&hub);
    assert_eq!(client.next("hub_hello")["kind"], "hub_hello");

    client.send(&json!({
        "id": "c_sub_old", "session_id": old, "command": "subscribe", "args": {"level": "full"},
    }));
    assert_eq!(
        client.next("the old full acknowledgement")["payload"]["command_id"],
        "c_sub_old"
    );
    client.send(&json!({
        "id": "c_rewind", "session_id": old, "command": "rewind", "args": {},
    }));
    assert_eq!(
        client.next("the rewind event")["payload"]["new_session_id"],
        child
    );
    assert_eq!(
        client.next("the rewind acknowledgement")["payload"]["command_id"],
        "c_rewind"
    );

    // This hook parks after the child accepts the client's summary but
    // before the hub records or forwards that acceptance. The second
    // channel lets the test inspect the kept level after the old relay's
    // transfer lands, while the hook still holds the summary acceptance.
    let (accepted_tx, accepted) = mpsc::channel();
    let (inspect_tx, inspect) = mpsc::channel();
    let (inspect_request_tx, inspect_request) = mpsc::channel();
    let (resume_tx, resume) = mpsc::channel();
    let child_for_hook = child.clone();
    *crate::connection::lock(&hub.before_accepted) = Some(Box::new(move |buf, relays| {
        let ack: Value = serde_json::from_slice(buf).unwrap();
        accepted_tx.send(ack).unwrap_or(());
        inspect_request.recv().unwrap_or(());
        let kept = crate::connection::lock(relays).subscription(&child_for_hook);
        inspect_tx.send(kept).unwrap_or(());
        resume.recv().unwrap_or(());
    }));

    client.send(&json!({
        "id": "c_sub_child_summary", "session_id": child,
        "command": "subscribe", "args": {"level": "summary"},
    }));
    let summary = Deadline::after(DEADLINE)
        .recv(&summary_seen)
        .expect("the child's socket receives the client's summary");
    assert_eq!(summary["command"], "subscribe");
    assert_eq!(summary["args"]["level"], "summary");
    let summary_ack = Deadline::after(DEADLINE)
        .recv(&accepted)
        .expect("the summary acceptance reaches the existing hub seam");
    assert_eq!(summary_ack["payload"]["command_id"], "c_sub_child_summary");

    // Closing the old socket runs the real relay-end follow path. The
    // client's summary is still parked before Relays::accepted.
    release_old_tx.send(()).unwrap();
    old_session.join().unwrap();
    let transfer = Deadline::after(DEADLINE)
        .recv(&transfer_seen)
        .expect("the child's socket receives the old full transfer");
    assert_eq!(transfer["command"], "subscribe");
    assert_eq!(transfer["args"]["level"], "full");
    assert_ne!(transfer["id"], "c_sub_old", "the hub mints the transfer id");
    assert_ne!(transfer["id"], "c_sub_child_summary");
    let replay = Deadline::after(DEADLINE)
        .recv(&replay_written)
        .expect("the child writes a replay line behind the paused relay");
    assert_eq!(replay["kind"], "reviewer_disabled");
    assert_eq!(replay["session_id"], child);

    // The old full level is now kept, but the client's summary is not.
    // Keep the hook parked until this state has been observed.
    inspect_request_tx.send(()).unwrap();
    let kept = Deadline::after(DEADLINE)
        .recv(&inspect)
        .expect("the full transfer is kept before summary acceptance");
    let kept = kept.expect("the child has a kept subscription");
    assert_eq!(kept["args"]["level"], "full");
    resume_tx.send(()).unwrap();

    let visible_summary = client.next("the client's summary acknowledgement");
    assert_eq!(visible_summary["kind"], "command_accepted");
    assert_eq!(
        visible_summary["payload"]["command_id"],
        "c_sub_child_summary"
    );
    // `summary` does not finish the staged open. The real hub now forwards
    // the transfer replay while the client still awaits its full raise.
    client.send(&json!({
        "id": "c_child_commands", "session_id": child, "command": "commands", "args": {},
    }));
    let visible_replay = client.next("the transferred opening replay");
    assert_eq!(visible_replay["kind"], "reviewer_disabled");
    assert_eq!(visible_replay["session_id"], child);
    let commands_ack = client.next("the child commands acknowledgement");
    assert_eq!(commands_ack["kind"], "command_accepted");
    assert_eq!(commands_ack["payload"]["command_id"], "c_child_commands");

    client.send(&json!({
        "id": "c_child_full", "session_id": child,
        "command": "subscribe", "args": {"level": "full"},
    }));
    let full_raise = Deadline::after(DEADLINE)
        .recv(&full_seen)
        .expect("the child receives the client's later full raise");
    assert_eq!(full_raise["id"], "c_child_full");
    assert_eq!(full_raise["args"]["level"], "full");
    let refused = client.next("the already-held full refusal");
    assert_eq!(refused["kind"], "command_rejected");
    assert_eq!(refused["payload"]["command_id"], "c_child_full");
    assert_eq!(refused["payload"]["code"], "invalid_arguments");
    assert_eq!(
        refused["payload"]["message"],
        "This connection is already subscribed at this level."
    );
    child_session.join().unwrap();
}

#[test]
fn a_command_for_the_new_session_first_still_gets_its_level() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let listener = UnixListener::bind(temp.dir.join("run").join(&old)).unwrap();
    let (release_tx, release) = mpsc::channel::<()>();
    let old_session = serve_old(listener, old.clone(), next.clone(), release);
    let mut client = Client::connect(&hub);
    assert_eq!(client.next("hub_hello")["kind"], "hub_hello");
    client.send(&json!({
        "id": "c_sub1", "session_id": old, "command": "subscribe", "args": {"level": "full"},
    }));
    assert_eq!(
        client.next("the subscribe acknowledgement")["kind"],
        "command_accepted"
    );
    client.send(&json!({
        "id": "c_rw1", "session_id": old, "command": "rewind", "args": {},
    }));
    let event = client.next("the old session's rewound event");
    assert_eq!(event["kind"], "rewound");
    assert_eq!(event["payload"]["new_session_id"], next);
    let accepted = client.next("the rewind acknowledgement");
    assert_eq!(accepted["payload"]["result"]["new_session_id"], next);
    // The interleaving: the client commands the new session while the old
    // relay still waits for EOF, so it relays unsubscribed. Any other
    // command is accepted and held open, as a session that takes it does.
    client.send(&json!({
        "id": "c_t1", "session_id": next, "command": "tools", "args": {},
    }));
    let tools = client.next("the tools acknowledgement");
    assert_eq!(tools["kind"], "command_accepted");
    assert_eq!(tools["payload"]["command_id"], "c_t1");
    // Only now does the old socket close: the redirect transfers the kept
    // level onto that relay instead of starting a second one.
    drop(release_tx);
    old_session.join().unwrap();
    // Both the tools command and the transfer's subscribe reached the new
    // session before this returns.
    assert!(
        starter.await_received(2, DEADLINE),
        "the tools command and the transfer arrive"
    );
    let sent: Vec<String> = starter
        .received()
        .into_iter()
        .filter(|line| line.contains("\"subscribe\""))
        .collect();
    assert_eq!(sent.len(), 1, "the transfer subscribes once: {sent:?}");
    let replay: Value = serde_json::from_str(&sent[0]).unwrap();
    assert_eq!(replay["args"], json!({"level": "full"}));
    assert_ne!(
        replay["id"], "c_sub1",
        "under a hub-minted id the client never sent"
    );
    // The transfer's acknowledgement never reaches the client: every
    // acknowledgement it reads names a command it sent.
    client.send(&json!({
        "id": "c_t2", "session_id": next, "command": "tools", "args": {},
    }));
    let mut seen = Vec::new();
    let acknowledged = loop {
        let line = client.next("the second tools acknowledgement");
        if line
            .get("payload")
            .and_then(|payload| payload.get("command_id"))
            == Some(&Value::String("c_t2".to_owned()))
        {
            break line;
        }
        seen.push(line);
    };
    assert_eq!(acknowledged["kind"], "command_accepted");
    assert!(
        seen.iter().all(|line| line["kind"] != "command_accepted"),
        "no other acknowledgement in between: {seen:?}"
    );
}

/// A starter that reports its second `rewind` through a channel: the
/// relay-end retry signals completion instead of the test polling the
/// recorded calls (`docs/testing.md`, "Invariants").
#[derive(Clone)]
struct SignalSecondRewind {
    inner: FakeStarter,
    signaled: Arc<AtomicBool>,
    done: Arc<Mutex<Option<mpsc::Sender<()>>>>,
}

impl SignalSecondRewind {
    fn rewound(&self) -> Vec<(SessionId, PathBuf, SessionId)> {
        self.inner.rewound()
    }
}

impl Starter for SignalSecondRewind {
    fn start(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        model: Option<&str>,
        overrides: &[&str],
        env: &[&str],
        worktree: bool,
        continues: Option<&SessionId>,
        supervised: bool,
    ) -> std::io::Result<Box<dyn crate::Started>> {
        self.inner.start(
            id, workspace, model, overrides, env, worktree, continues, supervised,
        )
    }

    fn resume(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        credential: Option<&str>,
    ) -> std::io::Result<Box<dyn Started>> {
        self.inner.resume(id, workspace, credential)
    }

    fn rewind(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        from: &SessionId,
    ) -> std::io::Result<Box<dyn crate::Started>> {
        let started = self.inner.rewind(id, workspace, from);
        if self.inner.rewound().len() == 2
            && !self.signaled.swap(true, Ordering::SeqCst)
            && let Some(done) = lock(&self.done).take()
        {
            done.send(()).unwrap_or(());
        }
        started
    }
}

#[test]
fn a_relayed_rewind_whose_start_is_refused_answers_that_code() {
    for code in [ErrorCode::SessionHeld, ErrorCode::ExtensionRequiredFailed] {
        let temp = Temp::new();
        let workspace = temp.workspace();
        let code_name: String =
            serde_json::from_value(serde_json::to_value(&code).unwrap()).unwrap();
        let (done_tx, done) = mpsc::channel();
        let starter = SignalSecondRewind {
            inner: FakeStarter::exit_with(
                &temp.dir,
                failure(code.clone(), "the new process refused."),
            ),
            signaled: Arc::new(AtomicBool::new(false)),
            done: Arc::new(Mutex::new(Some(done_tx))),
        };
        let hub = temp.hub(starter.clone());
        let old = id(1);
        let next = id(2);
        write_log(
            &temp.dir,
            &old,
            &workspace,
            None,
            &[rewound_line(&old, &next)],
        );
        support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
        let listener = UnixListener::bind(temp.dir.join("run").join(&old)).unwrap();
        let (release_tx, release) = mpsc::channel::<()>();
        let old_session = serve_old(listener, old.clone(), next.clone(), release);
        let mut client = Client::connect(&hub);
        assert_eq!(client.next("hub_hello")["kind"], "hub_hello");
        client.send(&json!({
            "id": "c_sub1", "session_id": old, "command": "subscribe", "args": {"level": "full"},
        }));
        assert_eq!(
            client.next("the subscribe acknowledgement")["kind"],
            "command_accepted"
        );
        client.send(&json!({
            "id": "c_rw1", "session_id": old, "command": "rewind", "args": {},
        }));
        let event = client.next("the old session's rewound event");
        assert_eq!(event["kind"], "rewound");
        assert_eq!(event["payload"]["new_session_id"], next);
        let rejection = client.next("the rewind rejection");
        assert_eq!(rejection["kind"], "command_rejected", "{rejection}");
        assert_eq!(rejection["payload"]["command_id"], "c_rw1", "{rejection}");
        assert_eq!(rejection["payload"]["code"], code_name, "{rejection}");
        assert!(
            !serde_json::to_string(&rejection).unwrap().contains(&next),
            "the rejection carries no new session id: {rejection}"
        );
        // `docs/invocation.md`, "What the hub speaks": the hub retries the same child id once when the old process exits.
        assert_eq!(starter.rewound().len(), 1, "the start was attempted once");
        // Before the old socket is released, a command for the new
        // session names a session with no log: it is rejected
        // `session_not_found`.
        client.send(&json!({
            "id": "c_new1", "session_id": next, "command": "tools", "args": {},
        }));
        let refused = client.next("the new session's rejection");
        assert_eq!(refused["kind"], "command_rejected", "{refused}");
        assert_eq!(refused["payload"]["command_id"], "c_new1", "{refused}");
        assert_eq!(refused["payload"]["code"], "session_not_found", "{refused}");
        // The old socket closes: the redirect retries the recorded
        // child once through the kept level, and the retry fails like the
        // initial attempt (`docs/invocation.md`, "What the hub speaks": the
        // hub retries the same child id once when the old process exits).
        // The retry runs on the relay thread after the session thread
        // ends, so its starter signal ends the wait below: the retry's
        // own transfer proves `follow` ran.
        drop(release_tx);
        old_session.join().unwrap();
        assert!(
            Deadline::after(DEADLINE).recv(&done).is_ok(),
            "the relay's follow retries the child once"
        );
        client.send(&json!({
            "id": "c_old2", "session_id": old, "command": "tools", "args": {},
        }));
        let answered = client.next("the old session's later answer");
        assert_eq!(answered["payload"]["command_id"], "c_old2", "{answered}");
        // `docs/invocation.md`, "What the hub speaks": the hub retries the same child id once when the old process exits.
        assert_eq!(
            starter.rewound().len(),
            2,
            "the relay's follow retries the child once"
        );
    }
}

#[test]
fn a_refused_rewind_keeps_the_old_sessions_kept_level_for_the_retry() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::exit_with(
        &temp.dir,
        failure(ErrorCode::SessionHeld, "the new process refused."),
    );
    let hub = temp.hub(starter.clone());
    let old = id(1);
    let next = id(2);
    let other = id(3);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    let epoch = lock(&relays).mint();
    // The connection holds a kept level for the rewound session and for
    // an untouched one: the refusal must drop neither, so the redirect
    // retries through the rewound one.
    let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
        .as_object()
        .unwrap()
        .clone();
    let other_level = json!({"id": "c_sub9", "command": "subscribe", "args": {"level": "summary"}})
        .as_object()
        .unwrap()
        .clone();
    lock(&relays).subscribed.push((old.clone(), level.clone()));
    lock(&relays)
        .subscribed
        .push((other.clone(), other_level.clone()));
    let kept: crate::relay::Kept = Arc::new(Mutex::new(vec![(
        "c_rw".to_owned(),
        json!({"id": "c_rw", "command": "rewind", "args": {}})
            .as_object()
            .unwrap()
            .clone(),
        crate::relay::CommandState::Written,
    )]));
    let (hub_session, mut session_peer) = UnixStream::pair().unwrap();
    let reader = hub_session.try_clone().unwrap();
    lock(&relays).entries.push(crate::relay::Relay {
        session: old.clone(),
        epoch,
        writer: hub_session,
        kept: Arc::clone(&kept),
        replayed: Default::default(),
        thread: None,
        retiring: None,
        target: crate::relay::RelayTarget::LiveUnreadable,
    });
    let (client_write, client_read) = UnixStream::pair().unwrap();
    client_read.set_read_timeout(Some(DEADLINE)).unwrap();
    let client_writer: Arc<Mutex<UnixStream>> = Arc::new(Mutex::new(client_write));
    let thread = crate::relay::spawn_for_test(
        old.clone(),
        epoch,
        reader,
        Arc::clone(&hub),
        Arc::clone(&client_writer),
        Arc::clone(&relays),
        kept,
    );
    // The session accepts the rewind, naming the new session: its start
    // is refused, so the relay answers the start's code instead.
    let ack = json!({
        "kind": "command_accepted", "ts": 1, "schema_version": 1,
        "payload": {"command_id": "c_rw", "result": {"new_session_id": next}},
    });
    let mut bytes = serde_json::to_vec(&ack).unwrap();
    bytes.push(b'\n');
    session_peer.write_all(&bytes).unwrap();
    session_peer.flush().unwrap();
    let mut read = BufReader::new(client_read);
    let mut text = String::new();
    read.read_line(&mut text)
        .expect("the client reads the refusal");
    assert!(!text.is_empty(), "the hub closed before the refusal");
    let rejection: Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(rejection["kind"], "command_rejected", "{rejection}");
    assert_eq!(rejection["payload"]["command_id"], "c_rw", "{rejection}");
    assert_eq!(rejection["payload"]["code"], "session_held", "{rejection}");
    // The session socket closes: the relay ends and its redirect runs.
    // The blocking join runs on a thread of its own, so the wait carries
    // the deadline.
    drop(session_peer);
    let (done_tx, done) = mpsc::channel();
    thread::spawn(move || {
        thread.join().unwrap();
        done_tx.send(()).unwrap_or(());
    });
    assert!(
        Deadline::after(DEADLINE).recv(&done).is_ok(),
        "the relay ends after its session socket closes"
    );
    // The refusal keeps the rewound session's kept level and the
    // untouched one, so the redirect retries once through the kept level:
    // both sides of the kept-level check, plus the retry.
    // `docs/invocation.md`, "What the hub speaks" (#3565): the hub retries the same child id once when the old process exits.
    assert_eq!(
        starter.rewound().len(),
        2,
        "the relay's follow retries the child once"
    );
    let held = lock(&relays);
    assert_eq!(
        held.subscription(&old),
        Some(level),
        "the refused rewind keeps the old session's level"
    );
    assert_eq!(
        held.subscription(&other),
        Some(other_level),
        "the refusal keeps every other session's level"
    );
}

/// `docs/invocation.md`, "What the hub speaks": the hub passes one connection's commands to a session in the order it read them, including commands it re-routes, and the acknowledgements come back in that order — so the re-routed acknowledgement forwards before the retiring relay's refusal.
/// `docs/invocation.md`, "What the hub speaks": a retiring relay holds its later acknowledgements back until what it re-routed is answered.
#[test]
fn a_refusal_from_a_retiring_relay_waits_for_the_acknowledgements_it_rerouted() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::exit_with(
        &temp.dir,
        failure(ErrorCode::SessionHeld, "the new process refused."),
    );
    let hub = temp.hub(starter.clone());
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    let epoch = lock(&relays).mint();
    let kept: crate::relay::Kept = Arc::new(Mutex::new(vec![
        (
            "c_earlier".to_owned(),
            json!({"id": "c_earlier", "command": "prompt", "args": {}})
                .as_object()
                .unwrap()
                .clone(),
            crate::relay::CommandState::Written,
        ),
        (
            "c_rw".to_owned(),
            json!({"id": "c_rw", "command": "rewind", "args": {}})
                .as_object()
                .unwrap()
                .clone(),
            crate::relay::CommandState::Written,
        ),
    ]));
    let order = lock(&relays).order.clone();
    order.enqueue(&old, &CommandId("c_earlier".to_owned()));
    order.enqueue(&old, &CommandId("c_rw".to_owned()));
    // The fixture stands in for the relay's writes and the earlier
    // handover's claim: both commands were written, and `c_earlier` was
    // already handed to the live relay, whose answer releases the queue.
    for id in ["c_earlier", "c_rw"] {
        order
            .transition(
                &CommandId(id.to_owned()),
                crate::relay::CommandState::Written,
            )
            .unwrap();
    }
    order
        .transition(
            &CommandId("c_earlier".to_owned()),
            crate::relay::CommandState::Rerouted,
        )
        .unwrap();
    order.mark_rerouted("c_earlier", &old, epoch);
    let (waited_tx, waited_rx) = mpsc::channel();
    *lock(&order.before_wait_rerouted) = Some(Box::new(move || {
        waited_tx.send(()).unwrap_or(());
    }));
    let (hub_session, mut session_peer) = UnixStream::pair().unwrap();
    let reader = hub_session.try_clone().unwrap();
    lock(&relays).entries.push(crate::relay::Relay {
        session: old.clone(),
        epoch,
        writer: hub_session,
        kept: Arc::clone(&kept),
        replayed: Default::default(),
        thread: None,
        retiring: Some(crate::retire::Retire::Exited),
        target: crate::relay::RelayTarget::LiveUnreadable,
    });
    // A live relay for the same session answers the re-routed command.
    // It starts after the retiring relay below has read, so the
    // retiring relay attempts its forward first.
    let live = lock(&relays).mint();
    let kept_live: crate::relay::Kept = Arc::new(Mutex::new(vec![(
        "c_earlier".to_owned(),
        json!({"id": "c_earlier", "command": "prompt", "args": {}})
            .as_object()
            .unwrap()
            .clone(),
        crate::relay::CommandState::Written,
    )]));
    let (live_session, mut live_peer) = UnixStream::pair().unwrap();
    let live_reader = live_session.try_clone().unwrap();
    lock(&relays).entries.push(crate::relay::Relay {
        session: old.clone(),
        epoch: live,
        writer: live_session,
        kept: Arc::clone(&kept_live),
        replayed: Default::default(),
        thread: None,
        retiring: None,
        target: crate::relay::RelayTarget::LiveUnreadable,
    });
    let (client_write, client_read) = UnixStream::pair().unwrap();
    client_read.set_read_timeout(Some(DEADLINE)).unwrap();
    let client_writer: Arc<Mutex<UnixStream>> = Arc::new(Mutex::new(client_write));
    let (read_tx, read_rx) = mpsc::channel();
    *lock(&hub.after_replay_filter) = Some(Box::new(move |_, _| {
        read_tx.send(()).unwrap_or(());
    }));
    // The first acknowledgement through the ordered forward is the
    // re-routed one: a bypassed wait would forward the rejection first.
    let (first_tx, first_rx) = mpsc::channel();
    *lock(&hub.before_forward) = Some(Box::new(move |line, _| {
        first_tx
            .send(
                crate::relay::acknowledgement_and_seq(line)
                    .0
                    .is_some_and(|ack| ack.id == "c_earlier"),
            )
            .unwrap_or(());
    }));
    let retiring_thread = crate::relay::spawn_for_test(
        old.clone(),
        epoch,
        reader,
        Arc::clone(&hub),
        Arc::clone(&client_writer),
        Arc::clone(&relays),
        kept,
    );
    let ack = json!({
        "kind": "command_accepted", "ts": 1, "schema_version": 1,
        "payload": {"command_id": "c_rw", "result": {"new_session_id": next}},
    });
    let mut bytes = serde_json::to_vec(&ack).unwrap();
    bytes.push(b'\n');
    session_peer.write_all(&bytes).unwrap();
    session_peer.flush().unwrap();
    assert!(
        Deadline::after(DEADLINE).recv(&read_rx).is_ok(),
        "the relay read the rewind acknowledgement"
    );
    // The live relay starts now, past the retiring relay's first read,
    // and parks before its own first read, holding no lock. The park
    // holds the order hook's lock until released, so it arms only here,
    // once the retiring relay is past its own first read.
    let (parked_tx, parked_rx) = mpsc::channel();
    let (release_tx, release) = mpsc::channel::<()>();
    *lock(&order.before_read) = Some(Box::new(move || {
        parked_tx.send(()).unwrap_or(());
        release.recv().unwrap_or(());
    }));
    let live_thread = crate::relay::spawn_for_test(
        old.clone(),
        live,
        live_reader,
        Arc::clone(&hub),
        Arc::clone(&client_writer),
        Arc::clone(&relays),
        kept_live,
    );
    assert!(
        Deadline::after(DEADLINE).recv(&parked_rx).is_ok(),
        "the live relay parks before its first read"
    );
    // Buffer the re-routed answer where the parked live relay will
    // read it: it cannot move before the test releases it.
    let earlier = json!({
        "kind": "command_accepted", "ts": 1, "schema_version": 1,
        "payload": {"command_id": "c_earlier"},
    });
    let mut bytes = serde_json::to_vec(&earlier).unwrap();
    bytes.push(b'\n');
    live_peer.write_all(&bytes).unwrap();
    live_peer.flush().unwrap();
    // Hold the live relay until the retiring relay's refusal reaches
    // the hub log, the last step before its forward attempt, so the
    // attempt comes while the handover is still unanswered. Both orders
    // below then prove the wait held: a bypassed wait forwards the
    // rejection first and fails.
    let refused = Deadline::after(DEADLINE);
    let logged = format!("Session {next} could not start");
    while !temp.hub_log().contains(&logged) {
        assert!(
            !refused.left().is_zero(),
            "the retiring relay to refuse the start"
        );
        std::thread::yield_now();
    }
    // The retiring relay has reached its ordering wait while the
    // earlier acknowledgement is still parked: only then release it,
    // so the losing order (the rejection first) cannot slip through.
    assert!(
        Deadline::after(DEADLINE).recv(&waited_rx).is_ok(),
        "the retiring relay reaches its ordering wait"
    );
    release_tx.send(()).unwrap_or(());
    assert!(
        Deadline::after(DEADLINE)
            .recv(&first_rx)
            .expect("the first acknowledgement forwards"),
        "the re-routed acknowledgement forwards first"
    );
    let mut read = BufReader::new(client_read);
    let mut text = String::new();
    read.read_line(&mut text).unwrap();
    let first: Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(first["payload"]["command_id"], "c_earlier", "{first}");
    text.clear();
    read.read_line(&mut text).unwrap();
    let rejection: Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(rejection["kind"], "command_rejected", "{rejection}");
    assert_eq!(rejection["payload"]["command_id"], "c_rw", "{rejection}");
    assert_eq!(rejection["payload"]["code"], "session_held", "{rejection}");
    assert!(
        !serde_json::to_string(&rejection).unwrap().contains(&next),
        "the rejection carries no new session id: {rejection}"
    );
    drop(session_peer);
    drop(live_peer);
    retiring_thread.join().unwrap();
    live_thread.join().unwrap();
}

#[test]
fn follow_leaves_a_relay_already_holding_the_level_alone() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
        .as_object()
        .unwrap()
        .clone();
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    {
        let mut held = lock(&relays);
        held.subscribed.push((old.clone(), level.clone()));
        held.subscribed.push((next.clone(), level.clone()));
        let (writer, _) = UnixStream::pair().unwrap();
        let epoch = held.mint();
        held.entries.push(crate::relay::Relay {
            session: next.clone(),
            epoch,
            writer,
            kept: crate::relay::Kept::default(),
            replayed: crate::relay::Replayed::default(),
            thread: None,
            retiring: None,
            target: crate::relay::RelayTarget::LiveUnreadable,
        });
    }
    let (write, _) = UnixStream::pair().unwrap();
    follow(&hub, &Arc::new(Mutex::new(write)), &relays, &old);
    let held = lock(&relays);
    assert!(starter.rewound().is_empty(), "no second start");
    assert!(starter.resumed().is_empty(), "no resume either");
    assert_eq!(held.entries.len(), 1, "no second relay");
    assert!(
        lock(&held.entries.first().unwrap().replayed).is_empty(),
        "nothing written to the relay"
    );
    assert_eq!(held.subscription(&next), Some(level), "the level stands");
}

#[test]
fn follow_ignores_a_log_that_continues_nowhere() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let old = id(1);
    write_log(&temp.dir, &old, &workspace, None, &[exited_line(&old)]);
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    lock(&relays).subscribed.push((
        old.clone(),
        json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
            .as_object()
            .unwrap()
            .clone(),
    ));
    let (write, _) = UnixStream::pair().unwrap();
    follow(&hub, &Arc::new(Mutex::new(write)), &relays, &old);
    assert!(starter.rewound().is_empty(), "an exit starts nothing");
    assert!(starter.resumed().is_empty(), "an exit resumes nothing");
}

#[test]
fn follow_without_a_kept_level_starts_the_child_but_attaches_nothing() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    let (write, _) = UnixStream::pair().unwrap();
    follow(&hub, &Arc::new(Mutex::new(write)), &relays, &old);
    // The retry is not conditional on the level: the child starts, but no
    // relay is published without one to attach.
    // `docs/invocation.md`, "What the hub speaks": the hub retries the same child id once when the old process exits.
    assert_eq!(starter.rewound().len(), 1, "the child still starts");
    assert!(starter.resumed().is_empty(), "a continued log starts");
    assert!(
        lock(&relays).entries.is_empty(),
        "nothing to attach without a level"
    );
}

#[test]
fn follow_transfers_the_kept_level_onto_an_unsubscribed_relay() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    // The new session's socket, bound before the test: the transfer
    // writes to the relay's connection, never the starter.
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let listener = UnixListener::bind(temp.dir.join("run").join(&next)).unwrap();
    let (heard_tx, heard) = mpsc::channel();
    thread::Builder::new()
        .name("next-session".to_owned())
        .spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(DEADLINE)).unwrap();
            let mut read = BufReader::new(stream);
            let mut line = String::new();
            let got = read.read_line(&mut line).unwrap_or(0);
            heard_tx.send((got, line)).unwrap_or(());
        })
        .unwrap();
    let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
        .as_object()
        .unwrap()
        .clone();
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    {
        let mut held = lock(&relays);
        held.subscribed.push((old.clone(), level.clone()));
        // The interleaving: the client commanded the new session while the
        // old relay still waited for EOF, so this relay is unsubscribed.
        let writer = UnixStream::connect(temp.dir.join("run").join(&next)).unwrap();
        let epoch = held.mint();
        held.entries.push(crate::relay::Relay {
            session: next.clone(),
            epoch,
            writer,
            kept: crate::relay::Kept::default(),
            replayed: crate::relay::Replayed::default(),
            thread: None,
            retiring: None,
            target: crate::relay::RelayTarget::LiveUnreadable,
        });
    }
    let (write, _) = UnixStream::pair().unwrap();
    follow(&hub, &Arc::new(Mutex::new(write)), &relays, &old);
    let held = lock(&relays);
    assert_eq!(held.entries.len(), 1, "no second relay");
    assert_eq!(
        held.subscription(&next),
        Some(level.clone()),
        "the level is kept for the new session"
    );
    assert!(
        starter.rewound().is_empty(),
        "no start for a running session"
    );
    let (got, line) = Deadline::after(DEADLINE)
        .recv(&heard)
        .expect("the transfer sends the level");
    assert!(got > 0, "the relay's connection carries it");
    let sent: Value = serde_json::from_str(line.trim_end()).unwrap();
    assert_eq!(sent["command"], "subscribe");
    assert_eq!(sent["args"], json!({"level": "full"}));
    let minted = sent["id"].as_str().unwrap().to_owned();
    assert_ne!(minted, "c_sub1", "under a hub-minted id");
    assert_eq!(
        lock(&held.entries.first().unwrap().replayed).clone(),
        vec![minted],
        "the relay thread drops its acknowledgement"
    );
}

/// A pre-bound session socket for the open race: counts the connections
/// it accepted, answers every command `command_accepted`, records every
/// line per connection, in accept order, and tells `heard` after every
/// line. Stays bound until `close`: closing it earlier would read as EOF
/// on the relay threads.
struct OpenSession {
    socket: PathBuf,
    accepts: Arc<Mutex<usize>>,
    accepted: Mutex<Option<mpsc::Receiver<()>>>,
    received: Arc<Mutex<Vec<Vec<String>>>>,
    heard: Mutex<Option<mpsc::Receiver<()>>>,
    closed: Arc<Mutex<bool>>,
    accept: Mutex<Option<thread::JoinHandle<()>>>,
}

impl OpenSession {
    fn bind(home: &std::path::Path, id: &str) -> Self {
        support::private_fs::create_private_dir(&home.join("run")).unwrap();
        let socket = home.join("run").join(id);
        let accepts = Arc::new(Mutex::new(0));
        let (accepted_tx, accepted) = mpsc::channel();
        let received = Arc::new(Mutex::new(Vec::new()));
        let (heard_tx, heard) = mpsc::channel();
        let closed = Arc::new(Mutex::new(false));
        let listener = UnixListener::bind(&socket).unwrap();
        let accept = {
            let accepts = Arc::clone(&accepts);
            let received = Arc::clone(&received);
            let closed = Arc::clone(&closed);
            thread::Builder::new()
                .name("open-session".to_owned())
                .spawn(move || {
                    let mut index = 0;
                    while let Ok((stream, _)) = listener.accept() {
                        if *lock(&closed) {
                            return;
                        }
                        *lock(&accepts) += 1;
                        accepted_tx.send(()).unwrap_or(());
                        lock(&received).push(Vec::new());
                        let received = Arc::clone(&received);
                        let heard = heard_tx.clone();
                        thread::Builder::new()
                            .name("open-session-conn".to_owned())
                            .spawn(move || serve_open(stream, index, &received, heard))
                            .unwrap();
                        index += 1;
                    }
                })
                .unwrap()
        };
        Self {
            socket,
            accepts,
            accepted: Mutex::new(Some(accepted)),
            received,
            heard: Mutex::new(Some(heard)),
            closed,
            accept: Mutex::new(Some(accept)),
        }
    }

    fn accepts(&self) -> usize {
        *lock(&self.accepts)
    }

    /// Waits until the session has accepted `count` connections in total,
    /// so the accept loop lagging behind the openers cannot hide one.
    /// One deadline bounds the whole wait: a worker collects the accepts
    /// while the test takes its result once.
    #[track_caller]
    fn await_accepts(&self, count: usize, what: &str) {
        let accepted = lock(&self.accepted).take().expect("one wait per session");
        let (done_tx, done) = mpsc::channel();
        thread::Builder::new()
            .name("open-session-accept-wait".to_owned())
            .spawn(move || {
                let mut missing = count;
                while missing > 0 {
                    if accepted.recv().is_err() {
                        break;
                    }
                    missing -= 1;
                }
                done_tx.send(missing).unwrap_or(());
            })
            .expect("the waiter spawns");
        assert_eq!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv(&done)
                .unwrap_or(count),
            0,
            "{what} reached the session"
        );
    }

    /// Waits until the session has received `count` lines in total, so a
    /// serve thread lagging behind the openers cannot hide one. One
    /// deadline bounds the whole wait: a worker collects the lines while
    /// the test takes its result once.
    #[track_caller]
    fn await_lines(&self, count: usize, what: &str) {
        let heard = lock(&self.heard).take().expect("one wait per session");
        let (done_tx, done) = mpsc::channel();
        thread::Builder::new()
            .name("open-session-wait".to_owned())
            .spawn(move || {
                let mut missing = count;
                while missing > 0 {
                    if heard.recv().is_err() {
                        break;
                    }
                    missing -= 1;
                }
                done_tx.send(missing).unwrap_or(());
            })
            .expect("the waiter spawns");
        assert_eq!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv(&done)
                .unwrap_or(count),
            0,
            "{what} reached the session"
        );
    }

    /// Stops accepting: the probe connection wakes the accept loop, which
    /// sees the flag before counting it. Served connections stay open.
    fn close(&self) {
        *lock(&self.closed) = true;
        drop(UnixStream::connect(&self.socket));
        if let Some(accept) = lock(&self.accept).take() {
            accept.join().unwrap_or(());
        }
    }
}

/// Serves one open-race connection: records every line, answers each
/// `command_accepted` under its own id, tells `heard` after every line,
/// and holds the socket open.
fn serve_open(
    stream: UnixStream,
    index: usize,
    received: &Arc<Mutex<Vec<Vec<String>>>>,
    heard: mpsc::Sender<()>,
) {
    let mut write = stream.try_clone().unwrap();
    let mut read = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match read.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                lock(received)[index].push(line.clone());
                heard.send(()).unwrap_or(());
                let id = serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|line| line.get("id").cloned())
                    .unwrap_or(Value::Null);
                let ack = json!({
                    "kind": "command_accepted", "ts": 1, "schema_version": 1,
                    "payload": {"command_id": id},
                });
                let mut bytes = serde_json::to_vec(&ack).unwrap();
                bytes.push(b'\n');
                if write
                    .write_all(&bytes)
                    .and_then(|()| write.flush())
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

/// The race setup both open tests share: the connection holds the level
/// on the old session, and returns the client's read end with its writer
/// and relays. The read end stays open in the test scope: every relay
/// thread forwards onto the writer, and a closed reader would fail those
/// forwards and drain the entries under test.
fn open_race(
    level: &Map<String, Value>,
    old: &str,
) -> (
    UnixStream,
    Arc<Mutex<UnixStream>>,
    Arc<Mutex<crate::relay::Relays>>,
) {
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    lock(&relays)
        .subscribed
        .push((old.to_owned(), level.clone()));
    let (write, read) = UnixStream::pair().unwrap();
    (read, Arc::new(Mutex::new(write)), relays)
}

/// Arms the one-shot open pause on `hub`: the opener reaching it signals
/// `paused` and waits for `release` before connecting.
fn arm_before_open(hub: &Arc<Hub>) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (paused_tx, paused) = mpsc::channel();
    let (release_tx, release) = mpsc::channel::<()>();
    *lock(&hub.before_open) = Some(Box::new(move || {
        paused_tx.send(()).unwrap_or(());
        release.recv().unwrap_or(());
    }));
    (paused, release_tx)
}

/// Spawns `job` on a worker and reports when it returns.
fn spawn_opener(job: impl FnOnce() + Send + 'static, name: &str) -> mpsc::Receiver<()> {
    let (done_tx, done) = mpsc::channel();
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            job();
            done_tx.send(()).unwrap_or(());
        })
        .unwrap();
    done
}

/// Parks the first opener in the open hook, then confirms the second
/// failed `try_lock` while the first still holds the gate. Releasing the
/// first lets both finish: the two opener orders share this choreography.
/// Without the gate the second never signals contention, and the test
/// fails after releasing both open hooks. When the waiter is the redirect
/// it pauses in the hook once the gate frees it; when it is the command it
/// takes the existing relay outright.
#[track_caller]
fn race_openers(
    hub: &Arc<Hub>,
    relays: &Arc<Mutex<crate::relay::Relays>>,
    first: impl FnOnce() + Send + 'static,
    second: impl FnOnce() + Send + 'static,
    second_is_follow: bool,
) {
    let (paused_first, release_first) = arm_before_open(hub);
    let done_first = spawn_opener(first, "race-first");
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&paused_first)
            .is_ok(),
        "the first opener parked after its opening"
    );
    // Arm the blocked-gate seam now: the first opener already holds the
    // gate, so only the contender's failed `try_lock` signals.
    let (blocked_tx, blocked) = mpsc::channel();
    lock(relays).blocked_gate = Some(Box::new(move || {
        blocked_tx.send(()).unwrap_or(());
    }));
    let (paused_second, release_second) = arm_before_open(hub);
    let done_second = spawn_opener(second, "race-second");
    // A failed try_lock proves the second opener reached the blocking
    // point while the first holds the gate. If it did not, release both
    // hooks before failing so neither worker is stranded.
    if Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&blocked)
        .is_err()
    {
        drop(release_first);
        drop(release_second);
        assert!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv(&done_first)
                .is_ok(),
            "the first opener finished"
        );
        assert!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv(&done_second)
                .is_ok(),
            "the second opener finished"
        );
        panic!("the second opener did not block on the gate");
    }
    drop(release_first);
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&done_first)
            .is_ok(),
        "the first opener finished"
    );
    if second_is_follow {
        assert!(
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
                .recv(&paused_second)
                .is_ok(),
            "the waiter parked after the first published"
        );
        drop(release_second);
    }
    assert!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&done_second)
            .is_ok(),
        "the second opener finished"
    );
}

/// The client command for `next` as a worker job: a `tools` command, so
/// the kept level can only come from the redirect's transfer.
fn route_job(
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<crate::relay::Relays>>,
    next: &str,
) -> impl FnOnce() + Send + 'static {
    let hub = Arc::clone(hub);
    let writer = Arc::clone(writer);
    let relays = Arc::clone(relays);
    let next = next.to_owned();
    move || {
        let stripped = json!({"id": "c_cmd", "command": "tools", "args": {}})
            .as_object()
            .unwrap()
            .clone();
        crate::relay::route(
            &CommandId("c_cmd".to_owned()),
            &next,
            stripped,
            &hub,
            &writer,
            &relays,
            None,
            false,
            None,
        );
    }
}

/// The redirect from `old` as a worker job.
fn follow_job(
    hub: &Arc<Hub>,
    writer: &Arc<Mutex<UnixStream>>,
    relays: &Arc<Mutex<crate::relay::Relays>>,
    old: &str,
) -> impl FnOnce() + Send + 'static {
    let hub = Arc::clone(hub);
    let writer = Arc::clone(writer);
    let relays = Arc::clone(relays);
    let old = old.to_owned();
    move || follow(&hub, &writer, &relays, &old)
}

/// Asserts the race published exactly one live relay for `next`: one
/// entry, one accept, the kept level, and both lines on the one
/// connection — the client's command once, and the transfer's subscribe.
#[track_caller]
fn assert_single_relay(
    relays: &Arc<Mutex<crate::relay::Relays>>,
    session: &OpenSession,
    next: &str,
    level: &Map<String, Value>,
) {
    let held = lock(relays);
    let live = held
        .entries
        .iter()
        .filter(|entry| entry.session == next && entry.retiring.is_none())
        .count();
    assert_eq!(live, 1, "one relay for the session, not one per opener");
    assert_eq!(held.entries.len(), 1, "nothing else published");
    // The accept loop can lag behind the openers: the wait holds until
    // the connection it counted arrived.
    session.await_accepts(1, "the session's connection");
    assert_eq!(session.accepts(), 1, "the session saw one connection");
    assert_eq!(
        held.subscription(next),
        Some(level.clone()),
        "the kept level reached the relay"
    );
    drop(held);
    // A serve thread lagging behind the openers cannot hide a line: the
    // wait holds until both arrived.
    session.await_lines(2, "the command and the transfer");
    let received = lock(&session.received);
    assert_eq!(received.len(), 1, "one connection carried every line");
    assert!(
        received[0].iter().any(|line| line.contains("\"c_cmd\"")),
        "the client command reached it: {:?}",
        received[0]
    );
    assert!(
        received[0]
            .iter()
            .any(|line| line.contains("\"subscribe\"")),
        "the transfer's subscribe reached it: {:?}",
        received[0]
    );
    let commands = received
        .iter()
        .flatten()
        .filter(|line| line.contains("\"c_cmd\""))
        .count();
    assert_eq!(commands, 1, "the client command reached the session once");
}

#[test]
fn route_paused_in_before_open_shares_one_relay_with_follow() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let hub = temp.hub(FakeStarter::bind_and_hold(&temp.dir));
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    let session = OpenSession::bind(&temp.dir, &next);
    let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
        .as_object()
        .unwrap()
        .clone();
    let (_read, writer, relays) = open_race(&level, &old);
    // The client command parks first; the redirect parks in the re-armed
    // hook once it too is about to open, still having published nothing.
    race_openers(
        &hub,
        &relays,
        route_job(&hub, &writer, &relays, &next),
        follow_job(&hub, &writer, &relays, &old),
        true,
    );
    assert_single_relay(&relays, &session, &next, &level);
    session.close();
}

#[test]
fn follow_paused_in_before_open_shares_one_relay_with_route() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let hub = temp.hub(FakeStarter::bind_and_hold(&temp.dir));
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[rewound_line(&old, &next)],
    );
    let session = OpenSession::bind(&temp.dir, &next);
    let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
        .as_object()
        .unwrap()
        .clone();
    let (_read, writer, relays) = open_race(&level, &old);
    // The redirect parks first; the client command parks in the re-armed
    // hook once it too is about to open, still having published nothing.
    race_openers(
        &hub,
        &relays,
        follow_job(&hub, &writer, &relays, &old),
        route_job(&hub, &writer, &relays, &next),
        false,
    );
    assert_single_relay(&relays, &session, &next, &level);
    session.close();
}

/// A workspace move's hub plumbing: `continued_in` reads a `moved` last
/// line, an accepted kept `change_workspace` starts the child through the
/// same reach a rewind uses, and the redirect follows the recorded child.
/// `reach` itself never reads the last line's kind: the child starts in
/// the old session's workspace, and the child process moves to the
/// target. The `moved.seq` is below the envelope's, as `rewound`'s is.
fn moved_line(old: &str, next: &str, workspace: &str) -> Value {
    json!({
        "kind": "moved", "session_id": old, "ts": 2, "schema_version": 1, "seq": 5,
        "payload": {"new_session_id": next, "seq": 3, "workspace": workspace},
    })
}

#[test]
fn continued_names_a_moved_session() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let old = id(1);
    let next = id(2);
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[moved_line(&old, &next, &target.to_string_lossy())],
    );
    assert_eq!(
        continued(
            &temp.dir,
            &SessionId::parse((old).as_str()).expect("canonical session ID")
        ),
        Some(SessionId::parse((next).as_str()).expect("canonical session ID"))
    );
}

#[test]
fn continued_ignores_a_malformed_moved_line() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    for (name, payload) in [
        ("no child", json!({"seq": 3, "workspace": "/target"})),
        (
            "numeric child",
            json!({"new_session_id": 7, "seq": 3, "workspace": "/target"}),
        ),
        (
            "unminted child",
            json!({"new_session_id": "nope", "seq": 3, "workspace": "/target"}),
        ),
        (
            "no point",
            json!({"new_session_id": id(2), "workspace": "/target"}),
        ),
        ("no workspace", json!({"new_session_id": id(2), "seq": 3})),
    ] {
        let old = id(1);
        write_log(
            &temp.dir,
            &old,
            &workspace,
            None,
            &[json!({
                "kind": "moved", "session_id": old, "ts": 2, "schema_version": 1, "seq": 5,
                "payload": payload,
            })],
        );
        assert_eq!(
            continued(
                &temp.dir,
                &SessionId::parse((old.clone()).as_str()).expect("canonical session ID")
            ),
            None,
            "{name} starts nothing"
        );
    }
}

#[test]
fn a_moved_child_starts_in_the_source_workspace() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let from = id(1);
    let next = id(2);
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    write_log(
        &temp.dir,
        &from,
        &workspace,
        None,
        &[moved_line(&from, &next, &target.to_string_lossy())],
    );
    assert!(
        reach(
            &hub,
            &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID")
        )
        .is_ok()
    );
    assert_eq!(
        starter.rewound(),
        vec![(
            SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
            PathBuf::from(workspace),
            SessionId::parse((from).as_str()).expect("canonical session ID")
        )],
        "started once, in the old session's workspace, for its move"
    );
    assert!(
        UnixStream::connect(temp.dir.join("run").join(&next)).is_ok(),
        "the new session's socket accepts"
    );
}

#[test]
fn reach_without_a_logged_source_is_io_failed() {
    let temp = Temp::new();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let refused = reach(
        &hub,
        &SessionId::parse((id(1)).as_str()).expect("canonical session ID"),
        &SessionId::parse((id(2)).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    assert!(
        starter.rewound().is_empty(),
        "no start without a source workspace"
    );
}

#[test]
fn two_starts_of_one_moved_child_start_once() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let from = id(1);
    let next = id(2);
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    write_log(
        &temp.dir,
        &from,
        &workspace,
        None,
        &[moved_line(&from, &next, &target.to_string_lossy())],
    );
    let other = thread::Builder::new()
        .name("second-start".to_owned())
        .spawn({
            let hub = Arc::clone(&hub);
            let (from, next) = (from.clone(), next.clone());
            move || {
                reach(
                    &hub,
                    &SessionId::parse((from).as_str()).expect("canonical session ID"),
                    &SessionId::parse((next).as_str()).expect("canonical session ID"),
                )
            }
        })
        .unwrap();
    assert!(
        reach(
            &hub,
            &SessionId::parse((from).as_str()).expect("canonical session ID"),
            &SessionId::parse((next).as_str()).expect("canonical session ID")
        )
        .is_ok()
    );
    assert!(other.join().unwrap().is_ok());
    assert_eq!(starter.rewound().len(), 1, "one starter call");
}

#[test]
fn a_moved_start_resumes_a_next_session_with_a_log() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let from = id(1);
    let next = id(2);
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    write_log(
        &temp.dir,
        &from,
        &workspace,
        None,
        &[moved_line(&from, &next, &target.to_string_lossy())],
    );
    write_log(&temp.dir, &next, &workspace, None, &[exited_line(&next)]);
    assert!(
        reach(
            &hub,
            &SessionId::parse((from).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID")
        )
        .is_ok()
    );
    assert!(starter.rewound().is_empty(), "a logged session is resumed");
    assert_eq!(
        starter.resumed(),
        vec![(
            SessionId::parse((next).as_str()).expect("canonical session ID"),
            PathBuf::from(workspace)
        )],
        "resumed in the workspace its own log recorded"
    );
}

#[test]
fn a_moved_start_the_new_process_refuses_is_refused_with_its_own_code() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    write_log(
        &temp.dir,
        &from,
        &workspace,
        None,
        &[moved_line(&from, &next, &target.to_string_lossy())],
    );
    let _held = hold_old_lock(&temp, &from);
    let starter = FakeStarter::exit_with(
        &temp.dir,
        failure(
            ErrorCode::ExtensionRequiredFailed,
            "the new process refused.",
        ),
    );
    let hub = temp.hub(starter.clone());
    let refused = reach(
        &hub,
        &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::ExtensionRequiredFailed);
    assert_eq!(refused.message, "the new process refused.");
    assert_eq!(starter.rewound().len(), 1, "the start was attempted once");
}

#[test]
fn a_moved_start_that_never_binds_is_refused_io_failed() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let from = id(1);
    let next = id(2);
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    write_log(
        &temp.dir,
        &from,
        &workspace,
        None,
        &[moved_line(&from, &next, &target.to_string_lossy())],
    );
    let _held = hold_old_lock(&temp, &from);
    let hub = temp.hub(FakeStarter::hang(&temp.dir));
    let refused = reach(
        &hub,
        &SessionId::parse((from.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::IoFailed);
    assert_eq!(refused.message, "The new session could not start.");
    assert!(
        temp.clock.now() >= temp.clock.origin() + START_DEADLINE,
        "the wait lasts the whole deadline"
    );
}

/// Serves one old session ending moved: answers `subscribe`, writes the
/// `moved` line naming `next`, then answers `change_workspace` naming
/// `next`, then holds the socket open until `release` before closing, as
/// a session closing with `moved` does.
fn serve_old_moved(
    listener: UnixListener,
    old: String,
    next: String,
    workspace: String,
    release: mpsc::Receiver<()>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("old-session".to_owned())
        .spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut read = BufReader::new(stream.try_clone().unwrap());
            let mut write = stream;
            let mut buf = String::new();
            read.read_line(&mut buf).unwrap();
            let id: Value = serde_json::from_str(&buf).unwrap();
            accept(&mut write, &id);
            buf.clear();
            read.read_line(&mut buf).unwrap();
            let moving: Value = serde_json::from_str(&buf).unwrap();
            let id = moving.get("id").cloned().unwrap();
            let event = moved_line(&old, &next, &workspace);
            let mut bytes = serde_json::to_vec(&event).unwrap();
            bytes.push(b'\n');
            write.write_all(&bytes).unwrap();
            write.flush().unwrap();
            let ack = json!({
                "kind": "command_accepted", "ts": 1, "schema_version": 1,
                "payload": {"command_id": id, "result": {"new_session_id": next}},
            });
            let mut bytes = serde_json::to_vec(&ack).unwrap();
            bytes.push(b'\n');
            write.write_all(&bytes).unwrap();
            write.flush().unwrap();
            // Hold the socket open: the client commands the new session
            // while this relay still waits for EOF.
            release.recv().unwrap_or(());
        })
        .unwrap()
}

#[test]
fn a_relayed_change_workspace_starts_and_redirects_before_the_next_command() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    let starter = FakeStarter::with_handshake(
        &temp.dir,
        Handshake {
            accept: true,
            code: String::new(),
            message: String::new(),
        },
    );
    let hub = temp.hub(starter.clone());
    *crate::connection::lock(&hub.test_read) =
        Some(Arc::new(fakes::process_read::ProcessReadScript::default()));
    let old = id(1);
    let next = id(2);
    // The old session's log already ends `moved`: the redirect reads it
    // once the old socket closes.
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[moved_line(&old, &next, &target.to_string_lossy())],
    );
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let listener = UnixListener::bind(temp.dir.join("run").join(&old)).unwrap();
    let (release_tx, release) = mpsc::channel::<()>();
    let old_session = serve_old_moved(
        listener,
        old.clone(),
        next.clone(),
        target.to_string_lossy().into_owned(),
        release,
    );
    let mut client = Client::connect(&hub);
    assert_eq!(client.next("hub_hello")["kind"], "hub_hello");
    client.send(&json!({
        "id": "c_sub1", "session_id": old, "command": "subscribe", "args": {"level": "full"},
    }));
    let subscribed = client.next("the subscribe acknowledgement");
    assert_eq!(subscribed["kind"], "command_accepted");
    client.send(&json!({
        "id": "c_mv1", "session_id": old, "command": "change_workspace", "args": {"path": "elsewhere"},
    }));
    let event = client.next("the old session's moved event");
    assert_eq!(event["kind"], "moved");
    assert_eq!(event["payload"]["new_session_id"], next);
    let accepted = client.next("the move acknowledgement");
    assert_eq!(accepted["kind"], "command_accepted");
    assert_eq!(
        accepted["payload"]["result"]["new_session_id"], next,
        "the client learns the new session"
    );
    assert_eq!(
        starter.rewound(),
        vec![(
            SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
            PathBuf::from(workspace),
            SessionId::parse((old.clone()).as_str()).expect("canonical session ID")
        )],
        "started once, in the old workspace, for its move"
    );
    drop(release_tx);
    old_session.join().unwrap();
    // The old socket closed: the connection is subscribed to the new
    // session at its kept level, under a hub-minted id it never sees.
    client.send(&json!({
        "id": "c_p1", "session_id": next, "command": "prompt",
        "args": {"content": [{"type": "text", "text": "three"}]},
    }));
    let prompted = client.next("the prompt acknowledgement");
    assert_eq!(prompted["kind"], "command_accepted");
    assert_eq!(prompted["payload"]["command_id"], "c_p1");
}

#[test]
fn a_relayed_change_workspace_names_the_accepted_child_despite_a_mismatched_log_line() {
    // The relay trusts the correlated acknowledgement, not the old log:
    // the log's `moved` names another session, and the accepted result
    // names the child to start.
    let temp = Temp::new();
    let workspace = temp.workspace();
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let old = id(1);
    let logged = id(9);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[moved_line(&old, &logged, &target.to_string_lossy())],
    );
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let listener = UnixListener::bind(temp.dir.join("run").join(&old)).unwrap();
    let (release_tx, release) = mpsc::channel::<()>();
    let old_session = serve_old_moved(
        listener,
        old.clone(),
        next.clone(),
        target.to_string_lossy().into_owned(),
        release,
    );
    let mut client = Client::connect(&hub);
    assert_eq!(client.next("hub_hello")["kind"], "hub_hello");
    client.send(&json!({
        "id": "c_sub1", "session_id": old, "command": "subscribe", "args": {"level": "full"},
    }));
    assert_eq!(
        client.next("the subscribe acknowledgement")["kind"],
        "command_accepted"
    );
    client.send(&json!({
        "id": "c_mv1", "session_id": old, "command": "change_workspace", "args": {"path": "elsewhere"},
    }));
    assert_eq!(
        client.next("the old session's moved event")["kind"],
        "moved"
    );
    assert_eq!(
        client.next("the move acknowledgement")["payload"]["result"]["new_session_id"],
        next
    );
    assert_eq!(
        starter.rewound(),
        vec![(
            SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
            PathBuf::from(workspace),
            SessionId::parse((old.clone()).as_str()).expect("canonical session ID")
        )],
        "the accepted child starts, not the logged one"
    );
    drop(release_tx);
    old_session.join().unwrap();
}

#[test]
fn an_unrelated_accepted_object_with_a_new_session_id_starts_nothing() {
    // An accepted command that is not a kept rewind or change_workspace
    // starts nothing, even when its result names a new session.
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let old = id(1);
    write_log(&temp.dir, &old, &workspace, None, &[]);
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let listener = UnixListener::bind(temp.dir.join("run").join(&old)).unwrap();
    let (release_tx, release) = mpsc::channel::<()>();
    let old_session = thread::Builder::new()
        .name("old-session".to_owned())
        .spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut read = BufReader::new(stream.try_clone().unwrap());
            let mut write = stream;
            let mut buf = String::new();
            read.read_line(&mut buf).unwrap();
            let subscribed: Value = serde_json::from_str(&buf).unwrap();
            let sub_id = subscribed.get("id").cloned().unwrap();
            let ack = json!({
                "kind": "command_accepted", "ts": 1, "schema_version": 1,
                "payload": {"command_id": sub_id, "result": {"new_session_id": id(2)}},
            });
            let mut bytes = serde_json::to_vec(&ack).unwrap();
            bytes.push(b'\n');
            write.write_all(&bytes).unwrap();
            write.flush().unwrap();
            release.recv().unwrap_or(());
        })
        .unwrap();
    let mut client = Client::connect(&hub);
    assert_eq!(client.next("hub_hello")["kind"], "hub_hello");
    client.send(&json!({
        "id": "c_sub1", "session_id": old, "command": "subscribe", "args": {"level": "full"},
    }));
    let accepted = client.next("the subscribe acknowledgement");
    assert_eq!(accepted["kind"], "command_accepted");
    assert!(
        starter.rewound().is_empty(),
        "no start for an unrelated acknowledgement"
    );
    drop(release_tx);
    old_session.join().unwrap();
}

#[test]
fn follow_moves_the_kept_level_to_the_moved_child() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let hub = temp.hub(starter.clone());
    let old = id(1);
    let next = id(2);
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[moved_line(&old, &next, &target.to_string_lossy())],
    );
    // The new session's socket, bound before the test: the transfer
    // writes to the relay's connection, never the starter.
    support::private_fs::create_private_dir(&temp.dir.join("run")).unwrap();
    let listener = UnixListener::bind(temp.dir.join("run").join(&next)).unwrap();
    let (heard_tx, heard) = mpsc::channel();
    thread::Builder::new()
        .name("next-session".to_owned())
        .spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(DEADLINE)).unwrap();
            let mut read = BufReader::new(stream);
            let mut line = String::new();
            let got = read.read_line(&mut line).unwrap_or(0);
            heard_tx.send((got, line)).unwrap_or(());
        })
        .unwrap();
    let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
        .as_object()
        .unwrap()
        .clone();
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    {
        let mut held = lock(&relays);
        held.subscribed.push((old.clone(), level.clone()));
        // The interleaving: the client commanded the new session while the
        // old relay still waited for EOF, so this relay is unsubscribed.
        let writer = UnixStream::connect(temp.dir.join("run").join(&next)).unwrap();
        let epoch = held.mint();
        held.entries.push(crate::relay::Relay {
            session: next.clone(),
            epoch,
            writer,
            kept: crate::relay::Kept::default(),
            replayed: crate::relay::Replayed::default(),
            thread: None,
            retiring: None,
            target: crate::relay::RelayTarget::LiveUnreadable,
        });
    }
    let (write, _) = UnixStream::pair().unwrap();
    follow(&hub, &Arc::new(Mutex::new(write)), &relays, &old);
    let held = lock(&relays);
    assert_eq!(held.entries.len(), 1, "no second relay");
    assert_eq!(
        held.subscription(&next),
        Some(level.clone()),
        "the level is kept for the new session"
    );
    assert!(
        starter.rewound().is_empty(),
        "no start for a running session"
    );
    let (got, line) = Deadline::after(DEADLINE)
        .recv(&heard)
        .expect("the transfer sends the level");
    assert!(got > 0, "the relay's connection carries it");
    let sent: Value = serde_json::from_str(line.trim_end()).unwrap();
    assert_eq!(sent["command"], "subscribe");
    assert_eq!(sent["args"], json!({"level": "full"}));
    let minted = sent["id"].as_str().unwrap().to_owned();
    assert_ne!(minted, "c_sub1", "under a hub-minted id");
    assert_eq!(
        lock(&held.entries.first().unwrap().replayed).clone(),
        vec![minted],
        "the relay thread drops its acknowledgement"
    );
}

/// A starter whose `rewind` of one session waits for a release while
/// reporting entry, once armed: the retry test holds the first old-exit
/// callback inside the starter while the competing callback reaches the
/// same child's start guard. Unarmed calls run at once.
#[derive(Clone)]
struct RetryGate {
    inner: FakeStarter,
    held: SessionId,
    holding: Arc<AtomicBool>,
    entered: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    release: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
}

impl RetryGate {
    fn rewound(&self) -> Vec<(SessionId, PathBuf, SessionId)> {
        self.inner.rewound()
    }
}

impl Starter for RetryGate {
    fn start(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        model: Option<&str>,
        overrides: &[&str],
        env: &[&str],
        worktree: bool,
        continues: Option<&SessionId>,
        supervised: bool,
    ) -> std::io::Result<Box<dyn crate::Started>> {
        self.inner.start(
            id, workspace, model, overrides, env, worktree, continues, supervised,
        )
    }

    fn resume(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        credential: Option<&str>,
    ) -> std::io::Result<Box<dyn Started>> {
        self.inner.resume(id, workspace, credential)
    }

    fn rewind(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        from: &SessionId,
    ) -> std::io::Result<Box<dyn Started>> {
        if *id == self.held && self.holding.load(Ordering::SeqCst) {
            if let Some(entered) = lock(&self.entered).take() {
                entered.send(()).unwrap_or(());
            }
            if let Some(release) = lock(&self.release).take() {
                release.recv().unwrap_or(());
            }
        }
        self.inner.rewind(id, workspace, from)
    }
}

/// A moved child whose start fails retries exactly once across both
/// old-exit callbacks (#3565, `docs/invocation.md`, "What the hub speaks"): the relay-end `follow` and the feed's retry
/// share one decision under the child's start guard, so the second
/// callback starts nothing even when the first retry fails. Both callback
/// orders run, each with its own moved child, seeded log and hub: the
/// claim is per child, so sharing one child across orders would spend its
/// single retry in the first order. In each order the first retry is held
/// inside the starter until the competing callback proves it reached the
/// held guard.
#[test]
fn a_failed_moved_child_retries_once_across_both_old_exit_paths() {
    for first_is_follow in [true, false] {
        let temp = Temp::new();
        let workspace = temp.workspace();
        let target = temp.dir.join("elsewhere");
        fs::create_dir_all(&target).unwrap();
        let old = id(1);
        let next = id(2);
        write_log(
            &temp.dir,
            &old,
            &workspace,
            None,
            &[moved_line(&old, &next, &target.to_string_lossy())],
        );
        let starter = RetryGate {
            inner: FakeStarter::exit_with(
                &temp.dir,
                failure(
                    ErrorCode::ExtensionRequiredFailed,
                    "the new process refused.",
                ),
            ),
            held: SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
            holding: Arc::new(AtomicBool::new(false)),
            entered: Arc::new(Mutex::new(None)),
            release: Arc::new(Mutex::new(None)),
        };
        let hub = temp.hub(starter.clone());
        // The move-time reach is the initial attempt: it fails, and the
        // old log still ends `moved`.
        let refused = reach(
            &hub,
            &SessionId::parse((old.clone()).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
        )
        .unwrap_err();
        assert_eq!(refused.code, ErrorCode::ExtensionRequiredFailed);
        // `docs/invocation.md`, "What the hub speaks": the hub retries the same child id once when the old process exits.
        assert_eq!(
            starter.rewound().len(),
            1,
            "the move-time start was attempted once"
        );
        assert_eq!(
            continued(
                &temp.dir,
                &SessionId::parse((old.clone()).as_str()).expect("canonical session ID")
            ),
            Some(SessionId::parse((next.clone()).as_str()).expect("canonical session ID")),
            "the old log stays ended"
        );
        // The redirect holds only the old session's level, with no relay
        // for the child, so `follow` reaches the starter.
        let relays: Arc<Mutex<crate::relay::Relays>> =
            Arc::new(Mutex::new(crate::relay::Relays::default()));
        let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
            .as_object()
            .unwrap()
            .clone();
        lock(&relays).subscribed.push((old.clone(), level));
        let (write, _) = UnixStream::pair().unwrap();
        let writer: Arc<Mutex<UnixStream>> = Arc::new(Mutex::new(write));
        let (entered_tx, entered) = mpsc::channel();
        let (release_tx, release) = mpsc::channel::<()>();
        *lock(&starter.entered) = Some(entered_tx);
        *lock(&starter.release) = Some(release);
        starter.holding.store(true, Ordering::SeqCst);
        let (first_tx, first_done) = mpsc::channel();
        let first = thread::Builder::new()
            .name("first-old-exit".to_owned())
            .spawn({
                let hub = Arc::clone(&hub);
                let relays = Arc::clone(&relays);
                let writer = Arc::clone(&writer);
                let (from, next) = (old.clone(), next.clone());
                move || {
                    if first_is_follow {
                        follow(&hub, &writer, &relays, &from);
                    } else {
                        drop(retry_after_exit(
                            &hub,
                            &SessionId::parse((from).as_str()).expect("canonical session ID"),
                            &SessionId::parse((next).as_str()).expect("canonical session ID"),
                        ));
                    }
                    first_tx.send(()).unwrap_or(());
                }
            })
            .unwrap();
        // The first retry is inside the starter before the competing
        // callback runs: the channel says so, never a sleep.
        assert!(
            Deadline::after(DEADLINE).recv(&entered).is_ok(),
            "the first retry reaches the starter"
        );
        // The competing callback runs only now, so its contention
        // signal proves it reached the same child's held guard before
        // blocking on it.
        let (contended_tx, contended) = mpsc::channel();
        *lock(&hub.on_retry_contended) = Some(Box::new(move || {
            contended_tx.send(()).unwrap_or(());
        }));
        let (second_tx, second_done) = mpsc::channel();
        let second = thread::Builder::new()
            .name("second-old-exit".to_owned())
            .spawn({
                let hub = Arc::clone(&hub);
                let relays = Arc::clone(&relays);
                let writer = Arc::clone(&writer);
                let (from, next) = (old.clone(), next.clone());
                move || {
                    if first_is_follow {
                        drop(retry_after_exit(
                            &hub,
                            &SessionId::parse((from).as_str()).expect("canonical session ID"),
                            &SessionId::parse((next).as_str()).expect("canonical session ID"),
                        ));
                    } else {
                        follow(&hub, &writer, &relays, &from);
                    }
                    second_tx.send(()).unwrap_or(());
                }
            })
            .unwrap();
        assert!(
            Deadline::after(DEADLINE).recv(&contended).is_ok(),
            "the competing callback sees the child's start guard held"
        );
        drop(release_tx);
        // Each worker's result arrives through its channel under the
        // deadline; only then do the joins run, so a regression fails
        // the test instead of hanging it.
        assert!(
            Deadline::after(DEADLINE).recv(&first_done).is_ok(),
            "the first retry answers"
        );
        assert!(
            Deadline::after(DEADLINE).recv(&second_done).is_ok(),
            "the competing callback answers"
        );
        first.join().unwrap();
        second.join().unwrap();
        // `docs/invocation.md`, "What the hub speaks": the hub retries the same child id once when the old process exits.
        assert_eq!(
            starter.rewound().len(),
            2,
            "one retry follows the initial attempt, however the callbacks interleave"
        );
        assert_eq!(
            continued(
                &temp.dir,
                &SessionId::parse((old.clone()).as_str()).expect("canonical session ID")
            ),
            Some(SessionId::parse((next.clone()).as_str()).expect("canonical session ID")),
            "the old log stays ended"
        );
    }
}

/// A `rewind` that fails its first call and binds after: the initial
/// move-time start fails, then the single old-exit retry boots the child.
/// Once armed, the retry waits for a release while reporting entry, so the
/// overlapping test holds the winning old-exit callback inside the starter
/// while its peer reaches the same child's held start guard. Unarmed
/// retries run at once.
#[derive(Clone)]
struct FailOnceThenBind {
    inner: FakeStarter,
    attempts: Arc<Mutex<Vec<SessionId>>>,
    holding: Arc<AtomicBool>,
    entered: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    release: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
}

impl FailOnceThenBind {
    fn new(home: &std::path::Path) -> Self {
        Self {
            inner: FakeStarter::bind_and_hold(home),
            attempts: Arc::new(Mutex::new(Vec::new())),
            holding: Arc::new(AtomicBool::new(false)),
            entered: Arc::new(Mutex::new(None)),
            release: Arc::new(Mutex::new(None)),
        }
    }

    fn attempts(&self) -> Vec<SessionId> {
        lock(&self.attempts).clone()
    }
}

impl Starter for FailOnceThenBind {
    fn start(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        model: Option<&str>,
        overrides: &[&str],
        env: &[&str],
        worktree: bool,
        continues: Option<&SessionId>,
        supervised: bool,
    ) -> std::io::Result<Box<dyn crate::Started>> {
        self.inner.start(
            id, workspace, model, overrides, env, worktree, continues, supervised,
        )
    }

    fn resume(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        credential: Option<&str>,
    ) -> std::io::Result<Box<dyn crate::Started>> {
        self.inner.resume(id, workspace, credential)
    }

    fn rewind(
        &self,
        id: &SessionId,
        workspace: &std::path::Path,
        from: &SessionId,
    ) -> std::io::Result<Box<dyn crate::Started>> {
        let first = lock(&self.attempts).is_empty();
        lock(&self.attempts).push(id.clone());
        if first {
            return Err(std::io::Error::other("the initial start fails"));
        }
        if self.holding.load(Ordering::SeqCst) {
            if let Some(entered) = lock(&self.entered).take() {
                entered.send(()).unwrap_or(());
            }
            if let Some(release) = lock(&self.release).take() {
                release.recv().unwrap_or(());
            }
        }
        self.inner.rewind(id, workspace, from)
    }
}

/// A moved child whose initial start fails is retried once when the old
/// process exits, and the losing old-exit callback attaches to the
/// running child instead of starting again (#3565): the feed-side retry
/// and the relay-end `follow` share one per-child decision under the
/// child's start guard, in both orders, each with its own hub so the
/// per-child claim starts fresh. The winning retry is held inside the
/// starter until the peer proves it reached the held guard, so the loser
/// waits for the claimed start to finish before connecting instead of
/// missing the bind (`docs/invocation.md`, "What the hub speaks":
/// the hub retries the same child id once when the old process exits).
#[test]
fn a_failed_moved_child_retry_attaches_the_losing_callback() {
    for first_is_follow in [true, false] {
        let temp = Temp::new();
        let workspace = temp.workspace();
        let target = temp.dir.join("elsewhere");
        fs::create_dir_all(&target).unwrap();
        let old = id(1);
        let next = id(2);
        write_log(
            &temp.dir,
            &old,
            &workspace,
            None,
            &[moved_line(&old, &next, &target.to_string_lossy())],
        );
        let starter = FailOnceThenBind::new(&temp.dir);
        let hub = temp.hub(starter.clone());
        // The move-time reach is the initial attempt: it fails, and the
        // old log still ends `moved` (`docs/invocation.md`, "What the hub speaks": the retry follows the initial attempt).
        reach(
            &hub,
            &SessionId::parse((old.clone()).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
        )
        .unwrap_err();
        assert_eq!(
            starter.attempts().len(),
            1,
            "the move-time start was attempted once"
        );
        let relays: Arc<Mutex<crate::relay::Relays>> =
            Arc::new(Mutex::new(crate::relay::Relays::default()));
        let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
            .as_object()
            .unwrap()
            .clone();
        lock(&relays).subscribed.push((old.clone(), level.clone()));
        let (write, _) = UnixStream::pair().unwrap();
        let writer: Arc<Mutex<UnixStream>> = Arc::new(Mutex::new(write));
        let (entered_tx, entered) = mpsc::channel();
        let (release_tx, release) = mpsc::channel::<()>();
        *lock(&starter.entered) = Some(entered_tx);
        *lock(&starter.release) = Some(release);
        starter.holding.store(true, Ordering::SeqCst);
        let (first_tx, first_done) = mpsc::channel();
        let first = thread::Builder::new()
            .name("first-old-exit".to_owned())
            .spawn({
                let hub = Arc::clone(&hub);
                let relays = Arc::clone(&relays);
                let writer = Arc::clone(&writer);
                let (from, next) = (old.clone(), next.clone());
                move || {
                    if first_is_follow {
                        follow(&hub, &writer, &relays, &from);
                    } else {
                        drop(retry_after_exit(
                            &hub,
                            &SessionId::parse((from).as_str()).expect("canonical session ID"),
                            &SessionId::parse((next).as_str()).expect("canonical session ID"),
                        ));
                    }
                    first_tx.send(()).unwrap_or(());
                }
            })
            .unwrap();
        // The winning retry is inside the starter before the peer runs:
        // the channel says so, never a sleep.
        assert!(
            Deadline::after(DEADLINE).recv(&entered).is_ok(),
            "the winning retry reaches the starter"
        );
        // The peer runs only now, so its contention signal proves it
        // reached the same child's held guard before blocking on it.
        let (contended_tx, contended) = mpsc::channel();
        *lock(&hub.on_retry_contended) = Some(Box::new(move || {
            contended_tx.send(()).unwrap_or(());
        }));
        let (second_tx, second_done) = mpsc::channel();
        let second = thread::Builder::new()
            .name("second-old-exit".to_owned())
            .spawn({
                let hub = Arc::clone(&hub);
                let relays = Arc::clone(&relays);
                let writer = Arc::clone(&writer);
                let (from, next) = (old.clone(), next.clone());
                move || {
                    if first_is_follow {
                        drop(retry_after_exit(
                            &hub,
                            &SessionId::parse((from).as_str()).expect("canonical session ID"),
                            &SessionId::parse((next).as_str()).expect("canonical session ID"),
                        ));
                    } else {
                        follow(&hub, &writer, &relays, &from);
                    }
                    second_tx.send(()).unwrap_or(());
                }
            })
            .unwrap();
        assert!(
            Deadline::after(DEADLINE).recv(&contended).is_ok(),
            "the losing callback sees the child's start guard held"
        );
        drop(release_tx);
        // Each worker's result arrives through its channel under the
        // deadline; only then do the joins run, so a regression fails
        // the test instead of hanging it.
        assert!(
            Deadline::after(DEADLINE).recv(&first_done).is_ok(),
            "the winning retry answers"
        );
        assert!(
            Deadline::after(DEADLINE).recv(&second_done).is_ok(),
            "the losing callback answers"
        );
        first.join().unwrap();
        second.join().unwrap();
        // `docs/invocation.md`, "What the hub speaks": the hub retries the
        // same child id once when the old process exits.
        assert_eq!(
            starter.attempts().len(),
            2,
            "one retry follows the initial attempt"
        );
        let held = lock(&relays);
        assert_eq!(
            held.entries.len(),
            1,
            "the losing callback attaches instead of starting again"
        );
        assert_eq!(
            held.subscription(&next),
            Some(level),
            "the level reaches the running child"
        );
    }
}

/// The relay-end `follow` retries a failed moved child on the old
/// socket's EOF even when the feed never observes the old process exit
/// (#3565): the retry does not wait for the feed's scan. With and without
/// a saved subscription, the shared decision still makes the one retry;
/// only attaching needs the kept level (`docs/invocation.md`, "What the hub speaks": the hub retries the same child id once when
/// the old process exits).
#[test]
fn a_failed_moved_child_retries_on_old_exit_before_the_feed_scan() {
    for saved_subscription in [true, false] {
        let temp = Temp::new();
        let workspace = temp.workspace();
        let target = temp.dir.join("elsewhere");
        fs::create_dir_all(&target).unwrap();
        let old = id(1);
        let next = id(2);
        write_log(
            &temp.dir,
            &old,
            &workspace,
            None,
            &[moved_line(&old, &next, &target.to_string_lossy())],
        );
        let starter = FakeStarter::exit_with(
            &temp.dir,
            failure(
                ErrorCode::ExtensionRequiredFailed,
                "the new process refused.",
            ),
        );
        let hub = temp.hub(starter.clone());
        reach(
            &hub,
            &SessionId::parse((old.clone()).as_str()).expect("canonical session ID"),
            &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
        )
        .unwrap_err();
        // `docs/invocation.md`, "What the hub speaks": the retry follows the
        // initial attempt.
        assert_eq!(
            starter.rewound().len(),
            1,
            "the move-time start was attempted once"
        );
        let relays: Arc<Mutex<crate::relay::Relays>> =
            Arc::new(Mutex::new(crate::relay::Relays::default()));
        let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
            .as_object()
            .unwrap()
            .clone();
        if saved_subscription {
            lock(&relays).subscribed.push((old.clone(), level));
        }
        let (write, _) = UnixStream::pair().unwrap();
        // No feed callback runs: the old process exits before the scan.
        follow(&hub, &Arc::new(Mutex::new(write)), &relays, &old);
        // `docs/invocation.md`, "What the hub speaks": the hub retries the
        // same child id once when the old process exits.
        assert_eq!(
            starter.rewound().len(),
            2,
            "one retry follows the initial attempt"
        );
        assert_eq!(
            continued(
                &temp.dir,
                &SessionId::parse((old.clone()).as_str()).expect("canonical session ID")
            ),
            Some(SessionId::parse((next.clone()).as_str()).expect("canonical session ID")),
            "the old log stays ended"
        );
        let held = lock(&relays);
        // The retry fails, so it attaches nothing either way; without a
        // saved level there is nothing to attach.
        assert!(held.entries.is_empty(), "a failed retry attaches nothing");
        if !saved_subscription {
            assert_eq!(held.subscription(&next), None, "no level reaches the child");
        }
    }
}

/// A failed old-exit retry stays consumed (#3565): no later old-exit
/// callback starts the child again when it is not running.
/// `docs/invocation.md`, "What the hub speaks" (#3565): the relay-end
/// follow and the feed callback share one claim, so together they make at most
/// one attempt, even when that attempt fails.
/// `docs/invocation.md`, "What the hub speaks": a command the session is
/// rewound or moved without answering is dropped, attaching nothing.
#[test]
fn a_failed_old_exit_retry_is_never_repeated() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let target = temp.dir.join("elsewhere");
    fs::create_dir_all(&target).unwrap();
    let old = id(1);
    let next = id(2);
    write_log(
        &temp.dir,
        &old,
        &workspace,
        None,
        &[moved_line(&old, &next, &target.to_string_lossy())],
    );
    let starter = FakeStarter::exit_with(
        &temp.dir,
        failure(
            ErrorCode::ExtensionRequiredFailed,
            "the new process refused.",
        ),
    );
    let hub = temp.hub(starter.clone());
    reach(
        &hub,
        &SessionId::parse((old.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    )
    .unwrap_err();
    let relays: Arc<Mutex<crate::relay::Relays>> =
        Arc::new(Mutex::new(crate::relay::Relays::default()));
    let level = json!({"id": "c_sub1", "command": "subscribe", "args": {"level": "full"}})
        .as_object()
        .unwrap()
        .clone();
    lock(&relays).subscribed.push((old.clone(), level));
    let (write, _) = UnixStream::pair().unwrap();
    let writer: Arc<Mutex<UnixStream>> = Arc::new(Mutex::new(write));
    drop(retry_after_exit(
        &hub,
        &SessionId::parse((old.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    ));
    follow(&hub, &writer, &relays, &old);
    drop(retry_after_exit(
        &hub,
        &SessionId::parse((old.clone()).as_str()).expect("canonical session ID"),
        &SessionId::parse((next.clone()).as_str()).expect("canonical session ID"),
    ));
    // `docs/invocation.md`, "What the hub speaks": the hub retries the same child id once when the old process exits.
    assert_eq!(
        starter.rewound().len(),
        2,
        "the initial attempt and its one retry never run again"
    );
    assert!(
        lock(&relays).entries.is_empty(),
        "a failed retry attaches nothing"
    );
}

#[test]
fn a_hub_fork_binds_a_parentless_child_at_the_requested_point() {
    let temp = Temp::new();
    let workspace = temp.workspace();
    let source = id(10);
    write_log(&temp.dir, &source, &workspace, None, &[]);
    let source_dir = temp.dir.join("projects/-w/sessions").join(&source);
    let source_log = source_dir.join("events.jsonl");
    let before = fs::read(&source_log).unwrap();
    let starter = FakeStarter::bind_and_hold(&temp.dir);
    let probe = starter.clone();
    let hub = temp.hub(starter);
    let seq = 7;
    let crate::start::Outcome::Accepted { session_id, first } =
        crate::start::run_fork(&hub, &workspace, &SessionId(source.clone()), seq)
    else {
        panic!("the child binds")
    };
    assert!(first.is_none());
    assert_eq!(
        probe.forked(),
        [(
            session_id.clone(),
            PathBuf::from(&workspace),
            SessionId(source),
            seq,
        )]
    );
    assert_eq!(fs::read(source_log).unwrap(), before);
}
