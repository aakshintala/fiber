use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract::events::{Git, SessionState, SessionStatus, Waiting, WaitingKind};
use contract::shapes::{Origin, Sender};
use contract::{Envelope, JobId, SessionId};
use fakes::Deadline;
use serde_json::{Value, json};
use support::clock::{Clock, Miss, Sleep};

use super::Fold;

fn progress_subject(w: &mut World, call: &Value, subject: Option<&str>) -> bool {
    w.fold.subject(&envelope(
        "status_subject",
        0,
        None,
        None,
        None,
        &json!({"call": call, "subject": subject}),
    ))
}

#[test]
fn turns_count_each_turn_started_that_carries_a_turn_id() {
    let mut w = world();
    assert_eq!(w.status().turns, Some(0));
    w.prompt("first");
    assert_eq!(w.status().turns, Some(1));
    w.prompt("second");
    assert_eq!(w.status().turns, Some(2));
    w.call("a1", "read");
    assert_eq!(w.status().turns, Some(2));
    w.feed("turn_started", None, &prompt("without an id"));
    assert_eq!(w.status().turns, Some(2));
    let line = envelope(
        "turn_started",
        w.ts + 1,
        Some("t_third"),
        None,
        Some(w.ts + 1),
        &prompt("third"),
    );
    assert!(w.fold.observe(&line));
    assert_eq!(w.status().turns, Some(3));
}

#[test]
fn process_start_tracks_fiber_started_without_changing_the_session_start() {
    let mut w = world();
    w.start();
    let started = w.status().started;
    assert_eq!(w.status().process_started, None);
    for resumed in [false, true] {
        assert!(w.feed(
            "fiber_started",
            None,
            &json!({"version": "0.0.1", "resumed": resumed}),
        ));
        // `docs/events.md`, "`session_status`": the process watermark is
        // the latest fiber_started timestamp; the session start stays fixed.
        assert_eq!(w.status().process_started, Some(w.ts));
        assert_eq!(w.status().started, started);
    }
}

#[test]
fn process_start_advances_when_the_clock_is_equal_or_moves_back() {
    let mut w = world();
    w.start();
    let payload = json!({"version": "0.0.1", "resumed": true});
    w.feed("fiber_started", None, &payload);
    let first = w.status().process_started.unwrap();
    w.ts = first - 1;
    w.feed("fiber_started", None, &payload);
    assert_eq!(w.status().process_started, Some(first + 1));
    w.ts = first - 2;
    w.feed("fiber_started", None, &payload);
    assert_eq!(w.status().process_started, Some(first + 2));
    w.ts = first - 10;
    w.feed("fiber_started", None, &payload);
    assert_eq!(w.status().process_started, Some(first + 3));
}

#[test]
fn a_resumed_session_whose_log_was_cut_mid_turn_is_idle() {
    let mut w = world();
    w.start();
    w.prompt("go");
    // The process was killed here: no `turn_completed`, no `fiber_exited`.
    w.feed(
        "fiber_started",
        None,
        &json!({"version": "0.0.1", "resumed": true}),
    );
    w.live();
    assert_eq!(w.status().state, SessionState::Idle);
}

#[test]
fn progress_counts_requests_and_keeps_the_start_and_last_step() {
    let mut w = world();
    w.start();
    assert_eq!(w.status().started, 1001);
    assert_eq!(w.status().calls, 0);
    assert_eq!(w.status().step, None);
    w.call("a1", "read");
    assert_eq!(w.status().calls, 1);
    assert_eq!(w.status().step.as_deref(), Some("read"));
    w.call("a2", "shell");
    assert_eq!(w.status().calls, 2);
    assert_eq!(w.status().step.as_deref(), Some("shell"));
    w.feed(
        "rewound",
        None,
        &json!({"new_session_id": "s_new", "seq": 1, "jobs": []}),
    );
    assert_eq!(w.status().calls, 2);
}

#[test]
fn progress_subjects_join_only_nonempty_subjects_and_stay_on_one_line() {
    let call = json!({"name": "shell", "arguments": {}});
    for (subject, expected) in [
        (Some("ls -la"), "shell ls -la"),
        (Some(""), "shell"),
        (None, "shell"),
        (Some("ls\n-la\r"), "shell ls -la "),
        (Some("ls\r\n-la"), "shell ls -la"),
    ] {
        let mut w = world();
        w.call("a1", "shell");
        progress_subject(&mut w, &call, subject);
        assert_eq!(w.status().step.as_deref(), Some(expected));
        assert!(!progress_subject(&mut w, &call, subject));
    }
}

#[test]
fn progress_a_subject_only_updates_the_latest_request() {
    let mut w = world();
    w.call("a1", "read");
    w.call("a2", "shell");
    assert!(!progress_subject(
        &mut w,
        &json!({"name": "read", "arguments": {}}),
        Some("app.rs")
    ));
    assert_eq!(w.status().step.as_deref(), Some("shell"));
    assert!(progress_subject(
        &mut w,
        &json!({"name": "shell", "arguments": {}}),
        Some("ls -la")
    ));
    assert_eq!(w.status().step.as_deref(), Some("shell ls -la"));
}

#[test]
fn progress_a_subject_before_its_request_is_held_across_other_requests() {
    let mut w = world();
    let read = json!({"name": "read", "arguments": {}});
    let shell = json!({"name": "shell", "arguments": {}});
    assert!(!progress_subject(&mut w, &read, Some("app.rs")));
    assert!(!progress_subject(&mut w, &shell, Some("ls -la")));
    assert_eq!(w.status().step, None);
    w.call("a1", "read");
    assert_eq!(w.status().step.as_deref(), Some("read"));
    w.call("a2", "shell");
    assert_eq!(w.status().step.as_deref(), Some("shell ls -la"));
    assert_eq!(w.status().calls, 2);
    assert!(!progress_subject(&mut w, &shell, Some("ls -la")));
    w.call("a3", "shell");
    assert_eq!(w.status().step.as_deref(), Some("shell ls -la"));
    assert_eq!(w.status().calls, 3);
}

#[test]
fn progress_a_subject_before_the_first_request_is_applied() {
    let mut w = world();
    assert!(!progress_subject(
        &mut w,
        &json!({"name": "shell", "arguments": {}}),
        Some("ls -la")
    ));
    assert_eq!(w.status().step, None);
    w.call("a1", "shell");
    assert_eq!(w.status().step.as_deref(), Some("shell ls -la"));
}

#[test]
fn progress_a_malformed_subject_is_skipped() {
    let mut w = world();
    w.call("a1", "shell");
    assert!(
        !w.fold
            .subject(&envelope("status_subject", 0, None, None, None, &json!({})))
    );
    assert_eq!(w.status().step.as_deref(), Some("shell"));
}

