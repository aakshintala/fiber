//! `jobs` list, wait and stop.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use fakes::MUST_SUCCEED_WITHIN;
use std::io::{BufRead, Write as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use contract::clock::{Clock, Wake};
use contract::events::{DelegateFinished, DelegateStarted, JobCompleted, Outcome};
use contract::jobs::{End, JobRecord, Opening, Stop, Taken};
use contract::shapes::{ContentPart, Effect, Failure, Process, ProviderFailure, Usage};
use contract::tool::{Answered, Ask, Asking, Cancel, Effects, Output, Tool};
use contract::{ActionId, ErrorCode, JobId, SessionId};
use fakes::Deadline;
use fakes::clock::FakeClock;
use fakes::{CancelToken, Recorder, TempDir, Watchdog, group_empties, kill_group};
use serde_json::{Map, Value, json};

use super::JobsTool;
use crate::Registry;

fn args(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            panic!("arguments are an object")
        }
    }
}

/// Takes a wait's output with the deadline, failing at the caller's
/// line: `#[track_caller]` cannot cross the `map` closure below.
#[track_caller]
fn take_output(rx: &mpsc::Receiver<Output>) -> Output {
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(rx)
        .expect("a wait returned")
}

/// What the output's `Settle` takes: the run's news through its end
/// mark, once, in queue order.
fn settled(output: &Output) -> Vec<Taken> {
    (output.settle.clone().expect("an ended answer settles").0)()
}

fn text_of(output: &Output) -> &str {
    match output.content.first() {
        Some(ContentPart::Text { text }) => text,
        other => panic!("expected text, got {other:?}"),
    }
}

fn run(tool: &JobsTool, value: Value, cancel: &dyn Cancel) -> Output {
    tool.run(&args(value), cancel, &Recorder::default())
}

fn run_with_effects(
    tool: &JobsTool,
    value: Value,
    effects: &Effects,
    cancel: &dyn Cancel,
) -> Output {
    tool.run_with_effects(&args(value), effects, cancel, &Recorder::default(), &NoAsk)
}

struct NoAsk;

impl Ask for NoAsk {
    fn action(&self) -> ActionId {
        ActionId("a_1".into())
    }

    fn answerable(&self) -> bool {
        false
    }

    fn ask(&self, _asking: Asking) -> Answered {
        Answered::NoAnswer
    }
}

fn setup(clock: Arc<dyn Clock>) -> (TempDir, Arc<Registry>, JobsTool) {
    let (dir, registry) = crate::support::registry_with(clock);
    let tool = JobsTool::new(Arc::clone(&registry));
    (dir, registry, tool)
}

fn open(registry: &Arc<Registry>, description: &str, stop: Stop) -> contract::jobs::Opened {
    registry
        .open(Opening {
            tool: "shell".into(),
            description: description.into(),
            stop,
            lines: false,
            input: None,

            identity: None,
            detached: None,
        })
        .unwrap()
}

fn idle_stop() -> Stop {
    Stop(Box::new(|| {}))
}

fn completed(id: &str, status: Outcome) -> JobCompleted {
    JobCompleted {
        job_id: JobId(id.into()),
        status,
        error: None,
        process: None,
        output_tail: None,
        notice: None,
        changed_by: None,
        protected_paths: None,
    }
}

struct RecordingClock {
    inner: Arc<FakeClock>,
    untils: Mutex<Vec<Option<Instant>>>,
    cv: Condvar,
    /// When set, [`Clock::now`] returns this instead of the inner clock.
    /// A `now` near the end of `Instant`'s range makes `u64::MAX`
    /// milliseconds overflow `checked_add`.
    at: Mutex<Option<Instant>>,
}

impl RecordingClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: FakeClock::new(),
            untils: Mutex::new(Vec::new()),
            cv: Condvar::new(),
            at: Mutex::new(None),
        })
    }

    /// `now()` stays at `at`. Used so a timeout can overflow the clock.
    fn set_now(&self, at: Instant) {
        *self.at.lock().unwrap() = Some(at);
    }

    /// The `until` values `wait_until` has been called with. Waits until the
    /// first one is recorded.
    fn await_first(&self) -> Vec<Option<Instant>> {
        let guard = self.untils.lock().unwrap();
        let (guard, timeout) = self
            .cv
            .wait_timeout_while(guard, MUST_SUCCEED_WITHIN, |untils| untils.is_empty())
            .unwrap();
        assert!(!timeout.timed_out(), "the wait did not reach the clock");
        guard.clone()
    }
}

impl Clock for RecordingClock {
    fn now(&self) -> Instant {
        self.at.lock().unwrap().unwrap_or_else(|| self.inner.now())
    }

    fn wall(&self) -> SystemTime {
        self.inner.wall()
    }

    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }

    fn wait_until(&self, until: Option<Instant>, wait: &mut dyn FnMut(Option<Duration>)) {
        {
            let mut guard = self.untils.lock().unwrap();
            guard.push(until);
            self.cv.notify_all();
        }
        self.inner.wait_until(until, wait);
    }

    fn subscribe(&self, waker: Weak<dyn Wake>) {
        self.inner.subscribe(waker);
    }
}

#[test]
fn schema_explains_wait_notifications_and_timeout_scale() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, _registry, tool) = setup(clock);
    let definition = tool.definition();
    let action = definition.input_schema["properties"]["action"]["description"]
        .as_str()
        .unwrap();
    assert_eq!(
        action,
        "`list` shows the session's jobs, `wait` blocks until a job ends or the timeout; each job's end is reported to the model when it happens, so wait only when there is nothing else to do. `write` types into a job started with `tty`, and `stop` asks a job to stop."
    );
    let timeout = definition.input_schema["properties"]["timeout_ms"]["description"]
        .as_str()
        .unwrap();
    assert_eq!(
        timeout,
        "How long `wait` blocks, in milliseconds. Required by `wait`. Size it to the job: a test run 120000, a cargo build 600000. For `write`, how long to collect output: 250 by default, at most 30000."
    );
}

#[test]
fn effects_follow_the_action() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, _registry, tool) = setup(clock);
    let of = |action: &str| tool.effects(&args(json!({"action": action}))).unwrap();
    let list = of("list");
    let wait = of("wait");
    let stop = of("stop");
    let write = of("write");
    assert_eq!(write.declared.effects, vec![Effect::Executes]);
    assert!(!write.declared.reversible);
    assert_eq!(write.declared.paths, None);
    assert_eq!(write.subject, Some(String::new()));
    assert_eq!(list.declared.effects, vec![Effect::Reads]);
    assert!(list.declared.reversible);
    assert_eq!(list.declared.paths, None);
    assert_eq!(wait.declared, list.declared);
    assert!(stop.declared.effects.is_empty());
    assert!(!stop.declared.reversible);
    assert_eq!(stop.declared.paths, None);
    for effects in [&list, &wait, &stop] {
        assert_eq!(effects.subject, Some(String::new()));
        assert_eq!(effects.prefix, None);
    }
    let missing = tool.effects(&Map::new()).unwrap_err();
    assert!(missing.to_string().contains("action"), "{missing}");
}

#[test]
fn list_is_empty_then_shows_jobs_in_start_order() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    let empty = run(&tool, json!({"action": "list"}), &cancel);
    assert!(empty.error.is_none());
    assert!(empty.settle.is_none());
    assert_eq!(text_of(&empty), "No jobs.\n");

    let running = open(&registry, "npm test", idle_stop());
    let ended = open(&registry, "build", idle_stop());
    let running_id = running.started.job_id.0.clone();
    let ended_id = ended.started.job_id.0.clone();
    let running_path = running.path.clone();
    let ended_path = ended.path.clone();
    (ended.end.0)(completed(&ended_id, Outcome::Completed));
    let listed = run(&tool, json!({"action": "list"}), &cancel);
    assert!(listed.error.is_none());
    assert!(
        listed.settle.is_none(),
        "list does not deliver a completion"
    );
    assert_eq!(
        text_of(&listed),
        format!(
            "{running_id} running npm test \u{2014} {}\n{ended_id} completed build \u{2014} {}\n",
            running_path.display(),
            ended_path.display()
        )
    );
    // Listing did not claim the ended job.
    let waited = run(
        &tool,
        json!({"action": "wait", "job_id": ended_id, "timeout_ms": 0}),
        &cancel,
    );
    assert!(waited.error.is_none());
    assert!(matches!(
        &settled(&waited)[..],
        [Taken {
            record: JobRecord::Completed(_),
            ..
        }]
    ));
    drop(running.end);
}

/// Records an ended Fiber delegate that failed with the stored
/// message: the listing shows that message, and the log path only when
/// the log is really there. `harness` names the harness the run
/// recorded, so a foreign harness pins the unchanged format.
fn failed_delegate(
    registry: &Arc<Registry>,
    description: &str,
    output: &str,
    harness: &str,
) -> String {
    let id = crate::registry::mint_job_id();
    let delegate = DelegateStarted {
        job_id: id.clone(),
        delegate_session_id: SessionId::parse(("s_d000000000000001".to_owned()).as_str())
            .expect("canonical session ID"),
        harness: harness.into(),
        model: "fiber:fake/m".into(),
        workspace: "/w".into(),
        worktree: None,
        forked_from: None,
    };
    let (_started, finish) = registry.open_started(
        id.clone(),
        "delegate_spawn".into(),
        description.into(),
        output.into(),
        idle_stop(),
        crate::support::identity(),
        delegate,
    );
    finish.report(
        JobCompleted {
            job_id: id.clone(),
            status: Outcome::Failed,
            error: Some(Failure {
                code: ErrorCode::InvalidArguments,
                message: "Bad model.".into(),
                retry_after_ms: None,
                provider: None,
            }),
            process: Some(Process {
                exit_code: Some(1),
                signal: None,
                timed_out: false,
            }),
            output_tail: None,

            notice: None,
            changed_by: None,
            protected_paths: None,
        },
        Some(DelegateFinished {
            job_id: id.clone(),
            text: String::new(),
            artifact: None,
            artifact_absolute: None,
            questions: None,
            usage: Usage::default(),
            worktree: None,

            changed_by: None,
        }),
    );
    id.0.clone()
}

