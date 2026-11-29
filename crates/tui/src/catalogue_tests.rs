//! Tests for the loop's one model-list read at a time: a read asked while
//! one runs waits, and the widest waiting wins.

use std::io;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::{Catalogue, ReadModels, Reader, Refresh};
use crate::Input;
use fakes::Deadline;

#[test]
fn models_diagnostic_records_read_completion_and_queued_start() {
    let home = fakes::TempDir::new("tui-models-diagnostic");
    let diag = Arc::new(diag::diag::Diag::new(
        home.path(),
        diag::diag::Process::Tui,
        diag::diag::Level::Debug,
        fakes::clock::FakeClock::new(),
    ));
    let read: ReadModels = Arc::new(|_| Ok(Catalogue::default()));
    let mut reader = Reader::new(Some(read)).with_diag(diag);
    let (tx, rx) = mpsc::channel();
    reader.ask(Refresh::Cached, &tx);
    reader.ask(Refresh::Stale, &tx);
    reader.ask(Refresh::Every, &tx);
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
    reader.done(&tx);
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
    let text = std::fs::read_to_string(
        home.path()
            .join("logs")
            .join(format!("tui-{}.log", std::process::id())),
    )
    .unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut codes = lines
        .iter()
        .map(|line| line["code"].as_str().unwrap())
        .collect::<Vec<_>>();
    codes.sort_unstable();
    // docs/state.md, “Diagnostic logs”: each completed read emits one
    // models_read_done, and the queued ask emits models_ask_started only when
    // it starts. These two controlled reads and one queued start give 2 + 1.
    assert_eq!(
        codes,
        [
            "models_ask_started",
            "models_read_done",
            "models_read_done",
            "probe_5001_reader_done",
        ]
    );
    let data_for = |code: &str, predicate: fn(&serde_json::Value) -> bool| {
        &lines
            .iter()
            .find(|line| line["code"] == code && predicate(&line["data"]))
            .expect("diagnostic event with expected data")["data"]
    };
    assert_eq!(
        data_for("models_read_done", |data| data["kind"] == "cached"),
        &serde_json::json!({"kind":"cached","lists":0})
    );
    assert_eq!(
        data_for("models_ask_started", |data| data["kind"] == "stale"),
        &serde_json::json!({"kind":"stale"})
    );
    assert_eq!(
        data_for("models_read_done", |data| data["kind"] == "stale"),
        &serde_json::json!({"kind":"stale","lists":0})
    );
}

#[test]
fn a_stale_read_republishes_the_fetched_model_field_after_cached_publish() {
    let read: ReadModels = Arc::new(|refresh| {
        let name = match refresh {
            Refresh::Cached => "cached catalog",
            Refresh::Stale => "fetched catalog",
            Refresh::Every => "forced catalog",
        };
        Ok(Catalogue {
            models: vec![crate::catalogue::ModelEntry {
                reference: "acme/m".to_owned(),
                provider: "acme".to_owned(),
                id: "m".to_owned(),
                name: Some(name.to_owned()),
                levels: Vec::new(),
                default_level: None,
                configured: None,
                roles: Vec::new(),
                is_new: false,
                price: None,
            }],
            ..Default::default()
        })
    });
    let mut reader = Reader::new(Some(read));
    let (tx, rx) = mpsc::channel();

    reader.ask(Refresh::Cached, &tx);
    let Input::Models(Ok(first)) = next(&rx, &Deadline::after(DEADLINE)) else {
        panic!("cached catalogue read did not answer");
    };
    assert_eq!(first.models[0].name.as_deref(), Some("cached catalog"));
    reader.done(&tx);

    reader.ask(Refresh::Stale, &tx);
    let Input::Models(Ok(updated)) = next(&rx, &Deadline::after(DEADLINE)) else {
        panic!("stale catalogue read did not answer");
    };
    assert_eq!(updated.models[0].name.as_deref(), Some("fetched catalog"));
}

