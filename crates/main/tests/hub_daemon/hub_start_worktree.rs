//! Binary-level test that a hub `start` with `worktree: true` runs the
//! session in a new worktree (`docs/invocation.md`, "What the hub speaks"
//! and "Isolation"): the built `fiber` runs `hub serve` in its own process
//! group with its own `FIBER_HOME`, the session's `session_started` records
//! the worktree, and closing the clean session removes it. A hub resume of
//! a session whose worktree was removed makes it again from the recorded
//! repository before resuming, and ends it by the same rules.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::{
    Deadline, DetachedHub, SessionGuard, Setup, Socket, assert_one_continued_log, complete_lines,
    connect_detached_hub, function_call, git, recv_answer, run_to_exit, session_dir, stream,
    subscribe, until, until_after,
};

/// The verbatim count rules the multiset calls cite
/// (`docs/testing.md`, "Event streams"): the general set-with-counts rule,
/// plus the one-`clients`-line-per-attach promise for the counted `clients`
/// line.
const COUNT_DOC: &str = r#"`docs/testing.md`, "Event streams": - the event kinds as a set with counts, so a duplicated or missing event fails; `docs/testing.md`, "Event streams": Where its count is fixed, such as one `clients` line per attach, the test asserts the count, so a duplicate or a missing line still fails"#;

const RESUMED_PROCESS_START_KINDS: &[&str] =
    &["fiber_started", "extensions_loaded", "preamble_built"];
const WORKTREE_WRITE_ACTION_KINDS: &[&str] = &[
    "turn_started",
    "command_accepted",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
];
const WORKTREE_WRITE_REPLY_KINDS: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "command_accepted",
    "fiber_exited",
];
const PREAMBLE_ORDER_DOC: &str = r#"`docs/events.md`, "`preamble_built`": `preamble_built` follows `session_started` or `fiber_started`, `reloaded`, or `model_changed`, before the next model request."#;
const PREAMBLE_TURN_ORDER_DOC: &str = r#"`docs/events.md`, "`preamble_built`": Lines the turn-start checks write, `preamble_built`, `instruction_file`, `skills_changed` and their notices, come before that turn's `turn_started`, so each belongs to the turn it opens."#;
const ASSISTANT_REPLY_ORDER_DOC: &str = r#"`docs/events.md`, "`assistant_message_completed`": A reply's items are logged in the order the model produced them: its `text_completed`, `reasoning_completed` and `tool_call_requested` lines follow its `assistant_message_started` in that order, and its `assistant_message_completed` closes it."#;
const WORKSPACE_IDENTITY_ORDER_DOC: &str = r#"`docs/events.md`, "`workspace_identified`": Durable. A new session writes this event after `session_started` from a background thread."#;

#[track_caller]
fn without_optional_workspace_identity(lines: &[Value]) -> Vec<Value> {
    let identities: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "workspace_identified")
        .collect();
    assert!(
        identities.len() <= 1,
        "at most one identity event: {lines:?}"
    );
    if !identities.is_empty() {
        fakes::event_kinds::assert_order(
            &support::kinds(lines),
            ("session_started", "workspace_identified"),
            fakes::event_kinds::Relation::After,
            WORKSPACE_IDENTITY_ORDER_DOC,
        );
    }
    lines
        .iter()
        .filter(|line| line["kind"] != "workspace_identified")
        .cloned()
        .collect()
}

fn assert_worktree_event_order(events: &[Value]) {
    let kinds = support::kinds(events);
    fakes::event_kinds::assert_order(
        &kinds,
        ("fiber_started", "preamble_built"),
        fakes::event_kinds::Relation::After,
        PREAMBLE_ORDER_DOC,
    );
    fakes::event_kinds::assert_order(
        &kinds,
        ("preamble_built", "turn_started"),
        fakes::event_kinds::Relation::After,
        PREAMBLE_TURN_ORDER_DOC,
    );
    for start in events
        .iter()
        .filter(|line| line["kind"] == "assistant_message_started")
    {
        let action_id = start["action_id"]
            .as_str()
            .expect("assistant_message_started carries an action id");
        let action: Vec<Value> = events
            .iter()
            .filter(|line| line["action_id"] == action_id)
            .cloned()
            .collect();
        fakes::event_kinds::assert_order(
            &action,
            ("assistant_message_started", "assistant_message_completed"),
            fakes::event_kinds::Relation::After,
            ASSISTANT_REPLY_ORDER_DOC,
        );
        for item_kind in ["text_completed", "tool_call_requested"] {
            if action.iter().any(|line| line["kind"] == item_kind) {
                fakes::event_kinds::assert_order(
                    &action,
                    ("assistant_message_started", item_kind),
                    fakes::event_kinds::Relation::After,
                    ASSISTANT_REPLY_ORDER_DOC,
                );
                fakes::event_kinds::assert_order(
                    &action,
                    (item_kind, "assistant_message_completed"),
                    fakes::event_kinds::Relation::After,
                    ASSISTANT_REPLY_ORDER_DOC,
                );
            }
        }
    }
}

