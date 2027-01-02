//! Tests first for the runner: spawning, the drain, the watch loop, the
//! stop timer and the wait, with fake children and a fake watch.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::collections::VecDeque;
use std::io;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Barrier, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use crate::delegate::group::listed;
use contract::Envelope;
use contract::clock::Clock as _;
use contract::diag::{Op, Timing, TimingName};
use contract::events::{EventKind, FiberExited, FinalMessage, Outcome};
use contract::inbox::Delivery;
use contract::jobs::{JobRecord, Jobs as _};
use contract::shapes::{Failure, Usage};
use contract::{ActionId, ErrorCode, JobId, PreSessionExit, Seq, SessionId};
use fakes::Deadline;
use fakes::clock::FakeClock;
use fakes::{
    CancelToken, MUST_SUCCEED_WITHIN, Recorder, TempDir, Watchdog, group_empties, kill_pid,
    pids_exit, within,
};

use super::{
    Fold, Fresh, JobEventKind, Launch, Launched, POLL, Runner, Shared, Start, Stat,
    TIMELINE_EVENT_LIMIT, Timeline, TimelineEventKind, Watch, Watched, Watcher, cap_due,
    classify_job_kind, kill_due, mint_session_id, note_seq, over_len, park_due,
};
use crate::delegate::outcome::Termination;
use crate::registry::Registry;
use crate::support::{exited, usage};
use crate::timing_tests::{Step, try_step};
use support::clock::{Miss, Parker};

/// The stop bound the tests run with, on the fake clock.
const BOUND: Duration = Duration::from_secs(5);

/// A fake watch: replays queued replies and records when it ran. The
/// fake keeps the order the watch keeps: every line it delivers is
/// persisted before its fold, and the fold is sent after `on_line`
/// returns (`docs/testing/fakes.md`, "Fakes").
struct Script {
    clock: Arc<FakeClock>,
    calls: Mutex<Vec<std::time::Instant>>,
    /// Notified on every recorded call.
    called: Condvar,
    /// The boundary each call passed.
    afters: Mutex<Vec<Option<u64>>>,
    replies: Mutex<VecDeque<WatchReply>>,
    /// Sent once after each `Closed` or `Exited` call delivers its lines:
    /// `on_line` already returned, so the runner folded the envelope.
    folded_tx: mpsc::Sender<()>,
    folded_rx: Mutex<mpsc::Receiver<()>>,
    /// The delegate log file production replays after the reap: every
    /// line this fake delivers is appended here first, as the drain
    /// appending the child's stdout does in production.
    output_path: std::path::PathBuf,
    /// Test-local one-shot gate on watcher-thread delivery, armed only
    /// by the #3005 regression test: every other test leaves it empty
    /// and never blocks here.
    delivery_gate: Mutex<Option<DeliveryGate>>,
}

/// Holds one watcher-thread delivery of the chosen line before its
/// fold: the line is already persisted above, so only the claim and
/// the forward wait. Dropping the sender half releases it, so a failed
/// test never leaves the watcher parked.
struct DeliveryGate {
    seq: u64,
    parked: mpsc::Sender<u64>,
    release: mpsc::Receiver<()>,
}

enum WatchReply {
    Closed(Vec<Envelope>),
    Exited(Vec<Envelope>),
    /// Like `Exited`, but blocks until the test releases the gate before
    /// returning: the test holds the runner between its result take and
    /// its launch decision, releases the gate, waits for the fold, then
    /// resumes the runner, so the fold always lands inside the pause.
    /// Dropping the sender releases it too, so a failed test never leaves
    /// the watcher parked.
    Gated(Vec<Envelope>, mpsc::Receiver<()>),
    /// Blocks until the test releases the gate, at most the wall bound:
    /// the runner must supervise without it. Dropping the sender releases
    /// it too, so a failed test never leaves the watcher parked.
    Block(mpsc::Receiver<()>),
}

impl Script {
    fn scripted(
        clock: &Arc<FakeClock>,
        replies: Vec<WatchReply>,
        output_path: std::path::PathBuf,
    ) -> Arc<Self> {
        let (folded_tx, folded_rx) = mpsc::channel();
        Arc::new(Self {
            clock: Arc::clone(clock),
            calls: Mutex::new(Vec::new()),
            called: Condvar::new(),
            afters: Mutex::new(Vec::new()),
            replies: Mutex::new(replies.into()),
            folded_tx,
            folded_rx: Mutex::new(folded_rx),
            output_path,
            delivery_gate: Mutex::new(None),
        })
    }

    /// Arms the one-shot watcher-thread delivery gate for `seq`: the
    /// first delivery of that line parks after persisting it, later
    /// deliveries pass. Returns the parked signal (carrying the parked
    /// line's `seq`) and the release half. Only the #3005 regression
    /// test calls this.
    fn gate_seq(&self, seq: u64) -> (mpsc::Receiver<u64>, mpsc::Sender<()>) {
        let (parked_tx, parked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.delivery_gate.lock().unwrap() = Some(DeliveryGate {
            seq,
            parked: parked_tx,
            release: release_rx,
        });
        (parked_rx, release_tx)
    }

    /// Persists a delivered line to the delegate log before its fold,
    /// as the production drain does for the child's stdout.
    fn persist(&self, line: &Envelope) {
        let raw = serde_json::to_string(line).unwrap();
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.output_path)
            .unwrap();
        writeln!(file, "{raw}").unwrap();
    }

    /// Parks the first watcher-thread delivery of the gated line before
    /// its fold; every other line, and later deliveries of the gated
    /// line once the gate is spent, pass at once.
    fn hold(&self, line: &Envelope) {
        let gated = self
            .delivery_gate
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|gate| line.seq.is_some_and(|seq| seq.0 == gate.seq));
        if gated {
            let gate = self.delivery_gate.lock().unwrap().take().unwrap();
            let _sent = gate.parked.send(gate.seq);
            let _released = gate.release.recv();
        }
    }

    /// Delivers one line the filter kept: persist first, then the
    /// test-local gate, then the fold. The file holds the line before
    /// either path can claim it.
    fn emit(&self, line: &Envelope, on_line: &mut dyn FnMut(&Envelope)) {
        self.persist(line);
        self.hold(line);
        on_line(line);
    }

    fn watch(
        self: &Arc<Self>,
        _id: &SessionId,
        after: Option<u64>,
        on_line: &mut dyn FnMut(&Envelope),
    ) -> io::Result<Watched> {
        self.calls.lock().unwrap().push(self.clock.now());
        self.afters.lock().unwrap().push(after);
        self.called.notify_all();
        // As `doors::watch_after`: lines at or before the boundary belong
        // to an earlier run, so they are neither delivered nor end the
        // watch.
        let deliver = |line: &Envelope| {
            line.seq
                .map(|seq| after.is_none_or(|at| seq.0 > at))
                .unwrap_or(true)
        };
        // As the real watch: the first delivered `fiber_exited`
        // ends the watch, so a replayed earlier run's end never
        // stands in for this run's.
        let mut deliver_lines = |lines: &[Envelope]| {
            for line in lines.iter().filter(|line| deliver(line)) {
                self.emit(line, on_line);
                if classify_job_kind(line.kind()) == Some(JobEventKind::FiberExited) {
                    break;
                }
            }
        };
        match self.replies.lock().unwrap().pop_front() {
            None => Err(io::Error::other("refused")),
            Some(WatchReply::Closed(lines)) => {
                for line in lines.iter().filter(|line| deliver(line)) {
                    self.emit(line, on_line);
                }
                let _sent = self.folded_tx.send(());
                Ok(Watched::Closed)
            }
            Some(WatchReply::Exited(lines)) => {
                deliver_lines(&lines);
                let _sent = self.folded_tx.send(());
                Ok(Watched::Exited)
            }
            Some(WatchReply::Gated(lines, gate)) => {
                // The gate holds the return until the test releases it;
                // the fold lands after.
                deliver_lines(&lines);
                let _sent = self.folded_tx.send(());
                let _released = gate.recv();
                Ok(Watched::Exited)
            }
            Some(WatchReply::Block(gate)) => {
                let _released = gate.recv();
                Err(io::Error::other("released"))
            }
        }
    }

    fn calls(&self) -> Vec<std::time::Instant> {
        self.calls.lock().unwrap().clone()
    }

    /// The boundary each call passed, in call order.
    fn afters(&self) -> Vec<Option<u64>> {
        self.afters.lock().unwrap().clone()
    }

    /// Waits, at most `within` of real time, until the watch ran `n`
    /// times. True once it has; false at the deadline.
    fn await_calls(&self, n: usize, within: Duration) -> bool {
        let (calls, _) = self
            .called
            .wait_timeout_while(self.calls.lock().unwrap(), within, |calls| calls.len() < n)
            .unwrap();
        calls.len() >= n
    }
}

fn envelope(seq: u64, kind: &str, payload: serde_json::Value) -> Envelope {
    Envelope {
        kind: EventKind::from_name(kind),
        session_id: SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        ts: 0,
        schema_version: 1,
        turn_id: None,
        action_id: None,
        seq: Some(Seq(seq)),
        payload: payload.as_object().unwrap().clone(),
    }
}

fn fiber_exited_line(seq: u64, text: &str) -> Envelope {
    envelope(
        seq,
        "fiber_exited",
        serde_json::to_value(exited(text)).unwrap(),
    )
}

fn branch_call_lines() -> Vec<Envelope> {
    let action = "a_branch";
    let mut requested = envelope(
        1,
        "tool_call_requested",
        serde_json::json!({
            "name": "shell",
            "arguments": {"command": "git switch -c feat"}
        }),
    );
    requested.action_id = Some(ActionId(action.into()));
    let mut started = envelope(
        2,
        "tool_call_started",
        serde_json::json!({
            "effects": [],
            "reversible": false,
            "arguments": {"command": "git switch -c feat"}
        }),
    );
    started.action_id = Some(ActionId(action.into()));
    let mut completed = envelope(
        3,
        "tool_call_completed",
        serde_json::json!({"status": "completed", "content": []}),
    );
    completed.action_id = Some(ActionId(action.into()));
    vec![requested, started, completed]
}

fn json_line(seq: u64, text: &str) -> String {
    serde_json::to_string(&fiber_exited_line(seq, text)).unwrap()
}

struct Rig {
    _dir: TempDir,
    registry: Arc<Registry>,
    clock: Arc<FakeClock>,
    inbox: mpsc::Receiver<Delivery>,
    script: Arc<Script>,
    job: JobId,
    events: std::path::PathBuf,
    worktree_run: Mutex<Option<super::WorktreeRun>>,
    timing: Option<Timing>,
    /// Set by the runner thread as its first step, so an expiry can tell
    /// a thread that never started from one that never reached its first
    /// watch or park.
    runner_started: Arc<AtomicBool>,
    timeline: Mutex<Option<Arc<Mutex<super::Timeline>>>>,
}

fn rig(replies: Vec<WatchReply>) -> Rig {
    let dir = TempDir::new("fiber-delegate-run");
    let clock = FakeClock::new();
    let artifacts = dir.path().join("artifacts");
    std::fs::create_dir(&artifacts).unwrap();
    let registry = Registry::new(
        artifacts,
        Arc::clone(&clock) as Arc<dyn contract::clock::Clock>,
        Arc::new(Recorder::default()),
    );
    let (tx, rx) = mpsc::channel();
    registry.deliver_to(tx);
    let sessions = dir.path().join("sessions");
    std::fs::create_dir_all(sessions.join("s_child")).unwrap();
    let events = sessions.join("s_child").join("events.jsonl");
    let script = Script::scripted(&clock, replies, events.clone());
    Rig {
        _dir: dir,
        registry,
        clock,
        inbox: rx,
        script,
        job: crate::registry::mint_job_id(),
        events,
        worktree_run: Mutex::new(None),
        timing: None,
        runner_started: Arc::new(AtomicBool::new(false)),
        timeline: Mutex::new(None),
    }
}

impl Rig {
    fn timeline_handle(&self) -> Arc<Mutex<super::Timeline>> {
        self.timeline
            .lock()
            .unwrap()
            .clone()
            .expect("the rig has started its runner")
    }

    fn timeline_output(&self) -> String {
        self.timeline
            .lock()
            .unwrap()
            .clone()
            .map(|timeline| format!("\ntimeline:\n{}", super::lock(&timeline)))
            .unwrap_or_default()
    }

    /// Mirrors the tool's order: build the runner, spawn, record, drive.
    /// Returns the runner's stop, so tests stop through the registry as
    /// `jobs stop` does.
    fn start(&self, shell: &str, bound: Duration, cap: u64) -> mpsc::Receiver<()> {
        self.start_after(shell, bound, cap, None)
    }

    /// [`Rig::start`], watching past `after`.
    fn start_after(
        &self,
        shell: &str,
        bound: Duration,
        cap: u64,
        after: Option<u64>,
    ) -> mpsc::Receiver<()> {
        self.start_timeout(shell, bound, cap, after, None, None).0
    }

    /// Builds the runner, spawns, records and drives it. `on_usage` is
    /// the watcher's tap; `None` keeps the existing unwired behavior.
    fn start_hosted_with(
        &self,
        after: Option<u64>,
        watch: Watch,
    ) -> (
        mpsc::SyncSender<contract::keeper::HostEvent>,
        mpsc::Receiver<()>,
    ) {
        let (runner, stop) = Runner::new(
            self.job.clone(),
            SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
            self.events.clone(),
            Arc::clone(&self.clock) as Arc<dyn contract::clock::Clock>,
            BOUND,
            1024,
            watch,
            after,
            None,
            None,
            None,
        );
        let timeline = runner.timeline();
        *self.timeline.lock().unwrap() = Some(Arc::clone(&timeline));
        let stop = Arc::new(Mutex::new(Some(stop)));
        let stop_for_registry = Arc::clone(&stop);
        let (_started, finish) = self.registry.open_started(
            self.job.clone(),
            "delegate_spawn".into(),
            "hosted fixture".into(),
            self.events.to_string_lossy().into_owned(),
            contract::jobs::Stop(Box::new(move || {
                if let Some(stop) = stop_for_registry.lock().unwrap().take() {
                    (stop.0)();
                }
            })),
            crate::support::identity(),
            crate::support::delegate_started("s_child"),
        );
        let host = crate::delegate::tests::test_rig::test_host(
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        runner.set_hosted(host, "c_hosted_fixture".into(), 0);
        let (events_tx, events_rx) = mpsc::sync_channel(4);
        let (done_tx, done_rx) = mpsc::channel();
        let started = Arc::clone(&self.runner_started);
        thread::spawn(move || {
            started.store(true, Ordering::Relaxed);
            runner.drive_host(events_rx, finish);
            let _sent = done_tx.send(());
        });
        (events_tx, done_rx)
    }

    fn start_hosted(
        &self,
        after: Option<u64>,
    ) -> (
        mpsc::SyncSender<contract::keeper::HostEvent>,
        mpsc::Receiver<()>,
    ) {
        let script = Arc::clone(&self.script);
        let watch: Watch = Arc::new(
            move |id: &SessionId, after: Option<u64>, on_line: &mut dyn FnMut(&Envelope)| {
                script.watch(id, after, on_line)
            },
        );
        self.start_hosted_with(after, watch)
    }

    fn start_timeout(
        &self,
        shell: &str,
        bound: Duration,
        cap: u64,
        after: Option<u64>,
        timeout: Option<Duration>,
        on_usage: Option<super::UsageForward>,
    ) -> (mpsc::Receiver<()>, Arc<Parker>) {
        let shell = shell.to_owned();
        let script = Arc::clone(&self.script);
        let watch = Arc::new(
            move |id: &SessionId, after: Option<u64>, on_line: &mut dyn FnMut(&Envelope)| {
                script.watch(id, after, on_line)
            },
        );
        let events = self.events.clone();
        let launch: Launch = Arc::new(move |_: &Launched| {
            let mut command = Command::new("sh");
            command.args(["-c", shell.as_str()]);
            command
        });
        let (runner, stop) = Runner::new(
            self.job.clone(),
            SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
            events.clone(),
            Arc::clone(&self.clock) as Arc<dyn contract::clock::Clock>,
            bound,
            cap,
            watch,
            after,
            timeout,
            on_usage,
            self.timing.clone(),
        );
        let timeline = runner.timeline();
        *self.timeline.lock().unwrap() = Some(Arc::clone(&timeline));
        let runner = runner.with_worktree(self.worktree_run.lock().unwrap().take());
        let launched = Launched {
            worktree: None,
            depth: 1,
            session_id: SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
            job_id: self.job.clone(),
            parent: SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID"),
            prompt: "hi".into(),
            workspace: self.events.parent().unwrap().to_path_buf(),
            added: Vec::new(),
            run_layer: Vec::new(),
            reviewer_enabled: true,
            sandbox: Vec::new(),
            start: Start::Fresh(Fresh::Spawn {
                model: "fake/m".into(),
                credential: None,
            }),
        };
        let (child, listing) = runner.spawn(&launch, &launched).unwrap();
        let (_started, finish) = self.registry.open_started(
            self.job.clone(),
            "delegate_spawn".into(),
            "scan".into(),
            events.to_string_lossy().into_owned(),
            stop,
            crate::support::identity(),
            crate::support::delegate_started(&self.job.0),
        );
        let park = Arc::clone(&runner.park);
        let (done, waited) = mpsc::channel();
        let started = Arc::clone(&self.runner_started);
        thread::spawn(move || {
            started.store(true, Ordering::Relaxed);
            runner.drive(child, Some(listing), finish);
            let _sent = done.send(());
        });
        (waited, park)
    }
}

fn record_driver_advance(
    timeline: &Arc<Mutex<super::Timeline>>,
    clock: &FakeClock,
    fake_delta: Duration,
    park_until: Option<Instant>,
) {
    super::lock(timeline).record(
        clock.now(),
        TimelineEventKind::DriverAdvanced {
            fake_delta,
            park_until,
        },
    );
}

fn record_driver_zero_wake(
    timeline: &Arc<Mutex<super::Timeline>>,
    clock: &FakeClock,
    horizon: Option<Instant>,
) {
    super::lock(timeline).record(clock.now(), TimelineEventKind::DriverZeroWake { horizon });
}

fn pause_after_host_retry_baseline(job_id: &JobId) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached_tx, reached_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    super::AFTER_HOST_RETRY_BASELINE.lock().unwrap().push((
        job_id.clone(),
        Box::new(move || {
            let _sent = reached_tx.send(());
            let _released = release_rx.recv();
        }),
    ));
    (reached_rx, release_tx)
}

fn pause_after_child_reap() -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached_tx, reached_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let previous = super::AFTER_CHILD_REAP
        .lock()
        .unwrap()
        .replace(Box::new(move || {
            let _sent = reached_tx.send(());
            let _released = release_rx.recv();
        }));
    assert!(previous.is_none(), "one child-reap pause per test");
    (reached_rx, release_tx)
}

fn pause_before_host_watch_decision(job_id: &JobId) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached_tx, reached_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    super::BEFORE_HOST_WATCH_DECISION.lock().unwrap().push((
        job_id.clone(),
        Box::new(move || {
            let _sent = reached_tx.send(());
            let _released = release_rx.recv();
        }),
    ));
    (reached_rx, release_tx)
}

#[track_caller]
fn host_poll(rig: &Rig, until: Instant) {
    assert!(
        rig.clock
            .await_parked(until, Deadline::after(MUST_SUCCEED_WITHIN)),
        "the hosted runner reaches its poll at {until:?}; now={:?}, parked={:?}",
        rig.clock.now(),
        rig.clock.parked()
    );
}

