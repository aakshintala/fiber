//! Writing a session: the directory, `seq`, fsyncs and the torn tail
//! (`docs/events.md`, "Writing" and "The session directory"), asserted on the
//! files left behind.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code may unwrap, panic and index (docs/code-quality.md, \"Lints\"), helpers outside a #[test] included"
)]

use crate::common;

use std::fs;
use std::time::Duration;

use common::*;
use contract::events::{Event, EventKind, TextCompleted};
use contract::{ActionId, ErrorCode, TurnId};
use fakes::clock::FakeClock;
use log::{Error, Log};
use serde_json::json;

#[test]
fn a_new_session_directory_holds_the_log_the_lock_and_artifacts_and_nothing_else() {
    let tmp = TestDir::new("layout");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    log.append(&session_started(), None, None).unwrap();
    let dir = tmp.session(&id("s_1"));
    let mut entries: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    entries.sort();
    assert_eq!(entries, ["artifacts", "events.jsonl", "session.lock"]);
    assert!(dir.join("artifacts").is_dir());
}

#[test]
fn a_session_directory_is_created_once() {
    let tmp = TestDir::new("twice");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    drop(log);
    assert!(Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).is_err());
}

#[test]
fn durable_lines_carry_contiguous_seq_and_ephemeral_lines_reach_no_file() {
    let tmp = TestDir::new("seq");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    let first = log.append(&session_started(), None, None).unwrap();
    let delta = log.append(&delta("Hel"), None, None).unwrap();
    log.append(&empty("step_started"), None, None).unwrap();
    assert_eq!(first.seq.map(|s| s.0), Some(0));
    assert_eq!(delta.seq, None);
    assert_eq!(delta.kind(), EventKind::AssistantMessageDelta);
    assert_eq!(
        kinds_and_seqs(&tmp.session(&id("s_1"))),
        [
            (EventKind::SessionStarted, Some(0)),
            (EventKind::StepStarted, Some(1)),
        ]
    );
}

#[test]
fn a_line_carries_the_envelope_the_log_fills_in() {
    let tmp = TestDir::new("envelope");
    let clock = FakeClock::new();
    let log = Log::create(tmp.path(), id("s_9"), clock.clone()).unwrap();
    let returned = log
        .append(
            &empty("assistant_message_started"),
            Some(TurnId("t_1".into())),
            Some(ActionId("a_1".into())),
        )
        .unwrap();
    let lines = common::lines(&tmp.session(&id("s_9")));
    let line = &lines[0];
    assert_eq!(line["session_id"], id("s_9").as_str());
    assert_eq!(line["schema_version"], 1);
    assert_eq!(line["turn_id"], "t_1");
    assert_eq!(line["action_id"], "a_1");
    assert_eq!(line["payload"], serde_json::json!({}));
    // FakeClock's wall time is the Unix epoch plus 1_700_000_000 seconds.
    assert_eq!(line["ts"], 1_700_000_000_000_u64);
    // What append returns is the line, byte for byte.
    let file = fs::read_to_string(tmp.session(&id("s_9")).join("events.jsonl")).unwrap();
    assert_eq!(file, serde_json::to_string(&returned).unwrap() + "\n");
    // No code under test waits on the clock here; it stamps data (ruling 6179406086).
    #[allow(
        clippy::disallowed_methods,
        reason = "no code under test waits on the clock (ruling 6179406086)"
    )]
    clock.advance(Duration::from_millis(5));
    log.append(&empty("step_started"), None, None).unwrap();
    let again = common::lines(&tmp.session(&id("s_9")));
    assert_eq!(again[1]["ts"], 1_700_000_000_005_u64);
}

/// The fsyncs a log has made once each event is appended, counted as
/// `docs/performance.md`, "Measuring", counts them: at the call site.
fn fsyncs_after_each(log: &Log, events: &[Event]) -> Vec<(&'static str, u64)> {
    let base = log.fsyncs();
    events
        .iter()
        .map(|e| {
            log.append(e, None, None).unwrap();
            (e.kind(), log.fsyncs() - base)
        })
        .collect()
}

#[test]
fn a_quiet_text_turn_costs_two_fsyncs_bracketing_the_model_request() {
    let tmp = TestDir::new("fsync-text");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    log.append(&session_started(), None, None).unwrap();
    let turn = [
        event("turn_started", json!({"input": []})),
        empty("step_started"),
        empty("assistant_message_started"),
        delta("hi"),
        message_completed(),
        event("turn_completed", json!({"outcome": "completed"})),
    ];
    // The count has risen when `assistant_message_started` returns, so the
    // line is on disk before the request is sent; `step_started` rides on it.
    assert_eq!(
        fsyncs_after_each(&log, &turn),
        [
            ("turn_started", 0),
            ("step_started", 0),
            ("assistant_message_started", 1),
            ("assistant_message_delta", 1),
            ("assistant_message_completed", 2),
            ("turn_completed", 2),
        ]
    );
}