/// The longest a wait in these tests lasts before it fails.
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);
/// The bound for every wait in these tests that uses it.
const WAIT: std::time::Duration = std::time::Duration::from_secs(10);
fn advance_git_clock_until<T>(
    clock: &fakes::clock::FakeClock,
    deadline: Deadline,
    result: &std::sync::mpsc::Receiver<T>,
    what: &str,
) -> T {
    loop {
        match result.try_recv() {
            Ok(value) => return value,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("{what} disconnected before it returned")
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        let elapsed = clock.parked_offsets().0;
        let remaining = super::GIT_BRANCH_BOUND.saturating_sub(elapsed);
        if remaining.is_zero() {
            return deadline.recv_or_fail(result, what);
        }
        // Bounded Git output polls after 1 ms once, then every 10 ms.
        let interval = if elapsed.is_zero() {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(10)
        };
        let poll = interval.min(remaining);
        let pause = poll.min(deadline.left());
        assert!(
            !pause.is_zero(),
            "{what} did not return before its deadline"
        );
        let expected = clock.now() + poll;
        match clock.try_advance_when_parked(Some(expected), None, poll, pause) {
            Ok(_) | Err(Miss::NoPark) => {}
            Err(miss) => panic!("{what} parked unexpectedly: {miss}"),
        }
    }
}

fn git_setup(workspace: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn person_git_repo(workspace: &std::path::Path, branch: &str) {
    std::fs::create_dir_all(workspace).unwrap();
    git_setup(workspace, &["init", "-q", "-b", branch]);
    git_setup(
        workspace,
        &["config", "user.email", "fiber@example.invalid"],
    );
    git_setup(workspace, &["config", "user.name", "Fiber test"]);
    std::fs::write(workspace.join("file"), "test").unwrap();
    git_setup(workspace, &["add", "file"]);
    git_setup(workspace, &["commit", "-q", "-m", "initial"]);
}

#[test]
fn person_git_preserves_pipe_in_branch_name_without_upstream() {
    let root = fakes::TempDir::new("status-person-git-pipe-branch");
    let workspace = root.path().join("workspace");
    person_git_repo(&workspace, "evil|attacker");

    let clock = support::clock::System;
    let git = super::person_git(&workspace, &clock).expect("branch metadata is available");
    assert_eq!(git.branch.as_deref(), Some("evil|attacker"));
    assert_eq!(git.upstream, None);
}

#[test]
fn person_git_uses_origin_and_local_default_fallbacks_and_omits_unknowns() {
    let root = fakes::TempDir::new("status-person-git-fallbacks");
    let origin = root.path().join("origin");
    person_git_repo(&origin, "topic");
    git_setup(
        &origin,
        &["remote", "add", "origin", "https://example.invalid/repo"],
    );
    let clock = support::clock::System;
    let git = super::person_git(&origin, &clock).expect("branch metadata is available");
    assert_eq!(git.upstream.as_deref(), Some("origin"));
    assert_eq!(git.default, Vec::<String>::new());

    let local_defaults = root.path().join("local-defaults");
    person_git_repo(&local_defaults, "topic");
    git_setup(&local_defaults, &["branch", "main"]);
    git_setup(&local_defaults, &["branch", "master"]);
    let git = super::person_git(&local_defaults, &clock).expect("branch metadata is available");
    assert_eq!(git.upstream, None);
    assert_eq!(git.default, ["main", "master"]);

    let detached = root.path().join("detached");
    person_git_repo(&detached, "topic");
    git_setup(&detached, &["checkout", "-q", "--detach"]);
    assert!(super::person_git(&detached, &clock).is_none());

    let not_a_repo = root.path().join("not-a-repo");
    std::fs::create_dir_all(&not_a_repo).unwrap();
    assert!(super::person_git(&not_a_repo, &clock).is_none());
}

#[test]
fn person_git_uses_origin_fallback_when_other_remotes_exist() {
    let root = fakes::TempDir::new("status-person-git-origin-fallback");
    let workspace = root.path().join("workspace");
    person_git_repo(&workspace, "topic");
    git_setup(
        &workspace,
        &[
            "remote",
            "add",
            "upstream",
            "https://example.invalid/upstream",
        ],
    );
    git_setup(
        &workspace,
        &["remote", "add", "origin", "https://example.invalid/repo"],
    );
    // A direct origin/HEAD has no symbolic target and must not become a default.
    git_setup(
        &workspace,
        &["update-ref", "refs/remotes/origin/HEAD", "HEAD"],
    );

    let clock = support::clock::System;
    let git = super::person_git(&workspace, &clock).expect("branch metadata is available");
    assert_eq!(git.upstream.as_deref(), Some("origin"));
    assert!(git.default.is_empty());
}

#[test]
fn driver_git_captures_facts_only_for_driver_messages() {
    let root = fakes::TempDir::new("status-driver-git-origin");
    let workspace = root.path().join("workspace");
    person_git_repo(&workspace, "topic");
    let clock = support::clock::System;
    let driver = Sender {
        origin: Origin::Driver,
        command_id: None,
    };
    let git = super::driver_git(&driver, &workspace, &clock)
        .expect("driver messages capture the checked-out branch");
    assert_eq!(git.branch.as_deref(), Some("topic"));

    let extension = Sender {
        origin: Origin::Extension {
            extension: "test".into(),
        },
        command_id: None,
    };
    assert!(super::driver_git(&extension, &workspace, &clock).is_none());
}

#[test]
fn person_git_captures_upstream_and_default_with_the_system_clock() {
    let root = fakes::TempDir::new("status-person-git");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    git_setup(&workspace, &["init", "-q", "-b", "topic"]);
    git_setup(
        &workspace,
        &["config", "user.email", "fiber@example.invalid"],
    );
    git_setup(&workspace, &["config", "user.name", "Fiber test"]);
    std::fs::write(workspace.join("file"), "test").unwrap();
    git_setup(&workspace, &["add", "file"]);
    git_setup(&workspace, &["commit", "-q", "-m", "initial"]);
    git_setup(&workspace, &["branch", "main"]);
    git_setup(&workspace, &["branch", "master"]);
    git_setup(
        &workspace,
        &["remote", "add", "origin", "https://example.invalid/repo"],
    );
    git_setup(
        &workspace,
        &[
            "remote",
            "add",
            "upstream",
            "https://example.invalid/upstream",
        ],
    );
    git_setup(
        &workspace,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    git_setup(
        &workspace,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    git_setup(
        &workspace,
        &["update-ref", "refs/remotes/upstream/topic", "HEAD"],
    );
    git_setup(
        &workspace,
        &["branch", "--set-upstream-to=upstream/topic", "topic"],
    );
    let upstream = std::process::Command::new("git")
        .arg("-C")
        .arg(&workspace)
        .args([
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ])
        .output()
        .unwrap();
    assert!(upstream.status.success());
    assert_eq!(
        String::from_utf8_lossy(&upstream.stdout).trim(),
        "upstream/topic"
    );

    let clock = support::clock::System;
    let git = super::person_git(&workspace, &clock).expect("a repository has person Git facts");
    assert_eq!(git.branch.as_deref(), Some("topic"));
    assert_eq!(git.upstream.as_deref(), Some("upstream"));
    assert_eq!(git.default, ["main"]);

    git_setup(
        &workspace,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/missing",
        ],
    );
    let git = super::person_git(&workspace, &clock)
        .expect("the repository branch remains available with an unresolved origin/HEAD");
    assert_eq!(git.default, ["main", "master"]);
}

fn branch_with_clock<T>(
    workspace: std::path::PathBuf,
    git_child: Arc<super::GitChild>,
    clock: Arc<fakes::clock::FakeClock>,
    deadline: Deadline,
    before_advance: impl FnOnce() -> T,
    what: &str,
) -> (Option<Git>, T) {
    let reader_clock = Arc::clone(&clock);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let result = super::branch(&workspace, &git_child, reader_clock.as_ref());
        match done_tx.send(result) {
            Ok(()) | Err(_) => {}
        }
    });
    let setup = before_advance();
    let branch = advance_git_clock_until(&clock, deadline, &done_rx, what);
    fakes::within(
        "the branch reader thread",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || reader.join().unwrap(),
    );
    (branch, setup)
}

fn branch_with_system_clock(
    workspace: &std::path::Path,
    git_child: &Arc<super::GitChild>,
) -> Option<Git> {
    let workspace = workspace.to_path_buf();
    let git_child = Arc::clone(git_child);
    let clock = support::clock::System;
    fakes::within(
        "the branch probe",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || super::branch(&workspace, &git_child, &clock),
    )
}

/// A fold over a fake job registry and a fake branch.
struct World {
    fold: Fold,
    running: Arc<Mutex<Vec<JobId>>>,
    branch: Arc<Mutex<Option<Git>>>,
    count: Arc<Mutex<u32>>,
    reads: Arc<Mutex<u32>>,
    ts: u64,
}

fn waiting_of(w: &World) -> Waiting {
    let state = w.status().state;
    let SessionState::Waiting { waiting } = state else {
        panic!("not waiting: {state:?}");
    };
    waiting
}

fn job(id: &str) -> JobId {
    JobId(id.to_owned())
}

fn world() -> World {
    let running = Arc::new(Mutex::new(Vec::new()));
    let branch = Arc::new(Mutex::new(None));
    let count = Arc::new(Mutex::new(0u32));
    let reads = Arc::new(Mutex::new(0u32));
    let (r, b) = (Arc::clone(&running), Arc::clone(&branch));
    let (c, n) = (Arc::clone(&count), Arc::clone(&reads));
    let fold = Fold::new(
        "-w".to_owned(),
        "/w".to_owned(),
        "fake/m".to_owned(),
        None,
        Box::new(move || r.lock().unwrap().clone()),
        Box::new(move || b.lock().unwrap().clone()),
        Box::new(move || {
            *n.lock().unwrap() += 1;
            *c.lock().unwrap()
        }),
    );
    World {
        fold,
        running,
        branch,
        count,
        reads,
        ts: 1000,
    }
}

impl World {
    /// Folds one durable line one tick after the last; true when the status
    /// changed.
    fn feed(&mut self, kind: &str, action: Option<&str>, payload: &Value) -> bool {
        self.ts += 1;
        let line = envelope(kind, self.ts, None, action, Some(self.ts), payload);
        let mut changed = self.fold.observe(&line);
        if kind == "turn_started" && self.fold.live {
            changed |= self.refresh_git();
        }
        changed
    }

    /// The process exits suspended on `request`.
    fn suspend(&mut self, request: &str) {
        self.feed(
            "fiber_exited",
            None,
            &json!({"exit_code": 0, "suspended_on": request, "usage": {
                "tokens": {"input": 0, "cache_read": 0, "cache_write": {}, "output": 0},
                "cost": 0.0, "subscription_cost": 0.0}}),
        );
    }

    fn live(&mut self) {
        self.fold.go_live();
        self.refresh_git();
    }

    fn refresh_git(&mut self) -> bool {
        let git = (self
            .fold
            .read_git
            .as_ref()
            .expect("the test fold keeps its branch reader"))();
        self.fold.git(git)
    }

    fn status(&self) -> SessionStatus {
        self.fold.status()
    }

    fn start(&mut self) {
        self.feed("session_started", None, &started());
    }

    fn prompt(&mut self, text: &str) {
        self.ts += 1;
        let line = envelope(
            "turn_started",
            self.ts,
            Some(&format!("t_{}", self.ts)),
            None,
            Some(self.ts),
            &prompt(text),
        );
        self.fold.observe(&line);
        if self.fold.live {
            self.refresh_git();
        }
    }

    fn call(&mut self, action: &str, tool: &str) {
        self.feed(
            "tool_call_requested",
            Some(action),
            &json!({"name": tool, "arguments": {}}),
        );
        self.feed(
            "tool_call_started",
            Some(action),
            &json!({"effects": [], "reversible": true}),
        );
    }

    fn done(&mut self, action: &str) {
        self.feed(
            "tool_call_completed",
            Some(action),
            &json!({"status": "completed", "content": []}),
        );
    }

    fn ask(&mut self, action: &str, request: &str) {
        self.feed(
            "permission_requested",
            Some(action),
            &json!({"request_id": request, "effects": [], "reversible": true, "step": "review"}),
        );
    }

    fn allow(&mut self, action: &str, request: &str) {
        self.feed(
            "permission_resolved",
            Some(action),
            &json!({"request_id": request, "decision": "allow", "decided_by": "person"}),
        );
    }

    fn finish(&mut self) {
        self.feed("turn_completed", None, &json!({"outcome": "completed"}));
    }
}

fn envelope(
    kind: &str,
    ts: u64,
    turn: Option<&str>,
    action: Option<&str>,
    seq: Option<u64>,
    payload: &Value,
) -> Envelope {
    let mut line = json!({
        "kind": kind,
        "session_id": "s_1",
        "ts": ts,
        "schema_version": 1,
        "payload": payload,
    });
    if let Some(turn) = turn {
        line["turn_id"] = json!(turn);
    }
    if let Some(action) = action {
        line["action_id"] = json!(action);
    }
    if let Some(seq) = seq {
        line["seq"] = json!(seq);
    }
    serde_json::from_value(line).unwrap()
}

fn started() -> Value {
    json!({"workspace": "/w", "variables": {"path": "/bin", "names": [], "source": "inherited"}})
}

fn prompt(text: &str) -> Value {
    json!({"input": [{"type": "message", "source": "driver", "content": [{"type": "text", "text": text}]}]})
}

fn usage(generation: &str, input: u64, cost: Option<f64>) -> Value {
    json!({
        "generation_id": generation,
        "model": "fake/m",
        "tokens": {"input": input, "cache_read": 0, "cache_write": {}, "output": 5},
        "input_bytes": 1,
        "cost": cost,
    })
}

fn preamble(reason: &str, lifetime: &str, system: &str) -> Value {
    json!({
        "reason": reason, "model": "fake/m", "context_window": 1000,
        "tool_choice": "auto", "cache_lifetime": lifetime,
        "system_prompt": system, "tools": [],
    })
}

#[test]
fn cache_expiry_pins_repins_and_clears() {
    let mut w = world();
    w.start();
    // Absent before the first request, and a request before any
    // preamble pins nothing: the lifetime must come first.
    assert_eq!(w.status().cache_expires, None);
    w.feed("usage_recorded", Some("a0"), &usage("g0", 100, None));
    assert_eq!(w.status().cache_expires, None);
    // A one-hour preamble, then a conversation request: the pin is the
    // request's end plus the lifetime.
    w.feed("preamble_built", None, &preamble("start", "1h", "s"));
    w.feed("usage_recorded", Some("a1"), &usage("g1", 100, None));
    assert_eq!(w.status().cache_expires, Some(w.ts + 3_600_000));
    // A warming refresh re-pins without an action.
    let mut warm = usage("g2", 5, None);
    warm["warming"] = json!(true);
    w.feed("usage_recorded", None, &warm);
    assert_eq!(w.status().cache_expires, Some(w.ts + 3_600_000));
    let pinned = w.status().cache_expires;
    // Non-movers leave it put: a late correction of the refresh, an
    // extension's call, a delegate's copy, a reviewer's call, and a
    // notes proposal after the request, which carries no action and no
    // marker.
    w.feed("usage_recorded", None, &warm);
    let mut extension = usage("g3", 5, None);
    extension["extension"] = json!("ext");
    w.feed("usage_recorded", Some("a3"), &extension);
    let mut copy = usage("g4", 5, None);
    copy["origin_session_id"] = json!("s_delegate");
    w.feed("usage_recorded", Some("a4"), &copy);
    let mut reviewer = usage("g5", 5, None);
    reviewer["reviewer"] = json!({"purpose": "compaction"});
    w.feed("usage_recorded", None, &reviewer);
    w.feed("usage_recorded", None, &usage("g6", 5, None));
    assert_eq!(w.status().cache_expires, pinned);
    // A fresh start build with different inputs is no resume: it only
    // retires the lifetime, never the pin.
    w.feed("preamble_built", None, &preamble("start", "1h", "other"));
    assert_eq!(w.status().cache_expires, pinned);
    // An unchanged resume preserves the pin; a resume that rebuilt the
    // inputs clears it, until the next qualifying request re-pins.
    w.feed(
        "fiber_started",
        None,
        &json!({"version": "0.0.1", "resumed": true}),
    );
    w.feed("preamble_built", None, &preamble("resume", "1h", "other"));
    assert_eq!(w.status().cache_expires, pinned);
    w.feed(
        "fiber_started",
        None,
        &json!({"version": "0.0.1", "resumed": true}),
    );
    w.feed("preamble_built", None, &preamble("resume", "1h", "changed"));
    assert_eq!(w.status().cache_expires, None);
    w.feed("usage_recorded", Some("a7"), &usage("g7", 10, None));
    assert_eq!(w.status().cache_expires, Some(w.ts + 3_600_000));
    // A reload, a model switch and a compaction each clear the pin; the
    // next qualifying request re-pins either way.
    w.feed(
        "reloaded",
        None,
        &json!({"servers": {"kept": [], "restarted": [], "started": [], "stopped": []},
            "extensions": []}),
    );
    assert_eq!(w.status().cache_expires, None);
    w.feed("usage_recorded", Some("a8"), &usage("g8", 10, None));
    assert_eq!(w.status().cache_expires, Some(w.ts + 3_600_000));
    w.feed(
        "model_changed",
        None,
        &json!({"before": {"model": "fake/m", "cache_lifetime": "1h"},
            "after": {"model": "fake/n", "cache_lifetime": "1h"}, "source": "driver"}),
    );
    assert_eq!(w.status().cache_expires, None);
    w.feed("usage_recorded", Some("a9"), &usage("g9", 10, None));
    assert_eq!(w.status().cache_expires, Some(w.ts + 3_600_000));
    w.feed(
        "compaction_completed",
        None,
        &json!({"outcome": "completed", "tokens_before": 12}),
    );
    assert_eq!(w.status().cache_expires, None);
    w.feed("usage_recorded", Some("a10"), &usage("g10", 10, None));
    assert_eq!(w.status().cache_expires, Some(w.ts + 3_600_000));
}

#[test]
fn cache_expiry_counts_the_five_minute_lifetime_and_saturates_at_the_top() {
    // The five-minute preamble pins through 300 seconds.
    let mut five = world();
    five.start();
    five.feed("preamble_built", None, &preamble("start", "5m", "s"));
    five.feed("usage_recorded", Some("a1"), &usage("g1", 100, None));
    assert_eq!(five.status().cache_expires, Some(five.ts + 300_000));
    // A pin near the top of the range saturates instead of overflowing.
    let mut top = world();
    top.start();
    top.feed("preamble_built", None, &preamble("start", "1h", "s"));
    let line = envelope(
        "usage_recorded",
        u64::MAX - 100,
        None,
        Some("a9"),
        Some(1),
        &usage("g9", 10, None),
    );
    top.fold.observe(&line);
    assert_eq!(top.status().cache_expires, Some(u64::MAX));
}

#[test]
fn a_scripted_model_pins_no_cache_expiry() {
    // A scripted model has no prompt cache, so its request starts no
    // countdown (`docs/model-routing.md`, "The scripted provider").
    let mut w = world();
    w.start();
    w.feed(
        "preamble_built",
        None,
        &json!({
            "reason": "start", "model": "scripted/s.json", "context_window": 1000,
            "tool_choice": "auto", "cache_lifetime": "1h",
            "system_prompt": "s", "tools": [],
        }),
    );
    w.feed("usage_recorded", Some("a1"), &usage("g1", 100, None));
    assert_eq!(w.status().cache_expires, None);
}

#[test]
fn a_new_fold_is_idle_with_the_loops_own_model_and_workspace() {
    let mut w = world();
    w.start();
    let s = w.status();
    assert_eq!(s.state, SessionState::Idle);
    assert_eq!(s.name, "");
    assert_eq!((s.workspace.as_str(), s.model.as_str()), ("/w", "fake/m"));
    assert_eq!((s.delegates, s.jobs), (0, 0));
    assert_eq!(s.since, 1001);
    assert!(s.context.is_none() && s.git.is_none() && s.parent.is_none());
}

#[test]
fn the_name_is_the_first_prompt_cleaned_until_a_session_is_named() {
    let mut w = world();
    w.start();
    w.prompt("say hi\nthen bye");
    w.finish();
    w.prompt("second");
    assert_eq!(w.status().name, "say hi then bye");
    assert!(!w.status().named);
    w.feed(
        "session_named",
        None,
        &json!({"name": "greeter", "by": "model"}),
    );
    assert_eq!(w.status().name, "greeter");
    assert!(w.status().named);
    w.feed(
        "session_named",
        None,
        &json!({"name": "pinned", "by": "person"}),
    );
    assert_eq!(w.status().name, "pinned");
    // A cleared name falls back to the cleaned first prompt again.
    w.feed(
        "session_named",
        None,
        &json!({"name": null, "by": "person"}),
    );
    assert_eq!(w.status().name, "say hi then bye");
    assert!(!w.status().named);
}

#[test]
fn the_first_prompt_replaces_a_provisional_fork_name() {
    let mut w = world();
    w.start();
    w.feed(
        "session_named",
        None,
        &json!({"name": "fork of root", "by": "fork"}),
    );
    assert_eq!(w.status().name, "fork of root");
    w.prompt("child task");
    assert_eq!(w.status().name, "child task");
    assert!(!w.status().named);
}

#[test]
fn a_540_kilobyte_first_prompt_has_a_bounded_word_boundary_name() {
    let mut w = world();
    w.start();
    let prompt = "word ".repeat(108_000);
    w.prompt(&prompt);
    let name = w.status().name;
    let expected = format!("{}word…", "word ".repeat(15));
    assert_eq!(
        name.chars().count(),
        80,
        "actual name length: {}",
        name.len()
    );
    assert!(
        name == expected,
        "the bounded name has the expected word-boundary ellipsis"
    );
}

#[test]
fn a_first_prompt_replaces_controls_and_directional_formatting() {
    let mut w = world();
    w.start();
    w.prompt(" \t\n  one\n\ttwo\u{001b}[31m\u{202e}\u{200b}\u{0007}end");
    assert_eq!(w.status().name, "one  twoend");
}

#[test]
fn the_first_prompt_joins_its_text_parts_and_skips_other_items() {
    let mut w = world();
    w.start();
    w.feed(
        "turn_started",
        None,
        &json!({"input": [
            {"type": "jobs", "job_ids": ["j1"]},
            {"type": "message", "source": "driver", "content": [
                {"type": "text", "text": "ab"},
                {"type": "image", "path": "a.png", "mime_type": "image/png", "width": 1, "height": 1},
                {"type": "text", "text": "cd"}
            ]},
            {"type": "message", "source": "driver", "content": [{"type": "text", "text": "later"}]}
        ]}),
    );
    assert_eq!(w.status().name, "abcd");
}

#[test]
fn a_first_turn_without_a_message_leaves_the_name_to_the_first_prompt() {
    let mut w = world();
    w.start();
    w.feed(
        "turn_started",
        None,
        &json!({"input": [{"type": "jobs", "job_ids": ["j1"]}]}),
    );
    w.finish();
    w.prompt("later");
    assert_eq!(w.status().name, "later");
}

fn direct_prompt_log(name: &str) -> (fakes::TempDir, log::Log) {
    let root = fakes::TempDir::new(name);
    let log = log::Log::create(
        root.path(),
        SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    (root, log)
}

fn append_prompt_turn(log: &log::Log, turn_id: &str, input: Vec<contract::events::InputItem>) {
    use contract::TurnId;
    use contract::events::{Event, TurnStarted};

    log.append(
        &Event::TurnStarted(TurnStarted { input }),
        Some(TurnId(turn_id.to_owned())),
        None,
    )
    .unwrap();
}

#[test]
fn a_direct_log_takes_no_first_prompt_from_an_empty_turn() {
    let (_root, log) = direct_prompt_log("status-first-prompt-empty");
    append_prompt_turn(&log, "t_1", Vec::new());
    assert_eq!(super::first_prompt(log.dir()), None);
}

#[test]
fn a_direct_log_does_not_treat_a_non_driver_message_as_an_empty_first_prompt() {
    use contract::events::InputItem;
    use contract::shapes::{ContentPart, Origin, Sender};

    let (_root, log) = direct_prompt_log("status-first-prompt-non-driver");
    append_prompt_turn(
        &log,
        "t_1",
        vec![InputItem::Message {
            content: vec![ContentPart::Text {
                text: "extension context".into(),
            }],
            sender: Sender {
                origin: Origin::Extension {
                    extension: "test".into(),
                },
                command_id: None,
            },
            git: None,
            changed_by: None,
        }],
    );
    assert_eq!(super::first_prompt(log.dir()), None);
}

#[test]
fn a_session_message_first_turn_names_nothing_until_a_driver_prompt() {
    let mut w = world();
    w.start();
    w.feed(
        "turn_started",
        None,
        &json!({"input": [{"type": "message", "source": "session", "from_session_id": "sess-2", "content": [{"type": "text", "text": "Fiber: a message from session sess-2"}]}]}),
    );
    w.finish();
    assert_eq!(w.status().name, "");
    w.prompt("hello");
    assert_eq!(w.status().name, "hello");
}

#[test]
fn a_session_message_turn_then_a_jobs_only_turn_names_the_next_driver_prompt() {
    let mut w = world();
    w.start();
    w.feed(
        "turn_started",
        None,
        &json!({"input": [{"type": "message", "source": "session", "from_session_id": "sess-2", "content": [{"type": "text", "text": "framed"}]}]}),
    );
    w.finish();
    w.feed(
        "turn_started",
        None,
        &json!({"input": [{"type": "jobs", "job_ids": ["j1"]}]}),
    );
    w.finish();
    assert_eq!(w.status().name, "");
    w.prompt("hello");
    assert_eq!(w.status().name, "hello");
}

#[test]
fn an_extension_message_first_turn_names_nothing() {
    let mut w = world();
    w.start();
    w.feed(
        "turn_started",
        None,
        &json!({"input": [{"type": "message", "source": "extension", "extension": "x", "content": [{"type": "text", "text": "an extension message"}]}]}),
    );
    w.finish();
    assert_eq!(w.status().name, "");
}

#[test]
fn a_delegate_names_its_parent_and_another_session_does_not() {
    let mut w = world();
    let mut payload = started();
    payload["parent"] = json!({"session_id": "s_99a3db1b18073e61", "delegate_id": "j1"});
    w.feed("session_started", None, &payload);
    assert_eq!(
        w.status().parent,
        Some(SessionId::parse("s_99a3db1b18073e61").expect("canonical session ID"))
    );
    let mut plain = world();
    plain.start();
    assert_eq!(plain.status().parent, None);
}

#[test]
fn a_supervised_session_started_marks_the_status_and_another_does_not() {
    let mut w = world();
    let mut payload = started();
    payload["supervised"] = json!(true);
    w.feed("session_started", None, &payload);
    assert!(w.status().supervised);
    // A resumed fold reads the same first line, so it keeps the flag.
    let mut plain = world();
    plain.start();
    assert!(!plain.status().supervised);
}

#[test]
fn the_workspace_is_the_one_session_started_records() {
    let mut w = world();
    let mut payload = started();
    payload["workspace"] = json!("/elsewhere");
    w.feed("session_started", None, &payload);
    assert_eq!(w.status().workspace, "/elsewhere");
}

#[test]
fn the_model_and_window_follow_the_preamble_and_a_switch() {
    let mut w = world();
    w.start();
    w.feed(
        "preamble_built",
        None,
        &json!({
            "reason": "start", "model": "fake/built", "context_window": 1000,
            "tool_choice": "auto", "cache_lifetime": "5m", "system_prompt": "", "tools": []
        }),
    );
    assert_eq!(w.status().model, "fake/built");
    w.feed("usage_recorded", Some("a1"), &usage("g1", 100, None));
    let fill = w.status().context.unwrap();
    assert_eq!((fill.tokens, fill.window), (105, 1000));
    let settings = |model: &str| json!({"model": model, "cache_lifetime": "5m"});
    w.feed(
        "model_changed",
        None,
        &json!({"before": settings("fake/built"), "after": settings("fake/next"), "source": "driver"}),
    );
    let s = w.status();
    assert_eq!(s.model, "fake/next");
    assert_eq!(s.context.unwrap().window, 1000);
}

#[test]
fn the_thinking_level_follows_the_preamble_and_a_switch() {
    let mut w = world();
    assert_eq!(w.status().thinking, None);
    let mut preamble = json!({
        "reason": "start", "model": "fake/m", "thinking": "high", "context_window": 1000,
        "tool_choice": "auto", "cache_lifetime": "5m", "system_prompt": "", "tools": []
    });
    w.feed("preamble_built", None, &preamble);
    assert_eq!(w.status().thinking.as_deref(), Some("high"));
    let before = json!({"model": "fake/m", "thinking": "high", "cache_lifetime": "5m"});
    let after = json!({"model": "fake/n", "thinking": "low", "cache_lifetime": "5m"});
    w.feed(
        "model_changed",
        None,
        &json!({"before": before, "after": after, "source": "driver"}),
    );
    assert_eq!(w.status().thinking.as_deref(), Some("low"));
    preamble.as_object_mut().unwrap().remove("thinking");
    w.feed("preamble_built", None, &preamble);
    assert_eq!(w.status().thinking, None);
    w.feed(
        "preamble_built",
        None,
        &json!({
            "reason": "start", "model": "fake/m", "thinking": "high", "context_window": 1000,
            "tool_choice": "auto", "cache_lifetime": "5m", "system_prompt": "", "tools": []
        }),
    );
    w.feed("model_changed", None, &json!({
        "before": before, "after": {"model": "fake/n", "cache_lifetime": "5m"}, "source": "driver"
    }));
    assert_eq!(w.status().thinking, None);
}

#[test]
fn context_needs_a_window_and_a_window_of_zero_is_none() {
    let mut w = world();
    w.start();
    w.feed("usage_recorded", Some("a1"), &usage("g1", 100, None));
    assert!(w.status().context.is_none());
    w.feed(
        "preamble_built",
        None,
        &json!({
            "reason": "start", "model": "fake/m", "context_window": 0,
            "tool_choice": "auto", "cache_lifetime": "5m", "system_prompt": "", "tools": []
        }),
    );
    assert!(w.status().context.is_none());
}

#[test]
fn only_a_session_model_reply_sets_the_context() {
    let mut w = world();
    w.start();
    w.fold = {
        let running = Arc::clone(&w.running);
        let branch = Arc::clone(&w.branch);
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            Some(1000),
            Box::new(move || running.lock().unwrap().clone()),
            Box::new(move || branch.lock().unwrap().clone()),
            Box::new(|| 0),
        )
    };
    // The reviewer's line has no action; a copy names its origin; an
    // extension's call names the extension.
    w.feed("usage_recorded", None, &usage("g1", 1, None));
    let mut copy = usage("g2", 2, None);
    copy["origin_session_id"] = json!("s_delegate");
    w.feed("usage_recorded", Some("a1"), &copy);
    let mut extension = usage("g3", 3, None);
    extension["extension"] = json!("ext");
    w.feed("usage_recorded", Some("a1"), &extension);
    assert!(w.status().context.is_none());
    w.feed("usage_recorded", Some("a1"), &usage("g4", 40, None));
    assert_eq!(w.status().context.unwrap().tokens, 45);
    // The latest wins.
    w.feed("usage_recorded", Some("a2"), &usage("g5", 7, None));
    assert_eq!(w.status().context.unwrap().tokens, 12);
    // A compaction clears it until the next reply.
    w.feed(
        "compaction_completed",
        None,
        &json!({"outcome": "completed", "tokens_before": 12}),
    );
    assert!(w.status().context.is_none());
    w.feed("usage_recorded", Some("a3"), &usage("g6", 1, None));
    assert_eq!(w.status().context.unwrap().tokens, 6);
}

#[test]
fn a_record_that_reported_no_input_tokens_never_moves_the_context() {
    let mut w = world();
    w.start();
    w.fold = {
        let running = Arc::clone(&w.running);
        let branch = Arc::clone(&w.branch);
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            Some(1000),
            Box::new(move || running.lock().unwrap().clone()),
            Box::new(move || branch.lock().unwrap().clone()),
            Box::new(|| 0),
        )
    };
    w.feed("usage_recorded", Some("a1"), &usage("g1", 500, None));
    assert_eq!(w.status().context.unwrap().tokens, 505);
    // A call that failed before its provider named a generation, and a
    // named one cut before its usage: no input tokens, output 5 each.
    w.feed(
        "usage_recorded",
        Some("a2"),
        &usage("fiber-0123456789abcdef", 0, None),
    );
    assert_eq!(w.status().context.unwrap().tokens, 505);
    w.feed("usage_recorded", Some("a3"), &usage("g3", 0, None));
    assert_eq!(w.status().context.unwrap().tokens, 505);
    // After a compaction it waits for the next record that reports its input.
    w.feed(
        "compaction_completed",
        None,
        &json!({"outcome": "completed", "tokens_before": 505}),
    );
    w.feed("usage_recorded", Some("a4"), &usage("g4", 0, None));
    assert!(w.status().context.is_none());
    w.feed("usage_recorded", Some("a5"), &usage("g5", 30, None));
    assert_eq!(w.status().context.unwrap().tokens, 35);
}