fn advance_host_poll(rig: &Rig, until: Instant) {
    let fake_delta = until.duration_since(rig.clock.now());
    rig.clock.advance_when_parked(
        Some(until),
        None,
        fake_delta,
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    record_driver_advance(&rig.timeline_handle(), &rig.clock, fake_delta, Some(until));
}

fn advance_next_host_park(rig: &Rig, done: &mpsc::Receiver<()>) -> bool {
    let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
    loop {
        match done.try_recv() {
            Ok(()) => return true,
            Err(mpsc::TryRecvError::Disconnected) => {
                panic!("hosted runner exits without panicking")
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if let Some(until) = park_ahead(&rig.clock) {
            let now = rig.clock.now();
            let pause = deadline.left().min(Duration::from_millis(50));
            let fake_delta = until.duration_since(now);
            if rig
                .clock
                .try_advance_when_parked(Some(until), None, fake_delta, pause)
                .is_ok()
            {
                record_driver_advance(&rig.timeline_handle(), &rig.clock, fake_delta, Some(until));
                return false;
            }
        }
        assert!(
            deadline.left() > Duration::ZERO,
            "the hosted runner reaches a park to observe its exit"
        );
        thread::yield_now();
    }
}

fn finish_hosted(
    rig: &Rig,
    events: mpsc::SyncSender<contract::keeper::HostEvent>,
    done: mpsc::Receiver<()>,
) {
    events
        .send(contract::keeper::HostEvent::Exit(contract::keeper::Exit {
            code: Some(0),
            signal: None,
            timed_out: false,
            output_cap: false,
            stopped: false,
            output_write_failure: None,
        }))
        .unwrap();
    if !advance_next_host_park(rig, &done) {
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&done)
            .expect("hosted runner reports and exits");
    }
}

/// The runner's park when it lies ahead of `now()`, otherwise `None`.
/// Never blocks and never moves the clock: the caller advances only from
/// the returned `until` (`docs/testing.md`, "Waits and timeouts": a test
/// advances a fake clock only after a signal that the code under test is
/// waiting on that clock). Panics naming `parked()` when more than one
/// thread is parked or a park has no deadline: the runner is the only
/// thread that parks on the rig's clock in these tests.
fn park_ahead(clock: &FakeClock) -> Option<std::time::Instant> {
    let parked = clock.parked();
    if parked.len() > 1 {
        panic!("expected the runner's single park, saw parked={parked:?}");
    }
    match parked.into_iter().next() {
        None => None,
        Some(None) => panic!("the runner parked with no deadline; parked=[None]"),
        Some(Some(until)) => {
            let now = clock.now();
            (until > now).then_some(until)
        }
    }
}

/// The first notice the runner sends. A scoped driver thread advances the
/// fake clock only from the runner's own park (`docs/testing.md`, "Waits
/// and timeouts"): a park at most one poll ahead moves time to its
/// `until`; a park further ahead is the drain wait and is never advanced,
/// because the drain's end wakes the runner itself; with no park ahead
/// the driver yields. The test thread's single `Deadline` receive
/// is the wall-clock deadline for the whole wait, driver included
/// (`docs/testing.md`, "Waits and timeouts": every wait has a deadline on
/// the wall clock). The stop flag is set on every outcome of that
/// receive, before the result is inspected, so the driver always ends
/// within `fakes::MUST_SUCCEED_WITHIN` and the scope never outlives the wait.
#[track_caller]
fn reported(rig: &Rig) -> contract::inbox::JobNotice {
    reported_before(rig, None)
}

/// The phases a runner wait reached, for an expiry to report: the wall
/// time the wait's own deadline spent, whether the runner thread started,
/// how many watch calls ran, and where the fake clock is parked. The
/// phases read in order: a thread that never started starved before the
/// test's logic began, while a started thread with no watch call and no
/// park never reached its first watch or park. The elapsed time comes
/// from the wait's own deadline, never from a fresh clock read.
fn expiry_diagnostic(deadline: &Deadline, rig: &Rig) -> String {
    let timeline = rig.timeline_output();
    expiry_diagnostic_parts(
        deadline,
        rig.runner_started.load(Ordering::Relaxed),
        rig.script.calls().len(),
        rig.clock.now(),
        &rig.clock.parked(),
        &timeline,
    )
}

/// [`expiry_diagnostic`] from the rig's `Sync` pieces, for the scoped
/// clock-driver thread: it cannot borrow the rig itself, because the
/// rig's inbox receiver is not `Sync`.
fn expiry_diagnostic_parts(
    deadline: &Deadline,
    started: bool,
    watch_calls: usize,
    now: Instant,
    parked: &[Option<Instant>],
    timeline: &str,
) -> String {
    let elapsed = MUST_SUCCEED_WITHIN.saturating_sub(deadline.left());
    format!(
        "elapsed={elapsed:?} runner_started={started} watch_calls={watch_calls} now={now:?} parked={parked:?}{timeline}"
    )
}

#[test]
fn the_expiry_diagnostic_names_elapsed_start_and_progress() {
    let diagnostic_rig = rig(Vec::new());
    let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
    let fresh = expiry_diagnostic(&deadline, &diagnostic_rig);
    assert!(
        fresh.contains("runner_started=false"),
        "an unstarted runner reads as starved before its thread ran: {fresh}"
    );
    assert!(
        fresh.contains("watch_calls=0"),
        "no watch call ran yet: {fresh}"
    );
    assert!(
        fresh.contains("elapsed="),
        "the wait names its wall time: {fresh}"
    );
    diagnostic_rig.runner_started.store(true, Ordering::Relaxed);
    let started = expiry_diagnostic(&deadline, &diagnostic_rig);
    assert!(
        started.contains("runner_started=true"),
        "a started runner reads as past thread start: {started}"
    );

    let runner_rig = rig(vec![WatchReply::Exited(vec![fiber_exited_line(
        1, "Done.",
    )])]);
    let line = json_line(1, "Done.");
    let done = runner_rig.start(&format!("printf '%s\\n' '{line}'; exit 0"), BOUND, 1024);
    let notice = reported(&runner_rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("the runner returns after reporting");
    let timeline = runner_rig
        .timeline
        .lock()
        .unwrap()
        .clone()
        .expect("the rig retains the runner's timeline");
    let timeline = format!("{}", timeline.lock().unwrap());
    assert!(
        timeline.contains("RunnerStarted"),
        "runner start is recorded: {timeline}"
    );
    assert!(
        timeline.contains("LeaderReaped"),
        "leader reap is recorded: {timeline}"
    );
    assert!(
        timeline.contains("ReportSent"),
        "report send is recorded: {timeline}"
    );
    assert!(
        expiry_diagnostic(&deadline, &runner_rig).contains("timeline:"),
        "an expired wait appends its timeline"
    );
    assert!(
        timeline.contains("[wall +"),
        "wall stamps are rendered: {timeline}"
    );
    assert!(
        timeline.contains("[fake "),
        "fake stamps are rendered: {timeline}"
    );
}

#[test]
fn failure_timeline_stays_bounded() {
    let clock = FakeClock::new();
    let mut timeline = Timeline::new();
    for _ in 0..=TIMELINE_EVENT_LIMIT {
        timeline.record(clock.now(), TimelineEventKind::WatchLaunched);
    }

    assert!(
        timeline.events.len() <= TIMELINE_EVENT_LIMIT,
        "the delegate timeline stays bounded (`docs/performance.md`, \"What a budget covers\")"
    );
}

#[test]
fn runner_started_survives_timeline_eviction() {
    let clock = FakeClock::new();
    let mut timeline = Timeline::new();
    timeline.record(clock.now(), TimelineEventKind::RunnerStarted);
    for _ in 0..=TIMELINE_EVENT_LIMIT {
        timeline.record(
            clock.now(),
            TimelineEventKind::DriverAdvanced {
                fake_delta: Duration::ZERO,
                park_until: None,
            },
        );
    }

    let output = format!("{timeline}");
    assert!(
        output.contains("RunnerStarted"),
        "the retained timeline keeps the runner start marker: {output}"
    );
    assert!(
        timeline.events.len() <= TIMELINE_EVENT_LIMIT,
        "the delegate timeline stays bounded (`docs/performance.md`, \"What a budget covers\")"
    );
}

#[test]
fn zero_wake_storm_coalesces_and_keeps_surrounding_events() {
    let clock = FakeClock::new();
    let horizon = Some(clock.now() + Duration::from_secs(1));
    let mut timeline = Timeline::new();
    timeline.record(clock.now(), TimelineEventKind::WatchLaunched);
    timeline.record(clock.now(), TimelineEventKind::SocketExitFolded);
    for _ in 0..300 {
        timeline.record(clock.now(), TimelineEventKind::DriverZeroWake { horizon });
    }
    timeline.record(clock.now(), TimelineEventKind::RunnerStarted);

    let output = format!("{timeline}");
    assert_eq!(
        output.matches("DriverZeroWake").count(),
        1,
        "the run is one record: {output}"
    );
    assert!(
        output.contains("DriverZeroWake") && output.contains("×300"),
        "the kept wake counts all 300 wakes: {output}"
    );
    for marker in ["WatchLaunched", "SocketExitFolded", "RunnerStarted"] {
        assert!(
            output.contains(marker),
            "the events around the run survive ({marker}): {output}"
        );
    }
    assert_eq!(timeline.events.len(), 4, "the run takes one slot: {output}");
}

#[test]
fn lone_zero_wake_renders_without_a_count() {
    let clock = FakeClock::new();
    let mut timeline = Timeline::new();
    timeline.record(
        clock.now(),
        TimelineEventKind::DriverZeroWake { horizon: None },
    );

    let output = format!("{timeline}");
    assert!(
        output.contains("DriverZeroWake") && !output.contains('×'),
        "a single wake renders bare, with no count: {output}"
    );
}

#[test]
fn zero_wake_run_ends_on_other_record_or_other_horizon() {
    let clock = FakeClock::new();
    let first = Some(clock.now() + Duration::from_secs(1));
    let second = Some(clock.now() + Duration::from_secs(2));
    let mut timeline = Timeline::new();
    let wake = |horizon| TimelineEventKind::DriverZeroWake { horizon };
    for kind in [
        wake(first),
        wake(first),
        wake(second),
        wake(second),
        TimelineEventKind::WatchLaunched,
        wake(second),
    ] {
        timeline.record(clock.now(), kind);
    }

    let output = format!("{timeline}");
    assert_eq!(
        timeline.events.len(),
        4,
        "a new horizon or another record starts a new run: {output}"
    );
    assert_eq!(
        output.matches("×2").count(),
        2,
        "each two-wake run counts its own wakes: {output}"
    );
}

/// Takes the runner's report with one wall-clock deadline for the whole
/// wait, failing at the caller's line: `#[track_caller]` reports the
/// test's line, which the `thread::scope` closure below cannot. `expiry`
/// names the wait that never reported. `DelegateUsage` deliveries the
/// watcher's tap forwards ahead of the report are stashed in `usages`
/// and the take loops past them until the `Job` notice arrives.
#[track_caller]
fn take_report(
    rig: &Rig,
    stop: &AtomicBool,
    expiry: &str,
    usages: &mut Vec<(SessionId, String)>,
) -> contract::inbox::JobNotice {
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    loop {
        match deadline.recv(&rig.inbox) {
            Ok(Delivery::Job(notice)) => {
                stop.store(true, Ordering::Relaxed);
                return notice;
            }
            Ok(Delivery::DelegateUsage { session, line }) => {
                usages.push((session, line.generation_id.0.clone()));
            }
            Ok(other) => {
                stop.store(true, Ordering::Relaxed);
                panic!("expected the runner's report, got {other:?}");
            }
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                panic!("{expiry}; {}", expiry_diagnostic(&deadline, rig));
            }
        }
    }
}

/// Advances the fake clock only from the runner's own park, until `stop`
/// is set or `deadline` runs out (`docs/testing.md`, "Waits and timeouts":
/// a test advances a fake clock only after a signal that the code under
/// test is waiting on that clock). A park at or past `horizon` wakes the
/// runner with a zero advance, which moves no time but wakes every
/// subscriber; `None` advances every park at most one poll ahead. The
/// test thread's single `Deadline` receive is the wall-clock deadline for
/// the whole wait, driver included. The stop flag is set on every outcome
/// of that receive, before the result is inspected, so the driver always
/// ends within `deadline` and the scope never outlives the wait. On
/// expiry the panic carries the wait's elapsed wall time and reached
/// phases, so a recurrence tells starvation before the runner started
/// from a runner that never reached its first watch or park.
fn drive_runner_clock(
    stop: &AtomicBool,
    clock: &Arc<FakeClock>,
    script: &Arc<Script>,
    started: &Arc<AtomicBool>,
    timeline: &Arc<Mutex<super::Timeline>>,
    deadline: &Deadline,
    horizon: Option<std::time::Instant>,
) {
    let mut carried: Option<Instant> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if deadline.left().is_zero() {
            let timeline = format!("\ntimeline:\n{}", super::lock(timeline));
            panic!(
                "the runner did not report; {}",
                expiry_diagnostic_parts(
                    deadline,
                    started.load(Ordering::Relaxed),
                    script.calls().len(),
                    clock.now(),
                    &clock.parked(),
                    &timeline,
                )
            );
        }
        let mut candidate = carried.take();
        if candidate.is_some_and(|watched| watched <= clock.now()) {
            candidate = None;
        }
        match candidate.or_else(|| park_ahead(clock)) {
            Some(until) => {
                if horizon.is_some_and(|horizon| until >= horizon) {
                    // Fake time never reaches `horizon`: a zero
                    // advance wakes the parked pass without moving
                    // time, staying short of the park.
                    match try_step(clock, until, Duration::ZERO) {
                        Step::Moved => record_driver_zero_wake(timeline, clock, horizon),
                        Step::NoPark => {}
                        Step::Next(watched) => {
                            carried = Some(watched);
                        }
                    }
                } else {
                    let now = clock.now();
                    match until.checked_duration_since(now) {
                        Some(gap) if gap <= super::POLL => match try_step(clock, until, gap) {
                            Step::Moved => {
                                record_driver_advance(timeline, clock, gap, Some(until));
                            }
                            Step::NoPark => {}
                            Step::Next(watched) => {
                                carried = Some(watched);
                            }
                        },
                        _ => thread::yield_now(),
                    }
                }
            }
            None => thread::yield_now(),
        }
    }
}

/// `reported` with a horizon: fake time never reaches `horizon`. A park
/// at or past it wakes the runner with a zero advance, which moves no
/// time but wakes every subscriber, so a leader whose stdout EOF beat its
/// zombie state is still reaped on a later pass (`docs/testing.md`,
/// "Waits and timeouts": deadlines are hang guards, never timing
/// assertions; no timing is asserted here).
#[track_caller]
fn reported_before(rig: &Rig, horizon: Option<std::time::Instant>) -> contract::inbox::JobNotice {
    reported_with_usage_before(rig, horizon).0
}

/// [`reported_before`], also collecting the `DelegateUsage` deliveries
/// the watcher's tap forwards ahead of the runner's report: one scoped
/// clock driver and one shared take serve both.
#[track_caller]
fn reported_with_usage_before(
    rig: &Rig,
    horizon: Option<std::time::Instant>,
) -> (contract::inbox::JobNotice, Vec<(SessionId, String)>) {
    let stop = Arc::new(AtomicBool::new(false));
    let clock = Arc::clone(&rig.clock);
    let script = Arc::clone(&rig.script);
    let started = Arc::clone(&rig.runner_started);
    let timeline = rig.timeline_handle();
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    thread::scope(|scope| {
        scope.spawn(|| {
            drive_runner_clock(
                &stop, &clock, &script, &started, &timeline, &deadline, horizon,
            )
        });
        let mut usages = Vec::new();
        let notice = take_report(rig, &stop, "the runner did not report", &mut usages);
        (notice, usages)
    })
}

/// The loop advances only to a park the runner owns, and the drain wait
/// is recognised by distance, not by an exact bound: an ordinary poll
/// parks at most one interval ahead, so a park further ahead is the drain
/// wait. A scoped driver thread does the advancing; the test thread's
/// single receive is the wall-clock deadline for the whole wait, so a
/// runner that never reaches the drain fails the test instead of hanging
/// it. The `AFTER_DRAIN_DEADLINE` hook is a pause point between the drain
/// deadline's computation and its first park: it signals `reached`, then
/// blocks until `release`. On that signal the driver advances the clock
/// 1 s, then releases the hook, so the move lands between computation and
/// registration with the driver as the clock's only mover.
#[track_caller]
fn wake_until_draining(
    clock: &Arc<FakeClock>,
    timeline: &Arc<Mutex<super::Timeline>>,
    _bound: Duration,
    reached: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
) {
    let stop = Arc::new(AtomicBool::new(false));
    let driver_stop = Arc::clone(&stop);
    let driver_clock = Arc::clone(clock);
    let driver_timeline = Arc::clone(timeline);
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let (done_tx, done_rx) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(move || {
            let mut carried: Option<Instant> = None;
            loop {
                if driver_stop.load(Ordering::Relaxed) {
                    return;
                }
                if deadline.left().is_zero() {
                    panic!(
                        "the runner did not reach the drain wait; now={:?} parked={:?}",
                        driver_clock.now(),
                        driver_clock.parked()
                    );
                }
                // Each pass first checks the pause-point signal. One thread
                // moves the clock, so this raw move and the helper move
                // below never overlap.
                if reached.try_recv().is_ok() {
                    // Held runner parks nowhere; testing.md "Waits and timeouts" binds helper advances to a named park, so this raw advance is the one move made while the runner holds at the pause point.
                    #[allow(
                        clippy::disallowed_methods,
                        reason = "no code under test waits on the clock (ruling 6179406086)"
                    )]
                    driver_clock.advance(Duration::from_secs(1));
                    record_driver_advance(
                        &driver_timeline,
                        &driver_clock,
                        Duration::from_secs(1),
                        None,
                    );
                    let _sent = release.send(());
                    continue;
                }
                let mut candidate = carried.take();
                if candidate.is_some_and(|watched| watched <= driver_clock.now()) {
                    candidate = None;
                }
                match candidate.or_else(|| park_ahead(&driver_clock)) {
                    Some(until) => match until.checked_duration_since(driver_clock.now()) {
                        Some(gap) if gap > super::POLL => {
                            let _sent = done_tx.send(());
                            return;
                        }
                        Some(gap) => match try_step(&driver_clock, until, gap) {
                            Step::Moved => record_driver_advance(
                                &driver_timeline,
                                &driver_clock,
                                gap,
                                Some(until),
                            ),
                            Step::NoPark => {}
                            Step::Next(watched) => {
                                carried = Some(watched);
                            }
                        },
                        None => thread::yield_now(),
                    },
                    None => thread::yield_now(),
                }
            }
        });
        match deadline.recv(&done_rx) {
            Ok(()) => {
                stop.store(true, Ordering::Relaxed);
            }
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                panic!(
                    "the runner did not reach the drain wait; now={:?} parked={:?}",
                    clock.now(),
                    clock.parked()
                );
            }
        }
    });
}

/// A FIFO `shell` blocks reading until the test writes. Short-lived and
/// stdio-null, so it holds no harness pipe even briefly.
fn fifo(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fakes::fifo(&path);
    path
}

/// Releases a child blocked reading `fifo`, without ever blocking: a
/// non-blocking open pairs with a waiting reader and fails fast with no
/// reader at all, so a write to a dead child's fifo fails the test
/// instead of hanging it. A starting child may not have opened yet; the
/// retries absorb that within a wall-clock bound.
#[track_caller]
fn release_fifo(fifo: &std::path::Path, bytes: &[u8]) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let fifo = fifo.to_path_buf();
    let bytes = bytes.to_vec();
    within(
        "a reader opens the fifo",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            loop {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
                    .open(&fifo)
                {
                    Ok(mut fifo) => {
                        fifo.write_all(&bytes)
                            .expect("a few bytes always fit the pipe");
                        return;
                    }
                    Err(source)
                        if source.raw_os_error()
                            == Some(rustix::io::Errno::NXIO.raw_os_error()) =>
                    {
                        thread::yield_now();
                    }
                    Err(source) => panic!("opening {fifo:?} for writing failed: {source}"),
                }
            }
        },
    );
}

/// A pid `shell` wrote to `pid`: the leader's, or a member's.
#[track_caller]
fn pid_in_file(pid: &std::path::Path) -> u32 {
    let pid = pid.to_path_buf();
    within(
        "the leader writes its pid",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            loop {
                let Ok(text) = std::fs::read_to_string(&pid) else {
                    thread::yield_now();
                    continue;
                };
                let Ok(pid) = text.trim().parse() else {
                    thread::yield_now();
                    continue;
                };
                return pid;
            }
        },
    )
}

/// Waits until the fake watch ran `n` times, under one wall-clock
/// deadline that only guards against a hang. It never moves the clock:
/// a caller that needs time to pass advances it itself.
fn wait_calls(rig: &Rig, n: usize) {
    assert!(
        rig.script.await_calls(n, fakes::MUST_SUCCEED_WITHIN),
        "the watch was not called {n} times"
    );
}

/// Waits until the scripted watch folded `n` deliveries: each `Closed`
/// or `Exited` call sends after `on_line` returned, so the fold already
/// ran. One wall-clock deadline covers all receives, so a missing fold
/// fails the test instead of hanging it.
#[track_caller]
fn wait_folded(rig: &Rig, n: usize) {
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let folded = rig.script.folded_rx.lock().unwrap();
    for _ in 0..n {
        deadline.recv_or_fail(&folded, "the watch to fold its lines");
    }
}

#[test]
fn live_finish_reports_a_successfully_created_delegate_branch() {
    let mut lines = branch_call_lines();
    lines.push(fiber_exited_line(4, "Done."));
    let rig = rig(vec![WatchReply::Exited(lines)]);
    let fifo = fifo(rig._dir.path(), "delegate-branch-release");
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    let shell = format!("read _ < '{}'; exit 0", fifo.display());
    rig.start(&shell, BOUND, 1024);
    wait_folded(&rig, 1);
    release_fifo(&fifo, b"go\n");

    let notice = reported(&rig);
    assert_eq!(
        notice
            .delegate
            .as_ref()
            .and_then(|finish| finish.branches.clone()),
        Some(vec!["feat".into()])
    );
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn hosted_finish_reports_a_successfully_created_delegate_branch() {
    let mut lines = branch_call_lines();
    lines.push(fiber_exited_line(4, "Done."));
    let rig = rig(vec![WatchReply::Exited(lines)]);
    let (events, done) = rig.start_hosted(None);
    wait_calls(&rig, 1);
    wait_folded(&rig, 1);
    finish_hosted(&rig, events, done);

    let notice = reported(&rig);
    assert_eq!(
        notice
            .delegate
            .as_ref()
            .and_then(|finish| finish.branches.clone()),
        Some(vec!["feat".into()])
    );
}

#[test]
fn a_missing_delegate_log_still_reports_an_empty_finish() {
    let rig = rig(vec![]);
    let watchdog = Watchdog::matching("fiber-delegate-missing-branch-log");
    rig.start(": fiber-delegate-missing-branch-log; exit 0", BOUND, 1024);

    let notice = reported(&rig);
    let finish = notice
        .delegate
        .expect("missing log does not suppress delegate_finished");
    assert_eq!(finish.branches, None);
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

/// Every delivered line is already in the output file when its fold
/// runs: `on_line` reads the file at the exact point of the fold, on the
/// test's own thread, so the order is program order inside `emit`, not a
/// race. The second line proves the file grows line by line.
#[test]
fn a_delivered_line_is_in_the_output_file_before_its_fold() {
    let dir = TempDir::new("fiber-script-persist-order");
    let clock = FakeClock::new();
    let output_path = dir.path().join("output.jsonl");
    let lines = vec![
        envelope(1, "turn_completed", serde_json::json!({})),
        fiber_exited_line(2, "Done."),
    ];
    let script = Script::scripted(&clock, vec![WatchReply::Exited(lines)], output_path.clone());
    let mut folds = Vec::new();
    script
        .watch(
            &SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
            None,
            &mut |line: &Envelope| {
                folds.push(serde_json::to_string(line).unwrap());
                let mut want = String::new();
                for folded in &folds {
                    want.push_str(folded);
                    want.push('\n');
                }
                let text = std::fs::read_to_string(&output_path).unwrap_or_default();
                assert_eq!(text, want, "the file holds every line delivered so far");
            },
        )
        .expect("the watch delivers both lines");
}

/// The folded signal comes after `on_line` returns: the test sees the
/// watcher thread enter `on_line`, finds the fold still unsent, releases
/// it, and only then receives the fold. This pins the order `wait_folded`
/// synchronises on: the fold is sent after the delivery loop, never
/// before it (`docs/testing/fakes.md`, "Fakes").
#[test]
fn the_folded_signal_comes_after_on_line_returns() {
    let dir = TempDir::new("fiber-script-fold-order");
    let clock = FakeClock::new();
    let output_path = dir.path().join("output.jsonl");
    let script = Script::scripted(
        &clock,
        vec![WatchReply::Exited(vec![fiber_exited_line(1, "Done.")])],
        output_path,
    );
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    std::thread::scope(|s| {
        let watching = Arc::clone(&script);
        s.spawn(move || {
            let mut on_line = |_line: &Envelope| {
                entered_tx.send(()).unwrap();
                Deadline::after(MUST_SUCCEED_WITHIN)
                    .recv_or_fail(&release_rx, "the test to release on_line");
            };
            watching
                .watch(
                    &SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
                    None,
                    &mut on_line,
                )
                .expect("the watch delivers its line");
        });
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&entered_rx, "the watch to reach on_line");
        assert!(
            script.folded_rx.lock().unwrap().try_recv().is_err(),
            "the fold waits for on_line to return"
        );
        release_tx.send(()).unwrap();
        let folded = script.folded_rx.lock().unwrap();
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&folded, "the watch to fold after on_line returned");
    });
}