#[test]
fn a_default_catalogue_has_no_logged_out_providers() {
    assert!(Catalogue::default().logged_out.is_empty());
}

/// One named wall-clock deadline for every blocking wait.
const DEADLINE: Duration = Duration::from_secs(10);

/// A read that blocks until released, recording every refresh it runs.
/// Behind a mutex: the loop runs it off its thread.
struct Fake {
    /// Every refresh run, in run order.
    seen: Arc<Mutex<Vec<Refresh>>>,
    /// Released once per read run.
    release: mpsc::Receiver<()>,
}

impl Fake {
    fn read(&self) -> Result<Catalogue, String> {
        self.release.recv().expect("the test releases the read");
        Ok(Catalogue::default())
    }
}

/// A reader over a gated read, with the loop's channel, the gate, and
/// every refresh run.
struct Setup {
    reader: Reader,
    tx: mpsc::Sender<Input>,
    rx: mpsc::Receiver<Input>,
    release: mpsc::Sender<()>,
    seen: Arc<Mutex<Vec<Refresh>>>,
}

fn setup() -> Setup {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (release_tx, release) = mpsc::channel();
    let fake = Arc::new(Mutex::new(Fake {
        seen: Arc::clone(&seen),
        release,
    }));
    let read: ReadModels = Arc::new(move |refresh| {
        let fake = fake.lock().unwrap();
        fake.seen.lock().unwrap().push(refresh);
        fake.read()
    });
    let (tx, rx) = mpsc::channel();
    Setup {
        reader: Reader::new(Some(read)),
        tx,
        rx,
        release: release_tx,
        seen,
    }
}

/// The next answer on `rx`, or the test's failure naming the wait.
#[track_caller]
fn next(rx: &mpsc::Receiver<Input>, wait: &Deadline) -> Input {
    match wait.recv(rx) {
        Ok(answer) => answer,
        Err(_) => panic!("waited {DEADLINE:?} for the read's answer"),
    }
}

#[test]
fn a_read_while_one_runs_waits_and_runs_after() {
    let Setup {
        mut reader,
        tx,
        rx,
        release,
        seen,
    } = setup();
    reader.ask(Refresh::Cached, &tx);
    reader.ask(Refresh::Stale, &tx);
    // The second read waits: releasing once answers only the first.
    release.send(()).unwrap();
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
    // Without `done` the queued read never starts.
    assert!(
        Deadline::after(Duration::from_millis(100))
            .recv(&rx)
            .is_err()
    );
    reader.done(&tx);
    release.send(()).unwrap();
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
    assert_eq!(*seen.lock().unwrap(), [Refresh::Cached, Refresh::Stale]);
}

#[test]
fn the_queue_keeps_the_widest_refresh() {
    let Setup {
        mut reader,
        tx,
        rx,
        release,
        seen,
    } = setup();
    reader.ask(Refresh::Cached, &tx);
    reader.ask(Refresh::Stale, &tx);
    reader.ask(Refresh::Cached, &tx);
    reader.ask(Refresh::Every, &tx);
    release.send(()).unwrap();
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
    reader.done(&tx);
    release.send(()).unwrap();
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
    // One waiting read ran, at the widest asked: `done` with nothing
    // waiting starts nothing.
    assert_eq!(*seen.lock().unwrap(), [Refresh::Cached, Refresh::Every]);
    reader.done(&tx);
    assert!(
        Deadline::after(Duration::from_millis(100))
            .recv(&rx)
            .is_err()
    );
}

#[test]
fn no_reader_asks_nothing() {
    let mut reader = Reader::new(None);
    let (tx, rx) = mpsc::channel();
    reader.ask(Refresh::Cached, &tx);
    reader.done(&tx);
    assert!(
        Deadline::after(Duration::from_millis(100))
            .recv(&rx)
            .is_err()
    );
}