#[test]
fn a_late_correction_of_an_earlier_call_never_moves_the_context() {
    let mut w = world();
    w.start();
    w.fold = {
        let running = Arc::clone(&w.running);
        let branch = Arc::clone(&w.branch);
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            Some(1000),
            Box::new(move || running.lock().unwrap().clone()),
            Box::new(move || branch.lock().unwrap().clone()),
            Box::new(|| 0),
        )
    };
    w.feed("usage_recorded", Some("a1"), &usage("g1", 40, None));
    w.feed("usage_recorded", Some("a2"), &usage("g2", 7, None));
    assert_eq!(w.status().context.unwrap().tokens, 12);
    // `g1`'s cost settles after a newer call: the context stays the newer
    // call's.
    w.feed("usage_recorded", Some("a1"), &usage("g1", 40, Some(0.5)));
    assert_eq!(w.status().context.unwrap().tokens, 12);
    assert_eq!(w.status().spend.cost, Some(0.5));
    // After a compaction, a correction of a call before it leaves the context
    // unknown until the next reply.
    w.feed(
        "compaction_completed",
        None,
        &json!({"outcome": "completed", "tokens_before": 12}),
    );
    w.feed("usage_recorded", Some("a2"), &usage("g2", 7, Some(0.25)));
    assert!(w.status().context.is_none());
}

#[test]
fn spend_counts_every_usage_line_and_a_repeated_generation_once() {
    let mut w = world();
    w.start();
    w.feed("usage_recorded", Some("a1"), &usage("g1", 10, Some(1.0)));
    w.feed("usage_recorded", None, &usage("g2", 20, Some(2.0)));
    let mut copy = usage("g3", 30, Some(4.0));
    copy["origin_session_id"] = json!("s_delegate");
    w.feed("usage_recorded", Some("a1"), &copy);
    w.feed("usage_recorded", Some("a1"), &usage("g1", 10, Some(1.0)));
    let spend = w.status().spend;
    assert_eq!(spend.tokens.input, 60);
    assert_eq!(spend.tokens.output, 15);
    assert_eq!(spend.cost, Some(7.0));
}

#[test]
fn a_turn_streams_and_a_started_call_is_a_tool_until_it_completes() {
    let mut w = world();
    w.start();
    assert!(w.feed("turn_started", None, &prompt("go")));
    assert_eq!(w.status().state, SessionState::Streaming);
    w.feed(
        "tool_call_requested",
        Some("a1"),
        &json!({"name": "shell", "arguments": {}}),
    );
    // Requested, not started: still streaming.
    assert_eq!(w.status().state, SessionState::Streaming);
    w.feed(
        "tool_call_started",
        Some("a1"),
        &json!({"effects": [], "reversible": true}),
    );
    assert_eq!(
        w.status().state,
        SessionState::Tool {
            tool: "shell".into()
        }
    );
    w.done("a1");
    assert_eq!(w.status().state, SessionState::Streaming);
    w.finish();
    assert_eq!(w.status().state, SessionState::Idle);
}

/// A crash leaves a call started and never completed, or an approval
/// unanswered; the resumed process has neither. A process that exited
/// suspended on an approval leaves it waiting, and its turn goes on.
#[test]
fn a_resumed_process_does_not_report_the_crashed_process_s_running_call() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.call("a1", "shell");
    assert_eq!(
        w.status().state,
        SessionState::Tool {
            tool: "shell".into()
        }
    );
    assert!(w.feed(
        "fiber_started",
        None,
        &json!({"version": "0.0.1", "resumed": true})
    ));
    assert_eq!(w.status().state, SessionState::Idle);
    w.prompt("unanswered");
    w.ask("a2", "r0");
    w.feed(
        "fiber_started",
        None,
        &json!({"version": "0.0.1", "resumed": true}),
    );
    assert_eq!(w.status().state, SessionState::Idle);
    w.prompt("again");
    w.ask("a3", "r1");
    w.suspend("r1");
    w.feed(
        "fiber_started",
        None,
        &json!({"version": "0.0.1", "resumed": true}),
    );
    assert_eq!(waiting_of(&w).request_id.0, "r1");
    w.feed(
        "permission_resolved",
        Some("a3"),
        &json!({"request_id": "r1", "decision": "allow", "decided_by": "person"}),
    );
    assert_eq!(w.status().state, SessionState::Streaming);
}

/// `suspended_on` may name a request an earlier process left, so the process
/// start in between must not lose it. A later turn ends that.
#[test]
fn an_exit_suspended_on_an_earlier_process_s_request_resumes_its_turn() {
    for new_turn in [false, true] {
        let mut w = world();
        w.start();
        w.prompt("go");
        w.ask("a1", "r1");
        let started = json!({"version": "0.0.1", "resumed": true});
        w.feed("fiber_started", None, &started);
        if new_turn {
            w.prompt("again");
            w.finish();
        }
        w.suspend("r1");
        w.feed("fiber_started", None, &started);
        if new_turn {
            assert_eq!(w.status().state, SessionState::Idle);
        } else {
            assert_eq!(waiting_of(&w).request_id.0, "r1");
        }
    }
}