#[test]
fn an_ended_fiber_delegate_without_its_log_lists_its_error_and_no_path() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    // Never created: the child failed before its session existed.
    let output = dir
        .path()
        .join("sessions")
        .join("s_missing")
        .join("events.jsonl");
    let output = output.to_string_lossy().into_owned();
    assert!(std::fs::metadata(&output).is_err());
    let id = failed_delegate(&registry, "scan", &output, "fiber");
    let listed = run(&tool, json!({"action": "list"}), &cancel);
    assert!(listed.error.is_none());
    assert_eq!(
        text_of(&listed),
        format!("{id} failed scan \u{2014} Bad model.\n")
    );
    // The whole recorded path is gone, not just its filename.
    assert!(!text_of(&listed).contains(&output), "{}", text_of(&listed));
}

#[test]
fn an_ended_fiber_delegate_with_its_log_lists_path_and_error() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    let output = dir.path().join("s_kept").join("events.jsonl");
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    std::fs::write(&output, "x").unwrap();
    let output = output.to_string_lossy().into_owned();
    let id = failed_delegate(&registry, "scan", &output, "fiber");
    let listed = run(&tool, json!({"action": "list"}), &cancel);
    assert!(listed.error.is_none());
    // An existing log stays visible even on failure, with the stored
    // error after it and no dangling separator.
    assert_eq!(
        text_of(&listed),
        format!("{id} failed scan \u{2014} {output} \u{2014} Bad model.\n")
    );
}

#[test]
fn a_running_fiber_delegate_lists_its_prospective_path() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    // Never created yet: a running delegate still shows where its log
    // will grow.
    let output = dir
        .path()
        .join("sessions")
        .join("s_running")
        .join("events.jsonl");
    let output = output.to_string_lossy().into_owned();
    let id = crate::registry::mint_job_id();
    let delegate = DelegateStarted {
        job_id: id.clone(),
        delegate_session_id: SessionId::parse(("s_d000000000000002".to_owned()).as_str())
            .expect("canonical session ID"),
        harness: "fiber".into(),
        model: "fiber:fake/m".into(),
        workspace: "/w".into(),
        worktree: None,
        forked_from: None,
    };
    let (_started, finish) = registry.open_started(
        id.clone(),
        "delegate_spawn".into(),
        "scan".into(),
        output.clone(),
        idle_stop(),
        crate::support::identity(),
        delegate,
    );
    let listed = run(&tool, json!({"action": "list"}), &cancel);
    assert!(listed.error.is_none());
    assert_eq!(
        text_of(&listed),
        format!("{} running scan \u{2014} {output}\n", id.0)
    );
    drop(finish);
}

#[test]
fn a_completed_fiber_delegate_with_its_log_lists_no_error() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    let output = dir.path().join("s_done").join("events.jsonl");
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    std::fs::write(&output, "x").unwrap();
    let output = output.to_string_lossy().into_owned();
    let id = crate::registry::mint_job_id();
    let delegate = DelegateStarted {
        job_id: id.clone(),
        delegate_session_id: SessionId::parse(("s_d000000000000003".to_owned()).as_str())
            .expect("canonical session ID"),
        harness: "fiber".into(),
        model: "fiber:fake/m".into(),
        workspace: "/w".into(),
        worktree: None,
        forked_from: None,
    };
    let (_started, finish) = registry.open_started(
        id.clone(),
        "delegate_spawn".into(),
        "scan".into(),
        output.clone(),
        idle_stop(),
        crate::support::identity(),
        delegate,
    );
    finish.report(
        JobCompleted {
            job_id: id.clone(),
            status: Outcome::Completed,
            error: None,
            process: Some(Process {
                exit_code: Some(0),
                signal: None,
                timed_out: false,
            }),
            output_tail: None,

            notice: None,
            changed_by: None,
            protected_paths: None,
        },
        Some(DelegateFinished {
            job_id: id.clone(),
            text: "Done.".into(),
            artifact: None,
            artifact_absolute: None,
            questions: None,
            usage: Usage::default(),
            worktree: None,

            changed_by: None,
        }),
    );
    let listed = run(&tool, json!({"action": "list"}), &cancel);
    assert!(listed.error.is_none());
    assert_eq!(
        text_of(&listed),
        format!("{} completed scan \u{2014} {output}\n", id.0)
    );
}

#[test]
fn a_shell_job_lists_its_path_even_when_the_file_is_gone() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let path = opened.path.clone();
    std::fs::remove_file(&path).unwrap();
    (opened.end.0)(completed(&id, Outcome::Completed));
    let listed = run(&tool, json!({"action": "list"}), &cancel);
    assert!(listed.error.is_none());
    // Ordinary jobs keep their recorded path whatever the filesystem
    // says: only ended Fiber delegates consult it.
    assert_eq!(
        text_of(&listed),
        format!("{id} completed npm test \u{2014} {}\n", path.display())
    );
}

#[test]
fn a_foreign_delegate_keeps_its_path_and_no_error_suffix() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    // Never created, like the Fiber case above: another harness still
    // shows the recorded path and no stored error.
    let output = dir
        .path()
        .join("sessions")
        .join("s_foreign")
        .join("events.jsonl");
    let output = output.to_string_lossy().into_owned();
    let id = failed_delegate(&registry, "scan", &output, "cursor-agent");
    let listed = run(&tool, json!({"action": "list"}), &cancel);
    assert!(listed.error.is_none());
    assert_eq!(
        text_of(&listed),
        format!("{id} failed scan \u{2014} {output}\n")
    );
}

#[test]
fn an_ended_fiber_delegate_with_an_unreadable_log_keeps_its_path() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    // A regular file where a directory should be: reading the log
    // fails, but not with missing-file evidence, so the path stays.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let output = blocker.join("events.jsonl");
    let output = output.to_string_lossy().into_owned();
    assert_eq!(
        std::fs::metadata(&output).unwrap_err().kind(),
        std::io::ErrorKind::NotADirectory
    );
    let id = failed_delegate(&registry, "scan", &output, "fiber");
    let listed = run(&tool, json!({"action": "list"}), &cancel);
    assert!(listed.error.is_none());
    assert_eq!(
        text_of(&listed),
        format!("{id} failed scan \u{2014} {output} \u{2014} Bad model.\n")
    );
}

#[test]
fn listing_twice_after_the_end_was_claimed_shows_the_same_error() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    let output = dir
        .path()
        .join("sessions")
        .join("s_claimed")
        .join("events.jsonl");
    let output = output.to_string_lossy().into_owned();
    let id = failed_delegate(&registry, "scan", &output, "fiber");
    // Claiming the end through `wait` changes nothing the list shows.
    let waited = run(
        &tool,
        json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
        &cancel,
    );
    assert!(waited.error.is_none());
    let expected = format!("{id} failed scan \u{2014} Bad model.\n");
    for _ in 0..2 {
        let listed = run(&tool, json!({"action": "list"}), &cancel);
        assert!(listed.error.is_none());
        assert_eq!(text_of(&listed), expected);
    }
}

#[test]
fn an_unknown_job_id_is_invalid_arguments_for_every_action() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, _registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    for value in [
        json!({"action": "list", "job_id": "j_missing"}),
        json!({"action": "wait", "job_id": "j_missing", "timeout_ms": 0}),
        json!({"action": "stop", "job_id": "j_missing"}),
    ] {
        let output = run(&tool, value, &cancel);
        assert_eq!(
            output.error.as_ref().map(|error| error.code.clone()),
            Some(ErrorCode::InvalidArguments)
        );
        assert!(
            text_of(&output).contains("j_missing"),
            "{}",
            text_of(&output)
        );
        assert!(output.settle.is_none());
    }
}

#[test]
fn list_with_a_known_id_still_lists() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let output = run(
        &tool,
        json!({"action": "list", "job_id": id}),
        &CancelToken::new(),
    );
    assert!(output.error.is_none());
    assert!(text_of(&output).contains(&id), "{}", text_of(&output));
    assert!(text_of(&output).contains("running"), "{}", text_of(&output));
    drop(opened.end);
}

