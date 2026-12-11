//! Binary-level tests of configured `tools."<name>".max_result_bytes`
//! (`docs/testing.md`, "Levels"): the built `fiber` runs in its own process
//! group with its own `FIBER_HOME`, holding an ordinary provider whose base
//! URL is the fake server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::path::PathBuf;
use std::process::Output;

use fakes::ProviderServer;
use serde_json::{Value, json};
use support::{Setup, function_call, hello, run_to_exit, stream};

/// A `session_status` line: ephemeral, and written by an observer thread, so
/// where it falls among the loop's own lines is not what these tests pin.
/// A `tool_call_delta` line is ephemeral too, and its count depends on
/// timing (`docs/tools.md`, "Progress").
fn is_ephemeral(line: &str) -> bool {
    line.contains(r#""kind":"session_status""#) || line.contains(r#""kind":"tool_call_delta""#)
}

/// One finished run: its exit code, stdout's lines, as text and parsed, and
/// stderr.
/// One finished run that keeps stdout's raw lines: the resume tests compare
/// them against the session log. Shared behaviour (`kinds`, `session_id`)
/// comes from the inner run.
struct RawRun {
    run: support::Run,
    raw: Vec<String>,
}

impl std::ops::Deref for RawRun {
    type Target = support::Run;

    fn deref(&self) -> &Self::Target {
        &self.run
    }
}

impl From<Output> for RawRun {
    fn from(output: Output) -> Self {
        let stdout = String::from_utf8(output.stdout).unwrap();
        let raw: Vec<String> = stdout
            .lines()
            .filter(|l| !is_ephemeral(l))
            .map(str::to_owned)
            .collect();
        let lines = raw
            .iter()
            .map(|l| serde_json::from_str(l).unwrap_or(Value::Null))
            .collect();
        Self {
            run: support::Run {
                code: output.status.code(),
                lines,
                stderr: String::from_utf8(output.stderr).unwrap(),
            },
            raw,
        }
    }
}

impl RawRun {
    /// The session's directory, from its id.
    fn session_dir(&self, setup: &Setup) -> PathBuf {
        let workspace = fs::canonicalize(setup.root.path()).unwrap();
        let key = log::project_key(&workspace);
        setup
            .home()
            .join("projects")
            .join(key)
            .join("sessions")
            .join(self.session_id())
    }

    /// Stdout's durable lines for its session, one per line with the newline.
    fn durable(&self) -> String {
        self.raw
            .iter()
            .zip(&self.lines)
            .filter(|(_, l)| {
                l.get("seq").is_some() && l["session_id"] == self.lines[0]["session_id"]
            })
            .map(|(raw, _)| format!("{raw}\n"))
            .collect()
    }
}

const TOOL_SESSION_START: [&str; 10] = [
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
];
const TOOL_CALL_AND_REPLY: [&str; 10] = [
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const TOOL_TURN_END: [&str; 2] = ["turn_completed", "fiber_exited"];

const RESUMED_TOOL_START: [&str; 10] = [
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
];
const RESUMED_TOOL_END: [&str; 10] = [
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];

/// Expected kinds for a turn whose first reply calls one tool and whose
/// second is `hello`. The reads-only call takes the fast path, with no
/// `permission_` line (`docs/permissions.md`, "Fast paths").
fn tool_kinds() -> Vec<&'static str> {
    [
        &TOOL_SESSION_START[..],
        &TOOL_CALL_AND_REPLY[..],
        &TOOL_TURN_END[..],
    ]
    .concat()
}

fn resumed_tool_kinds() -> Vec<&'static str> {
    [&RESUMED_TOOL_START[..], &RESUMED_TOOL_END[..]].concat()
}