/// `docs/events.md`, "Resume": only a question logged `resumes: true`, raised
/// by no extension, naming exactly one started call, is raised again. Any
/// other leaves its turn cut short, whatever `suspended_on` says.
#[test]
fn a_suspended_exit_keeps_only_a_question_a_resume_raises_again() {
    let question = json!({"request_id": "q1", "kind": "confirm", "prompt": "Sure?",
        "resumes": true, "action_ids": ["a1"]});
    for (change, value, waits) in [
        ("prompt", json!("Sure?"), true),
        ("resumes", json!(false), false),
        ("extension", json!("notes"), false),
        ("action_ids", json!(["a1", "a2"]), false),
        ("action_ids", json!(["never_started"]), false),
    ] {
        let mut w = world();
        w.start();
        w.prompt("go");
        w.call("a1", "ask_user");
        w.call("a2", "shell");
        let mut asked = question.clone();
        asked[change] = value.clone();
        w.feed("interaction_requested", None, &asked);
        w.suspend("q1");
        w.feed(
            "fiber_started",
            None,
            &json!({"version": "0.0.1", "resumed": true}),
        );
        let waiting = matches!(w.status().state, SessionState::Waiting { .. });
        assert_eq!(waiting, waits, "{change}: {value}");
        if !waits {
            assert_eq!(w.status().state, SessionState::Idle, "{change}: {value}");
        }
    }
}

#[test]
fn the_latest_started_call_names_the_tool_and_an_earlier_one_returns() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.call("a1", "read");
    w.call("a2", "shell");
    assert_eq!(
        w.status().state,
        SessionState::Tool {
            tool: "shell".into()
        }
    );
    w.done("a2");
    assert_eq!(
        w.status().state,
        SessionState::Tool {
            tool: "read".into()
        }
    );
    w.done("a1");
    assert_eq!(w.status().state, SessionState::Streaming);
}

#[test]
fn a_pending_approval_outranks_a_running_call_and_a_tool_follows_its_clearing() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.call("a1", "read");
    w.feed(
        "tool_call_requested",
        Some("a2"),
        &json!({"name": "shell", "arguments": {}}),
    );
    w.ask("a2", "r1");
    let waiting = |request: &str, kind, summary: &str| SessionState::Waiting {
        waiting: Waiting {
            request_id: contract::RequestId(request.to_owned()),
            kind,
            summary: summary.to_owned(),
        },
    };
    assert_eq!(
        w.status().state,
        waiting("r1", WaitingKind::Approval, "shell")
    );
    w.allow("a2", "r1");
    assert_eq!(
        w.status().state,
        SessionState::Tool {
            tool: "read".into()
        }
    );
}

#[test]
fn an_unmatched_resolve_clears_nothing() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.feed(
        "tool_call_requested",
        Some("a1"),
        &json!({"name": "shell", "arguments": {}}),
    );
    w.ask("a1", "r1");
    w.feed(
        "permission_resolved",
        Some("a1"),
        &json!({"decision": "deny", "decided_by": "standing_rule"}),
    );
    w.allow("a1", "other");
    assert!(matches!(w.status().state, SessionState::Waiting { .. }));
    w.allow("a1", "r1");
    assert_eq!(w.status().state, SessionState::Streaming);
}

#[test]
fn two_pending_requests_name_the_earlier_and_resolving_it_names_the_other() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.feed(
        "tool_call_requested",
        Some("a1"),
        &json!({"name": "shell", "arguments": {}}),
    );
    w.feed(
        "tool_call_requested",
        Some("a2"),
        &json!({"name": "write", "arguments": {}}),
    );
    w.ask("a1", "r1");
    let first_since = w.status().since;
    w.ask("a2", "r2");
    let s = w.status();
    assert_eq!(s.since, first_since);
    let named = waiting_of(&w);
    let (request_id, summary) = (named.request_id, named.summary);
    assert_eq!((request_id.0.as_str(), summary.as_str()), ("r1", "shell"));
    // The earlier resolved first: `waiting` changes and `since` restarts.
    w.allow("a1", "r1");
    let waiting = waiting_of(&w);
    assert_eq!(
        (waiting.request_id.0.as_str(), waiting.summary.as_str()),
        ("r2", "write")
    );
    assert_eq!(w.status().since, w.ts);
}

#[test]
fn a_question_summarises_its_first_prompt_on_one_line() {
    let mut w = world();
    w.start();
    w.prompt("go");
    let waiting = waiting_of;
    w.feed(
        "interaction_requested",
        None,
        &json!({"request_id": "q1", "kind": "form", "fields": [
            {"header": "h", "question": "Which\none?", "options": []},
            {"header": "h2", "question": "Second", "options": []}
        ]}),
    );
    let got = waiting(&w);
    assert_eq!(got.kind, WaitingKind::Question);
    assert_eq!(got.summary, "Which one?");
    w.feed(
        "interaction_resolved",
        None,
        &json!({"request_id": "q1", "by": "person", "declined": true}),
    );
    assert_eq!(w.status().state, SessionState::Streaming);
    w.feed(
        "interaction_requested",
        None,
        &json!({"request_id": "q2", "kind": "confirm", "prompt": "Sure?"}),
    );
    assert_eq!(waiting(&w).summary, "Sure?");
    // An empty prompt is the tool name of the call that raised it.
    w.feed(
        "interaction_resolved",
        None,
        &json!({"request_id": "q2", "by": "person", "declined": true}),
    );
    w.feed(
        "tool_call_requested",
        Some("a1"),
        &json!({"name": "ask_user", "arguments": {}}),
    );
    w.feed(
        "interaction_requested",
        None,
        &json!({"request_id": "q3", "kind": "text_input", "prompt": "", "action_ids": ["a1"]}),
    );
    assert_eq!(waiting(&w).summary, "ask_user");
}

#[test]
fn a_retry_notice_is_retrying_until_the_next_message_or_step() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.feed("step_started", None, &json!({}));
    assert!(w.feed(
        "retry_scheduled",
        None,
        &json!({"code": "rate_limited", "attempt": 2, "delay_ms": 1, "last_attempt": 4})
    ));
    assert_eq!(w.status().state, SessionState::Retrying);
    w.feed("assistant_message_started", Some("a1"), &json!({}));
    assert_eq!(w.status().state, SessionState::Streaming);
    w.feed(
        "retry_scheduled",
        None,
        &json!({"code": "rate_limited", "attempt": 2, "delay_ms": 1, "last_attempt": 4}),
    );
    w.feed("step_started", None, &json!({}));
    assert_eq!(w.status().state, SessionState::Streaming);
    w.feed(
        "retry_scheduled",
        None,
        &json!({"code": "rate_limited", "attempt": 2, "delay_ms": 1, "last_attempt": 4}),
    );
    w.finish();
    assert_eq!(w.status().state, SessionState::Idle);
}

#[test]
fn the_four_delta_kinds_reach_the_fold_but_nothing_else_does() {
    let mut w = world();
    w.start();
    w.prompt("go");
    // An output delta is folded now: the first output writes at once.
    let delta = envelope(
        "assistant_message_delta",
        5000,
        None,
        Some("a1"),
        None,
        &json!({"text": "hi"}),
    );
    assert!(w.fold.observe(&delta));
    assert_eq!(w.status().output_at, Some(5000));
    let unknown = envelope(
        "from_the_future",
        5001,
        None,
        None,
        Some(90),
        &json!({"x": 1}),
    );
    assert!(!w.fold.observe(&unknown));
    let unreadable = envelope(
        "turn_started",
        5002,
        None,
        None,
        Some(91),
        &json!({"input": "no"}),
    );
    assert!(!w.fold.observe(&unreadable));
    assert_eq!(w.status().output_at, Some(5000));
}

/// Folds one ephemeral line stamped `ts`, as the log would stamp it; true
/// when the status changed.
fn delta_at(w: &mut World, kind: &str, ts: u64, payload: &Value) -> bool {
    w.ts = ts;
    let line = envelope(kind, ts, None, Some("a1"), None, payload);
    w.fold.observe(&line)
}

#[test]
fn output_at_writes_first_then_only_each_ten_seconds() {
    let mut w = world();
    w.start();
    w.prompt("go");
    assert_eq!(w.status().output_at, None);
    let since = w.status().since;
    // The first output writes immediately.
    assert!(delta_at(
        &mut w,
        "assistant_message_delta",
        2000,
        &json!({"text": "he"})
    ));
    assert_eq!(w.status().output_at, Some(2000));
    // Inside 10 seconds of the value last written: folded, no new status.
    assert!(!delta_at(
        &mut w,
        "assistant_message_delta",
        2000 + 9_999,
        &json!({"text": "llo"})
    ));
    assert_eq!(w.status().output_at, Some(2000));
    // Exactly 10 seconds on from the value last written: a new status.
    // Reasoning counts as output too.
    assert!(delta_at(
        &mut w,
        "reasoning_delta",
        2000 + 10_000,
        &json!({"text": "hmm"})
    ));
    assert_eq!(w.status().output_at, Some(12_000));
    // The gate runs from the value last written, not the latest candidate:
    // tool arguments count as output, 5 seconds on is too soon.
    assert!(!delta_at(
        &mut w,
        "tool_call_arguments_delta",
        12_000 + 5_000,
        &json!({"index": 0, "text": "{}"})
    ));
    assert_eq!(w.status().output_at, Some(12_000));
    assert!(delta_at(
        &mut w,
        "tool_call_arguments_delta",
        12_000 + 10_000,
        &json!({"index": 0, "text": "{}"})
    ));
    assert_eq!(w.status().output_at, Some(22_000));
    // The state key never moved, so `since` did not restart.
    assert_eq!(w.status().since, since);
}

#[test]
fn tool_output_at_writes_first_then_only_each_ten_seconds() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.call("a1", "shell");
    // Started but silent: absent before the first output.
    assert_eq!(w.status().tool_output_at, None);
    let base = w.ts;
    assert!(delta_at(
        &mut w,
        "tool_call_delta",
        base + 1,
        &json!({"text": "out"})
    ));
    assert_eq!(w.status().tool_output_at, Some(base + 1));
    assert!(!delta_at(
        &mut w,
        "tool_call_delta",
        base + 5_000,
        &json!({"text": "more"})
    ));
    assert_eq!(w.status().tool_output_at, Some(base + 1));
    assert!(delta_at(
        &mut w,
        "tool_call_delta",
        base + 1 + 10_000,
        &json!({"text": "more"})
    ));
    assert_eq!(w.status().tool_output_at, Some(base + 10_001));
}

#[test]
fn tool_output_at_clears_once_no_call_is_running() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.call("a1", "read");
    w.call("a2", "shell");
    w.ts += 1;
    let line = envelope(
        "tool_call_delta",
        w.ts,
        None,
        Some("a2"),
        None,
        &json!({"text": "out"}),
    );
    assert!(w.fold.observe(&line));
    let at = w.status().tool_output_at;
    assert_eq!(at, Some(w.ts));
    // One call done, one still running: the last output stands.
    w.done("a2");
    assert_eq!(w.status().tool_output_at, at);
    // No call running: cleared, and the state left `tool` too.
    w.done("a1");
    assert_eq!(w.status().tool_output_at, None);
    assert_eq!(w.status().state, SessionState::Streaming);
}

#[test]
fn output_at_clears_on_a_new_request_and_at_turn_boundaries() {
    let mut w = world();
    w.start();
    w.prompt("go");
    let base = w.ts;
    assert!(delta_at(
        &mut w,
        "assistant_message_delta",
        base + 1,
        &json!({"text": "hi"})
    ));
    assert_eq!(w.status().output_at, Some(base + 1));
    // A new model call is a new request: cleared even mid-turn, and the
    // retry's own first output writes immediately.
    w.feed("assistant_message_started", Some("a2"), &json!({}));
    assert_eq!(w.status().output_at, None);
    w.feed(
        "retry_scheduled",
        None,
        &json!({"code": "rate_limited", "attempt": 2, "delay_ms": 1, "last_attempt": 4}),
    );
    assert_eq!(w.status().state, SessionState::Retrying);
    assert!(delta_at(
        &mut w,
        "assistant_message_delta",
        base + 2,
        &json!({"text": "again"})
    ));
    assert_eq!(w.status().output_at, Some(base + 2));
    // The turn ending clears it; outside a live request it is absent.
    w.finish();
    assert_eq!(w.status().output_at, None);
    assert_eq!(w.status().state, SessionState::Idle);
    // The next turn starts with none.
    w.prompt("again");
    assert_eq!(w.status().output_at, None);
}

#[test]
fn repeats_counts_same_name_and_arguments_and_resets_on_change() {
    let mut w = world();
    w.start();
    w.prompt("go");
    let paris = json!({"name": "read", "arguments": {"city": "Paris"}});
    w.feed("tool_call_requested", Some("a1"), &paris);
    assert_eq!(w.status().repeats, None);
    w.feed("tool_call_requested", Some("a2"), &paris);
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(2));
    w.feed("tool_call_requested", Some("a3"), &paris);
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(3));
    // A different name resets the run.
    w.feed(
        "tool_call_requested",
        Some("a4"),
        &json!({"name": "shell", "arguments": {"city": "Paris"}}),
    );
    assert_eq!(w.status().repeats, None);
    w.feed(
        "tool_call_requested",
        Some("a5"),
        &json!({"name": "shell", "arguments": {"city": "Paris"}}),
    );
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(2));
    // The same name with different arguments resets it too.
    w.feed(
        "tool_call_requested",
        Some("a6"),
        &json!({"name": "shell", "arguments": {"city": "Lyon"}}),
    );
    assert_eq!(w.status().repeats, None);
    // The repaired form is ignored: the same as-sent arguments count.
    w.feed(
        "tool_call_requested",
        Some("a7"),
        &json!({"name": "shell", "arguments": {"days": "2"},
            "repaired": {"days": 2}, "repairs": [{"path": "/days", "fix": "string_to_number"}]}),
    );
    assert_eq!(w.status().repeats, None);
    w.feed(
        "tool_call_requested",
        Some("a8"),
        &json!({"name": "shell", "arguments": {"days": "2"}}),
    );
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(2));
    // An inner call counts like any other: the fold tracks no `ran_by`.
    w.feed(
        "tool_call_requested",
        Some("a9"),
        &json!({"name": "shell", "arguments": {"days": "2"},
            "ran_by": {"extension": "x", "outer_action_id": "a0"}}),
    );
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(3));
}