#[test]
fn wait_and_stop_require_the_arguments_they_read() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, _registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    let missing_id = run(&tool, json!({"action": "wait", "timeout_ms": 1}), &cancel);
    assert!(
        text_of(&missing_id).contains("job_id"),
        "{}",
        text_of(&missing_id)
    );
    let missing_stop = run(&tool, json!({"action": "stop"}), &cancel);
    assert!(text_of(&missing_stop).contains("job_id"));
    let missing_timeout = run(&tool, json!({"action": "wait", "job_id": "j_x"}), &cancel);
    assert!(
        text_of(&missing_timeout).contains("timeout_ms"),
        "{}",
        text_of(&missing_timeout)
    );
    assert!(
        text_of(&missing_timeout).contains("Give"),
        "{}",
        text_of(&missing_timeout)
    );
    for bad in [json!(-1), json!(1.5), json!("5")] {
        let output = run(
            &tool,
            json!({"action": "wait", "job_id": "j_x", "timeout_ms": bad}),
            &cancel,
        );
        assert!(text_of(&output).contains("integer"), "{}", text_of(&output));
        assert_eq!(
            output.error.as_ref().map(|error| error.code.clone()),
            Some(ErrorCode::InvalidArguments)
        );
    }
    let missing_action = run(&tool, json!({}), &cancel);
    assert_eq!(
        missing_action
            .error
            .as_ref()
            .map(|error| error.code.clone()),
        Some(ErrorCode::InvalidArguments)
    );
}

#[test]
fn a_job_that_already_ended_is_returned_at_once_and_claimed_once() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let path = opened.path.clone();
    (opened.end.0)(JobCompleted {
        job_id: JobId(id.clone()),
        status: Outcome::Failed,
        error: Some(Failure {
            code: ErrorCode::NonzeroExit,
            message: "Exit code 1.".into(),
            retry_after_ms: None,
            provider: None,
        }),
        process: Some(Process {
            exit_code: Some(1),
            signal: Some("SIGKILL".into()),
            timed_out: false,
        }),
        output_tail: Some("1 failing\n".into()),

        notice: None,
        changed_by: None,
        protected_paths: None,
    });
    let cancel = CancelToken::new();
    let output = run(
        &tool,
        json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
        &cancel,
    );
    assert!(output.error.is_none());
    let expected = format!(
        "Job {id} failed.\nExit code 1.\nKilled by SIGKILL.\nExit code 1.\nOutput: {}\nLast output:\n1 failing\n",
        path.display()
    );
    assert_eq!(text_of(&output), expected);
    assert_eq!(settled(&output).len(), 1);
    let again = run(
        &tool,
        json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
        &cancel,
    );
    assert!(settled(&again).is_empty());
    assert_eq!(text_of(&again), expected);
    assert!(again.error.is_none());
}

#[test]
fn a_completed_job_names_its_exit_code_and_nothing_else() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let path = opened.path.clone();
    (opened.end.0)(JobCompleted {
        job_id: JobId(id.clone()),
        status: Outcome::Completed,
        error: None,
        process: Some(Process {
            exit_code: Some(0),
            signal: None,
            timed_out: true,
        }),
        output_tail: None,

        notice: None,
        changed_by: None,
        protected_paths: None,
    });
    let output = run(
        &tool,
        json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
        &CancelToken::new(),
    );
    assert_eq!(
        text_of(&output),
        format!(
            "Job {id} completed.\nExit code 0.\nOutput: {}\n",
            path.display()
        )
    );
    assert!(!text_of(&output).contains("Last output"));
    assert!(!text_of(&output).contains("Killed"));
}

#[test]
fn final_text_adds_a_newline_only_when_the_piece_has_none() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let path = opened.path.clone();
    (opened.end.0)(JobCompleted {
        job_id: JobId(id.clone()),
        status: Outcome::Cancelled,
        error: Some(Failure {
            code: ErrorCode::ToolError,
            message: "Stopped.\n".into(),
            retry_after_ms: None,
            provider: None,
        }),
        process: Some(Process {
            exit_code: None,
            signal: Some("SIGTERM".into()),
            timed_out: true,
        }),
        output_tail: Some("tail".into()),

        notice: None,
        changed_by: None,
        protected_paths: None,
    });
    let output = run(
        &tool,
        json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
        &CancelToken::new(),
    );
    assert_eq!(
        text_of(&output),
        format!(
            "Job {id} cancelled.\nKilled by SIGTERM.\nStopped.\nOutput: {}\nLast output:\ntail\n",
            path.display()
        )
    );
}

#[test]
fn a_wait_names_the_provider_line_after_the_error() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    (opened.end.0)(JobCompleted {
        job_id: JobId(id.clone()),
        status: Outcome::Failed,
        error: Some(Failure {
            code: ErrorCode::InvalidRequest,
            message: "pa answered HTTP 400.".into(),
            retry_after_ms: None,
            provider: Some(ProviderFailure {
                name: "pa".into(),
                status: Some(400),
                message: "content cannot be empty if is_error is true".into(),
            }),
        }),
        process: None,
        output_tail: None,

        notice: None,
        changed_by: None,
        protected_paths: None,
    });
    let output = run(
        &tool,
        json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
        &CancelToken::new(),
    );
    let text = text_of(&output);
    // `docs/errors.md`, "The shape": the model is told
    // `Provider said: <provider.message>` after Fiber's message. No area doc
    // promises the provider line's place against `Output:`.
    let error = text.find("pa answered HTTP 400.").expect("the error line");
    let provider = text
        .find("Provider said: content cannot be empty if is_error is true")
        .expect("the provider line");
    assert!(error < provider, "error, provider: {text}");
    assert!(text.contains("Output:"), "the output stays: {text}");
}

#[test]
fn a_zero_timeout_on_a_running_job_returns_at_once() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(
            &tool,
            json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
            &CancelToken::new(),
        ));
    });
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("a zero timeout returned");
    assert!(output.error.is_none());
    assert!(output.settle.is_none());
    assert!(
        text_of(&output).contains("still running"),
        "{}",
        text_of(&output)
    );
    let listed = run(
        &JobsTool::new(registry),
        json!({"action": "list"}),
        &CancelToken::new(),
    );
    assert!(text_of(&listed).contains("running"), "{}", text_of(&listed));
    drop(opened.end);
}

#[test]
fn a_completed_wait_returns_its_stored_tail() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = open(&registry, "printf 'l1\nl2\nl3\n'", idle_stop());
    let id = opened.started.job_id.0.clone();
    opened.end.0(JobCompleted {
        job_id: JobId(id.clone()),
        status: Outcome::Completed,
        error: None,
        process: None,
        output_tail: Some("l1\nl2\nl3\n".into()),
        notice: None,
        changed_by: None,
        protected_paths: None,
    });
    let output = run(
        &tool,
        json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
        &CancelToken::new(),
    );
    assert!(output.error.is_none());
    let text = text_of(&output);
    assert!(
        text.contains(&format!("Output: {}", opened.path.display())),
        "{text}"
    );
    assert!(text.contains("Last output:\nl1\nl2\nl3\n"), "{text}");
    assert!(matches!(
        &settled(&output)[..],
        [Taken { record: JobRecord::Completed(done), .. }]
            if done.output_tail.as_deref() == Some("l1\nl2\nl3\n")
    ));
}

#[test]
fn a_timeout_names_the_waited_jobs_output_path_when_another_job_exists() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let other = open(&registry, "one", idle_stop());
    let waited = open(&registry, "two", idle_stop());
    let other_path = other.path.display().to_string();
    let id = waited.started.job_id.0.clone();
    let path = waited.path.display().to_string();
    let output = run(
        &tool,
        json!({"action": "wait", "job_id": id, "timeout_ms": 0}),
        &CancelToken::new(),
    );
    assert_eq!(
        text_of(&output),
        format!("Job {id} is still running.\nOutput: {path}\n")
    );
    assert_ne!(path, other_path);
    drop(other.end);
    drop(waited.end);
}