#[test]
fn directory_added_is_fsynced_when_appended() {
    let tmp = TestDir::new("fsync-added");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    log.append(&session_started(), None, None).unwrap();
    let before = log.fsyncs();
    log.append(
        &Event::DirectoryAdded(contract::events::DirectoryAdded {
            path: "/shared".into(),
            inherited: false,
        }),
        None,
        None,
    )
    .unwrap();
    assert_eq!(log.fsyncs(), before + 1);
}

#[test]
fn text_completed_under_an_action_adds_no_fsync() {
    let tmp = TestDir::new("fsync-part");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    log.append(&session_started(), None, None).unwrap();
    let before = log.fsyncs();
    log.append(
        &Event::TextCompleted(TextCompleted {
            text: "Hi.".into(),
            provider_item: None,
        }),
        Some(TurnId("t_1".into())),
        Some(ActionId("a_1".into())),
    )
    .unwrap();
    assert_eq!(log.fsyncs(), before);
}

#[test]
fn a_tool_call_costs_two_fsyncs_the_first_before_it_runs() {
    let tmp = TestDir::new("fsync-tool");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    log.append(&session_started(), None, None).unwrap();
    let call = [
        event(
            "tool_call_requested",
            json!({"name": "shell", "arguments": {}}),
        ),
        tool_call_started(),
        event("tool_call_delta", json!({"text": "out"})),
        tool_call_completed(),
    ];
    assert_eq!(
        fsyncs_after_each(&log, &call),
        [
            ("tool_call_requested", 0),
            ("tool_call_started", 1),
            ("tool_call_delta", 1),
            ("tool_call_completed", 2),
        ]
    );
}

#[test]
fn a_process_an_extension_runs_is_fsynced_once_it_has_run() {
    let tmp = TestDir::new("fsync-exec");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    log.append(&session_started(), None, None).unwrap();
    let process = json!({"exit_code": 0, "timed_out": false});
    let effects = [
        event(
            "extension_exec",
            json!({"extension": "e", "program": "git", "args": [], "cwd": "/w", "process": process}),
        ),
        event(
            "shell_command",
            json!({"command": "ls", "output": "", "process": process}),
        ),
    ];
    assert_eq!(
        fsyncs_after_each(&log, &effects),
        [("extension_exec", 1), ("shell_command", 2)]
    );
}

#[test]
fn a_model_call_outside_the_conversation_is_fsynced_once_its_usage_is_recorded() {
    let tmp = TestDir::new("fsync-usage");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    let usage = event(
        "usage_recorded",
        json!({
            "generation_id": "g",
            "model": "p/m",
            "tokens": {"input": 1, "cache_read": 0, "cache_write": {}, "output": 1},
            "input_bytes": 1,
            "cost": null,
        }),
    );
    let base = log.fsyncs();
    // A reviewer's call belongs to no action, and no other line records it.
    log.append(&usage, None, None).unwrap();
    assert_eq!(log.fsyncs() - base, 1);
    // The conversation's call is recorded by `assistant_message_completed`.
    log.append(&usage, None, Some(ActionId("a_1".into())))
        .unwrap();
    assert_eq!(log.fsyncs() - base, 1);
}

#[test]
fn creating_a_session_fsyncs_the_parent_of_every_directory_it_makes() {
    let tmp = TestDir::new("fsync-create");
    let sessions = tmp.path().join("projects").join("k").join("sessions");
    // The test directory, `projects`, `k`, `sessions` and the session
    // directory are new, and each one's entry is fsynced in its parent; then
    // the session directory is, for the log, the lock and `artifacts/`.
    assert_eq!(
        Log::create(&sessions, id("s_1"), fakes::clock::FakeClock::new())
            .unwrap()
            .fsyncs(),
        6
    );
    // A second session also normalizes the existing sessions directory
    // (`docs/state.md`, "File permissions"): make_dir syncs its parent before
    // syncing the new session's entry and contents.
    assert_eq!(
        Log::create(&sessions, id("s_2"), fakes::clock::FakeClock::new())
            .unwrap()
            .fsyncs(),
        3
    );
}