#[test]
fn repeats_compares_arguments_structurally_and_survives_turns() {
    let mut w = world();
    w.start();
    w.prompt("go");
    // A whitespace-only JSON difference parses equal: the same call.
    w.feed(
        "tool_call_requested",
        Some("a1"),
        &json!({"name": "read", "arguments": "{\"city\":\"Paris\"}"}),
    );
    assert_eq!(w.status().repeats, None);
    w.feed(
        "tool_call_requested",
        Some("a2"),
        &json!({"name": "read", "arguments": "{\"city\": \"Paris\"}"}),
    );
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(2));
    // A non-JSON string compares by bytes: an identical one counts, a
    // trailing space does not.
    w.feed(
        "tool_call_requested",
        Some("a3"),
        &json!({"name": "read", "arguments": "not json"}),
    );
    assert_eq!(w.status().repeats, None);
    w.feed(
        "tool_call_requested",
        Some("a4"),
        &json!({"name": "read", "arguments": "not json"}),
    );
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(2));
    w.feed(
        "tool_call_requested",
        Some("a5"),
        &json!({"name": "read", "arguments": "not json "}),
    );
    assert_eq!(w.status().repeats, None);
    w.feed(
        "tool_call_requested",
        Some("a6"),
        &json!({"name": "read", "arguments": "not json "}),
    );
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(2));
    // The run persists across the turn boundary: no differing call reset it.
    w.finish();
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(2));
    w.prompt("again");
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(2));
    w.feed(
        "tool_call_requested",
        Some("a7"),
        &json!({"name": "read", "arguments": "not json "}),
    );
    // `docs/events.md`, "`session_status`": `repeats` counts same-name+args runs, absent when 1.
    assert_eq!(w.status().repeats, Some(3));
}

#[test]
fn since_is_the_line_that_began_the_state_and_a_no_op_line_leaves_it() {
    let mut w = world();
    w.start();
    w.prompt("go");
    let began = w.ts;
    assert_eq!(w.status().since, began);
    // A line that leaves the state as it was.
    assert!(!w.feed("step_started", None, &json!({})));
    assert_eq!(w.status().since, began);
    w.call("a1", "read");
    let tool_began = w.ts;
    assert_eq!(w.status().since, tool_began);
    w.feed("usage_recorded", Some("a1"), &usage("g1", 1, None));
    assert_eq!(w.status().since, tool_began);
    // A tool to tool change of name restarts it.
    w.call("a2", "shell");
    assert_eq!(w.status().since, w.ts);
    w.done("a2");
    assert_eq!(w.status().since, w.ts);
}

#[test]
fn a_changed_field_is_reported_and_an_unchanged_one_is_not() {
    let mut w = world();
    w.start();
    assert!(w.feed("session_named", None, &json!({"name": "a", "by": "model"})));
    assert!(!w.feed("session_named", None, &json!({"name": "a", "by": "person"})));
    assert!(w.feed("session_named", None, &json!({"name": "b", "by": "person"})));
}

fn job_started(id: &str) -> Value {
    json!({"job_id": id, "description": "d", "output_path": "/o"})
}

fn delegate_started(id: &str) -> Value {
    json!({
        "job_id": id, "delegate_session_id": "s_d", "harness": "fiber",
        "model": "fake/m", "workspace": "/w"
    })
}

#[test]
fn jobs_run_after_a_turn_and_the_state_flips_with_no_turn_running() {
    let mut w = world();
    w.start();
    w.live();
    assert_eq!(w.status().state, SessionState::Idle);
    *w.running.lock().unwrap() = vec![job("j1")];
    assert!(w.feed("job_started", None, &job_started("j1")));
    let s = w.status();
    assert_eq!((s.state, s.jobs, s.delegates), (SessionState::Jobs, 1, 0));
    w.running.lock().unwrap().clear();
    w.feed(
        "job_completed",
        None,
        &json!({"job_id": "j1", "status": "completed"}),
    );
    let s = w.status();
    assert_eq!((s.state, s.jobs), (SessionState::Idle, 0));
}

#[test]
fn a_turn_in_flight_outranks_jobs_and_ends_in_jobs_when_one_runs() {
    let mut w = world();
    w.start();
    w.live();
    *w.running.lock().unwrap() = vec![job("j1")];
    w.prompt("go");
    assert_eq!(w.status().state, SessionState::Streaming);
    w.finish();
    assert_eq!(w.status().state, SessionState::Jobs);
}

#[test]
fn delegates_are_counted_apart_from_jobs() {
    let mut w = world();
    w.start();
    w.live();
    *w.running.lock().unwrap() = vec![job("j1"), job("j2")];
    w.feed("job_started", None, &job_started("j1"));
    w.feed("delegate_started", None, &delegate_started("j2"));
    w.feed("job_started", None, &job_started("j2"));
    let s = w.status();
    assert_eq!((s.jobs, s.delegates), (1, 1));
    // Only a delegate running: the state is still `jobs`.
    *w.running.lock().unwrap() = vec![job("j2")];
    w.feed(
        "job_completed",
        None,
        &json!({"job_id": "j1", "status": "completed"}),
    );
    let s = w.status();
    assert_eq!((s.state, s.jobs, s.delegates), (SessionState::Jobs, 0, 1));
    w.feed(
        "delegate_finished",
        None,
        &json!({
            "job_id": "j2", "text": "",
            "usage": {"tokens": {"input": 0, "cache_read": 0, "cache_write": {}, "output": 0},
                      "cost": 0.0, "subscription_cost": 0.0}
        }),
    );
    let s = w.status();
    assert_eq!((s.jobs, s.delegates), (1, 0));
}

#[test]
fn a_delegate_is_dropped_on_its_end_even_without_its_finish() {
    // An orphaned delegate resumed without its finish leaves no
    // `delegate_finished`: its bare `job_completed` still removes it.
    let mut w = world();
    w.start();
    w.live();
    *w.running.lock().unwrap() = vec![job("j2")];
    w.feed("delegate_started", None, &delegate_started("j2"));
    assert_eq!(w.status().delegates, 1);
    w.feed(
        "job_completed",
        None,
        &json!({"job_id": "j2", "status": "completed"}),
    );
    assert_eq!(w.status().delegates, 0);
}

#[test]
fn history_is_folded_without_reading_the_jobs_or_the_branch_until_live() {
    let mut w = world();
    *w.running.lock().unwrap() = vec![job("j1")];
    *w.branch.lock().unwrap() = Some(Git {
        branch: Some("main".into()),
    });
    *w.count.lock().unwrap() = 2;
    w.start();
    w.prompt("go");
    w.feed("job_started", None, &job_started("j1"));
    w.finish();
    let s = w.status();
    assert_eq!((s.state, s.jobs, s.git), (SessionState::Idle, 0, None));
    assert_eq!((s.clients, *w.reads.lock().unwrap()), (0, 0));
    w.live();
    let s = w.status();
    assert_eq!((s.state, s.jobs), (SessionState::Jobs, 1));
    assert_eq!(s.clients, 2);
    assert_eq!(
        s.git,
        Some(Git {
            branch: Some("main".into())
        })
    );
}

#[test]
fn a_clients_line_reads_the_count_and_leaves_since() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.live();
    let since = w.status().since;
    *w.count.lock().unwrap() = 2;
    w.ts += 1;
    let line = envelope("clients", w.ts, None, None, None, &json!({"count": 2}));
    assert!(w.fold.observe(&line));
    let s = w.status();
    assert_eq!(s.clients, 2);
    assert_eq!(s.since, since);
    // The same count again changes nothing.
    w.ts += 1;
    let line = envelope("clients", w.ts, None, None, None, &json!({"count": 2}));
    assert!(!w.fold.observe(&line));
}

/// Runs a live observer whose second `read_clients` signals it is held and
/// waits for the release, appends one `clients` line per entry of `counts`
/// while it is held, then folds one more durable line and stops. Returns
/// every `session_status` payload a second watcher saw.
#[track_caller]
fn session_statuses_with_a_held_clients_read(counts: &[u32]) -> Vec<Value> {
    use contract::events::{Clients, Empty, Event, EventKind, InputItem, TurnStarted};
    use contract::shapes::{ContentPart, Origin, Sender};
    use contract::{CommandId, TurnId};

    let root = fakes::TempDir::new("status-clients-settled");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let mut seen = log.watch();
    let weak = Arc::downgrade(&log);
    let (held, observer_held) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let held_read = Mutex::new(Some((held, released)));
    let calls = Mutex::new(0u32);
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(Vec::new),
            Box::new(|| None),
            Box::new(move || {
                let hold = {
                    let mut calls = calls.lock().unwrap();
                    *calls += 1;
                    *calls == 2
                };
                if hold && let Some((held, released)) = held_read.lock().unwrap().take() {
                    held.send(()).unwrap();
                    // The test's own wait fails first and drops the sender, which releases this hold.
                    released.recv().unwrap();
                }
                super::clients_of(&weak)
            }),
        ),
    )
    .expect("an observer");
    let turn = Some(TurnId("t_1".into()));
    log.append(
        &Event::TurnStarted(TurnStarted {
            input: vec![InputItem::Message {
                content: vec![ContentPart::Text { text: "go".into() }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: Some(CommandId("c_1".into())),
                },
                git: None,
                changed_by: None,
            }],
        }),
        turn.clone(),
        None,
    )
    .unwrap();
    Deadline::after(DEADLINE)
        .recv(&observer_held)
        .expect("the observer is held");
    // The attach, then the stream_closed detach, land while the read is held.
    for count in counts {
        log.append(&Event::Clients(Clients { count: *count }), None, None)
            .unwrap();
    }
    release.send(()).unwrap();
    // One more durable line, so the observer folds again after the release.
    log.append(&Event::StepStarted(Empty {}), turn.clone(), None)
        .unwrap();

    status.signal();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        status.join().unwrap();
        done_tx.send(()).unwrap();
    });
    Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("the observer ended");

    let mut statuses = Vec::new();
    while let Ok(Some(line)) = seen.try_recv() {
        if line.kind() == EventKind::SessionStatus {
            statuses.push(Value::Object(line.payload));
        }
    }
    statuses
}

#[test]
fn a_settled_clients_count_emits_no_status_line() {
    // Red if the fold takes the line's own count instead of the settled one.
    let statuses = session_statuses_with_a_held_clients_read(&[1, 0]);
    assert!(
        statuses.iter().all(|s| s["clients"] != json!(1)),
        "no session_status carries the unsettled count: {statuses:?}"
    );
    assert_eq!(statuses.last().unwrap()["clients"], json!(0));
}

#[test]
fn a_held_clients_count_of_one_emits_a_status_line() {
    // The companion that proves the harness above can see a 1 while it is held.
    let statuses = session_statuses_with_a_held_clients_read(&[1]);
    assert!(
        statuses.iter().any(|s| s["clients"] == json!(1)),
        "a session_status carries the held count: {statuses:?}"
    );
}

#[test]
fn the_count_is_read_from_live_on_a_line_but_not_on_a_delta() {
    let mut w = world();
    *w.count.lock().unwrap() = 3;
    w.start();
    w.prompt("go");
    assert_eq!(w.status().clients, 0);
    assert_eq!(*w.reads.lock().unwrap(), 0);
    w.live();
    assert_eq!(w.status().clients, 3);
    *w.count.lock().unwrap() = 1;
    assert!(w.feed("step_started", None, &json!({})));
    assert_eq!(w.status().clients, 1);
    let reads = *w.reads.lock().unwrap();
    let delta = envelope(
        "assistant_message_delta",
        5000,
        None,
        Some("a1"),
        None,
        &json!({"text": "hi"}),
    );
    // The delta is folded, but the count is not re-read for it.
    assert!(w.fold.observe(&delta));
    assert_eq!(w.status().output_at, Some(5000));
    assert_eq!(*w.reads.lock().unwrap(), reads);
}

#[test]
fn project_is_the_session_directorys_grandparent() {
    use std::path::Path;
    assert_eq!(
        log::project_of(Path::new("/h/projects/-a-b/sessions/s_0123456789abcdef")),
        "-a-b"
    );
    assert_eq!(log::project_of(Path::new("/s_0123456789abcdef")), "");
    let mut w = world();
    w.fold = Fold::new(
        "-p".to_owned(),
        "/w".to_owned(),
        "fake/m".to_owned(),
        None,
        {
            let running = Arc::clone(&w.running);
            Box::new(move || running.lock().unwrap().clone())
        },
        {
            let branch = Arc::clone(&w.branch);
            Box::new(move || branch.lock().unwrap().clone())
        },
        {
            let (count, reads) = (Arc::clone(&w.count), Arc::clone(&w.reads));
            Box::new(move || {
                *reads.lock().unwrap() += 1;
                *count.lock().unwrap()
            })
        },
    );
    assert_eq!(w.status().project, "-p");
    w.start();
    w.prompt("go");
    w.live();
    assert_eq!(w.status().project, "-p");
}

/// A lagging status watcher drops the `clients` line, but the fold reads
/// the latest count at the next durable line it folds while live, so the
/// count shows in `session_status` by the next durable line at the latest.
/// The hold is in the count reader's second call, which returns the value
/// it read before the hold, so neither `go_live` nor the held line can
/// supply the 2: only a later durable line can.
#[test]
fn a_dropped_clients_line_is_read_at_the_next_durable_line() {
    use contract::events::{
        Clients, Empty, Event, InputItem, TurnCompleted, TurnOutcome, TurnStarted,
    };
    use contract::shapes::{ContentPart, Origin, Sender};
    use contract::{CommandId, TurnId};

    let root = fakes::TempDir::new("status-clients-lag");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let weak = Arc::downgrade(&log);
    let (held, observer_held) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let held_read = Mutex::new(Some((held, released)));
    let calls = Mutex::new(0u32);
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(Vec::new),
            Box::new(|| None),
            Box::new(move || {
                let mut calls = calls.lock().unwrap();
                *calls += 1;
                match *calls {
                    1 => super::clients_of(&weak),
                    2 => {
                        let seen = super::clients_of(&weak);
                        if let Some((held, released)) = held_read.lock().unwrap().take() {
                            held.send(()).unwrap();
                            // The test's own wait fails first and drops the sender, which releases this hold.
                            released.recv().unwrap();
                        }
                        seen
                    }
                    _ => super::clients_of(&weak),
                }
            }),
        ),
    )
    .expect("an observer");
    let turn = Some(TurnId("t_1".into()));
    log.append(
        &Event::TurnStarted(TurnStarted {
            input: vec![InputItem::Message {
                content: vec![ContentPart::Text { text: "go".into() }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: Some(CommandId("c_1".into())),
                },
                git: None,
                changed_by: None,
            }],
        }),
        turn.clone(),
        None,
    )
    .unwrap();
    Deadline::after(DEADLINE)
        .recv(&observer_held)
        .expect("the observer is held");
    // More lines than a watcher's queue holds: the rest are dropped.
    for _ in 0..2_000 {
        log.append(&Event::StepStarted(Empty {}), turn.clone(), None)
            .unwrap();
    }
    log.append(&Event::Clients(Clients { count: 2 }), None, None)
        .unwrap();
    log.append(
        &Event::TurnCompleted(TurnCompleted {
            outcome: TurnOutcome::Completed,
            error: None,
            questions: None,
        }),
        turn,
        None,
    )
    .unwrap();

    status.signal();
    release.send(()).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        status.join().unwrap();
        done_tx.send(()).unwrap();
    });
    Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("the observer ended");

    // The log keeps the latest status it was handed.
    let last = log.latest("session_status").expect("a session_status");
    assert_eq!(last.payload["clients"], json!(2));
    assert_eq!(last.payload["state"], "idle");
}