#[test]
fn a_wait_returns_when_the_job_ends_and_when_the_deadline_passes() {
    let clock = FakeClock::new();
    let as_clock: Arc<dyn Clock> = clock.clone();
    let (_dir, registry, _tool) = setup(as_clock);
    let stops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&stops);
    let opened = open(
        &registry,
        "npm test",
        Stop(Box::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })),
    );
    let id = opened.started.job_id.0.clone();
    let timeout_ms = 5_000u64;
    let deadline = clock
        .now()
        .checked_add(Duration::from_millis(timeout_ms))
        .unwrap();

    let tool = JobsTool::new(Arc::clone(&registry));
    let wait_id = id.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(
            &tool,
            json!({"action": "wait", "job_id": wait_id, "timeout_ms": timeout_ms}),
            &CancelToken::new(),
        ));
    });
    assert!(
        clock.await_parked(deadline, fakes::Deadline::after(MUST_SUCCEED_WITHIN)),
        "the wait did not park at its deadline"
    );
    assert!(
        rx.try_recv().is_err(),
        "the wait returned before its deadline"
    );
    // Exactly the deadline: `now > until` would leave the wait parked.
    clock.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_millis(timeout_ms),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the timeout returned");
    assert!(output.error.is_none());
    assert!(output.settle.is_none());
    assert!(
        text_of(&output).contains("still running"),
        "{}",
        text_of(&output)
    );
    assert_eq!(stops.load(std::sync::atomic::Ordering::SeqCst), 0);

    let deadline = clock
        .now()
        .checked_add(Duration::from_millis(timeout_ms))
        .unwrap();
    let tool = JobsTool::new(Arc::clone(&registry));
    let wait_id = id.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(
            &tool,
            json!({"action": "wait", "job_id": wait_id, "timeout_ms": timeout_ms}),
            &CancelToken::new(),
        ));
    });
    assert!(clock.await_parked(deadline, fakes::Deadline::after(MUST_SUCCEED_WITHIN)));
    (opened.end.0)(completed(&id, Outcome::Completed));
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the wait returned");
    assert!(output.error.is_none());
    assert!(
        matches!(&settled(&output)[..], [Taken { record: JobRecord::Completed(done), .. }] if done.status == Outcome::Completed)
    );
    assert!(
        text_of(&output).contains("completed"),
        "{}",
        text_of(&output)
    );
    assert!(
        !text_of(&output).contains("still running"),
        "{}",
        text_of(&output)
    );
    assert_eq!(stops.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// An instant late enough that adding `u64::MAX` milliseconds does not fit.
/// `u64::MAX` milliseconds fits on a fresh [`Instant`], so the overflow is
/// the clock already being near the end of the range.
fn instant_where_max_millis_overflows(base: Instant) -> Instant {
    let mut lo = 0u64;
    let mut hi = u64::MAX / 2;
    while lo < hi {
        let mid = lo + (hi - lo) / 2 + 1;
        if base.checked_add(Duration::from_secs(mid)).is_some() {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    base.checked_add(Duration::from_secs(lo)).unwrap()
}

#[test]
fn a_timeout_that_overflows_the_clock_waits_until_the_job_ends() {
    let clock = RecordingClock::new();
    let late = instant_where_max_millis_overflows(clock.now());
    assert!(
        late.checked_add(Duration::from_millis(u64::MAX)).is_none(),
        "the timeout still fits on the clock"
    );
    clock.set_now(late);
    let as_clock: Arc<dyn Clock> = clock.clone();
    let (_dir, registry, tool) = setup(as_clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let end_id = id.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(
            &tool,
            json!({"action": "wait", "job_id": id, "timeout_ms": u64::MAX}),
            &CancelToken::new(),
        ));
    });
    assert_eq!(clock.await_first(), vec![None]);
    assert!(rx.try_recv().is_err(), "the overflow wait returned early");
    (opened.end.0)(completed(&end_id, Outcome::Completed));
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the wait returned");
    assert!(output.error.is_none());
    assert!(matches!(
        settled(&output).as_slice(),
        [Taken { record: JobRecord::Completed(done), .. }] if done.status == Outcome::Completed
    ));
    assert!(
        !text_of(&output).contains("still running"),
        "{}",
        text_of(&output)
    );
}

#[test]
fn cancelling_a_wait_leaves_the_job_running() {
    let clock = FakeClock::new();
    let as_clock: Arc<dyn Clock> = clock.clone();
    let (_dir, registry, tool) = setup(as_clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let timeout_ms = 5_000u64;
    let deadline = clock
        .now()
        .checked_add(Duration::from_millis(timeout_ms))
        .unwrap();
    let cancel = CancelToken::new();
    let in_call = cancel.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(
            &tool,
            json!({"action": "wait", "job_id": id, "timeout_ms": timeout_ms}),
            &in_call,
        ));
    });
    assert!(clock.await_parked(deadline, fakes::Deadline::after(MUST_SUCCEED_WITHIN)));
    cancel.cancel();
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the cancelled wait returned");
    assert!(output.error.is_none());
    assert!(output.settle.is_none());
    assert!(text_of(&output).contains("still running"));
    let listed = run(
        &JobsTool::new(registry),
        json!({"action": "list"}),
        &CancelToken::new(),
    );
    assert!(text_of(&listed).contains("running"), "{}", text_of(&listed));
    assert!(
        !text_of(&listed).contains("cancelled"),
        "{}",
        text_of(&listed)
    );
    drop(opened.end);
}

#[test]
fn two_waits_deliver_the_completion_once() {
    let clock = FakeClock::new();
    let as_clock: Arc<dyn Clock> = clock.clone();
    let (_dir, registry, _tool) = setup(as_clock);
    let opened = open(&registry, "npm test", idle_stop());
    let id = opened.started.job_id.0.clone();
    let timeout_ms = 5_000u64;
    let deadline = clock
        .now()
        .checked_add(Duration::from_millis(timeout_ms))
        .unwrap();
    let mut handles = Vec::new();
    for _ in 0..2 {
        let tool = JobsTool::new(Arc::clone(&registry));
        let wait_id = id.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _sent = tx.send(run(
                &tool,
                json!({"action": "wait", "job_id": wait_id, "timeout_ms": timeout_ms}),
                &CancelToken::new(),
            ));
        });
        handles.push(rx);
    }
    assert!(
        clock.await_parked_count(deadline, 2, fakes::Deadline::after(MUST_SUCCEED_WITHIN)),
        "both waits did not park"
    );
    (opened.end.0)(completed(&id, Outcome::Failed));
    let outputs: Vec<Output> = handles.into_iter().map(|rx| take_output(&rx)).collect();
    let records = outputs
        .iter()
        .filter(|output| {
            output
                .settle
                .as_ref()
                .is_some_and(|settle| !(settle.0)().is_empty())
        })
        .count();
    assert_eq!(records, 1);
    for output in &outputs {
        assert!(output.error.is_none());
        assert!(text_of(output).contains("failed"), "{}", text_of(output));
    }
}

#[test]
fn stop_on_an_ended_job_names_how_it_ended() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    for (status, word) in [
        (Outcome::Completed, "completed"),
        (Outcome::Failed, "failed"),
        (Outcome::Cancelled, "cancelled"),
    ] {
        let opened = open(&registry, "npm test", idle_stop());
        let id = opened.started.job_id.0.clone();
        (opened.end.0)(completed(&id, status));
        let output = run(&tool, json!({"action": "stop", "job_id": id}), &cancel);
        assert_eq!(
            output.error.as_ref().map(|error| error.code.clone()),
            Some(ErrorCode::InvalidArguments)
        );
        assert!(
            text_of(&output).contains(&format!("ended: {word}")),
            "{}",
            text_of(&output)
        );
        assert!(output.settle.is_none());
    }
}

#[test]
fn stop_calls_stop_once_and_returns_the_end_it_reports() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let slot: Arc<Mutex<Option<End>>> = Arc::new(Mutex::new(None));
    let give = Arc::clone(&slot);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let opened = open(
        &registry,
        "npm test",
        Stop(Box::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(end) = give.lock().unwrap().take() {
                (end.0)(JobCompleted {
                    job_id: JobId("j_ignored".into()),
                    status: Outcome::Cancelled,
                    error: None,
                    process: None,
                    output_tail: None,

                    notice: None,
                    changed_by: None,
                    protected_paths: None,
                });
            }
        })),
    );
    let id = opened.started.job_id.0.clone();
    *slot.lock().unwrap() = Some(opened.end);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(
            &tool,
            json!({"action": "stop", "job_id": id}),
            &CancelToken::new(),
        ));
    });
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("stop returned");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(output.error.is_none());
    assert!(
        text_of(&output).contains("cancelled"),
        "{}",
        text_of(&output)
    );
    match settled(&output).as_slice() {
        [
            Taken {
                record: JobRecord::Completed(done),
                ..
            },
        ] => {
            assert_eq!(done.status, Outcome::Cancelled);
            assert_eq!(done.job_id.0, output_id(&output));
        }
        other => panic!("expected one completion, got {other:?}"),
    }
}

fn output_id(output: &Output) -> String {
    text_of(output)
        .split_whitespace()
        .nth(1)
        .unwrap()
        .to_owned()
}

#[test]
fn cancelling_stop_after_the_stop_was_sent_returns_at_once() {
    let clock = RecordingClock::new();
    let as_clock: Arc<dyn Clock> = clock.clone();
    let (_dir, registry, tool) = setup(as_clock);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let opened = open(
        &registry,
        "npm test",
        Stop(Box::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })),
    );
    let id = opened.started.job_id.0.clone();
    let cancel = CancelToken::new();
    let in_call = cancel.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(
            &tool,
            json!({"action": "stop", "job_id": id}),
            &in_call,
        ));
    });
    assert_eq!(clock.await_first(), vec![None]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        rx.try_recv().is_err(),
        "stop returned before it was cancelled"
    );
    cancel.cancel();
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the cancelled stop returned");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(output.error.is_none());
    assert!(output.settle.is_none());
    let listed = run(
        &JobsTool::new(registry),
        json!({"action": "list"}),
        &CancelToken::new(),
    );
    assert!(text_of(&listed).contains("running"), "{}", text_of(&listed));
    drop(opened.end);
}

// `write` through the tool: arguments, the refusals, and the wait.

fn tty_job(registry: &Arc<Registry>) -> (String, contract::jobs::Opened) {
    let opened = registry
        .open(Opening {
            tool: "shell".into(),
            description: "python3".into(),
            stop: idle_stop(),
            lines: false,
            input: Some(contract::jobs::Input(Box::new(|bytes, _, _| {
                Ok(bytes.len())
            }))),

            identity: None,
            detached: None,
        })
        .unwrap();
    (opened.started.job_id.0.clone(), opened)
}

fn invalid(output: &Output) -> bool {
    output.error.as_ref().map(|error| error.code.clone()) == Some(ErrorCode::InvalidArguments)
}