/// A spawn that always fails, so the asked read never starts.
fn failing_spawn(
    _: std::thread::Builder,
    _: Box<dyn FnOnce() + Send + 'static>,
) -> io::Result<std::thread::JoinHandle<()>> {
    Err(io::Error::other("no thread"))
}

#[test]
fn spawn_failure_fails_the_waiting_and_queued_reads() {
    let read: ReadModels = Arc::new(|_| Ok(Catalogue::default()));
    let mut reader = Reader::new(Some(read));
    // A wider refresh waits behind the asked one.
    reader.queued = Some(Refresh::Stale);
    let (tx, rx) = mpsc::channel();
    reader.ask_with(Refresh::Cached, &tx, failing_spawn);
    // The failure keeps the reader busy until the loop consumes its
    // errors: nothing runs, but a later ask waits instead of starting
    // over the unconsumed errors. Nothing stays queued: each owed read
    // fails alike, and each error's `done` frees the reader.
    assert!(reader.running);
    assert_eq!(reader.queued, None);
    // One failure per owed read, the waiting one and the queued one,
    // carrying the same message.
    let wait = Deadline::after(DEADLINE);
    for what in ["the waiting read", "the queued read"] {
        match wait.recv(&rx) {
            Ok(Input::Models(Err(message))) => assert_eq!(
                message, "terminal: could not start the model-list reader: no thread",
                "{what}"
            ),
            Ok(_) => panic!("{what}: the failure, not an answer"),
            Err(error) => panic!("waited {DEADLINE:?} for {what}: {error}"),
        }
    }
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    // Each consumed error runs `done`, as the loop does: the first
    // frees the reader, the second finds it already free.
    reader.done(&tx);
    assert!(!reader.running);
    reader.done(&tx);
    assert!(!reader.running);
    // A later ask spawns again: the reader runs once more.
    reader.ask_with(Refresh::Cached, &tx, |builder, body| builder.spawn(body));
    assert!(reader.running);
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
    // With nothing queued, only the waiting read fails.
    let read: ReadModels = Arc::new(|_| Ok(Catalogue::default()));
    let mut reader = Reader::new(Some(read));
    let (tx, rx) = mpsc::channel();
    reader.ask_with(Refresh::Cached, &tx, failing_spawn);
    // Busy until the error is consumed, as above.
    assert!(reader.running);
    match Deadline::after(DEADLINE).recv(&rx) {
        Ok(Input::Models(Err(message))) => assert_eq!(
            message,
            "terminal: could not start the model-list reader: no thread"
        ),
        Ok(_) => panic!("the waiting read: the failure, not an answer"),
        Err(error) => panic!("waited {DEADLINE:?} for the waiting read: {error}"),
    }
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    // Consuming the error frees the reader, so a later ask spawns again.
    reader.done(&tx);
    assert!(!reader.running);
    reader.ask_with(Refresh::Cached, &tx, |builder, body| builder.spawn(body));
    assert!(reader.running);
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
}