#[test]
fn the_branch_is_read_at_each_turn_start_and_a_change_is_a_change() {
    let mut w = world();
    w.start();
    *w.branch.lock().unwrap() = Some(Git {
        branch: Some("main".into()),
    });
    w.live();
    assert_eq!(
        w.status().git,
        Some(Git {
            branch: Some("main".into())
        })
    );
    w.prompt("one");
    w.finish();
    *w.branch.lock().unwrap() = Some(Git { branch: None });
    assert!(w.feed("turn_started", None, &prompt("two")));
    assert_eq!(w.status().git, Some(Git { branch: None }));
    *w.branch.lock().unwrap() = None;
    w.finish();
    assert_eq!(w.status().git, Some(Git { branch: None }));
    w.feed("turn_started", None, &prompt("three"));
    assert_eq!(w.status().git, None);
}

/// A running observer held on its first jobs read while the log is written
/// past its queue's capacity and the stop line is queued: released, it still
/// folds the lines the queue dropped, since the kept stop line comes ahead of
/// them, so the last status is the final one. The observer signals that it
/// is held, and the test releases it only after the stop line is queued.
#[test]
fn a_lagging_observer_folds_every_written_line_before_it_stops() {
    use contract::events::{
        Empty, Event, InputItem, TurnCompleted, TurnOutcome, TurnStarted, UsageRecorded,
    };
    use contract::shapes::{ContentPart, Origin, Sender, Tokens};
    use contract::{CommandId, GenerationId, TurnId};

    let root = fakes::TempDir::new("status-lag");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let (held, observer_held) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let held_read = Mutex::new(Some((held, released)));
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(move || {
                if let Some((held, released)) = held_read.lock().unwrap().take() {
                    held.send(()).unwrap();
                    // The test's own wait fails first and drops the sender, which releases this hold.
                    released.recv().unwrap();
                }
                Vec::new()
            }),
            Box::new(|| None),
            Box::new(|| 0),
        ),
    )
    .expect("an observer");
    Deadline::after(DEADLINE)
        .recv(&observer_held)
        .expect("the observer is held");
    let turn = Some(TurnId("t_1".into()));
    let append = |event: Event| log.append(&event, turn.clone(), None).unwrap();
    append(Event::TurnStarted(TurnStarted {
        input: vec![InputItem::Message {
            content: vec![ContentPart::Text { text: "go".into() }],
            sender: Sender {
                origin: Origin::Driver,
                command_id: Some(CommandId("c_1".into())),
            },
            git: None,
            changed_by: None,
        }],
    }));
    // More lines than a watcher's queue holds: the rest are dropped.
    for _ in 0..2_000 {
        append(Event::StepStarted(Empty {}));
    }
    append(Event::UsageRecorded(UsageRecorded {
        generation_id: GenerationId("g_1".into()),
        model: "fake/m".into(),
        tokens: Tokens {
            input: 10,
            cache_read: 0,
            cache_write: std::collections::BTreeMap::new(),
            output: 3,
        },
        web_searches: None,
        cost: Some(1.5),
        subscription: None,
        extension: None,
        origin_session_id: None,
        reviewer: None,
        warming: None,
        input_bytes: 1,
        input_media: None,
    }));
    append(Event::TurnCompleted(TurnCompleted {
        outcome: TurnOutcome::Completed,
        error: None,
        questions: None,
    }));

    status.signal();
    release.send(()).unwrap();
    status.join().unwrap();

    // The log keeps the latest status it was handed.
    let last = log.latest("session_status").expect("a session_status");
    assert_eq!(last.payload["state"], "idle");
    assert_eq!(last.payload["name"], "go");
    assert_eq!(last.payload["spend"]["cost"], 1.5);
    assert_eq!(last.payload["spend"]["tokens"]["input"], 10);
}