/// Keeps process, call, step, and reply positions promised by the docs.
fn assert_tool_event_order(run: &RawRun) {
    let position = |kind| {
        run.lines
            .iter()
            .position(|line| line["kind"] == kind)
            .unwrap_or_else(|| panic!("missing {kind}"))
    };
    let kinds = support::kinds(&run.lines);
    if kinds.first() == Some(&"session_started") {
        support::assert_session_process_boundaries(
            &run.lines,
            run.session_id(),
            "`docs/events.md`, `session_started`: the first line of every session's log",
            "`docs/events.md`, `fiber_started`: a resumed process starts with this line",
            "`docs/events.md`, `fiber_exited`: the last line a process writes for a session",
        );
    } else {
        assert_eq!(kinds.first(), Some(&"fiber_started"));
        assert_eq!(kinds.last(), Some(&"fiber_exited"));
    }
    let preamble = position("preamble_built");
    let process = position("fiber_started");
    assert!(
        process < preamble,
        "the process starts before its preamble (`docs/events.md`, `Preamble`)"
    );
    if let Some(session) = run
        .lines
        .iter()
        .position(|line| line["kind"] == "session_started")
    {
        assert!(
            session < preamble,
            "the session starts before its preamble (`docs/events.md`, `Preamble`)"
        );
    }
    let turn = position("turn_started");
    let requested = position("tool_call_requested");
    let started = position("tool_call_started");
    let first_message = position("assistant_message_started");
    let request_message_completed = position("assistant_message_completed");
    let completed = position("tool_call_completed");
    assert!(
        requested < started,
        "a call starts after it is requested (`docs/tools.md`, `Before a call runs`)"
    );
    assert!(
        started < completed,
        "a call completes after it starts (`docs/events.md`, `tool_call_completed`)"
    );
    let steps: Vec<usize> = run
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line["kind"] == "step_started")
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        steps.len(),
        2,
        "one step per model reply (`docs/loop.md`, `One step`)"
    );
    assert!(
        turn < steps[0] && steps[0] < first_message && first_message < requested,
        "the turn and step open before the tool reply's request (`docs/loop.md`, `Starting a turn` and `One step`; `docs/events.md`, `text_completed`)"
    );
    assert!(
        requested < request_message_completed,
        "the request is an item of its assistant reply (`docs/events.md`, `text_completed`)"
    );
    assert!(
        completed < steps[1],
        "the next step follows the call result (`docs/loop.md`, `One step`)"
    );
    let reply_started = run
        .lines
        .iter()
        .rposition(|line| line["kind"] == "assistant_message_started")
        .expect("the text reply starts");
    let text = position("text_completed");
    let reply_completed = run
        .lines
        .iter()
        .rposition(|line| line["kind"] == "assistant_message_completed")
        .expect("the text reply completes");
    assert!(
        steps[1] < reply_started,
        "the reply starts in the next step (`docs/loop.md`, `One step`)"
    );
    assert!(
        reply_started < text,
        "reply items follow `assistant_message_started` (`docs/events.md`, `text_completed`)"
    );
    assert!(
        text < reply_completed,
        "reply items precede `assistant_message_completed` (`docs/events.md`, `text_completed`)"
    );
    let turn = position("turn_completed");
    let exit = position("fiber_exited");
    assert!(
        reply_completed < turn,
        "the turn completes after its reply (`docs/loop.md`, `Ending a turn`)"
    );
    assert!(
        turn < exit,
        "the process exits after the turn (`docs/events.md`, `fiber_exited`)"
    );
}

/// 300 bytes of `a`–`z` repeating with no newline.
fn long_bytes() -> String {
    (0..300)
        .map(|i| char::from(b'a' + u8::try_from(i % 26).unwrap()))
        .collect()
}

/// The shell's result text for `cat long.txt`: the 300 bytes, a newline,
/// then the exit line.
fn full_text() -> String {
    format!("{}\nExit code 0.\n", long_bytes())
}

fn write_config(setup: &Setup, tools: Value) {
    let config = json!({"model": "fake/m", "tools": tools});
    fs::write(setup.home().join("config.json"), config.to_string()).unwrap();
}