/// One owned trace record: the op and the subject the probe cloned off
/// the seam's borrowed payload before boxing its guard.
#[derive(Debug, PartialEq, Eq)]
enum OwnedName {
    Tool(String),
    Job(JobId),
}

/// The channel-only probe beside the order test: it takes the seam's
/// payload, clones it into an owned record before boxing, and sends that
/// record on its guard's drop. The record path touches no registry lock.
fn probe_timing(tx: mpsc::Sender<(Op, Option<OwnedName>)>) -> Timing {
    Arc::new(
        move |op: Op, name: Option<TimingName>, _started: Option<Instant>| {
            let owned = name.map(|name| match name {
                TimingName::Tool(tool) => OwnedName::Tool(tool.to_owned()),
                TimingName::Job(job) => OwnedName::Job(job.clone()),
            });
            let tx = tx.clone();
            Some(Box::new(ProbeGuard { op, owned, tx }) as Box<dyn Send>)
        },
    )
}

struct ProbeGuard {
    op: Op,
    owned: Option<OwnedName>,
    tx: mpsc::Sender<(Op, Option<OwnedName>)>,
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        let _sent = self.tx.send((self.op, self.owned.take()));
    }
}

/// Asserts the order `docs/state.md` ("Diagnostic logs") promises for one
/// job id: `jobs.receive` precedes `jobs.deliver`, paired by `job`.
fn assert_receive_then_deliver(
    receive: &(Op, Option<OwnedName>),
    deliver: &(Op, Option<OwnedName>),
    job: &JobId,
) {
    assert_eq!(
        receive.0,
        Op::JobsReceive,
        "the watcher trace fires first: {receive:?}"
    );
    assert_eq!(
        deliver.0,
        Op::JobsDeliver,
        "the runner trace fires second: {deliver:?}"
    );
    assert_eq!(
        receive.1,
        Some(OwnedName::Job(job.clone())),
        "the receive names the job: {receive:?}"
    );
    assert_eq!(
        deliver.1,
        Some(OwnedName::Job(job.clone())),
        "the delivery names the same job: {deliver:?}"
    );
}

/// The watcher receives the delegate's exit before the runner delivers
/// it, paired by job id: the scripted watch yields one `fiber_exited`
/// line while the child still blocks on its fifo, so the reap cannot beat
/// the receive down the stdout fallback, which emits no receive. The two
/// probe records are separate waits with their own bounds: the receive is
/// taken before the release, the delivery after it.
#[test]
fn the_receive_and_deliver_traces_fire_in_order_for_one_exit() {
    let dir = TempDir::new("fiber-delegate-trace-order");
    let release = fifo(dir.path(), "release");
    let shell = format!("read _ < '{}'; exit 0", release.display());
    let mut rig = rig(vec![WatchReply::Exited(vec![fiber_exited_line(
        1, "Done.",
    )])]);
    // Backstop: kills the group if the test fails before the child exits.
    let watchdog = Watchdog::matching(&release.to_string_lossy());
    let (trace_tx, trace_rx) = mpsc::channel();
    rig.timing = Some(probe_timing(trace_tx));
    let (done, _park) = rig.start_timeout(&shell, BOUND, 1024, None, None, None);
    let stop = Arc::new(AtomicBool::new(false));
    let clock = Arc::clone(&rig.clock);
    let script = Arc::clone(&rig.script);
    let started = Arc::clone(&rig.runner_started);
    let timeline = rig.timeline_handle();
    thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
            drive_runner_clock(&stop, &clock, &script, &started, &timeline, &deadline, None);
        });
        // The watcher folds the scripted line while the child still
        // blocks: the receive lands with no reap in flight.
        let receive_deadline = Deadline::after(MUST_SUCCEED_WITHIN);
        let receive = receive_deadline.recv_or_fail(&trace_rx, "the watcher to receive the exit");
        // The fold signal lands after `on_line` returns, so the socket
        // store already ran: releasing now reaps down the socket path.
        wait_folded(&rig, 1);
        release_fifo(&release, b"go\n");
        let deliver_deadline = Deadline::after(MUST_SUCCEED_WITHIN);
        let deliver = deliver_deadline.recv_or_fail(&trace_rx, "the runner to deliver the exit");
        assert_receive_then_deliver(&receive, &deliver, &rig.job);
        stop.store(true, Ordering::Relaxed);
    });
    // The delivery proof is unchanged behaviour: the run completes as
    // before, with the delegate's text.
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("Done.".into())
    );
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("the runner returns after `fiber_exited`");
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

/// Wakes the runner through one refused-watch backoff: the runner parks
/// at `at`, the test advances `gap`, and the watch runs again
/// (`docs/testing.md`, "Waits and timeouts": a test advances a fake clock
/// only after a signal that the code under test is waiting on that
/// clock). The caller counts `at` cumulatively from the first call, with
/// backoff 50, 100, 200, 400, 800 ms, then 1 s.
fn wake_retry(rig: &Rig, at: std::time::Instant, gap: Duration, calls: usize) {
    assert!(
        rig.clock
            .await_parked(at, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the runner parks until {at:?}"
    );
    rig.clock.advance_when_parked(
        Some(at),
        None,
        gap,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    record_driver_advance(&rig.timeline_handle(), &rig.clock, gap, Some(at));
    wait_calls(rig, calls);
}

/// Waits until `shell` writes its readiness file: its traps are armed, so
/// a stop from here cannot land before them.
#[track_caller]
fn wait_ready(path: &std::path::Path) {
    let path = path.to_path_buf();
    within(
        "the child arms its traps",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            loop {
                if std::fs::read_to_string(&path).is_ok_and(|text| !text.trim().is_empty()) {
                    return;
                }
                thread::yield_now();
            }
        },
    );
}

fn ps_output(raw_status: i32, stdout: &str) -> std::process::Output {
    std::process::Output {
        status: std::process::ExitStatus::from_raw(raw_status),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

/// Checks a successful `ps` result for the wanted group and command columns.
fn sleeper_found(output: &std::process::Output, want: &str) -> bool {
    assert!(
        output.status.success(),
        "ps exited unsuccessfully: {}",
        output.status
    );
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().any(|line| {
        let mut columns = line.split_whitespace();
        columns.next() == Some(want) && columns.next() == Some("sleep")
    })
}

#[test]
fn sleeper_found_matches_the_wanted_group_and_sleep_command() {
    let output = ps_output(0, " 1234 sleep\n");
    assert!(sleeper_found(&output, "1234"));
}

#[test]
fn sleeper_found_is_false_when_the_group_or_command_differs() {
    let output = ps_output(0, " 9999 sleep\n 1234 sh\n");
    assert!(!sleeper_found(&output, "1234"));
}

#[test]
fn sleeper_found_rejects_unsuccessful_ps_status() {
    let status = std::process::ExitStatus::from_raw(1 << 8);
    let output = std::process::Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    let failure = std::panic::catch_unwind(|| sleeper_found(&output, "1234"))
        .expect_err("an unsuccessful ps result fails before it is read as absent");
    let message = failure
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| failure.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(
        message.contains(&status.to_string()),
        "the failure names the ps exit status: {message}"
    );
}

/// Waits until the group's sleeper is listed: the stop must land after
/// the grandchild's `sleep` exists, not just after its trap is armed;
/// without this the runner never reports. Lists every process with its
/// numeric group (`ps -g` is not portable: Linux selects sessions where
/// macOS selects groups) and matches the group and command columns.
#[track_caller]
fn wait_sleeper(pgid: u32) {
    let want = pgid.to_string();
    within(
        "the grandchild execs its sleeper",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            loop {
                let out = std::process::Command::new("ps")
                    .args(["-e", "-o", "pgid=,comm="])
                    .output()
                    .expect("ps lists the processes");
                if sleeper_found(&out, &want) {
                    return;
                }
                thread::yield_now();
            }
        },
    );
}

/// Waits, driving the fake clock, until `pgid` leaves the jobs list:
/// retirement runs on wakes. One wall-clock deadline covers the whole
/// wait (`docs/testing.md`, "Waits and timeouts"): the wait fails naming
/// the pgid instead of hanging. Each advance goes only to the retire
/// park's own `until` (`docs/testing.md`, "Waits and timeouts": a test
/// advances a fake clock only after a signal that the code under test is
/// waiting on that clock); with no park ahead the wait yields.
fn wait_retired(clock: &Arc<FakeClock>, timeline: &Arc<Mutex<super::Timeline>>, pgid: u32) {
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let mut carried: Option<Instant> = None;
    while listed(pgid) {
        if deadline.left().is_zero() {
            panic!(
                "pgid {pgid} retires; now={:?} parked={:?}\ntimeline:\n{}",
                clock.now(),
                clock.parked(),
                super::lock(timeline)
            );
        }
        let mut candidate = carried.take();
        if candidate.is_some_and(|watched| watched <= clock.now()) {
            candidate = None;
        }
        match candidate.or_else(|| park_ahead(clock)) {
            Some(until) => match until.checked_duration_since(clock.now()) {
                Some(gap) if gap <= super::POLL => match try_step(clock, until, gap) {
                    Step::Moved => {
                        record_driver_advance(timeline, clock, gap, Some(until));
                    }
                    Step::NoPark => {}
                    Step::Next(watched) => {
                        carried = Some(watched);
                    }
                },
                _ => thread::yield_now(),
            },
            None => thread::yield_now(),
        }
    }
}

/// How many SIGKILLs went to `pgid` so far.
fn kills(pgid: u32) -> usize {
    crate::delegate::group::sent_signals()
        .iter()
        .filter(|(signalled, signal)| {
            *signalled == pgid && *signal == rustix::process::Signal::KILL
        })
        .count()
}

#[test]
fn worktree_parent_releases_at_child_acknowledgement_or_failed_start_cleanup() {
    within(
        "worktree transfer",
        Deadline::after(MUST_SUCCEED_WITHIN),
        || {
            for acknowledged in [true, false] {
                let lines = if acknowledged {
                    vec![envelope(0, "session_started", serde_json::json!({}))]
                } else {
                    Vec::new()
                };
                let rig = rig(vec![WatchReply::Closed(lines)]);
                let _guard = Watchdog::matching(&rig._dir.path().display().to_string());
                let (release_tx, release_rx) = mpsc::channel();
                let released = Arc::new(AtomicBool::new(false));
                let release = Arc::clone(&released);
                let guard = super::WorktreeGuard::new(move || {
                    assert!(
                        !release.swap(true, Ordering::SeqCst),
                        "one release despite watcher/runner race"
                    );
                    release_tx.send(()).unwrap();
                });
                let ended = Arc::new(AtomicBool::new(false));
                let end = Arc::clone(&ended);
                let release = Arc::clone(&released);
                *rig.worktree_run.lock().unwrap() = Some(super::WorktreeRun {
                    end: super::EndWorktree {
                        path: rig.events.parent().unwrap().to_owned(),
                        branch: "fiber/s_child".into(),
                        base: Some("base".into()),
                        remove: true,
                    },
                    guard: Some(guard),
                    finish: Arc::new(move |record| {
                        assert!(release.load(Ordering::SeqCst), "release precedes finish");
                        assert!(record.remove);
                        assert_eq!(record.base.as_deref(), Some("base"));
                        end.store(true, Ordering::SeqCst);
                        contract::events::FinishedWorktree {
                            worktree: contract::shapes::Worktree {
                                path: record.path.to_string_lossy().into_owned(),
                                branch: record.branch,
                                repository: None,
                            },
                            dirty: true,
                        }
                    }),
                });
                // The child cannot exit until stopped: the runner holds its
                // stdin lifeline open (`docs/delegates.md`, "Lifetime").
                let shell = format!("# {}\nread line", rig._dir.path().display());
                let done = rig.start(&shell, BOUND, u64::MAX);
                wait_folded(&rig, 1);
                if acknowledged {
                    Deadline::after(MUST_SUCCEED_WITHIN)
                        .recv_or_fail(&release_rx, "parent release before child exit");
                } else {
                    assert!(
                        !released.load(Ordering::SeqCst),
                        "no acknowledgement keeps the parent share"
                    );
                }
                assert!(!ended.load(Ordering::SeqCst), "child is still alive");
                assert_eq!(
                    contract::jobs::Jobs::running(rig.registry.as_ref()).len(),
                    1
                );
                assert!(contract::jobs::Jobs::stop(rig.registry.as_ref(), &rig.job));
                let notice = reported(&rig);
                assert!(ended.load(Ordering::SeqCst), "finish precedes report");
                assert!(notice.delegate.unwrap().worktree.unwrap().dirty);
                if !acknowledged {
                    Deadline::after(MUST_SUCCEED_WITHIN)
                        .recv_or_fail(&release_rx, "failed-start release after child exit");
                }
                Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&done, "runner teardown");
            }
        },
    );
}

#[test]
fn an_unknown_kind_with_a_valid_usage_payload_is_not_adopted_forwarded_or_folded_as_exit() {
    let mut unknown_usage = usage_envelope(1, "g_future", Some(0.1));
    unknown_usage.kind = EventKind::Unknown("future_kind_é".into());
    assert_eq!(
        unknown_usage.kind(),
        EventKind::Unknown("future_kind_é".into())
    );
    let mut unknown_exit = fiber_exited_line(2, "Not an exit kind.");
    unknown_exit.kind = EventKind::Unknown("future_kind_é".into());
    assert_eq!(
        unknown_exit.kind(),
        EventKind::Unknown("future_kind_é".into())
    );
    let unknown_lines = [unknown_usage, unknown_exit];
    let dir = TempDir::new("fiber-unknown-job-kind");
    let output_path = dir.path().join("events.jsonl");
    let text = unknown_lines
        .iter()
        .map(|line| serde_json::to_string(line).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&output_path, format!("{text}\n")).unwrap();

    let released = Arc::new(AtomicBool::new(false));
    let guard_release = Arc::clone(&released);
    let guard = super::WorktreeGuard::new(move || {
        guard_release.store(true, Ordering::SeqCst);
    });
    let released_during_watch = Arc::clone(&released);
    let adopted = Arc::new(AtomicBool::new(false));
    let adopted_in_watch = Arc::clone(&adopted);
    let watch: Watch = Arc::new(move |_, _, on_line| {
        for line in &unknown_lines {
            on_line(line);
        }
        adopted_in_watch.store(
            released_during_watch.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        Ok(Watched::Closed)
    });

    let forwarded = Arc::new(Mutex::new(Vec::new()));
    let forwarded_from_watch = Arc::clone(&forwarded);
    let on_usage: super::UsageForward = Arc::new(move |_, line| {
        forwarded_from_watch
            .lock()
            .unwrap()
            .push(line.generation_id.0.clone());
    });
    let clock = FakeClock::new();
    let shared = Shared::new(Arc::clone(&clock) as Arc<dyn contract::clock::Clock>, BOUND);
    let fold = Arc::new(Mutex::new(Fold::default()));
    Watcher {
        watch,
        session_id: SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        after: None,
        fold: Arc::clone(&fold),
        shared: Arc::clone(&shared),
        cap: 1 << 20,
        clock: Arc::clone(&clock) as Arc<dyn contract::clock::Clock>,
        last_check: Arc::new(Mutex::new(None)),
        stat: Arc::new(|| 0),
        output_path,
        wake: Arc::new(Parker::new()),
        on_usage: Some(on_usage),
        worktree_guard: Some(guard),
        timeline: Arc::clone(&shared.timeline),
        timing: None,
        job_id: crate::registry::mint_job_id(),
    }
    .run();

    assert!(
        !adopted.load(Ordering::SeqCst),
        "unknown kind does not adopt the worktree"
    );
    assert!(
        forwarded.lock().unwrap().is_empty(),
        "unknown kind is not forwarded as usage"
    );
    let fold = fold.lock().unwrap();
    assert!(
        fold.last_seq.is_some(),
        "the watch folded the unknown lines"
    );
    assert!(fold.socket.is_none(), "unknown kind is not an exit result");
    assert_eq!(fold.result, Some(super::WatchResult::Retry));
}

#[test]
fn a_second_guard_release_waits_until_the_first_has_closed_the_share() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (approached_tx, approached_rx) = mpsc::channel::<()>();
    let guard = super::WorktreeGuard::new(move || {
        entered_tx.send(()).unwrap();
        let _released = release_rx.recv();
    });
    let watcher = guard.clone();
    let (done_tx, done_rx) = mpsc::channel();
    thread::scope(|scope| {
        // Drop the release sender before joining either releaser, including
        // on panic (`docs/testing.md`, "Waits and timeouts").
        let release_tx = release_tx;
        scope.spawn(move || watcher.release());
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&entered_rx, "watcher starts closing its share");
        scope.spawn(move || {
            approached_tx.send(()).unwrap();
            guard.release();
            done_tx.send(()).unwrap();
        });
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&approached_rx, "cleanup attempts its release");
        // No clock: the watcher is parked inside its close holding the
        // release lock, which only the sender below releases, so the
        // cleanup's send cannot have happened yet.
        assert!(
            done_rx.try_recv().is_err(),
            "cleanup cannot pass an unfinished release"
        );
        drop(release_tx);
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&done_rx, "cleanup observes the closed share");
    });
}

#[test]
fn worktree_guard_releases_once_across_clones_and_drop() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let guard = super::WorktreeGuard::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let watcher = guard.clone();
    guard.release();
    watcher.release();
    drop(guard);
    drop(watcher);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let counted = Arc::clone(&calls);
    let guard = super::WorktreeGuard::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let watcher = guard.clone();
    drop(guard);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a remaining handle keeps the hold"
    );
    drop(watcher);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn the_watch_flow_completes_with_the_delegate_text() {
    // The child prints the same line the watch delivers: whether the reap
    // or the watch wins the race, the fold sees one `fiber_exited`.
    let line = json_line(2, "Done.");
    let rig = rig(vec![WatchReply::Exited(vec![
        envelope(1, "turn_completed", serde_json::json!({})),
        fiber_exited_line(2, "Done."),
    ])]);
    // Backstop armed before the shell starts: the child exits on
    // its own in milliseconds; this only fires if a mutant strands it.
    let watchdog = Watchdog::matching("fiber-delegate-watch-flow");
    rig.start(
        &format!(": fiber-delegate-watch-flow; printf '%s\\n' '{line}'; exit 0"),
        BOUND,
        1024,
    );
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("Done.".into())
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_pre_session_error_fails_with_that_error() {
    // The production startup shape: `PreSessionExit` has no session
    // envelope around it, and carries no usage or final message. The
    // runner must preserve the child's own failure, not report a missing
    // result.
    let line = serde_json::to_string(&PreSessionExit::new(
        1,
        Failure {
            code: ErrorCode::InvalidArguments,
            message: "Bad model.".to_owned(),
            retry_after_ms: None,
            provider: None,
        },
    ))
    .unwrap();
    // Every watch is refused: the child failed before it could bind.
    let rig = rig(vec![]);
    // Backstop armed before the shell starts: the child exits on
    // its own in milliseconds; this only fires if a mutant strands it.
    let watchdog = Watchdog::matching("fiber-delegate-presession");
    rig.start(
        &format!(": fiber-delegate-presession; printf '%s\\n' '{line}'; exit 1"),
        BOUND,
        1024,
    );
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::InvalidArguments)
    );
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.message.clone()),
        Some("Bad model.".to_owned())
    );
    assert_eq!(
        notice
            .completed
            .process
            .as_ref()
            .and_then(|process| process.exit_code),
        Some(1)
    );
    // No final message was ever written: the finish carries no text.
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("".into())
    );
    // No model call ran before the failure: zero usage, not a copy of
    // some earlier run's totals.
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.usage.clone()),
        Some(Usage::default())
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_full_envelope_error_keeps_its_usage_and_final_message() {
    // The normal session shape keeps everything it wrote: a startup
    // normalization must never erase a real envelope's usage or text.
    let errored = FiberExited {
        exit_code: 1,
        usage: usage(),
        final_message: Some(FinalMessage {
            final_action_id: ActionId("a_1".into()),
            text: "almost".to_owned(),
        }),
        error: Some(Failure {
            code: ErrorCode::InvalidArguments,
            message: "Bad model.".to_owned(),
            retry_after_ms: None,
            provider: None,
        }),
        suspended_on: None,
        questions: None,
    };
    let line = serde_json::to_string(&envelope(
        1,
        "fiber_exited",
        serde_json::to_value(&errored).unwrap(),
    ))
    .unwrap();
    // Every watch is refused: the result must come through stdout.
    let rig = rig(vec![]);
    // Backstop armed before the shell starts: the child exits on
    // its own in milliseconds; this only fires if a mutant strands it.
    let watchdog = Watchdog::matching("fiber-delegate-full-envelope");
    rig.start(
        &format!(": fiber-delegate-full-envelope; printf '%s\\n' '{line}'; exit 1"),
        BOUND,
        1024,
    );
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::InvalidArguments)
    );
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("almost".into())
    );
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.usage.clone()),
        Some(usage())
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// Runs a child that prints `line` on stdout and exits `code` with
/// every watch refused, and returns its report: stdout is the only
/// verdict source, as for a child that failed before it could bind.
/// `marker` names the child, one per test, for its watchdog.
fn stdout_report(line: &str, code: i32, marker: &str) -> contract::inbox::JobNotice {
    let rig = rig(vec![]);
    // Backstop armed before the shell starts: the child exits on
    // its own in milliseconds; this only fires if a mutant strands it.
    let watchdog = Watchdog::matching(marker);
    rig.start(
        &format!(": {marker}; printf '%s\\n' '{line}'; exit {code}"),
        BOUND,
        1024,
    );
    let notice = reported(&rig);
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    notice
}