/// An ephemeral retry notice is what `retrying` is read from, and an
/// output delta is what `output_at` is read from. Any other ephemeral line
/// changes nothing.
#[test]
fn an_ephemeral_retry_notice_and_an_output_delta_are_read() {
    let mut w = world();
    w.start();
    w.prompt("go");
    let ephemeral = |kind: &str, payload: &Value| envelope(kind, 99, None, None, None, payload);
    let delta = ephemeral("assistant_message_delta", &json!({"text": "hi"}));
    assert!(w.fold.observe(&delta));
    assert_eq!(w.status().state, SessionState::Streaming);
    assert_eq!(w.status().output_at, Some(99));
    let held = ephemeral("job_delta", &json!({"job_id": "j1"}));
    assert!(!w.fold.observe(&held));
    assert_eq!(w.status().output_at, Some(99));
    let retry = ephemeral(
        "retry_scheduled",
        &json!({"code": "rate_limited", "attempt": 2, "delay_ms": 1000, "last_attempt": 4}),
    );
    assert!(w.fold.observe(&retry));
    assert_eq!(w.status().state, SessionState::Retrying);
    w.feed("assistant_message_started", None, &json!({}));
    assert_eq!(w.status().state, SessionState::Streaming);
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[test]
fn a_branch_read_returns_while_an_outside_process_holds_stdout() {
    const CHILD: &str = "FIBER_LOOP_BRANCH_PIPE_HOLDER_CHILD";
    const STUB_MODE: &str = "FIBER_LOOP_BRANCH_STUB_MODE";
    const READY: &str = "FIBER_LOOP_BRANCH_PIPE_HOLDER_READY";
    const STARTED: &str = "FIBER_LOOP_BRANCH_PIPE_HOLDER_STARTED";
    const RELEASE: &str = "FIBER_LOOP_BRANCH_PIPE_HOLDER_RELEASE";
    const WORKSPACE: &str = "FIBER_LOOP_BRANCH_PIPE_HOLDER_WORKSPACE";

    if std::env::var(CHILD).is_ok() {
        let ready_path = std::path::PathBuf::from(std::env::var(READY).unwrap());
        let ready = fakes::children::Ready::at(&ready_path, &|| fakes::MUST_SUCCEED_WITHIN);
        let workspace = std::path::PathBuf::from(std::env::var(WORKSPACE).unwrap());
        let clock = fakes::clock::FakeClock::with_sleep(Sleep::Waits);
        let clock_started = clock.now();
        let (branch, (git_group, outside_group, git_watchdog, outside_watchdog)) =
            branch_with_clock(
                workspace,
                Arc::new(super::GitChild::default()),
                Arc::clone(&clock),
                Deadline::after(fakes::MUST_SUCCEED_WITHIN),
                || {
                    let git_group = ready.wait(Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
                    let outside_group = ready.wait(Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
                    let git_watchdog = fakes::Watchdog::group(git_group);
                    let outside_watchdog = fakes::Watchdog::group(outside_group);
                    let release_path = std::path::PathBuf::from(std::env::var(RELEASE).unwrap());
                    fakes::within(
                        "the stub to open its release gate",
                        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
                        move || {
                            let mut release = std::fs::OpenOptions::new()
                                .write(true)
                                .open(release_path)
                                .unwrap();
                            std::io::Write::write_all(&mut release, b"exit\n").unwrap();
                        },
                    );
                    // Its outside holder reports only after the shell exits.
                    let exited_shell = ready.wait(Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
                    assert_eq!(
                        exited_shell, git_group,
                        "the held-stdout stub reports its shell's exit"
                    );
                    (git_group, outside_group, git_watchdog, outside_watchdog)
                },
                "the branch read while stdout is held",
            );
        assert!(
            clock.now().saturating_duration_since(clock_started) <= super::GIT_BRANCH_BOUND,
            "the branch read stayed within its fake-clock bound"
        );
        assert_eq!(
            branch,
            Some(Git {
                branch: Some("branch-from-stub".to_owned())
            })
        );
        assert!(
            fakes::group_empties(git_group, Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
            "the git process group is empty after the branch read"
        );
        match fakes::kill_group(outside_group, "KILL") {
            Ok(_) | Err(_) => {}
        }
        assert!(
            fakes::group_empties(outside_group, Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
            "the outside stdout holder is gone"
        );
        git_watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        outside_watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        return;
    }

    fakes::within(
        "a_branch_read_returns_while_an_outside_process_holds_stdout",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        || {
            let root = fakes::TempDir::new("status-git-pipe-holder");
            let workspace = root.path().join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let ready = root.path().join("ready.fifo");
            let started = root.path().join("started.fifo");
            let release = root.path().join("release.fifo");
            fakes::fifo(&ready);
            fakes::fifo(&started);
            fakes::fifo(&release);
            let fixture_dir = super::status_git_fixture_dir();
            let path = format!(
                "{}:{}",
                fixture_dir.to_str().unwrap(),
                std::env::var("PATH").unwrap_or_default()
            );
            let name = module_path!().split_once("::").unwrap().1;
            let out = fakes::rerun_prepared(
                &format!("{name}::a_branch_read_returns_while_an_outside_process_holds_stdout"),
                &[
                    (CHILD, "1"),
                    (STUB_MODE, "held_stdout"),
                    (READY, ready.to_str().unwrap()),
                    (STARTED, started.to_str().unwrap()),
                    (RELEASE, release.to_str().unwrap()),
                    (WORKSPACE, workspace.to_str().unwrap()),
                    ("PATH", path.as_str()),
                ],
                Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
                |_| {},
            );
            assert!(
                out.status.success(),
                "the branch read must return while stdout is held:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        },
    );
}

#[test]
fn a_branch_read_returns_none_at_its_bound_when_git_never_exits() {
    const CHILD: &str = "FIBER_LOOP_BRANCH_NEVER_EXITS_CHILD";
    const STUB_MODE: &str = "FIBER_LOOP_BRANCH_STUB_MODE";
    const READY: &str = "FIBER_LOOP_BRANCH_NEVER_EXITS_READY";
    const WORKSPACE: &str = "FIBER_LOOP_BRANCH_NEVER_EXITS_WORKSPACE";

    if std::env::var(CHILD).is_ok() {
        let ready_path = std::path::PathBuf::from(std::env::var(READY).unwrap());
        let ready = fakes::children::Ready::at(&ready_path, &|| fakes::MUST_SUCCEED_WITHIN);
        let workspace = std::path::PathBuf::from(std::env::var(WORKSPACE).unwrap());
        let clock = fakes::clock::FakeClock::with_sleep(Sleep::Waits);
        let clock_started = clock.now();
        let (branch, (git_group, watchdog)) = branch_with_clock(
            workspace,
            Arc::new(super::GitChild::default()),
            Arc::clone(&clock),
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            || {
                let git_group = ready.wait(Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
                (git_group, fakes::Watchdog::group(git_group))
            },
            "the branch probe to time out",
        );
        assert_eq!(super::GIT_BRANCH_BOUND, Duration::from_secs(2));
        assert_eq!(
            clock.now().saturating_duration_since(clock_started),
            super::GIT_BRANCH_BOUND,
            "the git probe returned at its injected-clock bound"
        );
        assert_eq!(branch, None);
        assert!(fakes::group_empties(
            git_group,
            Deadline::after(fakes::MUST_SUCCEED_WITHIN)
        ));
        watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
        return;
    }

    fakes::within(
        "a_branch_read_returns_none_at_its_bound_when_git_never_exits",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        || {
            let root = fakes::TempDir::new("status-git-never-exits");
            let workspace = root.path().join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let ready = root.path().join("ready.fifo");
            fakes::fifo(&ready);
            let fixture_dir = super::status_git_fixture_dir();
            let path = format!(
                "{}:{}",
                fixture_dir.to_str().unwrap(),
                std::env::var("PATH").unwrap_or_default()
            );
            let name = module_path!().split_once("::").unwrap().1;
            let out = fakes::rerun_prepared(
                &format!("{name}::a_branch_read_returns_none_at_its_bound_when_git_never_exits"),
                &[
                    (CHILD, "1"),
                    (STUB_MODE, "never_exits"),
                    (READY, ready.to_str().unwrap()),
                    (WORKSPACE, workspace.to_str().unwrap()),
                    ("PATH", path.as_str()),
                ],
                Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
                |_| {},
            );
            assert!(
                out.status.success(),
                "the bounded branch probe must return None:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        },
    );
}

/// The branch read: none outside a repository, the branch's name on one,
/// and a detached head as a `null` branch.
#[test]
fn the_branch_is_read_from_git_and_a_detached_head_is_null() {
    let root = fakes::TempDir::new("status-git");
    let plain = root.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let git_child = Arc::new(super::GitChild::default());
    assert_eq!(branch_with_system_clock(&plain, &git_child), None);

    let repo = root.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "trunk"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
    assert_eq!(
        branch_with_system_clock(&repo, &git_child),
        Some(Git {
            branch: Some("trunk".into())
        })
    );
    git(&repo, &["checkout", "-q", "--detach"]);
    assert_eq!(
        branch_with_system_clock(&repo, &git_child),
        Some(Git { branch: None })
    );
}

#[test]
fn the_branch_is_read_before_the_first_commit() {
    let root = fakes::TempDir::new("status-git-unborn");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "trunk"]);
    let git_child = Arc::new(super::GitChild::default());
    assert_eq!(
        branch_with_system_clock(&repo, &git_child),
        Some(Git {
            branch: Some("trunk".into())
        })
    );
}

#[test]
fn a_stopped_git_reader_does_not_spawn_a_child() {
    let root = fakes::TempDir::new("status-git-stopped");
    let marker = root.path().join("started");
    let git_child = super::GitChild::default();
    git_child.stop();

    let mut command = std::process::Command::new("/bin/sh");
    command
        .args(["-c", "printf started > \"$1\"", "git"])
        .arg(&marker);
    let clock = fakes::clock::FakeClock::new();
    assert!(
        git_child
            .output(&mut command, super::GIT_BRANCH_BOUND, clock.as_ref())
            .is_none()
    );
    assert!(!marker.exists(), "a stopped reader starts no git child");
}

#[test]
fn stopping_mid_git_read_returns_at_the_bound_and_reaps_the_child() {
    use std::fs::OpenOptions;
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;
    use std::sync::mpsc;

    let root = fakes::TempDir::new("status-git-stop-mid-read");
    let fifo = root.path().join("held");
    let pid_file = root.path().join("pid");
    fakes::fifo(&fifo);
    let watchdog = fakes::Watchdog::matching(&pid_file.to_string_lossy());
    let git_child = Arc::new(super::GitChild::default());
    let reader_git_child = Arc::clone(&git_child);
    let git_clock = fakes::clock::FakeClock::with_sleep(Sleep::Waits);
    let clock_started = git_clock.now();
    let reader_clock = Arc::clone(&git_clock);
    let reader_fifo = fifo.clone();
    let reader_pid_file = pid_file.clone();
    let (read_done_tx, read_done_rx) = mpsc::channel();
    let branch = Box::new(move || {
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "exec 3< \"$1\"; printf '%s\\n' \"$$\" > \"$2\"; read -r _ <&3; printf 'trunk\\n'",
                "git",
            ])
            .arg(&reader_fifo)
            .arg(&reader_pid_file)
            .process_group(0);
        let result =
            reader_git_child.output(&mut command, super::GIT_BRANCH_BOUND, reader_clock.as_ref());
        match read_done_tx.send(()) {
            Ok(()) | Err(_) => {}
        }
        let output = result?;
        if !output.status.success() {
            return None;
        }
        Some(Git {
            branch: Some(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
        })
    });
    let root_path = root.path();
    let log = Arc::new(
        log::Log::create(
            root_path,
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let mut fold = Fold::new(
        "-w".to_owned(),
        root.path().to_string_lossy().into_owned(),
        "fake/m".to_owned(),
        None,
        Box::new(Vec::new),
        branch,
        Box::new(|| 0),
    );
    fold.git_child = Arc::clone(&git_child);
    let status = super::start(&log, fold).expect("an observer");

    let (writer_tx, writer_rx) = mpsc::channel();
    let writer_fifo = fifo.clone();
    let opener = std::thread::spawn(move || {
        let writer = OpenOptions::new().write(true).open(writer_fifo).unwrap();
        writer_tx.send(writer).unwrap();
    });
    let _writer = Deadline::after(WAIT).recv_or_fail(&writer_rx, "the held git read");
    opener.join().unwrap();
    let pid_file_for_wait = pid_file.clone();
    fakes::wait_until(
        "the git child to reach its held read",
        Deadline::after(WAIT),
        move || {
            std::fs::read_to_string(&pid_file_for_wait)
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok())
                .is_some()
        },
    );
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();

    let (stopped_tx, stopped_rx) = mpsc::channel();
    let stopper = std::thread::spawn(move || {
        status.stop().unwrap();
        stopped_tx.send(()).unwrap();
    });
    advance_git_clock_until(
        &git_clock,
        Deadline::after(WAIT),
        &stopped_rx,
        "Status::stop with a held git child",
    );
    fakes::within(
        "the Status::stop thread",
        Deadline::after(WAIT),
        move || stopper.join().unwrap(),
    );
    Deadline::after(WAIT).recv_or_fail(&read_done_rx, "the stopped git reader to finish");
    assert_eq!(
        git_clock.now().saturating_duration_since(clock_started),
        super::GIT_BRANCH_BOUND,
        "the blocked git read ended at its bound"
    );
    assert!(
        !fakes::group_alive(pid),
        "Status::stop reaped the git child and left its process group empty"
    );
    watchdog.stand_down(Deadline::after(WAIT));
}

#[test]
fn dropping_the_watched_log_bounds_and_reaps_a_held_git_child_before_status_stop() {
    use std::fs::OpenOptions;
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;
    use std::sync::mpsc;

    let root = fakes::TempDir::new("status-git-observer-drop");
    let fifo = root.path().join("held");
    let pid_file = root.path().join("pid");
    fakes::fifo(&fifo);
    let watchdog = fakes::Watchdog::matching(&pid_file.to_string_lossy());
    let git_child = Arc::new(super::GitChild::default());
    let reader_git_child = Arc::clone(&git_child);
    let git_clock = fakes::clock::FakeClock::with_sleep(Sleep::Waits);
    let clock_started = git_clock.now();
    let reader_clock = Arc::clone(&git_clock);
    let reader_fifo = fifo.clone();
    let reader_pid_file = pid_file.clone();
    let (read_done_tx, read_done_rx) = mpsc::channel();
    let branch = Box::new(move || {
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "exec 3< \"$1\"; printf '%s\\n' \"$$\" > \"$2\"; read -r _ <&3; printf 'trunk\\n'",
                "git",
            ])
            .arg(&reader_fifo)
            .arg(&reader_pid_file)
            .process_group(0);
        let result =
            reader_git_child.output(&mut command, super::GIT_BRANCH_BOUND, reader_clock.as_ref());
        match read_done_tx.send(()) {
            Ok(()) | Err(_) => {}
        }
        let output = result?;
        output.status.success().then(|| Git {
            branch: Some(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
        })
    });
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let mut fold = Fold::new(
        "-w".to_owned(),
        root.path().to_string_lossy().into_owned(),
        "fake/m".to_owned(),
        None,
        Box::new(Vec::new),
        branch,
        Box::new(|| 0),
    );
    fold.git_child = Arc::clone(&git_child);
    let status = super::start(&log, fold).expect("an observer");

    let (writer_tx, writer_rx) = mpsc::channel();
    let writer_fifo = fifo.clone();
    let opener = std::thread::spawn(move || {
        let writer = OpenOptions::new().write(true).open(writer_fifo).unwrap();
        writer_tx.send(writer).unwrap();
    });
    let _writer = Deadline::after(WAIT).recv_or_fail(&writer_rx, "the held git read");
    opener.join().unwrap();
    let pid_file_for_wait = pid_file.clone();
    fakes::wait_until(
        "the git child to reach its held read",
        Deadline::after(WAIT),
        move || {
            std::fs::read_to_string(&pid_file_for_wait)
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok())
                .is_some()
        },
    );
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();

    // Ending the log ends the observer independently of Status::stop.
    drop(log);
    advance_git_clock_until(
        &git_clock,
        Deadline::after(WAIT),
        &read_done_rx,
        "the reader to finish after the observer dropped",
    );
    assert_eq!(
        git_clock.now().saturating_duration_since(clock_started),
        super::GIT_BRANCH_BOUND,
        "the held git read ended at its bound"
    );
    assert!(
        !fakes::group_alive(pid),
        "the observer drop reaped the bounded git child"
    );
    fakes::within(
        "Status::stop after observer drop",
        Deadline::after(WAIT),
        move || status.stop().unwrap(),
    );
    watchdog.stand_down(Deadline::after(WAIT));
}

/// `Status::stop` returns only after the observer thread ended, having
/// folded every line already written: the observer owns a sender, so
/// `stop` returning means it was dropped.
#[test]
fn stop_returns_after_the_observer_folded_what_was_written() {
    use contract::events::{Event, InputItem, TurnCompleted, TurnOutcome, TurnStarted};
    use contract::shapes::{ContentPart, Origin, Sender};
    use contract::{CommandId, TurnId};

    let root = fakes::TempDir::new("status-stop");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let (held, observer_held) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let held_read = Mutex::new(Some((held, released)));
    let (exit_tx, exit_rx) = std::sync::mpsc::channel::<()>();
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(move || {
                let _owned = &exit_tx;
                if let Some((held, released)) = held_read.lock().unwrap().take() {
                    held.send(()).unwrap();
                    released.recv().unwrap();
                }
                Vec::new()
            }),
            Box::new(|| None),
            Box::new(|| 0),
        ),
    )
    .expect("an observer");
    Deadline::after(DEADLINE)
        .recv(&observer_held)
        .expect("the observer is held");
    let turn = Some(TurnId("t_1".into()));
    log.append(
        &Event::TurnStarted(TurnStarted {
            input: vec![InputItem::Message {
                content: vec![ContentPart::Text { text: "go".into() }],
                sender: Sender {
                    origin: Origin::Driver,
                    command_id: Some(CommandId("c_1".into())),
                },
                git: None,
                changed_by: None,
            }],
        }),
        turn.clone(),
        None,
    )
    .unwrap();
    log.append(
        &Event::TurnCompleted(TurnCompleted {
            outcome: TurnOutcome::Completed,
            error: None,
            questions: None,
        }),
        turn,
        None,
    )
    .unwrap();
    // `stop` runs on a worker so the test can prove it joined the thread:
    // the observer owns a sender, so `stop` returning means it was dropped.
    let (done_tx, done) = std::sync::mpsc::channel::<Result<(), std::sync::mpsc::TryRecvError>>();
    let _stopper = std::thread::spawn(move || {
        status.stop().unwrap();
        done_tx.send(exit_rx.try_recv()).unwrap();
    });
    release.send(()).unwrap();
    let that = Deadline::after(DEADLINE)
        .recv(&done)
        .expect("stop returned");
    assert_eq!(
        that,
        Err(std::sync::mpsc::TryRecvError::Disconnected),
        "stop returned before the observer thread ended"
    );
    let last = log.latest("session_status").expect("a session_status");
    assert_eq!(last.payload["state"], "idle");
    assert_eq!(last.payload["name"], "go");
}

fn offer_items(n: usize) -> Value {
    let item = json!({"kind": "mcp_server", "name": "db", "hash": "h", "required": false,
        "summary": "MCP server: db"});
    Value::Array(vec![item; n])
}

impl World {
    fn offer(&mut self, request: &str, items: usize) {
        self.feed(
            "repository_code_offered",
            None,
            &json!({"request_id": request, "items": offer_items(items)}),
        );
    }

    fn resolve_offer(&mut self, request: &str) {
        self.feed(
            "repository_code_resolved",
            None,
            &json!({"request_id": request, "decisions": []}),
        );
    }

    fn preamble(&mut self) {
        self.feed(
            "preamble_built",
            None,
            &json!({
                "reason": "start", "model": "fake/built", "context_window": 1000,
                "tool_choice": "auto", "cache_lifetime": "5m", "system_prompt": "", "tools": []
            }),
        );
    }
}

#[test]
fn an_offer_waits_with_its_item_count_until_it_resolves() {
    let mut w = world();
    w.start();
    w.offer("r_o", 3);
    let waiting = waiting_of(&w);
    assert_eq!(waiting.kind, WaitingKind::Offer);
    assert_eq!(waiting.request_id.0, "r_o");
    assert_eq!(waiting.summary, "3 items from the repository");
    w.resolve_offer("r_o");
    assert_eq!(w.status().state, SessionState::Idle);
    w.offer("r_p", 1);
    assert_eq!(waiting_of(&w).summary, "1 item from the repository");
}

#[test]
fn an_offer_left_unanswered_stops_waiting_at_the_preamble() {
    let mut w = world();
    w.start();
    w.offer("r_o", 2);
    w.preamble();
    assert_eq!(w.status().state, SessionState::Idle);
}

#[test]
fn an_offer_shows_before_an_approval_an_earlier_process_left() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.ask("a1", "r1");
    w.suspend("r1");
    w.feed(
        "fiber_started",
        None,
        &json!({"version": "0.0.1", "resumed": true}),
    );
    w.offer("r_o", 1);
    assert_eq!(waiting_of(&w).request_id.0, "r_o");
    w.resolve_offer("r_o");
    let waiting = waiting_of(&w);
    assert_eq!(waiting.request_id.0, "r1");
    assert_eq!(waiting.kind, WaitingKind::Approval);
}

#[test]
fn an_offer_raised_again_leaves_one_entry() {
    let mut w = world();
    w.start();
    w.offer("r_o", 1);
    w.offer("r_o", 1);
    w.resolve_offer("r_o");
    assert_eq!(w.status().state, SessionState::Idle);
}

#[test]
fn the_preamble_leaves_a_pending_approval_waiting() {
    let mut w = world();
    w.start();
    w.prompt("go");
    w.ask("a1", "r1");
    w.preamble();
    assert_eq!(waiting_of(&w).request_id.0, "r1");
}

#[test]
fn close_sets_closing_once_and_it_stays() {
    let mut w = world();
    w.start();
    assert!(!w.status().closing);
    let unclosed = w.status().since;
    assert!(w.fold.close());
    let closed = w.status();
    assert!(closed.closing);
    assert_eq!(closed.since, unclosed);
    assert!(!w.fold.close());
    w.prompt("go");
    assert!(w.status().closing);
    w.finish();
    assert!(w.status().closing);
}

#[test]
fn closing_returns_once_the_observer_has_ended() {
    let root = fakes::TempDir::new("status-closing-ended");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(Vec::new),
            Box::new(|| None),
            Box::new(|| 0),
        ),
    )
    .expect("an observer");
    let tap = status.tap();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        status.signal();
        status.join().unwrap();
        done_tx.send(()).unwrap();
    });
    Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("the observer ended");
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        tap.closing();
        tx.send(()).unwrap();
    });
    Deadline::after(DEADLINE)
        .recv(&rx)
        .expect("closing returns after the observer ended");
}

#[test]
fn closing_returns_when_the_observer_ends_before_it_answers() {
    let root = fakes::TempDir::new("status-closing-dropped");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let (held, observer_held) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let held_read = Mutex::new(Some((held, released)));
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(move || {
                if let Some((held, released)) = held_read.lock().unwrap().take() {
                    held.send(()).unwrap();
                    // The test's own wait fails first and drops the sender, which releases this hold.
                    match released.recv() {
                        Ok(()) | Err(_) => {}
                    }
                }
                Vec::new()
            }),
            Box::new(|| None),
            Box::new(|| 0),
        ),
    )
    .expect("an observer");
    let mut tap = status.tap();
    let (queued_tx, queued_rx) = std::sync::mpsc::channel::<()>();
    tap.announce_queued(queued_tx);
    Deadline::after(DEADLINE)
        .recv(&observer_held)
        .expect("the observer is held");
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        tap.closing();
        done_tx.send(()).unwrap();
    });
    // The request is queued before the observer ends, so the close takes
    // the dropped-reply path, not the already-ended one.
    Deadline::after(DEADLINE)
        .recv(&queued_rx)
        .expect("the close request is queued before the observer ends");
    drop(log);
    release.send(()).unwrap();
    Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("closing returns after the observer ends");
}

/// `Tap::closing` waits for the observer to publish `closing`: held at its
/// first jobs read, the queued signal proves the request reached the
/// handshake, yet the call has not returned; released, it returns and the
/// latest status carries `closing`. A no-wait `closing` returns before
/// the release, so the not-returned assertion fails.
#[test]
fn close_ack_waits_for_the_queued_closing_publication() {
    let root = fakes::TempDir::new("status-closing-queued");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let (held, observer_held) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let held_read = Mutex::new(Some((held, released)));
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(move || {
                if let Some((held, released)) = held_read.lock().unwrap().take() {
                    held.send(()).unwrap();
                    // The test's own wait fails first and drops the sender, which releases this hold.
                    match released.recv() {
                        Ok(()) | Err(_) => {}
                    }
                }
                Vec::new()
            }),
            Box::new(|| None),
            Box::new(|| 0),
        ),
    )
    .expect("an observer");
    Deadline::after(DEADLINE)
        .recv(&observer_held)
        .expect("the observer is held");
    let mut tap = status.tap();
    let (queued_tx, queued_rx) = std::sync::mpsc::channel::<()>();
    tap.announce_queued(queued_tx);
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        tap.closing();
        done_tx.send(()).unwrap();
    });
    Deadline::after(DEADLINE)
        .recv(&queued_rx)
        .expect("the close request is queued");
    // The observer stays held, so the wait must still be running after a
    // bounded receive: a no-wait `closing` would have answered by now.
    assert!(
        Deadline::after(std::time::Duration::from_millis(500))
            .recv(&done_rx)
            .is_err(),
        "closing waits for the observer to publish closing"
    );
    release.send(()).unwrap();
    Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("closing returns after the observer publishes closing");
    let latest = log.latest("session_status").expect("a session_status");
    assert_eq!(latest.payload["closing"].as_bool(), Some(true));
    status.stop().unwrap();
}