/// Verbatim lifecycle sources for the session-boundary assertions below.
const SESSION_FIRST_DOC: &str =
    r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#;
const PROCESS_START_DOC: &str = r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#;
const PROCESS_END_DOC: &str =
    r#"`docs/events.md`, "`fiber_exited`": Durable. The last line a process writes for a session."#;

/// A repository with one commit on `main` at `dir`.
fn init_repo(deadline: Deadline, dir: &Path) {
    git(deadline, dir, &["init", "--quiet"]);
    std::fs::write(dir.join("file.txt"), "x").unwrap();
    git(deadline, dir, &["add", "."]);
    git(deadline, dir, &["commit", "--quiet", "-m", "first"]);
}

fn workspace_text(setup: &Setup) -> String {
    setup.workspace().to_string_lossy().into_owned()
}

#[test]
fn hub_start_with_worktree_runs_in_a_new_worktree_and_removes_it_clean() {
    let setup = Setup::new();
    let server = ProviderServer::start([]).unwrap();
    setup.provider(&server);
    init_repo(setup.deadline, &setup.workspace());
    let workspace = workspace_text(&setup);

    let hub: Arc<Mutex<Option<DetachedHub>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let guard = SessionGuard::arm(setup.deadline, &workspace);
    client.send(
        &json!({
            "id": "c_start",
            "command": "start",
            "args": {"workspace": workspace, "worktree": true},
        })
        .to_string(),
    );
    let started = recv_answer(&client, "c_start", "the start acknowledgement");
    assert_eq!(started["kind"], "command_accepted", "{started}");
    let id = started["payload"]["result"]["session_id"]
        .as_str()
        .expect("the start answers with a session id")
        .to_owned();

    let sub = subscribe(&client, &id);
    // The preamble and opening message are read once at the first turn
    // (`crates/loop/src/opening.rs`), so a session started with no
    // content parks after `clients`: closing then races nothing the loop
    // writes, and the stream below is the whole of it.
    let mut stream = until(&client, "session_started", |line| {
        line["kind"] == "session_started"
    });
    let first = stream
        .iter()
        .find(|line| line["kind"] == "session_started")
        .expect("session_started is replayed");
    let worktree = &first["payload"]["worktree"];
    assert_eq!(worktree["branch"].as_str().unwrap(), format!("fiber/{id}"));
    let path = worktree["path"].as_str().unwrap().to_owned();
    assert_eq!(first["payload"]["workspace"].as_str().unwrap(), path);
    assert_ne!(path, workspace);
    assert!(Path::new(&path).exists(), "the worktree exists");

    client.send(&json!({"id": "c_close", "session_id": id, "command": "close"}).to_string());
    let tail = until_after(&client, &sub, "fiber_exited", |line| {
        line["kind"] == "fiber_exited"
    });
    stream.extend(tail);
    // The stream, in order, with the one `clients` line set aside: the hub
    // writes it when the `full` subscribe attaches, which races the
    // session's own `fiber_started` and `extensions_loaded`.
    let clients = stream
        .iter()
        .filter(|line| line["kind"] == "clients")
        .count();
    assert_eq!(clients, 1, "{stream:?}");
    // The hub writes `clients` when the `full` subscribe attaches, which
    // races the session's own `fiber_started` and `extensions_loaded`.
    // The stream as a set counts that line; the helper checks the optional
    // identity event's count and order, then sets it aside.
    let mut expected = vec!["clients"];
    expected.extend([
        "session_started",
        "fiber_started",
        "extensions_loaded",
        "command_accepted",
        "fiber_exited",
    ]);
    let session_events = without_optional_workspace_identity(&stream);
    support::assert_kinds_multiset(&session_events, &expected, &["clients"], None, COUNT_DOC);
    fakes::event_kinds::assert_order(
        &support::kinds(&stream),
        ("session_started", "fiber_started"),
        fakes::event_kinds::Relation::JustBefore,
        PROCESS_START_DOC,
    );
    // The hub capture above is complete through the exit, from
    // `session_started` through `fiber_exited`, so the lifecycle edges are
    // asserted on it. The durable log is not read here: the session ran in
    // a temporary worktree, so searching `setup.home()/projects` for it
    // fails under stress.
    support::assert_session_process_boundaries(
        &stream,
        &id,
        SESSION_FIRST_DOC,
        PROCESS_START_DOC,
        PROCESS_END_DOC,
    );
    guard.wait_gone();
    // Clean, so both are gone after exit.
    assert!(!Path::new(&path).exists());
    assert!(
        git(
            setup.deadline,
            &setup.workspace(),
            &["branch", "--list", &format!("fiber/{id}")]
        )
        .is_empty(),
        "no fiber/ branch remains"
    );
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").stop();
}