#[test]
fn spawn_failure_keeps_later_asks_waiting_until_its_error_is_consumed() {
    // #2738's case at the reader: a failed spawn's error waits
    // unconsumed while two later asks arrive. Both wait instead of
    // starting over the error (one queued, one merged), so at most two
    // answers stay owed and the loop's `done` starts the waiter.
    let read: ReadModels = Arc::new(|_| Ok(Catalogue::default()));
    let mut reader = Reader::new(Some(read));
    let (tx, rx) = mpsc::channel();
    let spawns = Arc::new(Mutex::new(0usize));
    let counting = || {
        let spawns = Arc::clone(&spawns);
        move |_: std::thread::Builder,
              _: Box<dyn FnOnce() + Send + 'static>|
              -> io::Result<std::thread::JoinHandle<()>> {
            *spawns.lock().unwrap() += 1;
            Err(io::Error::other("no thread"))
        }
    };
    reader.ask_with(Refresh::Stale, &tx, counting());
    // The failure keeps the reader busy until its error is consumed.
    assert!(reader.running);
    reader.ask_with(Refresh::Every, &tx, counting());
    reader.ask_with(Refresh::Every, &tx, counting());
    // Only the failed start spawned: the next ask queued, the third
    // merged into it. Without the fix the second ask spawns again,
    // owing three answers while the picker counts two.
    assert_eq!(*spawns.lock().unwrap(), 1);
    assert_eq!(reader.queued, Some(Refresh::Every));
    // Exactly one answer waits: the failure's error.
    let wait = Deadline::after(DEADLINE);
    match wait.recv(&rx) {
        Ok(Input::Models(Err(_))) => {}
        Ok(_) => panic!("the failed spawn: the failure, not an answer"),
        Err(error) => panic!("waited {DEADLINE:?} for the failure: {error}"),
    }
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    // The loop consumes the error and runs `done`: the queued read
    // starts now and answers last.
    reader.done(&tx);
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn a_read_released_after_group_kill_sends_error() {
    let (started_tx, started_rx) = mpsc::channel();
    let (group_killed_tx, group_killed_rx) = mpsc::channel::<Result<Catalogue, String>>();
    let group_killed_rx = Arc::new(Mutex::new(group_killed_rx));
    let (returned_tx, returned_rx) = mpsc::channel();
    let read: ReadModels = Arc::new(move |_| {
        started_tx
            .send(())
            .expect("the test waits for the read to start");
        let result = group_killed_rx
            .lock()
            .unwrap()
            .recv()
            .expect("the test releases the simulated group-kill result");
        returned_tx
            .send(result.clone())
            .expect("the test waits for the callback result");
        result
    });
    let mut reader = Reader::new(Some(read));
    let (tx, rx) = mpsc::channel();

    reader.ask(Refresh::Cached, &tx);
    Deadline::after(DEADLINE)
        .recv(&started_rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the read to start: {err}"));
    let error = "the credential process group was killed".to_owned();
    group_killed_tx
        .send(Err(error.clone()))
        .expect("the read is waiting for the group-kill result");

    let returned = Deadline::after(DEADLINE)
        .recv(&returned_rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the callback result: {err}"));
    assert_eq!(returned, Err(error));
    let Input::Models(answer) = next(&rx, &Deadline::after(DEADLINE)) else {
        panic!("the read's answer is Input::Models");
    };
    assert_eq!(answer, returned);
    reader.done(&tx);
}

#[test]
fn reader_done_starts_queued_read_after_error() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<Result<Catalogue, String>>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let read: ReadModels = Arc::new(move |refresh| {
        started_tx
            .send(refresh)
            .expect("the test waits for each read to start");
        release_rx
            .lock()
            .unwrap()
            .recv()
            .expect("the test releases each read")
    });
    let mut reader = Reader::new(Some(read));
    let (tx, rx) = mpsc::channel();

    reader.ask(Refresh::Cached, &tx);
    let first = Deadline::after(DEADLINE)
        .recv(&started_rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the first read to start: {err}"));
    assert_eq!(first, Refresh::Cached);
    reader.ask(Refresh::Stale, &tx);

    release_tx
        .send(Err("the first read failed".to_owned()))
        .expect("the first read is waiting for its error");
    let Input::Models(Err(error)) = next(&rx, &Deadline::after(DEADLINE)) else {
        panic!("the first read answers with its error");
    };
    assert_eq!(error, "the first read failed");
    reader.done(&tx);

    let queued = Deadline::after(DEADLINE)
        .recv(&started_rx)
        .unwrap_or_else(|err| panic!("waited {DEADLINE:?} for the queued read to start: {err}"));
    assert_eq!(queued, Refresh::Stale);
    release_tx
        .send(Ok(Catalogue::default()))
        .expect("the queued read is waiting for its answer");
    assert!(matches!(
        next(&rx, &Deadline::after(DEADLINE)),
        Input::Models(Ok(_))
    ));
}