#[test]
fn finished_turns_forget_their_tool_names() {
    let mut w = world();
    w.start();
    for turn in 0..3 {
        w.prompt("go");
        for n in 0..50 {
            let action = format!("t{turn}a{n}");
            w.call(&action, "read");
            w.done(&action);
        }
        w.finish();
        assert_eq!(w.fold.tools.len(), 0, "after turn {}", turn + 1);
    }
}

/// An unknown kind that is none of the control lines leaves the
/// observer not live: with the `LIVE` guard forced true it would go live
/// and read the jobs and count.
#[test]
fn an_unknown_line_that_is_no_control_line_leaves_the_observer_not_live() {
    use contract::events::EventKind;

    let running = Arc::new(Mutex::new(vec![job("j1")]));
    let branch = Arc::new(Mutex::new(Some(Git {
        branch: Some("main".into()),
    })));
    let count = Arc::new(Mutex::new(7u32));
    let reads = Arc::new(Mutex::new(0u32));
    let (r, b) = (Arc::clone(&running), Arc::clone(&branch));
    let (c, n) = (Arc::clone(&count), Arc::clone(&reads));
    let fold = Fold::new(
        "-w".to_owned(),
        "/w".to_owned(),
        "fake/m".to_owned(),
        None,
        Box::new(move || r.lock().unwrap().clone()),
        Box::new(move || b.lock().unwrap().clone()),
        Box::new(move || {
            *n.lock().unwrap() += 1;
            *c.lock().unwrap()
        }),
    );
    let (_request_tx, requests_rx) = std::sync::mpsc::channel::<std::sync::mpsc::Sender<()>>();
    let (git_result_tx, git_results) = std::sync::mpsc::channel::<Option<Git>>();
    let mut observer = super::Observer {
        fold,
        log: std::sync::Weak::new(),
        live: false,
        last: None,
        requests: requests_rx,
        git_results,
        git_result_tx,
        git_injector: dead_injector(),
        git_spawn_error_tx: std::sync::mpsc::channel().0,
        read_git: Arc::from(Box::new(|| None) as super::Branch),
        git_read: super::GitRead::Idle,
    };
    let line = envelope("future_kind", 1001, None, None, Some(1001), &json!({}));
    assert!(matches!(line.kind(), EventKind::Unknown(_)));
    assert!(matches!(observer.line(&line), super::Flow::Go));
    assert!(!observer.live, "an unknown line is not the live line");
    assert!(!observer.fold.live, "go_live did not run");
    assert_eq!(
        *reads.lock().unwrap(),
        0,
        "go_live did not read the clients"
    );
    assert_eq!(observer.fold.status().jobs, 0);
    // The live line does go live, so the harness above can tell the two
    // apart. The log is gone, so the first emit after going live reports
    // `Gone`; the live flag and the reads still prove `go_live` ran.
    let live = envelope("status_live", 1002, None, None, None, &json!({}));
    assert!(matches!(observer.line(&live), super::Flow::Gone));
    assert!(observer.live);
    assert!(observer.fold.live);
    assert_eq!(*reads.lock().unwrap(), 1);
    assert_eq!(observer.fold.status().jobs, 1);
}

fn dead_injector() -> log::Injector {
    let root = fakes::TempDir::new("status-observer-fixture");
    let log = log::Log::create(
        root.path(),
        SessionId::parse("s_6abe97edaefea620").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let watcher = log.watch();
    let injector = watcher.injector();
    drop(watcher);
    injector
}

fn observer_with_git_reader() -> super::Observer {
    let fold = Fold::new(
        "-w".to_owned(),
        "/w".to_owned(),
        "fake/m".to_owned(),
        None,
        Box::new(Vec::new),
        Box::new(|| None),
        Box::new(|| 0),
    );
    let (_request_tx, requests) = std::sync::mpsc::channel::<std::sync::mpsc::Sender<()>>();
    let (git_result_tx, git_results) = std::sync::mpsc::channel::<Option<Git>>();
    super::Observer {
        fold,
        log: std::sync::Weak::new(),
        live: false,
        last: None,
        requests,
        git_results,
        git_result_tx,
        git_injector: dead_injector(),
        git_spawn_error_tx: std::sync::mpsc::channel().0,
        read_git: Arc::from(Box::new(|| None) as super::Branch),
        git_read: super::GitRead::Idle,
    }
}

#[test]
fn a_historical_turn_started_line_does_not_request_a_git_refresh_before_live() {
    // `docs/events.md`, "`session_status`": the initial git field is absent until the first branch read completes.
    // `docs/architecture.md`, "The threads": status-git lives only while a read is in flight.
    let mut observer = observer_with_git_reader();
    let historical = envelope(
        "turn_started",
        1001,
        Some("t_1"),
        None,
        Some(1),
        &prompt("historical prompt"),
    );

    assert!(matches!(observer.line(&historical), super::Flow::Go));
    assert!(!observer.live, "the observer has not reached LIVE");
    assert!(matches!(observer.git_read, super::GitRead::Idle));
}

#[test]
fn a_live_non_turn_started_line_does_not_request_a_git_refresh() {
    // `docs/events.md`, "`session_status`": the initial git field is absent until the first branch read completes.
    // `docs/architecture.md`, "The threads": status-git lives only while a read is in flight.
    let mut observer = observer_with_git_reader();
    let live = envelope("status_live", 1001, None, None, None, &json!({}));

    assert!(matches!(observer.line(&live), super::Flow::Gone));
    assert!(observer.live, "LIVE made the observer live");
    assert!(
        matches!(observer.git_read, super::GitRead::Reading { .. }),
        "LIVE requests an initial refresh"
    );

    let unrelated = envelope("step_started", 1002, Some("t_1"), None, Some(1), &json!({}));
    let _ = observer.line(&unrelated);
    assert!(
        matches!(
            observer.git_read,
            super::GitRead::Reading {
                refresh_pending: false,
                ..
            }
        ),
        "unrelated lines do not refresh git"
    );
}

/// Runs an observer with the selected branch read held until the test releases it.
fn slow_git_read_statuses(held_read: u32) -> (bool, bool, bool, bool) {
    use contract::events::{Event, InputItem, TurnCompleted, TurnOutcome, TurnStarted};
    use contract::shapes::{ContentPart, Origin, Sender};
    use contract::{CommandId, TurnId};
    use std::sync::mpsc;

    let root = fakes::TempDir::new("status-slow-git");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let mut seen = log.watch();
    let (held_tx, held_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let calls = Arc::new(Mutex::new(0u32));
    let calls_for_branch = Arc::clone(&calls);
    let release_for_branch = Arc::clone(&release_rx);
    let branch = Box::new(move || {
        let call = {
            let mut calls = calls_for_branch.lock().unwrap();
            *calls += 1;
            *calls
        };
        if call == held_read {
            held_tx.send(()).unwrap();
            match release_for_branch.lock().unwrap().recv() {
                Ok(()) | Err(_) => {}
            }
        }
        let branch = match (held_read, call) {
            (1, 1) => "at-start",
            (2, 1) => "before-turn",
            _ => "after-turn",
        };
        Some(Git {
            branch: Some(branch.to_owned()),
        })
    });
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(Vec::new),
            branch,
            Box::new(|| 0),
        ),
    )
    .expect("an observer");

    let turn = Some(TurnId("t_1".into()));
    let append_start = || {
        log.append(
            &Event::TurnStarted(TurnStarted {
                input: vec![InputItem::Message {
                    content: vec![ContentPart::Text { text: "go".into() }],
                    sender: Sender {
                        origin: Origin::Driver,
                        command_id: Some(CommandId("c_1".into())),
                    },
                    git: None,
                    changed_by: None,
                }],
            }),
            turn.clone(),
            None,
        )
        .unwrap();
    };
    let append_completed = || {
        log.append(
            &Event::TurnCompleted(TurnCompleted {
                outcome: TurnOutcome::Completed,
                error: None,
                questions: None,
            }),
            turn.clone(),
            None,
        )
        .unwrap();
    };
    let mut statuses = Vec::new();
    let request_precedes_hold = held_read == 2;
    if request_precedes_hold {
        append_start();
    }
    let held = Deadline::after(WAIT).recv(&held_rx).is_ok();
    if !request_precedes_hold {
        append_start();
    }
    append_completed();
    let (streaming, idle) = wait_for_streaming_and_idle(&mut seen, &mut statuses);
    let initial_git_absent = statuses.iter().all(|status| status.get("git").is_none());
    match release_tx.send(()) {
        Ok(()) | Err(_) => {}
    }
    let expected_branch = if held_read == 1 {
        "at-start"
    } else {
        "after-turn"
    };
    let branch = wait_for_status(&mut seen, &mut statuses, |status| {
        status["git"]["branch"] == expected_branch
    });

    // The reader is released before the observer is joined or a wait result is asserted.
    status.stop().unwrap();
    (held, streaming && idle, branch, initial_git_absent)
}

/// Receives session statuses through the watcher's one remaining deadline.
fn wait_for_status(
    seen: &mut log::Watcher,
    statuses: &mut Vec<Value>,
    matches: impl Fn(&Value) -> bool,
) -> bool {
    let deadline = Deadline::after(WAIT);
    loop {
        match seen.recv_timeout(deadline.left()) {
            Some(Ok(Some(line))) if line.kind() == contract::events::EventKind::SessionStatus => {
                let status = Value::Object(line.payload);
                let found = matches(&status);
                statuses.push(status);
                if found {
                    return true;
                }
            }
            Some(Ok(Some(_))) => {}
            Some(Ok(None)) | Some(Err(_)) | None => return false,
        }
    }
}

/// Waits for both status states under one wall-clock deadline.
fn wait_for_streaming_and_idle(seen: &mut log::Watcher, statuses: &mut Vec<Value>) -> (bool, bool) {
    let mut streaming = false;
    let mut idle = false;
    let deadline = Deadline::after(WAIT);
    while !(streaming && idle) {
        match seen.recv_timeout(deadline.left()) {
            Some(Ok(Some(line))) if line.kind() == contract::events::EventKind::SessionStatus => {
                let status = Value::Object(line.payload);
                streaming |= status["state"] == "streaming";
                idle |= status["state"] == "idle";
                statuses.push(status);
            }
            Some(Ok(Some(_))) => {}
            Some(Ok(None)) | Some(Err(_)) | None => break,
        }
    }
    (streaming, idle)
}

#[test]
fn a_slow_git_read_does_not_block_status_lines() {
    // `docs/events.md`, "`session_status`" promises that a slow or stalled
    // branch read never delays a status line. It also says the initial `git`
    // field is absent until the first branch read completes.
    for (held_read, position) in [(1, "initial"), (2, "per-turn")] {
        let (held, flowing, branch, initial_git_absent) = slow_git_read_statuses(held_read);
        assert!(held, "the {position} branch read reached its pause point");
        assert!(
            flowing,
            "streaming and idle status lines arrived while the {position} read was held"
        );
        if held_read == 1 {
            assert!(
                initial_git_absent,
                "status lines omit git while the initial branch read is held"
            );
        }
        assert!(
            branch,
            "the {position} branch result appeared after release"
        );
    }
}

#[test]
fn status_stop_returns_a_branch_reader_spawn_error() {
    let (error_tx, error_rx) = std::sync::mpsc::channel();
    error_tx
        .send(std::io::Error::other("spawn failure"))
        .unwrap();
    let (closing, _closing_rx) = std::sync::mpsc::channel();
    let status = super::Status {
        injector: dead_injector(),
        closing,
        git_child: Arc::new(super::GitChild::default()),
        thread: std::thread::spawn(|| {}),
        git_spawn_error_rx: error_rx,
    };

    assert!(matches!(
        status.stop(),
        Err(crate::Error::StatusGitSpawn(message)) if message.contains("spawn failure")
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn branch_reader_thread_exits_after_its_result_is_emitted() {
    let root = fakes::TempDir::new("status-git-thread-lifetime");
    let log = Arc::new(
        log::Log::create(
            root.path(),
            SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
            fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    let worker_tid = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let read_worker_tid = Arc::clone(&worker_tid);
    let status = super::start(
        &log,
        Fold::new(
            "-w".to_owned(),
            "/w".to_owned(),
            "fake/m".to_owned(),
            None,
            Box::new(Vec::new),
            Box::new(move || {
                let tid = std::fs::read_link("/proc/thread-self")
                    .expect("read worker thread id")
                    .file_name()
                    .expect("thread id component")
                    .to_string_lossy()
                    .parse::<u32>()
                    .expect("numeric thread id");
                read_worker_tid.store(tid, std::sync::atomic::Ordering::SeqCst);
                Some(Git {
                    branch: Some("trunk".into()),
                })
            }),
            Box::new(|| 0),
        ),
    )
    .expect("an observer");

    let status_log = Arc::clone(&log);
    fakes::wait_until(
        "the branch result to be folded",
        Deadline::after(DEADLINE),
        move || {
            status_log.latest("session_status").is_some_and(|line| {
                line.payload.get("git").and_then(|git| git.get("branch")) == Some(&json!("trunk"))
            })
        },
    );
    // Check only that the reader reaches an exit state.
    let is_exited = |state: &Option<String>| matches!(state.as_deref(), Some("X" | "Z"));
    assert!(is_exited(&Some("X".to_owned())));
    assert!(is_exited(&Some("Z".to_owned())));
    for state in [
        Some("R".to_owned()),
        Some("S".to_owned()),
        Some("D".to_owned()),
        Some("malformed".to_owned()),
        None,
    ] {
        assert!(!is_exited(&state), "state {state:?} is not terminal");
    }

    let tid = worker_tid.load(std::sync::atomic::Ordering::SeqCst);
    assert_ne!(tid, 0, "the branch reader recorded its Linux tid");
    let stat_path = format!("/proc/self/task/{tid}/stat");
    let deadline = Deadline::after(DEADLINE);
    let mut last_state = None;
    loop {
        assert!(
            !deadline.left().is_zero(),
            "branch-reader worker {tid} did not exit within {DEADLINE:?}; last observed state: {last_state:?}"
        );
        match std::fs::read_to_string(&stat_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => panic!(
                "could not read branch-reader worker {tid} state; last observed state: {last_state:?}: {error}"
            ),
            Ok(stat) => {
                let state = stat
                    .rsplit_once(')')
                    .and_then(|(_, fields)| fields.split_whitespace().next())
                    .map(str::to_owned);
                last_state.clone_from(&state);
                if is_exited(&state) {
                    break;
                }
            }
        }
        std::thread::yield_now();
    }
    status.stop().unwrap();
}