#[test]
fn write_refuses_what_it_cannot_reach_as_invalid_arguments() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let cancel = CancelToken::new();
    let plain = open(&registry, "ls", idle_stop());
    let plain_id = plain.started.job_id.0.clone();
    let (ended_id, ended) = tty_job(&registry);
    (ended.end.0)(completed(&ended_id, Outcome::Failed));
    let (tty_id, tty) = tty_job(&registry);

    let output = run(
        &tool,
        json!({"action": "write", "job_id": plain_id, "input": "x"}),
        &cancel,
    );
    assert!(invalid(&output));
    assert_eq!(
        text_of(&output),
        format!("Job {plain_id} was not started with `tty`.\n")
    );
    let output = run(
        &tool,
        json!({"action": "write", "job_id": "j_missing", "input": "x"}),
        &cancel,
    );
    assert!(invalid(&output));
    assert_eq!(text_of(&output), "No job has id `j_missing`.\n");
    let output = run(
        &tool,
        json!({"action": "write", "job_id": ended_id, "input": "x"}),
        &cancel,
    );
    assert!(invalid(&output));
    assert_eq!(
        text_of(&output),
        format!("Job `{ended_id}` has ended: failed.\n")
    );
    let output = run(
        &tool,
        json!({"action": "write", "job_id": tty_id, "input": "x", "timeout_ms": 30_001}),
        &cancel,
    );
    assert!(invalid(&output));
    assert!(text_of(&output).contains("30000"), "{}", text_of(&output));
    for value in [
        json!({"action": "write", "input": "x"}),
        json!({"action": "write", "job_id": tty_id}),
        json!({"action": "write", "job_id": tty_id, "input": 5}),
        json!({"action": "write", "job_id": 5, "input": "x"}),
        json!({"action": "write", "job_id": tty_id, "input": "x", "timeout_ms": -1}),
        json!({"action": "write", "job_id": tty_id, "input": "x", "timeout_ms": "5"}),
    ] {
        let output = run(&tool, value.clone(), &cancel);
        assert!(invalid(&output), "{value}: {}", text_of(&output));
    }
    drop((plain.end, tty.end));
}

#[test]
fn a_failed_write_to_the_terminal_is_a_tool_error() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = registry
        .open(Opening {
            tool: "shell".into(),
            description: "cat".into(),
            stop: idle_stop(),
            lines: false,
            input: Some(contract::jobs::Input(Box::new(|_, _, _| {
                Err(std::io::Error::other("the terminal is closed"))
            }))),

            identity: None,
            detached: None,
        })
        .unwrap();
    let id = opened.started.job_id.0.clone();
    let output = run(
        &tool,
        json!({"action": "write", "job_id": id, "input": "x"}),
        &CancelToken::new(),
    );
    assert_eq!(
        output.error.as_ref().map(|error| error.code.clone()),
        Some(ErrorCode::ToolError)
    );
    assert!(text_of(&output).contains("closed"), "{}", text_of(&output));
    drop(opened.end);
}

/// The instant a `write` call with these arguments parks at, and the answer
/// it returns once the clock reaches it. Receives with the deadline,
/// failing at the caller's line.
#[track_caller]
fn write_parks_at(arguments: Value, wait: Duration) {
    let clock = FakeClock::new();
    let as_clock: Arc<dyn Clock> = clock.clone();
    let (_dir, registry, tool) = setup(as_clock);
    let (id, opened) = tty_job(&registry);
    let mut arguments = arguments;
    arguments["job_id"] = json!(id);
    let deadline = clock.now().checked_add(wait).unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(&tool, arguments, &CancelToken::new()));
    });
    assert!(
        clock.await_parked(deadline, fakes::Deadline::after(MUST_SUCCEED_WITHIN)),
        "the write did not park {wait:?} out: {:?}",
        clock.parked()
    );
    assert!(rx.try_recv().is_err(), "the write returned before its wait");
    // One millisecond short is not the wait.
    let mark = clock.advance_when_parked(
        Some(deadline),
        None,
        wait.checked_sub(Duration::from_millis(1)).unwrap(),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    assert!(
        clock.await_parked_since(
            &mark,
            Some(deadline),
            fakes::Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        "the write waits again a millisecond short: {:?}",
        clock.parked()
    );
    assert!(
        rx.try_recv().is_err(),
        "the write returned a millisecond early"
    );
    clock.advance_when_parked(
        Some(deadline),
        None,
        Duration::from_millis(1),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("the write returned");
    assert!(output.error.is_none(), "{}", text_of(&output));
    drop(opened.end);
}

#[test]
fn write_waits_250_ms_by_default() {
    write_parks_at(
        json!({"action": "write", "input": "x"}),
        Duration::from_millis(250),
    );
}

#[test]
fn detached_jobs_list_but_cannot_be_waited_or_written() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let normal = open(&registry, "ordinary job", idle_stop());
    let normal_id = normal.started.job_id.0.clone();
    let normal_row = format!(
        "{normal_id} running ordinary job — {}\n",
        normal.path.display()
    );
    let log = _dir.path().join("artifacts/detached.log");
    std::fs::write(&log, "running\n").unwrap();
    let mut opening = Opening {
        tool: "shell".into(),
        description: "sleep 60".into(),
        stop: idle_stop(),
        lines: false,
        input: None,
        identity: None,
        detached: Some(log.clone()),
    };
    opening.identity = Some(contract::jobs::JobIdentity {
        pgid: std::process::id(),
        start_time: support::group::start_time(std::process::id()).unwrap(),
    });
    let opened = registry.open(opening).unwrap();
    let id = opened.started.job_id.0.clone();
    let listed = run(&tool, json!({"action":"list"}), &CancelToken::new());
    let named_list = run(
        &tool,
        json!({"action":"list", "job_id":id.clone()}),
        &CancelToken::new(),
    );
    assert!(named_list.error.is_none(), "{}", text_of(&named_list));
    assert_eq!(
        text_of(&listed),
        format!(
            "{normal_row}{id} detached running sleep 60 — {}\n",
            log.display()
        )
    );
    let waited = run(
        &tool,
        json!({"action":"wait", "job_id":id, "timeout_ms":0}),
        &CancelToken::new(),
    );
    assert_eq!(
        waited.error.as_ref().map(|error| error.code.clone()),
        Some(ErrorCode::InvalidArguments)
    );
    let written = run(
        &tool,
        json!({"action":"write", "job_id":id, "input":"x"}),
        &CancelToken::new(),
    );
    assert_eq!(
        written.error.as_ref().map(|error| error.code.clone()),
        Some(ErrorCode::InvalidArguments)
    );
    drop((normal.end, opened.end));
}

#[test]
fn stop_of_an_entry_without_a_confirmed_identity_needs_review() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let log = _dir.path().join("artifacts/unidentified.log");
    std::fs::write(&log, "running\n").unwrap();
    let opened = registry
        .open(Opening {
            tool: "shell".into(),
            description: "sleep 60".into(),
            stop: idle_stop(),
            lines: false,
            input: None,
            identity: None,
            detached: Some(log),
        })
        .unwrap();
    let effects = tool
        .effects(&args(
            json!({"action":"stop", "job_id":opened.started.job_id.0}),
        ))
        .unwrap();
    assert_eq!(effects.declared.effects, vec![Effect::Executes]);
    drop(opened.end);
}