/// What the first `ask --worktree` run recorded on its `session_started`.
struct First {
    id: String,
    path: PathBuf,
    branch: String,
    repository: String,
}

/// Runs `ask --worktree hi` from the workspace to exit 0 and returns what
/// its `session_started` recorded.
#[track_caller]
fn first_run(setup: &Setup) -> First {
    let mut command = setup.fiber(&["ask", "--worktree", "hi"]);
    command.current_dir(setup.workspace());
    let out = run_to_exit(setup.deadline, "`fiber ask --worktree` to exit", command);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let first = lines
        .iter()
        .find(|line| line["kind"] == "session_started")
        .expect("session_started is on stdout");
    First {
        id: first["session_id"].as_str().unwrap().to_owned(),
        path: PathBuf::from(first["payload"]["workspace"].as_str().unwrap()),
        branch: first["payload"]["worktree"]["branch"]
            .as_str()
            .unwrap()
            .to_owned(),
        repository: first["payload"]["worktree"]["repository"]
            .as_str()
            .unwrap()
            .to_owned(),
    }
}

/// Commits one more file on the repository and returns its new HEAD.
#[track_caller]
fn commit_again(deadline: Deadline, repo: &Path, name: &str) -> String {
    fs::write(repo.join(name), "y").unwrap();
    git(deadline, repo, &["add", "."]);
    git(deadline, repo, &["commit", "--quiet", "-m", name]);
    git(deadline, repo, &["rev-parse", "HEAD"])
}

/// An `openai-responses` stream that calls `write` on the relative path.
fn write_call(path: &str, content: &str) -> Response {
    stream(&[function_call(
        "w1",
        "write",
        &json!({"path": path, "content": content}),
    )])
}

/// Sends a `prompt` for `session` through the hub.
fn send_prompt(client: &Socket, id: &str, session: &str, text: &str) {
    client.send(
        &json!({"id": id, "session_id": session, "command": "prompt",
            "args": {"content": [{"type": "text", "text": text}]}})
        .to_string(),
    );
}

/// Sends a `close` for `session` through the hub.
fn send_close(client: &Socket, session: &str) {
    client.send(&json!({"id": "c_close", "session_id": session, "command": "close"}).to_string());
}

/// Collects hub lines until the resumed `fiber_started`, skipping the
/// first run's replayed lines: only the resumed `fiber_started` on is
/// returned.
#[track_caller]
fn until_resumed(client: &Socket, what: &str) -> Vec<Value> {
    let lines = until(client, what, |line| {
        line["kind"] == "fiber_started" && line["payload"]["resumed"] == true
    });
    let resumed = lines
        .iter()
        .rposition(|line| line["kind"] == "fiber_started" && line["payload"]["resumed"] == true)
        .expect("the resumed fiber_started is collected");
    lines[resumed..].to_vec()
}

/// The session log's lines and its first line's bytes, wherever its project
/// is: a worktree session's durable log lives under that project, so the
/// helper walks the projects dir rather than pinning the workspace project.
fn session_log(setup: &Setup, id: &str) -> (Vec<Value>, Vec<u8>) {
    let events = fs::read_dir(setup.home().join("projects"))
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .join("sessions")
                .join(id)
                .join("events.jsonl")
        })
        .find(|log| log.is_file())
        .expect("the session's log exists");
    let bytes = fs::read(&events).unwrap();
    let lines = complete_lines(&String::from_utf8_lossy(&bytes));
    let first = bytes.split(|byte| *byte == b'\n').next().unwrap().to_vec();
    (lines, first)
}