/// The report carries no verdict: the job ends without a result, and
/// keeps the process's own exit code.
fn assert_no_verdict(notice: &contract::inbox::JobNotice, code: i32) {
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::Indeterminate)
    );
    assert_eq!(
        notice
            .completed
            .process
            .as_ref()
            .and_then(|process| process.exit_code),
        Some(code)
    );
}

#[test]
fn a_session_line_of_another_kind_is_no_verdict() {
    let line =
        serde_json::to_string(&envelope(1, "turn_completed", serde_json::json!({}))).unwrap();
    let notice = stdout_report(&line, 1, "fiber-delegate-wrong-kind");
    assert_no_verdict(&notice, 1);
}

#[test]
fn a_non_object_stdout_line_is_no_verdict() {
    let notice = stdout_report("[1, 2, 3]", 1, "fiber-delegate-non-object");
    assert_no_verdict(&notice, 1);
}

#[test]
fn a_startup_line_without_its_error_is_no_verdict() {
    let notice = stdout_report(
        r#"{"kind":"fiber_exited","schema_version":1,"payload":{"exit_code":1}}"#,
        1,
        "fiber-delegate-no-error",
    );
    assert_no_verdict(&notice, 1);
}

#[test]
fn a_startup_line_without_its_exit_code_is_no_verdict() {
    let notice = stdout_report(
        r#"{"kind":"fiber_exited","schema_version":1,"payload":{"error":{"code":"invalid_arguments","message":"Bad model."}}}"#,
        1,
        "fiber-delegate-no-exit-code",
    );
    assert_no_verdict(&notice, 1);
}

#[test]
fn a_startup_line_with_a_string_exit_code_is_no_verdict() {
    let notice = stdout_report(
        r#"{"kind":"fiber_exited","schema_version":1,"payload":{"error":{"code":"invalid_arguments","message":"Bad model."},"exit_code":"1"}}"#,
        1,
        "fiber-delegate-string-exit-code",
    );
    assert_no_verdict(&notice, 1);
}

#[test]
fn a_startup_line_without_a_schema_version_is_no_verdict() {
    let notice = stdout_report(
        r#"{"kind":"fiber_exited","payload":{"error":{"code":"invalid_arguments","message":"Bad model."},"exit_code":1}}"#,
        1,
        "fiber-delegate-no-schema-version",
    );
    assert_no_verdict(&notice, 1);
}

#[test]
fn a_startup_line_of_another_kind_is_no_verdict() {
    let notice = stdout_report(
        r#"{"kind":"fiber_started","schema_version":1,"payload":{"error":{"code":"invalid_arguments","message":"Bad model."},"exit_code":1}}"#,
        1,
        "fiber-delegate-startup-wrong-kind",
    );
    assert_no_verdict(&notice, 1);
}

#[test]
fn an_unknown_startup_kind_is_no_verdict() {
    let notice = stdout_report(
        r#"{"kind":"future_startup_kind","schema_version":1,"payload":{"error":{"code":"invalid_arguments","message":"Bad model."},"exit_code":1}}"#,
        1,
        "fiber-delegate-startup-unknown-kind",
    );
    assert_no_verdict(&notice, 1);
}

#[test]
fn a_session_envelope_carrying_a_startup_payload_is_no_verdict() {
    // The same payload succeeds with no session identity, but a line
    // carrying one is judged as a session envelope or not at all: the
    // session shape requires usage the startup shape never writes, so
    // this is no verdict rather than a laundered startup error.
    let line = serde_json::to_string(&envelope(
        1,
        "fiber_exited",
        serde_json::json!({"error": {"code": "invalid_arguments", "message": "Bad model."}, "exit_code": 1}),
    ))
    .unwrap();
    let notice = stdout_report(&line, 1, "fiber-delegate-envelope-startup");
    assert_no_verdict(&notice, 1);
}

#[test]
fn an_unrelated_object_line_is_no_verdict() {
    let notice = stdout_report(r#"{"hello":"world"}"#, 1, "fiber-delegate-unrelated");
    assert_no_verdict(&notice, 1);
}

#[test]
fn a_startup_line_with_an_additive_field_still_fails() {
    // Unknown fields ride along: the startup verdict survives them.
    let notice = stdout_report(
        r#"{"kind":"fiber_exited","schema_version":1,"note":"added later","payload":{"error":{"code":"invalid_arguments","message":"Bad model."},"exit_code":1}}"#,
        1,
        "fiber-delegate-additive-field",
    );
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.message.clone()),
        Some("Bad model.".to_owned())
    );
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("".into())
    );
}

#[test]
fn the_last_stdout_verdict_wins() {
    let first = serde_json::to_string(&PreSessionExit::new(
        1,
        Failure {
            code: ErrorCode::InvalidArguments,
            message: "First.".to_owned(),
            retry_after_ms: None,
            provider: None,
        },
    ))
    .unwrap();
    let second = serde_json::to_string(&PreSessionExit::new(
        1,
        Failure {
            code: ErrorCode::InvalidArguments,
            message: "Second.".to_owned(),
            retry_after_ms: None,
            provider: None,
        },
    ))
    .unwrap();
    let rig = rig(vec![]);
    // Backstop armed before the shell starts: the child exits on
    // its own in milliseconds; this only fires if a mutant strands it.
    let watchdog = Watchdog::matching("fiber-delegate-last-wins");
    rig.start(
        &format!(
            ": fiber-delegate-last-wins; printf '%s\\n' '{first}'; printf '%s\\n' '{second}'; exit 1"
        ),
        BOUND,
        1024,
    );
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.message.clone()),
        Some("Second.".to_owned())
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn hosted_disconnect_before_exit_reports_indeterminate() {
    let rig = rig(Vec::new());
    let watch: Watch = Arc::new(
        |_: &SessionId, _: Option<u64>, _: &mut dyn FnMut(&Envelope)| {
            Err(io::Error::other("no delegate socket"))
        },
    );
    let (runner, _stop) = Runner::new(
        rig.job.clone(),
        SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        rig.events.clone(),
        Arc::clone(&rig.clock) as Arc<dyn contract::clock::Clock>,
        BOUND,
        1024,
        watch,
        None,
        None,
        None,
        None,
    );
    let (_started, finish) = rig.registry.open_started(
        rig.job.clone(),
        "delegate_spawn".into(),
        "fixture".into(),
        rig.events.to_string_lossy().into_owned(),
        contract::jobs::Stop(Box::new(|| {})),
        crate::support::identity(),
        crate::support::delegate_started("s_child"),
    );
    let (tx, events) = mpsc::sync_channel(1);
    drop(tx);
    let host = crate::delegate::tests::test_rig::test_host(
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    runner.set_hosted(host, "c_disconnected".into(), 0);
    runner.drive_host(events, finish);
    let Delivery::Job(notice) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rig.inbox)
        .unwrap()
    else {
        panic!("the disconnected host reports a job end");
    };
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice.completed.error.as_ref().unwrap().code,
        ErrorCode::Indeterminate
    );
}

#[test]
fn hosted_watch_folds_only_events_after_the_last_sequence() {
    let rig = rig(Vec::new());
    let stale = fiber_exited_line(8, "stale delegate result");
    let newer = envelope(9, "turn_completed", serde_json::json!({}));
    let script = Arc::clone(&rig.script);
    let (delivered_tx, delivered_rx) = mpsc::channel();
    let (after_tx, after_rx) = mpsc::channel();
    let watch: Watch = Arc::new(move |_, after, on_line| {
        let _sent = after_tx.send(after);
        script.emit(&stale, on_line);
        script.emit(&newer, on_line);
        let _sent = delivered_tx.send(());
        Ok(Watched::Exited)
    });
    let (events, done) = rig.start_hosted_with(Some(8), watch);
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&delivered_rx)
        .expect("the hosted watch delivers the stale and newer events");

    let first_poll = rig.clock.now() + POLL;
    host_poll(&rig, first_poll);
    let mut stdout_line = json_line(10, "current stdout result").into_bytes();
    stdout_line.push(b'\n');
    events
        .send(contract::keeper::HostEvent::Output {
            stream: contract::keeper::Stream::Out,
            bytes: stdout_line,
        })
        .unwrap();
    advance_host_poll(&rig, first_poll);
    finish_hosted(&rig, events, done);

    let Delivery::Job(notice) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rig.inbox)
        .expect("the hosted report arrives")
    else {
        panic!("the hosted runner reports a job end");
    };
    assert_eq!(
        notice
            .delegate
            .as_ref()
            .map(|delegate| delegate.text.as_str()),
        Some("current stdout result"),
        "the stale fiber_exited at the boundary cannot replace the current result: {:?}",
        notice.delegate
    );
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&after_rx)
            .expect("the watch receives the prior sequence"),
        Some(8)
    );
}

#[test]
fn hosted_watch_does_not_start_a_second_watch_while_one_is_outstanding() {
    let (first_release, first_gate) = mpsc::channel();
    let (second_release, second_gate) = mpsc::channel();
    let rig = rig(vec![
        WatchReply::Block(first_gate),
        WatchReply::Block(second_gate),
    ]);
    let (events, done) = rig.start_hosted(None);
    wait_calls(&rig, 1);
    let first_poll = rig.clock.now() + POLL;
    host_poll(&rig, first_poll);
    advance_host_poll(&rig, first_poll);
    let second_poll = rig.clock.now() + POLL;
    host_poll(&rig, second_poll);
    let calls_while_outstanding = rig.script.calls().len();

    let _released = first_release.send(());
    let _released = second_release.send(());
    finish_hosted(&rig, events, done);
    assert_eq!(
        calls_while_outstanding, 1,
        "the outstanding watcher prevents a second socket read"
    );
}

#[test]
fn hosted_watch_does_not_retry_after_exit_seen() {
    let rig = rig(vec![WatchReply::Exited(vec![fiber_exited_line(
        1, "finished",
    )])]);
    let (events, done) = rig.start_hosted(None);
    wait_calls(&rig, 1);
    wait_folded(&rig, 1);
    let first_poll = rig.clock.now() + POLL;
    host_poll(&rig, first_poll);
    advance_host_poll(&rig, first_poll);
    let second_poll = rig.clock.now() + POLL;
    host_poll(&rig, second_poll);
    let calls_after_exit = rig.script.calls().len();

    finish_hosted(&rig, events, done);
    assert_eq!(
        calls_after_exit, 1,
        "an observed fiber_exited prevents every later watch launch"
    );
}

#[test]
fn hosted_retry_backoff_doubles_after_each_refusal() {
    let (first_release, first_gate) = mpsc::channel();
    let (second_release, second_gate) = mpsc::channel();
    let (third_release, third_gate) = mpsc::channel();
    let rig = rig(vec![
        WatchReply::Block(first_gate),
        WatchReply::Block(second_gate),
        WatchReply::Block(third_gate),
    ]);
    let (events, done) = rig.start_hosted(None);
    let started_at = rig.clock.now();
    wait_calls(&rig, 1);

    let first_poll = started_at + POLL;
    host_poll(&rig, first_poll);
    let (first_retry, release_first_retry) = pause_before_host_watch_decision(&rig.job);
    let _released = first_release.send(());
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&first_retry)
        .expect("the first refusal schedules its retry");
    let _released = release_first_retry.send(());

    // The first refusal schedules 50 ms. The next watch runs at that
    // boundary; its refusal must schedule 100 ms more, not 25 ms.
    let first_deadline = started_at + super::START_BACKOFF;
    advance_host_poll(&rig, first_deadline);
    wait_calls(&rig, 2);
    let (second_retry, release_second_retry) = pause_before_host_watch_decision(&rig.job);
    let _released = second_release.send(());
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&second_retry)
        .expect("the second refusal schedules its backoff");
    let _released = release_second_retry.send(());

    let second_deadline = started_at + super::START_BACKOFF * 3;
    let second_advance = Duration::from_millis(50);
    let advance_to_second_boundary = rig.clock.try_advance_when_parked(
        Some(second_deadline),
        None,
        second_advance,
        MUST_SUCCEED_WITHIN,
    );
    if advance_to_second_boundary.is_ok() {
        record_driver_advance(
            &rig.timeline_handle(),
            &rig.clock,
            second_advance,
            Some(second_deadline),
        );
    }
    let (retry_park, calls_before_second_deadline) = match advance_to_second_boundary {
        Ok(_) => (second_deadline, rig.script.calls().len()),
        Err(Miss::Mismatch {
            watched: (_, Some(actual)),
            ..
        }) => {
            let fake_delta = actual.duration_since(rig.clock.now());
            rig.clock.advance_when_parked(
                Some(actual),
                None,
                fake_delta,
                &Deadline::after(MUST_SUCCEED_WITHIN),
            );
            record_driver_advance(&rig.timeline_handle(), &rig.clock, fake_delta, Some(actual));
            wait_calls(&rig, 3);
            (actual, rig.script.calls().len())
        }
        Err(Miss::NoPark | Miss::Mismatch { .. }) => {
            panic!("the second retry reaches a deadline-bearing park")
        }
    };

    let _released = third_release.send(());
    finish_hosted(&rig, events, done);
    assert!(
        rig.timeline_output().contains("DriverAdvanced"),
        "hosted driver advances are recorded"
    );
    assert_eq!(retry_park, second_deadline);
    assert_eq!(
        calls_before_second_deadline, 2,
        "the doubled retry deadline is still in the future at 100 ms"
    );
}

#[test]
fn hosted_retry_comparison_launches_after_the_deadline() {
    let rig = rig(vec![WatchReply::Closed(Vec::new())]);
    let (decision_reached, decision_release) = pause_after_host_retry_baseline(&rig.job);
    let (events, done) = rig.start_hosted(None);
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&decision_reached)
        .expect("the initial launch decision is reached");
    let _released = decision_release.send(());
    let retry_deadline = rig.clock.now() + super::START_BACKOFF;
    assert!(
        rig.clock
            .await_parked(retry_deadline, Deadline::after(MUST_SUCCEED_WITHIN)),
        "the hosted runner parks until its retry deadline"
    );
    let fake_delta = Duration::from_nanos(1);
    rig.clock.advance_when_parked(
        Some(retry_deadline),
        None,
        fake_delta,
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    record_driver_advance(
        &rig.timeline_handle(),
        &rig.clock,
        fake_delta,
        Some(retry_deadline),
    );
    let launched = rig.script.await_calls(1, MUST_SUCCEED_WITHIN);
    finish_hosted(&rig, events, done);
    assert!(
        launched,
        "a watch starts once the retry deadline is strictly in the past"
    );
}

#[test]
fn hosted_stdout_accepts_the_line_cap_but_rejects_one_more_byte() {
    let valid = json_line(1, "At the cap.");
    let cap = support::framing::MAX_LINE;
    let mut exact = valid.as_bytes().to_vec();
    exact.resize(cap, b' ');
    exact.push(b'\n');
    let mut latest = None;
    super::feed_host_stdout(&mut Vec::new(), &exact, &mut latest);
    assert_eq!(
        latest
            .as_ref()
            .map(|exit| exit.final_message.as_ref().map(|m| m.text.as_str())),
        Some(Some("At the cap.")),
        "a valid exit at the cap is accepted"
    );

    let mut over = valid.into_bytes();
    over.resize(cap + 1, b' ');
    over.push(b'\n');
    let mut latest = None;
    super::feed_host_stdout(&mut Vec::new(), &over, &mut latest);
    assert!(
        latest.is_none(),
        "a valid exit one byte over the cap is ignored"
    );
}

#[test]
fn a_malformed_stdout_line_ends_indeterminate() {
    // Garbage on stdout is no verdict at all: the job ends without a
    // result, and keeps the process's own exit code.
    assert_no_verdict(
        &stdout_report("not json at all{{{", 1, "fiber-delegate-malformed"),
        1,
    );
}