#[test]
fn a_new_session_cuts_a_shell_result_to_its_configured_cap() {
    let setup = Setup::new();
    fs::write(setup.root.path().join("long.txt"), long_bytes()).unwrap();
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": "cat long.txt"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    write_config(&setup, json!({"shell": {"max_result_bytes": 100}}));

    let output = run_to_exit(setup.deadline, "fiber ask", setup.fiber(&["ask", "go"]));
    let run = RawRun::from(output);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    support::assert_kinds_multiset(&run.lines, &tool_kinds(), &[], None, support::COUNT_DOC);
    assert_tool_event_order(&run);
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    let full = full_text();
    assert_eq!(full.len(), 314);
    let action = completed["action_id"].as_str().unwrap();
    let artifact = format!("artifacts/{action}.txt");
    assert_eq!(completed["payload"]["artifact"], artifact.as_str());
    let dir = run.session_dir(&setup);
    let path = dir.join(&artifact);
    assert_eq!(fs::read_to_string(&path).unwrap(), full);
    assert_eq!(
        completed["payload"]["content"][0]["text"],
        format!(
            "{}\n[214 bytes cut. The full output is in {}; read it with `read`.]\n{}",
            &full[..50],
            path.display(),
            &full[264..]
        )
    );
    let durable = run.durable();
    assert_eq!(
        fs::read_to_string(dir.join("events.jsonl")).unwrap(),
        durable
    );
}

#[test]
fn a_resumed_session_cuts_a_shell_result_to_its_configured_cap() {
    let setup = Setup::new();
    fs::write(setup.root.path().join("long.txt"), long_bytes()).unwrap();
    let server = ProviderServer::start([
        hello(),
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": "cat long.txt"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);

    let first = RawRun::from(run_to_exit(
        setup.deadline,
        "fiber ask",
        setup.fiber(&["ask", "one"]),
    ));
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    write_config(&setup, json!({"shell": {"max_result_bytes": 100}}));
    let second = RawRun::from(run_to_exit(
        setup.deadline,
        "fiber ask --resume",
        setup.fiber(&["ask", "--resume", &id, "go"]),
    ));
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    support::assert_kinds_multiset(
        &second.lines,
        &resumed_tool_kinds(),
        &[],
        None,
        support::COUNT_DOC,
    );
    assert_tool_event_order(&second);

    let completed = second
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    let full = full_text();
    let action = completed["action_id"].as_str().unwrap();
    let artifact = format!("artifacts/{action}.txt");
    assert_eq!(completed["payload"]["artifact"], artifact.as_str());
    let dir = second.session_dir(&setup);
    let path = dir.join(&artifact);
    assert_eq!(fs::read_to_string(&path).unwrap(), full);
    assert_eq!(
        completed["payload"]["content"][0]["text"],
        format!(
            "{}\n[214 bytes cut. The full output is in {}; read it with `read`.]\n{}",
            &full[..50],
            path.display(),
            &full[264..]
        )
    );
    let log = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    assert!(log.starts_with(&first.durable()));
    assert_eq!(&log[first.durable().len()..], &second.durable());
    let seqs: Vec<u64> = log
        .lines()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["seq"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert_eq!(seqs, (0..seqs.len() as u64).collect::<Vec<_>>());
}

#[test]
fn a_new_session_cuts_a_read_at_its_configured_cap_with_no_artifact() {
    let setup = Setup::new();
    let line = format!("{}\n", "a".repeat(63));
    fs::write(setup.root.path().join("lines.txt"), line.repeat(3)).unwrap();
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_read",
            "read",
            &json!({"path": "lines.txt"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    write_config(&setup, json!({"read": {"max_result_bytes": 100}}));

    let output = run_to_exit(setup.deadline, "fiber ask", setup.fiber(&["ask", "go"]));
    let run = RawRun::from(output);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    support::assert_kinds_multiset(&run.lines, &tool_kinds(), &[], None, support::COUNT_DOC);
    assert_tool_event_order(&run);
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(
        completed["payload"]["content"][0]["text"],
        format!("{line}[Showing lines 1-1 of 3. Continue with offset=2.]")
    );
    assert_eq!(completed["payload"].get("artifact"), None);
    let dir = run.session_dir(&setup);
    let artifacts = dir.join("artifacts");
    assert!(
        !artifacts.is_dir() || fs::read_dir(&artifacts).unwrap().next().is_none(),
        "a cut read writes no artifact"
    );
    let durable = run.durable();
    assert_eq!(
        fs::read_to_string(dir.join("events.jsonl")).unwrap(),
        durable
    );
}