/// The lock file beside the recorded worktree path.
fn lock_of(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    path.with_file_name(format!("{name}.lock"))
}

#[test]
fn a_hub_resume_makes_a_removed_worktree_again_and_keeps_it_when_dirty() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        support::hello(),
        write_call("note.txt", "hi\n"),
        support::hello(),
    ])
    .unwrap();
    setup.provider(&server);
    init_repo(setup.deadline, &setup.workspace());
    let workspace = workspace_text(&setup);
    let _ask_guard = SessionGuard::arm(setup.deadline, &workspace);

    // Text only, so the path and branch are gone after exit.
    let first = first_run(&setup);
    assert!(!first.path.exists());
    assert_eq!(
        first.repository,
        fs::canonicalize(setup.workspace().join(".git"))
            .unwrap()
            .to_string_lossy()
    );
    let (_, first_line) = session_log(&setup, &first.id);

    let head = commit_again(setup.deadline, &setup.workspace(), "second.txt");

    let hub: Arc<Mutex<Option<DetachedHub>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let repo_guard = SessionGuard::arm(setup.deadline, &first.repository);
    let sub = subscribe(&client, &first.id);
    let mut stream = until_resumed(&client, "the resumed fiber_started");
    // Made again at the same path and branch, from the new HEAD.
    assert!(first.path.exists(), "the worktree exists again");
    assert_eq!(
        git(setup.deadline, &first.path, &["rev-parse", "HEAD"]),
        head
    );
    assert_eq!(
        git(
            setup.deadline,
            &first.path,
            &["rev-parse", "--abbrev-ref", "HEAD"]
        ),
        first.branch
    );

    send_prompt(&client, "c_prompt", &first.id, "write it");
    stream.extend(until(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    }));
    assert_eq!(
        fs::read_to_string(first.path.join("note.txt")).unwrap(),
        "hi\n"
    );
    send_close(&client, &first.id);
    stream.extend(until_after(&client, &sub, "fiber_exited", |line| {
        line["kind"] == "fiber_exited"
    }));
    let clients = stream
        .iter()
        .filter(|line| line["kind"] == "clients")
        .count();
    assert_eq!(clients, 1, "{stream:?}");
    // The resumed stream as a set, with the one `clients` line
    // counted: the capture starts at the resumed process, so the
    // lifecycle edges are asserted on the complete durable log.
    let mut expected = vec!["clients"];
    expected.extend_from_slice(RESUMED_PROCESS_START_KINDS);
    expected.extend_from_slice(WORKTREE_WRITE_ACTION_KINDS);
    expected.extend_from_slice(WORKTREE_WRITE_REPLY_KINDS);
    let mut session_events = Vec::with_capacity(stream.len());
    let mut accepted_acks = 0;
    for line in &stream {
        let hub_line: contract::HubLine =
            serde_json::from_value(line.clone()).expect("the stream line has a typed kind");
        let kind = hub_line.kind();
        if kind == contract::HubEventKind::Attention {
            // `attention` is best effort, and a session can exit before the
            // hub sees it idle (`docs/invocation.md`, "Attention"). Set it
            // aside unless it is the line under test (`docs/testing.md`,
            // "Event streams").
            continue;
        }
        if kind == contract::HubEventKind::CommandAccepted {
            accepted_acks += 1;
        }
        session_events.push(line.clone());
    }
    assert_eq!(
        accepted_acks, 2,
        "the prompt and close are accepted: {stream:?}"
    );
    support::assert_kinds_multiset(&session_events, &expected, &["clients"], None, COUNT_DOC);
    assert_worktree_event_order(&session_events);
    // The hub capture above starts at the resumed process, so the
    // lifecycle edges are asserted on the complete continued log below.
    repo_guard.wait_gone();
    // Dirty, so the path and branch are kept.
    assert!(first.path.exists());
    assert!(
        !git(
            setup.deadline,
            &setup.workspace(),
            &["branch", "--list", &first.branch]
        )
        .is_empty(),
        "the branch is kept"
    );
    // One continued log, and the first line's bytes are unchanged.
    let (lines, now_first) = session_log(&setup, &first.id);
    assert_one_continued_log(&lines, 2);
    support::assert_session_process_boundaries(
        &lines,
        &first.id,
        SESSION_FIRST_DOC,
        PROCESS_START_DOC,
        PROCESS_END_DOC,
    );
    assert_eq!(now_first, first_line);
    let log = setup.hub_log();
    assert!(!log.contains(&first.repository), "{log}");
    assert!(
        !log.contains(first.path.to_string_lossy().as_ref()),
        "{log}"
    );
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").stop();
}