#[test]
fn a_second_writer_refuses_and_names_the_holder() {
    let tmp = TestDir::new("lock");
    let _first = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    let Err(err) = Log::open(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()) else {
        panic!("a second writer opened the session");
    };
    let holder = format!("process {}", std::process::id());
    assert!(
        matches!(&err, Error::Held { holder: h, .. } if *h == holder),
        "{err:?}"
    );
    assert_eq!(err.code(), ErrorCode::SessionHeld);
    assert_eq!(
        err.to_string(),
        format!(
            "session {} is held by {holder}; only one Fiber process may write a session",
            id("s_1").as_str()
        )
    );
    let lock = fs::read_to_string(tmp.session(&id("s_1")).join("session.lock")).unwrap();
    assert_eq!(lock.trim(), std::process::id().to_string());
}

#[test]
fn a_holder_that_has_not_yet_recorded_its_pid_is_named_as_such() {
    let tmp = TestDir::new("lock-empty");
    drop(Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap());
    // A holder between taking the lock and writing its pid.
    let lock = tmp.session(&id("s_1")).join("session.lock");
    let holder = fs::OpenOptions::new().write(true).open(&lock).unwrap();
    holder.set_len(0).unwrap();
    holder.try_lock().unwrap();
    let Err(err) = Log::open(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()) else {
        panic!("opened a held session");
    };
    assert_eq!(
        err.to_string(),
        format!(
            "session {} is held by a process whose pid is not yet recorded; \
             only one Fiber process may write a session",
            id("s_1").as_str()
        )
    );
}

#[test]
fn a_writer_that_lets_go_clears_its_pid() {
    let tmp = TestDir::new("lock-clear");
    drop(Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap());
    let lock = tmp.session(&id("s_1")).join("session.lock");
    assert_eq!(fs::read_to_string(lock).unwrap(), "");
}

#[test]
fn the_lock_is_released_when_its_writer_is_dropped() {
    let tmp = TestDir::new("unlock");
    let first = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    first.append(&session_started(), None, None).unwrap();
    drop(first);
    let second = Log::open(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    let line = second.append(&empty("step_started"), None, None).unwrap();
    assert_eq!(line.seq.map(|s| s.0), Some(1));
}

#[test]
fn opening_a_missing_session_names_it() {
    let tmp = TestDir::new("missing");
    let Err(err) = Log::open(tmp.path(), id("s_none"), fakes::clock::FakeClock::new()) else {
        panic!("opened a session that does not exist");
    };
    assert_eq!(err.code(), ErrorCode::SessionNotFound);
    assert!(err.to_string().contains(id("s_none").as_str()), "{err}");
    assert!(!tmp.session(&id("s_none")).exists());
}

#[test]
fn a_reopened_session_continues_seq_where_it_left_off() {
    let tmp = TestDir::new("reopen");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    for _ in 0..3 {
        log.append(&empty("step_started"), None, None).unwrap();
    }
    drop(log);
    let log = Log::open(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    log.append(&empty("step_started"), None, None).unwrap();
    let seqs: Vec<_> = kinds_and_seqs(&tmp.session(&id("s_1")))
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    assert_eq!(seqs, [Some(0), Some(1), Some(2), Some(3)]);
}

#[test]
fn a_writer_truncates_a_torn_tail_before_appending() {
    let tmp = TestDir::new("torn-write");
    let log = Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    log.append(&session_started(), None, None).unwrap();
    drop(log);
    let path = tmp.session(&id("s_1")).join("events.jsonl");
    let whole = fs::read(&path).unwrap();
    let mut torn = whole.clone();
    torn.extend_from_slice(
        format!(
            r#"{{"kind":"step_started","session_id":"{}","ts":1,"sch"#,
            id("s_1").as_str()
        )
        .as_bytes(),
    );
    fs::write(&path, &torn).unwrap();

    let log = Log::open(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    assert_eq!(fs::read(&path).unwrap(), whole, "the partial line is gone");
    log.append(&empty("step_started"), None, None).unwrap();
    assert_eq!(
        kinds_and_seqs(&tmp.session(&id("s_1"))),
        [
            (EventKind::SessionStarted, Some(0)),
            (EventKind::StepStarted, Some(1)),
        ]
    );
}

#[test]
fn a_log_that_is_all_torn_tail_starts_again_at_seq_zero() {
    let tmp = TestDir::new("torn-all");
    drop(Log::create(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap());
    let path = tmp.session(&id("s_1")).join("events.jsonl");
    fs::write(&path, b"{\"kind\":\"sess").unwrap();
    let log = Log::open(tmp.path(), id("s_1"), fakes::clock::FakeClock::new()).unwrap();
    let line = log.append(&session_started(), None, None).unwrap();
    assert_eq!(line.seq.map(|s| s.0), Some(0));
    assert_eq!(lines(&tmp.session(&id("s_1"))).len(), 1);
}