#[test]
fn a_mismatched_detached_identity_is_gone_and_never_signalled() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let mut command = Command::new("sleep");
    command
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let (mut child, _listing) = support::group::spawn(&mut command).unwrap();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    let start_time = support::group::start_time(pgid).unwrap() ^ 1;
    let log = _dir.path().join("artifacts/mismatched.log");
    std::fs::write(&log, "running\n").unwrap();
    let stops = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&stops);
    let end_slot = Arc::new(Mutex::new(None::<End>));
    let stop_slot = Arc::clone(&end_slot);
    let opened = registry
        .open(Opening {
            tool: "shell".into(),
            description: "sleep 60".into(),
            stop: Stop(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                if let Some(end) = stop_slot.lock().unwrap().take() {
                    end.0(JobCompleted {
                        job_id: JobId(String::new()),
                        status: Outcome::Cancelled,
                        error: None,
                        process: None,
                        output_tail: None,
                        notice: None,
                        changed_by: None,
                        protected_paths: None,
                    });
                }
            })),
            lines: false,
            input: None,
            identity: Some(contract::jobs::JobIdentity { pgid, start_time }),
            detached: Some(log),
        })
        .unwrap();
    let id = opened.started.job_id.0.clone();
    *end_slot.lock().unwrap() = Some(opened.end);
    let arguments = json!({"action":"stop", "job_id":id});
    assert!(
        tool.effects(&args(arguments.clone()))
            .unwrap()
            .declared
            .effects
            .is_empty()
    );
    let output = run(&tool, arguments, &CancelToken::new());
    assert_eq!(
        output.error.as_ref().map(|error| error.code.clone()),
        Some(ErrorCode::InvalidArguments)
    );
    assert_eq!(
        stops.load(Ordering::SeqCst),
        0,
        "the stale process was not signalled"
    );
    drop(end_slot);
    kill_group(pgid, "KILL").unwrap();
    child.wait().unwrap();
    assert!(group_empties(pgid, Deadline::after(MUST_SUCCEED_WITHIN)));
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn a_confirmed_detached_stop_that_loses_its_identity_requires_review() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let mut command = Command::new("sh");
    command
        .args(["-c", "sleep 60 & read _"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let (mut child, _listing) = support::group::spawn(&mut command).unwrap();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    let start_time = support::group::start_time(pgid).unwrap();
    let log = _dir.path().join("artifacts/identity-changed.log");
    std::fs::write(&log, "running\n").unwrap();
    let stops = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&stops);
    let end_slot = Arc::new(Mutex::new(None::<End>));
    let stop_slot = Arc::clone(&end_slot);
    let opened = registry
        .open(Opening {
            tool: "shell".into(),
            description: "sleep 60".into(),
            stop: Stop(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                if let Some(end) = stop_slot.lock().unwrap().take() {
                    end.0(JobCompleted {
                        job_id: JobId(String::new()),
                        status: Outcome::Cancelled,
                        error: None,
                        process: None,
                        output_tail: None,
                        notice: None,
                        changed_by: None,
                        protected_paths: None,
                    });
                }
            })),
            lines: false,
            input: None,
            identity: Some(contract::jobs::JobIdentity { pgid, start_time }),
            detached: Some(log),
        })
        .unwrap();
    let id = opened.started.job_id.0.clone();
    *end_slot.lock().unwrap() = Some(opened.end);
    let arguments = json!({"action":"stop", "job_id":id});
    let effects = tool.effects(&args(arguments.clone())).unwrap();
    assert!(effects.declared.effects.is_empty());

    child.stdin.as_mut().unwrap().write_all(b"exit\n").unwrap();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success(), "the shell leader exited");
    assert!(!support::group::pid_alive(pgid), "the leader was reaped");
    assert!(support::group::alive(pgid), "the detached child survives");

    let output = run_with_effects(&tool, arguments, &effects, &CancelToken::new());
    assert_eq!(
        output.error.as_ref().map(|error| error.code.clone()),
        Some(ErrorCode::InvalidArguments)
    );
    assert!(
        text_of(&output).contains("identity for job"),
        "{}",
        text_of(&output)
    );
    assert_eq!(
        stops.load(Ordering::SeqCst),
        0,
        "the child was not signalled"
    );
    assert!(support::group::alive(pgid), "the detached child still runs");
    kill_group(pgid, "KILL").unwrap();
    assert!(group_empties(pgid, Deadline::after(MUST_SUCCEED_WITHIN)));
    drop(end_slot);
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn restored_dead_leader_live_group_stop_is_reviewed_without_signalling_before_approval() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (dir, registry, tool) = setup(clock);
    let mut command = Command::new("sh");
    command
        .args(["-c", "sleep 60 & read _"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let (mut child, _listing) = support::group::spawn(&mut command).unwrap();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    let start_time = support::group::start_time(pgid).unwrap();
    child.stdin.as_mut().unwrap().write_all(b"exit\n").unwrap();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert!(!support::group::pid_alive(pgid));
    assert!(support::group::alive(pgid));

    let root = dir.path().join("detached");
    std::fs::create_dir(&root).unwrap();
    let log = root.join("d_test.log");
    std::fs::write(&log, b"running\\n").unwrap();
    let started = contract::events::JobStarted {
        job_id: JobId("j_restored".into()),
        tool: Some("shell".into()),
        extension: None,
        description: "sleep 60".into(),
        output_path: log.to_string_lossy().into_owned(),
        pgid: Some(pgid),
        start_time: Some(start_time),
        kind: Some(contract::events::JobKind::Detached),
    };
    let stops = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&stops);
    let opened = registry
        .restore_detached(
            started,
            Stop(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            })),
        )
        .unwrap();
    let arguments = json!({"action":"stop", "job_id":"j_restored"});
    let effects = tool.effects(&args(arguments.clone())).unwrap();
    assert_eq!(effects.declared.effects, vec![Effect::Executes]);
    let refused = run(&tool, arguments.clone(), &CancelToken::new());
    assert!(refused.error.is_some());
    assert_eq!(stops.load(Ordering::SeqCst), 0);
    assert!(
        support::group::alive(pgid),
        "unapproved stop did not signal"
    );
    assert_eq!(
        contract::jobs::Jobs::owned_identities(registry.as_ref())[0].pgid,
        pgid
    );
    drop(opened.end);
    kill_group(pgid, "KILL").unwrap();
    assert!(group_empties(pgid, Deadline::after(MUST_SUCCEED_WITHIN)));
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn an_unreadable_detached_leader_needs_review_and_can_be_stopped() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let mut command = Command::new("sh");
    command
        .args(["-c", "sleep 60 & read _"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let (mut child, _listing) = support::group::spawn(&mut command).unwrap();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    // Hold the leader open until its start time is recorded, then let it exit.
    let start_time = support::group::start_time(pgid).unwrap();
    child.stdin.as_mut().unwrap().write_all(b"exit\n").unwrap();
    drop(child.stdin.take());
    let (reaped_tx, reaped_rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = reaped_tx.send(child.wait());
    });
    assert!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&reaped_rx)
            .expect("the detached leader exited")
            .unwrap()
            .success(),
        "the detached leader exited successfully"
    );
    assert!(!support::group::pid_alive(pgid), "the leader is reaped");
    assert!(support::group::alive(pgid), "its process group survives");

    let log = _dir.path().join("artifacts/unreadable-leader.log");
    std::fs::write(&log, "running\n").unwrap();
    let end_slot = Arc::new(Mutex::new(None::<End>));
    let stop_slot = Arc::clone(&end_slot);
    let opened = registry
        .open(Opening {
            tool: "shell".into(),
            description: "sleep 60".into(),
            stop: Stop(Box::new(move || {
                if let Some(end) = stop_slot.lock().unwrap().take() {
                    end.0(JobCompleted {
                        job_id: JobId(String::new()),
                        status: Outcome::Cancelled,
                        error: None,
                        process: None,
                        output_tail: None,
                        notice: None,
                        changed_by: None,
                        protected_paths: None,
                    });
                }
            })),
            lines: false,
            input: None,
            identity: Some(contract::jobs::JobIdentity { pgid, start_time }),
            detached: Some(log),
        })
        .unwrap();
    let id = opened.started.job_id.0.clone();
    *end_slot.lock().unwrap() = Some(opened.end);
    let arguments = json!({"action":"stop", "job_id":id});
    let effects = tool.effects(&args(arguments.clone())).unwrap();
    assert_eq!(effects.declared.effects, vec![Effect::Executes]);
    let output = run_with_effects(&tool, arguments, &effects, &CancelToken::new());
    assert!(
        output.error.is_none(),
        "reviewed stop: {}",
        text_of(&output)
    );
    assert!(
        text_of(&output).contains("cancelled"),
        "{}",
        text_of(&output)
    );
    kill_group(pgid, "KILL").unwrap();
    assert!(group_empties(pgid, Deadline::after(MUST_SUCCEED_WITHIN)));
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn stopping_an_ordinary_running_job_does_not_need_review() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let opened = open(&registry, "sleep 60", idle_stop());
    let effects = tool
        .effects(&args(
            json!({"action":"stop", "job_id":opened.started.job_id.0}),
        ))
        .unwrap();
    assert!(
        effects.declared.effects.is_empty(),
        "ordinary stop is not reviewed"
    );
    drop(opened.end);
}