#[test]
fn a_hub_resume_removes_a_clean_recreated_worktree_at_the_end() {
    let setup = Setup::new();
    let server = ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    init_repo(setup.deadline, &setup.workspace());
    let workspace = workspace_text(&setup);
    let _ask_guard = SessionGuard::arm(setup.deadline, &workspace);

    let first = first_run(&setup);
    assert!(!first.path.exists());
    let head = commit_again(setup.deadline, &setup.workspace(), "second.txt");

    let hub: Arc<Mutex<Option<DetachedHub>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let repo_guard = SessionGuard::arm(setup.deadline, &first.repository);
    let sub = subscribe(&client, &first.id);
    let mut stream = until_resumed(&client, "the resumed fiber_started");
    assert!(first.path.exists(), "the worktree exists again");
    assert_eq!(
        git(setup.deadline, &first.path, &["rev-parse", "HEAD"]),
        head
    );
    send_close(&client, &first.id);
    stream.extend(until_after(&client, &sub, "fiber_exited", |line| {
        line["kind"] == "fiber_exited"
    }));
    let clients = stream
        .iter()
        .filter(|line| line["kind"] == "clients")
        .count();
    assert_eq!(clients, 1, "{stream:?}");
    // The resumed stream as a set, with the one `clients` line
    // counted: the capture starts at the resumed process, so the
    // lifecycle edges are asserted on the complete durable log.
    let mut expected = vec!["clients"];
    expected.extend([
        "fiber_started",
        "extensions_loaded",
        "command_accepted",
        "fiber_exited",
    ]);
    support::assert_kinds_multiset(&stream, &expected, &["clients"], None, COUNT_DOC);
    // The hub capture above starts at the resumed process, so the
    // lifecycle edges are asserted on the complete durable log.
    let (continued, _) = session_log(&setup, &first.id);
    support::assert_session_process_boundaries(
        &continued,
        &first.id,
        SESSION_FIRST_DOC,
        PROCESS_START_DOC,
        PROCESS_END_DOC,
    );
    repo_guard.wait_gone();
    // Clean, so the path, the branch and the lock are gone again: a stray
    // hold on the session would have kept them.
    assert!(!first.path.exists());
    assert!(
        git(
            setup.deadline,
            &setup.workspace(),
            &["branch", "--list", &first.branch]
        )
        .is_empty(),
        "no fiber/ branch remains"
    );
    assert!(!lock_of(&first.path).exists());
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").stop();
}