#[test]
fn a_child_that_exits_before_any_connect_uses_stdout() {
    let line = json_line(1, "Quick.");
    let rig = rig(vec![]);
    // Backstop armed before the shell starts: the child exits on
    // its own in milliseconds; this only fires if a mutant strands it.
    let watchdog = Watchdog::matching("fiber-delegate-early-exit");
    rig.start(
        &format!(": fiber-delegate-early-exit; printf '%s\\n' '{line}'; exit 0"),
        BOUND,
        1024,
    );
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("Quick.".into())
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn stdout_fallback_delivers_without_a_receive_trace() {
    let line = json_line(1, "Fallback.");
    let mut rig = rig(vec![]);
    let watchdog = Watchdog::matching("fiber-delegate-fallback-trace");
    let (trace_tx, trace_rx) = mpsc::channel();
    rig.timing = Some(probe_timing(trace_tx));
    rig.start(
        &format!(": fiber-delegate-fallback-trace; printf '%s\\n' '{line}'; exit 0"),
        BOUND,
        1024,
    );
    let trace = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&trace_rx, "stdout fallback delivery trace");
    assert_eq!(trace.0, Op::JobsDeliver);
    assert_eq!(trace.1, Some(OwnedName::Job(rig.job.clone())));
    assert!(
        trace_rx.try_recv().is_err(),
        "fallback has no receive trace"
    );
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn a_closed_running_delegate_lifeline_persists_cancelled_session_ended_completion() {
    let rig = rig(vec![]);
    let ready = rig._dir.path().join("session-ended-ready");
    let mut exited = exited("The session that started this delegate ended.");
    exited.exit_code = 129;
    exited.error = Some(Failure {
        code: ErrorCode::SessionEnded,
        message: "The session that started this delegate ended.".into(),
        retry_after_ms: None,
        provider: None,
    });
    let line = serde_json::to_string(&envelope(
        1,
        "fiber_exited",
        serde_json::to_value(exited).unwrap(),
    ))
    .unwrap();
    let shell = format!(
        ": fiber-session-ended-lifeline; printf ready > '{}'; cat >/dev/null; printf '%s\\n' '{}'; exit 129",
        ready.display(),
        line
    );
    let watchdog = Watchdog::matching("fiber-session-ended-lifeline");
    let script = Arc::clone(&rig.script);
    let watch: Watch = Arc::new(
        move |id: &SessionId, after: Option<u64>, on_line: &mut dyn FnMut(&Envelope)| {
            script.watch(id, after, on_line)
        },
    );
    let (runner, stop) = Runner::new(
        rig.job.clone(),
        SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        rig.events.clone(),
        Arc::clone(&rig.clock) as Arc<dyn contract::clock::Clock>,
        BOUND,
        1024,
        watch,
        None,
        None,
        None,
        None,
    );
    *rig.timeline.lock().unwrap() = Some(runner.timeline());
    let launch: Launch = Arc::new(move |_: &Launched| {
        let mut command = Command::new("sh");
        command.args(["-c", shell.as_str()]);
        command
    });
    let launched = Launched {
        worktree: None,
        depth: 1,
        session_id: SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        job_id: rig.job.clone(),
        parent: SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID"),
        prompt: "hi".into(),
        workspace: rig.events.parent().unwrap().to_path_buf(),
        added: Vec::new(),
        run_layer: Vec::new(),
        reviewer_enabled: true,
        sandbox: Vec::new(),
        start: Start::Fresh(Fresh::Spawn {
            model: "fake/m".into(),
            credential: None,
        }),
    };
    let (mut child, listing) = runner.spawn(&launch, &launched).unwrap();
    // Keep the writer outside the runner so the test controls the actual
    // EOF the running child uses as its lifeline.
    let lifeline = child.stdin.take().expect("the child has a lifeline");
    let (_started, finish) = rig.registry.open_started(
        rig.job.clone(),
        "delegate_spawn".into(),
        "scan".into(),
        rig.events.to_string_lossy().into_owned(),
        stop,
        crate::support::identity(),
        crate::support::delegate_started(&rig.job.0),
    );
    let (done_tx, done_rx) = mpsc::channel();
    let started = Arc::clone(&rig.runner_started);
    thread::spawn(move || {
        started.store(true, Ordering::Relaxed);
        runner.drive(child, Some(listing), finish);
        let _sent = done_tx.send(());
    });

    wait_ready(&ready);
    assert_eq!(
        contract::jobs::Jobs::running(rig.registry.as_ref()),
        vec![rig.job.clone()],
        "the delegate is still running before its lifeline closes"
    );
    drop(lifeline);

    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Cancelled);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::SessionEnded)
    );
    assert_eq!(
        notice
            .completed
            .process
            .as_ref()
            .and_then(|process| process.exit_code),
        Some(129),
        "session-ended cancellation keeps the child exit code"
    );
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv_or_fail(&done_rx, "the lifeline-closed runner to return");

    let answer = rig
        .registry
        .wait(&rig.job.0, 0, &CancelToken::new())
        .unwrap();
    let records = (answer.settle.expect("the ended job settles").0)();
    let completed = records
        .iter()
        .find_map(|taken| match &taken.record {
            JobRecord::Completed(completed) => Some(completed),
            JobRecord::Started(_)
            | JobRecord::DelegateStarted(_)
            | JobRecord::DelegateFinished(_) => None,
        })
        .expect("the persisted records include job_completed");
    assert_eq!(completed.status, Outcome::Cancelled);
    assert_eq!(
        completed.error.as_ref().map(|error| error.code.clone()),
        Some(ErrorCode::SessionEnded)
    );
    assert!(
        answer
            .text
            .contains(&format!("Job {} cancelled.", rig.job.0)),
        "the later read keeps the status word: {}",
        answer.text
    );
    assert!(
        answer.text.contains("its session ended"),
        "the later read keeps the lifeline reason: {}",
        answer.text
    );
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn a_delayed_drain_still_feeds_the_fold() {
    let dir = TempDir::new("fiber-delegate-delayed");
    let release = fifo(dir.path(), "release");
    let ready_fifo = fifo(dir.path(), "ready");
    // The member leaves the leader's group before it blocks: the reap's
    // SIGKILL cannot reach it, and the pipe stays open until it prints.
    // The leader leaves only after the member is set up, so the pipe is
    // never unheld. Its command line carries the fifo path, which the
    // watchdog below matches as a backstop.
    let line = json_line(7, "Late.");
    let shell = format!(
        "perl -MPOSIX -e 'POSIX::setsid(); open(my $W, \">\", $ARGV[2]) or die $!; print $W \"ok\\n\"; close $W; open(my $F, \"<\", $ARGV[0]) or die $!; my $x = <$F>; print STDOUT \"$ARGV[1]\\n\";' '{}' '{line}' '{}' & read _ < '{}'; exit 0",
        release.display(),
        ready_fifo.display(),
        ready_fifo.display()
    );
    let watchdog = Watchdog::matching(&release.to_string_lossy());
    // The watch never connects: only the drain can carry the line.
    let rig = rig(vec![]);
    // A pause point between the drain deadline's computation and its first
    // park: the hook signals it has been reached, then blocks until the
    // driver releases it. The driver advances the clock 1 s, then releases
    // the hook, so the move lands between computation and registration with
    // the driver as the clock's only mover. Both channels exist before the
    // hook is installed, so before
    // `rig.start` starts the runner that runs it. The release wait fails
    // closed, like the pause points in `fakes::clock`: if the driver is
    // gone without releasing, the runner panics instead of parking past
    // the point unreleased.
    let (reached_tx, reached_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    super::lock(&super::AFTER_DRAIN_DEADLINE).replace(Box::new(move || {
        let _sent = reached_tx.send(());
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&release_rx)
            .expect("waited for the driver to release the drain pause point");
    }));
    rig.start(&shell, Duration::from_secs(30), 1024);
    // The runner is waiting for the drain once it is parked at the stop
    // bound. Each wake is given only after the runner has parked on the
    // clock, so the reap lands on a wake it is waiting for; the clock stays
    // still once the bound park is seen, so only the drain's end can wake it.
    wake_until_draining(
        &rig.clock,
        &rig.timeline_handle(),
        Duration::from_secs(30),
        reached_rx,
        release_tx,
    );
    assert!(
        rig.inbox.try_recv().is_err(),
        "the fold waits for the drain"
    );
    release_fifo(&release, b"go\n");
    let Ok(Delivery::Job(notice)) = Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&rig.inbox)
    else {
        panic!("the drain's end did not wake the runner");
    };
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("Late.".into())
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_member_holding_stdout_past_the_reap_ends_indeterminate() {
    let dir = TempDir::new("fiber-delegate-held-stdout");
    let member_pid = dir.path().join("member");
    let ready = fifo(dir.path(), "ready");
    // Escaped past the leader's group, the sleeper holds the pipe past
    // the reap: the fold proceeds after the bound with no `fiber_exited`,
    // and does not hang. The leader leaves only after the member writes
    // past its own `setsid`, so the reap's SIGKILL cannot reach it: an
    // early leader exit would reap and signal the group before the
    // member escapes, closing the pipe and ending the drain early.
    let shell = format!(
        "perl -MPOSIX -e 'POSIX::setsid(); open(my $W, \">\", $ARGV[0]) or die $!; print $W \"ok\\n\"; close $W; sleep 60; # fiber-delegate-held-stdout' '{}' & echo $! > '{}'; read _ < '{}'; exit 0",
        ready.display(),
        member_pid.display(),
        ready.display()
    );
    let rig = rig(vec![]);
    // Backstop armed before the shell starts: on any early failure the
    // Drop kills the escaped sleeper, which would otherwise hold stdout
    // for 60 s.
    let watchdog = Watchdog::matching("fiber-delegate-held-stdout");
    rig.start(&shell, BOUND, 1024);
    let member = pid_in_file(&member_pid);
    // The runner waits for the drain past the poll horizon: the only
    // test that needs fake time past the drain wait. A scoped driver
    // walks it there, then makes one advance to the drain park's own
    // `until`; the single receive below is the one wall-clock deadline
    // for the drain wait and the report together (`docs/testing.md`,
    // "Waits and timeouts": one deadline for the whole wait). The stop
    // flag is set on every outcome of that receive, before the result
    // is inspected, so the driver always ends within `fakes::MUST_SUCCEED_WITHIN` and the
    // scope never outlives the wait.
    let stop = Arc::new(AtomicBool::new(false));
    let driver_stop = Arc::clone(&stop);
    let clock = Arc::clone(&rig.clock);
    let timeline = rig.timeline_handle();
    let driver_timeline = Arc::clone(&timeline);
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let notice = thread::scope(|scope| {
        scope.spawn(move || {
            let mut carried: Option<Instant> = None;
            loop {
                if driver_stop.load(Ordering::Relaxed) {
                    return;
                }
                if deadline.left().is_zero() {
                    panic!(
                        "the drain's end did not report; now={:?} parked={:?}\ntimeline:\n{}",
                        clock.now(),
                        clock.parked(),
                        super::lock(&driver_timeline)
                    );
                }
                // The carried instant stands in for the park read this
                // pass; otherwise the finite instants ahead decide. With
                // zero or several, the driver yields as before.
                let now = clock.now();
                let mut candidate = carried.take();
                if candidate.is_some_and(|watched| watched <= now) {
                    candidate = None;
                }
                let ahead: Vec<Instant> = match candidate {
                    Some(watched) => vec![watched],
                    None => clock
                        .parked()
                        .iter()
                        .flatten()
                        .filter(|until| **until > now)
                        .copied()
                        .collect(),
                };
                if ahead.len() != 1 {
                    thread::yield_now();
                    continue;
                }
                // At the drain wait, one advance to its own `until`
                // ends the driving; the report follows on the test
                // thread's receive.
                let until = ahead[0];
                let advance = until - now;
                match try_step(&clock, until, advance) {
                    Step::Moved => {
                        record_driver_advance(&driver_timeline, &clock, advance, Some(until));
                        if until >= now + BOUND {
                            return;
                        }
                    }
                    Step::NoPark => {}
                    Step::Next(watched) => {
                        carried = Some(watched);
                    }
                }
            }
        });
        take_report(
            &rig,
            &stop,
            "the drain's end did not report",
            &mut Vec::new(),
        )
    });
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::Indeterminate)
    );
    kill_pid(member, "KILL").unwrap();
    assert!(
        pids_exit(
            &[member],
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ),
        "the escaped member is reaped"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn exit_zero_with_no_line_anywhere_is_indeterminate() {
    let rig = rig(vec![]);
    // Backstop armed before the shell starts: the child exits on its own
    // in milliseconds; this only fires if a mutant strands it.
    let watchdog = Watchdog::matching("fiber-delegate-exit-zero");
    rig.start(": fiber-delegate-exit-zero; exit 0", BOUND, 1024);
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::Indeterminate)
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_stalled_startup_backs_off_to_one_second_then_flows() {
    let dir = TempDir::new("fiber-delegate-backoff");
    let fifo = fifo(dir.path(), "release");
    let pidfile = dir.path().join("pid");
    let line = json_line(10, "Bound.");
    let shell = format!(
        "echo $$ > '{}'; read _ < '{}'; printf '%s\\n' '{line}'; exit 0",
        pidfile.display(),
        fifo.display()
    );
    // Each refused call is held until the test releases it, so the runner's
    // park on the poll horizon while it runs is told apart from its park
    // on the retry: once the backoff caps at the poll, both share a
    // deadline.
    let (gates, mut replies): (Vec<_>, Vec<_>) = (0..7)
        .map(|_| {
            let (gate, held) = mpsc::channel();
            (gate, WatchReply::Block(held))
        })
        .unzip();
    replies.push(WatchReply::Exited(vec![
        envelope(9, "turn_completed", serde_json::json!({})),
        fiber_exited_line(10, "Bound."),
    ]));
    let rig = rig(replies);
    let done = rig.start(&shell, BOUND, 1024);
    let pgid = pid_in_file(&pidfile);
    let watchdog = Watchdog::group(pgid);
    wait_calls(&rig, 1);
    // 50, 100, 200, 400, 800 ms, then capped at 1 s, never more often.
    let mut at = rig.script.calls()[0];
    for (held, (gate, gap)) in gates
        .iter()
        .zip([50, 100, 200, 400, 800, 1000, 1000])
        .enumerate()
    {
        // The call is held: the runner parks on the poll horizon. Its
        // next park, once it has taken the refusal, is the retry.
        let running = rig
            .clock
            .mark_parked(
                at + super::POLL,
                fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            )
            .expect("the runner parks while the watch runs");
        gate.send(()).expect("the held watch takes its release");
        at += Duration::from_millis(gap);
        assert!(
            rig.clock.await_parked_since(
                &running,
                Some(at),
                fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            ),
            "the runner parks until {at:?}"
        );
        let fake_delta = Duration::from_millis(gap);
        rig.clock.advance_when_parked(
            Some(at),
            None,
            fake_delta,
            &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        );
        record_driver_advance(&rig.timeline_handle(), &rig.clock, fake_delta, Some(at));
        wait_calls(&rig, held + 2);
    }
    // The eighth call succeeds; the child binds and its lines flow.
    // The call returns before the watch folds the envelope: releasing
    // here lets the reap win, so wait for the fold first.
    wait_folded(&rig, 1);
    release_fifo(&fifo, b"go\n");
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(
        rig.script.calls().len(),
        8,
        "seven retries and the first call, then nothing more"
    );
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("Bound.".into())
    );
    // Waiting for the runner to return rules out later watches and timer signals.
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("the runner returns after `fiber_exited`");
    assert_eq!(
        rig.script.calls().len(),
        8,
        "after `fiber_exited` the watch rests"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_closed_watch_is_retried_and_each_seq_counts_once() {
    let dir = TempDir::new("fiber-delegate-closed");
    let fifo = fifo(dir.path(), "release");
    let shell = format!("read _ < '{}'; exit 0", fifo.display());
    // The fold signal, sent by the watcher thread once it stores each
    // result: the test waits on it instead of sleeping.
    let (fold_tx, fold_rx) = mpsc::channel();
    super::lock(&super::ON_WATCH_FOLD).replace(Box::new(move || {
        let _sent = fold_tx.send(());
    }));
    // The first watch blocks until the test releases it, so its `Retry`
    // folds while the runner is paused between its result take and its
    // launch decision: the launch block, not the take above, advances the
    // backoff. Dropping the sender releases it too, so a failed test
    // never leaves the watcher parked.
    let (gate_tx, gate_rx) = mpsc::channel();
    let rig = rig(vec![
        WatchReply::Block(gate_rx),
        WatchReply::Closed(vec![envelope(1, "turn_completed", serde_json::json!({}))]),
        WatchReply::Closed(vec![
            envelope(1, "turn_completed", serde_json::json!({})),
            envelope(2, "turn_completed", serde_json::json!({})),
        ]),
        WatchReply::Exited(vec![fiber_exited_line(3, "Replayed.")]),
    ]);
    // Backstop: kills the group if the test fails before the child exits.
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    let done = rig.start(&shell, BOUND, 1024);
    wait_calls(&rig, 1);
    // One-shot pause between the result take and the launch decision.
    let (reached_tx, reached_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    super::lock(&super::AFTER_TAKE_RESULT).replace(Box::new(move || {
        let _sent = reached_tx.send(());
        let _released = go_rx.recv();
    }));
    // Wakes the parked runner into the pause: the clock moves only to the
    // runner's own park, and the take above the pause saw nothing, because
    // the watch is still gated.
    let at = rig.script.calls()[0];
    let fake_delta = super::POLL;
    rig.clock.advance_when_parked(
        Some(at + super::POLL),
        None,
        fake_delta,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    record_driver_advance(
        &rig.timeline_handle(),
        &rig.clock,
        fake_delta,
        Some(at + super::POLL),
    );
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&reached_rx)
        .expect("the runner pauses between the take and the launch");
    // Releases the watch, waits for the `Retry` to fold inside the pause,
    // then resumes the runner to its launch decision: the launch block
    // backs the retry off 50 ms and doubles to 100 ms.
    gate_tx
        .send(())
        .expect("the blocked watch takes its release");
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&fold_rx)
        .expect("the watcher folds its result");
    super::lock(&super::ON_WATCH_FOLD).take();
    go_tx.send(()).expect("the runner resumes to the launch");
    // The child waits for the fourth delivery before it may exit: the
    // replay above cannot win the race with the reap. Each retry backs
    // off 50 ms, then 100 ms, then 200 ms. The second gap proves the
    // launch block doubled the backoff: halving it would park 25 ms out
    // instead.
    let mut at = rig.clock.now();
    for (gap, calls) in [(50, 2), (100, 3), (200, 4)] {
        at += Duration::from_millis(gap);
        assert!(
            rig.clock
                .await_parked(at, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
            "the runner parks until {at:?}"
        );
        let fake_delta = Duration::from_millis(gap);
        rig.clock.advance_when_parked(
            Some(at),
            None,
            fake_delta,
            &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        );
        record_driver_advance(&rig.timeline_handle(), &rig.clock, fake_delta, Some(at));
        wait_calls(&rig, calls);
    }
    // The fourth call returns before the watch folds the envelope:
    // releasing here lets the reap win, so wait for all three folds (the
    // blocked first call folds none).
    wait_folded(&rig, 3);
    release_fifo(&fifo, b"go\n");
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(rig.script.calls().len(), 4);
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("Replayed.".into())
    );
    // Waiting for the runner to return rules out later watches and timer signals.
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("the runner returns after `fiber_exited`");
    assert_eq!(
        rig.script.calls().len(),
        4,
        "after `fiber_exited` the watch rests"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn the_watch_is_not_called_again_after_fiber_exited() {
    let dir = TempDir::new("fiber-delegate-rests");
    let fifo = fifo(dir.path(), "release");
    let shell = format!("read _ < '{}'; exit 0", fifo.display());
    // The fold signal, sent by the watcher thread once it stores each
    // result: the test waits on it instead of sleeping.
    let (fold_tx, fold_rx) = mpsc::channel();
    super::lock(&super::ON_WATCH_FOLD).replace(Box::new(move || {
        let _sent = fold_tx.send(());
    }));
    // The watch delivers its `fiber_exited` line, then blocks until the
    // test releases it: the fold cannot land before the runner pauses
    // below, so the ordering is forced on every run.
    let (gate_tx, gate_rx) = mpsc::channel();
    let rig = rig(vec![WatchReply::Gated(
        vec![fiber_exited_line(1, "Once.")],
        gate_rx,
    )]);
    // Backstop: kills the group if the test fails before the child exits.
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    let done = rig.start(&shell, BOUND, 1024);
    wait_calls(&rig, 1);
    // One-shot pause between the result take and the launch decision.
    let (reached_tx, reached_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    super::lock(&super::AFTER_TAKE_RESULT).replace(Box::new(move || {
        let _sent = reached_tx.send(());
        let _released = go_rx.recv();
    }));
    // Wakes the parked runner into the pause: the clock moves only to the
    // runner's own park, and the take above the pause saw nothing, because
    // the watch is still gated.
    let at = rig.script.calls()[0];
    let fake_delta = super::POLL;
    rig.clock.advance_when_parked(
        Some(at + super::POLL),
        None,
        fake_delta,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    record_driver_advance(
        &rig.timeline_handle(),
        &rig.clock,
        fake_delta,
        Some(at + super::POLL),
    );
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&reached_rx)
        .expect("the runner pauses between the take and the launch");
    // Releases the watch, waits for the fold to land inside the pause,
    // then resumes the runner to its launch decision.
    gate_tx.send(()).expect("the gated watch takes its release");
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&fold_rx)
        .expect("the watcher folds its result");
    super::lock(&super::ON_WATCH_FOLD).take();
    // A second one-shot pause on the next take: the runner is still held
    // in the first pause, so this is installed before the launch decision
    // below runs. The next take proves the decision already ran: without
    // the fix the runner launched a second watch from its stale take,
    // with it the runner launches none. Only then may the child exit:
    // releasing the fifo any earlier lets the reap return first, and the
    // red run passes with one call.
    let (reached2_tx, reached2_rx) = mpsc::channel();
    let (go2_tx, go2_rx) = mpsc::channel();
    super::lock(&super::AFTER_TAKE_RESULT).replace(Box::new(move || {
        let _sent = reached2_tx.send(());
        let _released = go2_rx.recv();
    }));
    go_tx.send(()).expect("the runner resumes to the launch");
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&reached2_rx)
        .expect("the runner takes again after the launch decision");
    go2_tx
        .send(())
        .expect("the runner resumes past the second take");
    release_fifo(&fifo, b"go\n");
    // Fake time never reaches the horizon, so a refused retry's backoff
    // cannot expire into another watch before the reap.
    let notice = reported_before(&rig, Some(rig.clock.now()));
    assert_eq!(notice.completed.status, Outcome::Completed);
    // Waiting for the runner to return rules out later watches and timer signals.
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("the runner returns after `fiber_exited`");
    assert_eq!(rig.script.calls().len(), 1);
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn timeout_boundaries_and_parks() {
    let clock = FakeClock::new();
    let d = clock.now() + Duration::from_secs(1);
    assert!(!super::deadline_due(None, d));
    assert!(!super::deadline_due(
        Some(d),
        d.checked_sub(Duration::from_nanos(1)).unwrap()
    ));
    assert!(super::deadline_due(Some(d), d));
    assert!(super::deadline_due(Some(d), d + Duration::from_nanos(1)));
    assert_eq!(super::park_due(d + BOUND, true, false, d, None, Some(d)), d);
    assert_eq!(
        super::park_due(d + BOUND, true, false, d, None, None),
        d + BOUND
    );
}

#[test]
fn timeout_keeps_the_first_termination_reason() {
    for (first, second) in [
        (Termination::Stopped, Termination::Timeout),
        (Termination::Timeout, Termination::Stopped),
        (Termination::OutputCap, Termination::Timeout),
    ] {
        let clock = FakeClock::new();
        let shared = super::Shared::new(clock, BOUND);
        shared.halt(first);
        shared.halt(second);
        assert_eq!(shared.reason(), Some(first));
    }
}

#[test]
fn timeout_stops_a_term_trap_without_sigkill() {
    let dir = TempDir::new("fiber-delegate-timeout");
    let pidfile = dir.path().join("pid");
    let ready = dir.path().join("ready");
    let fifo = fifo(dir.path(), "block");
    let shell = format!(
        "echo $$ > '{}'; trap 'exit 143' TERM; echo ready > '{}'; read _ < '{}'",
        pidfile.display(),
        ready.display(),
        fifo.display()
    );
    let (_release, held) = mpsc::channel();
    let rig = rig(vec![WatchReply::Block(held)]);
    let origin = rig.clock.now();
    let timeout = Duration::from_millis(500);
    let (done, park) = rig.start_timeout(&shell, BOUND, 1024, None, Some(timeout), None);
    let pgid = pid_in_file(&pidfile);
    let watchdog = Watchdog::group(pgid);
    wait_ready(&ready);
    let deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    rig.clock
        .advance_when_parked(Some(origin + timeout), None, timeout, &deadline);
    record_driver_advance(
        &rig.timeline_handle(),
        &rig.clock,
        timeout,
        Some(origin + timeout),
    );
    // Wake subsequent polls without moving beyond the stop bound.
    let notice = timeout_report(&rig, &park);
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice.completed.error.unwrap().code,
        contract::ErrorCode::Timeout
    );
    let process = notice.completed.process.unwrap();
    assert!(process.timed_out);
    assert_eq!(process.exit_code, Some(143));
    deadline.recv(&done).expect("timeout runner returned");
    assert!(
        !crate::delegate::group::sent_signals().contains(&(pgid, rustix::process::Signal::KILL))
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn timeout_does_not_replace_a_childs_own_early_exit() {
    let dir = TempDir::new("fiber-delegate-before-timeout");
    let pidfile = dir.path().join("pid");
    let block = fifo(dir.path(), "block");
    let rig = rig(vec![]);
    let shell = format!(
        "echo $$ > '{}'; read _ < '{}'; printf '%s\\n' '{}'",
        pidfile.display(),
        block.display(),
        json_line(1, "done")
    );
    let (done, park) = rig.start_timeout(&shell, BOUND, 1024, None, Some(BOUND * 10), None);
    let watchdog = Watchdog::group(pid_in_file(&pidfile));
    release_fifo(&block, b"go\n");
    let notice = timeout_report(&rig, &park);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert!(!notice.completed.process.unwrap().timed_out);
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("early runner returns");
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

fn timeout_report(rig: &Rig, park: &Parker) -> contract::inbox::JobNotice {
    use contract::clock::Wake as _;
    let stopped = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            // Spurious wakes exercise the reap without advancing the deadline or stop bound.
            while !stopped.load(Ordering::Relaxed) {
                park.wake();
                thread::yield_now();
            }
        });
        take_report(rig, &stopped, "timeout runner report", &mut Vec::new())
    })
}

#[test]
fn a_stop_on_a_term_trap_cancels_without_sigkill() {
    let dir = TempDir::new("fiber-delegate-trap");
    let pidfile = dir.path().join("pid");
    let ready = dir.path().join("ready");
    let fifo = fifo(dir.path(), "block");
    // A builtin `read` blocks with no child to race: TERM interrupts it
    // and the trap exits the shell itself.
    let shell = format!(
        "echo $$ > '{}'; trap 'exit 143' TERM; echo ready > '{}'; read _ < '{}'",
        pidfile.display(),
        ready.display(),
        fifo.display()
    );
    let rig = rig(vec![]);
    let done = rig.start(&shell, BOUND, 1024);
    let pgid = pid_in_file(&pidfile);
    let watchdog = Watchdog::group(pgid);
    wait_ready(&ready);
    // Fake time never reaches the stop bound, so the trap's own exit
    // cannot race the timer's SIGKILL (`docs/testing.md`, "Waits and
    // timeouts": deadlines are hang guards, never timing assertions).
    let kill_at = rig.clock.now() + BOUND;
    assert_eq!(rig.registry.stop_delegates(), 1);
    let notice = reported_before(&rig, Some(kill_at));
    assert_eq!(notice.completed.status, Outcome::Cancelled);
    assert_eq!(
        notice
            .completed
            .process
            .as_ref()
            .and_then(|process| process.exit_code),
        Some(143)
    );
    // Waiting for the runner to return rules out later watches and timer signals.
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("the runner returns after the trap's exit");
    assert!(
        !crate::delegate::group::sent_signals()
            .iter()
            .any(|(signalled, signal)| *signalled == pgid
                && *signal == rustix::process::Signal::KILL),
        "no SIGKILL went to the reaped group"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_stop_reaches_a_live_grandchild_without_sigkill() {
    let dir = TempDir::new("fiber-delegate-grandchild");
    let pidfile = dir.path().join("pid");
    let ready = dir.path().join("ready");
    let termed = dir.path().join("termed");
    let block = fifo(dir.path(), "block");
    let done = fifo(dir.path(), "done");
    let go = fifo(dir.path(), "go");
    // The go fifo holds the grandchild's fork until the runner recorded
    // the leader's group: a fork before `set_pgid` would keep the
    // test's own group and never hear the stop. The leader arms its trap
    // first, so no stop can land between the fork and the arming: the
    // trap waits for the grandchild's done line, which the grandchild's
    // own trap writes, so the grandchild's trap causally precedes the
    // reap. Each trap then `wait`s: the grandchild reaps its sleeper
    // and the leader reaps the grandchild, so no zombie outlives the
    // exits to keep the retired group alive under `killpg` signal zero
    // while the fake clock spins. No retire listing can catch it alive,
    // and no SIGKILL can beat the trap. The recorded line proves the
    // stop's SIGTERM reached past the leader.
    let shell = format!(
        "trap 'read _ < \"{done}\"; wait; exit 143' TERM; echo $$ > '{pid}'; read _ < '{go}'; sh -c \"trap 'echo termed > \\\"{termed}\\\"; echo x > \\\"{done}\\\"; wait; exit 0' TERM; echo ready > '{ready}'; sleep 300 & wait\" & read _ < '{block}'",
        done = done.display(),
        pid = pidfile.display(),
        go = go.display(),
        termed = termed.display(),
        ready = ready.display(),
        block = block.display(),
    );
    let rig = rig(vec![]);
    let done = rig.start(&shell, BOUND, 1024);
    let pgid = pid_in_file(&pidfile);
    let watchdog = Watchdog::group(pgid);
    release_fifo(&go, b"go\n");
    wait_ready(&ready);
    // The grandchild's `sleep` must exist, not just its armed trap: the
    // stop waits for the sleeper itself.
    wait_sleeper(pgid);
    // Fake time never reaches the stop bound, so the traps' own exits
    // cannot race the timer's SIGKILL (`docs/testing.md`, "Waits and
    // timeouts": deadlines are hang guards, never timing assertions).
    let kill_at = rig.clock.now() + BOUND;
    assert_eq!(rig.registry.stop_delegates(), 1);
    // The driver stays up until the runner returns, not just until it
    // reports: retire waits for the emptied group after the report, and
    // a reparented zombie can outlive the report, so stopping the driver
    // at the notice would park retire on a clock that never moves again.
    let driver_stop = Arc::new(AtomicBool::new(false));
    let driver_clock = Arc::clone(&rig.clock);
    let driver_script = Arc::clone(&rig.script);
    let driver_started = Arc::clone(&rig.runner_started);
    let driver_timeline = rig.timeline_handle();
    let driver_deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let notice = thread::scope(|scope| {
        scope.spawn(|| {
            drive_runner_clock(
                &driver_stop,
                &driver_clock,
                &driver_script,
                &driver_started,
                &driver_timeline,
                &driver_deadline,
                Some(kill_at),
            )
        });
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&done)
            .expect("the runner returns after the traps' exits");
        driver_stop.store(true, Ordering::Relaxed);
        take_report(
            &rig,
            &driver_stop,
            "the runner reported before it returned",
            &mut Vec::new(),
        )
    });
    assert_eq!(notice.completed.status, Outcome::Cancelled);
    assert_eq!(
        notice
            .completed
            .process
            .as_ref()
            .and_then(|process| process.exit_code),
        Some(143)
    );
    // The runner already returned inside the scope above, which rules
    // out later watches and timer signals.
    assert_eq!(
        std::fs::read_to_string(&termed).unwrap(),
        "termed\n",
        "the grandchild's TERM trap ran: no SIGKILL beat it"
    );
    assert!(
        !crate::delegate::group::sent_signals()
            .iter()
            .any(|(signalled, signal)| *signalled == pgid
                && *signal == rustix::process::Signal::KILL),
        "no SIGKILL went to the reaped group"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_stop_on_a_term_ignorer_kills_past_the_bound() {
    let dir = TempDir::new("fiber-delegate-ignore");
    let pidfile = dir.path().join("pid");
    let ready = dir.path().join("ready");
    let fifo = fifo(dir.path(), "block");
    let shell = format!(
        "echo $$ > '{}'; trap '' TERM; echo ready > '{}'; read _ < '{}'",
        pidfile.display(),
        ready.display(),
        fifo.display()
    );
    let rig = rig(vec![]);
    rig.start(&shell, BOUND, 1024);
    let pgid = pid_in_file(&pidfile);
    let watchdog = Watchdog::group(pgid);
    wait_ready(&ready);
    assert_eq!(rig.registry.stop_delegates(), 1);
    // No stepped advance: the driver inside `reported` walks the runner
    // through its retry parks to the park at the stop bound, whose
    // advance sends SIGKILL (`docs/testing.md`, "Waits and timeouts": a
    // test advances a fake clock only after a signal that the code under
    // test is waiting on that clock).
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Cancelled);
    assert_eq!(
        notice
            .completed
            .process
            .as_ref()
            .and_then(|process| process.signal.clone()),
        Some("SIGKILL".to_owned())
    );
    assert!(
        crate::delegate::group::sent_signals()
            .iter()
            .any(|(signalled, signal)| *signalled == pgid
                && *signal == rustix::process::Signal::KILL),
        "SIGKILL went out once the bound passed"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn the_cap_at_an_exact_boundary_trips_only_past_it() {
    let dir = TempDir::new("fiber-delegate-cap");
    let fifo = fifo(dir.path(), "release");
    let shell = format!("read _ < '{}'; exit 0", fifo.display());
    let rig = rig(vec![
        WatchReply::Closed(Vec::new()),
        WatchReply::Closed(Vec::new()),
    ]);
    // Ten bytes: exactly at the cap. The empty replies deliver no lines,
    // so the fake persists nothing while the log sits at the boundary:
    // neither a backoff wake nor a replay may stop the delegate for
    // that. Each receive below must time out: a report here means the
    // cap tripped at the boundary, and swallowing it would hang the fifo
    // write below on a dead child (`docs/testing.md`, "Waits and timeouts":
    // a receive with a bound, not a sleep).
    std::fs::write(&rig.events, "0123456789").unwrap();
    // Backstop: kills the group if the test fails before the child exits.
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    rig.start(&shell, BOUND, 10);
    // Calls 1 and 2 are empty `Closed` replies with nothing to
    // persist or replay; calls 3 and 4 are refused backoff wakes.
    wait_calls(&rig, 1);
    let mut at = rig.script.calls()[0];
    for (gap, calls) in [(50, 2), (100, 3), (200, 4)] {
        at += Duration::from_millis(gap);
        wake_retry(&rig, at, Duration::from_millis(gap), calls);
        if Deadline::after(Duration::from_millis(20))
            .recv(&rig.inbox)
            .is_ok()
        {
            panic!("exactly at the cap is not past it");
        }
    }
    // The fourth call is refused, so the backoff is 400 ms.
    at += Duration::from_millis(400);
    assert!(
        rig.clock
            .await_parked(at, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the runner parks until {at:?}"
    );
    if Deadline::after(Duration::from_millis(20))
        .recv(&rig.inbox)
        .is_ok()
    {
        panic!("exactly at the cap is not past it");
    }
    std::fs::write(&rig.events, "01234567890").unwrap();
    // Both `Closed` calls fold before the release: the reap must not
    // beat the fold.
    wait_folded(&rig, 2);
    release_fifo(&fifo, b"go\n");
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::OutputCap)
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_disconnected_cap_trips_on_a_backoff_wake() {
    let dir = TempDir::new("fiber-delegate-blind");
    let fifo = fifo(dir.path(), "release");
    let shell = format!(
        "for i in 1 2 3 4; do echo filler-line >> '{}'; done; read _ < '{}'",
        "EVENTS",
        fifo.display()
    );
    let rig = rig(vec![]);
    let shell = shell.replace("EVENTS", &rig.events.to_string_lossy());
    // Backstop: kills the group if the test fails before the child exits.
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    rig.start(&shell, BOUND, 32);
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::OutputCap)
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_stop_before_the_cap_keeps_cancelled() {
    let dir = TempDir::new("fiber-delegate-first-wins");
    let fifo = fifo(dir.path(), "release");
    let ready = dir.path().join("ready");
    let shell = format!(
        "printf '0123456789' >> '{}'; trap '' TERM; echo ready > '{}'; read _ < '{}'",
        "EVENTS",
        ready.display(),
        fifo.display()
    );
    let rig = rig(vec![]);
    let shell = shell.replace("EVENTS", &rig.events.to_string_lossy());
    // Backstop: kills the group if the test fails before the child exits.
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    rig.start(&shell, BOUND, 10);
    wait_ready(&ready);
    assert_eq!(rig.registry.stop_delegates(), 1);
    // The watch is refused every time, so from call 1 the runner parks
    // at 50, 150 and 350 ms on (backoff 50, 100, 200 ms): the runner
    // passes after the stop with the log exactly at the cap.
    wait_calls(&rig, 1);
    let mut at = rig.script.calls()[0];
    for (gap, calls) in [(50, 2), (100, 3), (200, 4)] {
        at += Duration::from_millis(gap);
        wake_retry(&rig, at, Duration::from_millis(gap), calls);
    }
    // Past the cap, but the stop was first: the end stays `cancelled`.
    std::fs::write(&rig.events, "01234567890").unwrap();
    release_fifo(&fifo, b"go\n");
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Cancelled);
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_group_kill_after_reap_does_not_change_the_leaders_status() {
    use rustix::process::{Pid, WaitId, WaitIdOptions};

    let dir = TempDir::new("fiber-delegate-group-kill-after-reap");
    let pidfile = dir.path().join("pid");
    let ready = dir.path().join("ready");
    let block_fifo = fifo(dir.path(), "block");
    let shell = format!(
        "trap 'exit 0' TERM; echo $$ > '{}'; echo ready > '{}'; read _ < '{}'",
        pidfile.display(),
        ready.display(),
        block_fifo.display()
    );
    let rig = rig(vec![]);
    let (reaped, release) = pause_after_child_reap();
    let done = rig.start(&shell, BOUND, 1024);
    let pgid = pid_in_file(&pidfile);
    let watchdog = Watchdog::group(pgid);
    wait_ready(&ready);

    let mut member_command = Command::new("sh");
    member_command
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(i32::try_from(pgid).unwrap());
    let mut member = member_command.spawn().unwrap();
    let member_id = Pid::from_raw(i32::try_from(member.id()).unwrap()).unwrap();
    let (member_exited, exited) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let result = rustix::process::waitid(
            WaitId::Pid(member_id),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        );
        let _sent = member_exited.send(result.map(|_| ()));
    });
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&exited)
        .expect("the group member exits without being reaped")
        .expect("waitid observes the member exit");

    assert_eq!(rig.registry.stop_delegates(), 1);
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&reaped)
        .expect("runner reaped its leader");
    assert!(
        support::group::alive(pgid),
        "unreaped member keeps the group present"
    );
    release.send(()).unwrap();
    let notice = reported(&rig);
    assert_eq!(
        notice
            .completed
            .process
            .as_ref()
            .and_then(|process| process.exit_code),
        Some(0)
    );
    assert!(member.wait().unwrap().success());
    wait_retired(&rig.clock, &rig.timeline_handle(), pgid);
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("runner returns");
    watchdog.stand_down(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn a_child_that_exits_in_the_stop_timer_sends_no_kill() {
    let dir = TempDir::new("fiber-delegate-quick-stop");
    let pidfile = dir.path().join("pid");
    let ready = dir.path().join("ready");
    let fifo = fifo(dir.path(), "block");
    let shell = format!(
        "echo $$ > '{}'; trap 'exit 0' TERM; echo ready > '{}'; read _ < '{}'",
        pidfile.display(),
        ready.display(),
        fifo.display()
    );
    let rig = rig(vec![]);
    let done = rig.start(&shell, BOUND, 1024);
    let pgid = pid_in_file(&pidfile);
    let watchdog = Watchdog::group(pgid);
    wait_ready(&ready);
    // Fake time never reaches the stop bound, so the quick exit cannot
    // race the timer's SIGKILL (`docs/testing.md`, "Waits and timeouts":
    // deadlines are hang guards, never timing assertions).
    let kill_at = rig.clock.now() + BOUND;
    assert_eq!(rig.registry.stop_delegates(), 1);
    let notice = reported_before(&rig, Some(kill_at));
    assert_eq!(notice.completed.status, Outcome::Cancelled);
    // Waiting for the runner to return rules out later watches and timer signals.
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("the runner returns after the quick exit");
    assert!(
        !crate::delegate::group::sent_signals()
            .iter()
            .any(|(signalled, signal)| *signalled == pgid
                && *signal == rustix::process::Signal::KILL),
        "the timer found the group retired"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_member_outliving_a_stop_is_killed_and_the_job_still_cancels() {
    let dir = TempDir::new("fiber-delegate-stop-member");
    let leader = dir.path().join("leader");
    let member = dir.path().join("member");
    let shell = format!(
        "echo $$ > '{}'; trap '' TERM; sleep 60 & echo $! > '{}'; trap 'exit 0' TERM; read _ < /dev/stdin",
        leader.display(),
        member.display()
    );
    let rig = rig(vec![]);
    rig.start(&shell, BOUND, 1024);
    let pgid = pid_in_file(&leader);
    let watchdog = Watchdog::group(pgid);
    let survivor: u32 = within(
        "the member writes its pid",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        {
            let member = member.clone();
            move || loop {
                let Ok(text) = std::fs::read_to_string(&member) else {
                    thread::yield_now();
                    continue;
                };
                let Ok(pid) = text.trim().parse() else {
                    thread::yield_now();
                    continue;
                };
                return pid;
            }
        },
    );
    assert_eq!(rig.registry.stop_delegates(), 1);
    let notice = reported(&rig);
    // The job ends as soon as the leader is reaped, not when the member
    // is gone.
    assert_eq!(notice.completed.status, Outcome::Cancelled);
    assert!(
        pids_exit(
            &[survivor],
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ),
        "the surviving member got SIGKILL"
    );
    assert!(
        group_empties(pgid, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the group retires once it is empty"
    );
    // Retired, not just empty, once the runner has run: without the
    // retire loop the pgid would stay listed after its members are gone.
    wait_retired(&rig.clock, &rig.timeline_handle(), pgid);
    assert!(!listed(pgid));
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_member_listed_past_the_bound_gets_sigkill_from_retire() {
    let dir = TempDir::new("fiber-delegate-retire-timer");
    let clock = FakeClock::new();
    // A live group with no delegate attached: only `retire` supervises
    // it, so every SIGKILL below is the retire timer's.
    let mut member = Command::new("sleep");
    member
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let (mut member, listing) = support::group::spawn(&mut member).unwrap();
    let pgid = member.id();
    let mut listing = Some(listing);
    let watchdog = Watchdog::group(pgid);
    let watch: Watch = Arc::new(
        |_: &SessionId, _: Option<u64>, _: &mut dyn FnMut(&Envelope)| {
            Err(std::io::Error::other("refused"))
        },
    );
    let (runner, stop) = Runner::new(
        crate::registry::mint_job_id(),
        mint_session_id(),
        dir.path().to_path_buf(),
        Arc::clone(&clock) as Arc<dyn contract::clock::Clock>,
        BOUND,
        1024,
        watch,
        None,
        None,
        None,
        None,
    );
    let timeline = runner.timeline();
    // The stop sets the bound; the member ignores nothing and no other
    // thread signals this group.
    stop.0();
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        runner.retire(&mut listing);
        let _sent = done_tx.send(());
    });
    let first_until = clock.origin() + Duration::from_secs(1);
    let mut mark = clock.advance_when_parked(
        Some(first_until),
        None,
        super::POLL,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    record_driver_advance(&timeline, &clock, super::POLL, Some(first_until));
    assert_eq!(
        kills(pgid),
        0,
        "retire must not send SIGKILL before the stop bound (`docs/delegates.md`, \"Lifetime\")"
    );
    for k in 2..=BOUND.as_secs() {
        let until = clock.origin() + Duration::from_secs(k);
        mark = clock.advance_when_parked(
            Some(until),
            None,
            super::POLL,
            &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        );
        record_driver_advance(&timeline, &clock, super::POLL, Some(until));
    }
    let after_bound = clock.origin() + BOUND + Duration::from_secs(1);
    assert!(
        clock.await_parked_since(
            &mark,
            Some(after_bound),
            fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ),
        "retire checks the timer and parks again past the bound"
    );
    assert!(kills(pgid) >= 1, "SIGKILL went out past the bound");

    let (reaped_tx, reaped_rx) = mpsc::channel();
    thread::spawn(move || {
        let _status = member.wait();
        let _sent = reaped_tx.send(());
    });
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&reaped_rx)
        .expect("the killed member was reaped");

    clock.advance_when_parked(
        Some(after_bound),
        None,
        super::POLL,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    record_driver_advance(&timeline, &clock, super::POLL, Some(after_bound));
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done_rx)
        .expect("retire returned once the group was empty");
    assert!(!listed(pgid));
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_new_seq_counts_and_a_replay_does_not() {
    let mut last = None;
    assert!(note_seq(&mut last, Some(1)));
    assert!(!note_seq(&mut last, Some(1)), "a replayed seq is not new");
    assert!(!note_seq(&mut last, Some(0)), "an older seq is not new");
    assert!(note_seq(&mut last, Some(2)));
    assert!(
        note_seq(&mut last, None),
        "a line without seq always counts"
    );
}

#[test]
fn a_blocked_watch_still_lets_a_stop_through() {
    let dir = TempDir::new("fiber-delegate-blocked-stop");
    let pidfile = dir.path().join("pid");
    let ready = dir.path().join("ready");
    let block = fifo(dir.path(), "block");
    let shell = format!(
        "echo $$ > '{}'; trap '' TERM; echo ready > '{}'; read _ < '{}'",
        pidfile.display(),
        ready.display(),
        block.display()
    );
    // The watch blocks until the test releases it; the runner must still
    // supervise the child: one watcher runs, and the stop timer fires on
    // the clock without it.
    let (release, gate) = mpsc::channel();
    let rig = rig(vec![WatchReply::Block(gate)]);
    let done = rig.start(&shell, BOUND, 1024);
    let pgid = pid_in_file(&pidfile);
    let watchdog = Watchdog::group(pgid);
    wait_ready(&ready);
    within(
        "the first watch call",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        {
            let script = Arc::clone(&rig.script);
            move || {
                while script.calls().is_empty() {
                    thread::yield_now();
                }
            }
        },
    );
    assert_eq!(rig.registry.stop_delegates(), 1);
    // The watch is blocked, so `outstanding` keeps the retry out of the
    // deadline: the runner parks at each poll horizon, then at the stop
    // bound (`docs/testing.md`, "Waits and timeouts": a test advances a
    // fake clock only after a signal that the code under test is waiting
    // on that clock). Nothing moves the clock before the stop, so the
    // bound is five polls on from the origin.
    let t0 = rig.clock.origin();
    for k in 1..=5 {
        let at = t0 + Duration::from_secs(k);
        assert!(
            rig.clock
                .await_parked(at, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
            "the runner parks until {at:?}"
        );
        rig.clock.advance_when_parked(
            Some(at),
            None,
            super::POLL,
            &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        );
        record_driver_advance(&rig.timeline_handle(), &rig.clock, super::POLL, Some(at));
    }
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Cancelled);
    assert_eq!(
        notice
            .completed
            .process
            .as_ref()
            .and_then(|process| process.signal.clone()),
        Some("SIGKILL".to_owned())
    );
    assert!(
        crate::delegate::group::sent_signals()
            .iter()
            .any(|(signalled, signal)| *signalled == pgid
                && *signal == rustix::process::Signal::KILL),
        "SIGKILL went out once the bound passed"
    );
    // Waiting for the runner to return rules out later watches and timer signals.
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&done)
        .expect("the runner returns after the stop");
    assert_eq!(
        rig.script.calls().len(),
        1,
        "one watcher runs while it is blocked, never one per wake"
    );
    drop(release);
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_blocked_watch_does_not_block_the_cap() {
    let dir = TempDir::new("fiber-delegate-blocked-cap");
    let block = fifo(dir.path(), "block");
    let shell = format!(
        "for i in 1 2 3 4; do echo filler-line >> '{}'; done; read _ < '{}'",
        "EVENTS",
        block.display()
    );
    let (release, gate) = mpsc::channel();
    let rig = rig(vec![WatchReply::Block(gate)]);
    let shell = shell.replace("EVENTS", &rig.events.to_string_lossy());
    // Backstop: kills the group if the test fails before the child exits.
    let watchdog = Watchdog::matching(&block.to_string_lossy());
    rig.start(&shell, BOUND, 32);
    // No line is ever delivered: the backoff wakes alone trip the cap.
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Failed);
    assert_eq!(
        notice
            .completed
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::OutputCap)
    );
    drop(release);
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn park_due_takes_the_earliest_live_bound() {
    let clock = FakeClock::new();
    let t0 = clock.now();
    let poll = t0 + Duration::from_secs(1);
    // A due retry pulls the deadline in.
    assert_eq!(
        park_due(
            poll,
            false,
            false,
            t0 + Duration::from_millis(50),
            None,
            None
        ),
        t0 + Duration::from_millis(50)
    );
    // A future retry leaves the horizon alone.
    assert_eq!(
        park_due(poll, false, false, t0 + Duration::from_secs(2), None, None),
        poll
    );
    // Once exited, a stale retry never pulls the deadline back: that
    // would spin instead of parking.
    assert_eq!(park_due(poll, true, false, t0, None, None), poll);
    // While a watcher runs, its stale retry never pulls it back either.
    assert_eq!(park_due(poll, false, true, t0, None, None), poll);
    // The stop timer clamps everything, exited or not.
    assert_eq!(
        park_due(
            poll,
            true,
            false,
            t0,
            Some(t0 + Duration::from_millis(500)),
            None
        ),
        t0 + Duration::from_millis(500)
    );
    assert_eq!(
        park_due(
            poll,
            false,
            false,
            t0 + Duration::from_millis(50),
            Some(t0 + Duration::from_millis(500)),
            None
        ),
        t0 + Duration::from_millis(50)
    );
}

#[test]
fn kill_due_matches_the_exact_boundaries() {
    let clock = FakeClock::new();
    let kill_at = clock.now() + Duration::from_secs(1);
    let tick = Duration::from_nanos(1);
    let before = kill_at.checked_sub(tick).unwrap();
    let after = kill_at.checked_add(tick).unwrap();

    for (case, kill_at, now, expected) in [
        ("no bound", None, kill_at, false),
        ("one tick before", Some(kill_at), before, false),
        ("at the bound", Some(kill_at), kill_at, true),
        ("one tick after", Some(kill_at), after, true),
    ] {
        assert_eq!(kill_due(kill_at, now), expected, "{case}");
    }
}

#[test]
fn cap_due_checks_once_per_poll_interval() {
    // Border table for the interval comparison: just below the interval
    // no check is due, exactly at it and just above one is. The below
    // row kills a `<=` or inverted mutant that would stat every
    // envelope; the at row kills a `>` mutant that would skip the due
    // check; the above row kills an `==` mutant that would check only at
    // the exact instant.
    let clock = FakeClock::new();
    let last = clock.now();
    assert!(cap_due(last, None, POLL), "the first envelope always stats");
    let tick = Duration::from_nanos(1);
    for (case, now, expected) in [
        (
            "just below the interval",
            last + POLL.checked_sub(tick).unwrap(),
            false,
        ),
        ("at the interval", last + POLL, true),
        ("just above the interval", last + POLL + tick, true),
    ] {
        assert_eq!(cap_due(now, Some(last), POLL), expected, "{case}");
    }
}

#[test]
fn over_len_trips_only_past_the_cap() {
    for (case, len, expected) in [
        ("below the cap", 7, false),
        ("at the cap", 8, false),
        ("past the cap", 9, true),
    ] {
        assert_eq!(over_len(len, 8), expected, "{case}");
    }
}

/// Runs one watch call delivering one envelope per `seq`, against `stat`.
fn run_watch(
    clock: &Arc<FakeClock>,
    shared: &Arc<Shared>,
    last_check: &Arc<Mutex<Option<Instant>>>,
    stat: Stat,
    cap: u64,
    seqs: std::ops::Range<u64>,
) {
    let lines: Vec<Envelope> = seqs.map(|seq| fiber_exited_line(seq, "Line.")).collect();
    let watch: Watch = Arc::new(
        move |_: &SessionId, _: Option<u64>, on_line: &mut dyn FnMut(&Envelope)| {
            for line in &lines {
                on_line(line);
            }
            Ok(Watched::Closed)
        },
    );
    let waker: Arc<dyn contract::clock::Wake> = Arc::new(Parker::new());
    Watcher {
        watch,
        session_id: SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        after: None,
        fold: Arc::new(Mutex::new(Fold::default())),
        shared: Arc::clone(shared),
        cap,
        clock: Arc::clone(clock) as Arc<dyn contract::clock::Clock>,
        last_check: Arc::clone(last_check),
        stat,
        output_path: std::path::PathBuf::from("missing.log"),
        wake: waker,
        on_usage: None,
        worktree_guard: None,
        timeline: Arc::clone(&shared.timeline),
        timing: None,
        job_id: crate::registry::mint_job_id(),
    }
    .run();
}

#[test]
fn the_watch_stats_the_log_once_per_poll_interval() {
    // Five envelopes inside one interval cost one stat; with the log
    // past the cap but the clock unmoved, no second stat sees it; past
    // the interval the next envelope stats again and the crossing halts
    // the job. The watch returns at once, so nothing parks on the clock
    // and no wait or deadline is needed.
    let clock = FakeClock::new();
    let stats = Arc::new(Mutex::new(0usize));
    let size = Arc::new(Mutex::new(0u64));
    let stat: Stat = {
        let stats = Arc::clone(&stats);
        let size = Arc::clone(&size);
        Arc::new(move || {
            *stats.lock().unwrap() += 1;
            *size.lock().unwrap()
        })
    };
    let as_clock: Arc<dyn contract::clock::Clock> = Arc::clone(&clock) as Arc<_>;
    let shared = Shared::new(as_clock, BOUND);
    let last_check: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let cap = 8u64;

    run_watch(&clock, &shared, &last_check, Arc::clone(&stat), cap, 1..6);
    assert_eq!(*stats.lock().unwrap(), 1, "one interval costs one stat");
    assert_eq!(shared.reason(), None);

    *size.lock().unwrap() = cap + 1;
    run_watch(&clock, &shared, &last_check, Arc::clone(&stat), cap, 6..7);
    assert_eq!(
        *stats.lock().unwrap(),
        1,
        "inside the interval nothing stats again"
    );
    assert_eq!(shared.reason(), None, "an unseen crossing halts nothing");

    // No code under test waits on the clock here; it moves the interval the stat check reads (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(POLL);
    run_watch(&clock, &shared, &last_check, Arc::clone(&stat), cap, 7..8);
    assert_eq!(*stats.lock().unwrap(), 2, "past the interval it stats");
    assert_eq!(shared.reason(), Some(Termination::OutputCap));
}

#[test]
fn the_watch_boundary_skips_an_earlier_run_exit() {
    // The child prints the same line the watch delivers for this run:
    // whether the reap or the watch wins the race, the fold sees the
    // live run's `fiber_exited`, never the replayed earlier one. The
    // reap may win before any watch runs, so the list may be empty.
    let line = json_line(9, "New.");
    let rig = rig(vec![WatchReply::Exited(vec![
        fiber_exited_line(5, "Old."),
        fiber_exited_line(9, "New."),
    ])]);
    let watchdog = Watchdog::matching("fiber-delegate-boundary");
    rig.start_after(
        &format!(": fiber-delegate-boundary; printf '%s\\n' '{line}'; exit 0"),
        BOUND,
        1024,
        Some(5),
    );
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("New.".into())
    );
    assert!(
        rig.script.afters().iter().all(|after| *after == Some(5)),
        "every watch call passes the boundary (none when the reap wins): {:?}",
        rig.script.afters()
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn no_boundary_takes_the_first_replayed_exit_as_today() {
    // The child prints the same line the watch delivers first: whether
    // the reap or the watch wins the race, the fold sees that exit, as
    // it did before any boundary. The reap may win before any watch
    // runs, so the list may be empty.
    let line = json_line(5, "Old.");
    let rig = rig(vec![WatchReply::Exited(vec![
        fiber_exited_line(5, "Old."),
        fiber_exited_line(9, "New."),
    ])]);
    let watchdog = Watchdog::matching("fiber-delegate-no-boundary");
    rig.start(
        &format!(": fiber-delegate-no-boundary; printf '%s\\n' '{line}'; exit 0"),
        BOUND,
        1024,
    );
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("Old.".into())
    );
    assert!(
        rig.script.afters().iter().all(|after| after.is_none()),
        "every watch call passes no boundary (none when the reap wins): {:?}",
        rig.script.afters()
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn the_fold_starts_from_the_run_boundary() {
    // The fold dedupes from the run's boundary: a replayed earlier run's
    // `fiber_exited` at the boundary never stands in for this run's, even
    // when the watch delivers it. The fake script filters at the boundary
    // as the real watch does, so this test drives the runner with a watch
    // that replays without filtering: the fold is the backstop. The child
    // blocks until the watch folded the stale line, so the stale line is always first; the
    // fresh line on stdout ends the run. Without the boundary the fold
    // takes the stale line and the run reports it instead.
    let rig = rig(vec![]);
    let stale = fiber_exited_line(5, "Old.");
    let fresh = json_line(9, "New.");
    let (called_tx, called_rx) = mpsc::channel();
    let seen: Arc<Mutex<Vec<Option<u64>>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_after = Arc::clone(&seen);
    let watch: Watch = Arc::new(
        move |_: &SessionId, after: Option<u64>, on_line: &mut dyn FnMut(&Envelope)| {
            seen_after.lock().unwrap().push(after);
            on_line(&stale);
            let _sent = called_tx.send(());
            Ok(Watched::Exited)
        },
    );
    let gate = TempDir::new("fiber-delegate-fold-boundary");
    let block = fifo(gate.path(), "block");
    let shell = format!(
        ": fiber-delegate-fold-boundary; read _ < '{}'; printf '%s\\n' '{fresh}'; exit 0",
        block.display()
    );
    let events = rig.events.clone();
    let launch: Launch = Arc::new(move |_: &Launched| {
        let mut command = Command::new("sh");
        command.args(["-c", shell.as_str()]);
        command
    });
    let (runner, stop) = Runner::new(
        rig.job.clone(),
        SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        events.clone(),
        Arc::clone(&rig.clock) as Arc<dyn contract::clock::Clock>,
        BOUND,
        1024,
        watch,
        Some(5),
        None,
        None,
        None,
    );
    let timeline = runner.timeline();
    *rig.timeline.lock().unwrap() = Some(Arc::clone(&timeline));
    let launched = Launched {
        worktree: None,
        depth: 1,
        session_id: SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        job_id: rig.job.clone(),
        parent: SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID"),
        prompt: "hi".into(),
        workspace: rig.events.parent().unwrap().to_path_buf(),
        added: Vec::new(),
        run_layer: Vec::new(),
        reviewer_enabled: true,
        sandbox: Vec::new(),
        start: Start::Fresh(Fresh::Spawn {
            model: "fake/m".into(),
            credential: None,
        }),
    };
    let (child, listing) = runner.spawn(&launch, &launched).unwrap();
    let (_started, finish) = rig.registry.open_started(
        rig.job.clone(),
        "delegate_spawn".into(),
        "scan".into(),
        events.to_string_lossy().into_owned(),
        stop,
        crate::support::identity(),
        crate::support::delegate_started(&rig.job.0),
    );
    let watchdog = Watchdog::matching("fiber-delegate-fold-boundary");
    thread::spawn(move || {
        runner.drive(child, Some(listing), finish);
    });
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&called_rx)
        .expect("the watch ran before the release");
    release_fifo(&block, b"go\n");
    let notice = reported(&rig);
    assert_eq!(notice.completed.status, Outcome::Completed);
    assert_eq!(
        notice.delegate.as_ref().map(|finish| finish.text.clone()),
        Some("New.".into())
    );
    let afters = seen.lock().unwrap().clone();
    assert!(
        !afters.is_empty() && afters.iter().all(|after| *after == Some(5)),
        "every watch call passes the boundary: {afters:?}"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn minted_command_ids_carry_their_prefix_and_differ() {
    let first = super::mint_command_id();
    let second = super::mint_command_id();
    for id in [&first, &second] {
        assert!(
            id.starts_with("c_"),
            "a command id carries its prefix: {id}"
        );
    }
    assert_ne!(first, second, "two mints differ");
}

/// A `usage_recorded` envelope as a delegate writes it: `seq` orders the
/// stream, the payload is the call's [`UsageRecorded`].
fn usage_envelope(seq: u64, generation: &str, cost: Option<f64>) -> Envelope {
    use contract::GenerationId;
    use contract::events::UsageRecorded;
    use contract::shapes::Tokens;
    let recorded = UsageRecorded {
        generation_id: GenerationId(generation.into()),
        model: "fake/m".into(),
        tokens: Tokens {
            input: 10,
            cache_read: 0,
            cache_write: std::collections::BTreeMap::new(),
            output: 5,
        },
        input_bytes: 100,
        input_media: None,
        web_searches: None,
        cost,
        subscription: None,
        extension: None,
        origin_session_id: None,
        reviewer: None,
        warming: None,
    };
    envelope(
        seq,
        "usage_recorded",
        serde_json::to_value(recorded).unwrap(),
    )
}

#[test]
fn the_stream_forwards_live_usage_past_the_run_boundary() {
    // The socket streams two live usage lines past `after`: the stream
    // claims each under the fold lock and forwards both in order. A
    // boundary check that drops past-`after` lines would forward none;
    // a dedup that forgets the first claim would forward the first
    // twice and drop the second. The shell prints the run's
    // `fiber_exited` to stdout: the drain folds it before the report,
    // so the notice is `Completed` whether or not the watcher beat the
    // reap (see #3005).
    let rig = rig(vec![WatchReply::Exited(vec![
        usage_envelope(2, "g_2", Some(0.1)),
        usage_envelope(3, "g_3", Some(0.2)),
        fiber_exited_line(4, "Done."),
    ])]);
    let exit = serde_json::to_string(&fiber_exited_line(4, "Done.")).unwrap();
    // The child blocks on a fifo until the watch starts: an instant
    // child would otherwise let the drive reap and report before its
    // first launch check ever runs, so no watcher would ever forward.
    let fifo = rig._dir.path().join("watch-started");
    fakes::fifo(&fifo);
    let shell = format!("read _ < '{}'; printf '%s\\n' '{exit}'", fifo.display());
    let waited = rig
        .start_timeout(
            &shell,
            BOUND,
            1 << 20,
            Some(1),
            None,
            Some(rig.registry.usage_forward()),
        )
        .0;
    let _waited = waited;
    // The watch started, so the launch happened and its delivery is
    // inevitable on the watcher's own thread: release the child. The
    // watcher's forwards and the runner's reap still race (see #3005),
    // so the take holds the Job and both lines whichever lands first.
    // Every bound here is liveness only.
    wait_calls(&rig, 1);
    within(
        "the child reads the fifo",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            std::fs::write(&fifo, "\n").unwrap();
        },
    );
    let (notice, usages) = take_report_with_usages(&rig, 2);
    let generations: Vec<&str> = usages
        .iter()
        .map(|(_, generation)| generation.as_str())
        .collect();
    assert_eq!(generations, ["g_2", "g_3"]);
    assert_eq!(notice.completed.status, Outcome::Completed);
}

/// The watcher has claimed a usage line but not yet handed it to the
/// registry when the runner reaps the child: the line still reaches the
/// parent (flaky `delegates_inherit_a_run_override_and_refreshed_denials`).
#[test]
fn a_usage_line_claimed_before_the_reap_still_reaches_the_parent() {
    let rig = rig(vec![WatchReply::Exited(vec![
        usage_envelope(2, "g_2", Some(0.1)),
        fiber_exited_line(3, "Done."),
    ])]);
    assert_usage_held_across_the_reap(&rig, 1, &["g_2"]);
}

/// The file replay claims every line it finds before it forwards the first,
/// so a runner that does not wait loses all the unforwarded ones: run
/// 52978734474 copied one of a delegate's three lines.
#[test]
fn every_usage_line_the_replay_claimed_before_the_reap_reaches_the_parent() {
    let rig = rig(vec![WatchReply::Exited(vec![fiber_exited_line(
        5, "Done.",
    )])]);
    // Logged, but missed by the stream.
    for (seq, generation) in [(2, "g_2"), (3, "g_3"), (4, "g_4")] {
        rig.script
            .persist(&usage_envelope(seq, generation, Some(0.1)));
    }
    assert_usage_held_across_the_reap(&rig, 2, &["g_2", "g_3", "g_4"]);
}

/// Holds the watcher's forward of its `hold`th usage line, lets the child
/// exit, and expects every line in `want` in the parent's inbox.
#[track_caller]
fn assert_usage_held_across_the_reap(rig: &Rig, hold: usize, want: &[&str]) {
    let (claimed_tx, claimed_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let forward = rig.registry.usage_forward();
    // As in production, the line names the session the job records.
    let session = crate::support::delegate_started(&rig.job.0).delegate_session_id;
    let forwards = std::sync::atomic::AtomicUsize::new(0);
    let held: super::UsageForward = Arc::new(move |_, line| {
        if forwards.fetch_add(1, Ordering::SeqCst) + 1 == hold {
            let _sent = claimed_tx.send(());
            Deadline::after(MUST_SUCCEED_WITHIN)
                .recv_or_fail(&release_rx.lock().unwrap(), "the forward to be released");
        }
        forward(session.clone(), line);
    });
    // The forward is released once the runner waits for it, or, from a
    // runner that does not wait, after its report.
    let waiting_tx = release_tx.clone();
    super::lock(&super::BEFORE_USAGE_WAIT).replace(Box::new(move || {
        let _released = waiting_tx.send(());
    }));
    let exit = serde_json::to_string(&fiber_exited_line(3, "Done.")).unwrap();
    let fifo = rig._dir.path().join("usage-claimed");
    fakes::fifo(&fifo);
    let shell = format!("read _ < '{}'; printf '%s\\n' '{exit}'", fifo.display());
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    let _waited = rig
        .start_timeout(&shell, BOUND, 1 << 20, None, None, Some(held))
        .0;
    wait_calls(rig, 1);
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&claimed_rx)
        .expect("the watcher claims the usage line");
    release_fifo(&fifo, b"go\n");
    let (_notice, usages) = reported_with_usage_before(rig, None);
    let _released = release_tx.send(());
    let usages = drain_streamed_usages(rig, usages, want.len());
    let generations: Vec<&str> = usages.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(generations, want);
    watchdog.stand_down(fakes::Deadline::after(MUST_SUCCEED_WITHIN));
}

/// Takes the runner's Job notice and `want` streamed usages in either
/// order (see #3005): stopping at the first Job would drop the lines
/// when the reap beats the watcher, and stopping at the lines would
/// drop the Job when the watcher wins. One scoped clock driver serves
/// the take, as [`reported_with_usage_before`]'s does; the bound is
/// liveness only, the plan's MUST_SUCCEED_WITHIN. The failure names
/// which half never arrived.
#[track_caller]
fn take_report_with_usages(
    rig: &Rig,
    want: usize,
) -> (contract::inbox::JobNotice, Vec<(SessionId, String)>) {
    let stop = Arc::new(AtomicBool::new(false));
    let clock = Arc::clone(&rig.clock);
    let script = Arc::clone(&rig.script);
    let started = Arc::clone(&rig.runner_started);
    let timeline = rig.timeline_handle();
    let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
    thread::scope(|scope| {
        scope.spawn(|| {
            drive_runner_clock(&stop, &clock, &script, &started, &timeline, &deadline, None);
        });
        let mut usages = Vec::new();
        let mut notice = None;
        while notice.is_none() || usages.len() < want {
            match deadline.recv(&rig.inbox) {
                Ok(Delivery::Job(got)) => {
                    if notice.is_none() {
                        notice = Some(got);
                    }
                }
                Ok(Delivery::DelegateUsage { session, line }) => {
                    usages.push((session, line.generation_id.0.clone()));
                }
                Ok(other) => {
                    stop.store(true, Ordering::Relaxed);
                    panic!("expected the report or the streamed usage, got {other:?}");
                }
                Err(_) => {
                    stop.store(true, Ordering::Relaxed);
                    panic!(
                        "the report and the streamed usage never arrived; job={} usages={want} got={}; {}",
                        notice.is_some(),
                        usages.len(),
                        expiry_diagnostic(&deadline, rig),
                    );
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        (notice.unwrap(), usages)
    })
}

/// Collects streamed `DelegateUsage` deliveries until `want` have
/// arrived, after the run already reported: the watcher's forwards
/// always follow on the inbox (the tap runs before each offer), so a
/// Job that precedes them (see #3005) only delays this drain. The
/// bound is the plan's MUST_SUCCEED_WITHIN: under saturation the
/// watcher thread can go unscheduled past the old 3s report deadline
/// (see #3001).
fn drain_streamed_usages(
    rig: &Rig,
    mut usages: Vec<(SessionId, String)>,
    want: usize,
) -> Vec<(SessionId, String)> {
    let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
    while usages.len() < want {
        match deadline.recv(&rig.inbox) {
            Ok(Delivery::DelegateUsage { session, line }) => {
                usages.push((session, line.generation_id.0.clone()));
            }
            Ok(other) => panic!("expected the streamed usage, got {other:?}"),
            Err(_) => panic!("the streamed usage never arrived"),
        }
    }
    usages
}

#[test]
fn the_watcher_tap_forwards_well_formed_usage_and_drops_malformed() {
    let rig = rig(vec![WatchReply::Exited(vec![
        usage_envelope(1, "g_1", Some(0.1)),
        envelope(2, "usage_recorded", serde_json::json!({})),
        fiber_exited_line(3, "Done."),
    ])]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let tapped = Arc::clone(&seen);
    rig.registry.install_usage_tap(Some(Arc::new(move |line| {
        tapped.lock().unwrap().push(line.generation_id.0.clone());
    })));
    // The shell prints the run's `fiber_exited` to stdout: the drain
    // folds it before the report, so the notice is `Completed` whether
    // or not the watcher beat the reap (see #3005).
    let exit = serde_json::to_string(&fiber_exited_line(3, "Done.")).unwrap();
    // The child blocks on a fifo until the watch starts: an instant
    // child would otherwise let the drive reap and report before its
    // first launch ever runs, so no watcher would ever forward (see
    // #3364).
    let fifo = rig._dir.path().join("watch-started");
    fakes::fifo(&fifo);
    let shell = format!("read _ < '{}'; printf '%s\\n' '{exit}'", fifo.display());
    // The watchdog owns teardown: dropping it kills the child blocked
    // on the fifo, so a failure before the release leaves nothing
    // parked.
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    let waited = rig
        .start_timeout(
            &shell,
            BOUND,
            1 << 20,
            None,
            None,
            Some(rig.registry.usage_forward()),
        )
        .0;
    let _waited = waited;
    // The watch started, so the launch happened and its delivery is
    // inevitable on the watcher's own thread: release the child. The
    // watcher's forwards and the runner's reap still race (see #3005),
    // so the take holds the Job and the streamed line whichever lands
    // first. Every bound here is liveness only.
    wait_calls(&rig, 1);
    release_fifo(&fifo, b"go\n");
    // The well-formed line reaches the tap with the delegate's session id;
    // the malformed one never does, and `fiber_exited` still ends watch.
    // The tap runs before the inbox offer on the same forward, so a
    // streamed line the take holds proves the tap saw it first.
    let (notice, usages) = take_report_with_usages(&rig, 1);
    assert_eq!(seen.lock().unwrap().as_slice(), ["g_1"]);
    assert_eq!(usages.len(), 1);
    assert_eq!(
        usages[0].0,
        SessionId::parse("s_efdc31613ea05900").expect("canonical session ID")
    );
    assert_eq!(usages[0].1, "g_1");
    assert_eq!(notice.completed.status, Outcome::Completed);
    // After `fiber_exited` the runner starts no further watch
    // (`docs/delegates.md`, "Lifetime"): the started watcher is the only
    // call.
    assert_eq!(
        rig.script.calls().len(),
        1,
        "the started watcher is the only watch"
    );
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// Runs one watch call against a log file holding `file_seqs` usage
/// lines while the socket yields `streamed` then closes, collecting the
/// forwarded generations in order: what the backfill replays, what the
/// socket streams, and what neither sends twice.
fn run_backfill(
    file_seqs: &[u64],
    streamed: Vec<Envelope>,
    after: Option<u64>,
) -> Vec<(SessionId, String)> {
    let dir = TempDir::new("fiber-backfill");
    let path = dir.path().join("events.jsonl");
    let mut text = String::new();
    for seq in file_seqs {
        text.push_str(
            &serde_json::to_string(&usage_envelope(*seq, &format!("g_{seq}"), Some(0.1))).unwrap(),
        );
        text.push('\n');
    }
    std::fs::write(&path, text).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let tapped = Arc::clone(&seen);
    let on_usage: super::UsageForward = Arc::new(
        move |session: SessionId, line: contract::events::UsageRecorded| {
            tapped
                .lock()
                .unwrap()
                .push((session, line.generation_id.0.clone()));
        },
    );
    let watch: Watch = Arc::new(
        move |_: &SessionId, _: Option<u64>, on_line: &mut dyn FnMut(&Envelope)| {
            for line in &streamed {
                on_line(line);
            }
            Ok(Watched::Closed)
        },
    );
    let clock = FakeClock::new();
    let shared = Shared::new(Arc::clone(&clock) as Arc<dyn contract::clock::Clock>, BOUND);
    let waker: Arc<dyn contract::clock::Wake> = Arc::new(Parker::new());
    Watcher {
        watch,
        session_id: SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
        after,
        fold: Arc::new(Mutex::new(Fold::default())),
        shared: Arc::clone(&shared),
        cap: 1 << 20,
        clock: Arc::clone(&clock) as Arc<dyn contract::clock::Clock>,
        last_check: Arc::new(Mutex::new(None)),
        stat: Arc::new(|| 0),
        output_path: path,
        wake: waker,
        on_usage: Some(on_usage),
        worktree_guard: None,
        timeline: Arc::clone(&shared.timeline),
        timing: None,
        job_id: crate::registry::mint_job_id(),
    }
    .run();
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter().all(|(session, _)| *session
            == SessionId::parse("s_efdc31613ea05900").expect("canonical session ID")),
        "every forward names the delegate's session: {seen:?}"
    );
    seen
}

#[test]
fn the_backfill_forwards_file_usage_the_socket_missed() {
    // The socket closes without yielding: a delegate that exits before
    // the first subscribe connects still forwards its file's usage, in
    // `seq` order.
    let seen = run_backfill(&[1, 2], Vec::new(), None);
    let generations: Vec<&str> = seen
        .iter()
        .map(|(_, generation)| generation.as_str())
        .collect();
    assert_eq!(generations, ["g_1", "g_2"]);
}

#[test]
fn the_backfill_skips_what_the_socket_streamed() {
    // The socket streams `g_1` live; the file holds `g_1` and `g_2`: the
    // backfill sends only `g_2`, so neither path forwards a `seq` twice.
    let seen = run_backfill(&[1, 2], vec![usage_envelope(1, "g_1", Some(0.1))], None);
    let generations: Vec<&str> = seen
        .iter()
        .map(|(_, generation)| generation.as_str())
        .collect();
    assert_eq!(generations, ["g_1", "g_2"]);
}

#[test]
fn the_backfill_skips_lines_at_or_before_after() {
    // The run's boundary is `after`: a line at or before it belongs to
    // an earlier run, so the backfill forwards only past it.
    let seen = run_backfill(&[1, 2], Vec::new(), Some(1));
    let generations: Vec<&str> = seen
        .iter()
        .map(|(_, generation)| generation.as_str())
        .collect();
    assert_eq!(generations, ["g_2"]);
}

#[test]
fn the_reap_replays_file_usage_the_socket_never_saw() {
    // The socket closes without yielding: the delegate writes its usage
    // straight to its log file and exits. The reap's file replay still
    // forwards the line once, whichever of the watch-end and reap-end
    // replays runs first.
    let rig = rig(vec![WatchReply::Closed(Vec::new())]);
    let line = serde_json::to_string(&usage_envelope(9, "g_9", Some(0.5))).unwrap();
    let shell = format!(
        "printf '%s\\n' '{line}' >> '{}'; exit 0",
        rig.events.display()
    );
    let waited = rig
        .start_timeout(
            &shell,
            BOUND,
            1 << 20,
            None,
            None,
            Some(rig.registry.usage_forward()),
        )
        .0;
    let _waited = waited;
    let (notice, usages) = take_report_with_usages(&rig, 1);
    assert_eq!(usages.len(), 1, "the file line forwards once: {usages:?}");
    assert_eq!(
        usages[0].0,
        SessionId::parse("s_efdc31613ea05900").expect("canonical session ID")
    );
    assert_eq!(usages[0].1, "g_9");
    // The bare shell reports no `fiber_exited`, so the job ends without
    // a result; the forward is what this test proves.
    let _ = notice;
}

/// Runs two file replays sharing one fold against a pre-written two-line
/// usage file, forcing the loser's claim inside the winner's forward:
/// the winner's first forward signals `entered`, then parks at the
/// barrier until the test has run the loser to completion and released
/// it. Later forwards pass through, so the barrier sees exactly two
/// parties on old and new code alike. The `entered` receive is the
/// signal the winner is waiting (`docs/testing.md`, "Waits and timeouts");
/// the barrier release is the loser's completion. Returns the forwarded
/// generations in forward order.
fn raced_replays() -> Vec<String> {
    let dir = TempDir::new("fiber-replay-race");
    let path = dir.path().join("events.jsonl");
    let mut text = String::new();
    for seq in [9, 10] {
        text.push_str(
            &serde_json::to_string(&usage_envelope(seq, &format!("g_{seq}"), Some(0.5))).unwrap(),
        );
        text.push('\n');
    }
    std::fs::write(&path, text).unwrap();
    let fold = Arc::new(Mutex::new(Fold::default()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (entered_tx, entered_rx) = mpsc::channel::<String>();
    let release = Arc::new(Barrier::new(2));
    let parked = Arc::new(AtomicBool::new(false));
    let session = SessionId::parse("s_efdc31613ea05900").expect("canonical session ID");
    let on_usage: super::UsageForward = {
        let seen = Arc::clone(&seen);
        let release = Arc::clone(&release);
        let parked = Arc::clone(&parked);
        Arc::new(move |_: SessionId, line: contract::events::UsageRecorded| {
            seen.lock().unwrap().push(line.generation_id.0.clone());
            let _sent = entered_tx.send(line.generation_id.0.clone());
            if !parked.swap(true, Ordering::SeqCst) {
                release.wait();
            }
        })
    };
    let first = {
        let path = path.clone();
        let fold = Arc::clone(&fold);
        let session = session.clone();
        let on_usage = on_usage.clone();
        thread::spawn(move || {
            Watcher::replay_usage(&path, None, &fold, &session, &Some(on_usage));
        })
    };
    // The winner is parked inside its forward; the loser now runs to
    // completion on this thread, so the order is forced, never raced.
    let entered = Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&entered_rx);
    assert!(entered.is_ok(), "the first replay forwards");
    Watcher::replay_usage(&path, None, &fold, &session, &Some(Arc::clone(&on_usage)));
    release.wait();
    first.join().unwrap();
    let forwarded = seen.lock().unwrap().clone();
    assert_eq!(
        forwarded,
        ["g_9", "g_10"],
        "the file lines forward once: {forwarded:?}"
    );
    // A third replay past the race still forwards nothing: the claim
    // holds, so neither a smaller `seq` nor a repeat slips through.
    Watcher::replay_usage(&path, None, &fold, &session, &Some(Arc::clone(&on_usage)));
    seen.lock().unwrap().clone()
}

#[test]
fn the_watch_replay_wins_when_it_runs_first() {
    // The spawned thread stands for the watch-end backfill, this thread
    // for the reap-end replay: the watch claims the line before the reap
    // runs, the reap finds it sent and forwards nothing, so the line
    // forwards exactly once. Both orders land on the one shared claim.
    // Flipping the claim back to check-then-act lets the reap claim
    // inside the watch's forward and forwards twice.
    let seen = raced_replays();
    assert_eq!(
        seen,
        ["g_9", "g_10"],
        "the file lines forward once: {seen:?}"
    );
}

/// The running spend the tap drives: a budget, and a stop-all counter
/// standing in for the loop's delegate stop. Per-generation delta
/// arithmetic is production logic owned loop-side (see the tripwire
/// `pending_tests`); this fake only accumulates, never folds.
struct TripTap {
    sum: Mutex<f64>,
    budget: f64,
    tripped: AtomicBool,
    stops: std::sync::atomic::AtomicUsize,
}

impl TripTap {
    fn tap(&self, line: &contract::events::UsageRecorded) {
        let sum = {
            let mut sum = self.sum.lock().unwrap();
            *sum += line.cost.unwrap_or(0.0);
            *sum
        };
        if sum >= self.budget && !self.tripped.swap(true, Ordering::SeqCst) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn sum(&self) -> f64 {
        *self.sum.lock().unwrap()
    }

    fn stops(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }
}

#[test]
fn the_trip_calls_stop_once_on_crossing_and_never_before() {
    // The socket streams three usage lines crossing the budget, but the
    // watcher parks on the crossing line before its fold: the first
    // delivery of seq 2 persists to the log, then waits. The runner,
    // held past its take until that park, reaps and replays the file
    // synchronously before the report, so the crossing runs on the
    // file-replay path while the watcher is still parked (see #3005).
    // Without the fake's persistence the replay finds nothing and the
    // trip never fires; with it the parked delivery loses the claim and
    // nothing forwards twice. Streamed delivery stays covered by the
    // tap tests.
    let dir = TempDir::new("fiber-delegate-trip");
    let fifo = fifo(dir.path(), "release");
    let shell = format!("read _ < '{}'; exit 0", fifo.display());
    let rig = rig(vec![WatchReply::Closed(vec![
        usage_envelope(1, "g_1", Some(0.1)),
        usage_envelope(2, "g_2", Some(0.15)),
        usage_envelope(3, "g_3", Some(0.1)),
    ])]);
    // One-shot gate on watcher-thread delivery of the crossing line:
    // the parked signal carries the parked line's `seq`, so holding
    // any other line fails here instead of tripping later.
    let (parked_rx, release_tx) = rig.script.gate_seq(2);
    let trip = Arc::new(TripTap {
        sum: Mutex::new(0.0),
        budget: 0.2,
        tripped: AtomicBool::new(false),
        stops: std::sync::atomic::AtomicUsize::new(0),
    });
    let tapped = Arc::clone(&trip);
    rig.registry.install_usage_tap(Some(Arc::new(move |line| {
        tapped.tap(&line);
    })));
    // Backstop: kills the group if the test fails before the child exits.
    let watchdog = Watchdog::matching(&fifo.to_string_lossy());
    let done = rig
        .start_timeout(
            &shell,
            BOUND,
            1 << 20,
            None,
            None,
            Some(rig.registry.usage_forward()),
        )
        .0;
    let _done = done;
    wait_calls(&rig, 1);
    // One-shot pause between the result take and the launch decision,
    // so the runner cannot reach the reap before the watcher parks.
    let (reached_tx, reached_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    super::lock(&super::AFTER_TAKE_RESULT).replace(Box::new(move || {
        let _sent = reached_tx.send(());
        let _released = go_rx.recv();
    }));
    // Wakes the parked runner into the pause: the clock moves only to
    // the runner's own park (`docs/testing.md`, "Waits and timeouts": a
    // test advances a fake clock only after a signal that the code under
    // test is waiting on that clock).
    let at = rig.script.calls()[0];
    rig.clock.advance_when_parked(
        Some(at + super::POLL),
        None,
        super::POLL,
        &Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    );
    record_driver_advance(
        &rig.timeline_handle(),
        &rig.clock,
        super::POLL,
        Some(at + super::POLL),
    );
    // The crossing line persisted and parked before its fold: the first
    // line already streamed below the budget, so only the replay can
    // trip the crossing from here.
    assert_eq!(
        Deadline::after(fakes::MUST_SUCCEED_WITHIN)
            .recv(&parked_rx)
            .expect("the watcher parks on the crossing line"),
        2,
        "the gate holds the crossing line, not an earlier one"
    );
    Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        .recv(&reached_rx)
        .expect("the runner pauses between the take and the launch");
    // The child may exit only once the runner is held and the watcher
    // is parked: the reap's synchronous replay then wins the crossing
    // claim, and the released runner reports after it.
    release_fifo(&fifo, b"go\n");
    go_tx.send(()).expect("the runner resumes to the launch");
    // The replay runs before the report, so the crossing and the single
    // stop land here while the watcher is still parked: the file, not
    // the socket, delivered the crossing line.
    let (notice, usages) = take_report_with_usages(&rig, 2);
    assert_eq!(trip.sum(), 0.25);
    // Releases the watcher: its parked delivery loses the already-won
    // claim, the last line forwards once, and nothing trips again.
    release_tx
        .send(())
        .expect("the parked watcher takes its release");
    let usages = drain_streamed_usages(&rig, usages, 3);
    let mut generations: Vec<&str> = usages
        .iter()
        .map(|(_, generation)| generation.as_str())
        .collect();
    generations.sort_unstable();
    assert_eq!(generations, ["g_1", "g_2", "g_3"]);
    assert_eq!(trip.sum(), 0.35);
    assert_eq!(trip.stops(), 1);
    // The bare shell and the closed socket report no `fiber_exited`,
    // so the job ends without a result; the trip is what this test
    // proves.
    assert_eq!(notice.completed.status, Outcome::Failed);
    watchdog.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_correction_applies_only_its_delta() {
    let rig = rig(vec![WatchReply::Exited(vec![
        usage_envelope(1, "g_1", Some(0.1)),
        usage_envelope(2, "g_1", Some(0.18)),
        fiber_exited_line(3, "Done."),
    ])]);
    let trip = Arc::new(TripTap {
        sum: Mutex::new(0.0),
        budget: 10.0,
        tripped: AtomicBool::new(false),
        stops: std::sync::atomic::AtomicUsize::new(0),
    });
    let tapped = Arc::clone(&trip);
    rig.registry.install_usage_tap(Some(Arc::new(move |line| {
        tapped.tap(&line);
    })));
    // The shell prints the run's `fiber_exited` to stdout: the drain
    // folds it before the report, so the notice is `Completed` whether
    // or not the watcher beat the reap (see #3005).
    let exit = serde_json::to_string(&fiber_exited_line(3, "Done.")).unwrap();
    // The child blocks on a fifo until the watch starts: an instant
    // child would otherwise let the drive reap and report before its
    // first launch check ever runs, so no watcher would ever forward.
    let fifo = rig._dir.path().join("watch-started");
    fakes::fifo(&fifo);
    let shell = format!("read _ < '{}'; printf '%s\\n' '{exit}'", fifo.display());
    let waited = rig
        .start_timeout(
            &shell,
            BOUND,
            1 << 20,
            None,
            None,
            Some(rig.registry.usage_forward()),
        )
        .0;
    let _waited = waited;
    // The watch started, so the launch happened and its delivery is
    // inevitable on the watcher's own thread: release the child. The
    // watcher's forwards and the runner's reap still race (see #3005),
    // so the take holds the Job and both lines whichever lands first,
    // and the tap is read only after the take holds both streamed
    // lines. Every bound here is liveness only.
    wait_calls(&rig, 1);
    within(
        "the child reads the fifo",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            std::fs::write(&fifo, "\n").unwrap();
        },
    );
    let (notice, usages) = take_report_with_usages(&rig, 2);
    // Both arrivals of the corrected generation stream exactly once,
    // and neither trips the budget. The delta arithmetic itself is
    // production logic proved loop-side (the tripwire `pending_tests`),
    // so no per-generation sum is asserted here.
    assert_eq!(trip.stops(), 0);
    assert_eq!(usages.len(), 2);
    assert_eq!(notice.completed.status, Outcome::Completed);
}

#[test]
fn sibling_arrivals_racing_a_publication_lose_no_delta_and_trip_once() {
    let rig = rig(vec![WatchReply::Exited(vec![fiber_exited_line(
        1, "Done.",
    )])]);
    let trip = Arc::new(TripTap {
        sum: Mutex::new(0.0),
        budget: 0.5,
        tripped: AtomicBool::new(false),
        stops: std::sync::atomic::AtomicUsize::new(0),
    });
    rig.registry.install_usage_tap(Some(Arc::new({
        let trip = Arc::clone(&trip);
        move |line| trip.tap(&line)
    })));
    let forward = rig.registry.usage_forward();
    // Sibling watcher threads forward distinct generations while the
    // publication reads beside them: every delta lands, and the crossing
    // trips exactly once.
    std::thread::scope(|scope| {
        for thread in 0..8 {
            let forward = Arc::clone(&forward);
            scope.spawn(move || {
                for n in 0..4 {
                    let generation = format!("g_{thread}_{n}");
                    forward(
                        SessionId::parse("s_efdc31613ea05900").expect("canonical session ID"),
                        contract::events::UsageRecorded {
                            generation_id: contract::GenerationId(generation),
                            model: "fake/m".into(),
                            tokens: contract::shapes::Tokens {
                                input: 10,
                                cache_read: 0,
                                cache_write: std::collections::BTreeMap::new(),
                                output: 5,
                            },
                            input_bytes: 100,
                            input_media: None,
                            web_searches: None,
                            cost: Some(0.05),
                            subscription: None,
                            extension: None,
                            origin_session_id: None,
                            reviewer: None,
                            warming: None,
                        },
                    );
                }
            });
        }
    });
    assert!((trip.sum() - 1.6).abs() < 1e-9);
    assert_eq!(trip.stops(), 1);
}