#[test]
fn a_gone_detached_job_is_not_reported_as_needing_review() {
    let clock: Arc<dyn Clock> = FakeClock::new();
    let (_dir, registry, tool) = setup(clock);
    let mut command = Command::new("sh");
    command
        .args(["-c", "exec sleep 60"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let (mut child, _listing) = support::group::spawn(&mut command).unwrap();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    let start_time = support::group::start_time(pgid).unwrap();
    let log = _dir.path().join("artifacts/gone-leader.log");
    std::fs::write(&log, "running\n").unwrap();
    let opened = registry
        .open(Opening {
            tool: "shell".into(),
            description: "sleep 60".into(),
            stop: Stop(Box::new(|| {})),
            lines: false,
            input: None,
            identity: Some(contract::jobs::JobIdentity { pgid, start_time }),
            detached: Some(log),
        })
        .unwrap();
    let id = opened.started.job_id.0.clone();
    let arguments = json!({"action":"stop", "job_id":id});
    kill_group(pgid, "KILL").unwrap();
    assert!(
        !child.wait().unwrap().success(),
        "the detached process is reaped"
    );
    assert!(group_empties(pgid, Deadline::after(MUST_SUCCEED_WITHIN)));
    let effects = tool.effects(&args(arguments.clone())).unwrap();
    assert!(
        effects.declared.effects.is_empty(),
        "a gone job needs no review"
    );
    let output = run_with_effects(&tool, arguments, &effects, &CancelToken::new());
    assert!(
        text_of(&output).contains("No job has id"),
        "{}",
        text_of(&output)
    );
    drop(opened.end);
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn detached_settle_ignores_a_reused_group_number() {
    // Pins the row classification behind the settle poll (cause item 2 in
    // the pull request body: the identity-aware settle), not the
    // KILL-beats-fork ordering (item 1). The end-to-end flake needs pid
    // churn to reuse the number inside the signal window and is not
    // deterministically reproducible, so item 1 rests on the base-loop
    // captures the body cites instead. Pure classifier asserts on this
    // process's own identity: deterministic under no load.
    let own = ProcessIdentity {
        pid: std::process::id(),
        start: support::group::start_time(std::process::id()).unwrap(),
    };
    let sleep = ProcessIdentity {
        pid: own.pid.wrapping_add(2),
        start: own.start,
    };
    // A new leader on a recorded number, with a different start time, is
    // a reuse: it must not count.
    assert!(
        !member_counts_as_survivor(
            own.pid,
            false,
            ProcessIdentity {
                start: own.start.wrapping_add(1),
                ..own
            },
            Some(sleep),
            Some(own.start)
        ),
        "a leader with a reused group number is not a surviving member"
    );
    // A never-recorded pid is a reuse once the sleep is recorded: the
    // fixture's member set is closed (leader plus sleep).
    assert!(
        !member_counts_as_survivor(
            own.pid.wrapping_add(1),
            false,
            own,
            Some(sleep),
            Some(own.start)
        ),
        "a never-recorded pid is a reuse once the sleep is recorded"
    );
    // Guards: the original still counts, zombies never count, an
    // unreadable start stays conservative, and an unrecorded sleep keeps
    // the legacy verdict.
    assert!(member_counts_as_survivor(
        own.pid,
        false,
        own,
        Some(sleep),
        Some(own.start)
    ));
    assert!(!member_counts_as_survivor(
        own.pid,
        true,
        own,
        Some(sleep),
        Some(own.start)
    ));
    assert!(member_counts_as_survivor(
        own.pid,
        false,
        own,
        Some(sleep),
        None
    ));
    assert!(member_counts_as_survivor(
        own.pid.wrapping_add(1),
        false,
        own,
        None,
        Some(own.start)
    ));
}

/// A recorded process identity: the pid plus the start time that tells a
/// reused number from a surviving original. One type, so a pid can never
/// be passed where a start time belongs; the sleep's presence is the
/// `Option` itself, so no second flag can contradict the records.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ProcessIdentity {
    pid: u32,
    start: u64,
}

/// One bounded `ps` snapshot: the probe runs on a thread, so a hung `ps`
/// never blocks the wait past the caller's deadline receive. The one
/// listing path for every settle-poll snapshot in this file: the base
/// loop's idiom, factored out, matching `fakes::group_empties` ("the
/// probes run on a thread, so the deadline holds even when a probe is
/// slow"). Short-lived per probe; the production stop path gains no
/// thread, lock, or cross-thread signal.
fn spawn_ps(args: &[&str]) -> mpsc::Receiver<std::io::Result<std::process::Output>> {
    let owned: Vec<String> = args.iter().map(ToString::to_string).collect();
    let (listed, listing) = mpsc::channel();
    thread::spawn(move || {
        let output = Command::new("ps").args(&owned).output();
        match listed.send(output) {
            Ok(()) | Err(_) => {}
        }
    });
    listing
}

/// Whether one `ps` row counts as a surviving member for the settle poll.
/// `leader` is the recorded identity of the stopped group's original
/// leader; `sleep` holds the original sleep's identity when the snapshot
/// saw it. `start` is the row pid's live start time, or `None` when it
/// cannot be read. Test seam for #4817: the base behaviour counts every
/// non-zombie row, ignoring identity; the fix tells a reused number from
/// a surviving original.
fn member_counts_as_survivor(
    pid: u32,
    zombie: bool,
    leader: ProcessIdentity,
    sleep: Option<ProcessIdentity>,
    start: Option<u64>,
) -> bool {
    if zombie {
        return false;
    }
    let Some(start) = start else {
        // Unreadable: the row is dying, or was never ours to read. Stay
        // conservative (the legacy verdict); the next poll decides.
        return true;
    };
    let row = ProcessIdentity { pid, start };
    if row == leader || sleep == Some(row) {
        // A recorded original member still runs.
        return true;
    }
    if row.pid == leader.pid || sleep.is_some_and(|sleep| sleep.pid == pid) {
        // This number is recorded with a different start time: the
        // original is gone and the kernel reused its number.
        return false;
    }
    // A pid never recorded with either member: only exonerated once the
    // sleep is recorded, when the fixture's member set is closed to the
    // leader plus the sleep. Otherwise keep the legacy verdict.
    sleep.is_none()
}

#[test]
fn detached_stop_waits_for_the_supervisor_after_the_grace_period() {
    let clock = FakeClock::new();
    let as_clock: Arc<dyn Clock> = clock.clone();
    let (_dir, registry, tool) = setup(as_clock);
    let mut command = Command::new("sh");
    command
        .args(["-c", "trap '' TERM; sleep 60 & echo ready; wait"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let (mut child, _listing) = support::group::spawn(&mut command).unwrap();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    let start_time = support::group::start_time(pgid).unwrap();
    let mut ready = String::new();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    stdout.read_line(&mut ready).unwrap();
    assert_eq!(ready, "ready\n");
    drop(stdout);
    // One synchronous snapshot right after the ready handshake: records
    // the fixture sleep's identity while the group still runs, so the
    // settle poll can tell a reused group number from a surviving
    // original. The fixture forks its sleep before handshaking, so the
    // sleep is present; a child that has forked but not yet exec'd still
    // shows as `sh`, so the snapshot can still miss it and return `None`.
    // The poll then keeps the legacy verdict instead of exonerating: the
    // miss only preserves old behaviour, never settles early. A single
    // `ps` here does not shrink the TERM-to-KILL window the race would
    // need.
    let sleep_identity = find_sleep_identity(pgid);
    let (reaped_tx, reaped_rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = reaped_tx.send(child.wait());
    });
    let log = _dir.path().join("artifacts/detached.log");
    std::fs::write(&log, "running\n").unwrap();
    let end_slot = Arc::new(Mutex::new(None::<End>));
    let stop_slot = Arc::clone(&end_slot);
    let (supervisor_id_tx, supervisor_id_rx) = mpsc::channel();
    let stop_clock = clock.clone();
    let stop = Stop(Box::new(move || {
        support::group::signal(pgid, rustix::process::Signal::TERM).unwrap();
        let end_slot = Arc::clone(&stop_slot);
        let supervisor_id_tx = supervisor_id_tx.clone();
        let clock = stop_clock.clone();
        let parker = Arc::new(support::clock::Parker::new());
        let wake: Arc<dyn Wake> = parker.clone();
        clock.subscribe(Arc::downgrade(&wake));
        let until = clock.now() + support::group::GRACE;
        let seen = parker.generation();
        thread::spawn(move || {
            if supervisor_id_tx.send(thread::current().id()).is_err() {
                return;
            }
            parker.park(clock.as_ref(), Some(until), seen);
            if support::group::alive(pgid) {
                support::group::signal(pgid, rustix::process::Signal::KILL).unwrap();
            }
            if let Some(end) = end_slot.lock().unwrap().take() {
                end.0(JobCompleted {
                    job_id: JobId(String::new()),
                    status: Outcome::Cancelled,
                    error: None,
                    process: None,
                    output_tail: None,
                    notice: None,
                    changed_by: None,
                    protected_paths: None,
                });
            }
        });
    }));
    let opened = registry
        .open(Opening {
            tool: "shell".into(),
            description: "sleep 60".into(),
            stop,
            lines: false,
            input: None,
            identity: Some(contract::jobs::JobIdentity { pgid, start_time }),
            detached: Some(log.clone()),
        })
        .unwrap();
    let id = opened.started.job_id.0.clone();
    *end_slot.lock().unwrap() = Some(opened.end);
    let arguments = json!({"action":"stop", "job_id":id});
    assert!(
        tool.effects(&args(arguments.clone()))
            .unwrap()
            .declared
            .effects
            .is_empty()
    );
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _sent = tx.send(run(&tool, arguments, &CancelToken::new()));
    });
    let supervisor_id = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&supervisor_id_rx)
        .expect("the supervisor started");
    let until = clock.now() + support::group::GRACE;
    assert!(clock.await_parked(until, Deadline::after(MUST_SUCCEED_WITHIN)));
    assert!(
        rx.try_recv().is_err(),
        "stop returned before the supervisor end"
    );
    clock.advance_when_parked(
        Some(until),
        Some(supervisor_id),
        support::group::GRACE,
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let output = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("jobs stop returned");
    assert!(output.error.is_none(), "{}", text_of(&output));
    assert!(
        text_of(&output).contains("cancelled"),
        "{}",
        text_of(&output)
    );
    assert!(
        !Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&reaped_rx)
            .expect("the supervisor reaped the stopped child")
            .unwrap()
            .success(),
        "SIGKILL stopped the child after the grace period"
    );
    assert!(
        detached_group_settled(
            ProcessIdentity {
                pid: pgid,
                start: start_time,
            },
            sleep_identity,
            Deadline::after(MUST_SUCCEED_WITHIN)
        ),
        "no original member of the stopped group still runs"
    );
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

/// Waits up to `deadline` for the named fact that no original member of the stopped group still runs; it does not wait for quiet.
/// Settles on the `ps` member listing (see RULING-4817-S1): no listed members, only zombies, or only rows whose process
/// identity differs from every recorded original (`leader`, plus `sleep` when the snapshot saw it). A reused group number
/// never settles the wait on its own: only a row matching a recorded identity keeps the wait going.
fn detached_group_settled(
    leader: ProcessIdentity,
    sleep: Option<ProcessIdentity>,
    deadline: Deadline,
) -> bool {
    let want = leader.pid.to_string();
    let (_hold, hold) = mpsc::channel::<()>();
    loop {
        let listing = spawn_ps(&["-e", "-o", "pgid=,stat=,comm="]);
        if let Some(true) = listing_settled(deadline.recv(&listing), &want) {
            return true;
        }
        // A live row may be a reuse, not a survivor: re-list with pids and
        // tell them apart by process identity. Only a recorded original
        // still running keeps the wait going.
        if !group_holds_original(&want, leader, sleep, &deadline) {
            return true;
        }
        if deadline.left().is_zero() {
            return false;
        }
        // Mirrors fakes::POLL: the same 10 ms probe interval, spelled as a literal
        // so budget-bounds can read the bound below 60 s.
        match Deadline::after(Duration::from_millis(10)).recv(&hold) {
            Ok(()) | Err(_) => {}
        }
    }
}

/// One identity-aware pass over the group: re-lists with pids and reports
/// whether any live row is a recorded original member. Rows the records
/// exonerate (a reused number, a never-recorded pid once the sleep is
/// recorded) do not count. A hung or failed `ps` counts, so it never
/// settles the wait early: the next pass decides.
fn group_holds_original(
    want: &str,
    leader: ProcessIdentity,
    sleep: Option<ProcessIdentity>,
    deadline: &Deadline,
) -> bool {
    let listing = spawn_ps(&["-e", "-o", "pid=,pgid=,stat="]);
    // A hung or failed `ps` counts, so it never settles the wait early:
    // the next pass decides. The receive reuses the loop's one deadline.
    let output = match deadline.recv(&listing) {
        Ok(Ok(output)) if output.status.success() => output,
        Ok(_) | Err(_) => return true,
    };
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().any(|line| {
        let mut columns = line.split_whitespace();
        let pid: u32 = match columns.next().and_then(|pid| pid.parse().ok()) {
            Some(pid) => pid,
            None => return true,
        };
        if columns.next() != Some(want) {
            return false;
        }
        let zombie = columns.next().is_some_and(|state| state.starts_with('Z'));
        member_counts_as_survivor(pid, zombie, leader, sleep, support::group::start_time(pid))
    })
}

/// The fixture sleep's process identity, read from one `ps` snapshot
/// while the group still runs. `None` when the snapshot misses it: the
/// caller then keeps the legacy verdict instead of exonerating.
fn find_sleep_identity(pgid: u32) -> Option<ProcessIdentity> {
    find_sleep_identity_until(pgid, &Deadline::after(MUST_SUCCEED_WITHIN))
}

fn find_sleep_identity_until(pgid: u32, deadline: &Deadline) -> Option<ProcessIdentity> {
    let want = pgid.to_string();
    let listing = spawn_ps(&["-e", "-o", "pid=,ppid=,pgid=,comm="]);
    // A hung or failed snapshot reads as missed: the caller keeps the
    // legacy verdict instead of exonerating.
    let output = match deadline.recv(&listing) {
        Ok(Ok(output)) if output.status.success() => output,
        Ok(_) | Err(_) => return None,
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let sleep_pid: u32 = text
        .lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            let pid: u32 = columns.next()?.parse().ok()?;
            let ppid: u32 = columns.next()?.parse().ok()?;
            if columns.next()? != want || ppid.to_string() != want {
                return None;
            }
            columns.next().filter(|comm| comm.contains("sleep"))?;
            Some(pid)
        })
        .next()?;
    support::group::start_time(sleep_pid).map(|start| ProcessIdentity {
        pid: sleep_pid,
        start,
    })
}