#[test]
fn a_hub_resume_of_a_kept_worktree_runs_in_it_and_never_removes_it() {
    let setup = Setup::new();
    let server = ProviderServer::start([
        write_call("kept.txt", "x"),
        support::hello(),
        write_call("again.txt", "y"),
        support::hello(),
    ])
    .unwrap();
    setup.provider(&server);
    init_repo(setup.deadline, &setup.workspace());
    let workspace = workspace_text(&setup);
    let _ask_guard = SessionGuard::arm(setup.deadline, &workspace);

    // The reply writes, so the worktree is kept.
    let first = first_run(&setup);
    assert!(first.path.join("kept.txt").is_file());
    // Back to clean, so only the new HEAD could move it.
    fs::remove_file(first.path.join("kept.txt")).unwrap();
    let base = git(setup.deadline, &first.path, &["rev-parse", "HEAD"]);
    let head = commit_again(setup.deadline, &setup.workspace(), "second.txt");
    assert_ne!(base, head);
    let (_, first_line) = session_log(&setup, &first.id);

    let hub: Arc<Mutex<Option<DetachedHub>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let path_text = first.path.to_string_lossy().into_owned();
    let path_guard = SessionGuard::arm(setup.deadline, &path_text);
    let sub = subscribe(&client, &first.id);
    let mut stream = until_resumed(&client, "the resumed fiber_started");
    send_prompt(&client, "c_prompt", &first.id, "write again");
    stream.extend(until(&client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    }));
    assert_eq!(
        fs::read_to_string(first.path.join("again.txt")).unwrap(),
        "y"
    );
    assert!(
        !setup.workspace().join("again.txt").exists(),
        "the write ran in the worktree, not the repository"
    );
    // Never recreated: still at the recorded HEAD, not the new one.
    assert_eq!(
        git(setup.deadline, &first.path, &["rev-parse", "HEAD"]),
        base
    );
    // Back to clean again.
    fs::remove_file(first.path.join("again.txt")).unwrap();
    send_close(&client, &first.id);
    stream.extend(until_after(&client, &sub, "fiber_exited", |line| {
        line["kind"] == "fiber_exited"
    }));
    let clients = stream
        .iter()
        .filter(|line| line["kind"] == "clients")
        .count();
    assert_eq!(clients, 1, "{stream:?}");
    // The resumed stream as a set, with the one `clients` line
    // counted: the capture starts at the resumed process, so the
    // lifecycle edges are asserted on the complete durable log.
    let mut expected = vec!["clients"];
    expected.extend_from_slice(RESUMED_PROCESS_START_KINDS);
    expected.extend_from_slice(WORKTREE_WRITE_ACTION_KINDS);
    expected.extend_from_slice(WORKTREE_WRITE_REPLY_KINDS);
    // `attention` is best effort, so force one into the captured stream on
    // every run to exercise the hub-kind exclusion below.
    stream.push(json!({
        "kind": "attention",
        "ts": 0,
        "schema_version": contract::SCHEMA_VERSION,
        "payload": {
            "name": "fixture",
            "reason": "finished",
            "session_id": first.id,
            "workspace": first.path.to_string_lossy(),
        },
    }));
    let mut session_events = Vec::with_capacity(stream.len());
    for line in &stream {
        let hub_line: contract::HubLine =
            serde_json::from_value(line.clone()).expect("the stream line has a typed kind");
        if hub_line.kind() == contract::HubEventKind::Attention {
            // `attention` is best effort, and a session can exit before the
            // hub sees it idle (`docs/invocation.md`, "Attention"). Set it
            // aside unless it is the line under test (`docs/testing.md`,
            // "Event streams").
            continue;
        }
        session_events.push(line.clone());
    }
    support::assert_kinds_multiset(&session_events, &expected, &["clients"], None, COUNT_DOC);
    assert_worktree_event_order(&session_events);
    path_guard.wait_gone();
    // A resumed process of a kept worktree never removes it.
    assert!(first.path.exists());
    assert!(
        !git(
            setup.deadline,
            &setup.workspace(),
            &["branch", "--list", &first.branch]
        )
        .is_empty(),
        "the branch is kept"
    );
    let (continued, now_first) = session_log(&setup, &first.id);
    support::assert_session_process_boundaries(
        &continued,
        &first.id,
        SESSION_FIRST_DOC,
        PROCESS_START_DOC,
        PROCESS_END_DOC,
    );
    assert_eq!(now_first, first_line);
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").stop();
}