/// Reads one `ps` answer for `want`: `Some` settled on an answer, `None` when the
/// receive missed its deadline, so a hung `ps` keeps the wait going instead of settling it.
fn listing_settled(
    received: Result<std::io::Result<std::process::Output>, mpsc::RecvTimeoutError>,
    want: &str,
) -> Option<bool> {
    match received {
        Ok(output) => {
            let output = output.expect("ps lists the processes");
            Some(
                output.status.success()
                    && !detached_group_runs(&String::from_utf8_lossy(&output.stdout), want),
            )
        }
        Err(_) => None,
    }
}

fn detached_group_runs(text: &str, want: &str) -> bool {
    text.lines().any(|line| {
        let mut columns = line.split_whitespace();
        columns.next() == Some(want) && !columns.next().is_some_and(|state| state.starts_with('Z'))
    })
}

#[test]
fn detached_group_runs_reads_only_running_members_of_the_group() {
    // A zombie grandchild is settled: dead, awaiting init's reap.
    assert!(!detached_group_runs("1234 Z sleep\n", "1234"));
    assert!(!detached_group_runs("1234 Z+ sleep\n", "1234"));
    // No members listed at all is settled.
    assert!(!detached_group_runs("", "1234"));
    assert!(!detached_group_runs("5678 S sleep\n", "1234"));
    // A member that still runs keeps the wait going.
    assert!(detached_group_runs("1234 S sleep\n", "1234"));
    assert!(detached_group_runs("1234 R sleep\n", "1234"));
    assert!(detached_group_runs("1234 Ss sh\n1234 Z sleep\n", "1234"));
    // An unexpected shape never settles early.
    assert!(detached_group_runs("1234\n", "1234"));
}

#[test]
fn listing_settled_keeps_waiting_when_ps_misses_its_deadline() {
    assert_eq!(
        listing_settled(Err(mpsc::RecvTimeoutError::Timeout), "1234"),
        None
    );
}

#[test]
#[should_panic(expected = "ps lists the processes")]
fn listing_settled_reports_a_ps_spawn_failure() {
    let failed: std::io::Result<std::process::Output> = Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "ps missing",
    ));
    let _ = listing_settled(Ok(failed), "1234");
}

#[test]
fn listing_settled_reads_only_running_members_as_unsettled() {
    fn answered(
        stdout: &[u8],
    ) -> Result<std::io::Result<std::process::Output>, mpsc::RecvTimeoutError> {
        use std::os::unix::process::ExitStatusExt as _;
        Ok(Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
        }))
    }
    assert_eq!(
        listing_settled(answered(b"1234 S sleep\n"), "1234"),
        Some(false)
    );
    assert_eq!(
        listing_settled(answered(b"1234 Z sleep\n"), "1234"),
        Some(true)
    );
    assert_eq!(listing_settled(answered(b""), "1234"), Some(true));
}

struct GroupFixture {
    child: Child,
    watchdog: Watchdog,
    pgid: u32,
    leader: ProcessIdentity,
    sleep: ProcessIdentity,
}

#[test]
fn group_holds_original_counts_a_recorded_original() {
    // A controlled two-member group: the recorded leader still runs, so
    // it counts. No sleep recorded, a production-buildable state.
    let GroupFixture {
        mut child,
        watchdog,
        pgid,
        leader,
        sleep: _sleep,
    } = fixture_group();
    assert!(group_holds_original(
        &pgid.to_string(),
        leader,
        None,
        &Deadline::after(MUST_SUCCEED_WITHIN),
    ));
    kill_group(pgid, "KILL").unwrap();
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn group_holds_original_ignores_a_reused_number() {
    // Both live group members have recorded numbers with mismatched start
    // times, so both are rejected as reused numbers.
    let GroupFixture {
        mut child,
        watchdog,
        pgid,
        leader,
        sleep,
    } = fixture_group();
    let reused = ProcessIdentity {
        start: leader.start.wrapping_add(1),
        ..leader
    };
    let reused_sleep = ProcessIdentity {
        start: sleep.start.wrapping_add(1),
        ..sleep
    };
    assert!(!group_holds_original(
        &pgid.to_string(),
        reused,
        Some(reused_sleep),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    ));
    kill_group(pgid, "KILL").unwrap();
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

#[test]
fn group_holds_original_keeps_the_legacy_verdict_without_the_sleep() {
    // A never-recorded pid with the sleep unrecorded keeps the legacy
    // verdict: the live leader counts.
    let GroupFixture {
        mut child,
        watchdog,
        pgid,
        leader,
        sleep: _sleep,
    } = fixture_group();
    let other = ProcessIdentity {
        pid: leader.pid.wrapping_add(1),
        ..leader
    };
    assert!(group_holds_original(
        &pgid.to_string(),
        other,
        None,
        &Deadline::after(MUST_SUCCEED_WITHIN),
    ));
    kill_group(pgid, "KILL").unwrap();
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
    watchdog.stand_down(Deadline::after(MUST_SUCCEED_WITHIN));
}

/// A controlled two-member group (`sh` plus its `sleep`), still running.
fn fixture_group() -> GroupFixture {
    let mut command = Command::new("sh");
    command
        .args(["-c", "sleep 60 & wait"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let (child, _listing) = support::group::spawn(&mut command).unwrap();
    let pgid = child.id();
    let watchdog = Watchdog::group(pgid);
    let leader = ProcessIdentity {
        pid: pgid,
        start: support::group::start_time(pgid).unwrap(),
    };
    let deadline = Deadline::after(MUST_SUCCEED_WITHIN);
    let sleep = loop {
        if let Some(sleep) = find_sleep_identity_until(pgid, &deadline) {
            break sleep;
        }
        assert!(
            deadline.left() > Duration::ZERO,
            "fixture sleep is listed in its process group"
        );
        thread::yield_now();
    };
    GroupFixture {
        child,
        watchdog,
        pgid,
        leader,
        sleep,
    }
}

#[test]
fn write_waits_as_long_as_timeout_ms_says_up_to_30_seconds() {
    write_parks_at(
        json!({"action": "write", "input": "x", "timeout_ms": 1_000}),
        Duration::from_secs(1),
    );
    write_parks_at(
        json!({"action": "write", "input": "x", "timeout_ms": 30_000}),
        Duration::from_secs(30),
    );
}

#[test]
fn a_write_of_no_input_waits_at_least_five_seconds() {
    write_parks_at(
        json!({"action": "write", "input": ""}),
        Duration::from_secs(5),
    );
    write_parks_at(
        json!({"action": "write", "input": "", "timeout_ms": 100}),
        Duration::from_secs(5),
    );
    write_parks_at(
        json!({"action": "write", "input": "", "timeout_ms": 7_000}),
        Duration::from_secs(7),
    );
}