#[test]
fn a_full_subscribe_with_a_gone_worktree_repository_replays_the_fold_and_changes_nothing() {
    let setup = Setup::new();
    let server = ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    init_repo(setup.deadline, &setup.workspace());
    let workspace = workspace_text(&setup);
    let _ask_guard = SessionGuard::arm(setup.deadline, &workspace);

    let first = first_run(&setup);
    assert!(!first.path.exists());
    let events = session_dir(&setup, &first.id).join("events.jsonl");
    let before = fs::read(&events).unwrap();

    fs::rename(
        setup.workspace().join(".git"),
        setup.workspace().join(".git-moved"),
    )
    .unwrap();
    let hub: Arc<Mutex<Option<DetachedHub>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_detached_hub(&setup, &hub);
    let repo_guard = SessionGuard::arm(setup.deadline, &first.repository);
    // The recorded worktree is gone and its repository is gone too, so
    // the workspace cannot be made again: a `full` subscribe replays the
    // log with the missing repository beside the fold's boundary, then
    // the fold in order, and nothing further
    // (`docs/invocation.md`, "Lifecycle").
    client.send(
        &json!({"id": "c_sub", "session_id": first.id, "command": "subscribe",
            "args": {"level": "full"}})
        .to_string(),
    );
    let accept = recv_answer(&client, "c_sub", "the full subscribe");
    assert_eq!(accept["kind"], "command_accepted", "{accept}");
    assert_eq!(accept["payload"]["command_id"], "c_sub", "{accept}");
    let (stored, _) = session_log(&setup, &first.id);
    let last = u64::try_from(stored.len().saturating_sub(1)).unwrap();
    assert_eq!(accept["payload"]["result"]["last_seq"], last, "{accept}");
    assert_eq!(
        accept["payload"]["result"]["workspace_gone"].as_str(),
        Some(first.repository.as_str()),
        "{accept}"
    );
    let mut fold = Vec::new();
    for _ in 0..stored.len() {
        fold.push(
            client
                .next("the fold", &fold)
                .expect("the fold line arrives"),
        );
    }
    let seqs: Vec<_> = fold
        .iter()
        .filter_map(|line| line["seq"].as_u64())
        .collect();
    assert_eq!(seqs, (0..=last).collect::<Vec<_>>(), "{fold:?}");
    assert!(
        fold.iter().all(|line| line["session_id"] == first.id),
        "{fold:?}"
    );
    let acks: Vec<_> = fold
        .iter()
        .filter(|line| {
            matches!(
                line["kind"].as_str(),
                Some("command_accepted" | "command_rejected")
            )
        })
        .collect();
    assert!(
        acks.is_empty(),
        "no accept or reject after the ack: {acks:?}"
    );
    // The `prompt` refusal proves the fold completed: a command routed
    // while the replay drains queues on its retiring entry and is
    // passed on only at its end, so the refusal arrives strictly after
    // the whole fold, in command order (`crates/hub/src/relay.rs`: "A
    // command for a retiring relay queues unsent when its thread is
    // alive, and its thread passes the queue on in read order"). The
    // multiset below holds every line in between: anything but the
    // refusal is a live-tail leak, with no silence wait involved.
    // Any other command still reaches the resume guard: `prompt` is
    // refused with the existing shape naming the repository, and the
    // confirmed failure keeps no wrapper period.
    send_prompt(&client, "c_prompt", &first.id, "hi");
    let stream = until(&client, "command_rejected", |line| {
        line["kind"] == "command_rejected"
    });
    assert_eq!(stream.len(), 1);
    let rejected: contract::HubLine =
        serde_json::from_value(stream[0].clone()).expect("command rejection is a hub line");
    assert_eq!(rejected.kind(), contract::HubEventKind::CommandRejected);
    assert_eq!(rejected.payload["command_id"], "c_prompt");
    assert_eq!(rejected.payload["code"], "io_failed");
    let message = rejected.payload["message"].as_str().unwrap().to_owned();
    assert_eq!(
        message,
        format!(
            "Session {} could not resume: {} no longer exists",
            first.id, first.repository
        ),
        "{message}"
    );
    assert!(
        !message.contains(first.path.to_string_lossy().as_ref()),
        "{message}"
    );
    // No live tail follows the completed fold: a second refused `prompt`
    // is the controlled signal. Its gather holds every line between the
    // two refusals, so anything but the second refusal is a live-tail
    // leak, with no silence wait involved.
    send_prompt(&client, "c_prompt2", &first.id, "hi again");
    let second = until(&client, "the second prompt refusal", |line| {
        line["kind"] == "command_rejected"
    });
    assert_eq!(second.len(), 1);
    let second_rejected: contract::HubLine =
        serde_json::from_value(second[0].clone()).expect("second command rejection is a hub line");
    assert_eq!(
        second_rejected.kind(),
        contract::HubEventKind::CommandRejected
    );
    assert_eq!(second_rejected.payload["command_id"], "c_prompt2");
    assert_eq!(second_rejected.payload["code"], "io_failed");
    // Nothing created, the log untouched, no lock left, no resume.
    assert!(!setup.home().join("run").join(&first.id).exists());
    assert!(!first.path.exists());
    assert_eq!(fs::read(&events).unwrap(), before);
    assert!(!lock_of(&first.path).exists());
    let log = setup.hub_log();
    assert!(!log.contains("session_resumed"), "{log}");
    repo_guard.wait_gone();
    fs::rename(
        setup.workspace().join(".git-moved"),
        setup.workspace().join(".git"),
    )
    .unwrap();
    assert!(
        git(
            setup.deadline,
            &setup.workspace(),
            &["branch", "--list", &format!("fiber/{}", first.id)]
        )
        .is_empty(),
        "no fiber/ branch was created"
    );
    assert!(!log.contains(&first.repository), "{log}");
    assert!(
        !log.contains(first.path.to_string_lossy().as_ref()),
        "{log}"
    );
    drop(client);
    hub.lock().unwrap().take().expect("the hub ran").stop();
}
