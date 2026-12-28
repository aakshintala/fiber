//! End-to-end tests of Fiber delegates (`docs/delegates.md`): a parent
//! session spawns a child `fiber session` through `delegate_spawn`, and the
//! child's end wakes the parent. The built `fiber` runs in its own process
//! group with its own `FIBER_HOME`. Parent and child use two fake models,
//! `pa/m` and `pb/m`, on two provider servers, so each side's requests read
//! back separately. The binary-level fixtures (`support::Setup`,
//! `support::Socket`, the streams and `support::run_to_exit`) are shared;
//! only the delegate shapes live here.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    reason = "test helpers; a failure is the test's; a live test prints its outcome"
)]

use crate::extension_harness;
use crate::support;

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::Duration;

use contract::events::{
    DelegateStarted, Event, EventKind, FiberExited, FiberStarted, FinalMessage, JobCompleted,
    JobStarted, Outcome, Parent, SessionStarted, Variables, VariablesSource,
};
use contract::shapes::{Usage, Worktree};
use contract::{ActionId, JobId, SessionId};
use extension_harness::{send, until_session, until_session_close};
use fakes::{ProviderServer, Request, Response, Watchdog};
use log::Log;
use serde_json::{Value, json};
use support::pty::{Grid, Mark, Run};
use support::{Deadline, KillGroup, SessionGuard, function_call};

/// Installs provider `name` with model `m` on `protocol` at `url`, with
/// `extra` merged into the model's fields (such as `thinking_levels`).
fn install_url(
    setup: &support::Setup,
    name: &str,
    url: &str,
    protocol: &str,
    extra: &serde_json::Value,
    probe: Option<std::sync::mpsc::Sender<()>>,
) {
    let source = setup.root.path().join(format!("src-{name}"));
    let mut manifest = json!({"name": name, "version": "v0.0.0", "fiber": "0.0.0", "api": 1});
    manifest["providers"] = Value::Object(
        [(name.to_owned(), json!([format!("{url}/v1")]))]
            .into_iter()
            .collect(),
    );
    support::write_json(&source.join("extension.json"), &manifest);
    // The reviewer asks in prose here: the fake servers script its replies
    // as text and tell its requests from a session's by their lack of tools.
    let mut model = json!({"id": "m", "protocol": protocol, "base_url": format!("{url}/v1"), "context_window": 100000,
        "compat": {"tool_choice": "ignored"}});
    for (key, value) in extra.as_object().unwrap() {
        model[key] = value.clone();
    }
    support::write_json(
        &source.join(format!("providers/{name}.json")),
        &json!({
            "name": name,
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [model]
        }),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        probe,
    );
}

/// Installs the parent's `pa/m` and the child's `pb/m` on `protocol` at the
/// two base URLs, and configures the parent's model and reviewer.
fn providers_url(setup: &support::Setup, parent: &str, child: &str, protocol: &str) {
    install_url(setup, "pa", parent, protocol, &json!({}), None);
    install_url(setup, "pb", child, protocol, &json!({}), None);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"}}),
    );
}

/// Installs the parent's `pa/m` and the child's `pb/m` on `openai-responses`.
fn providers(setup: &support::Setup, parent: &ProviderServer, child: &ProviderServer) {
    providers_url(setup, &parent.url(), &child.url(), "openai-responses");
}

/// A standing allow for `delegate_spawn`, `delegate_fork` and
/// `delegate_message`: `always_reviewed` skips it, so the reviewer is
/// still asked.
fn standing_allow(setup: &support::Setup) {
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n{}\n",
            json!({"decision": "allow", "tool": "delegate_spawn", "prefix": ""}),
            json!({"decision": "allow", "tool": "delegate_fork", "prefix": ""}),
            json!({"decision": "allow", "tool": "delegate_message", "prefix": ""})
        ),
    )
    .unwrap();
}

/// Sets the person-level reviewer choice used when each new process loads its
/// configuration.
fn set_reviewer_enabled(setup: &support::Setup, enabled: bool) {
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["reviewer"]["enabled"] = json!(enabled);
    support::write_json(&path, &config);
}

/// Checks the delegate reviewer option: spawn and fork expose the optional
/// `auto`/`yolo` enum, while delegate_message has no child-mode option.
fn assert_reviewer_schema(request: &Value, tool_name: &str, expected_modes: Option<&[&str]>) {
    let tool = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == tool_name)
        .unwrap_or_else(|| panic!("the request declares {tool_name}"));
    let schema = &tool["parameters"];
    assert_eq!(schema["additionalProperties"], false);
    let properties = schema["properties"].as_object().unwrap();
    for key in ["reviewer.enabled", "reviewer_enabled"] {
        assert!(!properties.contains_key(key), "{tool_name} exposes {key}");
    }
    match expected_modes {
        Some(modes) => {
            let reviewer = properties
                .get("reviewer")
                .unwrap_or_else(|| panic!("{tool_name} exposes the reviewer option"));
            assert_eq!(reviewer["type"], "string");
            assert_eq!(reviewer["enum"], json!(modes));
            assert!(
                !schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|required| required.as_str() == Some("reviewer")),
                "{tool_name} reviewer remains optional"
            );
        }
        None => assert!(
            !properties.contains_key("reviewer"),
            "{tool_name} does not expose reviewer"
        ),
    }
}

/// The session keeps serving instead of idling out: an exit proves the run
/// ended on its own.
fn slow_idle(setup: &support::Setup) {
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["session"]["idle_exit_ms"] = json!(3600000);
    config["reviewer"]["model"] = json!("pa/m");
    support::write_json(&path, &config);
}

/// The sessions directory for a session in `workspace`.
fn sessions_in(home: &Path, workspace: &Path) -> PathBuf {
    let workspace = fs::canonicalize(workspace).unwrap();
    let key = log::project_key(&workspace);
    home.join("projects").join(key).join("sessions")
}

/// The sessions directory for `fiber ask`: its workspace is the launch
/// directory, the test root.
fn ask_sessions(setup: &support::Setup) -> PathBuf {
    sessions_in(&setup.home(), setup.root.path())
}

/// Arms the watchdog for `setup`: every child holds the test root on its
/// command line, so a failing test leaves no child behind. First, before
/// any fallible step.
fn arm(setup: &support::Setup) -> SessionGuard {
    SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    )
}

/// An `openai-responses` stream answering `text`: what a reviewer verdict
/// and a delegate's final message read as.
fn text_reply(text: &str) -> Response {
    support::stream(&[json!({"type": "response.output_item.done", "item": {
        "type": "message", "content": [{"type": "output_text", "text": text}]
    }})])
}

/// A `delegate_fork` call with `prompt`: the parent's first reply.
fn fork_call(prompt: &str) -> Value {
    function_call(
        "call_fork",
        "delegate_fork",
        &json!({"description": "scan", "prompt": prompt}),
    )
}

/// A `delegate_spawn` call for `model`: the parent's first reply.
fn spawn_call(model: &str) -> Value {
    function_call(
        "call_delegate",
        "delegate_spawn",
        &json!({"description": "scan", "prompt": "say hello", "model": model}),
    )
}

/// Reads `path` as one JSON value per line, skipping blank lines. A path
/// that does not exist yet reads as empty.
fn read_lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The `tool_call_completed` line for the log's one call of `name`.
fn completed_for(lines: &[Value], name: &str) -> Value {
    let requested = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == name)
        .unwrap_or_else(|| panic!("no {name} call in {:?}", owned_kinds(lines)));
    let action = requested["action_id"].as_str().unwrap();
    lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
        .unwrap()
        .clone()
}

/// The payload of the log's one `kind` line.
fn one(lines: &[Value], kind: &str) -> Value {
    let mut found = lines.iter().filter(|line| line["kind"] == kind);
    let line = found
        .next()
        .unwrap_or_else(|| panic!("no {kind} in {:?}", owned_kinds(lines)));
    assert!(found.next().is_none(), "two {kind} lines");
    line["payload"].clone()
}

/// The log's kinds as owned strings, for a failure: the log keeps
/// `session_status`, which [`support::kinds`] filters out.
fn owned_kinds(lines: &[Value]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line["kind"].as_str().unwrap().to_owned())
        .collect()
}

/// The durable lines of `lines`: ask stdout and socket captures carry
/// ephemeral lines (message deltas, acknowledgements, queue notices)
/// without `seq`, which the durable log never holds.
fn durable_lines(lines: &[Value]) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line.get("seq").is_some())
        .cloned()
        .collect()
}

#[test]
fn ordered_projections_set_aside_exactly_the_independent_kinds() {
    let lines = support::expected(&[
        "clients",
        "turn_started",
        "session_status",
        "usage_recorded",
        "attention",
        "command_accepted",
        "date_changed",
        "turn_completed",
        "job_delta",
        "unknown_future_kind",
    ]);
    let expected = [
        "turn_started",
        "usage_recorded",
        "command_accepted",
        "turn_completed",
        "job_delta",
        "unknown_future_kind",
    ];
    // The set-aside list is fixed (`docs/testing.md`, "Event streams"):
    // `clients`, `session_status`, `attention` and `date_changed` never
    // reach the ordered projection, whatever positions they held.
    assert_eq!(support::kinds(&lines), expected);
}

#[test]
fn event_windows_preserve_multiplicity_without_pinning_independent_order() {
    // Delegate Events promises the anchors, not finish versus copied usage.
    for members in [
        ["usage_recorded", "delegate_finished"],
        ["delegate_finished", "usage_recorded"],
    ] {
        for date_position in 0..=4 {
            let mut lines =
                support::expected(&["turn_completed", members[0], members[1], "job_completed"]);
            lines[0]["turn_id"] = json!("t_cancel");
            lines[3]["payload"] = json!({"job_id": "j_cancel"});
            lines.insert(date_position, json!({"kind": "date_changed"}));
            let lo = lines
                .iter()
                .position(|line| line["turn_id"] == "t_cancel")
                .unwrap();
            let hi = lines
                .iter()
                .position(|line| line["payload"]["job_id"] == "j_cancel")
                .unwrap();
            assert_eq!(lines[lo]["kind"], "turn_completed");
            assert_eq!(lines[hi]["kind"], "job_completed");
            support::assert_set_between(&lines, lo, hi, &["usage_recorded", "delegate_finished"]);
        }
    }
    let empty = support::expected(&["turn_completed", "job_completed"]);
    support::assert_set_between(&empty, 0, 1, &[]);
    let repeated = support::expected(&[
        "turn_completed",
        "usage_recorded",
        "usage_recorded",
        "job_completed",
    ]);
    support::assert_set_between(&repeated, 0, 3, &["usage_recorded", "usage_recorded"]);
}

#[test]
fn event_windows_reject_missing_extra_duplicate_and_invalid_anchors() {
    for members in [
        vec!["delegate_finished"],
        vec!["usage_recorded", "delegate_finished", "extra"],
        vec!["usage_recorded", "usage_recorded", "delegate_finished"],
    ] {
        let mut kinds = vec!["turn_completed"];
        kinds.extend(members);
        kinds.push("job_completed");
        let lines = support::expected(&kinds);
        assert!(
            std::panic::catch_unwind(|| support::assert_set_between(
                &lines,
                0,
                lines.len() - 1,
                &["usage_recorded", "delegate_finished"]
            ))
            .is_err(),
            "accepted {kinds:?}"
        );
    }
    let lines = support::expected(&["turn_completed", "usage_recorded", "job_completed"]);
    for (lo, hi) in [
        (0, 0),
        (1, 1),
        (2, 1),
        (0, 3),
        (0, 4),
        (3, 4),
        (usize::MAX, 0),
    ] {
        assert!(
            std::panic::catch_unwind(|| support::assert_set_between(
                &lines,
                lo,
                hi,
                &["usage_recorded"]
            ))
            .is_err(),
            "accepted anchors {lo}, {hi}"
        );
    }
    // Exact membership is not permission to reverse a promised relation.
    let reversed = support::expected(&[
        "fiber_started",
        "delegate_started",
        "job_started",
        "fiber_exited",
    ]);
    support::assert_set_between(&reversed, 0, 3, &["job_started", "delegate_started"]);
    assert!(
        std::panic::catch_unwind(|| assert_eq!(
            support::kinds(&reversed[1..3]),
            ["job_started", "delegate_started"]
        ))
        .is_err()
    );
}

/// The cancellation window holds one usage and one finish, in either
/// order; the turn end, the finish and the job end after it hold
/// `expected` as a set. The window's finish names its job, which the
/// caller checks against the cited delegate relations
/// (`docs/events.md`, "Jobs").
fn cancellation_kinds<'a>(lines: &'a [Value], lo: usize, hi: usize, expected: &[&str]) -> &'a str {
    // `docs/events.md`, "Usage and notices": one copied usage and one finish
    // per run, in either order within the window; the turn end and the job
    // end bound it.
    support::assert_set_between(lines, lo, hi, &["usage_recorded", "delegate_finished"]);
    let finish = lines[lo + 1..hi]
        .iter()
        .find(|line| line["kind"] == "delegate_finished")
        .expect("the window holds the delegate finish");
    let job = finish
        .get("payload")
        .and_then(|payload| payload.get("job_id"))
        .and_then(Value::as_str)
        .expect("the finish names its job");
    let mut outer: Vec<Value> = lines[..=lo].to_vec();
    outer.extend(lines[hi..].to_vec());
    outer.push(finish.clone());
    support::assert_kinds_multiset(&owned_kinds(&outer), expected, &[], None, COUNT_DOC);
    job
}

#[test]
fn cancellation_windows_allow_both_usage_positions_but_require_one_call() {
    // One complete delegate run around the window: the usage and the
    // finish float within it, while the cited finish relation is pinned.
    for interior in [
        vec!["usage_recorded", "delegate_finished"],
        vec!["delegate_finished", "usage_recorded"],
    ] {
        let usage_first = interior[0] == "usage_recorded";
        let mut kinds = vec!["job_started", "delegate_started", "turn_completed"];
        kinds.extend(interior);
        kinds.extend(["job_completed", "fiber_exited"]);
        let mut lines = support::expected(&kinds);
        for line in &mut lines {
            if [
                "job_started",
                "delegate_started",
                "delegate_finished",
                "job_completed",
            ]
            .contains(&line["kind"].as_str().unwrap())
            {
                line["payload"]["job_id"] = json!("j_cancel");
            }
        }
        // The window's run keeps the cited start relation in both orders;
        // the outer set counts the run's start kinds too.
        let job = cancellation_kinds(
            &lines,
            2,
            5,
            &[
                "job_started",
                "delegate_started",
                "turn_completed",
                "delegate_finished",
                "job_completed",
                "fiber_exited",
            ],
        );
        support::assert_promised_order(
            &lines,
            job,
            ("job_started", "delegate_started"),
            support::Relation::After,
            DELEGATE_START_DOC,
        );
        // Only usage-before-finish keeps the cited end relation: the finish
        // is written just before its completion with no yield between
        // (`crates/loop/src/jobs.rs`, `write_end`), so an ordered line after
        // the finish breaks adjacency in the full stream.
        if usage_first {
            support::assert_promised_order(
                &lines,
                job,
                ("delegate_finished", "job_completed"),
                support::Relation::JustBefore,
                DELEGATE_END_DOC,
            );
        } else {
            assert!(
                std::panic::catch_unwind(|| support::assert_promised_order(
                    &lines,
                    job,
                    ("delegate_finished", "job_completed"),
                    support::Relation::JustBefore,
                    DELEGATE_END_DOC,
                ))
                .is_err(),
                "accepted usage between a just-before pair"
            );
        }
    }
    for interior in [
        vec!["delegate_finished"],
        vec!["delegate_finished", "usage_recorded", "usage_recorded"],
    ] {
        let mut kinds = vec!["job_started", "delegate_started", "turn_completed"];
        kinds.extend(interior);
        kinds.push("job_completed");
        let lines = support::expected(&kinds);
        assert!(
            std::panic::catch_unwind(|| cancellation_kinds(
                &lines,
                2,
                lines.len() - 1,
                &[
                    "turn_completed",
                    "delegate_finished",
                    "job_completed",
                    "fiber_exited",
                ],
            ))
            .is_err()
        );
    }
}

/// The verbatim count rule the multiset calls cite
/// (`docs/testing.md`, "Event streams").
const COUNT_DOC: &str = r#"`docs/testing.md`, "Event streams": - the event kinds as a set with counts, so a duplicated or missing event fails"#;

/// The combined citation the `job_delta` exclusion carries: the narrow
/// exception (`docs/testing.md`, "Event streams") and the ephemeral-progress
/// definition it names (`docs/events.md`, "`job_delta`").
const IGNORE_JOB_DELTA_DOC: &str = r#"docs/testing.md, Event streams: A documented variable-progress kind, such as `job_delta`, may be excluded from the multiset only when its count is not under test.; `docs/events.md`, "`job_delta`": Ephemeral. Progress for clients, paced as `tool_call_delta` is."#;

/// The verbatim source promise the delegate-start assertions cite
/// (`docs/events.md`, "Jobs").
const DELEGATE_START_DOC: &str = r#"`docs/events.md`, "`delegate_started`": Durable. Written after `job_started`, for each run."#;

/// The verbatim source promise the delegate-end assertions cite
/// (`docs/events.md`, "Jobs").
const DELEGATE_END_DOC: &str =
    r#"`docs/events.md`, "`delegate_finished`": Durable. Written just before `job_completed`."#;

/// Verbatim lifecycle sources for the session-boundary assertions below.
const SESSION_FIRST_DOC: &str =
    r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#;
const PROCESS_START_DOC: &str = r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#;
const PROCESS_END_DOC: &str =
    r#"`docs/events.md`, "`fiber_exited`": Durable. The last line a process writes for a session."#;

#[test]
fn multiset_passes_reordered_and_catches_duplicate_missing_extra() {
    let lines = ["turn_started", "usage_recorded", "turn_completed"]
        .map(String::from)
        .to_vec();
    support::assert_kinds_multiset(
        &lines,
        &["turn_completed", "turn_started", "usage_recorded"],
        &[],
        None,
        COUNT_DOC,
    );
    let mut duplicated = lines.clone();
    duplicated.push(String::from("usage_recorded"));
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &duplicated,
            &["turn_started", "usage_recorded", "turn_completed"],
            &[],
            None,
            COUNT_DOC
        ))
        .is_err(),
        "accepted a duplicated ordered kind"
    );
    let missing = lines[..2].to_vec();
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &missing,
            &["turn_started", "usage_recorded", "turn_completed"],
            &[],
            None,
            COUNT_DOC
        ))
        .is_err(),
        "accepted a missing ordered kind"
    );
    let mut extra = lines.clone();
    extra.push(String::from("step_started"));
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &extra,
            &["turn_started", "usage_recorded", "turn_completed"],
            &[],
            None,
            COUNT_DOC
        ))
        .is_err(),
        "accepted an extra ordered kind"
    );
}

#[test]
fn multiset_counts_fixed_set_aside_and_ignores_the_rest() {
    // One `clients` line per attach is fixed, so it is counted; the other
    // set-aside lines hold no position and are ignored.
    let lines = [
        "clients",
        "turn_started",
        "session_status",
        "attention",
        "turn_completed",
        "date_changed",
    ]
    .map(String::from)
    .to_vec();
    support::assert_kinds_multiset(
        &lines,
        &["clients", "turn_started", "turn_completed"],
        &["clients"],
        None,
        COUNT_DOC,
    );
    let mut two = lines.clone();
    two.push(String::from("clients"));
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &two,
            &["clients", "turn_started", "turn_completed"],
            &["clients"],
            None,
            COUNT_DOC
        ))
        .is_err(),
        "accepted two `clients` lines against one fixed"
    );
    let none: Vec<String> = lines
        .iter()
        .filter(|line| line.as_str() != "clients")
        .cloned()
        .collect();
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &none,
            &["clients", "turn_started", "turn_completed"],
            &["clients"],
            None,
            COUNT_DOC
        ))
        .is_err(),
        "accepted no `clients` line against one fixed"
    );
    // An unlisted set-aside kind never fails the multiset, however many
    // lines it holds.
    let mut dates = lines.clone();
    dates.push(String::from("date_changed"));
    support::assert_kinds_multiset(
        &dates,
        &["clients", "turn_started", "turn_completed"],
        &["clients"],
        None,
        COUNT_DOC,
    );
}

#[test]
fn multiset_counts_a_set_aside_line_under_test() {
    // Naming a set-aside kind makes its count exact: a duplicate, a miss
    // and an extra each fail.
    let lines = ["turn_started", "session_status", "turn_completed"]
        .map(String::from)
        .to_vec();
    support::assert_kinds_multiset(
        &lines,
        &["turn_started", "session_status", "turn_completed"],
        &["session_status"],
        None,
        COUNT_DOC,
    );
    let mut duplicated = lines.clone();
    duplicated.push(String::from("session_status"));
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &duplicated,
            &["turn_started", "session_status", "turn_completed"],
            &["session_status"],
            None,
            COUNT_DOC
        ))
        .is_err(),
        "accepted a duplicated line under test"
    );
    let missing: Vec<String> = lines
        .iter()
        .filter(|line| line.as_str() != "session_status")
        .cloned()
        .collect();
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &missing,
            &["turn_started", "session_status", "turn_completed"],
            &["session_status"],
            None,
            COUNT_DOC
        ))
        .is_err(),
        "accepted a missing line under test"
    );
}

#[test]
fn multiset_excludes_job_delta_only_when_uncounted() {
    let lines: Vec<String> = ["turn_started", "usage_recorded", "turn_completed"]
        .into_iter()
        .chain(["job_delta"; 3])
        .map(String::from)
        .collect();
    // Zero, one and several deltas all pass while excluded ...
    for deltas in [0, 1, 3] {
        let lines: Vec<String> = ["turn_started", "usage_recorded", "turn_completed"]
            .into_iter()
            .chain(std::iter::repeat_n("job_delta", deltas))
            .map(String::from)
            .collect();
        support::assert_kinds_multiset(
            &lines,
            &["turn_started", "usage_recorded", "turn_completed"],
            &[],
            Some(IGNORE_JOB_DELTA_DOC),
            COUNT_DOC,
        );
    }
    // ... without weakening the other counts.
    let mut duplicated = lines.clone();
    duplicated.push(String::from("usage_recorded"));
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &duplicated,
            &["turn_started", "usage_recorded", "turn_completed"],
            &[],
            Some(IGNORE_JOB_DELTA_DOC),
            COUNT_DOC
        ))
        .is_err(),
        "excluded deltas weakened another count"
    );
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &lines,
            &[
                "turn_started",
                "usage_recorded",
                "turn_completed",
                "job_delta"
            ],
            &[],
            Some(IGNORE_JOB_DELTA_DOC),
            COUNT_DOC
        ))
        .is_err(),
        "accepted `job_delta` expected while excluded"
    );
}

#[test]
fn multiset_rejects_set_aside_expected_but_uncounted() {
    let lines = ["turn_started", "clients", "turn_completed"]
        .map(String::from)
        .to_vec();
    assert!(
        std::panic::catch_unwind(|| support::assert_kinds_multiset(
            &lines,
            &["turn_started", "clients", "turn_completed"],
            &[],
            None,
            COUNT_DOC
        ))
        .is_err(),
        "accepted a set-aside kind expected but not counted"
    );
    // A counted set-aside kind may be absent from `expected` to assert its
    // expected count is zero.
    let lines = ["turn_started", "turn_completed"]
        .map(String::from)
        .to_vec();
    support::assert_kinds_multiset(
        &lines,
        &["turn_started", "turn_completed"],
        &["clients"],
        None,
        COUNT_DOC,
    );
}

/// A line of kind `kind` for delegate job `job`.
fn job_line(kind: &str, job: &str) -> Value {
    json!({"kind": kind, "payload": {"job_id": job}})
}

/// A line of kind `kind` in session `session`.
fn session_line(kind: &str, session: &str) -> Value {
    json!({"kind": kind, "session_id": session, "payload": {}})
}

#[test]
fn promised_order_checks_every_run_with_the_cited_line() {
    let start_doc = r#"`docs/events.md`, "`delegate_started`": Durable. Written after `job_started`, for each run."#;
    let end_doc =
        r#"`docs/events.md`, "`delegate_finished`": Durable. Written just before `job_completed`."#;
    let run = |job: &str| {
        vec![
            job_line("job_started", job),
            job_line("turn_started", job),
            job_line("delegate_started", job),
            job_line("delegate_finished", job),
            job_line("job_completed", job),
        ]
    };
    let mut lines = run("j1");
    lines.extend(run("j1"));
    support::assert_promised_order(
        &lines,
        "j1",
        ("job_started", "delegate_started"),
        support::Relation::After,
        start_doc,
    );
    support::assert_promised_order(
        &lines,
        "j1",
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        end_doc,
    );
    // A reversal in the second run fails, and the failure names the doc line.
    let mut reversed = run("j1");
    let mut second = run("j1");
    second.swap(0, 2);
    reversed.extend(second);
    let failure = std::panic::catch_unwind(|| {
        support::assert_promised_order(
            &reversed,
            "j1",
            ("job_started", "delegate_started"),
            support::Relation::After,
            start_doc,
        )
    });
    let message = failure
        .unwrap_err()
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(
        message.contains(start_doc),
        "reversal failure does not cite its doc line: {message}"
    );
    // An absence in one run fails even when the other run holds the pair.
    let mut absent = run("j1");
    absent.extend(vec![
        job_line("job_started", "j1"),
        job_line("turn_started", "j1"),
        job_line("job_completed", "j1"),
    ]);
    assert!(
        std::panic::catch_unwind(|| support::assert_promised_order(
            &absent,
            "j1",
            ("job_started", "delegate_started"),
            support::Relation::After,
            start_doc
        ))
        .is_err(),
        "accepted a run missing its delegate start"
    );
    // Another job cannot supply the pair: its lines interleave freely but
    // never satisfy this job's assertion.
    let mut crossed = run("j2");
    crossed.extend(run("j1")[1..].to_vec());
    assert!(
        std::panic::catch_unwind(|| support::assert_promised_order(
            &crossed,
            "j1",
            ("job_started", "delegate_started"),
            support::Relation::After,
            start_doc
        ))
        .is_err(),
        "accepted another job's pair"
    );
    let mut interleaved = vec![job_line("job_started", "j1")];
    interleaved.extend(run("j2"));
    interleaved.push(job_line("delegate_started", "j1"));
    interleaved.push(job_line("delegate_finished", "j1"));
    interleaved.extend(run("j2"));
    interleaved.push(job_line("job_completed", "j1"));
    support::assert_promised_order(
        &interleaved,
        "j1",
        ("job_started", "delegate_started"),
        support::Relation::After,
        start_doc,
    );
    // Another job's ordered lines between the finish and its completion
    // fail `JustBefore`: adjacency is checked in the full ordered stream,
    // after removing only the set-aside kinds.
    assert!(
        std::panic::catch_unwind(|| support::assert_promised_order(
            &interleaved,
            "j1",
            ("delegate_finished", "job_completed"),
            support::Relation::JustBefore,
            end_doc
        ))
        .is_err(),
        "accepted another job's lines between a just-before pair"
    );
    // A set-aside kind between the pair is ignored, so adjacency still
    // holds.
    let mut set_aside = vec![
        job_line("job_started", "j1"),
        job_line("delegate_started", "j1"),
        job_line("delegate_finished", "j1"),
    ];
    set_aside.push(json!({"kind": "clients"}));
    set_aside.push(job_line("job_completed", "j1"));
    support::assert_promised_order(
        &set_aside,
        "j1",
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        end_doc,
    );
    // An ordered kind with no job between the pair fails it too.
    let mut jobless = vec![
        job_line("job_started", "j1"),
        job_line("delegate_started", "j1"),
        job_line("delegate_finished", "j1"),
    ];
    jobless.push(json!({"kind": "turn_completed"}));
    jobless.push(job_line("job_completed", "j1"));
    assert!(
        std::panic::catch_unwind(|| support::assert_promised_order(
            &jobless,
            "j1",
            ("delegate_finished", "job_completed"),
            support::Relation::JustBefore,
            end_doc
        ))
        .is_err(),
        "accepted an ordered line between a just-before pair"
    );
    // A same-job line between the finish and its completion fails only
    // `JustBefore`: the weaker relation still allows the interleaving.
    let middle = vec![
        job_line("job_started", "j1"),
        job_line("usage_recorded", "j1"),
        job_line("delegate_started", "j1"),
        job_line("delegate_finished", "j1"),
        job_line("usage_recorded", "j1"),
        job_line("job_completed", "j1"),
    ];
    assert!(
        std::panic::catch_unwind(|| support::assert_promised_order(
            &middle,
            "j1",
            ("delegate_finished", "job_completed"),
            support::Relation::JustBefore,
            end_doc
        ))
        .is_err(),
        "accepted a same-job line between a just-before pair"
    );
    support::assert_promised_order(
        &middle,
        "j1",
        ("job_started", "delegate_started"),
        support::Relation::After,
        start_doc,
    );
}

#[test]
fn lifecycle_edges_accept_complete_logs_and_reject_broken_ones() {
    let first_doc =
        r#"`docs/events.md`, "`session_started`": Durable. The first line of every session's log."#;
    let start_doc = r#"`docs/events.md`, "`fiber_started`": Durable. The first line a process writes when it resumes a session; in a new session it follows `session_started`, which is always the log's first line."#;
    let end_doc = r#"`docs/events.md`, "`fiber_exited`": Durable. The last line a process writes for a session."#;
    let complete: Vec<Value> = ["s1", "s2"]
        .iter()
        .flat_map(|session| {
            [
                session_line("session_started", session),
                session_line("fiber_started", session),
                session_line("clients", session),
                session_line("turn_started", session),
                session_line("fiber_exited", session),
                session_line("fiber_started", session),
                session_line("attention", session),
                session_line("turn_completed", session),
                session_line("fiber_exited", session),
            ]
        })
        .collect();
    support::assert_session_process_boundaries(&complete, "s1", first_doc, start_doc, end_doc);
    support::assert_session_process_boundaries(&complete, "s2", first_doc, start_doc, end_doc);
    let broken: Vec<(&str, Vec<Value>)> = vec![
        ("displaced first kind", {
            let mut lines = complete.clone();
            lines.swap(0, 3);
            lines
                .into_iter()
                .filter(|line| line["session_id"] == "s1")
                .collect()
        }),
        ("early process start", {
            ["fiber_started", "session_started", "fiber_exited"]
                .iter()
                .map(|kind| session_line(kind, "s1"))
                .collect()
        }),
        ("absent process start", {
            ["session_started", "turn_started", "fiber_exited"]
                .iter()
                .map(|kind| session_line(kind, "s1"))
                .collect()
        }),
        ("missing process exit", {
            [
                "session_started",
                "fiber_started",
                "turn_started",
                "fiber_started",
                "fiber_exited",
            ]
            .iter()
            .map(|kind| session_line(kind, "s1"))
            .collect()
        }),
        ("non-final process exit", {
            [
                "session_started",
                "fiber_started",
                "fiber_exited",
                "turn_started",
            ]
            .iter()
            .map(|kind| session_line(kind, "s1"))
            .collect()
        }),
        ("stray process exit", {
            [
                "session_started",
                "fiber_exited",
                "fiber_started",
                "fiber_exited",
            ]
            .iter()
            .map(|kind| session_line(kind, "s1"))
            .collect()
        }),
    ];
    for (case, lines) in &broken {
        assert!(
            std::panic::catch_unwind(|| support::assert_session_process_boundaries(
                lines, "s1", first_doc, start_doc, end_doc
            ))
            .is_err(),
            "accepted a log with {case}"
        );
    }
}

/// The `job_completed` line for `job`.
fn ended<'a>(lines: &'a [Value], job: &str) -> &'a Value {
    lines
        .iter()
        .find(|line| line["kind"] == "job_completed" && line["payload"]["job_id"] == job)
        .unwrap()
}

/// A running `fiber` process: its drained stdout lines, its stderr, and its
/// group, killed on drop. The watchdog is armed before spawning, so a
/// failing test leaves no child behind.
struct Running {
    child: Child,
    group: u32,
    _guard: KillGroup,
    _watchdog: Watchdog,
    lines: mpsc::Receiver<Value>,
    stderr: mpsc::Receiver<String>,
    /// The stderr text so far, appended by the drain thread: the
    /// closed-socket dump reads it while the session still runs.
    stderr_snapshot: Arc<Mutex<String>>,
    deadline: Deadline,
    /// The session `start` opened, for `connect`.
    id: Option<String>,
    /// Every line `wait_line` has taken, so `wait` returns the whole stream.
    taken: Vec<Value>,
    /// The sessions directory of the workspace the session runs in: the
    /// stall dump reads each session's log tail from it.
    sessions: PathBuf,
}

impl Running {
    /// Starts `fiber session --id <id>` with `extra` appended, draining
    /// stdout on a thread and keeping stderr for a failure.
    #[track_caller]
    fn start(setup: &support::Setup, id: &str, extra: &[&str]) -> Self {
        let workspace = setup.workspace();
        let mut args = vec!["session", "--id", id, "--workspace"];
        args.push(workspace.to_str().unwrap());
        args.extend(extra);
        let mut running = Self::spawn(setup, &args);
        running.id = Some(id.to_owned());
        running.sessions = sessions_in(&setup.home(), &setup.workspace());
        running
    }

    /// Spawns `fiber` with `args`, draining stdout on a thread and keeping
    /// stderr for a failure.
    #[track_caller]
    fn spawn(setup: &support::Setup, args: &[&str]) -> Self {
        let (running, _) = Self::spawn_stdin(setup, args, Stdio::null());
        running
    }

    /// As [`Running::spawn`], with `stdin`: the caller holds the returned
    /// stdin open, which a delegate reads as its lifeline.
    #[track_caller]
    fn spawn_stdin(
        setup: &support::Setup,
        args: &[&str],
        stdin: Stdio,
    ) -> (Self, Option<std::process::ChildStdin>) {
        Self::spawn_stdin_in(setup, args, stdin, setup.root.path())
    }

    fn spawn_stdin_in(
        setup: &support::Setup,
        args: &[&str],
        stdin: Stdio,
        workspace: &Path,
    ) -> (Self, Option<std::process::ChildStdin>) {
        fakes::warm_up(&crate::support::fiber_release_binary(), &["--bogus"], 2);
        let mut command = setup.fiber(args);
        command.stdin(stdin).current_dir(workspace);
        let mut child = command.spawn().unwrap();
        let stdin = child.stdin.take();
        let group = child.id();
        let guard = KillGroup(group);
        let watchdog = Watchdog::group(group);
        let stdout = child.stdout.take().unwrap();
        let stderr_pipe = child.stderr.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match tx.send(serde_json::from_str(&line.unwrap()).unwrap()) {
                    Ok(()) => {}
                    Err(mpsc::SendError(_)) => break,
                }
            }
        });
        let (err_tx, stderr) = mpsc::channel();
        // The snapshot keeps every stderr chunk as it arrives, so the
        // closed-socket dump reads what was written before the close; the
        // channel still delivers the whole text once at EOF.
        let stderr_snapshot = Arc::new(Mutex::new(String::new()));
        let stderr_copy = Arc::clone(&stderr_snapshot);
        thread::spawn(move || {
            let mut pipe = BufReader::new(stderr_pipe);
            let text = support::drain_stderr_to_snapshot(&mut pipe, &stderr_copy);
            match err_tx.send(text) {
                Ok(()) | Err(mpsc::SendError(_)) => {}
            }
        });
        (
            Self {
                child,
                group,
                _guard: guard,
                _watchdog: watchdog,
                lines,
                stderr,
                stderr_snapshot,
                deadline: setup.deadline,
                id: None,
                taken: Vec::new(),
                sessions: sessions_in(&setup.home(), workspace),
            },
            stdin,
        )
    }

    /// Connects a client to the started session's socket, on a thread
    /// bounded by the deadline.
    fn connect(&self, setup: &support::Setup) -> support::Socket {
        let id = self.id.as_deref().expect("connect needs a started session");
        support::Socket::connect(setup.deadline, &setup.session_socket(id))
    }

    /// Stdout lines until one completes `done`: the drain thread signals
    /// every line over the channel. One wait started at entry bounds the
    /// whole drain: each receive takes what remains of it, at most 10 s
    /// (the shared must-succeed bound), so endless unrelated output cannot
    /// postpone expiry, and a quiet hang fails fast.
    #[track_caller]
    fn wait_line(&mut self, what: &str, mut done: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let wait = self.deadline.start_wait();
        let before = self.taken.len();
        let mut got = Vec::new();
        loop {
            // Capped, never reset: the started wait's remainder shrinks as the drain runs.
            let left = wait.left().min(fakes::MUST_SUCCEED_WITHIN);
            if left.is_zero() {
                self.stall(
                    format!("waited until the deadline for {what}"),
                    before,
                    &got,
                )
            }
            match Deadline::after(left).recv(&self.lines) {
                Ok(line) => {
                    let stop = done(&line);
                    self.taken.push(line.clone());
                    got.push(line);
                    if stop {
                        return got;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => self.stall(
                    format!("waited {left:?} with no line for {what}"),
                    before,
                    &got,
                ),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.stall(format!("stdout ended before {what}"), before, &got)
                }
            }
        }
    }

    /// Fails a stalled `wait_line`: `headline`, then the durable lines read
    /// before the wait (`taken[..before]`), the root's stderr so far and the
    /// session log tails, then the `got` lines of the wait. A poisoned
    /// stderr lock yields what was captured and an unreadable log reads as
    /// empty, so the dump never replaces the timeout panic with its own.
    #[track_caller]
    fn stall(&self, headline: String, before: usize, got: &[Value]) -> ! {
        let stderr = self
            .stderr_snapshot
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        let logs = support::session_logs_tail(&self.sessions);
        panic!(
            "{}",
            stall_message(&headline, &self.taken[..before], &stderr, &logs, got)
        )
    }

    /// Stdout lines until one completes `done`, bounded by
    /// `MUST_SUCCEED_WITHIN`: the line wait loops inside a fresh success
    /// bound, so a staging hang fails fast instead of running to the
    /// test's deadline. The test's deadline is restored afterwards.
    #[track_caller]
    fn wait_line_within(&mut self, what: &str, done: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let saved = self.deadline;
        self.deadline = Deadline::after(fakes::MUST_SUCCEED_WITHIN);
        let got = self.wait_line(what, done);
        self.deadline = saved;
        got
    }

    /// Waits for the process to exit: the wait runs on a thread under the
    /// deadline, and expiry kills the group and reaps it. Stands the
    /// watchdog down first: dropping it would kill the group. Every stdout
    /// line is read: the drain ends at end of file once the process is
    /// gone, so a disconnect means the output is whole. Returns the whole
    /// stream, including the lines `wait_line` returned.
    #[track_caller]
    fn wait(self) -> (ExitStatus, Vec<Value>, String) {
        let watchdog = self._watchdog;
        watchdog.stand_down(self.deadline.cleanup_phase());
        let mut out = self.taken;
        while let Ok(line) = self.lines.try_recv() {
            out.push(line);
        }
        let (done, finished) = mpsc::channel();
        let mut child = self.child;
        let group = self.group;
        let deadline = self.deadline;
        thread::spawn(move || done.send(child.wait()).unwrap());
        let status = match deadline.recv(&finished) {
            Ok(status) => status.unwrap(),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                support::expired(deadline, group, &finished, "the session to exit")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the session wait thread ended without a result")
            }
        };
        let wait = deadline.start_wait();
        loop {
            match wait.recv(&self.lines) {
                Ok(line) => out.push(line),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!("waited for the session's last stdout lines: {out:?}")
                }
            }
        }
        let stderr = match deadline.recv(&self.stderr) {
            Ok(text) => text,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("waited for the session's stderr to close; stdout: {out:?}")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the stderr thread ended without its text")
            }
        };
        (status, out, stderr)
    }
}

/// Sends `close` with `now` and reads its accept, past whatever the
/// subscription is still replaying.
#[track_caller]
fn close_now(client: &support::Socket) {
    client.send(r#"{"id":"c_close_now","command":"close","args":{"now":true}}"#);
    let line = support::recv_answer(client, "c_close_now", "the close accept");
    assert_eq!(line["kind"], "command_accepted", "{line}");
}

/// The parent's log lines once `fiber ask` exits.
struct Ask {
    code: Option<i32>,
    lines: Vec<Value>,
    stderr: String,
}

impl Ask {
    fn session_id(&self) -> &str {
        self.lines[0]["session_id"].as_str().unwrap()
    }
}

/// The session requests' bodies, in order: reviewer requests carry no
/// tools, so they never match.
fn session_bodies(requests: &[Request]) -> Vec<Vec<u8>> {
    requests
        .iter()
        .filter(|request| {
            String::from_utf8_lossy(&request.body).contains(r#""name":"delegate_spawn""#)
        })
        .map(|request| request.body.clone())
        .collect()
}

/// The job id the spawn receipt names: `Started delegate <id>.`.
fn job_id(text: &str) -> String {
    let marker = "Started delegate ";
    let start = text.find(marker).unwrap() + marker.len();
    text[start..]
        .split([' ', '.', '"', '\\'])
        .next()
        .unwrap()
        .to_owned()
}

/// The nested-budget child's provider route trace: at most 8 entries of at
/// most 256 bytes each, mirrored in the stderr snapshot's trace section
/// (likewise the latest 8 lines, overflow markers included). The responder
/// records only route fields (session versus reviewer, the `Started
/// delegate` and `scan deep` markers, the stage before and after, and the
/// selected branch), never request bodies, so the timeout dump keeps the
/// route visible under the output cap.
const NESTED_TRACE_CAP: usize = 8;
const NESTED_ENTRY_CAP: usize = 256;
/// A compact summary of a socket line seen while waiting for the child jobs
/// wait: only the kind and the routing field, never the whole body, so the
/// failure dump names the wait's progress without reprinting large
/// `session_status` lines. Kept as a ring of at most 8 summaries.
const CHILD_WAIT_SUMMARY_CAP: usize = 8;
const CHILD_WAIT_SUMMARY_LEN: usize = 128;

/// Truncates `entry` to at most `cap` bytes on a character boundary,
/// marking the cut so a longer route still reads as truncated.
fn truncate_bounded(mut entry: String, cap: usize) -> String {
    if entry.len() <= cap {
        return entry;
    }
    const MARK: &str = "...[truncated]";
    let mut end = cap.saturating_sub(MARK.len()).min(entry.len());
    while !entry.is_char_boundary(end) {
        end -= 1;
    }
    entry.truncate(end);
    entry.push_str(MARK);
    entry
}

/// Appends one trace line (and its overflow marker, when `dropped`) to
/// `snapshot`, then drops the oldest `nested route:` lines past the cap, so
/// the snapshot's trace section holds the latest 8 lines including markers.
/// Other stderr text is left alone; entries are already byte-capped.
fn append_nested_route_to_snapshot(snapshot: &mut String, entry: &str, dropped: bool) {
    snapshot.push_str("nested route: ");
    snapshot.push_str(entry);
    snapshot.push('\n');
    if dropped {
        snapshot.push_str("nested route: ...[truncated]\n");
    }
    let trace_lines = snapshot
        .lines()
        .filter(|line| line.starts_with("nested route: "))
        .count();
    if trace_lines <= NESTED_TRACE_CAP {
        return;
    }
    let mut skip = trace_lines - NESTED_TRACE_CAP;
    let mut kept = String::with_capacity(snapshot.len());
    for piece in snapshot.split_inclusive('\n') {
        let line = piece.strip_suffix('\n').unwrap_or(piece);
        if line.starts_with("nested route: ") && skip > 0 {
            skip -= 1;
            continue;
        }
        kept.push_str(piece);
    }
    *snapshot = kept;
}

/// Records one responder route in `trace` (dropping the oldest past the
/// cap) and in the stderr snapshot's bounded trace section, so a missing
/// child jobs wait still shows which branch answered each request.
/// The sink links the responder to the running session's snapshot once the
/// session starts; routes recorded before the link stay in `trace`.
fn record_nested_route(
    trace: &Mutex<Vec<String>>,
    sink: &Mutex<Option<Arc<Mutex<String>>>>,
    entry: String,
) {
    let entry = truncate_bounded(entry, NESTED_ENTRY_CAP);
    let mut trace = trace.lock().unwrap();
    let dropped = trace.len() >= NESTED_TRACE_CAP;
    if dropped {
        trace.remove(0);
    }
    trace.push(entry.clone());
    if let Some(snapshot) = sink.lock().unwrap().as_ref() {
        let mut snapshot = snapshot.lock().unwrap();
        append_nested_route_to_snapshot(&mut snapshot, &entry, dropped);
    }
}

/// One-line summary of a line seen while waiting for the child jobs wait.
fn child_wait_summary(line: &Value) -> String {
    let kind = line
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let payload = line.get("payload");
    let detail = match kind {
        "tool_call_requested" | "tool_call_started" | "tool_call_completed" => payload
            .and_then(|payload| payload.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_owned(),
        "session_status" => {
            let state = payload
                .and_then(|payload| payload.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            let step = payload
                .and_then(|payload| payload.get("step"))
                .and_then(Value::as_str)
                .or_else(|| {
                    payload
                        .and_then(|payload| payload.get("tool"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("-");
            format!("{state}/{step}")
        }
        "delegate_started" => "started".to_owned(),
        "job_completed" | "delegate_finished" => {
            let field = |name: &str| {
                payload
                    .and_then(|payload| payload.get(name))
                    .and_then(Value::as_str)
            };
            let job = field("job_id").unwrap_or("?");
            match (kind, field("status")) {
                ("job_completed", status) => format!("{job} {}", status.unwrap_or("?")),
                _ => job.to_owned(),
            }
        }
        "fiber_exited" => payload
            .and_then(|payload| payload.get("exit_code"))
            .map(|code| code.to_string())
            .unwrap_or("?".to_owned()),
        _ => payload
            .and_then(|payload| payload.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("-")
            .to_owned(),
    };
    truncate_bounded(format!("{kind} {detail}"), CHILD_WAIT_SUMMARY_LEN)
}

/// Pushes one summary onto the bounded ring, dropping the oldest past the cap.
fn push_child_wait_summary(summaries: &mut Vec<String>, line: &Value) {
    if summaries.len() >= CHILD_WAIT_SUMMARY_CAP {
        summaries.remove(0);
    }
    summaries.push(child_wait_summary(line));
}

/// How many durable lines the stall dump lists from before the wait.
const STALL_READS_CAP: usize = 40;

/// The failure text of a `Running::wait_line` that stalled: the headline,
/// the last [`STALL_READS_CAP`] durable lines (those holding a `seq`) read
/// before the wait, the root's stderr, the session log tails, then the
/// lines the wait itself got, last so a long dump cannot push the rest past
/// the CI output cap. It never panics.
fn stall_message(
    headline: &str,
    earlier: &[Value],
    stderr: &str,
    logs: &str,
    got: &[Value],
) -> String {
    let durable: Vec<String> = earlier
        .iter()
        .filter_map(|line| {
            let seq = line.get("seq").and_then(Value::as_u64)?;
            Some(truncate_bounded(
                format!("{seq} {}", child_wait_summary(line)),
                CHILD_WAIT_SUMMARY_LEN,
            ))
        })
        .collect();
    let reads = durable[durable.len().saturating_sub(STALL_READS_CAP)..].join("\n");
    let stderr = if stderr.is_empty() {
        "(no stderr captured yet)"
    } else {
        stderr
    };
    format!(
        "{headline}\n\
         read before this wait (durable lines, last {STALL_READS_CAP}):\n\
         {reads}\n\
         fiber stderr:\n\
         {stderr}\n\
         session log tails (events.jsonl, last 20 lines each):\n\
         {logs}\n\
         got {got:?}"
    )
}

/// Answers the parent's requests by their content: `first` answers the
/// first session request, `reviewer` every reviewer request, `after` the
/// request carrying the spawn receipt (built with its job id), and `rest`
/// every later one. Reviewer requests carry no tools, so they never match
/// the session check; a later session request replays the call the receipt
/// answers, so the call's marker names it.
fn answering(
    first: Response,
    reviewer: Response,
    call: &'static str,
    after: impl Fn(&str) -> Response + Send + Sync + 'static,
    rest: Response,
) -> impl Fn(&Request) -> Response + Send + Sync + 'static {
    move |request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return reviewer.clone();
        }
        if !text.contains("Started delegate") {
            return first.clone();
        }
        if text.contains(call) {
            return rest.clone();
        }
        after(&job_id(&text))
    }
}

/// Session requests declare tools; reviewer requests do not. Each new
/// prompt's first reply delegates, and its receipt's reply ends the turn.
fn depth_responder(request: &Request) -> Response {
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    if body["tools"]
        .as_array()
        .is_none_or(|tools| tools.is_empty())
    {
        return text_reply("allow");
    }
    let input = body["input"].as_array().unwrap();
    if input
        .iter()
        .any(|item| item["type"] == "function_call_output")
    {
        support::hello()
    } else {
        support::stream(&[spawn_call("fiber:pb/m")])
    }
}

#[test]
fn a_delegate_tool_child_receives_the_delegates_own_session_id() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(|request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body["tools"]
            .as_array()
            .is_none_or(|tools| tools.is_empty())
        {
            return text_reply("allow");
        }
        if body["input"].as_array().is_some_and(|input| {
            input.iter().any(|item| {
                item["type"] == "function_call_output"
                    && item["output"]
                        .as_str()
                        .is_some_and(|text| text.contains("Started delegate"))
            })
        }) {
            support::hello()
        } else {
            support::stream(&[spawn_call("fiber:pb/m")])
        }
    })
    .unwrap();
    let child = ProviderServer::start_responding(|request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body["tools"]
            .as_array()
            .is_none_or(|tools| tools.is_empty())
        {
            return text_reply("allow");
        }
        if body["input"].as_array().is_some_and(|input| {
            input
                .iter()
                .any(|item| item["type"] == "function_call_output")
        }) {
            support::hello()
        } else {
            support::stream(&[function_call(
                "session_id",
                "shell",
                &json!({"command": "printf '%s\\n' \"$FIBER_SESSION_ID\""}),
            )])
        }
    })
    .unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    let id = ::support::mint("s_");
    let parent_id = ::support::mint("s_");
    let job = ::support::mint("j_");
    let (mut running, lifeline) = Running::spawn_stdin(
        &setup,
        &[
            "session",
            "--id",
            &id,
            "--workspace",
            setup.root.path().to_str().unwrap(),
            "--model",
            "pa/m",
            "--prompt",
            "delegate",
            "--parent",
            &parent_id,
            "--delegate-id",
            &job,
            "--depth",
            "1",
        ],
        Stdio::piped(),
    );
    running.wait_line("the parent session exits", |line| {
        line["kind"] == "fiber_exited"
    });
    drop(lifeline);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
    let started = one(&lines, "delegate_started");
    let child_id = started["delegate_session_id"].as_str().unwrap();
    let child_lines = read_lines(&ask_sessions(&setup).join(child_id).join("events.jsonl"));
    let completed = completed_for(&child_lines, "shell");
    assert_eq!(completed["payload"]["status"], "completed");
    assert_eq!(
        completed["payload"]["content"][0]["text"],
        format!("{child_id}\nExit code 0.\n")
    );
    assert_ne!(child_id, id);
}

#[test]
fn a_depth_one_delegate_starts_depth_two_with_the_same_tools_but_no_grandchild() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(depth_responder).unwrap();
    let child = ProviderServer::start_responding(depth_responder).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    let id = ::support::mint("s_");
    let parent_id = ::support::mint("s_");
    let job = ::support::mint("j_");
    let (mut running, lifeline) = Running::spawn_stdin(
        &setup,
        &[
            "session",
            "--id",
            &id,
            "--workspace",
            setup.root.path().to_str().unwrap(),
            "--model",
            "pa/m",
            "--prompt",
            "delegate",
            "--parent",
            &parent_id,
            "--delegate-id",
            &job,
            "--depth",
            "1",
        ],
        Stdio::piped(),
    );
    running.wait_line("the depth-one session exits", |line| {
        line["kind"] == "fiber_exited"
    });
    drop(lifeline);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
    assert_eq!(
        completed_for(&lines, "delegate_spawn")["payload"]["status"],
        "completed"
    );
    let started = one(&lines, "delegate_started");
    let child_id = started["delegate_session_id"].as_str().unwrap();
    let child_lines = read_lines(&ask_sessions(&setup).join(child_id).join("events.jsonl"));
    assert_depth_refusal(&child_lines, false, false, "delegate_spawn");
    let requests = child.requests();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let mut names: Vec<_> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, support::TOOL_NAMES);
    assert_eq!(
        one(&child_lines, "session_started")["parent"],
        json!({"session_id": id, "delegate_id": started["job_id"]})
    );
}

const DEPTH_REFUSAL_START: &[&str] = &[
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
const DEPTH_REFUSAL_CONTINUATION: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const DEPTH_REFUSAL_END: &[&str] = &["turn_completed", "fiber_exited"];

/// `forked` names a fork's refusal: its inherited `preamble_built` is
/// recorded, but its logged opening is sent verbatim, so it writes no
/// `opening_message`, unlike a spawned delegate.
fn assert_depth_refusal(lines: &[Value], resumed: bool, forked: bool, tool: &str) {
    let mut expected = [
        DEPTH_REFUSAL_START,
        DEPTH_REFUSAL_CONTINUATION,
        DEPTH_REFUSAL_END,
    ]
    .concat();
    if forked {
        expected.insert(1, "session_named");
        expected.remove(5);
    }
    if resumed {
        expected.remove(4);
        expected.remove(0);
    }
    support::assert_kinds_multiset(lines, &expected, &[], None, COUNT_DOC);
    let completed = completed_for(lines, tool);
    assert_eq!(completed["payload"]["status"], "failed");
    assert_eq!(completed["payload"]["error"]["code"], "depth_exceeded");
    assert!(lines.iter().all(|line| line["kind"] != "delegate_started"));
    assert!(lines.iter().any(|line| line["kind"] == "turn_completed"));
}

#[test]
fn a_resumed_depth_two_session_still_refuses_delegate_spawn() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let session_calls = Mutex::new(0usize);
    let parent = ProviderServer::start_responding(move |request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body["tools"]
            .as_array()
            .is_none_or(|tools| tools.is_empty())
        {
            return text_reply("allow");
        }
        let mut calls = session_calls.lock().unwrap();
        *calls += 1;
        if [1, 3].contains(&*calls) {
            support::stream(&[spawn_call("fiber:pb/m")])
        } else {
            support::hello()
        }
    })
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    let id = ::support::mint("s_");
    let parent_id = ::support::mint("s_");
    let job = ::support::mint("j_");
    for resume in [false, true] {
        let log = ask_sessions(&setup).join(&id).join("events.jsonl");
        let before = read_lines(&log).len();
        let mut args = vec![
            "session",
            "--id",
            &id,
            "--workspace",
            setup.root.path().to_str().unwrap(),
            "--prompt=delegate",
            "--parent",
            &parent_id,
            "--delegate-id",
            &job,
            "--depth",
            "2",
        ];
        if resume {
            args.push("--resume");
        }
        let (mut running, lifeline) = Running::spawn_stdin(&setup, &args, Stdio::piped());
        running.wait_line("the depth-two session exits", |line| {
            line["kind"] == "fiber_exited"
        });
        drop(lifeline);
        let (status, _lines, stderr) = running.wait();
        assert_eq!(status.code(), Some(0), "{stderr}");
        let lines = read_lines(&log);
        assert_depth_refusal(&lines[before..], resume, false, "delegate_spawn");
    }
    assert!(child.requests().is_empty());
    let lines = read_lines(&ask_sessions(&setup).join(&id).join("events.jsonl"));
    assert_eq!(
        lines
            .iter()
            .filter(|line| line["kind"] == "tool_call_completed"
                && line["payload"]["error"]["code"] == "depth_exceeded")
            .count(),
        2
    );
}

#[test]
fn isolated_delegate_outside_a_repository_is_an_argument_error_without_a_child() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let args = json!({"description": "isolated", "prompt": "hello", "model": "fiber:pb/m", "isolation": "worktree", "workspace": setup.workspace()});
    let parent = ProviderServer::start([
        support::stream(&[function_call("call_delegate", "delegate_spawn", &args)]),
        text_reply("allow"),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    let (status, lines, stderr) = Running::spawn(&setup, &["ask", "scan"]).wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
    // The scripted provider fixes the replies, so the failed validation
    // run holds exactly these durable kinds as a set: no doc promises the
    // turn's kind order, and "Tool calls that do not run" only names the
    // failed call's invalid_arguments error and the continuing turn. Ask
    // stdout carries ephemeral deltas without `seq`, so the set runs over
    // the durable lines.
    const ISOLATED_VALIDATION_START: &[&str] = &[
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
    const ISOLATED_VALIDATION_CONTINUATION: &[&str] = &[
        "assistant_message_completed",
        "usage_recorded",
        "permission_resolved",
        "tool_call_started",
        "tool_call_completed",
        "step_started",
        "assistant_message_started",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
    ];
    const ISOLATED_VALIDATION_END: &[&str] = &["turn_completed", "fiber_exited"];
    support::assert_kinds_multiset(
        &durable_lines(&without_copies(&lines)),
        &[
            ISOLATED_VALIDATION_START,
            ISOLATED_VALIDATION_CONTINUATION,
            ISOLATED_VALIDATION_END,
        ]
        .concat(),
        &[],
        None,
        COUNT_DOC,
    );
    let completed = one(&lines, "tool_call_completed");
    assert_eq!(completed["status"], "failed");
    assert_eq!(completed["error"]["code"], "invalid_arguments");
    assert!(
        completed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not in a git repository")
    );
    assert!(child.requests().is_empty());
}

#[test]
fn isolated_delegate_spawn_runs_cleans_up_and_reports_the_selected_workspace() {
    for mode in [
        "clean", "dirty", "advanced", "ignored", "explicit", "parent",
    ] {
        let setup = support::Setup::new();
        let _guard = arm(&setup);
        let workspace = setup.workspace();
        fakes::git::git(&workspace, &["init", "--quiet"]);
        fs::write(workspace.join("base.txt"), "parent repository").unwrap();
        fs::write(workspace.join(".gitignore"), "build/\n").unwrap();
        fakes::git::git(&workspace, &["add", "."]);
        fakes::git::git(&workspace, &["commit", "--quiet", "-m", "base"]);
        let second = setup.root.path().join("second");
        fs::create_dir(&second).unwrap();
        fakes::git::git(&second, &["init", "--quiet"]);
        fs::write(second.join("base.txt"), "second repository").unwrap();
        fakes::git::git(&second, &["add", "."]);
        fakes::git::git(&second, &["commit", "--quiet", "-m", "second"]);
        let base_repo = if mode == "explicit" {
            &second
        } else {
            &workspace
        };
        let base = fakes::git::git(base_repo, &["rev-parse", "HEAD"]);
        let mut args = json!({"description": "isolated", "prompt": "hello", "model": "fiber:pb/m", "isolation": "worktree"});
        if mode == "explicit" {
            args["workspace"] = json!(second);
        }
        let parent = ProviderServer::start([
            support::stream(&[function_call("call_delegate", "delegate_spawn", &args)]),
            text_reply("allow"),
            support::hello(),
            support::hello(),
            support::hello(),
        ])
        .unwrap();
        let child = ProviderServer::start([support::hello()]).unwrap();
        child.hold();
        providers(&setup, &parent, &child);
        slow_idle(&setup);
        let parent_args = if mode == "parent" {
            vec!["ask", "--worktree", "scan"]
        } else {
            vec!["ask", "scan"]
        };
        let (mut running, _) =
            Running::spawn_stdin_in(&setup, &parent_args, Stdio::null(), &workspace);
        let mut turns = 0;
        // docs/events.md, `jobs_pending_notified`: the ending notice starts a
        // turn; `docs/delegates.md`, "Lifetime": the wake turn waits on the
        // delegate's finish. While the child is held, exactly two turns end:
        // the spawn turn, then the ending-notice turn.
        running.wait_line("parent ending notice while child is held", |line| {
            turns += usize::from(line["kind"] == "turn_completed");
            turns == 2
        });
        if !child.await_requests(1, fakes::Deadline::after(Duration::from_secs(10))) {
            child.release();
            let (status, lines, stderr) = running.wait();
            panic!(
                "{mode}: child never requested; status={status:?}; stderr={stderr}; lines={lines:?}"
            );
        }
        let started = one(&running.taken, "delegate_started");
        let path = PathBuf::from(started["worktree"]["path"].as_str().unwrap());
        let branch = started["worktree"]["branch"].as_str().unwrap();
        assert_eq!(
            branch,
            format!("fiber/{}", started["delegate_session_id"].as_str().unwrap())
        );
        assert_eq!(started["workspace"], started["worktree"]["path"]);
        assert!(started["worktree"].get("repository").is_none());
        assert_eq!(
            fakes::git::git(&path, &["rev-parse", "HEAD"]),
            base,
            "{mode}"
        );
        assert_eq!(
            fs::read_to_string(path.join("base.txt")).unwrap(),
            if mode == "explicit" {
                "second repository"
            } else {
                "parent repository"
            }
        );
        match mode {
            "dirty" => fs::write(path.join("new.txt"), "keep").unwrap(),
            "advanced" => {
                fakes::git::git(&path, &["commit", "--allow-empty", "-m", "delegate"]);
            }
            "ignored" => {
                fs::create_dir(path.join("build")).unwrap();
                fs::write(path.join("build/output"), "ignored").unwrap();
            }
            _ => {}
        }
        let child_log = PathBuf::from(
            one(&running.taken, "job_started")["output_path"]
                .as_str()
                .unwrap(),
        );
        child.release();
        let (status, lines, stderr) = running.wait();
        assert_eq!(status.code(), Some(0), "{mode}: {stderr}");
        let lines = support::workspace_identity::without_optional_workspace_identity(&lines);
        // The scripted providers fix the replies, so the spawn turn, the
        // ending-notice turn and the wake turn hold exactly these durable
        // kinds as a set; the delegate pair keeps its cited order below
        // (`docs/events.md`, "Jobs").
        support::assert_kinds_multiset(
            &durable_lines(&without_copies(&lines)),
            &ROLE_PARENT_DURABLE_SEGMENTS.concat(),
            &[],
            None,
            COUNT_DOC,
        );
        let role_started = one(&lines, "delegate_started");
        let role_job = role_started["job_id"].as_str().unwrap();
        support::assert_promised_order(
            &lines,
            role_job,
            ("job_started", "delegate_started"),
            support::Relation::After,
            DELEGATE_START_DOC,
        );
        support::assert_promised_order(
            &lines,
            role_job,
            ("delegate_finished", "job_completed"),
            support::Relation::JustBefore,
            DELEGATE_END_DOC,
        );
        let child_lines = read_lines(&child_log);
        let child_lines =
            support::workspace_identity::without_optional_workspace_identity(&child_lines);
        // `docs/events.md`, "Process boundary"/"extensions_loaded"/"Opening
        // message": the startup prefix precedes the first turn; the held
        // child answers once, so its run holds exactly these durable kinds
        // as a set.
        support::assert_kinds_multiset(
            &durable_lines(&child_lines),
            &ROLE_CHILD_DURABLE_SEGMENTS.concat(),
            &[],
            None,
            COUNT_DOC,
        );
        let child_started = one(&child_lines, "session_started");
        assert_eq!(child_started["workspace"], started["worktree"]["path"]);
        assert_eq!(child_started["worktree"]["branch"], branch);
        assert!(child_started["worktree"]["repository"].is_string());
        let finished = one(&lines, "delegate_finished");
        assert_eq!(finished["worktree"]["path"], started["worktree"]["path"]);
        assert_eq!(finished["worktree"]["branch"], branch);
        assert_eq!(finished["worktree"]["dirty"], mode == "dirty");
        assert_eq!(
            path.exists(),
            matches!(mode, "dirty" | "advanced"),
            "{mode}"
        );
    }
}

#[test]
fn a_delegate_runs_to_its_end_and_its_finish_wakes_the_parent() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let full = "x".repeat(20 * 1024);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        support::hello(),
        support::hello(),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([text_reply(&full)]).unwrap();
    // Held until the parent's ending-notice turn has ended: a finish that
    // lands earlier joins that turn at a step boundary, so the wake turn
    // carries the finish alone only when the delegate ends after it.
    child.hold();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);

    let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let mut ended = 0;
    running.wait_line("the ending notice's turn end", |line| {
        ended += usize::from(line["kind"] == "turn_completed");
        ended == 2
    });
    child.release();
    let (status, lines, stderr) = running.wait();
    let ask = Ask {
        code: status.code(),
        lines,
        stderr,
    };

    assert_eq!(ask.code, Some(0), "stderr: {}", ask.stderr);
    // The reviewer was asked, despite the standing allow: the call, the
    // verdict, the receipt's turn, the ending notice and the wake.
    assert_eq!(parent.requests().len(), 5);
    assert_eq!(child.requests().len(), 1);
    let resolved = one(&ask.lines, "permission_resolved");
    assert_eq!(resolved["decision"], "allow");
    assert_eq!(resolved["decided_by"], "reviewer");
    // The receipt arrives in the same turn as the call.
    let completed = ask
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(completed["payload"]["status"], "completed");
    let receipt = completed["payload"]["content"][0]["text"].as_str().unwrap();
    // One job, one delegate: the start follows its job's start, and the
    // finish sits just before its completion (`docs/events.md`, "Jobs").
    let started = one(&ask.lines, "job_started");
    let job_id = started["job_id"].as_str().unwrap();
    support::assert_promised_order(
        &ask.lines,
        job_id,
        ("job_started", "delegate_started"),
        support::Relation::After,
        DELEGATE_START_DOC,
    );
    support::assert_promised_order(
        &ask.lines,
        job_id,
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        DELEGATE_END_DOC,
    );
    assert!(receipt.contains(job_id), "{receipt}");
    assert!(
        receipt.contains("events.jsonl"),
        "the receipt names the delegate's log: {receipt}"
    );
    let delegate = one(&ask.lines, "delegate_started");
    assert_eq!(delegate["job_id"], job_id);
    let child_id = delegate["delegate_session_id"].as_str().unwrap();
    // The wake turn's input holds one jobs item naming the job, and no
    // message item. The prompt's turn and the ending notice come first.
    let turns: Vec<_> = ask
        .lines
        .iter()
        .filter(|line| line["kind"] == "turn_started")
        .collect();
    assert_eq!(turns.len(), 3);
    assert_eq!(
        turns[2]["payload"]["input"],
        json!([{"type": "jobs", "job_ids": [job_id]}])
    );
    // The child's session names its parent.
    let child_dir = ask_sessions(&setup).join(child_id);
    let child_lines = read_lines(&child_dir.join("events.jsonl"));
    let child_started = one(&child_lines, "session_started");
    assert_eq!(
        child_started["parent"],
        json!({"session_id": ask.session_id(), "delegate_id": job_id})
    );
    // The 20 KiB final message is cut to 16 KiB in the wake, with the full
    // text in the artifact the cut names.
    let finished = one(&ask.lines, "delegate_finished");
    assert_eq!(finished["job_id"], job_id);
    let text = finished["text"].as_str().unwrap();
    assert!(text.starts_with(&"x".repeat(16 * 1024)), "cut at 16 KiB");
    assert!(text.contains("4096 bytes cut"), "{text}");
    let artifact = finished["artifact"].as_str().unwrap();
    assert_eq!(fs::read(child_dir.join(artifact)).unwrap(), full.as_bytes());
    let done = one(&ask.lines, "job_completed");
    assert_eq!(done["job_id"], job_id);
    assert_eq!(done["status"], "completed");
    let requests = parent.requests();
    let carrying = requests
        .iter()
        .filter(|request| String::from_utf8_lossy(&request.body).contains("4096 bytes cut"))
        .count();
    assert_eq!(carrying, 1, "one later request carries the cut text");
}

#[test]
fn a_spawned_child_records_its_inherited_roots_in_its_own_log() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent_holder = fakes::TempDir::new("inherited-parent");
    let parent_b = parent_holder.path().join("B");
    let parent_a = parent_holder.path().join("A");
    fs::create_dir_all(&parent_b).unwrap();
    fs::create_dir_all(&parent_a).unwrap();
    let resolved_b = fs::canonicalize(&parent_b).unwrap();
    let resolved_a = fs::canonicalize(&parent_a).unwrap();

    let parent = ProviderServer::start([
        text_reply("ok"),
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        support::hello(),
        support::hello(),
    ])
    .unwrap();
    let child =
        ProviderServer::start([text_reply("child done"), text_reply("child again")]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);

    // The parent runs headless with a known id: the startup prompt ends
    // the first turn, the folder is added next, and a second prompt
    // starts the turn whose spawn launches against the folded roots.
    // Every step is awaited and no response is held, so the launch
    // cannot beat the addition and nothing can deadlock the ack.
    let mut running = Running::start(&setup, "s_aaaaaaaaaaaaaaaa", &["--prompt", "say ok"]);
    running.wait_line("the session start", |line| {
        line["kind"] == "session_started"
    });
    let client = running.connect(&setup);
    support::subscribe_direct(&client);
    for (id, path) in [("c_add_b", &parent_b), ("c_add_a", &parent_a)] {
        client.send(&format!(
            "{{\"id\":{id:?},\"command\":\"add_directory\",\"args\":{{\"path\":{}}}}}",
            serde_json::to_string(path.to_str().unwrap()).unwrap()
        ));
        let answer = support::recv_answer(&client, id, "the add_directory acknowledgement");
        assert_eq!(answer["kind"], "command_accepted", "{answer}");
    }
    running.wait_line("the first turn's end", |line| {
        line["kind"] == "turn_completed"
    });
    client.send(r#"{"id":"c_p2","command":"prompt","args":{"content":[{"type":"text","text":"scan the tree"}]}}"#);
    let prompted = support::recv_answer(&client, "c_p2", "the second prompt acknowledgement");
    assert_eq!(prompted["kind"], "command_accepted", "{prompted}");
    // The delegate's end wakes the parent: the finish joins a turn of
    // its own, as in the test above. The receipt's log path is what the
    // runner resolved, so the test reads that file, not a re-derived
    // directory.
    let mut child_id = String::new();
    let mut child_log_path = String::new();
    let mut job_id = String::new();
    running.wait_line("the delegate's finish", |line| {
        if line["kind"] == "job_started" && child_log_path.is_empty() {
            child_log_path = line["payload"]["output_path"].as_str().unwrap().to_owned();
        }
        if line["kind"] == "delegate_started" {
            child_id = line["payload"]["delegate_session_id"]
                .as_str()
                .unwrap()
                .to_owned();
            job_id = line["payload"]["job_id"].as_str().unwrap().to_owned();
        }
        line["kind"] == "delegate_finished"
    });
    assert!(!child_id.is_empty(), "the run started a delegate");
    assert!(!child_log_path.is_empty(), "the receipt names the log");
    let requests = child.requests();
    // One scripted response per request, in order (`docs/testing/fakes.md`,
    // "Model calls"): a single request proves the single initial run.
    assert_eq!(requests.len(), 1, "the child ran once");
    let first_request = String::from_utf8_lossy(&requests[0].body);
    assert!(first_request.contains(resolved_b.to_str().unwrap()));
    assert!(first_request.contains(resolved_a.to_str().unwrap()));
    // The opening lists folders in first-event order (`docs/events.md`,
    // "`directory_added`").
    assert!(
        first_request.find(resolved_b.to_str().unwrap()).unwrap()
            < first_request.find(resolved_a.to_str().unwrap()).unwrap(),
        "the child opening lists folders in parent event order"
    );
    assert!(
        !first_request.contains("Added folder "),
        "inherited folders do not produce separate folder-added messages: {first_request}"
    );
    // The child's own log records the inherited root after its
    // `session_started`: the fold its resume and its own delegates read.
    let child_log = || read_lines(std::path::Path::new(&child_log_path));
    let lines = child_log();
    let kinds = durable_kinds(&lines);
    assert_eq!(kinds[0], "session_started");
    let added: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "directory_added")
        .collect();
    // Two parent folders, two events, in parent event order
    // (`docs/events.md`, "`directory_added`").
    assert_eq!(added.len(), 2, "the child wrote both inherited events");
    assert_eq!(
        added
            .iter()
            .map(|line| line["payload"]["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [resolved_b.to_str().unwrap(), resolved_a.to_str().unwrap()]
    );
    assert!(
        added
            .iter()
            .all(|line| line["payload"]["inherited"] == true)
    );
    // End the parent: the assertions below run against finished logs.
    close_now(&client);
    let (status, _, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    // Resuming the child restores the roots from its own log and writes
    // no duplicate event. The piped stdin stays open for the
    // run: it is the delegate's lifeline, and EOF would read as a dead
    // parent and stop the child with 129.
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let (mut resumed, stdin) = Running::spawn_stdin(
        &setup,
        &[
            "session",
            "--id",
            &child_id,
            "--workspace",
            &workspace,
            "--resume",
            "--prompt",
            "scan again",
            "--parent",
            "s_aaaaaaaaaaaaaaaa",
            "--delegate-id",
            job_id.as_str(),
        ],
        Stdio::piped(),
    );
    resumed.id = Some(child_id.clone());
    let _lifeline = stdin;
    let (status, _, stderr) = resumed.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    let requests = child.requests();
    // One scripted response per request, in order (`docs/testing/fakes.md`,
    // "Model calls"): two requests prove the initial run plus one resume run.
    assert_eq!(requests.len(), 2, "the resume ran once more");
    let resumed_request = String::from_utf8_lossy(&requests[1].body);
    assert!(
        resumed_request.contains(resolved_b.to_str().unwrap())
            && resumed_request.contains(resolved_a.to_str().unwrap()),
        "the resumed request keeps both folders in its conversation"
    );
    assert!(
        !resumed_request.contains("Added folder "),
        "the resume does not reveal inherited roots as separate messages"
    );
    // The resume folds the two events and writes none of its own
    // (`docs/events.md`, "`directory_added`").
    assert_eq!(
        child_log()
            .iter()
            .filter(|line| line["kind"] == "directory_added")
            .count(),
        2,
        "the resume wrote no duplicate events"
    );
}

#[test]
fn a_jobs_wait_returns_the_delegate_final_message_with_no_notice_after() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let full = "the scan found three caches";
    let child = ProviderServer::start([text_reply(full)]).unwrap();
    child.hold();
    // The wait names the job the receipt minted, which no script can know:
    // the server builds the wait call from the receipt it sees.
    let parent = ProviderServer::start_responding(answering(
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        "call_wait",
        |job| {
            support::stream(&[function_call(
                "call_wait",
                "jobs",
                &json!({"action": "wait", "job_id": job, "timeout_ms": 30000}),
            )])
        },
        support::hello(),
    ))
    .unwrap();
    providers_url(&setup, &parent.url(), &child.url(), "openai-responses");
    standing_allow(&setup);
    slow_idle(&setup);

    let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
    assert!(
        child.await_requests(1, setup.deadline),
        "the child call is held"
    );
    let requested = running.wait_line("the jobs wait is requested", |line| {
        line["kind"] == "tool_call_requested" && line["payload"]["name"] == "jobs"
    });
    let action = requested.last().unwrap()["action_id"].clone();
    running.wait_line("the matching jobs wait starts", |line| {
        line["kind"] == "tool_call_started" && line["action_id"] == action
    });
    child.release();
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    let started = one(&lines, "job_started");
    let job_id = started["job_id"].as_str().unwrap().to_owned();
    // The wait ran with the minted id, and returned the final message.
    let bodies = session_bodies(&parent.requests());
    assert_eq!(bodies.len(), 3);
    // The wait call goes out on the request after the receipt: its history
    // replays the spawn call first, so the jobs call is the last one.
    let waiting: Value = serde_json::from_slice(&bodies[2]).unwrap();
    let calls: Vec<_> = waiting["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call"))
        .collect();
    let call = calls.last().unwrap();
    assert_eq!(call["name"], "jobs");
    let arguments: Value = serde_json::from_str(call["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(arguments["action"], "wait");
    assert_eq!(arguments["job_id"], job_id);
    let waited = completed_for(&lines, "jobs");
    assert_eq!(waited["payload"]["status"], "completed");
    let text = waited["payload"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains(full), "{text}");
    // Claimed once, under the wait: neither line arrived as a notice.
    let action = waited["action_id"].as_str().unwrap();
    for kind in ["delegate_finished", "job_completed"] {
        let line = lines.iter().find(|line| line["kind"] == kind).unwrap();
        assert_eq!(line["payload"]["job_id"], job_id);
        assert_eq!(line["action_id"], action, "{kind} came as a notice");
        assert_eq!(one(&lines, kind)["job_id"], job_id, "no duplicate notice");
    }
}

#[test]
fn a_jobs_stop_cancels_the_delegate_which_exits_143() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let child = ProviderServer::start([stall()]).unwrap();
    // The stop names the job the receipt minted, which no script can know.
    // Held until the child stalls: the stop then meets a running delegate,
    // whatever the scheduling.
    let parent = ProviderServer::start_responding(answering(
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        "call_stop",
        |job| {
            support::stream(&[function_call(
                "call_stop",
                "jobs",
                &json!({"action": "stop", "job_id": job}),
            )])
        },
        support::hello(),
    ))
    .unwrap();
    parent.hold();
    providers_url(&setup, &parent.url(), &child.url(), "openai-responses");
    standing_allow(&setup);
    slow_idle(&setup);

    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    assert!(
        parent.await_requests(1, setup.deadline),
        "the spawn call was requested"
    );
    parent.release_one();
    assert!(
        parent.await_requests(2, setup.deadline),
        "the verdict was requested"
    );
    parent.release_one();
    assert!(
        parent.await_requests(3, setup.deadline),
        "the stop was requested"
    );
    assert!(
        child.await_requests(1, setup.deadline),
        "the child stalled its model call"
    );
    parent.release();
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    let started = one(&lines, "job_started");
    let job_id = started["job_id"].as_str().unwrap();
    let stopped = completed_for(&lines, "jobs");
    assert_eq!(stopped["payload"]["status"], "completed");
    // The stop call reports the cancellation in its text: the job, not the
    // call, ends cancelled.
    let report = stopped["payload"]["content"][0]["text"].as_str().unwrap();
    assert!(
        report.contains(&format!("Job {job_id} cancelled")),
        "{report}"
    );
    // The stop claims the end: the lines carry its action.
    let action = stopped["action_id"].as_str().unwrap();
    for kind in ["delegate_finished", "job_completed"] {
        let line = lines.iter().find(|line| line["kind"] == kind).unwrap();
        assert_eq!(line["payload"]["job_id"], job_id);
        assert_eq!(line["action_id"], action, "{kind} came as a notice");
    }
    let done = one(&lines, "job_completed");
    assert_eq!(done["status"], "cancelled");
    // The child shut down on SIGTERM: its end is in the parent's log, so
    // the exit line is already written when it is read.
    let delegate = one(&lines, "delegate_started");
    let child_id = delegate["delegate_session_id"].as_str().unwrap();
    let exited = read_lines(&ask_sessions(&setup).join(child_id).join("events.jsonl"))
        .last()
        .unwrap()
        .clone();
    assert_eq!(exited["kind"], "fiber_exited");
    assert_eq!(exited["payload"]["exit_code"], 143);
}

/// A child that stalls mid-reply: the parent's stop, close or budget end is
/// what finishes it.
fn stall() -> Response {
    let prefix = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Working\"}\n\n";
    Response::stall(200, prefix, prefix.len() + 100000).header("content-type", "text/event-stream")
}

#[test]
fn a_real_sighup_exits_129_without_a_session_ended_cause() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let server = ProviderServer::start([stall()]).unwrap();
    providers(&setup, &server, &server);
    slow_idle(&setup);

    let id = ::support::mint("s_");
    let parent_id = ::support::mint("s_");
    let job = ::support::mint("j_");
    let (mut running, _lifeline) = Running::spawn_stdin(
        &setup,
        &[
            "session",
            "--id",
            &id,
            "--workspace",
            setup.root.path().to_str().unwrap(),
            "--model",
            "pa/m",
            "--prompt",
            "work while the provider is held",
            "--parent",
            &parent_id,
            "--delegate-id",
            &job,
            "--depth",
            "1",
        ],
        Stdio::piped(),
    );
    running.wait_line("the delegate's running model call", |line| {
        line["kind"] == "assistant_message_started"
    });
    assert!(
        server.await_requests(1, setup.deadline),
        "the provider call is held"
    );
    assert!(fakes::kill_pid(running.child.id(), "HUP").unwrap());

    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(129), "{stderr}");
    let exited = lines.last().expect("fiber_exited is the last stdout line");
    assert_eq!(exited["kind"], "fiber_exited");
    assert_eq!(exited["payload"]["exit_code"], 129);
    assert!(
        exited["payload"]["error"].is_null(),
        "an ordinary SIGHUP has no lifeline cause: {exited}"
    );
    support::assert_session_process_boundaries(
        &lines,
        &id,
        SESSION_FIRST_DOC,
        PROCESS_START_DOC,
        PROCESS_END_DOC,
    );
}

#[test]
fn a_parent_crash_keeps_the_delegate_under_its_keeper_until_stopped() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([stall()]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);

    let id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &id,
        &["--model", "pa/m", "--prompt", "scan the tree"],
    );
    // The delegate runs its turn: the log names the run, and the child
    // stalled mid-reply.
    let started = running.wait_line("the delegate start", |line| {
        line["kind"] == "delegate_started"
    });
    let delegate = started.last().unwrap();
    let child_id = delegate["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        child.await_requests(1, setup.deadline),
        "the child stalled its model call"
    );
    // Subscribed before the kill: the child's exit is awaited on this
    // socket, so a shutdown that beats a later subscription cannot hide
    // the exit line.
    let child_socket = support::Socket::connect(setup.deadline, &setup.session_socket(&child_id));
    let sub = support::subscribe_direct(&child_socket);
    // The parent is gone however it died: SIGKILL to its group, which the
    // child left when it became its own leader.
    fakes::kill_group(running.group, "KILL").unwrap();
    let (status, _, _) = running.wait();
    assert_eq!(status.code(), None);
    // The keeper owns the socketpair peer, so the parent's death does not
    // close the delegate lifeline. The still-live delegate remains reachable
    // and stops only on this explicit close.
    close_now(&child_socket);
    let lines = support::until_after(&child_socket, &sub, "the child's exit", |line| {
        line["kind"] == "fiber_exited"
    });
    let exited = lines.last().unwrap();
    assert_eq!(exited["payload"]["exit_code"], 0);
}

#[test]
fn a_close_with_now_stops_the_delegate_and_exits_0() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([stall()]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);

    let id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &id,
        &["--model", "pa/m", "--prompt", "scan the tree"],
    );
    let started = running.wait_line("the delegate start", |line| {
        line["kind"] == "delegate_started"
    });
    let delegate = started.last().unwrap();
    let job_id = delegate["payload"]["job_id"].as_str().unwrap().to_owned();
    let child_id = delegate["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        child.await_requests(1, setup.deadline),
        "the child stalled its model call"
    );
    let client = running.connect(&setup);
    support::subscribe_direct(&client);
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (status, out, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    // The shutdown stops the delegate as a stop does: its finish, then its
    // cancelled end, each once. The end is in the log, so the child's exit
    // line is already written when it is read.
    let kinds = owned_kinds(&out);
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| *kind == "delegate_finished")
            .count(),
        1
    );
    assert_eq!(
        kinds.iter().filter(|kind| *kind == "job_completed").count(),
        1
    );
    let finished = one(&out, "delegate_finished");
    assert_eq!(finished["job_id"], job_id);
    let done = one(&out, "job_completed");
    assert_eq!(done["job_id"], job_id);
    assert_eq!(done["status"], "cancelled");
    let exited = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(&child_id)
            .join("events.jsonl"),
    )
    .last()
    .unwrap()
    .clone();
    assert_eq!(exited["kind"], "fiber_exited");
    assert_eq!(exited["payload"]["exit_code"], 143);
}

/// The crash test's stream kinds before the crash boundary, setting aside
/// `session_status`, `clients` and `attention` per `docs/testing.md`
/// ("Event streams"): session start through the prompt turn's final
/// assistant message. The crash lands after both delegates start, so this
/// prefix is fixed; the `clients` count is asserted separately. The pinned
/// order is the contract's: `session_started` first with `fiber_started`
/// after it, `extensions_loaded` before the first model request and
/// `preamble_built` before the next one (`docs/events.md`, "Process
/// boundary", "Extensions" and "Preamble"); each reply's items closed by
/// `assistant_message_completed` (`docs/events.md`, "Actions"). The two
/// `assistant_message_delta` lines per text reply are the scripted fake's
/// two fragments (`fakes::wire::hello`), pinned as the complete list
/// against the fake provider per `docs/testing/fakes.md` ("Live calls and
/// evals"); a real model's chunking varies. The turn and step interiors
/// hold no promised order: the multiset pins their membership.
const CRASH_PREFIX_START: &[&str] = &[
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
const CRASH_PREFIX_FIRST_DELEGATE: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
];
const CRASH_PREFIX_SECOND_DELEGATE: &[&str] = &[
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
];
const CRASH_PREFIX_FINAL_REPLY: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const CRASH_PREFIX_SEGMENTS: &[&[&str]] = &[
    CRASH_PREFIX_START,
    CRASH_PREFIX_FIRST_DELEGATE,
    CRASH_PREFIX_SECOND_DELEGATE,
    CRASH_PREFIX_FINAL_REPLY,
];

/// The crash boundary's open turn pair: a turn's end immediately before
/// the next turn's start. The crashed finish either joins the
/// still-running prompt turn or opens its own wake turn, so the pair is
/// taken only whole, and only here: every later boundary is held by a
/// wait, so its turns are fixed. A half-taken or reversed pair is not a
/// turn edge and fails the boundary shape.
const CRASH_TURN_PAIR: &[&str] = &["turn_completed", "turn_started"];

/// The crashed delegate's end: the notice joins at a step boundary, and its
/// `delegate_finished` is written just before its `job_completed`
/// (`docs/events.md`, "`delegate_finished`"). Its position against the rest is open:
/// the sibling's completion has no promised order against the parent's turn
/// edges, so the helper compares the end with the rest as a set.
const CRASH_END: &[&str] = &["step_started", "delegate_finished", "job_completed"];

/// The crash test's remaining stream kinds: the crashed delegate's wake
/// message through `fiber_exited`. The sibling's release waits out the
/// crashed wake turn, the steer waits out the sibling's, and the close waits
/// out the late delegate's, so each later boundary holds its own turns; the
/// completions still race the parent's turn edges, so only the multiset of
/// these with the crashed end is pinned.
const CRASH_REST_CRASHED_WAKE: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "usage_recorded",
    "turn_started",
    "step_started",
];
const CRASH_REST_SIBLING_WAKE: &[&str] = &[
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "steering_queue",
];
const CRASH_REST_STEERED_TURN: &[&str] = &[
    "steering_queue",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
];
const CRASH_REST_LATE_DELEGATE: &[&str] = &[
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const CRASH_REST_LATE_WAKE: &[&str] = &[
    "turn_completed",
    "usage_recorded",
    "turn_started",
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
];
const CRASH_REST_EXIT: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const CRASH_REST_SEGMENTS: &[&[&str]] = &[
    CRASH_REST_CRASHED_WAKE,
    CRASH_REST_SIBLING_WAKE,
    CRASH_REST_STEERED_TURN,
    CRASH_REST_LATE_DELEGATE,
    CRASH_REST_LATE_WAKE,
    CRASH_REST_EXIT,
];

/// Asserts the crash stream's promised order and per-delegate identity:
/// the fixed prefix, the open turn pair and the racing remainder as one
/// multiset, with the turn pair whole or absent at the boundary; the
/// lifecycle edges of the one session the stream logs; and the documented
/// per-delegate relations by job (`docs/events.md`, "Jobs"): each
/// `job_started` precedes its matching `delegate_started`, and each
/// `delegate_finished` sits immediately before its matching
/// `job_completed`. The pair is never half-taken. The caller counts the
/// starts and finishes; this helper checks only their order and identity.
#[track_caller]
fn assert_crash_ordered(lines: &[Value]) {
    let kinds: Vec<&str> = support::kinds(lines);
    let crash_prefix = CRASH_PREFIX_SEGMENTS.concat();
    let crash_rest = CRASH_REST_SEGMENTS.concat();
    let mut expected = crash_prefix.clone();
    if kinds.get(crash_prefix.len()..crash_prefix.len() + 2) == Some(CRASH_TURN_PAIR) {
        expected.extend(CRASH_TURN_PAIR);
    }
    expected.extend(CRASH_END.iter().copied().chain(crash_rest.iter().copied()));
    // The unpromised prefix, pair and remainder hold exactly these kinds
    // as a set: a duplicated, missing or extra kind fails here, while any
    // unpromised order passes.
    support::assert_kinds_multiset(&owned_kinds(lines), &expected, &[], None, COUNT_DOC);
    // The stream logs one session: its first line opens the session, each
    // process run closes, and its last line exits it
    // (`docs/events.md`, "Process boundary").
    let session = lines
        .iter()
        .find(|line| line["kind"] == "session_started")
        .and_then(|line| line.get("session_id"))
        .and_then(Value::as_str)
        .expect("the crash stream opens its session");
    support::assert_session_process_boundaries(
        lines,
        session,
        SESSION_FIRST_DOC,
        PROCESS_START_DOC,
        PROCESS_END_DOC,
    );
    // Each started job keeps its cited start pair; each started job with
    // an end event keeps its cited end pair. A crashed run holds neither
    // end event, so only its start is checked, and a later run cannot
    // borrow an earlier run's events.
    fn job_id(line: &Value) -> Option<&str> {
        line.get("payload")
            .and_then(|payload| payload.get("job_id"))
            .and_then(Value::as_str)
    }
    let mut jobs: Vec<&str> = Vec::new();
    for line in lines.iter().filter(|line| line["kind"] == "job_started") {
        let job = line["payload"]["job_id"].as_str().unwrap();
        if !jobs.contains(&job) {
            jobs.push(job);
        }
    }
    for job in jobs {
        support::assert_promised_order(
            lines,
            job,
            ("job_started", "delegate_started"),
            support::Relation::After,
            DELEGATE_START_DOC,
        );
        let ended = lines.iter().any(|line| {
            job_id(line) == Some(job)
                && (line["kind"] == "delegate_finished" || line["kind"] == "job_completed")
        });
        if ended {
            support::assert_promised_order(
                lines,
                job,
                ("delegate_finished", "job_completed"),
                support::Relation::JustBefore,
                DELEGATE_END_DOC,
            );
        }
    }
    // An end pair without a start holds no run: the finish still sits
    // immediately before its completion, and vice versa, with nothing
    // between (`docs/events.md`, "Jobs").
    let started = |id: &str| {
        lines
            .iter()
            .any(|line| line["kind"] == "job_started" && job_id(line) == Some(id))
    };
    for (i, line) in lines.iter().enumerate() {
        let Some(id) = job_id(line) else { continue };
        if started(id) {
            continue;
        }
        if line["kind"] == "delegate_finished" {
            assert!(
                lines.get(i + 1).is_some_and(
                    |done| done["kind"] == "job_completed" && job_id(done) == Some(id)
                ),
                "start-less finish for job {id} at index {i} is not immediately followed by its completion",
            );
        }
        if line["kind"] == "job_completed" {
            assert!(
                i.checked_sub(1)
                    .and_then(|prev| lines.get(prev))
                    .is_some_and(|finish| finish["kind"] == "delegate_finished"
                        && job_id(finish) == Some(id)),
                "start-less completion for job {id} at index {i} is not immediately preceded by its finish",
            );
        }
    }
}

/// Builds crash-shaped lines from kinds, one line per kind in order, giving
/// each `job_started` run a fresh job that its `delegate_started` joins and
/// its `delegate_finished` and `job_completed` close, so the per-delegate
/// identity the helper checks holds by construction. Every line logs the
/// one synthetic session, so the lifecycle helper can filter the stream.
/// A finish or completion with no run pending takes a fresh job instead,
/// so the broken shape reaches the helper as a mismatched pair rather
/// than a builder panic.
fn crash_lines(kinds: &[&str]) -> Vec<Value> {
    let mut lines = Vec::with_capacity(kinds.len());
    let mut open: Vec<String> = Vec::new();
    let mut next = 0;
    let mut finishing: Option<String> = None;
    for kind in kinds {
        let mut line = json!({"kind": kind, "payload": {}, "session_id": "s_crash"});
        let id = match *kind {
            "job_started" => {
                let id = format!("j{next}");
                next += 1;
                open.push(id.clone());
                Some(id)
            }
            "delegate_started" => Some(open.remove(0)),
            "delegate_finished" => {
                let id = if open.is_empty() {
                    let id = format!("j{next}");
                    next += 1;
                    id
                } else {
                    open.remove(0)
                };
                finishing = Some(id.clone());
                Some(id)
            }
            "job_completed" => Some(finishing.take().unwrap_or_else(|| {
                let id = format!("j{next}");
                next += 1;
                id
            })),
            _ => None,
        };
        if let Some(id) = id {
            line["payload"]["job_id"] = Value::String(id);
        }
        lines.push(line);
    }
    lines
}

/// `assert_crash_ordered` pins only promised order and identity: both
/// crash-boundary shapes pass, unpromised remainder orders pass, and a
/// missing or reordered promised event, or a mismatched job, fails. The
/// joined shape holds the crashed end inside the still-running prompt
/// turn, where the waiting finish notice arrives; the split shape holds
/// the same end inside its own wake turn. The crashed end has no promised
/// position against the rest, so the prefix, pair and remainder form one
/// set; both shapes keep each `delegate_finished` just before its matching
/// `job_completed` (`docs/events.md`, "Jobs"). A start needs no adjacency:
/// the remainder's start still passes pushed one line later.
#[test]
fn assert_crash_ordered_pins_only_promised_order() {
    let crash_prefix = CRASH_PREFIX_SEGMENTS.concat();
    let crash_rest = CRASH_REST_SEGMENTS.concat();
    let kinds_split: Vec<&str> = [
        crash_prefix.as_slice(),
        CRASH_TURN_PAIR,
        CRASH_END,
        crash_rest.as_slice(),
    ]
    .concat();
    // The builder emits one line per kind in order, so kind positions below
    // index the lines too: the fakes hold no unordered lines.
    let split = crash_lines(&kinds_split);
    assert_crash_ordered(&split);
    let kinds_joined: Vec<&str> =
        [crash_prefix.as_slice(), CRASH_END, crash_rest.as_slice()].concat();
    assert_eq!(
        kinds_joined.len() + CRASH_TURN_PAIR.len(),
        kinds_split.len()
    );
    let joined = crash_lines(&kinds_joined);
    assert_crash_ordered(&joined);
    let at = crash_prefix.len();
    let end_at = at + CRASH_TURN_PAIR.len();
    // Unpromised remainder orders pass with the same multiset: the crashed
    // end after its wake message, and a parent turn edge beside the
    // sibling's copied usage. The end moves as whole lines, so each moved
    // finish keeps its job.
    let mut end_late = split.clone();
    let end: Vec<Value> = end_late.drain(end_at..end_at + CRASH_END.len()).collect();
    for (i, line) in end.into_iter().enumerate() {
        end_late.insert(end_at + 6 + i, line);
    }
    assert_ne!(end_late, split);
    assert_crash_ordered(&end_late);
    let edge = end_at + CRASH_END.len() + 6;
    assert_eq!(
        &kinds_split[edge..edge + 2],
        &["turn_completed", "usage_recorded"]
    );
    let mut edge_swap = split.clone();
    edge_swap.swap(edge, edge + 1);
    assert_crash_ordered(&edge_swap);
    // A start need not sit beside its delegate start: pushing the
    // remainder's delegate start one line later keeps the multiset and the
    // promised order, so it passes.
    let gap = kinds_split
        .iter()
        .enumerate()
        .find(|(i, kind)| *i > end_at && **kind == "delegate_started")
        .map(|(i, _)| i)
        .unwrap();
    assert_eq!(kinds_split[gap + 1], "tool_call_completed");
    let mut gapped = split.clone();
    gapped.swap(gap, gap + 1);
    assert_crash_ordered(&gapped);
    // Each flip of a pinned comparison fails: a changed prefix or rest
    // kind, a half-taken or reversed turn pair, a missing or reordered
    // finish, a reordered start, a mismatched job, and a truncation or a
    // trailing line. The reorder and mismatch flips keep the multiset, so
    // only the promised-order check rejects them.
    let mut prefix_flip = split.clone();
    prefix_flip[0]["kind"] = json!("fiber_exited");
    let mut rest_flip = split.clone();
    let last = rest_flip.len() - 1;
    rest_flip[last]["kind"] = json!("turn_started");
    let mut cases: Vec<Vec<Value>> = vec![prefix_flip, rest_flip];
    for pair in [
        vec!["turn_completed"],
        vec!["turn_started"],
        vec!["turn_started", "turn_completed"],
    ] {
        let kinds: Vec<&str> = [
            crash_prefix.as_slice(),
            pair.as_slice(),
            CRASH_END,
            crash_rest.as_slice(),
        ]
        .concat();
        cases.push(crash_lines(&kinds));
    }
    for end in [
        vec!["step_started", "job_completed"],
        vec!["step_started", "job_completed", "delegate_finished"],
        vec!["delegate_finished", "job_completed"],
    ] {
        let kinds: Vec<&str> = [
            crash_prefix.as_slice(),
            CRASH_TURN_PAIR,
            end.as_slice(),
            crash_rest.as_slice(),
        ]
        .concat();
        cases.push(crash_lines(&kinds));
    }
    for (first, second) in [
        ("delegate_finished", "job_completed"),
        ("job_started", "delegate_started"),
    ] {
        let mut reordered = split.clone();
        let i = kinds_split.iter().position(|kind| *kind == first).unwrap();
        assert_eq!(kinds_split[i + 1], second);
        reordered.swap(i, i + 1);
        cases.push(reordered);
    }
    // A job the run never started breaks the identity with the multiset
    // untouched: the helper checks the payload, not just the kind.
    for kind in ["delegate_started", "delegate_finished", "job_completed"] {
        let mut wrong = split.clone();
        let i = kinds_split.iter().position(|k| *k == kind).unwrap();
        wrong[i]["payload"]["job_id"] = json!("j_nowhere");
        cases.push(wrong);
    }
    cases.push(split[..split.len() - 1].to_vec());
    let mut trailing = split.clone();
    trailing.push(json!({"kind": "turn_completed", "payload": {}}));
    cases.push(trailing);
    // The joined shape's own flips fail too: a half pair with no wake turn
    // is still half a pair, and its missing finish still fails.
    let mut joined_half = joined.clone();
    joined_half.insert(at, json!({"kind": "turn_completed", "payload": {}}));
    cases.push(joined_half);
    let mut joined_unfinished = joined.clone();
    joined_unfinished.remove(at + 1);
    cases.push(joined_unfinished);
    for broken in &cases {
        assert!(
            std::panic::catch_unwind(|| assert_crash_ordered(broken)).is_err(),
            "accepted {broken:?}"
        );
    }
    // The window the pair vacates holds the crashed end, in order: the
    // finish still precedes the end with no turn boundary between them.
    assert_eq!(&kinds_joined[at..at + 3], CRASH_END);
    assert_eq!(&kinds_split[at..end_at], CRASH_TURN_PAIR);
    assert_eq!(&kinds_split[end_at..end_at + 3], CRASH_END);
}

#[test]
fn a_crashed_delegate_ends_failed_while_its_sibling_completes() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    // Two delegates from two prompt turns: the first receipt's reply
    // spawns the second, and the second receipt's reply ends the prompt.
    // Reviewer verdicts answer "allow", as the answering helper does. A
    // request carrying the steered text below spawns a third delegate.
    let parent = ProviderServer::start_responding({
        let session_calls = Arc::new(AtomicUsize::new(0));
        let spawned_third = Arc::new(AtomicBool::new(false));
        move |request: &Request| {
            let text = String::from_utf8_lossy(&request.body);
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["tools"]
                .as_array()
                .is_none_or(|tools| tools.is_empty())
            {
                return text_reply("allow");
            }
            if text.contains("scan again") && !spawned_third.swap(true, Ordering::SeqCst) {
                return support::stream(&[spawn_call("fiber:pb/m")]);
            }
            if session_calls.fetch_add(1, Ordering::SeqCst) < 2 {
                return support::stream(&[spawn_call("fiber:pb/m")]);
            }
            support::hello()
        }
    })
    .unwrap();
    // Both children stall on their first model call; a third reply serves
    // the late delegate the steer below spawns.
    let child =
        ProviderServer::start([support::hello(), support::hello(), support::hello()]).unwrap();
    child.hold();
    providers(&setup, &parent, &child);
    slow_idle(&setup);

    let id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &id,
        &["--model", "pa/m", "--prompt", "scan the tree"],
    );
    // Both delegates run their turns: each stalled its model call.
    assert!(
        child.await_requests(2, setup.deadline),
        "both children stalled their model calls"
    );
    let mut child_ids = Vec::new();
    running.wait_line("both delegates start", |line| {
        if line["kind"] == "delegate_started" {
            child_ids.push(
                line["payload"]["delegate_session_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
        }
        child_ids.len() == 2
    });
    // Crash the first delegate as an outside kill does: SIGKILL to its
    // group, which it leads. Its sibling keeps stalling, so the crashed
    // end and its wake turn complete before the release: the sibling's end
    // lands in its own later turn and the stream order is fixed.
    support::kill_matching(setup.deadline, &child_ids[0]).unwrap();
    let mut ends = running.wait_line_within("the crashed delegate end", |line| {
        line["kind"] == "job_completed"
    });
    ends.retain(|line| line["kind"] == "job_completed");
    assert_eq!(ends.len(), 1, "the crashed delegate ends: {ends:?}");
    running.wait_line_within("the crashed end's wake turn", |line| {
        line["kind"] == "turn_completed"
    });
    child.release();
    // The sibling's end arrives, each delegate ending once.
    while ends.len() < 2 {
        let more = running.wait_line_within("the sibling delegate end", |line| {
            line["kind"] == "job_completed"
        });
        ends.extend(
            more.into_iter()
                .filter(|line| line["kind"] == "job_completed"),
        );
    }
    assert_eq!(ends.len(), 2, "each delegate ends once: {ends:?}");
    // The sibling's wake turn completes before the steer, so the steered
    // spawn starts its own turn and the stream order is fixed.
    running.wait_line_within("the sibling end's wake turn", |line| {
        line["kind"] == "turn_completed"
    });
    // The registry still answers commands: steer the parent, which spawns
    // a third delegate that completes on its released provider.
    let client = running.connect(&setup);
    support::subscribe_direct(&client);
    client.send(
        r#"{"id":"c_again","command":"steer","args":{"content":[{"type":"text","text":"scan again"}]}}"#,
    );
    while ends.len() < 3 {
        let more = running.wait_line("the third delegate end", |line| {
            line["kind"] == "job_completed"
        });
        ends.extend(
            more.into_iter()
                .filter(|line| line["kind"] == "job_completed"),
        );
    }
    assert_eq!(ends.len(), 3, "each delegate ends once: {ends:?}");
    // The late delegate's end wakes one more turn: let it complete
    // before closing, so the close lands idle and interrupts nothing.
    running.wait_line("the late delegate's wake turn", |line| {
        line["kind"] == "turn_completed"
    });
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    // The crash is contained to the dead delegate: it ends failed with
    // the signal named, never a `failed signal` status; its sibling and
    // the late delegate complete, and every parent turn completes.
    assert_crash_ordered(&lines);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line["kind"] == "clients")
            .count(),
        1,
        "one attach, one clients line"
    );
    let starts: Vec<Value> = lines
        .iter()
        .filter(|line| line["kind"] == "delegate_started")
        .cloned()
        .collect();
    assert_eq!(starts.len(), 3, "two delegates, then the steered one");
    let job_of = |session: &str| {
        starts
            .iter()
            .find(|line| line["payload"]["delegate_session_id"] == session)
            .unwrap()["payload"]["job_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let crashed_done = ended(&lines, &job_of(&child_ids[0]));
    assert_eq!(crashed_done["payload"]["status"], "failed");
    assert_eq!(crashed_done["payload"]["error"]["code"], "signal");
    let sibling_done = ended(&lines, &job_of(&child_ids[1]));
    assert_eq!(sibling_done["payload"]["status"], "completed");
    let finished: Vec<Value> = lines
        .iter()
        .filter(|line| line["kind"] == "delegate_finished")
        .cloned()
        .collect();
    assert_eq!(finished.len(), 3, "one finish per delegate: {finished:?}");
    // Each finished delegate's notice reaches the parent's model: the wake
    // carries the delegate's final message (`docs/delegates.md`, "Results"),
    // rendered naming the job.
    let bodies: Vec<String> = parent
        .requests()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    for child in child_ids.iter().take(2) {
        let notice = format!("delegate {} finished", job_of(child));
        assert!(
            bodies.iter().any(|body| body.contains(&notice)),
            "no later parent request carries the {notice} wake"
        );
    }
    // The sibling ran to completion on the scripted `Hello.` reply, so its
    // wake carries that final message in the same request as its notice; a
    // wake omitting the result would pass the notice check above. The
    // crashed delegate has no final message (empty text), so its notice
    // alone is asserted.
    let sibling_notice = format!("delegate {} finished", job_of(&child_ids[1]));
    assert!(
        bodies
            .iter()
            .any(|body| body.contains(&sibling_notice) && body.contains("Hello.")),
        "no later parent request carries the {sibling_notice} wake with its final message"
    );
    for line in lines.iter().filter(|line| line["kind"] == "turn_completed") {
        assert_eq!(line["payload"]["outcome"], "completed", "{line}");
    }
}

/// An escalation parent fixture. Only its non-usage skeleton is ordered;
/// copied and reviewer usage are checked as bounded multisets.
const ESC_PARENT_START: &[&str] = &[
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
const ESC_PARENT_SPAWN: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
];
const ESC_PARENT_NOTICE: &[&str] = &[
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "turn_started",
    "step_started",
    "jobs_pending_notified",
    "assistant_message_started",
    "assistant_message_delta",
];
const ESC_PARENT_WAKE: &[&str] = &[
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "turn_started",
];
const ESC_PARENT_FINISH: &[&str] = &[
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const ESC_PARENT_EXIT: &[&str] = &["fiber_exited"];
const ESC_PARENT_ORDERED_SEGMENTS: &[&[&str]] = &[
    ESC_PARENT_START,
    ESC_PARENT_SPAWN,
    ESC_PARENT_NOTICE,
    ESC_PARENT_WAKE,
    ESC_PARENT_FINISH,
    ESC_PARENT_EXIT,
];

/// An escalation child fixture, with reviewer usage allowed on either
/// side of the permission decision, not assigned a position by this list.
const ESC_CHILD_START: &[&str] = &[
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
const ESC_CHILD_DECISION: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "permission_resolved",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const ESC_CHILD_EXIT: &[&str] = &["turn_completed", "fiber_exited"];
const ESC_CHILD_ORDERED_SEGMENTS: &[&[&str]] =
    &[ESC_CHILD_START, ESC_CHILD_DECISION, ESC_CHILD_EXIT];

fn assert_escalation_stream(lines: &[Value], expected: &[&str]) {
    // `docs/events.md`, "Process boundary": start/exit bound the process.
    // "usage_recorded": one per fixture model call; `docs/delegates.md`, "Streams": each child usage is copied, with no order against turn end.
    // "Permissions": a child's escalation is a block, not a person request.
    let lo = lines
        .iter()
        .position(|line| line["kind"] == "fiber_started")
        .unwrap();
    let hi = lines
        .iter()
        .position(|line| line["kind"] == "fiber_exited")
        .unwrap();
    let first = expected
        .iter()
        .position(|kind| *kind == "fiber_started")
        .unwrap();
    let last = expected
        .iter()
        .position(|kind| *kind == "fiber_exited")
        .unwrap();
    support::assert_set_between(lines, lo, hi, &expected[first + 1..last]);
    // The window pins every interior kind exactly; the rest is a set: no
    // doc promises the turn's kind order. `usage_recorded` is ignored on
    // both sides: one per fixture model call, with no order against turn
    // end. The delegate pair keeps its cited order (`docs/events.md`,
    // "Jobs"); a stream without a delegate start holds no pair to check.
    let ours: Vec<Value> = lines
        .iter()
        .filter(|line| line["kind"] != "usage_recorded")
        .cloned()
        .collect();
    let theirs: Vec<_> = expected
        .iter()
        .copied()
        .filter(|kind| *kind != "usage_recorded")
        .collect();
    support::assert_kinds_multiset(&owned_kinds(&ours), &theirs, &[], None, COUNT_DOC);
    let job = lines
        .iter()
        .find(|line| line["kind"] == "delegate_started")
        .and_then(|line| line.get("payload"))
        .and_then(|payload| payload.get("job_id"))
        .and_then(Value::as_str);
    if let Some(job) = job {
        support::assert_promised_order(
            lines,
            job,
            ("job_started", "delegate_started"),
            support::Relation::After,
            DELEGATE_START_DOC,
        );
        support::assert_promised_order(
            lines,
            job,
            ("delegate_finished", "job_completed"),
            support::Relation::JustBefore,
            DELEGATE_END_DOC,
        );
    }
}

/// Count the session's own calls by action, and reviewer calls by purpose.
/// Copies are checked against the child's calls separately, never deduplicated.
fn assert_escalation_calls(lines: &[Value], purposes: &[&str]) {
    for (start, assistant) in lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line["kind"] == "assistant_message_started")
    {
        let action = &assistant["action_id"];
        let end = lines
            .iter()
            .position(|line| {
                line["kind"] == "assistant_message_completed" && line["action_id"] == *action
            })
            .unwrap();
        let usage: Vec<_> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| {
                line["kind"] == "usage_recorded"
                    && line["payload"]["origin_session_id"].is_null()
                    && line["action_id"] == *action
            })
            .collect();
        // `docs/events.md`, "`usage_recorded`": one per model call;
        // "Actions": the assistant message encloses the streamed reply.
        assert_eq!(usage.len(), 1, "one model call for {action}");
        assert!(
            start < usage[0].0 && usage[0].0 < end,
            "own call settles within its assistant message"
        );
    }
    let action = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested")
        .unwrap()["action_id"]
        .clone();
    let mut review: Vec<_> = lines
        .iter()
        .filter(|line| {
            line["kind"] == "usage_recorded"
                && line["payload"]["origin_session_id"].is_null()
                && !line["payload"]["reviewer"].is_null()
        })
        .map(|line| {
            assert_eq!(line["payload"]["reviewer"]["action_id"], action);
            assert!(line["action_id"].is_null());
            line["payload"]["reviewer"]["purpose"].as_str().unwrap()
        })
        .collect();
    review.sort_unstable();
    // `docs/events.md`, "`usage_recorded`": reviewer purpose and action_id
    // identify each fixture review call, outside assistant-message actions.
    assert_eq!(review, purposes);
}

#[test]
fn escalation_copy_can_precede_the_independent_parent_turn_end() {
    let mut lines = support::expected(&ESC_PARENT_ORDERED_SEGMENTS.concat());
    for line in &mut lines {
        if [
            "job_started",
            "delegate_started",
            "delegate_finished",
            "job_completed",
        ]
        .contains(&line["kind"].as_str().unwrap())
        {
            line["payload"]["job_id"] = json!("j_esc");
        }
    }
    lines.swap(34, 35);
    assert_escalation_stream(&lines, &ESC_PARENT_ORDERED_SEGMENTS.concat());
    // A reversed delegate pair fails: exact membership is not permission
    // to reverse the cited start relation.
    let mut reversed = lines.clone();
    reversed.swap(14, 15);
    assert!(
        std::panic::catch_unwind(|| {
            assert_escalation_stream(&reversed, &ESC_PARENT_ORDERED_SEGMENTS.concat())
        })
        .is_err()
    );
    for usage in [9, 11, 22, 32, 34, 36, 37, 38, 39, 48] {
        let mut missing = lines.clone();
        assert_eq!(missing.remove(usage)["kind"], "usage_recorded");
        assert!(
            std::panic::catch_unwind(|| {
                assert_escalation_stream(&missing, &ESC_PARENT_ORDERED_SEGMENTS.concat())
            })
            .is_err()
        );
        let mut duplicate = lines.clone();
        duplicate.insert(usage, lines[usage].clone());
        assert!(
            std::panic::catch_unwind(|| {
                assert_escalation_stream(&duplicate, &ESC_PARENT_ORDERED_SEGMENTS.concat())
            })
            .is_err()
        );
    }
}

#[test]
fn escalation_review_usage_can_follow_the_permission_decision() {
    let mut lines = support::expected(&ESC_CHILD_ORDERED_SEGMENTS.concat());
    lines.swap(12, 14);
    assert_escalation_stream(&lines, &ESC_CHILD_ORDERED_SEGMENTS.concat());
    for usage in [9, 11, 13, 14, 19] {
        let mut missing = lines.clone();
        assert_eq!(missing.remove(usage)["kind"], "usage_recorded");
        assert!(
            std::panic::catch_unwind(|| {
                assert_escalation_stream(&missing, &ESC_CHILD_ORDERED_SEGMENTS.concat())
            })
            .is_err()
        );
        let mut duplicate = lines.clone();
        duplicate.insert(usage, lines[usage].clone());
        assert!(
            std::panic::catch_unwind(|| {
                assert_escalation_stream(&duplicate, &ESC_CHILD_ORDERED_SEGMENTS.concat())
            })
            .is_err()
        );
    }
}

/// A delegate receives the parent's per-run reviewer and block limit:
/// its own reviewer blocks the second call after the first is allowed, and
/// a headless run ends with `blocked` at the session limit
/// (`docs/permissions.md`, "What happens on a block" and "Headless").
#[test]
fn a_delegate_inherits_the_run_layer_reviewer_and_block_limit() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    support::write_json(
        &setup.root.path().join("reviewer.json"),
        &json!({"steps": [
            {"text": "allow"},
            {"text": "check"},
            {"text": "No further detached commands\nblock"},
            {"text": "check"},
            {"text": "No further detached commands\nblock"}
        ]}),
    );
    let parent = ProviderServer::start_responding({
        let spawned = AtomicBool::new(false);
        move |_request: &Request| {
            if spawned.swap(true, Ordering::SeqCst) {
                support::hello()
            } else {
                support::stream(&[spawn_call("fiber:pb/m")])
            }
        }
    })
    .unwrap();
    let detached_call = |id| {
        support::stream(&[function_call(
            id,
            "shell",
            &json!({"command": "true", "detach": true}),
        )])
    };
    let child = ProviderServer::start([
        detached_call("call_detach_1"),
        detached_call("call_detach_2"),
        detached_call("call_detach_3"),
    ])
    .unwrap();
    providers(&setup, &parent, &child);
    support::write_json(&setup.home().join("config.json"), &json!({"model": "pa/m"}));

    let running = Running::spawn(
        &setup,
        &[
            "ask",
            "-c",
            "reviewer.model=scripted/reviewer.json",
            "-c",
            "reviewer.block_limits.session=2",
            "scan the tree",
        ],
    );
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    let delegate = one(&lines, "delegate_started");
    let child_id = delegate["delegate_session_id"].as_str().unwrap();
    let child_lines = read_lines(&ask_sessions(&setup).join(child_id).join("events.jsonl"));
    let decisions: Vec<_> = child_lines
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
        .map(|line| {
            json!({
                "decision": line["payload"]["decision"],
                "decided_by": line["payload"]["decided_by"],
                "reviewer_model": line["payload"]["reviewer"]["model"],
            })
        })
        .collect();
    let ended = child_lines
        .iter()
        .find(|line| line["kind"] == "turn_completed")
        .expect("the child turn ends");
    // One allowed call followed by two blocks is the scripted request order
    // (`docs/testing/fakes.md`, "Model calls"); two blocks reaches the
    // per-run session limit (`docs/configuration.md`, "Keys").
    assert_eq!(
        json!({
            "decisions": decisions,
            "outcome": ended["payload"]["outcome"],
            "error_code": ended["payload"]["error"]["code"],
            "error_message": ended["payload"]["error"]["message"],
        }),
        json!({
            "decisions": [
                {"decision": "allow", "decided_by": "reviewer", "reviewer_model": "scripted/reviewer.json"},
                {"decision": "deny", "decided_by": "reviewer", "reviewer_model": "scripted/reviewer.json"},
                {"decision": "deny", "decided_by": "reviewer", "reviewer_model": "scripted/reviewer.json"},
            ],
            "outcome": "failed",
            "error_code": "blocked",
            "error_message": "The reviewer blocked 2 calls and no person can answer.",
        })
    );
}

#[test]
fn a_spawned_delegate_keeps_the_parent_reviewer_setting_after_config_changes() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent_calls = Arc::new(AtomicUsize::new(0));
    let parent = ProviderServer::start_responding({
        let parent_calls = Arc::clone(&parent_calls);
        move |_request: &Request| match parent_calls.fetch_add(1, Ordering::SeqCst) {
            0 => support::hello(),
            1 => support::stream(&[spawn_call("fiber:pb/m")]),
            _ => support::hello(),
        }
    })
    .unwrap();
    let child = ProviderServer::start_responding(|_request: &Request| support::hello()).unwrap();
    providers(&setup, &parent, &child);
    set_reviewer_enabled(&setup, false);
    slow_idle(&setup);

    let parent_id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &parent_id,
        &["--prompt", "start with the reviewer off"],
    );
    running.wait_line("the initial turn ends", |line| {
        line["kind"] == "turn_completed"
    });

    // A running session keeps its resolved setting when config changes.
    set_reviewer_enabled(&setup, true);
    let client = running.connect(&setup);
    support::subscribe_direct(&client);
    client.send(
        r#"{"id":"c_spawn","command":"prompt","args":{"content":[{"type":"text","text":"spawn a delegate"}]}}"#,
    );
    let accepted = support::recv_answer(&client, "c_spawn", "the delegate prompt acknowledgement");
    assert_eq!(accepted["kind"], "command_accepted", "{accepted}");

    let mut child_id = String::new();
    running.wait_line("the delegate finishes", |line| {
        if line["kind"] == "delegate_started" {
            child_id = line["payload"]["delegate_session_id"]
                .as_str()
                .unwrap()
                .to_owned();
        }
        line["kind"] == "delegate_finished"
    });
    assert!(!child_id.is_empty(), "the parent started a delegate");
    let request = serde_json::from_slice::<Value>(&parent.requests()[0].body).unwrap();
    assert_reviewer_schema(&request, "delegate_spawn", Some(&["auto", "yolo"]));
    let child_lines = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(&child_id)
            .join("events.jsonl"),
    );
    assert!(
        child_lines
            .iter()
            .any(|line| line["kind"] == "reviewer_disabled"),
        "the child kept the parent's reviewer-off setting after global config changed"
    );

    close_now(&client);
    let (status, _, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
}

#[test]
fn a_delegate_escalation_is_a_block_the_parent_never_sees() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    // The delegate tries to spawn again, which its reviewer blocks: with
    // nobody to answer, the block denies the call and the delegate
    // carries on. The parent's own verdict answers "allow".
    let parent = ProviderServer::start_responding({
        let session_calls = Arc::new(AtomicUsize::new(0));
        let reviewer_calls = Arc::new(AtomicUsize::new(0));
        move |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["tools"]
                .as_array()
                .is_none_or(|tools| tools.is_empty())
            {
                return match reviewer_calls.fetch_add(1, Ordering::SeqCst) {
                    0 => text_reply("allow"),
                    1 => text_reply("check"),
                    _ => text_reply("block no further delegates"),
                };
            }
            if session_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return support::stream(&[spawn_call("fiber:pb/m")]);
            }
            support::hello()
        }
    })
    .unwrap();
    // The delegate's first reply spawns, which the block denies; its
    // second ends its turn, carrying on past the block.
    let child = ProviderServer::start([
        support::stream(&[spawn_call("fiber:pb/m")]),
        support::hello(),
    ])
    .unwrap();
    providers(&setup, &parent, &child);

    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert_escalation_stream(&lines, &ESC_PARENT_ORDERED_SEGMENTS.concat());
    assert_escalation_calls(&lines, &["stage_1"]);
    assert!(
        lines
            .iter()
            .all(|line| line["kind"] != "permission_requested"),
        "the parent log holds no approval"
    );
    let child_id = one(&lines, "delegate_started")["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child_lines = read_lines(&ask_sessions(&setup).join(&child_id).join("events.jsonl"));
    assert_escalation_stream(&child_lines, &ESC_CHILD_ORDERED_SEGMENTS.concat());
    assert_escalation_calls(&child_lines, &["stage_1", "stage_2", "stage_2"]);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line["kind"] == "usage_recorded")
            .count(),
        parent.requests().len() + child.requests().len(),
        "one root usage line per actual call, including each child copy"
    );
    let copies: Vec<_> = lines
        .iter()
        .filter(|line| {
            line["kind"] == "usage_recorded" && !line["payload"]["origin_session_id"].is_null()
        })
        .collect();
    assert_eq!(copies.len(), 5, "one copy per child call");
    let started = lines
        .iter()
        .position(|line| line["kind"] == "delegate_started")
        .unwrap();
    let ended = lines
        .iter()
        .position(|line| line["kind"] == "job_completed")
        .unwrap();
    let child_usage: Vec<_> = child_lines
        .iter()
        .filter(|line| line["kind"] == "usage_recorded")
        .collect();
    for (copy, original) in copies.iter().zip(&child_usage) {
        assert_eq!(copy["payload"]["origin_session_id"], child_id);
        for field in ["generation_id", "model", "tokens", "cost", "reviewer"] {
            assert_eq!(
                copy["payload"][field], original["payload"][field],
                "copied {field}"
            );
        }
        let at = lines
            .iter()
            .position(|line| std::ptr::eq(line, *copy))
            .unwrap();
        assert!(
            started < at && at < ended,
            "copy stays within the delegate run"
        );
    }
    assert!(
        child_lines
            .iter()
            .all(|line| line["kind"] != "permission_requested"),
        "the delegate log holds no approval"
    );
    // The block denied the call under the reviewer, and the delegate's
    // turn still completed: the escalation was a block, and it carried on.
    let resolved = one(&child_lines, "permission_resolved");
    assert_eq!(resolved["decision"], "deny");
    assert_eq!(resolved["decided_by"], "reviewer");
    let denied = completed_for(&child_lines, "delegate_spawn");
    assert_eq!(denied["payload"]["status"], "denied");
    assert_eq!(denied["payload"]["reason"], "reviewer");
    assert_eq!(one(&child_lines, "turn_completed")["outcome"], "completed");
    let done = one(&lines, "job_completed");
    assert_eq!(done["status"], "completed");
}

/// An `openai-completions` chunk calling `name` with `arguments`.
fn ccall(name: &str, arguments: &Value) -> Value {
    json!({"id": "resp_1", "object": "chat.completion.chunk", "choices": [{
        "index": 0,
        "delta": {"role": "assistant", "tool_calls": [{
            "id": "call_1", "type": "function",
            "function": {"name": name, "arguments": arguments.to_string()}}]},
        "finish_reason": "tool_calls"}]})
}

/// An `openai-completions` chunk answering `text`.
fn ctext(text: &str) -> Value {
    json!({"id": "resp_1", "object": "chat.completion.chunk", "choices": [{
        "index": 0, "delta": {"role": "assistant", "content": text},
        "finish_reason": "stop"}]})
}

/// An `openai-completions` usage chunk reporting `cost`: the vendor's own
/// figure for the reply.
fn cusage(cost: f64) -> Value {
    json!({"id": "resp_1", "choices": [], "usage": {"prompt_tokens": 15,
        "completion_tokens": 9, "total_tokens": 24, "cost": cost,
        "prompt_tokens_details": {"cached_tokens": 14}}})
}

/// An `openai-completions` stream of `chunks`, then done.
fn cstream(chunks: &[Value]) -> Response {
    let mut body: String = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect();
    body.push_str("data: [DONE]\n\n");
    Response::stream(body)
}

#[test]
fn a_turn_that_hits_the_budget_stops_its_running_delegate() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    // The first reply's own figure costs nothing, so the reviewer still
    // sends and allows; the read's reply costs past the budget, so the send
    // after its result ends the turn. The read is reads-only, so no second
    // verdict is asked.
    fs::write(setup.workspace().join("note.txt"), "the note\n").unwrap();
    let parent = ProviderServer::start([
        cstream(&[
            ccall(
                "delegate_spawn",
                &json!({"description": "scan", "prompt": "say hello", "model": "fiber:pb/m"}),
            ),
            cusage(0.0),
        ]),
        cstream(&[ctext("allow"), cusage(0.0)]),
        cstream(&[ccall("read", &json!({"path": "note.txt"})), cusage(100.0)]),
        // The delegate's end wakes one more turn, unless the close below
        // lands first; an unused reply is harmless.
        cstream(&[ctext("done"), cusage(0.0)]),
    ])
    .unwrap();
    let child = ProviderServer::start([stall()]).unwrap();
    providers_url(&setup, &parent.url(), &child.url(), "openai-completions");
    standing_allow(&setup);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "budget": {"usd": 1.0}, "session": {"idle_exit_ms": 3600000}}),
    );

    // Held until the child stalls: the budget then ends the turn on a
    // running delegate, whatever the scheduling.
    parent.hold();
    let id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &id,
        &["--model", "pa/m", "--prompt", "scan the tree"],
    );
    assert!(
        parent.await_requests(1, setup.deadline),
        "the spawn call was requested"
    );
    parent.release_one();
    assert!(
        parent.await_requests(2, setup.deadline),
        "the verdict was requested"
    );
    parent.release_one();
    assert!(
        parent.await_requests(3, setup.deadline),
        "the read was requested"
    );
    assert!(
        child.await_requests(1, setup.deadline),
        "the child stalled its model call"
    );
    parent.release();
    // The turn spent past the budget on its second reply, and ends failed.
    // The first turn is the budget end; the delegate's end may wake one
    // more while the session serves, so later turns are not pinned.
    let first = running.wait_line("the budget end", |line| line["kind"] == "turn_completed");
    let completed = first.last().unwrap();
    assert_eq!(completed["payload"]["outcome"], "failed");
    assert_eq!(completed["payload"]["error"]["code"], "budget_exceeded");
    // The delegate was running when the turn ended: with the session still
    // serving and no close sent, its finish and cancelled end follow.
    let second = running.wait_line("the delegate end", |line| line["kind"] == "job_completed");
    // The delegate started before the budget end, so it is in the first
    // batch; its finish arrives with the end.
    let delegate = one(&first, "delegate_started");
    let job_id = delegate["job_id"].as_str().unwrap();
    let child_id = delegate["delegate_session_id"].as_str().unwrap();
    let finished = one(&second, "delegate_finished");
    assert_eq!(finished["job_id"], job_id);
    let done = one(&second, "job_completed");
    assert_eq!(done["job_id"], job_id);
    assert_eq!(done["status"], "cancelled");
    // The budget end stops the delegate as a stop does: its end is in the
    // log, so the child's exit line is already written when it is read.
    let exited = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(child_id)
            .join("events.jsonl"),
    )
    .last()
    .unwrap()
    .clone();
    assert_eq!(exited["kind"], "fiber_exited");
    assert_eq!(exited["payload"]["exit_code"], 143);
    let client = running.connect(&setup);
    support::subscribe_direct(&client);
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (status, _, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
}

/// An `openai-completions` chunk answering `text` with generation `id`.
fn ctext_id(id: &str, text: &str) -> Value {
    json!({"id": id, "object": "chat.completion.chunk", "choices": [{
        "index": 0, "delta": {"role": "assistant", "content": text},
        "finish_reason": "stop"}]})
}

/// An `openai-completions` usage chunk with generation `id` reporting
/// `cost`: distinct ids keep delegate generations from colliding with the
/// parent's own (`docs/delegates.md`, "Streams" counts one line per id).
fn cusage_id(id: &str, cost: f64) -> Value {
    json!({"id": id, "choices": [], "usage": {"prompt_tokens": 15,
        "completion_tokens": 9, "total_tokens": 24, "cost": cost,
        "prompt_tokens_details": {"cached_tokens": 14}}})
}

/// An `openai-completions` chunk calling `name` with generation `id`.
fn ccall_id(id: &str, name: &str, arguments: &Value) -> Value {
    json!({"id": id, "object": "chat.completion.chunk", "choices": [{
        "index": 0,
        "delta": {"role": "assistant", "tool_calls": [{
            "id": "call_1", "type": "function",
            "function": {"name": name, "arguments": arguments.to_string()}}]},
        "finish_reason": "tool_calls"}]})
}

/// The budget copy and every ending in a stopped stream, between raw
/// identity-selected anchors. Other calls keep their own field checks.
fn assert_tree_stop(lines: &[Value], lo: usize, hi: usize, expected: &[&str]) {
    let turn = lines[lo..hi]
        .iter()
        .find(|line| line["kind"] == "turn_started")
        .unwrap()["turn_id"]
        .clone();
    let mut window = vec![lines[lo].clone()];
    window.extend(
        lines[lo + 1..hi]
            .iter()
            .filter(|line| match line["kind"].as_str().unwrap() {
                "usage_recorded" => line["payload"]["generation_id"] == "g_cost",
                "delegate_finished" | "job_completed" => true,
                "turn_completed" => line["turn_id"] == turn,
                _ => false,
            })
            .cloned(),
    );
    window.push(lines[hi].clone());
    // `docs/delegates.md`, "Streams"/"Events": one copied usage and one
    // finish/completion per run. The spend's arrival holds no promised
    // order against the turn end; the finish keeps its cited order below
    // (`docs/events.md`, "Jobs"). The window is a turn-scoped slice, so
    // the relation runs over the whole log, where the pair's run is
    // complete.
    support::assert_set_between(&window, 0, window.len() - 1, expected);
    if expected.contains(&"delegate_finished") {
        let job = window
            .iter()
            .find(|line| line["kind"] == "delegate_finished")
            .and_then(|line| line.get("payload"))
            .and_then(|payload| payload.get("job_id"))
            .and_then(Value::as_str)
            .expect("the window holds the delegate finish");
        support::assert_promised_order(
            lines,
            job,
            ("delegate_finished", "job_completed"),
            support::Relation::JustBefore,
            DELEGATE_END_DOC,
        );
    }
}

#[test]
fn tree_stop_does_not_order_the_turn_end_against_job_fanout() {
    let expected = [
        "usage_recorded",
        "turn_completed",
        "delegate_finished",
        "job_completed",
    ];
    for members in [
        expected,
        [
            "usage_recorded",
            "delegate_finished",
            "job_completed",
            "turn_completed",
        ],
    ] {
        // One complete delegate run around the turn: the spend and the
        // turn end float, while the cited finish relation is pinned.
        let mut kinds = vec!["job_started", "delegate_started", "turn_started"];
        kinds.extend(members);
        kinds.push("fiber_exited");
        let mut lines = support::expected(&kinds);
        for line in &mut lines {
            if [
                "job_started",
                "delegate_started",
                "delegate_finished",
                "job_completed",
            ]
            .contains(&line["kind"].as_str().unwrap())
            {
                line["payload"]["job_id"] = json!("j_tree");
            }
        }
        lines[3]["payload"] = json!({"generation_id": "g_cost", "origin_session_id": "s_grandchild", "job_id": "j_tree"});
        lines[2]["turn_id"] = json!("t_budget");
        for line in lines
            .iter_mut()
            .filter(|line| line["kind"] == "turn_completed")
        {
            line["turn_id"] = json!("t_budget");
        }
        assert_tree_stop(&lines, 2, 7, &expected);
        let mut extra_turn = lines.clone();
        extra_turn.insert(7, json!({"kind": "turn_completed", "turn_id": "t_notice"}));
        assert_tree_stop(&extra_turn, 2, 8, &expected);
        // A line between the finish and its completion breaks the cited
        // relation, while the window and the set still pass.
        let mut gapped = lines.clone();
        let finish = gapped
            .iter()
            .position(|line| line["kind"] == "delegate_finished")
            .unwrap();
        gapped.insert(
            finish + 1,
            json!({"kind": "usage_recorded", "payload": {"job_id": "j_tree"}}),
        );
        assert!(std::panic::catch_unwind(|| assert_tree_stop(&gapped, 2, 8, &expected)).is_err());
        for missing in 3..=6 {
            let mut broken = lines.clone();
            broken.remove(missing);
            assert!(
                std::panic::catch_unwind(|| assert_tree_stop(&broken, 2, 6, &expected)).is_err()
            );
            let mut duplicate = lines.clone();
            duplicate.insert(missing, lines[missing].clone());
            assert!(
                std::panic::catch_unwind(|| assert_tree_stop(&duplicate, 2, 8, &expected)).is_err()
            );
        }
    }
}

#[test]
fn a_delegate_spend_tripping_the_budget_stops_the_whole_tree() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    // The root spawns the child, then parks in `jobs wait`; after the wait
    // a read forces the next model request, which the trip's spend refuses.
    // The child spawns the grandchild, then parks in `jobs wait` the same
    // way; the grandchild's costly reply bubbles up through both logs.
    fs::write(setup.workspace().join("note.txt"), "the note\n").unwrap();
    // The wait and the read name the job the receipt minted, which no
    // script can know: each server counts its session's requests, answering
    // reviewer requests (which carry no tools) with an allow.
    let parent = ProviderServer::start_responding({
        let stage = std::sync::atomic::AtomicUsize::new(0);
        move |request: &Request| {
            let text = String::from_utf8_lossy(&request.body);
            // Session requests declare tools; reviewer requests carry the
            // call in history but declare none.
            if !text.contains(r#""tools":[{"#) {
                return cstream(&[ctext_id("r_allow", "allow"), cusage_id("r_allow", 0.0)]);
            }
            match stage.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => cstream(&[
                    ccall_id(
                        "r_spawn",
                        "delegate_spawn",
                        &json!({"description": "scan", "prompt": "scan shallow", "model": "fiber:pb/m"}),
                    ),
                    cusage_id("r_spawn", 0.0),
                ]),
                1 => cstream(&[
                    ccall_id(
                        "r_wait",
                        "jobs",
                        &json!({"action": "wait", "job_id": job_id(&text), "timeout_ms": 30000}),
                    ),
                    cusage_id("r_wait", 0.0),
                ]),
                _ => cstream(&[
                    ccall_id("r_read", "read", &json!({"path": "note.txt"})),
                    cusage_id("r_read", 0.0),
                ]),
            }
        }
    })
    .unwrap();
    // The wait names the job the receipt minted, which no script can know:
    // the server rebuilds the wait call from the receipt it sees. Held
    // until the root parks in the wait: the grandchild's reply then lands
    // while both ancestors wait, whatever the scheduling.
    let nested_trace: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let nested_sink: Arc<Mutex<Option<Arc<Mutex<String>>>>> = Arc::new(Mutex::new(None));
    let child = ProviderServer::start_responding({
        let stage = std::sync::atomic::AtomicUsize::new(0);
        let nested_trace = Arc::clone(&nested_trace);
        let nested_sink = Arc::clone(&nested_sink);
        move |request: &Request| {
            let text = String::from_utf8_lossy(&request.body);
            // Session requests declare tools; reviewer requests carry the
            // call in history but declare none.
            let session = text.contains(r#""tools":[{"#);
            let started = text.contains("Started delegate");
            let deep = text.contains("scan deep");
            // The route records which branch answers each request; the
            // answers below are unchanged.
            let route = |before: usize, after: usize, branch: &str| {
                record_nested_route(
                    &nested_trace,
                    &nested_sink,
                    format!(
                        "session={} started={} deep={} stage={before}->{after} branch={branch}",
                        u8::from(session),
                        u8::from(started),
                        u8::from(deep),
                    ),
                );
            };
            if !session {
                let at = stage.load(std::sync::atomic::Ordering::SeqCst);
                route(at, at, "c_allow");
                return cstream(&[ctext_id("c_allow", "allow"), cusage_id("c_allow", 0.0)]);
            }
            // The receipt names the delegate the wait then names; it
            // carries the spawn call too, so it comes before the prompt.
            if started {
                let before = stage.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let branch = if before == 0 { "c_wait" } else { "c_done" };
                route(before, before + 1, branch);
                return match before {
                    0 => cstream(&[
                        ccall_id(
                            "c_wait",
                            "jobs",
                            &json!({"action": "wait", "job_id": job_id(&text), "timeout_ms": 30000}),
                        ),
                        cusage_id("c_wait", 0.0),
                    ]),
                    _ => cstream(&[ctext_id("c_done", "done"), cusage_id("c_done", 0.0)]),
                };
            }
            let at = stage.load(std::sync::atomic::Ordering::SeqCst);
            route(at, at, "c_spawn");
            cstream(&[
                ccall_id(
                    "c_spawn",
                    "delegate_spawn",
                    &json!({"description": "scan", "prompt": "scan deep", "model": "fiber:pc/m"}),
                ),
                cusage_id("c_spawn", 0.0),
            ])
        }
    })
    .unwrap();
    let grandchild = ProviderServer::start_responding(|_request: &Request| {
        cstream(&[
            ctext_id("g_cost", "deep scan done"),
            cusage_id("g_cost", 100.0),
        ])
    })
    .unwrap();
    grandchild.hold();
    providers_url(&setup, &parent.url(), &child.url(), "openai-completions");
    install_url(
        &setup,
        "pc",
        &grandchild.url(),
        "openai-completions",
        &json!({}),
        None,
    );
    standing_allow(&setup);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "budget": {"usd": 1.0}, "session": {"idle_exit_ms": 3600000}}),
    );

    // Held until the root parks in the wait: the grandchild's reply then
    // lands while both ancestors wait, whatever the scheduling.
    child.hold();
    let id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &id,
        &["--model", "pa/m", "--prompt", "scan the tree"],
    );
    // Link the responder's route trace to the session's stderr snapshot:
    // routes recorded from here append to the dump the waits read. Routes
    // recorded before the link stay in the trace, so replay them once.
    *nested_sink.lock().unwrap() = Some(Arc::clone(&running.stderr_snapshot));
    for entry in nested_trace.lock().unwrap().iter() {
        let mut snapshot = running.stderr_snapshot.lock().unwrap();
        append_nested_route_to_snapshot(&mut snapshot, entry, false);
    }
    let mut parked = running.wait_line("the root parked in jobs wait", |line| {
        line["kind"] == "tool_call_requested" && line["payload"]["name"] == "jobs"
    });
    // The spawn ran first, then the wait the root now parks in.
    assert_eq!(parked.last().unwrap()["payload"]["name"], "jobs");
    assert!(
        parked
            .iter()
            .any(|line| line["kind"] == "tool_call_requested"
                && line["payload"]["name"] == "delegate_spawn"),
        "the spawn ran before the wait"
    );
    let wait_action = parked.last().unwrap()["action_id"].clone();
    parked.extend(running.wait_line("the root jobs wait starts", |line| {
        line["kind"] == "tool_call_started" && line["action_id"] == wait_action
    }));
    assert!(
        child.await_requests(1, setup.deadline),
        "the child model call is held"
    );
    let live_child = one(&parked, "delegate_started")["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut child_socket =
        support::Socket::connect(setup.deadline, &setup.session_socket(&live_child));
    let child_sub = support::subscribe_direct(&child_socket);
    child.release_one();
    assert!(
        child.await_requests(2, setup.deadline),
        "the child's spawn review is held"
    );
    child.release_one();
    let mut observed_child = support::until(&child_socket, "the grandchild starts", |line| {
        line["kind"] == "delegate_started"
    });
    let live_grandchild = observed_child.last().unwrap()["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The failure dump shows compact summaries, not whole lines: the full
    // session_status bodies would push the live trace and log tail past the
    // output cap. The wait still reads every line through one started wait
    // and returns them all on success.
    let child_diag_dir = sessions_in(&setup.home(), &setup.workspace()).join(&live_child);
    child_socket.set_diag(support::Diag::new(
        Arc::clone(&running.stderr_snapshot),
        child_diag_dir.clone(),
    ));
    let child_close_diag = support::Diag::new(Arc::clone(&running.stderr_snapshot), child_diag_dir);
    let child_wait_what = "the child jobs wait is requested";
    let child_drain = child_socket.start_wait();
    let mut child_wait: Vec<Value> = Vec::new();
    let mut child_wait_summaries: Vec<String> = Vec::new();
    let child_wait_action = loop {
        let got: Vec<Value> = child_wait_summaries
            .iter()
            .map(|summary| json!(summary))
            .collect();
        match child_socket.next_through(&child_drain, child_wait_what, &got) {
            Some(line) => {
                let done =
                    line["kind"] == "tool_call_requested" && line["payload"]["name"] == "jobs";
                push_child_wait_summary(&mut child_wait_summaries, &line);
                child_wait.push(line);
                if done {
                    break child_wait.last().unwrap()["action_id"].clone();
                }
            }
            None => panic!("{}", child_close_diag.report_closed(child_wait_what, &got)),
        }
    };
    observed_child.extend(child_wait);
    observed_child.extend(support::until(
        &child_socket,
        "the child jobs wait starts",
        |line| line["kind"] == "tool_call_started" && line["action_id"] == child_wait_action,
    ));
    assert!(
        grandchild.await_requests(1, setup.deadline),
        "the costly grandchild call is held"
    );
    let grandchild_socket =
        support::Socket::connect(setup.deadline, &setup.session_socket(&live_grandchild));
    let grandchild_sub = support::subscribe_direct(&grandchild_socket);
    // Drain while the tree stops: otherwise the grandchild's socket writer
    // can spend its bounded close grace behind this unread full stream.
    let (grandchild_exit_tx, grandchild_exit_rx) = mpsc::channel();
    thread::spawn(move || {
        let lines = support::until_after(
            &grandchild_socket,
            &grandchild_sub,
            "the stopped grandchild exits",
            |line| line["kind"] == "fiber_exited",
        );
        grandchild_exit_tx.send(lines).unwrap();
    });
    // Pump the child's socket through the stop, as with the grandchild
    // above: a client that stops reading is cut (`docs/invocation.md`,
    // "What the hub speaks").
    let (child_exit_tx, child_exit_rx) = mpsc::channel();
    thread::spawn(move || {
        let lines = support::until_after(
            &child_socket,
            &child_sub,
            "the stopped child exits",
            |line| line["kind"] == "fiber_exited",
        );
        child_exit_tx.send(lines).unwrap();
    });
    grandchild.release_one();
    // The crossing copy trips the budget while the root waits: the wait
    // ends, the next request is refused, and the turn ends failed.
    let first = running.wait_line("the budget end", |line| {
        line["kind"] == "turn_completed" && line["payload"]["outcome"] == "failed"
    });
    let completed = first.last().unwrap();
    assert_eq!(completed["payload"]["error"]["code"], "budget_exceeded");
    // The grandchild's spend lands in the root log once, naming the
    // grandchild: one line per generation id (`docs/delegates.md`, "Streams",
    // "Streams"). The spawn lines arrived before the wait the root parked
    // in.
    let before: Vec<Value> = parked.into_iter().chain(first.iter().cloned()).collect();
    let copies: Vec<Value> = before
        .iter()
        .filter(|line| {
            line["kind"] == "usage_recorded" && line["payload"]["generation_id"] == "g_cost"
        })
        .cloned()
        .collect();
    assert_eq!(copies.len(), 1, "the copy arrives once: {copies:?}");
    assert_eq!(copies[0]["payload"]["cost"], 100.0);
    let root_started = one(&before, "delegate_started");
    let child_id = root_started["delegate_session_id"].as_str().unwrap();
    let stopped_child = setup
        .deadline
        .recv_or_fail(&child_exit_rx, "the stopped child exits");
    observed_child.extend(stopped_child);
    let observed_grandchild = setup
        .deadline
        .recv_or_fail(&grandchild_exit_rx, "the stopped grandchild exits");
    assert_eq!(observed_child.last().unwrap()["payload"]["exit_code"], 143);
    assert_eq!(observed_grandchild.last().unwrap()["kind"], "fiber_exited");
    let child_lines = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(child_id)
            .join("events.jsonl"),
    );
    let child_started = one(&child_lines, "delegate_started");
    let grandchild_id = child_started["delegate_session_id"].as_str().unwrap();
    assert_eq!(copies[0]["payload"]["origin_session_id"], grandchild_id);
    // The child's own copy names the grandchild too: the relay preserves
    // the originator (`docs/delegates.md`, "Streams", "Streams": the copy keeps
    // one line per generation_id at each level).
    let relayed: Vec<Value> = child_lines
        .iter()
        .filter(|line| {
            line["kind"] == "usage_recorded" && line["payload"]["generation_id"] == "g_cost"
        })
        .cloned()
        .collect();
    assert_eq!(relayed.len(), 1);
    assert_eq!(relayed[0]["payload"]["origin_session_id"], grandchild_id);
    // The child ends cancelled by the trip, exactly once
    // (`docs/delegates.md`, "Identity and resume", "Identity and resume": one job_completed per
    // run); the grandchild completed on its own before the stop reached it.
    let mut batch: Vec<Value> = first
        .iter()
        .filter(|line| line["kind"] == "job_completed")
        .cloned()
        .collect();
    while batch.is_empty() {
        let more = running.wait_line("the delegate end", |line| line["kind"] == "job_completed");
        batch.extend(
            more.into_iter()
                .filter(|line| line["kind"] == "job_completed"),
        );
    }
    assert_eq!(batch.len(), 1, "the child ends once: {batch:?}");
    assert_eq!(batch[0]["payload"]["status"], "cancelled");
    let child_exited = child_lines.last().unwrap().clone();
    assert_eq!(child_exited["kind"], "fiber_exited");
    assert_eq!(child_exited["payload"]["exit_code"], 143);
    let grandchild_lines = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(grandchild_id)
            .join("events.jsonl"),
    );
    let grandchild_exited = grandchild_lines.last().unwrap().clone();
    assert_eq!(grandchild_exited["kind"], "fiber_exited");
    let child_start = child_lines
        .iter()
        .position(|line| line["kind"] == "fiber_started")
        .unwrap();
    assert_tree_stop(
        &child_lines,
        child_start,
        child_lines.len() - 1,
        &[
            "usage_recorded",
            "turn_completed",
            "delegate_finished",
            "job_completed",
        ],
    );
    let grandchild_start = grandchild_lines
        .iter()
        .position(|line| line["kind"] == "fiber_started")
        .unwrap();
    assert_tree_stop(
        &grandchild_lines,
        grandchild_start,
        grandchild_lines.len() - 1,
        &["usage_recorded", "turn_completed"],
    );
    // The grandchild's normal exit after its reply races the stop: it
    // either finished first or was killed with the tree. Either way it
    // is done, and the stalled child above proves the stop itself.
    assert!(
        grandchild_exited["payload"]["exit_code"] == 0
            || grandchild_exited["payload"]["exit_code"] == 143,
        "unexpected grandchild exit: {grandchild_exited:?}"
    );
    // A late spawn past the trip never runs: the next turn still fails on
    // the budget before any model call is sent, so no delegate starts.
    let client = running.connect(&setup);
    support::subscribe_direct(&client);
    client.send(r#"{"id":"c_late","command":"steer","args":{"content":[{"type":"text","text":"spawn another"}]}}"#);
    let mut late = running.wait_line("the steer starts the late turn", |line| {
        line["kind"] == "turn_started"
            && line["payload"]["input"]
                .as_array()
                .is_some_and(|input| input.iter().any(|item| item["command_id"] == "c_late"))
    });
    let late_turn = late.last().unwrap()["turn_id"].clone();
    late.extend(running.wait_line("the late turn fails", |line| {
        line["kind"] == "turn_completed" && line["turn_id"] == late_turn
    }));
    let late_completed = late.last().unwrap();
    assert_eq!(late_completed["payload"]["outcome"], "failed");
    assert_eq!(
        late_completed["payload"]["error"]["code"],
        "budget_exceeded"
    );
    let root_log = read_lines(&support::session_dir(&setup, &id).join("events.jsonl"));
    let root_start = root_log
        .iter()
        .position(|line| line["kind"] == "turn_started")
        .unwrap();
    let late_start = root_log
        .iter()
        .rposition(|line| line["kind"] == "turn_started")
        .unwrap();
    assert_tree_stop(
        &root_log,
        root_start,
        late_start,
        &[
            "usage_recorded",
            "turn_completed",
            "delegate_finished",
            "job_completed",
        ],
    );
    let started: Vec<Value> = root_log
        .iter()
        .filter(|line| line["kind"] == "delegate_started")
        .cloned()
        .collect();
    assert_eq!(started.len(), 1, "no late delegate starts: {started:?}");
    let ends: Vec<Value> = root_log
        .iter()
        .filter(|line| line["kind"] == "job_completed")
        .cloned()
        .collect();
    assert_eq!(ends.len(), 1, "one end per job: {ends:?}");
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (status, _, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
}

#[test]
fn a_delegate_whose_call_fails_without_a_claimed_trip_keeps_its_own_exit_code() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    // The root spawns one child and parks in `jobs wait`; the child's
    // only model call fails fast. No budget is configured anywhere, so
    // no trip can claim and no tree stop is coming: the child's failed
    // turn must drain with its own code, not the tree-stop code.
    let parent = ProviderServer::start_responding({
        let stage = std::sync::atomic::AtomicUsize::new(0);
        move |request: &Request| {
            let text = String::from_utf8_lossy(&request.body);
            if !text.contains(r#""tools":[{"#) {
                return cstream(&[ctext_id("r_allow", "allow"), cusage_id("r_allow", 0.0)]);
            }
            match stage.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => cstream(&[
                    ccall_id(
                        "r_spawn",
                        "delegate_spawn",
                        &json!({"description": "scan", "prompt": "scan shallow", "model": "fiber:pb/m"}),
                    ),
                    cusage_id("r_spawn", 0.0),
                ]),
                1 => cstream(&[
                    ccall_id(
                        "r_wait",
                        "jobs",
                        &json!({"action": "wait", "job_id": job_id(&text), "timeout_ms": 30000}),
                    ),
                    cusage_id("r_wait", 0.0),
                ]),
                _ => cstream(&[ctext_id("r_done", "done"), cusage_id("r_done", 0.0)]),
            }
        }
    })
    .unwrap();
    // Every model call fails at once: the veto header rules out retries,
    // so the turn fails on the first attempt.
    let child = ProviderServer::start_responding(|request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""tools":[{"#) {
            return cstream(&[ctext_id("c_allow", "allow"), cusage_id("c_allow", 0.0)]);
        }
        Response::status(500, "boom").header("x-should-retry", "false")
    })
    .unwrap();
    install_url(
        &setup,
        "pa",
        &parent.url(),
        "openai-completions",
        &json!({}),
        None,
    );
    install_url(
        &setup,
        "pb",
        &child.url(),
        "openai-completions",
        &json!({}),
        None,
    );
    standing_allow(&setup);
    slow_idle(&setup);
    let id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &id,
        &["--model", "pa/m", "--prompt", "scan the tree"],
    );
    let parked = running.wait_line("the root parked in jobs wait", |line| {
        line["kind"] == "tool_call_requested" && line["payload"]["name"] == "jobs"
    });
    assert!(
        parked
            .iter()
            .any(|line| line["kind"] == "tool_call_requested"
                && line["payload"]["name"] == "delegate_spawn"),
        "the spawn ran before the wait"
    );
    // The child's end: failed on its call, not cancelled by any stop.
    let mut batch: Vec<Value> = Vec::new();
    while batch.is_empty() {
        let more = running.wait_line("the delegate end", |line| line["kind"] == "job_completed");
        batch.extend(
            more.into_iter()
                .filter(|line| line["kind"] == "job_completed"),
        );
    }
    assert_eq!(batch.len(), 1, "the child ends once: {batch:?}");
    assert_eq!(batch[0]["payload"]["status"], "failed");
    let root_started = one(&parked, "delegate_started");
    let child_id = root_started["delegate_session_id"].as_str().unwrap();
    let child_lines = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(child_id)
            .join("events.jsonl"),
    );
    // The failed turn keeps its own code: an error is recorded (a stop
    // would leave none) and the exit is 1, not the tree-stop 143.
    let child_exited = child_lines.last().unwrap().clone();
    assert_eq!(child_exited["kind"], "fiber_exited");
    assert_eq!(child_exited["payload"]["exit_code"], 1);
    assert!(
        child_exited["payload"]["error"]["code"].is_string(),
        "the failure names its code: {child_exited:?}"
    );
    let client = running.connect(&setup);
    support::subscribe_direct(&client);
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (status, _, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
}

/// Declares the MCP server `db` in the repository file of `workspace`: a
/// server nobody approved.
fn declare_db(workspace: &Path, extra: &Value) {
    let mut entry = json!({"command": "/bin/echo"});
    for (key, value) in extra.as_object().unwrap() {
        entry[key] = value.clone();
    }
    support::write_json(
        &workspace.join(".fiber/config.json"),
        &json!({"mcp": {"servers": {"db": entry}}}),
    );
}

#[test]
fn a_delegate_skips_repository_code_nobody_approved() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        support::hello(),
        support::hello(),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([support::hello(), support::hello()]).unwrap();
    child.hold();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);
    // The workspace declares a server nobody approved: `fiber ask` runs
    // with the test root as its workspace.
    declare_db(setup.root.path(), &json!({}));

    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    assert!(
        parent.await_requests(4, setup.deadline),
        "the parent's ending-notice turn was requested"
    );
    child.release();
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    let done = one(&lines, "job_completed");
    assert_eq!(done["status"], "completed");
    // The delegate raised no offer and never loaded the server: its
    // preamble declares no tool of `db`.
    let delegate = one(&lines, "delegate_started");
    let child_id = delegate["delegate_session_id"].as_str().unwrap();
    let child_lines = read_lines(&ask_sessions(&setup).join(child_id).join("events.jsonl"));
    assert!(
        child_lines
            .iter()
            .all(|line| line["kind"] != "repository_code_offered"),
        "an offer was raised"
    );
    let preamble = one(&child_lines, "preamble_built");
    let tools: Vec<_> = preamble["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(
        tools.iter().all(|name| !name.starts_with("mcp__db__")),
        "the unapproved server loaded: {tools:?}"
    );
    // The skip itself is ephemeral, as every notice is: it goes to the
    // delegate's stdout, which its parent drains. The same delegate mode
    // run directly shows it.
    let direct = ::support::mint("s_");
    let job = format!("j_{}", "0".repeat(16));
    let parent_id = lines[0]["session_id"].as_str().unwrap();
    // stdin held open: it is the delegate's lifeline.
    let (direct_running, direct_stdin) = Running::spawn_stdin(
        &setup,
        &[
            "session",
            "--id",
            &direct,
            "--workspace",
            setup.root.path().to_str().unwrap(),
            "--model",
            "pb/m",
            "--prompt",
            "hi",
            "--parent",
            parent_id,
            "--delegate-id",
            &job,
        ],
        Stdio::piped(),
    );
    // Its run ended on its own: one turn and out, with no idle wait. The
    // exit line is decided before stdin drops.
    let mut direct_running = direct_running;
    direct_running.wait_line("the direct run's exit", |line| {
        line["kind"] == "fiber_exited"
    });
    drop(direct_stdin);
    let (direct_status, direct_lines, direct_stderr) = direct_running.wait();
    // Its run ended on its own: one turn and out, with no idle wait.
    assert_eq!(direct_status.code(), Some(0), "stderr: {direct_stderr}");
    let direct_all: Vec<&Value> = direct_lines.iter().collect();
    let skipped = direct_all
        .iter()
        .find(|line| {
            line["kind"] == "notice" && line["payload"]["code"] == "repository_code_skipped"
        })
        .unwrap();
    assert!(
        skipped["payload"]["message"]
            .as_str()
            .unwrap()
            .contains("`db`"),
        "{skipped}"
    );
    assert!(
        direct_all
            .iter()
            .all(|line| line["kind"] != "repository_code_offered"),
        "an offer was raised"
    );
}

#[test]
fn a_delegate_fails_on_a_required_server_nobody_approved() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        support::hello(),
        support::hello(),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    // Held while the repository file is written: the parent started
    // without it, and the child starts with it required.
    parent.hold();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);

    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    assert!(
        parent.await_requests(1, setup.deadline),
        "the spawn call was requested"
    );
    parent.release_one();
    assert!(
        parent.await_requests(2, setup.deadline),
        "the verdict was requested"
    );
    declare_db(setup.root.path(), &json!({"required": true}));
    parent.release();
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    // The child failed before any session line: the job ends failed with
    // the server's error, and its finish carries no text.
    let done = one(&lines, "job_completed");
    assert_eq!(done["status"], "failed");
    assert_eq!(done["error"]["code"], "mcp_server_unapproved");
    let finished = one(&lines, "delegate_finished");
    assert_eq!(finished["text"], "");
}

#[test]
fn a_delegate_spawn_with_an_unknown_model_fails_and_starts_nothing() {
    let setup = support::Setup::without_provider();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call("fiber:fake/none")]),
        text_reply("allow"),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    // A configured role: the refusal lists it with the references.
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000},
            "roles": {"deep": "fiber:pb/m"}}),
    );
    standing_allow(&setup);
    // `slow_idle` would overwrite the roles above, so its long idle is
    // inlined in the config written here: an exit proves the run ended
    // on its own.

    let output = support::run_to_exit(
        setup.deadline,
        "fiber ask",
        setup.fiber(&["ask", "scan the tree"]),
    );
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8(output.stderr).unwrap()
    );

    let failed = completed_for(&lines, "delegate_spawn");
    let error = failed["payload"]["error"].as_object().unwrap();
    assert_eq!(error["code"], "invalid_arguments");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("Unknown delegate model \"fiber:fake/none\"."),
        "{message}"
    );
    // The refusal lists the roles line, the closest references and the
    // pointer, never the whole catalogue: `fiber:pa/m` is 7 edits away,
    // `fiber:pb/m` 8.
    assert_eq!(
        message,
        "Unknown delegate model \"fiber:fake/none\".\n\
         Roles: deep\n\
         Closest references: fiber:pa/m, fiber:pb/m\n\
         Call delegate_models for every reference."
    );
    assert!(!message.contains("deep: fiber:pb/m"), "{message}");
    assert!(!message.contains("References:"), "{message}");
    // No child started: no delegate line, and the parent's is the only
    // session directory.
    assert!(
        lines.iter().all(|line| line["kind"] != "delegate_started"),
        "a delegate started"
    );
    let entries: Vec<_> = std::fs::read_dir(ask_sessions(&setup))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(entries.len(), 1);
    assert!(child.requests().is_empty());
}

/// A `delegate_spawn` call without `model`: the schema leaves it optional
/// and untyped, so it reaches the tool's own check.
fn spawn_call_without_model() -> Value {
    function_call(
        "call_no_model",
        "delegate_spawn",
        &json!({"description": "scan", "prompt": "say hello"}),
    )
}

/// A `delegate_spawn` call with a non-string `model`.
fn spawn_call_with_model_value(model: &Value) -> Value {
    let mut arguments = json!({"description": "scan", "prompt": "say hello"});
    arguments["model"] = model.clone();
    function_call("call_bad_model", "delegate_spawn", &arguments)
}

/// The refused spawn's parent durable kinds, in order, pinned from a real
/// run: two refused `delegate_spawn` calls, each reviewed and failed.
const REFUSED_MODEL_START: &[&str] = &[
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
const REFUSED_MODEL_FIRST_CALL: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
];
const REFUSED_MODEL_SECOND_CALL: &[&str] = &[
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const REFUSED_MODEL_EXIT: &[&str] = &["fiber_exited"];
const REFUSED_MODEL_DURABLE_SEGMENTS: &[&[&str]] = &[
    REFUSED_MODEL_START,
    REFUSED_MODEL_FIRST_CALL,
    REFUSED_MODEL_SECOND_CALL,
    REFUSED_MODEL_EXIT,
];

#[test]
fn a_delegate_spawn_without_a_model_lists_the_roles_and_references() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call_without_model()]),
        text_reply("allow"),
        support::stream(&[spawn_call_with_model_value(&json!(5))]),
        text_reply("allow"),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000},
            "roles": {"deep": "fiber:pb/m"}}),
    );
    standing_allow(&setup);

    let output = support::run_to_exit(
        setup.deadline,
        "fiber ask",
        setup.fiber(&["ask", "scan the tree"]),
    );
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8(output.stderr).unwrap()
    );
    support::assert_kinds_multiset(
        &durable_lines(&lines),
        &REFUSED_MODEL_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    let actions: Vec<&str> = lines
        .iter()
        .filter(|line| {
            line["kind"] == "tool_call_requested" && line["payload"]["name"] == "delegate_spawn"
        })
        .map(|line| line["action_id"].as_str().unwrap())
        .collect();
    assert_eq!(actions.len(), 2);
    for (action, prefix) in [
        (actions[0], "Give model: a role or a full reference."),
        (actions[1], "model must be a string."),
    ] {
        let completed = lines
            .iter()
            .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
            .unwrap();
        let error = completed["payload"]["error"].as_object().unwrap();
        assert_eq!(error["code"], "invalid_arguments");
        let message = error["message"].as_str().unwrap();
        assert!(message.starts_with(prefix), "{message}");
        // With nothing to compare, the refusal carries the roles line
        // and the pointer, and no `Closest` line.
        assert!(message.contains("Roles: deep"), "{message}");
        assert!(
            message.contains("Call delegate_models for every reference."),
            "{message}"
        );
        assert!(!message.contains("Closest"), "{message}");
        assert!(!message.contains("deep: fiber:pb/m"), "{message}");
    }
    // No child started: no delegate line, and the child saw no request.
    assert!(
        lines.iter().all(|line| line["kind"] != "delegate_started"),
        "a delegate started"
    );
    assert!(child.requests().is_empty());
}

#[test]
fn delegate_models_omits_logged_out_provider_references() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[function_call("call_models", "delegate_models", &json!({}))]),
        support::stream(&[function_call(
            "call_off_reference",
            "delegate_spawn",
            &json!({
                "description": "scan", "prompt": "say hello", "model": "fiber:pb/m"
            }),
        )]),
        text_reply("allow"),
        support::stream(&[function_call(
            "call_off_role",
            "delegate_spawn",
            &json!({
                "description": "scan", "prompt": "say hello", "model": "deep"
            }),
        )]),
        text_reply("allow"),
        support::hello(),
    ])
    .unwrap();
    install_url(
        &setup,
        "pa",
        &parent.url(),
        "openai-responses",
        &json!({}),
        None,
    );
    install_pb_without_credential(&setup, "http://127.0.0.1:1");
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000},
            "roles": {"deep": "fiber:pb/m"}}),
    );

    let deadline = Deadline::after(Duration::from_secs(90)); // ruling: #4190
    let output = support::run_to_exit(
        deadline,
        "fiber ask",
        setup.fiber(&["ask", "list the models"]),
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // `docs/delegates.md`, "Choosing a model": one listing and two refused
    // spawns, each with its own tool completion; no delegate starts.
    let mut expected = REFUSED_MODEL_DURABLE_SEGMENTS.concat();
    expected.extend([
        "step_started",
        "assistant_message_started",
        "tool_call_requested",
        "usage_recorded",
        "assistant_message_completed",
        "tool_call_started",
        "tool_call_completed",
    ]);
    support::assert_kinds_multiset(&durable_lines(&lines), &expected, &[], None, COUNT_DOC);
    let completed = completed_for(&lines, "delegate_models");
    assert_eq!(completed["payload"]["status"], "completed");
    let text = completed["payload"]["content"][0]["text"].as_str().unwrap();
    let references = text.split_once("References:\n").unwrap().1;
    let references = references.split_once("\nQuota:").unwrap().0;
    assert!(
        references.lines().any(|line| line == "fiber:pa/m"),
        "{text}"
    );
    assert!(!references.contains("fiber:pb/m"), "{text}");
    assert!(text.contains("deep: fiber:pb/m (unavailable)"), "{text}");
    assert!(text.starts_with("Session model: fiber:pa/m\n"), "{text}");
    assert!(references.contains("pa (1):"), "{text}");
    for model in ["fiber:pb/m", "deep"] {
        let requested = lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_requested"
                    && line["payload"]["name"] == "delegate_spawn"
                    && line["payload"]["arguments"]["model"] == model
            })
            .unwrap();
        let completed = lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_completed" && line["action_id"] == requested["action_id"]
            })
            .unwrap();
        assert_eq!(completed["payload"]["status"], "failed");
        assert_eq!(completed["payload"]["error"]["code"], "invalid_arguments");
        let message = completed["payload"]["error"]["message"].as_str().unwrap();
        assert!(message.contains("Unknown delegate model"), "{message}");
    }
    assert!(lines.iter().all(|line| line["kind"] != "delegate_started"));
    assert_eq!(fs::read_dir(ask_sessions(&setup)).unwrap().count(), 1);
    assert!(
        lines
            .iter()
            .any(|line| line["kind"] == "text_completed" && line["payload"]["text"] == "Hello.")
    );
}

#[test]
fn delegate_models_returns_the_roles_and_references_and_its_definition_lists_neither() {
    let setup = support::Setup::without_provider();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[function_call("call_models", "delegate_models", &json!({}))]),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000},
            "roles": {"deep": "fiber:pb/m"}}),
    );

    let output = support::run_to_exit(
        setup.deadline,
        "fiber ask",
        setup.fiber(&["ask", "list the models"]),
    );
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8(output.stderr).unwrap()
    );
    // A reads-only call then the final text: no reviewer, no permission
    // line, exactly as for a reads-only workspace call. `session_status`
    // lines are ephemeral observer output, never pinned; no doc promises
    // the turn's kind order, so the rest is asserted as a set.
    support::assert_kinds_multiset(&lines, &support::read_kinds(), &[], None, COUNT_DOC);
    let requests = parent.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        lines
            .iter()
            .all(|line| line["kind"] != "permission_resolved"),
        "a reviewer was asked"
    );
    let completed = completed_for(&lines, "delegate_models");
    assert_eq!(completed["payload"]["status"], "completed");
    let text = completed["payload"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        text,
        "Session model: fiber:pa/m\nRoles:\ndeep: fiber:pb/m\nReferences:\npa (1):\nfiber:pa/m\npb (1):\nfiber:pb/m\nQuota: loading. Call delegate_models again in a few seconds."
    );
    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let tools = first["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|tool| tool["name"] == "delegate_models"),
        "{tools:?}"
    );
    let encoded = serde_json::to_string(&first["tools"]).unwrap();
    assert!(!encoded.contains("deep"), "{encoded}");
    assert!(!encoded.contains("pb/m"), "{encoded}");
}

/// The first `delegate_models` call asks the agent to retry while quota loads:
/// `pa` holds two credential labels (its environment key and a configured
/// `work` label), and the loader has not checked either provider yet. A built
/// `fiber` holds no loader pause, so no signal proves the loader ended:
/// the loaded entries are pinned in the quota unit tests instead.
#[test]
fn the_first_delegate_models_call_reads_quota_loading_with_two_credential_labels() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[function_call("call_models", "delegate_models", &json!({}))]),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000},
            "roles": {"deep": "fiber:pb/m"},
            "providers": {"pa": {"credentials": {"work": {"command": ["sh", "-c", "echo key"]}}}}}),
    );

    let output = support::run_to_exit(
        setup.deadline,
        "fiber ask",
        setup.fiber(&["ask", "list the models"]),
    );
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8(output.stderr).unwrap()
    );
    let completed = completed_for(&lines, "delegate_models");
    assert_eq!(completed["payload"]["status"], "completed");
    let text = completed["payload"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.ends_with("\nQuota: loading. Call delegate_models again in a few seconds."),
        "the first call answers loading: {text:?}"
    );
}

/// A `delegate_models` call with a `filter` keeps only the matching
/// provider group: the session line, the roles and the quota pass through.
#[test]
fn delegate_models_filter_returns_only_matching_references() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[function_call(
            "call_models",
            "delegate_models",
            &json!({"filter": "pb"}),
        )]),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000},
            "roles": {"deep": "fiber:pb/m"}}),
    );

    let output = support::run_to_exit(
        setup.deadline,
        "fiber ask",
        setup.fiber(&["ask", "list the models"]),
    );
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8(output.stderr).unwrap()
    );
    let completed = completed_for(&lines, "delegate_models");
    assert_eq!(completed["payload"]["status"], "completed");
    let text = completed["payload"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("Session model: fiber:pa/m\n"), "{text}");
    assert!(text.contains("deep: fiber:pb/m"), "{text}");
    let references = text.split_once("References:\n").unwrap().1;
    let references = references.split_once("\nQuota:").unwrap().0;
    assert_eq!(references, "pb (1):\nfiber:pb/m");
}

/// A role run's parent durable kinds, in order, pinned from a real run:
/// the spawn turn, the ending notice while the delegate runs, and the
/// wake turn carrying its finish.
const ROLE_PARENT_START: &[&str] = &[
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
const ROLE_PARENT_SPAWN: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
];
const ROLE_PARENT_NOTICE: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "turn_started",
    "step_started",
    "jobs_pending_notified",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const ROLE_PARENT_WAKE: &[&str] = &[
    "turn_completed",
    "turn_started",
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const ROLE_PARENT_EXIT: &[&str] = &["fiber_exited"];
const ROLE_PARENT_DURABLE_SEGMENTS: &[&[&str]] = &[
    ROLE_PARENT_START,
    ROLE_PARENT_SPAWN,
    ROLE_PARENT_NOTICE,
    ROLE_PARENT_WAKE,
    ROLE_PARENT_EXIT,
];

/// A role run's child durable kinds, in order, pinned from a real run:
/// one reply completing, then the turn ends.
const ROLE_CHILD_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
];
const ROLE_CHILD_END: &[&str] = &[
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const ROLE_CHILD_DURABLE_SEGMENTS: &[&[&str]] = &[ROLE_CHILD_START, ROLE_CHILD_END];

/// The resumed run's parent durable kinds, in order, pinned from a real
/// run: the spawn turn, the ending notice while the delegate runs, and
/// the wake turn carrying its finish. A resume writes no
/// `session_started` and no `opening_message`: the log already holds
/// both.
const RESUMED_PARENT_START: &[&str] = &[
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
];
const RESUMED_PARENT_SPAWN: &[&str] = &[
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const RESUMED_PARENT_NOTICE: &[&str] = &[
    "turn_completed",
    "turn_started",
    "step_started",
    "jobs_pending_notified",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "turn_started",
];
const RESUMED_PARENT_WAKE: &[&str] = &[
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const RESUMED_PARENT_DURABLE_SEGMENTS: &[&[&str]] = &[
    RESUMED_PARENT_START,
    RESUMED_PARENT_SPAWN,
    RESUMED_PARENT_NOTICE,
    RESUMED_PARENT_WAKE,
];

#[test]
fn a_role_runs_its_reference_and_a_remap_applies_at_resume_without_changing_any_definition() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let thinking = json!({"thinking_levels": ["low", "high"], "thinking_default": "low"});
    let parent = ProviderServer::start_with_fallback(
        [
            support::stream(&[spawn_call("qzdeep")]),
            text_reply("allow"),
            support::hello(),
            support::hello(),
            support::hello(),
            support::stream(&[spawn_call("qzdeep")]),
            text_reply("allow"),
            support::hello(),
            support::hello(),
            support::hello(),
        ],
        support::hello(),
    )
    .unwrap();
    let pb = ProviderServer::start([support::hello()]).unwrap();
    let pc = ProviderServer::start([support::hello()]).unwrap();
    pb.hold();
    install_url(
        &setup,
        "pa",
        &parent.url(),
        "openai-responses",
        &json!({}),
        None,
    );
    install_url(&setup, "pb", &pb.url(), "openai-responses", &thinking, None);
    install_url(
        &setup,
        "pc",
        &pc.url(),
        "openai-responses",
        &json!({}),
        None,
    );
    let config_with = |target: &str| {
        json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000},
            "roles": {"qzdeep": target}})
    };
    support::write_json(
        &setup.home().join("config.json"),
        &config_with("fiber:pb/m:high"),
    );
    standing_allow(&setup);

    // Run 1: the role runs its reference with its level.
    let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let mut ended = 0;
    running.wait_line("the ending notice's turn end", |line| {
        ended += usize::from(line["kind"] == "turn_completed");
        ended == 2
    });
    pb.release();
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    support::assert_kinds_multiset(
        &durable_lines(&without_copies(&lines)),
        &ROLE_PARENT_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    let delegate = one(&lines, "delegate_started");
    assert_eq!(delegate["model"], "fiber:pb/m:high");
    assert_eq!(pb.requests().len(), 1);
    assert!(pc.requests().is_empty());
    let child_id = delegate["delegate_session_id"].as_str().unwrap();
    let child_lines = read_lines(&ask_sessions(&setup).join(child_id).join("events.jsonl"));
    support::assert_kinds_multiset(
        &durable_lines(&child_lines),
        &ROLE_CHILD_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    let built = one(&child_lines, "preamble_built");
    assert_eq!(built["model"], "pb/m");
    assert_eq!(built["thinking"], "high");
    let parent_id = lines[0]["session_id"].as_str().unwrap().to_owned();
    let first: Value = serde_json::from_slice(&parent.requests()[0].body).unwrap();
    let run1_requests = parent.requests().len();

    // Run 2: the remapped role runs the new reference, and neither the
    // tools nor the instructions changed with it.
    support::write_json(
        &setup.home().join("config.json"),
        &config_with("fiber:pc/m"),
    );
    pc.hold();
    let mut resumed = Running::spawn(&setup, &["ask", "--resume", &parent_id, "scan again"]);
    let mut re_ended = 0;
    resumed.wait_line("the resumed ending notice's turn end", |line| {
        re_ended += usize::from(line["kind"] == "turn_completed");
        re_ended == 2
    });
    pc.release();
    let (re_status, re_lines, re_stderr) = resumed.wait();
    assert_eq!(re_status.code(), Some(0), "stderr: {re_stderr}");
    support::assert_kinds_multiset(
        &durable_lines(&without_copies(&re_lines)),
        &RESUMED_PARENT_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    let re_delegate = one(&re_lines, "delegate_started");
    assert_eq!(re_delegate["model"], "fiber:pc/m");
    assert_eq!(pc.requests().len(), 1);
    assert_eq!(pb.requests().len(), 1, "the first run's child ran again");
    let re_child_id = re_delegate["delegate_session_id"].as_str().unwrap();
    let re_child_lines = read_lines(&ask_sessions(&setup).join(re_child_id).join("events.jsonl"));
    support::assert_kinds_multiset(
        &durable_lines(&re_child_lines),
        &ROLE_CHILD_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    let re_built = one(&re_child_lines, "preamble_built");
    assert_eq!(re_built["model"], "pc/m");
    assert!(re_built.get("thinking").is_none(), "{re_built}");
    let re_requests = parent.requests();
    let second: Value = serde_json::from_slice(&re_requests[run1_requests].body).unwrap();
    assert_eq!(second["tools"], first["tools"]);
    assert_eq!(second["instructions"], first["instructions"]);
    for field in [&second["tools"], &second["instructions"]] {
        let encoded = serde_json::to_string(field).unwrap();
        for part in ["qzdeep", "pb/m", "pc/m"] {
            assert!(!encoded.contains(part), "{encoded}");
        }
    }
}

// A client opens a running delegate through the hub (see #634): the tests
// below start a real parent and a real delegate against two fake providers
// and reach the delegate on its own hub connection. Every wait ends at the
// test's deadline and names what it waited for; no test sleeps or reads
// the clock.

/// The steering text sent to the delegate: unique to it, so its absence
/// elsewhere proves the parent forwarded nothing.
const MARK: &str = "steer-marker-7f3a9c01";

/// The delegate's durable kinds, in order, pinned from a real run: its
/// first reply completes, the steered step follows, then the turn ends.
const DELEGATE_FIRST_REPLY: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
];
const DELEGATE_STEERED_REPLY: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "step_started",
    "steering_applied",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const DELEGATE_DURABLE_SEGMENTS: &[&[&str]] = &[DELEGATE_FIRST_REPLY, DELEGATE_STEERED_REPLY];

/// The parent's durable kinds, in order, pinned from a real run.
const PARENT_START: &[&str] = &[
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
const PARENT_SPAWN: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
];
const PARENT_FINISH: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "turn_started",
    "step_started",
    "delegate_finished",
    "job_completed",
];
const PARENT_DURABLE_SEGMENTS: &[&[&str]] = &[PARENT_START, PARENT_SPAWN, PARENT_FINISH];

/// Starts the parent's provider on server A and the delegate's on server B,
/// and configures the parent's model and reviewer. Server B stays held, so
/// the delegate's turn is still open while the test steers it.
fn pair(setup: &support::Setup) -> (ProviderServer, ProviderServer) {
    let server_a = ProviderServer::start_with_fallback(
        [
            support::stream(&[spawn_call("fiber:pb/m")]),
            text_reply("allow"),
            support::hello(),
        ],
        support::hello(),
    )
    .unwrap();
    let server_b = ProviderServer::start([text_reply("first"), text_reply("after-steer")]).unwrap();
    server_b.hold();
    providers(setup, &server_a, &server_b);
    standing_allow(setup);
    slow_idle(setup);
    (server_a, server_b)
}

/// A parent and its delegate, opened through the hub: the setup both tests
/// below share. `lines` holds every line read on the main connection, in
/// order; each test attributes lines by their envelope `session_id`.
struct Opened {
    main: support::Socket,
    parent: String,
    delegate: String,
    job: String,
    server_a: ProviderServer,
    server_b: ProviderServer,
    lines: Vec<Value>,
    parent_sub: support::Subscribed,
    delegate_sub: support::Subscribed,
}

/// Whether `line` is a session line for `id`.
fn is_session(line: &Value, id: &str) -> bool {
    line.get("session_id").and_then(Value::as_str) == Some(id)
}

/// Whether `line` answers command `id`.
fn is_answer(line: &Value, id: &str) -> bool {
    line.get("payload")
        .and_then(|payload| payload.get("command_id"))
        .and_then(Value::as_str)
        == Some(id)
}

/// Every line for `id`, in order.
fn for_session(lines: &[Value], id: &str) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| is_session(line, id))
        .cloned()
        .collect()
}

/// The kinds of the lines carrying `seq`: a line is durable exactly then.
fn durable_kinds(lines: &[Value]) -> Vec<String> {
    lines
        .iter()
        .filter(|line| line.get("seq").is_some())
        .map(|line| line["kind"].as_str().unwrap().to_owned())
        .collect()
}

/// The parent log without the delegate spend copies: a copied
/// `usage_recorded` carries its writer in `origin_session_id`, while the
/// parent's own lines leave it absent. Delegate spend relay is pinned by
/// the spend tree test and the loop copy tests; the durable-shape
/// assertions below predate it and pin the parent's own lines.
fn without_copies(lines: &[Value]) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| {
            line["kind"] != "usage_recorded" || line["payload"]["origin_session_id"].is_null()
        })
        .cloned()
        .collect()
}

/// The acknowledgement of command `id`.
fn answered(lines: &[Value], id: &str) -> Value {
    lines
        .iter()
        .find(|line| is_answer(line, id))
        .unwrap_or_else(|| panic!("no answer for {id} in {:?}", owned_kinds(lines)))
        .clone()
}

/// A client on the hub, through the already-running hub's own socket.
fn direct_client(setup: &support::Setup) -> support::Socket {
    let client = support::Socket::connect(setup.deadline, &setup.hub_socket());
    let hello = support::recv(&client, "the hub_hello");
    assert_eq!(hello["kind"], "hub_hello", "{hello}");
    client
}

/// Starts a parent through the hub, waits for it to spawn its delegate and
/// for its first turn to end, then subscribes to the delegate through the
/// hub. The delegate's id comes only from the parent's `delegate_started`.
/// Server B stays held, so the delegate's turn is still open on return.
#[track_caller]
fn open_delegate(
    setup: &support::Setup,
    hub: &Arc<Mutex<Option<support::HubProc>>>,
    server_a: ProviderServer,
    server_b: ProviderServer,
) -> Opened {
    // A feed client may have started the hub already; either way the main
    // client is a second connection with its own command ids.
    let main = if hub.lock().unwrap().is_some() {
        direct_client(setup)
    } else {
        support::connect_hub(setup, hub).0
    };
    let mut lines = Vec::new();
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let parent = support::start_session(&main, &workspace, "scan the tree");
    main.send(&format!(
        "{{\"id\":\"c_sub\",\"session_id\":\"{parent}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"full\"}}}}"
    ));
    let mut batch = support::until(&main, "the parent subscribe acknowledgement", |line| {
        is_answer(line, "c_sub")
    });
    assert_eq!(
        batch.last().unwrap()["kind"],
        "command_accepted",
        "{batch:?}"
    );
    let parent_sub = support::Subscribed::from_ack(Some(&parent), batch.last().unwrap().clone());
    lines.append(&mut batch);
    let mut batch = support::until(&main, "the parent's delegate_started", |line| {
        line["kind"] == "delegate_started" && is_session(line, &parent)
    });
    let started = batch.last().unwrap();
    let delegate = started["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let job = started["payload"]["job_id"].as_str().unwrap().to_owned();
    lines.append(&mut batch);
    // The parent's turn ends on its own, so the delegate's finish always
    // wakes a turn of its own.
    let mut batch = support::until(&main, "the parent's first turn_completed", |line| {
        line["kind"] == "turn_completed" && is_session(line, &parent)
    });
    lines.append(&mut batch);
    assert!(
        server_b.await_requests(1, setup.deadline),
        "the delegate's turn called the model"
    );
    // A `full` subscribe folds the whole log, so a late subscriber misses
    // nothing.
    main.send(&format!(
        "{{\"id\":\"c_dsub\",\"session_id\":\"{delegate}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"full\"}}}}"
    ));
    let mut batch = support::until(&main, "the delegate's step_started", |line| {
        line["kind"] == "step_started" && is_session(line, &delegate)
    });
    let folded = for_session(&batch, &delegate);
    let folded_started = folded
        .iter()
        .find(|line| line["kind"] == "session_started")
        .unwrap_or_else(|| panic!("no session_started in {:?}", owned_kinds(&folded)));
    assert_eq!(
        folded_started["payload"]["parent"],
        json!({"session_id": parent, "delegate_id": job}),
        "{folded_started}"
    );
    // The delegate's subscribe is acknowledged once the session answers;
    // later batches carry it, and the test asserts it with the steer.
    lines.append(&mut batch);
    // Take the acknowledgement for the bound below, keeping every line
    // for the caller: the ack may sit in the lines read so far, or still
    // be on the wire.
    let ack = match lines.iter().find(|line| is_answer(line, "c_dsub")).cloned() {
        Some(ack) => ack,
        None => {
            let mut batch =
                support::until(&main, "the delegate subscribe acknowledgement", |line| {
                    is_answer(line, "c_dsub")
                });
            let ack = batch.last().unwrap().clone();
            lines.append(&mut batch);
            ack
        }
    };
    assert_eq!(ack["kind"], "command_accepted", "{ack:?}");
    let delegate_sub = support::Subscribed::from_ack(Some(&delegate), ack);
    Opened {
        main,
        parent,
        delegate,
        job,
        server_a,
        server_b,
        lines,
        parent_sub,
        delegate_sub,
    }
}

/// A feed subscriber, reading to the hub's stop on its own thread: the
/// thread forwards every line after the acknowledgement as it arrives and
/// returns the whole collection once the hub closes the connection.
/// Connected before any session starts, so the collection covers the whole
/// run.
struct FeedWatch {
    each: mpsc::Receiver<Value>,
    handle: Option<thread::JoinHandle<Vec<Value>>>,
}

#[track_caller]
fn watch_feed(setup: &support::Setup, hub: &Arc<Mutex<Option<support::HubProc>>>) -> FeedWatch {
    let (client, _) = support::connect_hub(setup, hub);
    client.send(r#"{"id":"c_feed","command":"feed"}"#);
    let ack = support::recv_answer(&client, "c_feed", "the feed acknowledgement");
    assert_eq!(ack["kind"], "command_accepted", "{ack}");
    assert_eq!(ack["payload"]["command_id"], "c_feed");
    let (each_tx, each) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut lines = Vec::new();
        while let Some(line) = client.next("the feed's next line", &lines) {
            each_tx.send(line.clone()).unwrap_or(());
            lines.push(line);
        }
        lines
    });
    FeedWatch {
        each,
        handle: Some(handle),
    }
}

impl FeedWatch {
    /// The whole collection, once the hub's stop closed the stream. The
    /// per-line channel is drained only as far as the test's waits need;
    /// the thread's return carries every line.
    fn collect(mut self) -> Vec<Value> {
        self.handle
            .take()
            .unwrap()
            .join()
            .expect("the feed reader thread")
    }
}

/// Drains the feed's forwarded lines until the parent's `session_status`
/// arrives. The feed tracks a session on its rescan, every 500 ms, so a
/// session that lives and dies between rescans never reaches it: this wait
/// keeps the parent alive across one, and proves the positive fact the
/// final collection asserts.
#[track_caller]
fn wait_feed_status(watch: &FeedWatch, setup: &support::Setup, parent: &str) {
    loop {
        let line = setup
            .deadline
            .recv(&watch.each)
            .expect("the feed to report the parent before the deadline");
        if line["kind"] == "session_status" && is_session(&line, parent) {
            return;
        }
    }
}

/// Stops the hub in `slot` with SIGTERM, as a person stopping it would.
#[track_caller]
fn stop_hub(hub: &Arc<Mutex<Option<support::HubProc>>>) {
    let hub = hub.lock().unwrap().take().expect("the hub started");
    hub.kill("TERM");
    hub.wait();
}

#[test]
fn a_client_opens_a_running_delegate_through_the_hub_and_steers_it() {
    let setup = support::Setup::new();
    let guard = arm(&setup);
    let (server_a, server_b) = pair(&setup);
    let hub = Arc::new(Mutex::new(None));
    let feed = watch_feed(&setup, &hub);
    let Opened {
        main,
        parent,
        delegate,
        job,
        server_a,
        server_b,
        mut lines,
        parent_sub,
        delegate_sub,
    } = open_delegate(&setup, &hub, server_a, server_b);
    // The steer goes to the delegate on its own connection, then a `tools`
    // probe on the same connection: the session's reader hands each line
    // to the inbox before it reads the next, so the probe's answer proves
    // the steer is queued. Nothing is released while the reply is held.
    main.send(&format!(
        "{{\"id\":\"c_steer\",\"session_id\":\"{delegate}\",\"command\":\"steer\",\"args\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{MARK}\"}}]}}}}"
    ));
    main.send(&format!(
        "{{\"id\":\"c_queued\",\"session_id\":\"{delegate}\",\"command\":\"tools\"}}"
    ));
    let mut batch = support::until(
        &main,
        "the tools answer proving the steer is queued",
        |line| is_answer(line, "c_queued"),
    );
    assert_eq!(
        batch.last().unwrap()["kind"],
        "command_accepted",
        "{batch:?}"
    );
    lines.append(&mut batch);
    server_b.release_one();
    assert!(
        server_b.await_requests(2, setup.deadline),
        "the delegate's second model call after the steer"
    );
    let bodies: Vec<String> = server_b
        .requests()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(
        !bodies[0].contains(MARK),
        "the first call predates the steer"
    );
    assert!(bodies[1].contains(MARK), "the steer joined the next call");
    server_b.release();
    let mut batch = support::until_after(
        &main,
        &delegate_sub,
        "the delegate's fiber_exited",
        |line| line["kind"] == "fiber_exited" && is_session(line, &delegate),
    );
    lines.append(&mut batch);
    let delegate_lines = for_session(&lines, &delegate);
    assert_eq!(answered(&lines, "c_steer")["kind"], "command_accepted");
    assert_eq!(answered(&lines, "c_dsub")["kind"], "command_accepted");
    // After the first reply completes, the steered step follows: the next
    // step, the applied steer, the emptied queue, and the second reply's
    // start. The admission queue came earlier, while the first reply still
    // streamed: the reader queues, emits and answers at once, so a
    // non-empty queue holding the steer precedes the first completed
    // message. Other lines (the probe's own answer, statuses) travel the
    // same stream and are not pinned here; the durable list below is the
    // complete ordered one.
    let first_done = delegate_lines
        .iter()
        .position(|line| line["kind"] == "assistant_message_completed")
        .expect("the delegate's first completed message");
    let admission = delegate_lines[..first_done]
        .iter()
        .filter(|line| {
            line["kind"] == "steering_queue"
                && line["payload"]["messages"]
                    .as_array()
                    .is_some_and(|messages| !messages.is_empty())
        })
        .collect::<Vec<_>>();
    assert!(!admission.is_empty(), "the at-once admission queue");
    let held = admission.last().unwrap()["payload"]["messages"][0].clone();
    assert_eq!(
        held["command_id"], "c_steer",
        "the admission queue holds the steer"
    );
    assert!(
        serde_json::to_string(&held["content"])
            .unwrap()
            .contains(MARK),
        "the admission queue holds the steered text: {held}"
    );
    let steered: Vec<&Value> = delegate_lines[first_done + 1..]
        .iter()
        .filter(|line| {
            matches!(
                line["kind"].as_str(),
                Some(
                    "steering_queue"
                        | "step_started"
                        | "steering_applied"
                        | "assistant_message_started"
                )
            )
        })
        .collect();
    let steered_kinds: Vec<&str> = steered
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        steered_kinds,
        [
            "step_started",
            "steering_queue",
            "steering_applied",
            "assistant_message_started"
        ],
        "{steered_kinds:?}"
    );
    let after = steered;
    // The drained queue is empty: the admission queue left the window
    // with the at-once emit, so the emptied one precedes the apply.
    assert!(
        after[1]["payload"]["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        serde_json::to_string(&after[2]["payload"]["content"])
            .unwrap()
            .contains(MARK),
        "{}",
        after[2]
    );
    assert_eq!(after[2]["payload"]["source"], "driver");
    assert_eq!(after[2]["payload"]["command_id"], "c_steer");
    let exited = delegate_lines
        .iter()
        .find(|line| line["kind"] == "fiber_exited")
        .expect("the delegate's exit");
    assert_eq!(exited["payload"]["exit_code"], 0);
    // The durable kind multiset, on the hub stream and in the delegate's
    // log: a duplicated, missing or extra event fails.
    support::assert_kinds_multiset(
        &durable_lines(&delegate_lines),
        &DELEGATE_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    let logged = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(&delegate)
            .join("events.jsonl"),
    );
    support::assert_kinds_multiset(
        &durable_lines(&logged),
        &DELEGATE_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    // The parent's finish for the job carries the steered final message,
    // and its wake turn holds the job alone.
    let mut batch = support::until(&main, "the parent's job_completed", |line| {
        line["kind"] == "job_completed"
            && is_session(line, &parent)
            && line["payload"]["job_id"] == job.as_str()
    });
    lines.append(&mut batch);
    let parent_lines = for_session(&lines, &parent);
    let parent_kinds = owned_kinds(&parent_lines);
    let at = |kind: &str| {
        parent_kinds
            .iter()
            .position(|got| got == kind)
            .unwrap_or_else(|| panic!("no {kind} in {parent_kinds:?}"))
    };
    assert!(at("job_started") < at("delegate_started"));
    assert!(at("delegate_started") < at("delegate_finished"));
    assert!(at("delegate_finished") < at("job_completed"));
    // The prompt's turn and the wake the delegate's finish starts: the
    // wake turn's input holds one jobs item naming the job, and no
    // message item.
    let turns: Vec<&Value> = parent_lines
        .iter()
        .filter(|line| line["kind"] == "turn_started")
        .collect();
    assert_eq!(turns.len(), 2, "{parent_kinds:?}");
    assert_eq!(
        turns[1]["payload"]["input"],
        json!([{"type": "jobs", "job_ids": [job]}])
    );
    assert!(
        parent_lines
            .iter()
            .all(|line| !line["kind"].as_str().unwrap().starts_with("steering_")),
        "the parent took no steering: {parent_kinds:?}"
    );
    let finished = parent_lines
        .iter()
        .find(|line| line["kind"] == "delegate_finished")
        .unwrap();
    assert_eq!(finished["payload"]["job_id"], job.as_str());
    assert_eq!(finished["payload"]["text"], "after-steer");
    support::assert_kinds_multiset(
        &durable_lines(&without_copies(&parent_lines)),
        &PARENT_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    // The parent idles now: wait for the feed to report it before closing
    // it, so the final collection holds its status.
    wait_feed_status(&feed, &setup, &parent);
    // The parent forwarded nothing: neither its model calls nor its log
    // hold the marker.
    for request in server_a.requests() {
        assert!(
            !String::from_utf8_lossy(&request.body).contains(MARK),
            "the parent sent the steer to its model"
        );
    }
    let parent_log = sessions_in(&setup.home(), &setup.workspace())
        .join(&parent)
        .join("events.jsonl");
    let parent_text = fs::read_to_string(&parent_log).unwrap();
    assert!(!parent_text.contains(MARK), "the parent logged the steer");
    assert!(
        !parent_text.contains("steering_applied"),
        "the parent applied a steer"
    );
    // A steer after the delegate's exit is refused: a delegate resumes
    // only through its parent. The hub starts no process for it.
    main.send(&format!(
        "{{\"id\":\"c_late\",\"session_id\":\"{delegate}\",\"command\":\"steer\",\"args\":{{\"content\":[{{\"type\":\"text\",\"text\":\"late\"}}]}}}}"
    ));
    let mut batch = support::until(&main, "the late steer's refusal", |line| {
        is_answer(line, "c_late")
    });
    let late = batch.last().unwrap();
    assert_eq!(late["kind"], "command_rejected", "{late}");
    assert_eq!(late["payload"]["code"], "session_not_found");
    assert_eq!(
        late["payload"]["message"],
        "A delegate resumes only through its parent."
    );
    lines.append(&mut batch);
    assert!(
        setup
            .hub_log()
            .lines()
            .all(|line| !(line.contains(&delegate) && line.contains("session_resumed"))),
        "the hub resumed the delegate"
    );
    // Closing the parent ends it; its sessions leave no process behind.
    main.send(&format!(
        "{{\"id\":\"c_pclose\",\"session_id\":\"{parent}\",\"command\":\"close\",\"args\":{{\"now\":false}}}}"
    ));
    let mut batch = support::until_after(&main, &parent_sub, "the parent's fiber_exited", |line| {
        line["kind"] == "fiber_exited" && is_session(line, &parent)
    });
    lines.append(&mut batch);
    drop(main);
    drop(lines);
    guard.wait_gone();
    // The feed held the parent's status and never the delegate: the hub
    // knew the delegate, since the test opened it above, so the absence
    // is proved, not vacuous.
    stop_hub(&hub);
    let feed_lines = feed.collect();
    assert!(
        feed_lines
            .iter()
            .all(|line| !serde_json::to_string(line).unwrap().contains(&delegate)),
        "the feed named the delegate"
    );
    assert!(
        feed_lines
            .iter()
            .any(|line| line["kind"] == "session_status" && is_session(line, &parent)),
        "the feed held the parent: {:?}",
        owned_kinds(&feed_lines)
    );
}

/// A fresh hub lists the parent and never the running delegate (see #634):
/// the delegate stays reachable on its own connection while neither the
/// `sessions` answer nor the feed names it. The `sessions` answer waits for
/// the hub's first scan to settle: each session the scan found has sent its
/// first status, or one rescan, 500 ms, has passed since the read, so a
/// session started since the read can still be missing.
#[test]
fn a_fresh_hub_lists_the_parent_and_never_the_running_delegate() {
    let setup = support::Setup::new();
    let guard = arm(&setup);
    let (server_a, server_b) = pair(&setup);
    let hub = Arc::new(Mutex::new(None));
    let opened = open_delegate(&setup, &hub, server_a, server_b);
    let Opened {
        main,
        parent,
        delegate,
        job,
        server_a: _server_a,
        server_b,
        lines,
        ..
    } = opened;
    drop(lines);
    // The hub's stop ends no session: the parent and the delegate keep
    // running on their own sockets.
    stop_hub(&hub);
    drop(main);
    let (fresh, _) = support::connect_hub(&setup, &hub);
    // The fresh hub knows the delegate: it opens on its own connection.
    fresh.send(&format!(
        "{{\"id\":\"c_dsum\",\"session_id\":\"{delegate}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"summary\"}}}}"
    ));
    let guard_lines = support::until(&fresh, "the delegate's session_status", |line| {
        line["kind"] == "session_status" && is_session(line, &delegate)
    });
    assert_eq!(answered(&guard_lines, "c_dsum")["kind"], "command_accepted");
    assert_eq!(
        guard_lines.last().unwrap()["payload"]["parent"],
        parent.as_str()
    );
    // The listing holds the parent and never the delegate.
    fresh.send(r#"{"id":"c_sess","command":"sessions"}"#);
    let listing = support::until(&fresh, "the sessions answer", |line| {
        is_answer(line, "c_sess")
    });
    let answer = answered(&listing, "c_sess");
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    let live = answer["payload"]["result"]["live"].as_array().unwrap();
    let live_ids: Vec<&str> = live
        .iter()
        .map(|row| row["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(live_ids, [parent.as_str()]);
    assert!(
        !serde_json::to_string(&answer).unwrap().contains(&delegate),
        "the listing named the delegate: {answer}"
    );
    // The feed collects to the fresh hub's stop.
    let feed = watch_feed(&setup, &hub);
    // The old subscriptions died with the old hub: subscribing again folds
    // the whole log, so this stream holds the parent's complete durable
    // list.
    fresh.send(&format!(
        "{{\"id\":\"c_psub2\",\"session_id\":\"{parent}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"full\"}}}}"
    ));
    let mut parent_lines = support::until(&fresh, "the parent subscribe acknowledgement", |line| {
        is_answer(line, "c_psub2")
    });
    assert_eq!(
        parent_lines.last().unwrap()["kind"],
        "command_accepted",
        "{parent_lines:?}"
    );
    server_b.release();
    let mut batch = support::until(&fresh, "the parent's job_completed", |line| {
        line["kind"] == "job_completed"
            && is_session(line, &parent)
            && line["payload"]["job_id"] == job.as_str()
    });
    parent_lines.append(&mut batch);
    let folded = for_session(&parent_lines, &parent);
    // The parent's stream holds one delegate run: the start follows its
    // job's start, and the finish sits just before its completion
    // (`docs/events.md`, "Jobs").
    let fold_started = one(&folded, "delegate_started");
    let job = fold_started["job_id"].as_str().unwrap();
    support::assert_promised_order(
        &folded,
        job,
        ("job_started", "delegate_started"),
        support::Relation::After,
        DELEGATE_START_DOC,
    );
    support::assert_promised_order(
        &folded,
        job,
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        DELEGATE_END_DOC,
    );
    assert!(
        folded
            .iter()
            .all(|line| !line["kind"].as_str().unwrap().starts_with("steering_")),
        "the parent took no steering: {folded:?}"
    );
    support::assert_kinds_multiset(
        &durable_lines(&without_copies(&folded)),
        &PARENT_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    // The parent idles now: wait for the feed to report it before closing
    // it, so the final collection holds its status.
    wait_feed_status(&feed, &setup, &parent);
    drop(fresh);
    // Closing the parent ends it; the feed's stop ends its stream.
    let direct = support::Socket::connect(setup.deadline, &setup.session_socket(&parent));
    support::close_session(&direct);
    drop(direct);
    guard.wait_gone();
    stop_hub(&hub);
    let feed_lines = feed.collect();
    // The snapshot and every later line list the parent and never the
    // delegate.
    assert!(
        feed_lines
            .iter()
            .any(|line| line["kind"] == "session_status" && is_session(line, &parent)),
        "the feed held the parent: {:?}",
        owned_kinds(&feed_lines)
    );
    for line in &feed_lines {
        assert!(
            !serde_json::to_string(line).unwrap().contains(&delegate),
            "the feed named the delegate: {line}"
        );
        if line["kind"] == "session_status" {
            assert_eq!(line["session_id"], parent.as_str(), "{line}");
        }
        if line["kind"] == "session_left" {
            assert_eq!(line["payload"]["session_id"], parent.as_str(), "{line}");
        }
    }
}

/// A credential variable nothing in this test sets: the child's read of it
/// fails before any session exists. `Setup::fiber` clears the command
/// environment, so it cannot leak in through the parent either.
const ABSENT_CHILD_CREDENTIAL: &str = "FIBER_TEST_ABSENT_CHILD_KEY_2347";

/// Installs provider `pb` with model `m` whose credential comes from an
/// environment variable nothing sets: resolving `fiber:pb/m` succeeds, so
/// the delegate spawns, but starting it fails before its session exists.
fn install_pb_without_credential(setup: &support::Setup, url: &str) {
    let source = setup.root.path().join("src-pb-nocred");
    let manifest = json!({"name": "pb", "version": "v0.0.0", "fiber": "0.0.0", "api": 1,
        "providers": {"pb": [format!("{url}/v1")]}});
    support::write_json(&source.join("extension.json"), &manifest);
    support::write_json(
        &source.join("providers/pb.json"),
        &json!({
            "name": "pb",
            "credential": {"env": ABSENT_CHILD_CREDENTIAL},
            "models": [{"id": "m", "protocol": "openai-responses",
                "base_url": format!("{url}/v1"), "context_window": 100000}]
        }),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
}

/// The parent's durable kinds, in order, for the early-failure run below:
/// the spawn call and its reviewer verdict, the wait that claims the
/// failure, the list that shows it, and the final text. Two placements
/// of the finish pair are permitted: the wait's tool run claims the end
/// (`_WAIT`), or the notice lands in the inbox before the next step's
/// drain and the step boundary writes it right after `step_started`
/// (`_DRAIN`, before the assistant requests the wait). `Loop::step`
/// drains the inbox before building the request, so whichever wins the
/// race is a valid execution.
const EARLY_FAILURE_START: &[&str] = &[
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
const EARLY_FAILURE_SPAWN: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
];
const EARLY_FAILURE_WAIT: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
    "delegate_finished",
    "job_completed",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
];
const EARLY_FAILURE_EXIT: &[&str] = &[
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const EARLY_FAILURE_PARENT_DURABLE_WAIT_SEGMENTS: &[&[&str]] = &[
    EARLY_FAILURE_START,
    EARLY_FAILURE_SPAWN,
    EARLY_FAILURE_WAIT,
    EARLY_FAILURE_EXIT,
];

/// The same run when the child's end reaches the inbox before the next
/// step's drain: the boundary writes the finish pair right after
/// `step_started`, and the wait the assistant then requests finds the
/// job already ended.
#[test]
fn a_delegate_failing_before_session_reports_its_error_and_no_log_path() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let child = ProviderServer::start([support::hello()]).unwrap();
    // The wait names the job the receipt minted, which no script can know,
    // and the list follows the wait: each step is driven by what the
    // receipt and the wait call already put in the history, with distinct
    // call ids, never a sleep or a guessed id. Reviewer requests carry no
    // tools, so they never match the session check.
    let parent = ProviderServer::start_responding(|request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if !text.contains("Started delegate") {
            return support::stream(&[spawn_call("fiber:pb/m")]);
        }
        if !text.contains("call_wait") {
            return support::stream(&[function_call(
                "call_wait",
                "jobs",
                &json!({"action": "wait", "job_id": job_id(&text), "timeout_ms": 30000}),
            )]);
        }
        if !text.contains("call_list") {
            return support::stream(&[function_call(
                "call_list",
                "jobs",
                &json!({"action": "list"}),
            )]);
        }
        support::hello()
    })
    .unwrap();
    install_url(
        &setup,
        "pa",
        &parent.url(),
        "openai-responses",
        &json!({}),
        None,
    );
    install_pb_without_credential(&setup, &child.url());
    // Presence can come from any label; the selected default still fails
    // acquisition inside the child because its environment source is absent.
    config::store_credential(
        &setup.home(),
        "pb",
        "work",
        &config::Secret::new("key".into()),
    )
    .unwrap();
    standing_allow(&setup);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "session": {"idle_exit_ms": 3600000},
            "providers": {"pb": {"credential": "default"}}}),
    );

    // The probe runs the child's exact command for the same model: a
    // missing credential must fail the same way the delegate will, so its
    // code and message are the expected failure, not an invented one.
    // Stdin stays open: it is the delegate lifeline, and end of file on it
    // reads as the parent going away.
    let probe_id = ::support::mint("s_");
    let probe_parent = ::support::mint("s_");
    let probe_job = ::support::mint("j_");
    let workspace = setup.workspace().to_str().unwrap().to_owned();
    let (probe, held) = Running::spawn_stdin(
        &setup,
        &[
            "session",
            "--id",
            &probe_id,
            "--workspace",
            &workspace,
            "--model",
            "pb/m",
            "--prompt",
            "hi",
            "--parent",
            &probe_parent,
            "--delegate-id",
            &probe_job,
        ],
        Stdio::piped(),
    );
    let mut probe = probe;
    probe.wait_line("the probe's exit line", |line| {
        line["kind"] == "fiber_exited"
    });
    drop(held);
    let (probe_status, probe_lines, probe_stderr) = probe.wait();
    assert_eq!(probe_status.code(), Some(1), "stderr: {probe_stderr}");
    assert_eq!(probe_lines.len(), 1, "{probe_lines:?}");
    let probe_exited = &probe_lines[0];
    assert!(probe_exited.get("session_id").is_none(), "{probe_exited}");
    assert_eq!(probe_exited["schema_version"], 1);
    let expected_code = probe_exited["payload"]["error"]["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let expected_message = probe_exited["payload"]["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(probe_exited["payload"]["exit_code"], 1);
    assert!(
        probe_stderr.contains(&expected_message),
        "stderr: {probe_stderr}"
    );
    assert!(
        !sessions_in(&setup.home(), &setup.workspace())
            .join(&probe_id)
            .exists(),
        "the probe made a session directory"
    );

    // The real parent: its child re-executes this same binary through the
    // production launch wiring, so the failure above is what arrives.
    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    // The child never reached its provider: no model call, no credential
    // use, nothing on the wire.
    assert!(
        child.requests().is_empty(),
        "the failed child called its provider"
    );

    // One delegate, failed with the probe's own error: never the fallback
    // for a missing result, with the reaped exit code beside it.
    let started = one(&lines, "delegate_started");
    let job = started["job_id"].as_str().unwrap().to_owned();
    let child_id = started["delegate_session_id"].as_str().unwrap().to_owned();
    let kinds = owned_kinds(&lines);
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| *kind == "delegate_started")
            .count(),
        1
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| *kind == "delegate_finished")
            .count(),
        1,
        "{kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|kind| *kind == "job_completed").count(),
        1,
        "{kinds:?}"
    );
    // The finish is written just before the end, with nothing of the same
    // run between: `session_status` lines are ephemeral observer output
    // holding no position, and both lines name the job
    // (`docs/events.md`, "Jobs").
    support::assert_promised_order(
        &lines,
        job.as_str(),
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        DELEGATE_END_DOC,
    );
    let finished = one(&lines, "delegate_finished");
    let done = one(&lines, "job_completed");
    assert_eq!(finished["job_id"], job);
    assert_eq!(done["job_id"], job);
    assert_eq!(done["status"], "failed");
    assert_eq!(done["error"]["code"], expected_code);
    assert_eq!(done["error"]["message"], expected_message);
    assert_ne!(
        done["error"]["message"],
        "The delegate ended without a result."
    );
    assert_eq!(done["process"]["exit_code"], 1);
    // Nothing was ever written to finish with, and no model call ran.
    assert_eq!(finished["text"], "");
    assert_eq!(finished["usage"]["tokens"]["input"], 0);
    assert_eq!(finished["usage"]["tokens"]["output"], 0);

    // The wait and the list each ran once, found by their own call: two
    // calls share the `jobs` name, so the shared helper cannot tell them
    // apart.
    let requested = |action: &str| {
        lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_requested"
                    && line["payload"]["name"] == "jobs"
                    && line["payload"]["arguments"]["action"] == action
            })
            .unwrap_or_else(|| panic!("no jobs {action} call in {kinds:?}"))
            .clone()
    };
    let wait_action = requested("wait")["action_id"].as_str().unwrap().to_owned();
    let list_action = requested("list")["action_id"].as_str().unwrap().to_owned();
    assert_ne!(wait_action, list_action);
    let completed = |action: &str| {
        lines
            .iter()
            .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
            .unwrap_or_else(|| panic!("no completion for {action} in {kinds:?}"))
            .clone()
    };
    let wait_done = completed(&wait_action);
    let list_done = completed(&list_action);
    assert_eq!(wait_done["payload"]["status"], "completed");
    let wait_text = wait_done["payload"]["content"][0]["text"].as_str().unwrap();
    assert!(wait_text.contains("failed"), "{wait_text}");
    assert!(wait_text.contains(&expected_message), "{wait_text}");
    // Whether the failure landed at a step boundary or in the wait, the
    // pair carries the run's own id: a notice carries none, a claimed end
    // carries the wait's.
    let pair_action = finished["action_id"].clone();
    assert!(
        pair_action.is_null() || pair_action == json!(wait_action),
        "{pair_action}"
    );

    // The same parent's list shows the stored error and no log path: the
    // child's log was never created, and the receipt's path is gone whole.
    let spawn_done = completed_for(&lines, "delegate_spawn");
    let receipt = spawn_done["payload"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(receipt.contains(&job), "{receipt}");
    let marker = "Its log is ";
    let receipt_path = receipt[receipt.find(marker).unwrap() + marker.len()..]
        .trim_end_matches('.')
        .to_owned();
    assert!(receipt_path.ends_with("events.jsonl"), "{receipt}");
    assert!(receipt_path.contains(&child_id), "{receipt}");
    assert_eq!(list_done["payload"]["status"], "completed");
    let list_text = list_done["payload"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        list_text,
        format!("{job} failed scan \u{2014} {expected_message}\n")
    );
    assert!(!list_text.contains(&receipt_path), "{list_text}");
    let child_dir = sessions_in(&setup.home(), &setup.workspace()).join(&child_id);
    assert!(!child_dir.exists(), "the child made a session directory");
    assert!(
        !child_dir.join("events.jsonl").exists(),
        "the child wrote a log"
    );

    // The whole parent stream as a set, and its durable lines equal its
    // log: a duplicated or missing event fails here. Either finish
    // placement holds the same kinds, so no order is pinned; the stdout
    // lines without `seq` never reach the log, so the set runs over the
    // durable ones.
    let durable_stdout: Vec<Value> = lines
        .iter()
        .filter(|line| line.get("seq").is_some())
        .cloned()
        .collect();
    support::assert_kinds_multiset(
        &durable_stdout,
        &EARLY_FAILURE_PARENT_DURABLE_WAIT_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    let parent_id = lines[0]["session_id"].as_str().unwrap();
    let logged = read_lines(&ask_sessions(&setup).join(parent_id).join("events.jsonl"));
    assert_eq!(durable_stdout, logged);
}

// `delegate_message` at binary level (see #540): steering a running
// delegate at its next step boundary, resuming a finished one as a second
// run of the same job, refusing a job this session never started, and
// refusing at depth 2. Every test arms the watchdog first, runs `fiber`
// through `Running`, and waits only through `Running::wait_line`,
// `Running::wait`, `ProviderServer::await_requests` and `support`
// receives, all under the test's one deadline. No test sleeps or reads a
// clock.

/// The parent's durable kinds for the steer run, in order, pinned from a
/// real run: the spawn turn through its receipt, the message call with no
/// job records, the hello step ending the call's turn, the ending notice
/// while the delegate still runs, and the wake carrying its finish.
const STEER_PARENT_START: &[&str] = &[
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
const STEER_PARENT_SPAWN: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
];
const STEER_PARENT_MESSAGE: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
];
const STEER_PARENT_NOTICE: &[&str] = &[
    "assistant_message_completed",
    "turn_completed",
    "turn_started",
    "step_started",
    "jobs_pending_notified",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const STEER_PARENT_FINISH: &[&str] = &[
    "turn_started",
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const STEER_PARENT_DURABLE_SEGMENTS: &[&[&str]] = &[
    STEER_PARENT_START,
    STEER_PARENT_SPAWN,
    STEER_PARENT_MESSAGE,
    STEER_PARENT_NOTICE,
    STEER_PARENT_FINISH,
];

#[test]
fn delegate_message_steers_a_running_delegate_at_its_next_step_boundary() {
    for missing_workspace in [false, true] {
        let setup = support::Setup::new();
        let _guard = arm(&setup);
        let workspace_root = fakes::TempDir::new("live-child");
        let workspace = workspace_root.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let spawn = if missing_workspace {
            function_call(
                "call_spawn",
                "delegate_spawn",
                &json!({"description":"scan", "prompt":"scan", "model":"fiber:pb/m", "workspace":workspace}),
            )
        } else {
            spawn_call("fiber:pb/m")
        };
        let parent = ProviderServer::start_responding(answering(
            support::stream(&[spawn]),
            text_reply("allow"),
            "call_message",
            |job| {
                support::stream(&[function_call(
                    "call_message",
                    "delegate_message",
                    &json!({"id": job, "message": MARK}),
                )])
            },
            support::hello(),
        ))
        .unwrap();
        parent.hold();
        let child =
            ProviderServer::start([text_reply("first"), text_reply("after-steer")]).unwrap();
        child.hold();
        providers(&setup, &parent, &child);
        standing_allow(&setup);
        slow_idle(&setup);

        let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
        assert!(
            parent.await_requests(1, setup.deadline),
            "the spawn call was requested"
        );
        parent.release_one();
        assert!(
            parent.await_requests(2, setup.deadline),
            "the verdict was requested"
        );
        parent.release_one();
        assert!(
            child.await_requests(1, setup.deadline),
            "the delegate's first step is in flight"
        );
        if missing_workspace {
            fs::rename(&workspace, workspace.with_extension("moved")).unwrap();
        }
        parent.release();
        // The delta proves the steer reached the delegate's inbox: the probe
        // is answered once the delegate's reader queued the message, and the
        // steer joins at the step boundary after the released reply. A held
        // stream is no admission point, so the run is released only after it.
        let mut job = String::new();
        running.wait_line("the queued delta", |line| {
            if line["kind"] == "delegate_started" {
                job = line["payload"]["job_id"].as_str().unwrap().to_owned();
            }
            !job.is_empty()
                && line["kind"] == "tool_call_delta"
                && line["payload"]["text"].as_str()
                    == Some(&format!(
                        "Queued for delegate {job}; it joins at the delegate's next step boundary."
                    ))
        });
        if missing_workspace {
            fs::rename(workspace.with_extension("moved"), &workspace).unwrap();
        }
        child.release_one();
        assert!(
            child.await_requests(2, setup.deadline),
            "the delegate's second model call after the steer"
        );
        let mut ended = 0;
        running.wait_line("the call's and ending notice's turn ends", |line| {
            ended += usize::from(line["kind"] == "turn_completed");
            ended == 2
        });
        child.release();
        let (status, lines, stderr) = running.wait();
        assert_eq!(status.code(), Some(0), "stderr: {stderr}");

        assert!(!job.is_empty(), "the run started a delegate");
        let bodies: Vec<String> = child
            .requests()
            .iter()
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect();
        // `docs/delegates.md`, "Talking to a delegate": steering joins the next step;
        // `docs/loop.md`, "One step": each fixture tool reply takes one further request.
        assert_eq!(bodies.len(), 2, "{bodies:?}");
        assert!(
            !bodies[0].contains(MARK),
            "the first call predates the steer"
        );
        assert!(bodies[1].contains(MARK), "the steer joined the next call");
        let delegate_id = lines
            .iter()
            .find(|line| line["kind"] == "delegate_started")
            .unwrap()["payload"]["delegate_session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let sessions = if missing_workspace {
            log::sessions_dir(&setup.home(), &worktree::project(&workspace))
        } else {
            ask_sessions(&setup)
        };
        let child_lines = read_lines(&sessions.join(&delegate_id).join("events.jsonl"));
        // `docs/events.md`, "Kinds", defines these lines; cross-trigger order
        // is open, so the durable lines are asserted as a multiset.
        support::assert_kinds_multiset(
            &durable_lines(&child_lines),
            &DELEGATE_DURABLE_SEGMENTS.concat(),
            &[],
            None,
            COUNT_DOC,
        );
        let applied = one(&child_lines, "steering_applied");
        assert_eq!(applied["source"], "driver");
        assert!(
            serde_json::to_string(&applied["content"])
                .unwrap()
                .contains(MARK),
            "{applied}"
        );
        let completed = completed_for(&lines, "delegate_message");
        assert_eq!(completed["payload"]["status"], "completed");
        assert_eq!(
            completed["payload"]["content"][0]["text"],
            format!(
                "Steered delegate {job}: the message joins its turn at its next step boundary."
            )
        );
        let action = completed["action_id"].as_str().unwrap();
        let started = lines
            .iter()
            .find(|line| line["kind"] == "tool_call_started" && line["action_id"] == action)
            .unwrap();
        assert_eq!(started["payload"]["effects"], json!(["executes"]));
        assert_eq!(started["payload"]["reversible"], false);
        assert!(
            started["payload"]
                .get("always_reviewed")
                .is_none_or(|flag| flag == &json!(true)),
            "{started}"
        );
        let resolved = lines
            .iter()
            .find(|line| line["kind"] == "permission_resolved" && line["action_id"] == action)
            .unwrap();
        assert_eq!(resolved["payload"]["decided_by"], "reviewer");
        for kind in ["job_started", "job_completed"] {
            let found: Vec<&Value> = lines.iter().filter(|line| line["kind"] == kind).collect();
            // `docs/delegates.md`, "Identity and resume": one start/completion per run.
            assert_eq!(found.len(), 1, "{kind} wrote {:?}", owned_kinds(&lines));
            assert_eq!(found[0]["payload"]["job_id"], job.as_str());
        }
        let finished = one(&lines, "delegate_finished");
        assert_eq!(finished["text"], "after-steer");
        // `docs/events.md`, "Kinds", defines these lines; cross-trigger order
        // is open, so the durable lines are asserted as a multiset.
        support::assert_kinds_multiset(
            &durable_lines(&without_copies(&lines)),
            &STEER_PARENT_DURABLE_SEGMENTS.concat(),
            &[],
            None,
            COUNT_DOC,
        );
    }
}

/// The resume message carried to the delegate's second run: unique to it,
/// so its absence from the first run proves the blank call started
/// nothing.
const RESUME_MARK: &str = "resume-marker-9d2b4e77";

/// The resumed run's child durable kinds, in order: one `session_started`,
/// then the resumed run's lines, with no second `session_started` and no
/// `opening_message`.
const RESUMED_CHILD_REPLY: &[&str] = &[
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const RESUMED_CHILD_EXIT: &[&str] = &["fiber_exited"];
const RESUMED_CHILD_DURABLE_SEGMENTS: &[&[&str]] = &[RESUMED_CHILD_REPLY, RESUMED_CHILD_EXIT];

/// The parent's durable kinds for the resume run, in order, pinned from a
/// real run: the spawn turn and the ending notice, the wake turn carrying
/// the blank call's refusal and the resume, the run's own wake, and the
/// exit. One `jobs_pending_notified`: the ending notice fires once per
/// process, so the resume's wake turn carries none.
const RESUME_PARENT_START: &[&str] = &[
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
const RESUME_PARENT_FIRST_RUN: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
];
const RESUME_PARENT_NOTICE: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "turn_started",
    "step_started",
    "jobs_pending_notified",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const RESUME_PARENT_FINISH: &[&str] = &[
    "turn_completed",
    "turn_started",
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
];
const RESUME_PARENT_BLANK_CALL: &[&str] = &[
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
];
const RESUME_PARENT_SECOND_RUN: &[&str] = &[
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const RESUME_PARENT_EXIT: &[&str] = &[
    "turn_started",
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const RESUME_PARENT_DURABLE_SEGMENTS: &[&[&str]] = &[
    RESUME_PARENT_START,
    RESUME_PARENT_FIRST_RUN,
    RESUME_PARENT_NOTICE,
    RESUME_PARENT_FINISH,
    RESUME_PARENT_BLANK_CALL,
    RESUME_PARENT_SECOND_RUN,
    RESUME_PARENT_EXIT,
];

#[test]
fn delegate_resume_recovers_the_childs_workspace_in_another_project() {
    for mode in [
        "kept",
        "removed-clean",
        "removed-dirty",
        "missing-repository",
        "no-record-missing",
        "no-record-missing-git-subworkspace",
    ] {
        let setup = support::Setup::new();
        let _guard = arm(&setup);
        support::git(setup.deadline, setup.root.path(), &["init"]);
        support::git(
            setup.deadline,
            setup.root.path(),
            &["commit", "--allow-empty", "-m", "parent"],
        );
        let selected_root = fakes::TempDir::new("selected-project");
        let repository = selected_root.path().join("repository");
        fs::create_dir(&repository).unwrap();
        let isolated = !mode.starts_with("no-record-missing");
        if isolated || mode == "no-record-missing-git-subworkspace" {
            support::git(setup.deadline, &repository, &["init"]);
            support::git(
                setup.deadline,
                &repository,
                &["commit", "--allow-empty", "-m", "child"],
            );
        }
        let workspace = if mode == "no-record-missing-git-subworkspace" {
            let path = repository.join("subworkspace");
            fs::create_dir(&path).unwrap();
            path
        } else {
            repository.clone()
        };
        let sessions = log::sessions_dir(&setup.home(), &worktree::project(&workspace));
        let worktrees = sessions.parent().unwrap().join("worktrees");
        let selected = workspace.clone();
        let selected_repository = repository.clone();
        let selected_worktrees = worktrees.clone();
        let deadline = setup.deadline;
        let parent = ProviderServer::start_responding(move |request: &Request| {
            let text = String::from_utf8_lossy(&request.body);
            if !text.contains(r#""name":"delegate_spawn""#) { return text_reply("allow"); }
            if text.contains("call_resume") { return support::hello(); }
            if text.contains("run-one-done") {
                if mode.starts_with("removed") || mode == "missing-repository" {
                    assert!(!fs::read_dir(&selected_worktrees).unwrap().any(|entry| entry.unwrap().path().is_dir()), "the first clean run removed its worktree");
                    support::git(deadline, &selected, &["commit", "--allow-empty", "-m", "new HEAD"]);
                }
                if mode == "missing-repository" || mode.starts_with("no-record-missing") {
                    fs::rename(&selected_repository, selected_repository.with_extension("moved")).unwrap();
                }
                return support::stream(&[function_call("call_resume", "delegate_message", &json!({"id":job_id(&text), "message":RESUME_MARK}))]);
            }
            if text.contains("Started delegate") { return support::hello(); }
            support::stream(&[function_call("call_spawn", "delegate_spawn", &json!({"description":"scan", "prompt":"scan child", "model":"fiber:pb/m", "workspace":selected, "isolation":if isolated {"worktree"} else {"none"}}))])
        }).unwrap();
        let child_worktrees = worktrees.clone();
        let child_repository = workspace;
        let child = ProviderServer::start_responding(move |request: &Request| {
            let resumed = String::from_utf8_lossy(&request.body).contains(RESUME_MARK);
            let path = if isolated {
                fs::read_dir(&child_worktrees)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|path| path.is_dir())
                    .unwrap()
            } else {
                child_repository.clone()
            };
            if mode == "kept"
                || mode.starts_with("no-record-missing")
                || (resumed && mode == "removed-dirty")
            {
                fs::write(path.join("kept.txt"), "dirty fixture").unwrap();
            }
            if resumed && mode.starts_with("removed") {
                assert_eq!(
                    support::git(deadline, &path, &["rev-parse", "HEAD"]),
                    support::git(deadline, &child_repository, &["rev-parse", "HEAD"])
                );
            }
            text_reply(if resumed {
                "run-two-done"
            } else {
                "run-one-done"
            })
        })
        .unwrap();
        child.hold();
        providers(&setup, &parent, &child);
        standing_allow(&setup);
        slow_idle(&setup);
        let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
        let mut ended = 0;
        running.wait_line("initial parent turns finish", |line| {
            ended += usize::from(line["kind"] == "turn_completed");
            ended == 2
        });
        child.release_one();
        let fails = mode == "missing-repository" || mode.starts_with("no-record-missing");
        let requested = fails || child.await_requests(2, setup.deadline);
        child.release();
        assert!(requested, "{mode}: the resumed child's request");
        let (status, lines, stderr) = running.wait();
        assert_eq!(status.code(), Some(0), "{mode}: {stderr}");
        let started = &lines
            .iter()
            .find(|line| line["kind"] == "delegate_started")
            .unwrap()["payload"];
        let child_id = started["delegate_session_id"].as_str().unwrap();
        let path = PathBuf::from(started["workspace"].as_str().unwrap());
        let child_lines = read_lines(&sessions.join(child_id).join("events.jsonl"));
        let completed = completed_for(&lines, "delegate_message");
        if fails {
            assert_eq!(
                completed["payload"]["error"]["code"], "io_failed",
                "{mode}: {completed}"
            );
            assert!(
                completed["payload"]["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(path.to_str().unwrap())
            );
            if mode == "missing-repository" {
                assert!(
                    completed["payload"]["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains(repository.join(".git").to_str().unwrap())
                );
            }
            // `docs/delegates.md`, "Worktrees": missing workspace fails before launch;
            // `docs/events.md`, "`fiber_started`": one line per process, not per message.
            assert_eq!(child.requests().len(), 1);
            assert_eq!(
                child_lines
                    .iter()
                    .filter(|line| line["kind"] == "fiber_started")
                    .count(),
                1
            );
        } else {
            assert_eq!(
                completed["payload"]["status"], "completed",
                "{mode}: {completed}"
            );
            // `docs/delegates.md`, "Identity and resume": resume continues the session;
            // `docs/loop.md`, "One step": each text-only fixture reply ends its run.
            assert_eq!(child.requests().len(), 2);
            let process_starts: Vec<_> = child_lines
                .iter()
                .filter(|line| line["kind"] == "fiber_started")
                .collect();
            // `docs/events.md`, "`fiber_started`": one per process; resume starts a new run
            // (`docs/delegates.md`, "Identity and resume" and "Lifetime").
            assert_eq!(process_starts.len(), 2, "{mode}");
            assert_eq!(
                one(&child_lines, "session_started")["workspace"],
                started["workspace"]
            );
            let seqs: Vec<_> = child_lines
                .iter()
                .map(|line| line["seq"].as_u64().unwrap())
                .collect();
            // `docs/events.md`, "The envelope": seq is contiguous, never reset or reused.
            assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]), "{seqs:?}");
            for kind in [
                "job_started",
                "delegate_started",
                "job_completed",
                "delegate_finished",
            ] {
                let records: Vec<_> = lines.iter().filter(|line| line["kind"] == kind).collect();
                // `docs/delegates.md`, "Identity and resume" and "Events": one pair
                // of job/delegate start and finish lines per run.
                assert_eq!(records.len(), 2, "{mode}: {kind}");
                assert!(
                    records
                        .iter()
                        .all(|record| record["payload"]["job_id"] == started["job_id"])
                );
            }
            assert_eq!(
                path.exists(),
                mode != "removed-clean",
                "{mode}: cleanup follows session rules"
            );
            let finishes: Vec<_> = lines
                .iter()
                .filter(|line| line["kind"] == "delegate_finished")
                .collect();
            assert_eq!(
                finishes[1]["payload"]["worktree"]["path"],
                started["worktree"]["path"]
            );
        }
    }
}

#[test]
fn delegate_message_resumes_a_finished_delegate_as_a_second_run_of_the_same_job() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(|request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("run-two-done") {
            return support::hello();
        }
        if text.contains("Resumed delegate") {
            return support::hello();
        }
        if text.contains("must not be empty") {
            let job = job_id(&text);
            return support::stream(&[function_call(
                "call_resume",
                "delegate_message",
                &json!({"id": job, "message": RESUME_MARK}),
            )]);
        }
        if text.contains("run-one-done") {
            let job = job_id(&text);
            return support::stream(&[function_call(
                "call_blank",
                "delegate_message",
                &json!({"id": job, "message": " \n\t"}),
            )]);
        }
        if text.contains("Started delegate") {
            return support::hello();
        }
        support::stream(&[spawn_call("fiber:pb/m")])
    })
    .unwrap();
    let child =
        ProviderServer::start([text_reply("run-one-done"), text_reply("run-two-done")]).unwrap();
    child.hold();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    set_reviewer_enabled(&setup, false);
    slow_idle(&setup);

    let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let mut ended = 0;
    running.wait_line("the spawn and ending notice's turn ends", |line| {
        ended += usize::from(line["kind"] == "turn_completed");
        ended == 2
    });
    assert!(
        child.await_requests(1, setup.deadline.start_wait()),
        "the first run's model call"
    );
    // The parent keeps its resolved setting when the home config changes.
    set_reviewer_enabled(&setup, true);
    child.release_one();
    assert!(
        child.await_requests(2, setup.deadline.start_wait()),
        "the resumed run's model call"
    );
    let mut re_ended = 0;
    running.wait_line("the wake turn's end", |line| {
        re_ended += usize::from(line["kind"] == "turn_completed");
        re_ended == 1
    });
    child.release();
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    let bodies: Vec<String> = child
        .requests()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(
        !bodies[0].contains(RESUME_MARK),
        "the blank call started nothing"
    );
    assert!(
        bodies[1].contains(RESUME_MARK),
        "the resume carried the message"
    );
    // The two message calls, in request order: the blank refusal, then
    // the resume.
    let requested: Vec<&Value> = lines
        .iter()
        .filter(|line| {
            line["kind"] == "tool_call_requested" && line["payload"]["name"] == "delegate_message"
        })
        .collect();
    assert_eq!(requested.len(), 2, "{:?}", owned_kinds(&lines));
    fn action_of(line: &Value) -> &str {
        line["action_id"].as_str().unwrap()
    }
    let blank_action = action_of(requested[0]);
    let resume_action = action_of(requested[1]);
    let completed = |action: &str| {
        lines
            .iter()
            .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
            .unwrap()
    };
    let blank_done = completed(blank_action);
    assert_eq!(blank_done["payload"]["status"], "failed");
    assert_eq!(blank_done["payload"]["error"]["code"], "invalid_arguments");
    assert_eq!(
        blank_done["payload"]["error"]["message"],
        "`message` must not be empty."
    );
    // One id for life: two runs of the same job, each writing its start
    // pair before its finish pair.
    let of_kind = |kind: &str| {
        lines
            .iter()
            .filter(|line| line["kind"] == kind)
            .collect::<Vec<&Value>>()
    };
    let job = of_kind("job_started")[0]["payload"]["job_id"]
        .as_str()
        .unwrap()
        .to_owned();
    for kind in [
        "job_started",
        "delegate_started",
        "delegate_finished",
        "job_completed",
    ] {
        let found = of_kind(kind);
        assert_eq!(found.len(), 2, "{kind} wrote {:?}", owned_kinds(&lines));
        for line in &found {
            assert_eq!(line["payload"]["job_id"], job.as_str());
        }
    }
    let run_kinds: Vec<&str> = lines
        .iter()
        .filter(|line| {
            matches!(
                line["kind"].as_str(),
                Some("job_started" | "delegate_started" | "delegate_finished" | "job_completed")
            )
        })
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        run_kinds,
        [
            "job_started",
            "delegate_started",
            "delegate_finished",
            "job_completed",
            "job_started",
            "delegate_started",
            "delegate_finished",
            "job_completed",
        ],
        "{run_kinds:?}"
    );
    // The resume is a new run of the same job: the resuming call's action
    // and turn on the second start pair, and the first run's description,
    // log and session carried over.
    let starts = of_kind("job_started");
    let run2 = starts[1];
    assert_eq!(run2["payload"]["tool"], "delegate_message");
    assert_eq!(
        run2["payload"]["description"],
        starts[0]["payload"]["description"]
    );
    assert_eq!(
        run2["payload"]["output_path"],
        starts[0]["payload"]["output_path"]
    );
    let resume_started = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_started" && line["action_id"] == resume_action)
        .unwrap();
    assert_eq!(run2["action_id"], resume_started["action_id"]);
    assert_eq!(run2["turn_id"], resume_started["turn_id"]);
    let delegates = of_kind("delegate_started");
    assert_eq!(delegates[1]["action_id"], resume_started["action_id"]);
    assert_eq!(delegates[1]["turn_id"], resume_started["turn_id"]);
    assert_eq!(
        delegates[1]["payload"]["delegate_session_id"],
        delegates[0]["payload"]["delegate_session_id"]
    );
    assert_eq!(
        delegates[1]["payload"]["model"],
        delegates[0]["payload"]["model"]
    );
    // The resume's start is queued and written through the call's run
    // before its answer: the start pair falls inside the call.
    let position = |wanted: &Value| lines.iter().position(|line| line == wanted).unwrap();
    let resume_done = completed(resume_action);
    assert!(position(resume_started) < position(run2));
    assert!(position(run2) < position(delegates[1]));
    assert!(position(delegates[1]) < position(resume_done));
    let run1_done = position(of_kind("job_completed")[0]);
    assert!(run1_done < position(requested[0]));
    assert_eq!(resume_done["payload"]["status"], "completed");
    assert_eq!(
        resume_done["payload"]["content"][0]["text"],
        format!(
            "Resumed delegate {job}. Its log is {}.",
            starts[0]["payload"]["output_path"].as_str().unwrap()
        )
    );
    let resume_resolved = lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved" && line["action_id"] == resume_action)
        .unwrap();
    assert_eq!(
        resume_resolved["payload"]["decided_by"],
        "reviewer_disabled"
    );
    let schema_request = parent
        .requests()
        .iter()
        .map(|request| serde_json::from_slice::<Value>(&request.body).unwrap())
        .find(|request| {
            request["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "delegate_message"))
        })
        .expect("the parent request declares delegate_message");
    assert_reviewer_schema(&schema_request, "delegate_message", None);
    // The delegate's log: one run, then the resumed run's lines, with the
    // message in the second turn's input and the second finish naming the
    // second reply.
    let delegate_id = delegates[0]["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child_lines = read_lines(&ask_sessions(&setup).join(&delegate_id).join("events.jsonl"));
    let mut expected = ROLE_CHILD_DURABLE_SEGMENTS.concat();
    let resumed_child = RESUMED_CHILD_DURABLE_SEGMENTS.concat();
    expected.extend(resumed_child);
    expected.extend(["reviewer_disabled"]);
    support::assert_kinds_multiset(
        &durable_lines(&child_lines),
        &expected,
        &[],
        None,
        COUNT_DOC,
    );
    let fibered: Vec<&Value> = child_lines
        .iter()
        .filter(|line| line["kind"] == "fiber_started")
        .collect();
    assert_eq!(fibered.len(), 2);
    assert_eq!(fibered[1]["payload"]["resumed"], true);
    assert_eq!(
        child_lines
            .iter()
            .filter(|line| line["kind"] == "reviewer_disabled")
            .count(),
        1,
        "resume preserves the original reviewer-off marker without writing a replacement"
    );
    let turns: Vec<&Value> = child_lines
        .iter()
        .filter(|line| line["kind"] == "turn_started")
        .collect();
    assert_eq!(turns.len(), 2);
    assert!(
        serde_json::to_string(&turns[1]["payload"]["input"])
            .unwrap()
            .contains(RESUME_MARK),
        "{}",
        turns[1]["payload"]["input"]
    );
    let finished = of_kind("delegate_finished");
    assert_eq!(finished[0]["payload"]["text"], "run-one-done");
    assert_eq!(finished[1]["payload"]["text"], "run-two-done");
    let mut expected = RESUME_PARENT_DURABLE_SEGMENTS.concat();
    expected.extend(["reviewer_disabled"]);
    // Reviewer-off resolves the three permission decisions without making
    // reviewer requests, so those requests add no usage records.
    for _ in 0..3 {
        let usage = expected
            .iter()
            .position(|kind| *kind == "usage_recorded")
            .expect("an expected usage record");
        expected.remove(usage);
    }
    support::assert_kinds_multiset(
        &durable_lines(&without_copies(&lines)),
        &expected,
        &[],
        None,
        COUNT_DOC,
    );
}

/// The parent's durable kinds for the unknown-job run, in order, pinned
/// from a real run: one step with two calls, the reviewer's verdict for
/// the message call, each call's start and completion in request order,
/// then the hello step and the exit.
const UNKNOWN_PARENT_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "tool_call_requested",
];
const UNKNOWN_PARENT_REFUSALS: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "tool_call_started",
    "tool_call_completed",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
];
const UNKNOWN_PARENT_EXIT: &[&str] = &[
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const UNKNOWN_PARENT_DURABLE_SEGMENTS: &[&[&str]] = &[
    UNKNOWN_PARENT_START,
    UNKNOWN_PARENT_REFUSALS,
    UNKNOWN_PARENT_EXIT,
];

#[test]
fn delegate_message_to_a_job_this_session_never_started_fails_as_jobs_does() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let missing = ::support::mint("j_");
    let missing_call = missing.clone();
    let parent = ProviderServer::start_responding(move |request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"jobs""#) {
            return text_reply("allow");
        }
        if text.contains("No job has id") {
            return support::hello();
        }
        support::stream(&[
            function_call(
                "call_wait",
                "jobs",
                &json!({"action": "wait", "job_id": missing_call.clone(), "timeout_ms": 1000}),
            ),
            function_call(
                "call_message",
                "delegate_message",
                &json!({"id": missing_call.clone(), "message": "hi"}),
            ),
        ])
    })
    .unwrap();
    let child = ProviderServer::start([]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);

    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    let missing_text = format!("No job has id `{missing}`.\n");
    let waited = completed_for(&lines, "jobs");
    let messaged = completed_for(&lines, "delegate_message");
    for done in [&waited, &messaged] {
        assert_eq!(done["payload"]["status"], "failed");
        assert_eq!(done["payload"]["error"]["code"], "invalid_arguments");
        assert_eq!(done["payload"]["content"][0]["text"], missing_text);
    }
    assert_eq!(
        waited["payload"]["error"]["message"],
        messaged["payload"]["error"]["message"]
    );
    assert!(
        lines
            .iter()
            .all(|line| line["kind"] != "job_started" && line["kind"] != "delegate_started"),
        "a refused message started nothing: {:?}",
        owned_kinds(&lines)
    );
    assert!(child.requests().is_empty());
    support::assert_kinds_multiset(
        &durable_lines(&lines),
        &UNKNOWN_PARENT_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
}

#[test]
fn a_depth_two_session_refuses_delegate_message() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(|request: &Request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body["tools"]
            .as_array()
            .is_none_or(|tools| tools.is_empty())
        {
            return text_reply("allow");
        }
        let input = body["input"].as_array().unwrap();
        if input
            .iter()
            .any(|item| item["type"] == "function_call_output")
        {
            support::hello()
        } else {
            support::stream(&[function_call(
                "call_message",
                "delegate_message",
                &json!({"id": "j_0123456789abcdef", "message": "hi"}),
            )])
        }
    })
    .unwrap();
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    let id = ::support::mint("s_");
    let parent_id = ::support::mint("s_");
    let job = ::support::mint("j_");
    let (mut running, lifeline) = Running::spawn_stdin(
        &setup,
        &[
            "session",
            "--id",
            &id,
            "--workspace",
            setup.root.path().to_str().unwrap(),
            "--prompt=delegate",
            "--parent",
            &parent_id,
            "--delegate-id",
            &job,
            "--depth",
            "2",
        ],
        Stdio::piped(),
    );
    running.wait_line("the depth-two session exits", |line| {
        line["kind"] == "fiber_exited"
    });
    drop(lifeline);
    let (status, _lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
    let lines = read_lines(&ask_sessions(&setup).join(&id).join("events.jsonl"));
    assert_depth_refusal(&lines, false, false, "delegate_message");
    let completed = completed_for(&lines, "delegate_message");
    assert_eq!(
        completed["payload"]["error"]["message"],
        "This delegate is at depth 2, the deepest a delegate can be, \
         so it cannot use `delegate_message`; do the work in this session."
    );
    assert!(child.requests().is_empty());
}

/// Runs one `ask` whose first reply spawns `model`: `roles` are configured
/// and `stored` stored for provider `pb`. Waits for the delegate to finish
/// and the session to exit, and returns the parent's lines with the child's
/// `preamble_built` payload.
fn delegate_child_preamble(model: &str, roles: &Value, stored: &[&str]) -> (Vec<Value>, Value) {
    delegate_child_preamble_layers(model, roles, None, None, false, stored)
}

fn delegate_child_preamble_layers(
    model: &str,
    roles: &Value,
    repository_roles: Option<&Value>,
    project_model: Option<&str>,
    run_model: bool,
    stored: &[&str],
) -> (Vec<Value>, Value) {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call(model)]),
        text_reply("allow"),
        support::hello(),
        support::hello(),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([text_reply("done")]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);
    for label in stored {
        config::store_credential(
            &setup.home(),
            "pb",
            label,
            &config::Secret::new(format!("{label}-key")),
        )
        .unwrap();
    }
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["roles"] = roles.clone();
    support::write_json(&path, &config);
    if let Some(repository_roles) = repository_roles {
        let repository = setup.root.path().join(".fiber/config.json");
        fs::create_dir_all(repository.parent().unwrap()).unwrap();
        support::write_json(&repository, &json!({"roles": repository_roles}));
    }
    if let Some(project_model) = project_model {
        let workspace = fs::canonicalize(setup.root.path()).unwrap();
        let key = log::project_key(&workspace);
        let project = setup.home().join("projects").join(key).join("config.json");
        support::write_json(
            &project,
            &json!({"roles": {"fast": {"model": project_model}}}),
        );
    }

    let mut args = vec!["ask"];
    if run_model {
        args.extend(["-c", "roles.fast.model=fiber:pb/m"]);
    }
    args.push("scan the tree");
    let mut running = Running::spawn(&setup, &args);
    running.wait_line("the delegate to finish", |line| {
        line["kind"] == "delegate_finished"
    });
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    let delegate = one(&lines, "delegate_started");
    let child_id = delegate["delegate_session_id"].as_str().unwrap();
    let child_lines = read_lines(&ask_sessions(&setup).join(child_id).join("events.jsonl"));
    let preamble = one(&child_lines, "preamble_built");
    (lines, preamble)
}

#[test]
fn a_delegate_started_with_a_role_runs_on_the_role_label() {
    let (lines, preamble) = delegate_child_preamble(
        "w",
        &json!({"w": {"model": "fiber:pb/m", "credential": "work"}}),
        &["work"],
    );
    // The child's session records the role's label, while the provider's
    // configured label is `default`.
    assert_eq!(preamble["credential"], "work");
    let completed = completed_for(&lines, "delegate_spawn");
    assert_eq!(completed["payload"]["status"], "completed");

    // A second spawn with a full reference records the configured label.
    let (lines, preamble) = delegate_child_preamble("fiber:pb/m", &json!({}), &[]);
    assert_eq!(preamble["credential"], "default");
    let completed = completed_for(&lines, "delegate_spawn");
    assert_eq!(completed["payload"]["status"], "completed");
}

fn credential_notice(lines: &[Value]) {
    let notice = lines
        .iter()
        .find(|line| line["kind"] == "notice" && line["payload"]["code"] == "config_key_ignored")
        .expect("repository credential notice");
    assert!(
        notice["payload"]["message"]
            .as_str()
            .unwrap()
            .contains("roles.\"fast\".credential")
    );
}

#[test]
fn repository_role_credential_does_not_reach_launch_over_project_model() {
    let (lines, preamble) = delegate_child_preamble_layers(
        "fast",
        &json!({}),
        Some(&json!({"fast": {"model": "fiber:pb/m", "credential": "work"}})),
        Some("fiber:pb/m"),
        false,
        &["work"],
    );
    // `docs/delegates.md`, "Events": `delegate_started` is written after
    // `job_started`, for each run.
    one(&lines, "delegate_started");
    assert_eq!(preamble["credential"], "default");
    credential_notice(&lines);
}

#[test]
fn repository_role_credential_does_not_reach_launch_over_run_model() {
    let (lines, preamble) = delegate_child_preamble_layers(
        "fast",
        &json!({}),
        Some(&json!({"fast": {"model": "fiber:pb/m", "credential": "work"}})),
        None,
        true,
        &["work"],
    );
    // `docs/delegates.md`, "Events": `delegate_started` is written after
    // `job_started`, for each run.
    one(&lines, "delegate_started");
    assert_eq!(preamble["credential"], "default");
    credential_notice(&lines);
}

#[test]
fn person_role_credential_survives_repository_object_model() {
    let (lines, preamble) = delegate_child_preamble_layers(
        "fast",
        &json!({"fast": {"model": "fiber:pb/m", "credential": "personal"}}),
        Some(&json!({"fast": {"model": "fiber:pb/m"}})),
        None,
        false,
        &["personal"],
    );
    // `docs/delegates.md`, "Events": `delegate_started` is written after
    // `job_started`, for each run.
    one(&lines, "delegate_started");
    assert_eq!(preamble["credential"], "personal");
    assert!(lines.iter().all(|line| {
        line["kind"] != "notice" || line["payload"]["code"] != "config_key_ignored"
    }));
}

/// A spawn with the session's own bare `provider/model` string, the form
/// the system prompt reports, starts the delegate on `fiber:provider/model`.
/// The child shares the parent's provider server, whose script answers in
/// arrival order: the hold past the receipt and the verdict keeps the
/// interleaved parent and child turns from racing the script.
#[test]
fn a_delegate_started_with_the_bare_session_model_runs() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call("pa/m")]),
        text_reply("allow"),
        support::hello(),
        support::hello(),
        support::hello(),
        text_reply("done"),
    ])
    .unwrap();
    parent.hold_from(3, fakes::deadline::BUDGET);
    let child = ProviderServer::start([support::hello()]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);

    let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
    running.wait_line("the spawn receipt", |line| {
        line["kind"] == "tool_call_completed"
    });
    // The receipt proves the first two answers went out, not that the
    // third call arrived: the hold parks it, and only its acknowledgement
    // releases the script. A missing third call fails here, naming the
    // wait, instead of racing the script silently.
    assert!(
        parent.await_requests(3, setup.deadline),
        "the third provider call is parked"
    );
    parent.release();
    running.wait_line("the delegate to finish", |line| {
        line["kind"] == "delegate_finished"
    });
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    let completed = completed_for(&lines, "delegate_spawn");
    assert_eq!(completed["payload"]["status"], "completed");
    one(&lines, "delegate_started");
}

#[test]
fn a_role_naming_a_missing_label_fails_the_spawn_with_credential_missing() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start([
        support::stream(&[spawn_call("w")]),
        text_reply("allow"),
        support::hello(),
    ])
    .unwrap();
    let child = ProviderServer::start([text_reply("unused")]).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);
    // `work` is stored, but the role names `gone`.
    config::store_credential(
        &setup.home(),
        "pb",
        "work",
        &config::Secret::new("work-key".to_owned()),
    )
    .unwrap();
    let path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["roles"] = json!({"w": {"model": "fiber:pb/m", "credential": "gone"}});
    support::write_json(&path, &config);

    let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
    running.wait_line("the refused spawn", |line| {
        line["kind"] == "tool_call_completed"
    });
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    let completed = completed_for(&lines, "delegate_spawn");
    assert_eq!(completed["payload"]["status"], "failed");
    assert_eq!(completed["payload"]["error"]["code"], "credential_missing");
    assert_eq!(
        completed["payload"]["error"]["message"],
        "`pb` has no credential label `gone`. The labels for `pb` are: default, work"
    );
    assert!(lines.iter().all(|line| line["kind"] != "delegate_started"));
    assert!(child.requests().is_empty());
}

/// The probe extension: its command calls `host.delegate` with an unknown
/// key under `pcall` and writes the raised code to its data directory.
const PROBE: &str = "fiber.command(\"probe\", { timeout = 8000, run = function()\n\
  local ok, err = pcall(host.delegate, { description = \"scan\", bogus = true }, { timeout = 5000, run = function() end })\n\
  local code = ok and \"started\" or err.code\n\
  host.fs.write(host.data_dir(\"machine\") .. \"/code\", code)\n\
  host.status(code)\n\
end })\n";

/// The code the probe wrote, once its command has run: the one directory
/// under `data/` is the probe's, whatever the slug rule spells it.
fn probe_code(setup: &support::Setup) -> Option<String> {
    let data = setup.home().join("data");
    let slug = fs::read_dir(&data)
        .ok()?
        .filter_map(|entry| entry.ok())
        .find(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))?
        .file_name();
    fs::read_to_string(data.join(slug).join("code")).ok()
}

/// `host.delegate` reaches the session's service in a new session and
/// again in a resumed one: an unknown key reads `invalid_arguments`, not
/// `closing`, and no child starts.
#[test]
fn an_extension_command_reaches_host_delegate_in_a_new_and_a_resumed_session() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let server = ProviderServer::start([support::hello(), support::hello()]).unwrap();
    setup.provider(&server);
    setup.lua("probe", PROBE);
    let id = ::support::mint("s_");
    // `--prompt` runs a turn, so the session counts as prompted and its
    // directory survives the close for the resume; the probe still runs
    // through the driver, beside the turn. A resume takes no prompt: only
    // a delegate resumes with one.
    for resume in [false, true] {
        let mut args = vec![];
        if resume {
            args.push("--resume");
        } else {
            args.extend(["--prompt", "say hi"]);
        }
        let mut running = setup.start_session(&id, &args);
        // A prompted session prints its first line before its socket is
        // bound, so the connect below would miss it: wait for the socket
        // and the load together, keeping every line for the drain `wait`
        // collects at the end.
        let mut loaded = false;
        for _ in 0..400 {
            if setup.socket(&id).exists() && loaded {
                break;
            }
            if let Ok(line) =
                fakes::Deadline::after(Duration::from_millis(100)).recv(&running.lines)
            {
                let value: Value = serde_json::from_str(&line).unwrap();
                loaded = loaded || value["kind"] == "extensions_loaded";
                running.first.push(line);
            }
        }
        assert!(loaded, "the session loads its extensions");
        let client = running.connect(&setup.socket(&id));
        send(
            &client,
            r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
        );
        send(
            &client,
            r#"{"id":"c_probe","command":"command","args":{"name":"probe"}}"#,
        );
        // The status arrives after the write in the command's run, so the
        // file it names reads the raised code with no poll.
        let _seen = until_session(&client, "the probe status", |line| {
            line["kind"] == "extension_ui" && line["payload"]["extension"] == "fiber.test/probe"
        });
        let code = probe_code(&setup);
        assert_eq!(code.as_deref(), Some("invalid_arguments"));
        send(&client, r#"{"id":"c_close","command":"close"}"#);
        let _tail = until_session_close(&client);
        drop(client);
        let (status, out, stderr) = running.wait();
        if code.is_none() {
            let kinds: Vec<_> = out
                .iter()
                .map(|line| line["kind"].as_str().unwrap_or("?"))
                .collect();
            eprintln!("KINDS: {kinds:?}\nSTDERR: {stderr}");
        }
        assert!(status.success(), "stderr: {stderr}");
        assert!(
            out.iter()
                .all(|line| line["kind"] != "delegate_started" && line["kind"] != "job_started"),
            "no child starts"
        );
        let data = setup.home().join("data");
        for entry in fs::read_dir(&data).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                fs::remove_file(entry.path().join("code")).unwrap();
            }
        }
    }
    // The new session's prompt turn, and nothing else: the resume runs no
    // turn, and no delegate child ran one of its own against the server.
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_finished_delegate_replays_its_transcript_to_a_full_subscribe() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(|request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("Started delegate") {
            return support::hello();
        }
        support::stream(&[spawn_call("fiber:pb/m")])
    })
    .unwrap();
    let child =
        ProviderServer::start_responding(|_: &Request| text_reply("the scan is done")).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);

    // The first wait: the delegate runs to completion and the parent
    // exits on its own.
    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    let done = one(&lines, "job_completed");
    assert_eq!(done["status"], "completed");
    let started = one(&lines, "delegate_started");
    let delegate = started["delegate_session_id"].as_str().unwrap().to_owned();
    let parent_id = lines[0]["session_id"].as_str().unwrap().to_owned();

    // The second wait: a `full` subscribe to the finished delegate
    // session replays its transcript from `session_started`.
    let hub_slot = Arc::new(Mutex::new(None));
    let (hub, _) = support::connect_hub(&setup, &hub_slot);
    let sub = support::subscribe_as(&hub, "c_dsub", &delegate);
    let fold = support::until_replayed(
        &hub,
        &sub,
        "the finished delegate's replayed fold",
        |line| {
            line.get("session_id").and_then(Value::as_str) == Some(delegate.as_str())
                && line["kind"] == "fiber_exited"
        },
    );
    let started_line = fold
        .iter()
        .find(|line| {
            line["kind"] == "session_started"
                && line.get("session_id").and_then(Value::as_str) == Some(delegate.as_str())
        })
        .unwrap_or_else(|| panic!("no session_started in {fold:?}"));
    assert_eq!(
        started_line["payload"]["parent"]["session_id"], parent_id,
        "{started_line}"
    );
    if let Some(proc) = hub_slot.lock().unwrap().take() {
        proc.kill_and_wait();
    }
}
/// A `fiber session` answering text on every model call: what a fork
/// child's one turn reads as.
fn fork_text(_request: &Request) -> Response {
    text_reply("forked hello")
}

/// Starts a fork child of `parent` directly, continuing `from` at `seq`:
/// the argv `command` builds for a `Fresh(Fork)` launch, with `stdin`.
fn start_fork_child(
    setup: &support::Setup,
    new: &str,
    from: &str,
    seq: u64,
    parent: &str,
    job: &str,
    stdin: Stdio,
) -> (Running, Option<std::process::ChildStdin>) {
    let seq = seq.to_string();
    let workspace = setup.workspace().to_str().unwrap().to_owned();
    Running::spawn_stdin(
        setup,
        &[
            "session",
            "--id",
            new,
            "--workspace",
            &workspace,
            "--prompt",
            "check it",
            "--forked-from",
            from,
            "--forked-seq",
            &seq,
            "--parent",
            parent,
            "--delegate-id",
            job,
            "--depth",
            "1",
        ],
        stdin,
    )
}

/// The new session holds no log: a fork that writes `session_started`
/// first fails this.
fn assert_no_fork_log(setup: &support::Setup, new: &str) {
    let log = sessions_in(&setup.home(), &setup.workspace())
        .join(new)
        .join("events.jsonl");
    assert!(
        !log.is_file(),
        "a fork that cannot start writes no session log"
    );
}

/// A parent session with one completed turn: the setup the fork tests
/// share, its armed watchdog guard, the responding providers that must
/// stay alive while the fork child runs, the parent id, its sessions
/// directory and its log lines. Both fork tests start from this parent
/// and then pick the seq they fork from.
struct ForkParent {
    setup: support::Setup,
    _guard: SessionGuard,
    _servers: (ProviderServer, ProviderServer),
    parent_id: String,
    sessions: PathBuf,
    parent_lines: Vec<Value>,
}

/// Starts the parent both fork tests share: one turn on `pa/m`, closed
/// once the turn completes, so the log holds a preamble before its last
/// line. A plain session idles after its turn, so this closes it once
/// the turn completes.
#[track_caller]
fn fork_parent() -> ForkParent {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(fork_text).unwrap();
    let child = ProviderServer::start_responding(fork_text).unwrap();
    providers(&setup, &parent, &child);
    let parent_id = ::support::mint("s_");
    let mut parent_running = Running::start(
        &setup,
        &parent_id,
        &["--model", "pa/m", "--prompt", "say hello"],
    );
    parent_running.wait_line("the parent's turn completes", |line| {
        line["kind"] == "turn_completed"
    });
    let client = parent_running.connect(&setup);
    support::subscribe_direct(&client);
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (parent_status, _, parent_stderr) = parent_running.wait();
    assert_eq!(parent_status.code(), Some(0), "{parent_stderr}");
    let sessions = sessions_in(&setup.home(), &setup.workspace());
    let parent_lines = read_lines(&sessions.join(&parent_id).join("events.jsonl"));
    ForkParent {
        setup,
        _guard,
        _servers: (parent, child),
        parent_id,
        sessions,
        parent_lines,
    }
}

#[test]
fn a_fork_child_that_cannot_start_fails_before_any_session_log() {
    let fork = fork_parent();
    let setup = &fork.setup;
    let parent_id = &fork.parent_id;
    let parent_lines = &fork.parent_lines;
    assert_eq!(parent_lines.first().unwrap()["kind"], "session_started");
    let first_seq = parent_lines.first().unwrap()["seq"].as_u64().unwrap();
    assert!(
        parent_lines
            .iter()
            .any(|line| line["kind"] == "preamble_built"),
        "the parent built its preamble"
    );
    // Case (a): `--forked-from` names a missing session.
    let missing = ::support::mint("s_");
    let new_a = ::support::mint("s_");
    let (failed_a, _) = start_fork_child(
        setup,
        &new_a,
        &missing,
        3,
        &missing,
        &::support::mint("j_"),
        Stdio::null(),
    );
    let (status, lines, stderr) = failed_a.wait();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert_eq!(
        one(&lines, "fiber_exited")["error"]["code"],
        "session_not_found",
        "{lines:?}"
    );
    assert_no_fork_log(setup, &new_a);
    // Case (b): `--forked-from` names a corrupt log.
    let corrupt = ::support::mint("s_");
    let corrupt_dir = fork.sessions.join(&corrupt);
    fs::create_dir_all(&corrupt_dir).unwrap();
    fs::write(corrupt_dir.join("events.jsonl"), "this is not a log line\n").unwrap();
    let new_b = ::support::mint("s_");
    let (failed_b, _) = start_fork_child(
        setup,
        &new_b,
        &corrupt,
        1,
        &corrupt,
        &::support::mint("j_"),
        Stdio::null(),
    );
    let (status, lines, stderr) = failed_b.wait();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert_eq!(
        one(&lines, "fiber_exited")["error"]["code"],
        "log_corrupt",
        "{lines:?}"
    );
    assert_no_fork_log(setup, &new_b);
    // Case (c): the point precedes any `preamble_built`, so there is no
    // build to fork from.
    let new_c = ::support::mint("s_");
    let (failed_c, _) = start_fork_child(
        setup,
        &new_c,
        parent_id,
        first_seq,
        parent_id,
        &::support::mint("j_"),
        Stdio::null(),
    );
    let (status, lines, stderr) = failed_c.wait();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert_eq!(
        one(&lines, "fiber_exited")["error"]["code"],
        "invalid_arguments",
        "{lines:?}"
    );
    assert_no_fork_log(setup, &new_c);
    // Case (d): the point's session directory cannot be listed at all.
    // A self-looping link fails the metadata read with an error other
    // than missing, so the failure is `io_failed`, not
    // `session_not_found`.
    let looped = ::support::mint("s_");
    let looped_link = fork.sessions.join(&looped);
    std::os::unix::fs::symlink(&looped_link, &looped_link).unwrap();
    let new_d = ::support::mint("s_");
    let (failed_d, _) = start_fork_child(
        setup,
        &new_d,
        &looped,
        1,
        &looped,
        &::support::mint("j_"),
        Stdio::null(),
    );
    let (status, lines, stderr) = failed_d.wait();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert_eq!(
        one(&lines, "fiber_exited")["error"]["code"],
        "io_failed",
        "{lines:?}"
    );
    assert_no_fork_log(setup, &new_d);
    // Case (e): a file where the point's session directory belongs is
    // no session either: `session_not_found`, as a missing one.
    let filed = ::support::mint("s_");
    fs::write(fork.sessions.join(&filed), "not a session\n").unwrap();
    let new_e = ::support::mint("s_");
    let (failed_e, _) = start_fork_child(
        setup,
        &new_e,
        &filed,
        1,
        &filed,
        &::support::mint("j_"),
        Stdio::null(),
    );
    let (status, lines, stderr) = failed_e.wait();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert_eq!(
        one(&lines, "fiber_exited")["error"]["code"],
        "session_not_found",
        "{lines:?}"
    );
    assert_no_fork_log(setup, &new_e);
}

#[test]
fn a_fork_child_of_a_worktree_parent_holds_the_shared_lock() {
    let fork = fork_parent();
    let setup = &fork.setup;
    let parent_id = &fork.parent_id;
    let parent_log = fork.sessions.join(parent_id).join("events.jsonl");
    let parent_lines = read_lines(&parent_log);
    let last_seq = parent_lines.last().unwrap()["seq"].as_u64().unwrap();
    // The parent ran in a worktree: its `session_started` names one at
    // a directory that exists, so the child can share it.
    let worktree = setup.root.path().join("wt");
    fs::create_dir(&worktree).unwrap();
    let text = fs::read_to_string(&parent_log).unwrap();
    let mut rewritten = String::new();
    for (index, line) in text.lines().enumerate() {
        if index == 0 {
            let mut first: Value = serde_json::from_str(line).unwrap();
            assert_eq!(first["kind"], "session_started");
            first["payload"]["worktree"] = json!({
                "path": worktree.to_str().unwrap(),
                "branch": "fork-test",
                "repository": setup.root.path().to_str().unwrap(),
            });
            rewritten.push_str(&serde_json::to_string(&first).unwrap());
        } else {
            rewritten.push_str(line);
        }
        rewritten.push('\n');
    }
    fs::write(&parent_log, rewritten).unwrap();
    // The lock file sits beside the worktree, as `doors` lays it out:
    // an exclusive take fails while a share is held, and succeeds
    // once every hold is dropped.
    let lock = worktree.with_file_name(format!(
        "{}.lock",
        worktree.file_name().unwrap().to_str().unwrap()
    ));
    let job = ::support::mint("j_");
    let new = ::support::mint("s_");
    // Stdin held open: it is the delegate's lifeline.
    let (mut running, lifeline) = start_fork_child(
        setup,
        &new,
        parent_id,
        last_seq,
        parent_id,
        &job,
        Stdio::piped(),
    );
    running.wait_line("the fork child starts", |line| {
        line["kind"] == "fiber_started"
    });
    let probe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    assert!(
        matches!(probe.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "an exclusive take fails while the child shares the worktree"
    );
    drop(probe);
    // The child names its parent and its point, and no rewind.
    let started = one(
        &read_lines(&fork.sessions.join(&new).join("events.jsonl")),
        "session_started",
    );
    assert_eq!(
        started["parent"],
        json!({"session_id": parent_id, "delegate_id": job})
    );
    assert_eq!(
        started["forked_from"],
        json!({"session_id": parent_id, "seq": last_seq})
    );
    assert!(started.get("rewind").is_none(), "{started}");
    assert_eq!(started["worktree"]["path"], worktree.to_str().unwrap());
    // Its run ended on its own: one turn and out, with no idle wait.
    running.wait_line("the fork child exits", |line| {
        line["kind"] == "fiber_exited"
    });
    drop(lifeline);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
    assert!(
        lines.iter().any(|line| line["kind"] == "turn_completed"),
        "the child ran its prompt as one turn: {:?}",
        lines.iter().map(|line| &line["kind"]).collect::<Vec<_>>()
    );
    // The lock releases with the child.
    let freed = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    assert!(
        freed.try_lock().is_ok(),
        "an exclusive take succeeds once the child has exited"
    );
}

/// The finished Delegates-card row: the `delegate_spawn` description the
/// scripted parent sends, with the finished glyph.
const FINISHED_ROW: &str = "✓ scan";
/// The delegate child's final message: what the replayed transcript shows.
const CHILD_TEXT: &str = "the scan is done";

/// The column where `needle` starts on `y`, matching the cells one by
/// one, so a wide cell before it changes nothing.
fn col_at(grid: &Grid, y: u16, needle: &str) -> u16 {
    let want: Vec<char> = needle.chars().collect();
    let (width, _) = grid.size();
    for x in 0..width {
        let mut ok = true;
        for (dx, want) in want.iter().enumerate() {
            let Some(xi) = x.checked_add(u16::try_from(dx).unwrap_or(u16::MAX)) else {
                ok = false;
                break;
            };
            if xi >= width || grid.cell(xi, y).symbol != want.to_string() {
                ok = false;
                break;
            }
        }
        if ok && !want.is_empty() {
            return x;
        }
    }
    panic!("{needle:?} on row {y}")
}

/// Whether `needle`'s row draws focused (reversed): the keyboard twin of
/// clicking the row.
fn row_focused(grid: &Grid, needle: &str) -> bool {
    let Some(y) = grid
        .rows
        .iter()
        .position(|row| row.contains(needle))
        .and_then(|y| u16::try_from(y).ok())
    else {
        return false;
    };
    let x = col_at(grid, y, needle);
    let len = u16::try_from(needle.chars().count()).unwrap_or(u16::MAX);
    (0..len).all(|dx| grid.cell(x + dx, y).inverse)
}

/// Tabs through navigate mode until `needle`'s row draws focused
/// (reversed), so Enter opens it: the keyboard twin of clicking the row.
/// Starting from the settled prior frame, Tab steps into the panel's first
/// stop, then Down walks the panel's stops top to bottom.
fn focus_row(run: &mut Run, needle: &str, mut grid: Grid) {
    let mut before = support::pty::reversed_cells(&grid);
    let mut mark = run.write(b"\t");
    grid = run.wait_screen(mark, "the panel takes focus", |grid| {
        row_focused(grid, needle) || support::pty::reversed_cells(grid) != before
    });
    for _ in 0..60 {
        if row_focused(&grid, needle) {
            return;
        }
        // Different focus stops can share a row, so compare the full focus
        // signature to notice a horizontal step as well as a row change.
        before = support::pty::reversed_cells(&grid);
        // Down steps to the next stop, holding at the panel's end.
        mark = run.write(b"\x1b[B");
        grid = run.wait_screen(mark, "focus steps down", |grid| {
            row_focused(grid, needle) || support::pty::reversed_cells(grid) != before
        });
    }
    panic!("{needle:?} never took focus in\n{}", grid.contents);
}

/// Quits the terminal: two interrupts and Enter, then the exit.
fn quit(run: Run) {
    let mut run = run;
    run.write(b"\x03\x03\r");
    let finished = run.wait();
    assert_eq!(finished.status.code(), Some(0));
}

#[test]
fn a_finished_delegate_opens_its_replayed_view_from_a_click_and_from_enter() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(|request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("Started delegate") {
            return support::hello();
        }
        support::stream(&[spawn_call("fiber:pb/m")])
    })
    .unwrap();
    let child = ProviderServer::start_responding(|_: &Request| text_reply(CHILD_TEXT)).unwrap();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    // The hub exits a second after its last client leaves, so the run's
    // wait sees it go; the session itself keeps its 30-minute default.
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "hub": {"idle_exit_ms": 1000}}),
    );

    let env: Vec<(&str, &str)> = [("FIBER_TEST_FAKE_KEY", "sk-test")]
        .into_iter()
        .chain(support::TRUECOLOUR)
        .collect();
    let hub = Arc::new(Mutex::new(None));
    let (feed, _) = support::connect_hub(&setup, &hub);
    feed.send(r#"{"id":"c_feed","command":"feed"}"#);
    support::recv_answer(&feed, "c_feed", "the registered status feed");
    let mut run = Run::spawn(&setup, 160, 48, &[], &env);
    run.ready();
    let scan_mark = run.write(b"scan the tree\r");
    // The final parent summary carries the last usage that can move the panel.
    support::until(&feed, "the final idle parent summary", |line| {
        line["kind"] == "session_status"
            && line["payload"]["parent"].is_null()
            && line["payload"]["state"] == "idle"
            && line["payload"]["turns"] == 2
            && line["payload"]["delegates"] == 0
    });
    // The delegate runs to completion; finished rows start folded.
    run.wait_screen(
        scan_mark,
        "the final summary and folded row rendered",
        |grid| {
            grid.contents.contains("1 finished ▸")
                && grid.contents.contains("Hello.")
                && grid.rows.iter().any(|row| {
                    row.contains("tokens in / out") && row.trim_end().ends_with("10 / 3")
                })
        },
    );
    let fold_mark = run.click_where("the finished delegates fold", |grid| {
        grid.text_at("1 finished ▸")
    });
    run.wait_screen(fold_mark, "the finished delegate row", |grid| {
        grid.contents.contains(FINISHED_ROW)
    });
    // The click path: the finished Delegates-card row opens the replayed
    // transcript, not the parent's conversation.
    let open_mark = run.click_where("the finished delegate row", |grid| {
        grid.text_at(FINISHED_ROW)
    });
    run.wait_screen(open_mark, "the replayed delegate view", |grid| {
        grid.contents.contains("› ◆ scan") && grid.contents.contains(CHILD_TEXT)
    });
    let return_mark = run.write(b"\x1b[27u");
    let conversation = run.wait_screen(return_mark, "the conversation back", |grid| {
        grid.contents.contains(FINISHED_ROW) && !grid.contents.contains(CHILD_TEXT)
    });
    // The keyboard path: Shift+Tab focuses the newest conversation item,
    // then Tab enters the panel and Down walks its stops. Each key's wait
    // sees that key's focus transition before the next key is sent.
    let before = support::pty::reversed_cells(&conversation);
    let shift_tab_mark = run.write(b"\x1b[Z");
    let focused_conversation = run.wait_screen(
        shift_tab_mark,
        "the newest conversation item takes focus",
        |grid| support::pty::reversed_cells(grid) != before,
    );
    focus_row(&mut run, FINISHED_ROW, focused_conversation);
    let enter_mark = run.write(b"\r");
    run.wait_screen(enter_mark, "the replayed transcript again", |grid| {
        grid.contents.contains(CHILD_TEXT)
    });
    // Esc returns to the conversation before quitting: the first Esc
    // clears the navigate focus the Enter path leaves, the second
    // closes the view.
    let return_mark = run.write(b"\x1b[27u\x1b[27u");
    run.wait_screen(return_mark, "the conversation back again", |grid| {
        grid.contents.contains(FINISHED_ROW) && !grid.contents.contains(CHILD_TEXT)
    });
    drop(feed);
    quit(run);
    let hub = hub.lock().unwrap().take().expect("the starter ran");
    hub.wait();
}
/// A `delegate_spawn` call starting scan `name` on `model`: one per
/// delegate, each with its own call id and description.
fn spawn_scan(name: &str, model: &str) -> Value {
    function_call(
        &format!("call_{name}"),
        "delegate_spawn",
        &json!({"description": format!("scan {name}"), "prompt": format!("run scan {name}"), "model": model}),
    )
}

fn delegates_list_header(grid: &Grid) -> bool {
    grid.rows
        .first()
        .is_some_and(|row| row.contains("Delegates") && row.contains("/delegates"))
}

#[test]
fn delegates_view_lists_every_delegate_and_opens_from_enter() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    // A gate per child model: every child holds its model answer until
    // the test releases that model's gate, so nothing finishes before the
    // running assertions run, and the test can finish the early pair
    // while still holding the late one. Every wait below still ends on a
    // grid predicate with its own deadline, never on a gate.
    // The test owns both release senders: dropping one releases every
    // holder on its gate at once, and a failure before a release drops
    // them too, so the servers can always shut down instead of hanging a
    // responder (`docs/testing.md`, "Waits and timeouts").
    let (release_early, release_early_rx) = mpsc::channel::<()>();
    let release_early_rx = Arc::new(Mutex::new(release_early_rx));
    let early_gate = Arc::clone(&release_early_rx);
    let (release_late, release_late_rx) = mpsc::channel::<()>();
    let release_late_rx = Arc::new(Mutex::new(release_late_rx));
    let late_gate = Arc::clone(&release_late_rx);
    // A late arrival announces itself: the test drops the early gate only
    // after one late child request reaches its server, while that server's
    // gate stays shut. Arrival plus a shut gate proves the late pair
    // cannot finish before the early pair does; no signal claims a parked
    // state (`docs/code-quality.md`, "What a reviewer checks").
    let (arrived_tx, arrived_rx) = mpsc::channel::<()>();
    // The parent spawns four delegates from one reply, exactly once: a
    // later request echoing the calls answers over, never respawns.
    let spawned = Arc::new(AtomicBool::new(false));
    let parent = ProviderServer::start_responding(move |request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("Started delegate") {
            return support::hello();
        }
        if spawned.swap(true, Ordering::SeqCst) {
            return support::hello();
        }
        support::stream(&[
            spawn_scan("one", "fiber:pb/m"),
            spawn_scan("two", "fiber:pb/m"),
            spawn_scan("three", "fiber:pc/m"),
            spawn_scan("four", "fiber:pc/m"),
        ])
    })
    .unwrap();
    // Responders run one at a time in request order, without the server's
    // state lock. The first late callback waits on gate.recv(); it has no
    // separate deadline because this test owns release_late, which its
    // WAITS-bounded flow drops explicitly or on unwind after child shutdown
    // (bounded by SHUTDOWN_WITHIN). The other late child queues for its turn;
    // RESPONDER_TURN_WAIT is derived as WAITS + SHUTDOWN_WITHIN + 8 seconds,
    // not queued behind the state lock.
    let child_early = ProviderServer::start_responding(move |_: &Request| {
        // Held until the test drops the early sender: no deadline of
        // its own. The grid waits below bound the test, and the dropped
        // sender releases every holder at once.
        let gate = early_gate.lock().unwrap();
        let _released = gate.recv();
        text_reply(CHILD_TEXT)
    })
    .unwrap();
    let child_late = ProviderServer::start_responding(move |_: &Request| {
        // Arrival, announced after the state it names: serve() records the
        // request before the responder runs, and the shut gate below is
        // what holds the late pair. The receiver outlives the servers, so
        // this never fails: a failure is the test's, as the module header
        // allows.
        arrived_tx.send(()).unwrap();
        let gate = late_gate.lock().unwrap();
        let _released = gate.recv();
        text_reply(CHILD_TEXT)
    })
    .unwrap();
    providers(&setup, &parent, &child_early);
    install_url(
        &setup,
        "pc",
        &child_late.url(),
        "openai-responses",
        &json!({}),
        None,
    );
    standing_allow(&setup);
    // The hub exits a second after its last client leaves, so the run's
    // wait sees it go; the session itself keeps its 30-minute default.
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "hub": {"idle_exit_ms": 1000}}),
    );

    let env: Vec<(&str, &str)> = [("FIBER_TEST_FAKE_KEY", "sk-test")]
        .into_iter()
        .chain(support::TRUECOLOUR)
        .collect();
    // 120x10 is the smallest size the terminal draws: the list viewport
    // stays under eight rows, so four delegates scroll.
    let mut run = Run::spawn(&setup, 120, 10, &[], &env);
    run.ready();
    let scans_mark = run.write(b"start the scans\r");
    // The session spawns all four delegates first: Enter during the turn
    // would steer it instead of dispatching the command.
    // The announcement prints when the fourth delegate spawns, before the
    // turn's completion rows push it off the shorter viewport: catch each
    // proof on its own frame instead of demanding both on one grid.
    run.wait_screen(scans_mark, "the four spawned delegates", |grid| {
        grid.contents.contains("Started 4 delegates")
    });
    run.wait_screen(scans_mark, "the finished turn", |grid| {
        grid.contents.contains("completed ·")
    });
    // The view opens over four running delegates: the gates hold every
    // child, so each row still spins.
    let list_mark = run.write(b"/delegates\r");
    let grid = run.wait_screen(list_mark, "the running delegates", |grid| {
        delegates_list_header(grid)
            && grid.contents.contains("scan one")
            && !grid.contents.contains("✓ scan one")
    });
    // The shorter viewport hides the third delegate below the fold: walk
    // focus down until the viewport follows it into view to prove it
    // runs, then walk back up the same number of rows to restore the
    // navigation start for the six Downs below.
    let mut prev = grid.contents;
    let mut downs = 0;
    while downs < 6 && !prev.contains("scan three") {
        let movement_mark = run.write(b"\x1b[B");
        downs += 1;
        prev = run
            .wait_screen(movement_mark, "scrolling the delegate list down", |next| {
                next.contents != prev
            })
            .contents;
    }
    let grid = run.wait_screen(list_mark, "the third running delegate", |grid| {
        delegates_list_header(grid)
            && grid.contents.contains("scan three")
            && !grid.contents.contains("✓ scan three")
    });
    let mut prev = grid.contents;
    for _ in 0..downs {
        let movement_mark = run.write(b"\x1b[A");
        prev = run
            .wait_screen(movement_mark, "scrolling the delegate list up", |next| {
                next.contents != prev
            })
            .contents;
    }
    let grid = run.wait_screen(list_mark, "the first delegate back on top", |grid| {
        delegates_list_header(grid)
            && grid.contents.contains("scan one")
            && !grid.contents.contains("✓ scan one")
    });
    assert!(grid.contents.contains("Delegates"), "{}", grid.contents);
    assert!(
        !grid.contents.contains("Running delegates"),
        "{}",
        grid.contents
    );
    assert!(
        !grid.contents.contains("Nothing running."),
        "{}",
        grid.contents
    );
    // Two rows per delegate (`docs/tui.md`, "The panel"): six Downs reach
    // the fourth delegate's first row, scrolling the first delegate's
    // first row out (`docs/tui.md`, "Swapped views").
    let scroll_mark = run.write(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B");
    let grid = run.wait_screen(scroll_mark, "the fourth delegate scrolled in", |grid| {
        delegates_list_header(grid)
            && grid.contents.contains("scan four")
            && !grid.contents.contains("scan one")
    });
    assert!(
        grid.contents.contains("scan four") && !grid.contents.contains("✓ scan four"),
        "{}",
        grid.contents
    );
    // Enter opens the fourth delegate's live view.
    let view_mark = run.write(b"\r");
    run.wait_screen(view_mark, "the fourth delegate's view", |grid| {
        grid.rows
            .first()
            .is_some_and(|row| row.contains("Delegate") && row.contains("scan four"))
    });
    // Esc returns to the conversation: the breadcrumb is gone.
    let return_mark = run.write(b"\x1b[27u");
    run.wait_screen(return_mark, "the conversation back", |grid| {
        grid.rows
            .first()
            .is_some_and(|row| !row.contains("Delegate"))
    });
    // A late child reached its model server while that gate stays shut:
    // the partial completion below is forced, not raced. The late pair
    // cannot finish before its release, which waits further below.
    Deadline::after(Duration::from_secs(20))
        .recv_or_fail(&arrived_rx, "a late delegate reached its model call");
    // Release the early pair: scans one and two finish while three and
    // four still run.
    drop(release_early);
    // The reopened view lists the running scan first: running delegates
    // precede finished ones in start order (`docs/tui.md`,
    // "Swapped views"). The old wait stopped here and pressed Enter, opening
    // the running scan's live view instead of a replay (#3490). The
    // small viewport shows three delegates, so this wait pins only a
    // running late row with no early row still running, plus a finished
    // one; the all-four wait below runs at replay size.
    let reopen_mark = run.write(b"/delegates\r");
    // Either late scan may sort first and either early scan may finish
    // first: running sorts in start order, never spawn-call order, so the
    // wait names no scan. Both early scans finished leaves no early row
    // still running, so the first running row below is observed, then
    // checked against the late pair.
    // The reopened list is longer than the shorter viewport, so grow it
    // before pinning the mixed frame: the small-viewport scroll proof
    // above already ran, and the replay below grows it anyway.
    run.resize(120, 32);
    run.wait_screen(
        reopen_mark,
        "the reopened delegates at replay size",
        |grid| delegates_list_header(grid) && grid.rows.len() == 32,
    );
    let grid = run.wait_screen(reopen_mark, "the partial delegates list", |grid| {
        delegates_list_header(grid)
            && ((grid.contents.contains("scan three") && !grid.contents.contains("✓ scan three"))
                || (grid.contents.contains("scan four") && !grid.contents.contains("✓ scan four")))
            && !(grid.contents.contains("scan one") && !grid.contents.contains("✓ scan one"))
            && !(grid.contents.contains("scan two") && !grid.contents.contains("✓ scan two"))
            && grid.contents.contains("✓ scan")
    });
    // An unfinished late scan stays first while the finished rows sit
    // below it: Enter here would open the running scan, not the first
    // replay. Rows match by containment: a clipped viewport marks its
    // first column with an overflow glyph, so the marker is not always
    // first.
    let running = grid
        .rows
        .iter()
        .position(|row| row.contains("scan") && !row.contains("✓"));
    let finished = grid.rows.iter().position(|row| row.contains("✓ scan"));
    let (Some(running), Some(finished)) = (running, finished) else {
        panic!("a running scan above finished ones in\n{}", grid.contents);
    };
    assert!(
        running < finished,
        "a running scan above finished ones in\n{}",
        grid.contents
    );
    // The observed first running row is a late scan: with no early row
    // still running, only three or four can run, and only one or two can
    // sit finished below.
    let running_row = &grid.rows[running];
    assert!(
        running_row.contains("scan three") || running_row.contains("scan four"),
        "a late scan above finished ones in\n{}",
        grid.contents
    );
    // Release the late pair: every delegate now runs to completion.
    drop(release_late);
    // The taller delegate header leaves no transcript row at this
    // height: grow the viewport before opening the replay, keeping the
    // small-viewport scroll proof above intact.
    run.resize(120, 32);
    run.wait_screen(
        reopen_mark,
        "the finished delegates at replay size",
        |grid| delegates_list_header(grid) && grid.rows.len() == 32,
    );
    // The open view morphs to finished rows: done words, no heading, no
    // count. Enter waits until all four finished rows show with no
    // running row left: a running delegate would sort first and take
    // the Enter instead of the first replay (#3490).
    let grid = run.wait_screen(reopen_mark, "the finished delegates", |grid| {
        delegates_list_header(grid)
            && grid.contents.contains("✓ scan one")
            && grid.contents.contains("✓ scan two")
            && grid.contents.contains("✓ scan three")
            && grid.contents.contains("✓ scan four")
            && !grid
                .rows
                .iter()
                .any(|row| row.contains("scan") && !row.contains("✓"))
    });
    assert!(grid.contents.contains("Delegates"), "{}", grid.contents);
    assert!(
        !grid.contents.contains("Running delegates"),
        "{}",
        grid.contents
    );
    assert!(grid.contents.contains("done"), "{}", grid.contents);
    // Enter on the first finished row opens its replay.
    let replay_mark = run.write(b"\r");
    run.wait_screen(replay_mark, "the replayed transcript", |grid| {
        grid.rows
            .first()
            .is_some_and(|row| row.contains("Delegate") && row.contains("scan one"))
            && grid.contents.contains(CHILD_TEXT)
    });
    // Esc returns to the conversation; the alias opens the same view.
    let return_mark = run.write(b"\x1b[27u");
    run.wait_screen(return_mark, "the conversation back again", |grid| {
        grid.rows
            .first()
            .is_some_and(|row| !row.contains("Delegate"))
            && !grid.contents.contains(CHILD_TEXT)
    });
    let alias_mark = run.write(b"/agents\r");
    let grid = run.wait_screen(alias_mark, "the alias view", |grid| {
        delegates_list_header(grid)
            && grid.contents.contains("✓ scan one")
            && grid.contents.contains("✓ scan two")
            && grid.contents.contains("✓ scan three")
            && grid.contents.contains("✓ scan four")
    });
    assert!(
        !grid.contents.contains("Running delegates"),
        "{}",
        grid.contents
    );
    quit(run);
}

/// Answers a session tree on one provider server: `spawn` answers
/// the root's first request, `reviewer` every reviewer request,
/// `delegate_first` the depth-1 delegate's first request (named by the
/// spawn prompt that started it), `forked` the depth-2 fork's first
/// request, and `rest` every request carrying a receipt and every later
/// fork request. A refused `delegate_fork` completes as failed with no
/// receipt text, so only the fork's first request takes `forked`.
fn tree_answering(
    spawn: Response,
    reviewer: Response,
    delegate_first: Response,
    forked: Response,
    rest: Response,
) -> impl Fn(&Request) -> Response + Send + Sync + 'static {
    let forked_taken = Arc::new(AtomicBool::new(false));
    move |request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        // The reviewer sends an empty tools array, like the depth test's
        // router: only a session request carries tools.
        if !text.contains("\"tools\":[") || text.contains("\"tools\":[]") {
            return reviewer.clone();
        }
        if text.contains("Started delegate") {
            return rest.clone();
        }
        if text.contains("you are a fork of session") {
            if !forked_taken.swap(true, Ordering::SeqCst) {
                return forked.clone();
            }
            return rest.clone();
        }
        if text.contains("run the fork") {
            return delegate_first.clone();
        }
        spawn.clone()
    }
}

/// Installs the parent's model `pa/m` with a thinking default, so the
/// fork's first request must carry the same thinking level as the
/// parent's. The fork runs on the parent's build, on this same server.
fn fork_providers(setup: &support::Setup, server: &ProviderServer) {
    install_url(
        setup,
        "pa",
        &server.url(),
        "openai-responses",
        &json!({"thinking_levels": ["low", "high"], "thinking_default": "low"}),
        None,
    );
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"}}),
    );
}

/// The `seq` just before the calling assistant message: the latest
/// `assistant_message_started` before the log's one `delegate_fork`
/// `tool_call_requested` line, minus one.
fn fork_point(lines: &[Value]) -> u64 {
    let requested = lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_requested" && line["payload"]["name"] == "delegate_fork"
        })
        .expect("the parent called delegate_fork");
    let call_seq = requested["seq"].as_u64().unwrap();
    lines
        .iter()
        .filter(|line| {
            line["kind"] == "assistant_message_started"
                && line["seq"].as_u64().is_some_and(|seq| seq < call_seq)
        })
        .map(|line| line["seq"].as_u64().unwrap())
        .max()
        .expect("a message before the call")
        - 1
}

/// The fork's first request on `server`: the first request carrying the
/// fork-task text, which only the fork's requests hold.
fn fork_first(server: &ProviderServer) -> Value {
    let requests = server.requests();
    requests
        .iter()
        .map(|request| serde_json::from_slice::<Value>(&request.body).unwrap())
        .find(|body| body.to_string().contains("you are a fork of session"))
        .expect("the fork made its first request")
}

/// The request whose reply carries the `delegate_fork` call for `prompt`:
/// the grandparent's own first request carries the tool too, so the
/// calling prompt names the calling session's request. The receipt and
/// the fork-task exclude the requests after the call.
fn fork_call_request(server: &ProviderServer, prompt: &str) -> Value {
    server
        .requests()
        .iter()
        .map(|request| serde_json::from_slice::<Value>(&request.body).unwrap())
        .find(|body| {
            // The fork keeps the tool declared, so its requests carry
            // it too; the reviewer sends an empty tools array.
            let declares_fork = body["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "delegate_fork"));
            declares_fork
                && body.to_string().contains(prompt)
                && !body.to_string().contains("Started delegate")
                && !body.to_string().contains("you are a fork of session")
        })
        .expect("the parent asked for the fork")
}

/// The fork continues its parent's request: its first request matches the
/// parent's last request up to the new content, keyed on the chain's root
/// with the parent's thinking level. It hands the two inputs back for the
/// fork-task checks below.
fn assert_continues<'a>(
    parent_body: &'a Value,
    fork_body: &'a Value,
    key: &str,
) -> (&'a Vec<Value>, &'a Vec<Value>) {
    let parent_input = parent_body["input"].as_array().unwrap();
    let fork_input = fork_body["input"].as_array().unwrap();
    assert!(
        fork_input.len() > parent_input.len(),
        "the fork's request adds its first-turn items and fork-task"
    );
    for (position, item) in parent_input.iter().enumerate() {
        assert_eq!(
            serde_json::to_string(&fork_input[position]).unwrap(),
            serde_json::to_string(item).unwrap(),
            "the inherited prefix is byte-identical at item {position}"
        );
    }
    let mut prefix_only = fork_body.clone();
    prefix_only["input"] = Value::Array(parent_input.clone());
    assert_eq!(prefix_only, *parent_body);
    assert_eq!(fork_body["prompt_cache_key"], json!(key));
    assert_eq!(fork_body["reasoning"], json!({"effort": "low"}));
    (parent_input, fork_input)
}

/// The fork's durable kinds as a multiset: it records the inherited
/// `preamble_built`, completes one reply and ends the turn, but writes no
/// `opening_message`, unlike a spawned delegate.
const FORK_START_AND_REPLY: &[&str] = &[
    "session_started",
    "session_named",
    "preamble_built",
    "fiber_started",
    "extensions_loaded",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const FORK_EXIT: &[&str] = &["fiber_exited"];
const FORK_DURABLE_SEGMENTS: &[&[&str]] = &[FORK_START_AND_REPLY, FORK_EXIT];

/// A parent's `delegate_fork` call starts a fork of its calling turn: the
/// fork's `session_started` carries `forked_from` with the parent and the
/// point just before the calling message, and its log holds no event
/// copied from the parent's. The fork's first request matches the
/// parent's last request up to the new content, and its first user
/// message is the call's `fork-task`. The standing allow still asks the
/// reviewer.
#[test]
fn a_delegate_fork_starts_a_fork_of_the_calling_turn() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let server = ProviderServer::start_responding(tree_answering(
        support::stream(&[fork_call("say hello")]),
        text_reply("allow"),
        // No `run the fork` prompt at depth 0, so this never answers.
        support::hello(),
        support::hello(),
        support::hello(),
    ))
    .unwrap();
    fork_providers(&setup, &server);
    standing_allow(&setup);
    slow_idle(&setup);

    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
    // The reviewer was asked, despite the standing allow: `delegate_fork`
    // declares `always_reviewed`, as `delegate_spawn` does.
    let resolved = one(&lines, "permission_resolved");
    assert_eq!(resolved["decision"], "allow");
    assert_eq!(resolved["decided_by"], "reviewer");
    let completed = completed_for(&lines, "delegate_fork");
    assert_eq!(completed["payload"]["status"], "completed");
    let parent_id = lines[0]["session_id"].as_str().unwrap();
    let parent_lines = read_lines(&ask_sessions(&setup).join(parent_id).join("events.jsonl"));
    let expected_seq = fork_point(&parent_lines);
    // The fork's `session_started` names its point: the parent and the
    // `seq` just before the calling message.
    let started = one(&lines, "delegate_started");
    let fork_id = started["delegate_session_id"].as_str().unwrap();
    let fork_lines = read_lines(&ask_sessions(&setup).join(fork_id).join("events.jsonl"));
    let fork_started = one(&fork_lines, "session_started");
    assert_eq!(
        fork_started["forked_from"],
        json!({"session_id": parent_id, "seq": expected_seq})
    );
    // Every line belongs to the fork; its inherited preamble is recorded
    // for the child, while the parent's call and review leave no line behind.
    assert!(
        fork_lines.iter().all(|line| line["session_id"] == fork_id),
        "every fork line belongs to the fork"
    );
    for kind in [
        "tool_call_requested",
        "tool_call_completed",
        "permission_requested",
        "permission_resolved",
        "job_started",
        "delegate_started",
    ] {
        assert!(
            fork_lines.iter().all(|line| line["kind"] != kind),
            "no {kind} in the fork's log"
        );
    }
    // The fork's log holds one completed turn and nothing else, in
    // order: a missing, duplicated or reordered event fails here.
    support::assert_kinds_multiset(
        &durable_lines(&fork_lines),
        &FORK_DURABLE_SEGMENTS.concat(),
        &[],
        None,
        COUNT_DOC,
    );
    // The fork's first request matches the parent's last request up to
    // the new content: preamble, model, thinking level and cache key.
    let parent_body = fork_call_request(&server, "scan the tree");
    let fork_body = fork_first(&server);
    let (parent_input, fork_input) = assert_continues(&parent_body, &fork_body, parent_id);
    // The new content ends with the call's `fork-task` as the first user
    // message, carrying the call's prompt.
    let new_content = &fork_input[parent_input.len()..];
    let task = new_content.last().unwrap();
    assert_eq!(task["role"], json!("user"));
    let text = task["content"].as_str().unwrap().to_owned();
    assert!(
        !text.contains("Your workspace is"),
        "equal workspaces add no notice: {text}"
    );
    for part in [
        format!("you are a fork of session {parent_id}"),
        "started at delegate depth 1".to_owned(),
        "say hello".to_owned(),
    ] {
        assert!(
            text.contains(&part),
            "the fork-task carries {part:?}: {text}"
        );
    }
}

#[test]
fn a_forked_delegate_keeps_the_parent_reviewer_setting_after_config_changes() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let calls = Arc::new(AtomicUsize::new(0));
    let server = ProviderServer::start_responding({
        let calls = Arc::clone(&calls);
        move |_request: &Request| match calls.fetch_add(1, Ordering::SeqCst) {
            0 => support::hello(),
            1 => support::stream(&[fork_call("say hello")]),
            _ => support::hello(),
        }
    })
    .unwrap();
    fork_providers(&setup, &server);
    set_reviewer_enabled(&setup, false);
    slow_idle(&setup);

    let parent_id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &parent_id,
        &["--prompt", "start before the config change"],
    );
    running.wait_line("the initial turn ends", |line| {
        line["kind"] == "turn_completed"
    });

    set_reviewer_enabled(&setup, true);
    let client = running.connect(&setup);
    support::subscribe_direct(&client);
    client.send(
        r#"{"id":"c_fork","command":"prompt","args":{"content":[{"type":"text","text":"fork after config changes"}]}}"#,
    );
    let accepted = support::recv_answer(&client, "c_fork", "the fork prompt acknowledgement");
    assert_eq!(accepted["kind"], "command_accepted", "{accepted}");

    let mut fork_id = String::new();
    running.wait_line("the fork finishes", |line| {
        if line["kind"] == "delegate_started" {
            fork_id = line["payload"]["delegate_session_id"]
                .as_str()
                .unwrap()
                .to_owned();
        }
        line["kind"] == "delegate_finished"
    });
    assert!(!fork_id.is_empty(), "the parent started a fork");
    let request = fork_call_request(&server, "fork after config changes");
    assert_reviewer_schema(&request, "delegate_fork", Some(&["auto", "yolo"]));
    let fork_lines = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(&fork_id)
            .join("events.jsonl"),
    );
    assert!(
        fork_lines
            .iter()
            .any(|line| line["kind"] == "reviewer_disabled"),
        "the fork inherited the parent's reviewer-off setting"
    );

    close_now(&client);
    let (status, _, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
}

#[test]
fn an_isolated_fork_records_and_holds_its_own_worktree_and_explains_its_workspace() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    support::git(setup.deadline, setup.root.path(), &["init"]);
    support::git(
        setup.deadline,
        setup.root.path(),
        &["commit", "--allow-empty", "-m", "fixture"],
    );
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let reply = tree_answering(
        support::stream(&[function_call(
            "call_fork",
            "delegate_fork",
            &json!({
                "description": "scan", "prompt": "say hello", "isolation": "worktree"
            }),
        )]),
        text_reply("allow"),
        support::hello(),
        support::hello(),
        support::hello(),
    );
    let server = ProviderServer::start_responding(move |request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body.to_string().contains("you are a fork of session") {
            entered_tx.send(()).unwrap();
            let _released =
                Deadline::after(Duration::from_secs(20)).recv(&release_rx.lock().unwrap());
        }
        reply(request)
    })
    .unwrap();
    // Drop the release before the server on failure, so its held request can exit.
    let release_tx = release_tx;
    fork_providers(&setup, &server);
    let mut running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let starts = running.wait_line("the parent records the isolated fork", |line| {
        line["kind"] == "delegate_started"
    });
    let started = one(&starts, "delegate_started");
    let fork_id = started["delegate_session_id"].as_str().unwrap();
    let worktree = &started["worktree"];
    let path = PathBuf::from(worktree["path"].as_str().unwrap());
    let fork_log = log::session_dir(
        &setup.home(),
        &log::project_key(&worktree::project(setup.root.path())),
        &contract::SessionId(fork_id.into()),
    )
    .join("events.jsonl");
    if Deadline::after(Duration::from_secs(20))
        .recv(&entered_rx)
        .is_err()
    {
        drop(release_tx);
        let (status, lines, stderr) = running.wait();
        panic!(
            "the fork never requested: {status:?}; {stderr}; finish {:?}; child {:?}",
            one(&lines, "delegate_finished"),
            read_lines(&fork_log)
        );
    }
    let fork_started = one(&read_lines(&fork_log), "session_started");
    assert_eq!(fork_started["worktree"]["path"], worktree["path"]);
    assert_eq!(fork_started["worktree"]["branch"], worktree["branch"]);
    assert_eq!(fork_started["workspace"], worktree["path"]);
    assert_ne!(path, setup.root.path());
    assert_eq!(
        support::git(setup.deadline, &path, &["branch", "--show-current"]),
        worktree["branch"].as_str().unwrap()
    );
    let probe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .unwrap();
    assert!(
        matches!(probe.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "the fork owns a share after session_started"
    );
    drop(probe);
    let pruned = support::run_to_exit(
        setup.deadline,
        "prune skips the live isolated fork",
        setup.fiber(&["sessions", "prune", "--force", "--yes"]),
    );
    assert_eq!(
        pruned.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&pruned.stderr)
    );
    assert!(path.is_dir(), "even forced prune preserves the live fork");
    assert_eq!(
        support::git(setup.deadline, &path, &["branch", "--show-current"]),
        worktree["branch"].as_str().unwrap()
    );
    release_tx.send(()).unwrap();
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
    let parent_id = lines[0]["session_id"].as_str().unwrap();
    let fork_lines = read_lines(&fork_log);
    // `docs/events.md`, "Kinds", defines these lines; cross-trigger order
    // is open, so the durable lines are asserted as a multiset. The fork
    // runs in its own worktree, so the background identity write lands
    // before the exit (`docs/events.md`, "`workspace_identified`").
    let mut expected = FORK_DURABLE_SEGMENTS.concat();
    expected.push("workspace_identified");
    support::assert_kinds_multiset(&durable_lines(&fork_lines), &expected, &[], None, COUNT_DOC);
    let parent_body = fork_call_request(&server, "scan the tree");
    let fork_body = fork_first(&server);
    let (parent_input, fork_input) = assert_continues(&parent_body, &fork_body, parent_id);
    let task = fork_input[parent_input.len()..].last().unwrap()["content"]
        .as_str()
        .unwrap();
    let parent_workspace = fs::canonicalize(setup.root.path()).unwrap();
    let notice = format!(
        "Your workspace is {}, a worktree of {}. Paths above under {} are at the same place under yours; work only in yours.",
        path.display(),
        parent_workspace.display(),
        parent_workspace.display()
    );
    assert!(
        task.contains(&format!("{notice}\n\nNobody is present")),
        "{task}"
    );
    let finished = one(&lines, "delegate_finished");
    assert_eq!(finished["worktree"]["path"], worktree["path"]);
    assert!(!path.exists(), "the clean fork worktree is removed");
}

/// A depth-1 delegate's `delegate_fork` call starts a depth-2 fork whose
/// first request matches the delegate's last request up to the new
/// content, keyed on the delegate session. The depth-2 fork's own
/// `delegate_fork` call is refused, as a depth-2 spawn is.
#[test]
fn a_depth_one_delegates_fork_starts_depth_two_on_the_root_key() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let server = ProviderServer::start_responding(tree_answering(
        support::stream(&[function_call(
            "call_delegate",
            "delegate_spawn",
            &json!({"description": "scan", "prompt": "run the fork", "model": "fiber:pa/m"}),
        )]),
        text_reply("allow"),
        support::stream(&[fork_call("go deep")]),
        support::stream(&[fork_call("go deeper")]),
        support::hello(),
    ))
    .unwrap();
    fork_providers(&setup, &server);
    standing_allow(&setup);
    slow_idle(&setup);
    // The root session spawns the depth-1 delegate; the delegate forks
    // to depth 2. All three run on this one server.
    let running = Running::spawn(&setup, &["ask", "run the tree"]);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
    assert_eq!(
        completed_for(&lines, "delegate_spawn")["payload"]["status"],
        "completed"
    );
    let spawned = one(&lines, "delegate_started");
    let id = spawned["delegate_session_id"].as_str().unwrap();
    let parent_lines = read_lines(&ask_sessions(&setup).join(id).join("events.jsonl"));
    let expected_seq = fork_point(&parent_lines);
    assert_eq!(
        completed_for(&parent_lines, "delegate_fork")["payload"]["status"],
        "completed"
    );
    let started = one(&parent_lines, "delegate_started");
    assert_eq!(
        started["forked_from"],
        json!({"session_id": id, "seq": expected_seq})
    );
    let fork_id = started["delegate_session_id"].as_str().unwrap();
    // The fork's first request matches the delegate's last request up to
    // the new content. The fork continues the delegate's prefix, so its
    // cache key is the delegate's id, the fork chain's root
    // (`docs/prompt-cache.md`, "Cache markers and keys").
    let parent_body = fork_call_request(&server, "run the fork");
    let fork_body = fork_first(&server);
    let (_, fork_input) = assert_continues(&parent_body, &fork_body, id);
    // The `fork-task` names the delegate depth the fork runs at.
    let task = fork_input.last().unwrap();
    let text = task["content"].as_str().unwrap().to_owned();
    for part in [
        format!("you are a fork of session {id}"),
        "started at delegate depth 2".to_owned(),
        "go deep".to_owned(),
    ] {
        assert!(
            text.contains(&part),
            "the fork-task carries {part:?}: {text}"
        );
    }
    let fork_lines = read_lines(&ask_sessions(&setup).join(fork_id).join("events.jsonl"));
    assert!(
        fork_lines.iter().all(|line| line["session_id"] == fork_id),
        "every fork line belongs to the fork"
    );
    // At depth 2 the fork's own `delegate_fork` call is refused: no
    // grandchild starts.
    assert_depth_refusal(&fork_lines, false, true, "delegate_fork");
}

/// The delegate's one question to its driver: a free-text question with a
/// short header and unique text, so the wake line matches whole.
const ASK_COLOR_HEADER: &str = "Color";
const ASK_COLOR_TEXT: &str = "Which color for the porch light, teal or amber?";
/// The parent's relay question to the person, carrying the delegate's
/// question.
const RELAY_HEADER: &str = "Relay";
const RELAY_TEXT: &str = "The delegate asks: which color for the porch light, teal or amber?";
/// The person's answer as the result line the parent forwards verbatim.
const ANSWER_LINE: &str = "Relay: \"blue\"";
/// The answer line as a provider request body carries it: JSON escapes the
/// quotes.
const ANSWER_LINE_BODY: &str = "Relay: \\\"blue\\\"";
/// The delegate's final message once resumed.
const PORCH_DONE: &str = "porch-light-done-7f3a9c1e";

/// The delegate's first run, pinned from a real run: its one `ask_user`
/// call ends the turn `completed` with the questions, and the run exits.
const ASK_CHILD_START: &[&str] = &[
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
const ASK_CHILD_END: &[&str] = &[
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
    "turn_completed",
    "fiber_exited",
];
const ASK_CHILD_DURABLE_SEGMENTS: &[&[&str]] = &[ASK_CHILD_START, ASK_CHILD_END];

/// A separate-notice fixture: the parent idles between both delegate
/// runs. A notice may instead join a running turn at its next step
/// (`docs/loop.md`, "One step"), without changing any tool result.
const ASK_WAKE_PARENT_START: &[&str] = &[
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
const ASK_WAKE_PARENT_SPAWN: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
];
const ASK_WAKE_PARENT_FIRST_FINISH: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "turn_started",
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
];
const ASK_WAKE_PARENT_INTERACTION: &[&str] = &[
    "assistant_message_completed",
    "tool_call_started",
    "interaction_requested",
    "interaction_resolved",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
];
const ASK_WAKE_PARENT_SECOND_SPAWN: &[&str] = &[
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "delegate_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
];
const ASK_WAKE_PARENT_SECOND_FINISH: &[&str] = &[
    "assistant_message_completed",
    "turn_completed",
    "turn_started",
    "step_started",
    "delegate_finished",
    "job_completed",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const ASK_WAKE_PARENT_EXIT: &[&str] = &["turn_completed"];
const ASK_WAKE_PARENT_DURABLE_SEGMENTS: &[&[&str]] = &[
    ASK_WAKE_PARENT_START,
    ASK_WAKE_PARENT_SPAWN,
    ASK_WAKE_PARENT_FIRST_FINISH,
    ASK_WAKE_PARENT_INTERACTION,
    ASK_WAKE_PARENT_SECOND_SPAWN,
    ASK_WAKE_PARENT_SECOND_FINISH,
    ASK_WAKE_PARENT_EXIT,
];

/// Assert every startup, turn and step without fixing how many turns a
/// pair of job notices needs (`docs/loop.md`, "One step").
fn assert_wake_schedule(lines: &[Value]) {
    let lines = without_copies(lines);
    // `docs/delegates.md`, "Results"/"Events": ask_user ends the first run;
    // delegate_message resumes it; each of the fixture's two runs ends once.
    for kind in ["delegate_finished", "job_completed"] {
        assert_eq!(
            lines.iter().filter(|line| line["kind"] == kind).count(),
            2,
            "two delegate runs: {kind}"
        );
    }
    // The delegate pair keeps its cited order in every run
    // (`docs/events.md`, "Jobs").
    let job = lines
        .iter()
        .find(|line| line["kind"] == "delegate_started")
        .and_then(|line| line.get("payload"))
        .and_then(|payload| payload.get("job_id"))
        .and_then(Value::as_str)
        .expect("the schedule starts a delegate");
    support::assert_promised_order(
        &lines,
        job,
        ("job_started", "delegate_started"),
        support::Relation::After,
        DELEGATE_START_DOC,
    );
    support::assert_promised_order(
        &lines,
        job,
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        DELEGATE_END_DOC,
    );
    let first = lines
        .iter()
        .position(|line| line["kind"] == "turn_started")
        .unwrap();
    // `docs/events.md`, "Process boundary"/"extensions_loaded"/"Opening
    // message": the startup prefix holds these kinds as a set; no doc
    // promises their order against each other beyond the process edges.
    support::assert_kinds_multiset(
        &lines[..first],
        &[
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "preamble_built",
            "opening_message",
        ],
        &[],
        None,
        COUNT_DOC,
    );
    // `docs/loop.md`, "Starting a turn"/"One step"/"Ending a turn": each turn encloses its
    // steps; notices can join an existing step, so the turn count is open.
    for turn in lines[first..].split_inclusive(|line| line["kind"] == "turn_completed") {
        assert_eq!(turn.first().unwrap()["kind"], "turn_started");
        assert_eq!(turn.last().unwrap()["kind"], "turn_completed");
        let interior = &turn[1..turn.len() - 1];
        assert_eq!(interior.first().unwrap()["kind"], "step_started");
        let mut starts: Vec<usize> = interior
            .iter()
            .enumerate()
            .filter_map(|(i, line)| (line["kind"] == "step_started").then_some(i))
            .collect();
        starts.push(interior.len());
        for bounds in starts.windows(2) {
            let step = &interior[bounds[0]..bounds[1]];
            let assistant = step
                .iter()
                .position(|line| line["kind"] == "assistant_message_started")
                .unwrap();
            let notice = if support::kinds(&step[..assistant]).contains(&"job_completed") {
                vec!["delegate_finished", "job_completed"]
            } else {
                vec![]
            };
            // The step's notices drain after its start, before the
            // request; the set holds the drained finish and completion,
            // whose cited order the whole-log check above pins.
            support::assert_set_between(step, 0, assistant, &notice);
            support::assert_kinds_multiset(&step[1..assistant], &notice, &[], None, COUNT_DOC);
            let call = step
                .iter()
                .find(|line| line["kind"] == "tool_call_requested");
            let mut expected = vec!["assistant_message_started"];
            if let Some(call) = call {
                expected.extend([
                    "tool_call_requested",
                    "usage_recorded",
                    "assistant_message_completed",
                ]);
                match call["payload"]["name"].as_str().unwrap() {
                    "delegate_spawn" | "delegate_message" => expected.extend([
                        "usage_recorded",
                        "permission_resolved",
                        "tool_call_started",
                        "job_started",
                        "delegate_started",
                        "tool_call_completed",
                    ]),
                    "ask_user" => expected.extend([
                        "tool_call_started",
                        "interaction_requested",
                        "interaction_resolved",
                        "tool_call_completed",
                    ]),
                    name => panic!("unexpected relay tool {name}"),
                }
            } else {
                expected.extend([
                    "text_completed",
                    "usage_recorded",
                    "assistant_message_completed",
                ]);
            }
            // The step's interior holds these kinds as a set: no doc
            // promises their order, and `docs/events.md`, "`usage_recorded`"
            // promises one per fixture call. The delegate pair keeps its
            // cited order in the whole-log check above.
            support::assert_kinds_multiset(&step[assistant..], &expected, &[], None, COUNT_DOC);
        }
    }
}

#[test]
fn wake_schedule_accepts_a_notice_joining_the_running_turn() {
    for merged in [false, true] {
        let mut lines = support::expected(&ASK_WAKE_PARENT_DURABLE_SEGMENTS.concat());
        for line in &mut lines {
            if [
                "job_started",
                "delegate_started",
                "delegate_finished",
                "job_completed",
            ]
            .contains(&line["kind"].as_str().unwrap())
            {
                line["payload"]["job_id"] = json!("j_wake");
            }
        }
        for (call, name) in lines
            .iter_mut()
            .filter(|line| line["kind"] == "tool_call_requested")
            .zip(["delegate_spawn", "ask_user", "delegate_message"])
        {
            call["payload"] = json!({"name": name});
        }
        if merged {
            let last_turn = lines
                .iter()
                .rposition(|line| line["kind"] == "turn_started")
                .unwrap();
            lines.remove(last_turn);
            lines.remove(last_turn - 1);
        }
        assert_wake_schedule(&lines);
    }
}

#[test]
fn delegate_admission_resumed_delegate_takes_a_message_and_exits_with_a_client_attached() {
    let setup = support::Setup::new();
    let guard = arm(&setup);
    let (completion_tx, completion_rx) = mpsc::channel();
    let parent = ProviderServer::start_responding(move |request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains(PORCH_DONE) {
            completion_tx.send(()).unwrap();
            return support::hello();
        }
        if text.contains("Resumed delegate") {
            return support::hello();
        }
        if text.contains(ANSWER_LINE_BODY) {
            let job = job_id(&text);
            return support::stream(&[function_call(
                "call_resume",
                "delegate_message",
                &json!({"id": job, "message": ANSWER_LINE}),
            )]);
        }
        if text.contains("It ended waiting for answers") {
            return support::stream(&[function_call(
                "call_relay",
                "ask_user",
                &json!({"questions": [{"header": RELAY_HEADER, "question": RELAY_TEXT}]}),
            )]);
        }
        if text.contains("Started delegate") {
            return support::hello();
        }
        support::stream(&[spawn_call("fiber:pb/m")])
    })
    .unwrap();
    let child = ProviderServer::start([
        support::stream(&[function_call(
            "call_ask",
            "ask_user",
            &json!({"questions": [{"header": ASK_COLOR_HEADER, "question": ASK_COLOR_TEXT}]}),
        )]),
        text_reply(PORCH_DONE),
        text_reply(PORCH_DONE),
    ])
    .unwrap();
    child.hold();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    slow_idle(&setup);

    let hub = Arc::new(Mutex::new(None));
    let main = support::connect_hub(&setup, &hub).0;
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let parent_id = support::start_session(&main, &workspace, "scan the tree");
    main.send(&format!(
        "{{\"id\":\"c_sub\",\"session_id\":\"{parent_id}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"full\"}}}}"
    ));
    let mut lines = support::until(&main, "the parent subscribe acknowledgement", |line| {
        is_answer(line, "c_sub")
    });
    assert_eq!(
        lines.last().unwrap()["kind"],
        "command_accepted",
        "{lines:?}"
    );
    let parent_sub = support::Subscribed::from_ack(Some(&parent_id), lines.last().unwrap().clone());
    let mut batch = support::until(&main, "the parent's delegate_started", |line| {
        line["kind"] == "delegate_started" && is_session(line, &parent_id)
    });
    let started = batch.last().unwrap();
    let delegate = started["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let job = started["payload"]["job_id"].as_str().unwrap().to_owned();
    lines.append(&mut batch);
    // The spawn turn ends while the delegate's first model call stays
    // held; the parent idles, so the delegate's finish wakes a turn of
    // its own.
    let mut ended = 0;
    let mut batch = support::until(&main, "the spawn turn's end", |line| {
        ended += usize::from(line["kind"] == "turn_completed" && is_session(line, &parent_id));
        ended == 1
    });
    lines.append(&mut batch);
    // A second client subscribes, so it can answer the person's form:
    // the hub rejects any other command before the first subscribe.
    let other = direct_client(&setup);
    other.send(&format!(
        "{{\"id\":\"c_sub_b\",\"session_id\":\"{parent_id}\",\"command\":\"subscribe\",\"args\":{{\"level\":\"summary\"}}}}"
    ));
    let subbed = support::until(
        &other,
        "the second client's subscribe acknowledgement",
        |line| is_answer(line, "c_sub_b"),
    );
    assert_eq!(
        subbed.last().unwrap()["kind"],
        "command_accepted",
        "{subbed:?}"
    );
    child.release_one();
    // The delegate ends its first turn asking: the parent's wake carries
    // the questions, and the parent asks the person first.
    let mut batch = support::until(&main, "the parent's interaction_requested", |line| {
        line["kind"] == "interaction_requested" && is_session(line, &parent_id)
    });
    let requested = batch.last().unwrap().clone();
    lines.append(&mut batch);
    assert_eq!(requested["payload"]["kind"], "form");
    assert_eq!(
        requested["payload"]["fields"],
        json!([{"header": RELAY_HEADER, "question": RELAY_TEXT}])
    );
    let form = requested["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The delegate saw no second request across the form window: its run
    // ended asking, and only the resume starts another.
    assert_eq!(
        child.requests().len(),
        1,
        "the delegate was not asked again meanwhile"
    );
    // A second client answers the person's form.
    other.send(&format!(
        "{{\"id\":\"c_reply\",\"session_id\":\"{parent_id}\",\"command\":\"reply\",\"args\":{{\"request_id\":\"{form}\",\"answers\":[{{\"labels\":[],\"text\":\"blue\"}}]}}}}"
    ));
    let mut batch = support::until(&main, "the parent's interaction_resolved", |line| {
        line["kind"] == "interaction_resolved" && is_session(line, &parent_id)
    });
    let resolved = batch.last().unwrap().clone();
    lines.append(&mut batch);
    assert_eq!(resolved["payload"]["request_id"], form.as_str());
    assert_eq!(resolved["payload"]["by"], "person");
    assert_eq!(
        resolved["payload"]["answers"],
        json!([{"labels": [], "text": "blue"}])
    );
    let ack = support::until(&other, "the reply acknowledgement", |line| {
        is_answer(line, "c_reply")
    });
    assert_eq!(ack.last().unwrap()["kind"], "command_accepted", "{ack:?}");
    // The resume carries the verbatim answer lines as the next prompt.
    assert!(
        child.await_requests(2, setup.deadline),
        "the resumed run called its model"
    );
    let bodies: Vec<String> = child
        .requests()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(
        bodies[0].contains("say hello"),
        "the first call carries the opening prompt"
    );
    assert!(
        bodies[1].contains(ANSWER_LINE_BODY),
        "the resumed run carries the verbatim answer line"
    );
    let resumed_socket = support::Socket::connect(setup.deadline, &setup.session_socket(&delegate));
    resumed_socket.send(r#"{"id":"c_resume_sub","command":"subscribe","args":{"level":"full"}}"#);
    support::recv_answer(
        &resumed_socket,
        "c_resume_sub",
        "the resumed delegate subscription",
    );
    resumed_socket.send(
        &json!({"id": "c_resume_message", "command": "message",
            "args": {"from_session_id": parent_id, "text": "resumed-message-marker"}})
        .to_string(),
    );
    admission_message_enqueued(&resumed_socket);
    child.release_one();
    let resumed_message = support::recv_answer(
        &resumed_socket,
        "c_resume_message",
        "the resumed delegate message take",
    );
    assert_eq!(
        resumed_message["kind"], "command_accepted",
        "{resumed_message}"
    );
    fakes::wait_until(
        "the resumed delegate applies its session message",
        setup.deadline,
        {
            let child_log = delegate_log(&setup, &delegate);
            move || log_has(&child_log, "steering_applied", "resumed-message-marker")
        },
    );
    child.release();
    let mut batch = support::until(&main, "the resumed job completes", |line| {
        line["kind"] == "job_completed"
            && is_session(line, &parent_id)
            && line["payload"]["job_id"] == job
    });
    let completion_turn = batch.last().unwrap()["turn_id"].clone();
    lines.append(&mut batch);
    setup.deadline.recv_or_fail(
        &completion_rx,
        "the parent request carries the final delegate message",
    );
    let mut batch = support::until(&main, "the completion-bearing turn ends", |line| {
        line["kind"] == "turn_completed"
            && is_session(line, &parent_id)
            && line["turn_id"] == completion_turn
    });
    lines.append(&mut batch);
    drop(other);

    // The wake request carries the delegate's question whole: header and
    // text on one line.
    let wake_line = format!("{ASK_COLOR_HEADER}: {ASK_COLOR_TEXT}");
    let carrying: Vec<String> = parent
        .requests()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .filter(|body| body.contains("It ended waiting for answers"))
        .collect();
    assert!(!carrying.is_empty(), "a wake request carries the questions");
    for body in &carrying {
        assert!(
            body.contains(&wake_line),
            "the wake carries the whole question line: {body}"
        );
    }
    // The spawn and resume are reviewed; the person's form is not
    // (`docs/delegates.md`, "Permissions": `delegate_spawn`,
    // `delegate_fork` and `delegate_message` are always reviewed).
    // Session request counts depend on which step takes the job notice.
    let requests = parent.requests();
    assert_eq!(requests.len() - session_bodies(&requests).len(), 2);

    let parent_log = sessions_in(&setup.home(), &setup.workspace())
        .join(&parent_id)
        .join("events.jsonl");
    let parent_lines = read_lines(&parent_log);
    // One job for life: two runs, each writing its start pair before its
    // finish pair, the second through `delegate_message`.
    let of_kind = |kind: &str| {
        parent_lines
            .iter()
            .filter(|line| line["kind"] == kind)
            .collect::<Vec<&Value>>()
    };
    for kind in [
        "job_started",
        "delegate_started",
        "delegate_finished",
        "job_completed",
    ] {
        let found = of_kind(kind);
        assert_eq!(
            found.len(),
            2,
            "{kind} wrote {:?}",
            owned_kinds(&parent_lines)
        );
        for line in &found {
            assert_eq!(line["payload"]["job_id"], job.as_str());
        }
    }
    let starts = of_kind("job_started");
    assert_eq!(starts[1]["payload"]["tool"], "delegate_message");
    // The first finish carries the questions; the asking run said no
    // text, so its final message is empty. The second carries the
    // resumed run's final message.
    let finished = of_kind("delegate_finished");
    assert_eq!(
        finished[0]["payload"]["questions"],
        json!([{"header": ASK_COLOR_HEADER, "question": ASK_COLOR_TEXT}])
    );
    assert_eq!(finished[0]["payload"]["text"], "");
    assert_eq!(finished[1]["payload"]["text"], PORCH_DONE);
    for done in of_kind("job_completed") {
        assert_eq!(done["payload"]["status"], "completed");
    }
    // The wake turn's input holds one jobs item naming the job, and the
    // parent's own form resolved by the person with one result line.
    let wake_input = json!([{"type": "jobs", "job_ids": [job]}]);
    assert!(
        parent_lines.iter().any(|line| {
            line["kind"] == "turn_started" && line["payload"]["input"] == wake_input
        }),
        "the idle parent's wake names the job"
    );
    let asked = parent_lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == "ask_user")
        .expect("the parent asked the person");
    let ask_action = asked["action_id"].as_str().unwrap();
    let ask_done = parent_lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == ask_action)
        .unwrap();
    assert_eq!(ask_done["payload"]["status"], "completed");
    assert_eq!(ask_done["payload"]["content"][0]["text"], ANSWER_LINE);
    assert!(
        parent_lines.iter().all(|line| !(
            line["kind"] == "permission_resolved" && line["action_id"] == ask_action
        )),
        "the person's form is never reviewed"
    );
    let messaged = parent_lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_requested" && line["payload"]["name"] == "delegate_message"
        })
        .expect("the parent resumed the delegate");
    let message_action = messaged["action_id"].as_str().unwrap();
    let decided = parent_lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved" && line["action_id"] == message_action)
        .expect("the reviewer decided the resume");
    assert_eq!(decided["payload"]["decided_by"], "reviewer");
    let spawned = parent_lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_requested" && line["payload"]["name"] == "delegate_spawn"
        })
        .unwrap();
    let spawn_action = spawned["action_id"].as_str().unwrap();
    let spawn_decided = parent_lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved" && line["action_id"] == spawn_action)
        .unwrap();
    assert_eq!(spawn_decided["payload"]["decided_by"], "reviewer");
    // The person's form was raised in the parent session: exactly one
    // request and one resolution there.
    assert_eq!(of_kind("interaction_requested").len(), 1);
    assert_eq!(of_kind("interaction_resolved").len(), 1);

    // The delegate's log: the asking run, then the resumed run carrying
    // the answers in its second turn's input. No form was ever raised
    // there: the delegate is unanswerable end to end.
    let child_lines = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(&delegate)
            .join("events.jsonl"),
    );
    let mut expected = ASK_CHILD_DURABLE_SEGMENTS.concat();
    let resumed_child = RESUMED_CHILD_DURABLE_SEGMENTS.concat();
    expected.extend(&resumed_child[..9]);
    expected.extend([
        "steering_applied",
        "step_started",
        "assistant_message_started",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
        "fiber_exited",
    ]);
    support::assert_kinds_multiset(
        &durable_lines(&child_lines),
        &expected,
        &[],
        None,
        COUNT_DOC,
    );
    let asking = child_lines
        .iter()
        .filter(|line| line["kind"] == "turn_completed")
        .collect::<Vec<&Value>>();
    assert_eq!(asking.len(), 2);
    assert_eq!(asking[0]["payload"]["outcome"], "completed");
    assert_eq!(
        asking[0]["payload"]["questions"],
        json!([{"header": ASK_COLOR_HEADER, "question": ASK_COLOR_TEXT}])
    );
    let runs: Vec<&Value> = child_lines
        .iter()
        .filter(|line| line["kind"] == "turn_started")
        .collect();
    assert_eq!(runs.len(), 2);
    assert!(
        serde_json::to_string(&runs[1]["payload"]["input"])
            .unwrap()
            .contains(ANSWER_LINE_BODY),
        "{}",
        runs[1]["payload"]["input"]
    );
    assert!(
        child_lines
            .iter()
            .all(|line| line["kind"] != "interaction_requested"),
        "no form was raised in the delegate"
    );
    for exited in child_lines
        .iter()
        .filter(|line| line["kind"] == "fiber_exited")
    {
        assert_eq!(exited["payload"]["exit_code"], 0);
    }
    assert_wake_schedule(&parent_lines);

    // Closing the parent ends it; its sessions leave no process behind.
    main.send(&format!(
        "{{\"id\":\"c_pclose\",\"session_id\":\"{parent_id}\",\"command\":\"close\",\"args\":{{\"now\":false}}}}"
    ));
    let mut batch = support::until_after(&main, &parent_sub, "the parent's fiber_exited", |line| {
        line["kind"] == "fiber_exited" && is_session(line, &parent_id)
    });
    lines.append(&mut batch);
    drop(main);
    drop(lines);
    guard.wait_gone();
    stop_hub(&hub);
}

/// The delegate child's final message: the sentinel the parent's provider
/// requests must never carry.
const SENTINEL: &str = "sentinel-scan-done-4d2a9c1e";

/// A `go` command starting an extension delegate on `pb/m`: its `run`
/// writes an unconditional invocation marker before touching the finish,
/// then the final message to the workspace, then logs that it wrote.
/// The same start backs a `go` tool, since a model turn can only call
/// tools: the ask test's prompt reaches the delegate through it.
const DELEGATE_INIT: &str = r#"
local function start()
  local id = host.delegate(
    { description = "scan", prompt = "scan the tree", model = "fiber:pb/m" },
    { timeout = 60000, run = function(finish)
        host.fs.write("run-invoked.txt", "invoked")
        host.fs.write("run-out.txt", finish.text)
        host.log("wrote:" .. finish.text)
      end })
  return "started:" .. id
end
fiber.command("go", { timeout = 5000, run = function()
  host.status(start())
end })
fiber.tool("go", { description = "Start the scan delegate.", input_schema = { type = "object" },
  effects = { effects = { "executes" }, reversible = false },
  timeout = 5000, run = function() return start() end })
"#;

/// The parent's durable kinds for one command-started delegate, pinned
/// from a real run: the start pair, the delegate's own call copied with
/// its origin added, then the finish pair, with no turn anywhere, since
/// the parent never consulted the model itself (`docs/events.md`,
/// "Usage and notices": one `usage_recorded` per call however it
/// ended, and the parent copies each delegate line).
const DELEGATE_COMMAND_DURABLE: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "job_started",
    "delegate_started",
    "usage_recorded",
    "delegate_finished",
    "job_completed",
];

/// Sends `command` on a fresh full subscription, returning the client.
#[track_caller]
fn subscribed_command_session(
    setup: &support::Setup,
    id: &str,
) -> (
    extension_harness::Socket,
    extension_harness::Running,
    Vec<Value>,
) {
    let mut running = setup.start_session(id, &[]);
    let client = running.connect(&setup.socket(id));
    send(
        &client,
        r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    let prefix = until_session(&client, "the subscribe acknowledgement", |line| {
        line["kind"] == "command_accepted"
    });
    (client, running, prefix)
}

/// The socket's `extension_ui` statuses from `extension`.
fn ui_statuses(lines: &[Value], extension: &str) -> Vec<String> {
    lines
        .iter()
        .filter(|line| line["kind"] == "extension_ui" && line["payload"]["extension"] == extension)
        .map(|line| line["payload"].to_string())
        .collect()
}

#[test]
fn an_extension_delegate_run_writes_the_final_message_where_the_model_never_reads() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(|request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        text_reply("parent-ok")
    })
    .unwrap();
    let child = ProviderServer::start_responding(|_: &Request| text_reply(SENTINEL)).unwrap();
    providers(&setup, &parent, &child);
    setup.lua("scan", DELEGATE_INIT);
    let id = ::support::mint("s_");
    let (client, running, _prefix) = subscribed_command_session(&setup, &id);
    send(
        &client,
        r#"{"id":"c_go","command":"command","args":{"name":"go"}}"#,
    );
    // The command's `host.delegate` call binds the job: the status names it.
    let started = until_session(&client, "the delegate start", |line| {
        line["kind"] == "extension_ui" && line["payload"].to_string().contains("started:")
    });
    assert!(
        ui_statuses(&started, "fiber.test/scan")
            .iter()
            .any(|status| status.contains("started:")),
        "the command reported its delegate id: {started:?}"
    );
    // The run wrote the bounded final message, then logged that it wrote:
    // the log line proves the file is whole before the test reads it. The
    // end may already sit among these lines, on either side of the write.
    let wrote = until_session(&client, "the run's write", |line| {
        line["kind"] == "extension_log" && line["payload"]["message"] == format!("wrote:{SENTINEL}")
    });
    assert_eq!(
        fs::read_to_string(setup.workspace().join("run-invoked.txt")).unwrap(),
        "invoked",
        "the run entered before reading the finish"
    );
    assert_eq!(
        fs::read_to_string(setup.workspace().join("run-out.txt")).unwrap(),
        SENTINEL,
        "the run file holds the bounded final message"
    );
    // The delegate's end: the log holds the whole order. Read before
    // close: a never-prompted session's directory is deleted on close,
    // so after the exit the file is gone.
    if !wrote.iter().any(|line| line["kind"] == "job_completed") {
        until_session(&client, "the delegate end", |line| {
            line["kind"] == "job_completed"
        });
    }
    let lines = read_lines(&support::session_dir(&setup, &id).join("events.jsonl"));
    support::assert_kinds_multiset(
        &durable_lines(&lines),
        DELEGATE_COMMAND_DURABLE,
        &[],
        None,
        COUNT_DOC,
    );
    assert_eq!(one(&lines, "job_completed")["status"], "completed");
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    let _tail = until_session_close(&client);
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
    // No provider request carries the sentinel: the parent was never asked,
    // and the child's own requests hold its prompt, not its final message.
    assert!(
        parent.requests().is_empty(),
        "the model was never consulted: {:?}",
        parent
            .requests()
            .iter()
            .map(|request| String::from_utf8_lossy(&request.body).into_owned())
            .collect::<Vec<_>>()
    );
    assert!(
        !child.requests().is_empty(),
        "the search ran over the child's requests"
    );
    for request in child.requests() {
        let body = String::from_utf8_lossy(&request.body);
        assert!(
            !body.contains(SENTINEL),
            "no child request carries the final message: {body}"
        );
    }
}

/// The subscribe and reload bound startup; command acceptance can race
/// replay, while startup and job start retain their own promised order.
fn assert_command_startup(lines: &[Value], lo: usize, hi: usize) {
    // `docs/events.md`, "Process boundary"/"extensions_loaded": session start,
    // process start, then extension load. "Command acknowledgements": one
    // acceptance per command, with no order against the replayed prefix.
    // `docs/delegates.md`, "Events": one job/delegate start per fixture run.
    // `docs/events.md`, "`extension_ui`": ephemeral latest-state, sent to a
    // client that attaches, so its count is open and the set check sets it
    // aside.
    let window = &lines[lo + 1..hi];
    let mut settled = vec![lines[lo].clone()];
    settled.extend(
        window
            .iter()
            .filter(|line| line["kind"] != "extension_ui")
            .cloned(),
    );
    settled.push(lines[hi].clone());
    support::assert_set_between(
        &settled,
        0,
        settled.len() - 1,
        &[
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "command_accepted",
            "job_started",
            "delegate_started",
        ],
    );
    assert_eq!(answered(window, "c_go")["kind"], "command_accepted");
    // The startup prefix holds these kinds as a set; the delegate pair
    // keeps its cited order (`docs/events.md`, "Jobs").
    let startup: Vec<Value> = window
        .iter()
        .filter(|line| line["kind"] != "command_accepted" && line["kind"] != "extension_ui")
        .cloned()
        .collect();
    support::assert_kinds_multiset(
        &owned_kinds(&startup),
        &[
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "job_started",
            "delegate_started",
        ],
        &[],
        None,
        COUNT_DOC,
    );
    let job = window
        .iter()
        .find(|line| line["kind"] == "delegate_started")
        .and_then(|line| line.get("payload"))
        .and_then(|payload| payload.get("job_id"))
        .and_then(Value::as_str)
        .expect("the startup starts a delegate");
    support::assert_promised_order(
        &lines[lo..=hi],
        job,
        ("job_started", "delegate_started"),
        support::Relation::After,
        DELEGATE_START_DOC,
    );
    // `docs/events.md`, "`fiber_started`": session_started is always the
    // log's first line, so each observed extension_ui follows it; zero or
    // more may appear (`docs/events.md`, "`extension_ui`": ephemeral
    // latest-state, sent to a client that attaches, with no promised
    // count).
    let session = support::kinds(window)
        .iter()
        .position(|kind| *kind == "session_started")
        .unwrap();
    for (index, kind) in support::kinds(window).iter().enumerate() {
        if *kind == "extension_ui" {
            assert!(
                session < index,
                "extension_ui follows session_started in {window:?}"
            );
        }
    }
}

#[test]
fn startup_acknowledgement_can_join_the_replayed_prefix() {
    for ui in 1..=5 {
        for ack in 0..=6 {
            let mut lines = support::expected(&[
                "session_started",
                "fiber_started",
                "extensions_loaded",
                "job_started",
                "delegate_started",
            ]);
            for line in &mut lines {
                if line["kind"] == "job_started" || line["kind"] == "delegate_started" {
                    line["payload"]["job_id"] = json!("j_cmd");
                }
            }
            lines.insert(ui, json!({"kind": "extension_ui"}));
            lines.insert(
                ack,
                json!({"kind": "command_accepted", "payload": {"command_id": "c_go"}}),
            );
            lines.insert(
                0,
                json!({"kind": "command_accepted", "payload": {"command_id": "c_sub"}}),
            );
            lines.push(json!({"kind": "reloaded"}));
            assert_command_startup(&lines, 0, 8);
            let mut missing = lines.clone();
            missing.remove(ack + 1);
            assert!(std::panic::catch_unwind(|| assert_command_startup(&missing, 0, 7)).is_err());
            let mut duplicate = lines.clone();
            duplicate.insert(ack + 1, lines[ack + 1].clone());
            assert!(std::panic::catch_unwind(|| assert_command_startup(&duplicate, 0, 9)).is_err());
            let mut reversed = lines.clone();
            let job = reversed
                .iter()
                .position(|line| line["kind"] == "job_started")
                .unwrap();
            let delegate = reversed
                .iter()
                .position(|line| line["kind"] == "delegate_started")
                .unwrap();
            reversed.swap(job, delegate);
            assert!(std::panic::catch_unwind(|| assert_command_startup(&reversed, 0, 8)).is_err());
        }
    }
    // extension_ui floats after the session start: zero or more may
    // appear, and each observed one follows that start. The base order
    // below is the sighted session_started, extension_ui, fiber_started,
    // extensions_loaded, job_started, delegate_started.
    let mut lines = support::expected(&[
        "session_started",
        "fiber_started",
        "extensions_loaded",
        "job_started",
        "delegate_started",
    ]);
    for line in &mut lines {
        if line["kind"] == "job_started" || line["kind"] == "delegate_started" {
            line["payload"]["job_id"] = json!("j_cmd");
        }
    }
    lines.insert(1, json!({"kind": "extension_ui"}));
    lines.insert(
        2,
        json!({"kind": "command_accepted", "payload": {"command_id": "c_go"}}),
    );
    lines.insert(
        0,
        json!({"kind": "command_accepted", "payload": {"command_id": "c_sub"}}),
    );
    lines.push(json!({"kind": "reloaded"}));
    assert_command_startup(&lines, 0, 8);
    // Zero extension_ui passes: the count is open.
    let mut missing = lines.clone();
    missing.remove(2);
    assert_command_startup(&missing, 0, 7);
    // Multiple extension_ui lines pass while each follows the session start.
    let mut multiple = lines.clone();
    multiple.insert(3, json!({"kind": "extension_ui"}));
    assert_command_startup(&multiple, 0, 9);
    // An extension_ui at or before the session start fails.
    let mut early = lines.clone();
    let ui = early
        .iter()
        .position(|line| line["kind"] == "extension_ui")
        .unwrap();
    let session = early
        .iter()
        .position(|line| line["kind"] == "session_started")
        .unwrap();
    early.swap(ui, session);
    assert!(std::panic::catch_unwind(|| assert_command_startup(&early, 0, 8)).is_err());
    // A second line before the start fails even when one follows it.
    let mut mixed = multiple.clone();
    let ui = mixed
        .iter()
        .position(|line| line["kind"] == "extension_ui")
        .unwrap();
    let session = mixed
        .iter()
        .position(|line| line["kind"] == "session_started")
        .unwrap();
    mixed.swap(ui, session);
    assert!(std::panic::catch_unwind(|| assert_command_startup(&mixed, 0, 9)).is_err());
}

#[test]
fn a_reload_that_disables_the_extension_ends_its_delegate_cancelled() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(|request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        text_reply("parent-ok")
    })
    .unwrap();
    // Held: the delegate stays running across the reload below.
    let child = ProviderServer::start([text_reply(SENTINEL)]).unwrap();
    child.hold();
    providers(&setup, &parent, &child);
    setup.lua("scan", DELEGATE_INIT);
    let id = ::support::mint("s_");
    let (client, running, mut stream) = subscribed_command_session(&setup, &id);
    send(
        &client,
        r#"{"id":"c_go","command":"command","args":{"name":"go"}}"#,
    );
    stream.extend(until_session(&client, "the delegate start", |line| {
        line["kind"] == "extension_ui" && line["payload"].to_string().contains("started:")
    }));
    assert!(
        child.await_requests(1, setup.deadline),
        "the delegate child is running"
    );
    // A reload with the extension disabled: the reloaded set drops it, so
    // `retain` stops its running delegate.
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "extensions": {"fiber.test/scan": {"enabled": false}}}),
    );
    send(&client, r#"{"id":"c_reload","command":"reload"}"#);
    let reloaded = until_session(&client, "the reload", |line| line["kind"] == "reloaded");
    stream.extend(reloaded.clone());
    assert!(
        reloaded.last().unwrap()["payload"].get("failed").is_none(),
        "the reload dropped the extension cleanly: {reloaded:?}"
    );
    // The stop ends the delegate `cancelled`, and its `run` never ran:
    // no invocation marker, so no finish read either.
    stream.extend(until_session(&client, "the cancelled end", |line| {
        line["kind"] == "job_completed" && line["payload"]["status"] == "cancelled"
    }));
    assert!(
        !setup.workspace().join("run-invoked.txt").is_file(),
        "the stopped delegate ran no run"
    );
    assert!(
        !setup.workspace().join("run-out.txt").is_file(),
        "the stopped delegate wrote no finish"
    );
    assert_eq!(
        child.requests().len(),
        1,
        "the delegate ran exactly its held first request"
    );
    // The whole durable stream, in order, read before close: a
    // never-prompted session's directory is deleted on close. The
    // cancelled delegate's unfinished call still settles its
    // `usage_recorded`, copied with the delegate as origin
    // (`docs/events.md`, "Usage and notices").
    let logged = read_lines(&support::session_dir(&setup, &id).join("events.jsonl"));
    let lo = logged
        .iter()
        .position(|line| line["kind"] == "preamble_built")
        .unwrap();
    let hi = logged
        .iter()
        .position(|line| line["kind"] == "job_completed")
        .unwrap();
    // The whole durable stream as a set, read before close: a
    // never-prompted session's directory is deleted on close. The
    // cancelled delegate's unfinished call still settles its
    // `usage_recorded`, copied with the delegate as origin
    // (`docs/events.md`, "Usage and notices"); the finish keeps its cited
    // order (`docs/events.md`, "Jobs").
    let job = cancellation_kinds(
        &logged,
        lo,
        hi,
        &[
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "job_started",
            "delegate_started",
            "reloaded",
            "extensions_loaded",
            "preamble_built",
            "delegate_finished",
            "job_completed",
        ],
    );
    support::assert_promised_order(
        &logged,
        job,
        ("job_started", "delegate_started"),
        support::Relation::After,
        DELEGATE_START_DOC,
    );
    support::assert_promised_order(
        &logged,
        job,
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        DELEGATE_END_DOC,
    );
    send(&client, r#"{"id":"c_close","command":"close"}"#);
    stream.extend(until_session_close(&client));
    // The whole socket stream, in order, from the command's send to the
    // session's exit: the replayed startup, the command's delegate start,
    // the reload, and the cancelled end. `clients`, `session_status` and
    // `attention` are independently triggered (`docs/testing.md`, "Event
    // streams"), so they are set aside; every other line is pinned.
    // `extension_ui` floats against `job_started`/`delegate_started`: the
    // command writes its status after `host.delegate` returns, while the
    // loop writes `job_started` with no ordering edge between them, and
    // `delegate_started` follows the child's spawn. `job_started` always
    // precedes `delegate_started`; `extension_ui` may land before, between,
    // or after them. Those three placements are valid; anything duplicated,
    // missing or otherwise reordered fails.
    let lo = stream
        .iter()
        .position(|line| line["kind"] == "preamble_built")
        .unwrap();
    let hi = stream
        .iter()
        .position(|line| line["kind"] == "job_completed")
        .unwrap();
    let sub = stream
        .iter()
        .position(|line| is_answer(line, "c_sub"))
        .unwrap();
    let reload = stream
        .iter()
        .position(|line| line["kind"] == "reloaded")
        .unwrap();
    assert_command_startup(&stream, sub, reload);
    assert_eq!(
        answered(&stream[reload..], "c_reload")["kind"],
        "command_accepted"
    );
    assert_eq!(
        answered(&stream[hi..], "c_close")["kind"],
        "command_accepted"
    );
    // The whole socket stream as a set, from the command's send to the
    // session's exit: the replayed startup, the command's delegate start,
    // the reload, and the cancelled end. The finish keeps its cited order
    // (`docs/events.md`, "Jobs"); unpromised orders pass as sets.
    // The multiset scopes to the post-reload slice, whose composition
    // the array pins; the cited pair runs over the whole stream, where
    // the cancelled job's run is complete.
    let job = cancellation_kinds(
        &stream[reload..],
        lo - reload,
        hi - reload,
        &[
            "reloaded",
            "command_accepted",
            "extensions_loaded",
            "preamble_built",
            "delegate_finished",
            "job_completed",
            "command_accepted",
            "fiber_exited",
        ],
    );
    support::assert_promised_order(
        &stream,
        job,
        ("job_started", "delegate_started"),
        support::Relation::After,
        DELEGATE_START_DOC,
    );
    support::assert_promised_order(
        &stream,
        job,
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        DELEGATE_END_DOC,
    );
    drop(client);
    let (status, _out, stderr) = running.wait();
    assert!(status.success(), "stderr: {stderr}");
}

const ASK_END_CANCEL_START: &[&str] = &[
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
const ASK_END_CANCEL_TURN: &[&str] = &[
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "job_started",
    "delegate_started",
    "assistant_message_started",
    "text_completed",
];
const ASK_END_CANCEL_EXIT: &[&str] = &[
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "delegate_finished",
    "job_completed",
    "fiber_exited",
];
const ASK_END_CANCEL_DURABLE_SEGMENTS: &[&[&str]] = &[
    ASK_END_CANCEL_START,
    ASK_END_CANCEL_TURN,
    ASK_END_CANCEL_EXIT,
];

#[test]
fn an_ask_that_ends_while_its_command_delegate_runs_cancels_it_before_the_exit() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    // The model's first turn calls the `go` tool; the second ends the
    // turn, so the prompt ends the session. Reviewer verdicts answer
    // "allow", as the answering helper does.
    // Held: the delegate is still running when the prompt ends the session.
    // Built before the parent and shared, so the parent's responder can
    // wait for the delegate's model call before ending the turn.
    let child = Arc::new(ProviderServer::start([text_reply(SENTINEL)]).unwrap());
    child.hold();
    let deadline = setup.deadline;
    let waiting = Arc::clone(&child);
    let called = Arc::new(AtomicBool::new(false));
    let parent = ProviderServer::start_responding(move |request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if called.swap(true, Ordering::SeqCst) {
            assert!(
                waiting.await_requests(1, deadline),
                "the delegate called its model"
            );
            return text_reply("all done");
        }
        support::stream(&[function_call("call_go", "go", &json!({}))])
    })
    .unwrap();
    providers(&setup, &parent, &child);
    setup.lua("scan", DELEGATE_INIT);
    let running = Running::spawn(&setup, &["ask", "scan the tree"]);
    let (status, lines, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    // The whole stream, in order, with the independently triggered
    // `session_status` lines set aside: they carry no position relative
    // to the session's other lines (`docs/testing.md`, "Event streams").
    let kinds = owned_kinds(&lines);
    let turn_end = lines
        .iter()
        .position(|line| line["kind"] == "turn_completed")
        .unwrap();
    let job_end = lines
        .iter()
        .position(|line| line["kind"] == "job_completed")
        .unwrap();
    // The whole stream as a set, with the independently triggered
    // `session_status` lines set aside: they carry no position relative
    // to the session's other lines (`docs/testing.md`, "Event streams").
    // The finish keeps its cited order (`docs/events.md`, "Jobs").
    let job = cancellation_kinds(
        &lines,
        turn_end,
        job_end,
        &ASK_END_CANCEL_DURABLE_SEGMENTS.concat(),
    );
    support::assert_promised_order(
        &lines,
        job,
        ("job_started", "delegate_started"),
        support::Relation::After,
        DELEGATE_START_DOC,
    );
    support::assert_promised_order(
        &lines,
        job,
        ("delegate_finished", "job_completed"),
        support::Relation::JustBefore,
        DELEGATE_END_DOC,
    );
    // The normal end releases the running delegate: the ordered stream
    // already pins its `cancelled` end before the exit, and its `run`
    // never ran: no invocation marker, so no finish read either.
    let end = kinds
        .iter()
        .position(|kind| kind == "job_completed")
        .expect("no job_completed in {kinds:?}");
    let exit = kinds
        .iter()
        .position(|kind| kind == "fiber_exited")
        .expect("no fiber_exited in {kinds:?}");
    assert!(end < exit, "the cancelled end precedes the exit: {kinds:?}");
    assert_eq!(one(&lines, "job_completed")["status"], "cancelled");
    assert!(
        !setup.workspace().join("run-invoked.txt").is_file(),
        "the released delegate ran no run"
    );
    assert!(
        !setup.workspace().join("run-out.txt").is_file(),
        "the released delegate wrote no finish"
    );
    // The sentinel reached no provider request: the wake input carries
    // the job id, and the tool result carries only the start receipt.
    for request in parent.requests() {
        let body = String::from_utf8_lossy(&request.body);
        assert!(
            !body.contains(SENTINEL),
            "no parent request carries the final message: {body}"
        );
    }
}

#[test]
fn a_parent_crash_delivers_the_keeper_completed_delegate_and_backfills_usage() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    fs::write(setup.workspace().join("note.txt"), "the note\n").unwrap();
    // The parent spawns, then stalls on the receipt: the stall holds the
    // turn open, so no live copy can land while the child records below.
    let parent = ProviderServer::start_responding({
        let stage = std::sync::atomic::AtomicUsize::new(0);
        move |request: &Request| {
            let text = String::from_utf8_lossy(&request.body);
            if !text.contains(r#""tools":[{"#) {
                return cstream(&[ctext_id("p_allow", "allow"), cusage_id("p_allow", 0.0)]);
            }
            match stage.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => cstream(&[
                    ccall_id(
                        "p_spawn",
                        "delegate_spawn",
                        &json!({"description": "scan", "prompt": "say hello", "model": "fiber:pb/m"}),
                    ),
                    cusage_id("p_spawn", 0.0),
                ]),
                _ => stall(),
            }
        }
    })
    .unwrap();
    // The child reads three times, then stalls mid-turn: three generations
    // are recorded to its log, and the turn never finishes them.
    let (finish_tx, finish_rx) = mpsc::channel();
    let finish_rx = Arc::new(Mutex::new(finish_rx));
    let child = ProviderServer::start_responding({
        let stage = std::sync::atomic::AtomicUsize::new(0);
        let finish_rx = Arc::clone(&finish_rx);
        move |request: &Request| {
            let text = String::from_utf8_lossy(&request.body);
            if !text.contains(r#""tools":[{"#) {
                return cstream(&[ctext_id("c_allow", "allow"), cusage_id("c_allow", 0.0)]);
            }
            match stage.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => cstream(&[
                    ccall_id("c_1", "read", &json!({"path": "note.txt"})),
                    cusage_id("c_1", 0.02),
                ]),
                1 => cstream(&[
                    ccall_id("c_2", "read", &json!({"path": "note.txt"})),
                    cusage_id("c_2", 0.02),
                ]),
                2 => cstream(&[
                    ccall_id("c_3", "read", &json!({"path": "note.txt"})),
                    cusage_id("c_3", 0.02),
                ]),
                _ => {
                    finish_rx
                        .lock()
                        .unwrap()
                        .recv()
                        .expect("the test releases the held final reply");
                    cstream(&[ctext_id("c_final", "delegate completed")])
                }
            }
        }
    })
    .unwrap();
    providers_url(&setup, &parent.url(), &child.url(), "openai-completions");
    standing_allow(&setup);
    slow_idle(&setup);

    // Held until each side parks: the parent stalls on the receipt before
    // the child records anything, whatever the scheduling.
    parent.hold();
    child.hold();
    let id = ::support::mint("s_");
    let mut running = Running::start(
        &setup,
        &id,
        &["--model", "pa/m", "--prompt", "scan the tree"],
    );
    assert!(
        parent.await_requests(1, setup.deadline),
        "the spawn call was requested"
    );
    parent.release_one();
    assert!(
        parent.await_requests(2, setup.deadline),
        "the verdict was requested"
    );
    parent.release_one();
    assert!(
        parent.await_requests(3, setup.deadline),
        "the turn stalled on the receipt"
    );
    parent.release();
    // The parent is blocked in its stall: the child now records three
    // generations no live copy can meet, then holds its final reply until
    // after the parent dies.
    child.release();
    assert!(
        child.await_requests(4, setup.deadline),
        "the child recorded three reads and held its final reply"
    );
    let started = running.wait_line("the delegate start", |line| {
        line["kind"] == "delegate_started"
    });
    let delegate = started.last().unwrap();
    let job_id = delegate["payload"]["job_id"].as_str().unwrap().to_owned();
    let child_id = delegate["payload"]["delegate_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The kill-to-backfilled window runs under the shared success bound.
    let bound = support::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    // Subscribed before the kill: the child's exit is awaited on this
    // socket, so a finish that beats a later subscription cannot hide it.
    let child_socket = support::Socket::connect(bound, &setup.session_socket(&child_id));
    let sub = support::subscribe_direct(&child_socket);
    // The parent is gone however it died: SIGKILL to its group, which the
    // child left when it became its own leader. The remaining deadline
    // from here is the kill-to-backfilled window the resume asserts on.
    let killing = setup.deadline.left();
    fakes::kill_group(running.group, "KILL").unwrap();
    let (status, _, _) = running.wait();
    assert_eq!(status.code(), None);
    // The keeper retains the delegate after the parent dies. Let its
    // already-started final reply complete so the keeper can durably record
    // `job_completed`, then resume the parent to deliver the missing finish.
    finish_tx.send(()).unwrap();
    let lines = support::until_after(&child_socket, &sub, "the child's exit", |line| {
        line["kind"] == "fiber_exited"
    });
    assert_eq!(lines.last().unwrap()["payload"]["exit_code"], 0);
    let parent_log = sessions_in(&setup.home(), &setup.workspace())
        .join(&id)
        .join("events.jsonl");
    let completion_job = job_id.clone();
    fakes::wait_until("the keeper completion", setup.deadline, move || {
        read_lines(&parent_log).iter().any(|line| {
            line["kind"] == "job_completed" && line["payload"]["job_id"] == completion_job
        })
    });

    // Resume delivers the delegate's own result after the keeper's existing
    // completion, then copies every unseen usage record in child-log order.
    let mut resumed = Running::start(&setup, &id, &["--resume"]);
    resumed.wait_line("the delivered delegate finish", |line| {
        line["kind"] == "delegate_finished" && line["payload"]["job_id"] == job_id
    });
    let backfilled = resumed.wait_line("the backfilled copies", |line| {
        line["kind"] == "usage_recorded"
            && line["payload"]["origin_session_id"] == child_id
            && line["payload"]["generation_id"] == "c_3"
    });
    // The kill-to-backfilled window fits MUST_SUCCEED_WITHIN: child finish
    // and resume catch-up both run under the one success bound.
    let consumed = killing
        .checked_sub(setup.deadline.left())
        .expect("the deadline only shrinks");
    assert!(
        consumed < fakes::MUST_SUCCEED_WITHIN,
        "kill to backfilled takes {consumed:?}, within {:?}",
        fakes::MUST_SUCCEED_WITHIN,
    );
    let copies: Vec<_> = backfilled
        .iter()
        .filter(|line| {
            line["kind"] == "usage_recorded" && line["payload"]["origin_session_id"] == child_id
        })
        .collect();
    assert_eq!(
        copies.len(),
        3,
        "the three reads arrive in order: {copies:?}"
    );
    assert_eq!(copies[0]["payload"]["generation_id"], "c_1");
    assert_eq!(copies[1]["payload"]["generation_id"], "c_2");
    assert_eq!(copies[2]["payload"]["generation_id"], "c_3");
    let client = resumed.connect(&setup);
    support::subscribe_direct(&client);
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (status, out, stderr) = resumed.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");

    // The child's own log is the expectation: every `usage_recorded` it
    // holds, in order, is a missing source occurrence the parent never
    // saw live. The child finished cleanly while its parent was gone.
    let child_lines = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(&child_id)
            .join("events.jsonl"),
    );
    let exited = child_lines.last().unwrap().clone();
    assert_eq!(exited["kind"], "fiber_exited");
    assert_eq!(exited["payload"]["exit_code"], 0);
    let recorded: Vec<(String, Value)> = child_lines
        .iter()
        .filter(|line| line["kind"] == "usage_recorded")
        .map(|line| {
            (
                line["payload"]["generation_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                line["payload"]["cost"].clone(),
            )
        })
        .collect();
    assert!(
        recorded.len() >= 3,
        "the child recorded its three reads: {recorded:?}"
    );
    assert_eq!(
        &recorded[..3],
        &[
            ("c_1".to_owned(), json!(0.02)),
            ("c_2".to_owned(), json!(0.02)),
            ("c_3".to_owned(), json!(0.02)),
        ]
    );

    // The log pins the keeper's completion before the resumed finish, and
    // that none of the child's usage copies arrived while the parent was
    // stalled.
    let parent_lines = read_lines(
        &sessions_in(&setup.home(), &setup.workspace())
            .join(&id)
            .join("events.jsonl"),
    );
    let at = parent_lines
        .iter()
        .position(|line| line["kind"] == "job_completed" && line["payload"]["job_id"] == job_id)
        .expect("the settled end stands in the log");
    let ends: Vec<_> = parent_lines
        .iter()
        .filter(|line| line["kind"] == "job_completed" && line["payload"]["job_id"] == job_id)
        .collect();
    assert_eq!(ends.len(), 1, "one end for the job: {ends:?}");
    assert_eq!(ends[0]["payload"]["status"], "completed");
    let finish_at = parent_lines
        .iter()
        .position(|line| line["kind"] == "delegate_finished" && line["payload"]["job_id"] == job_id)
        .expect("the resume writes the delegate finish");
    // `docs/delegates.md`, "Lifetime": the resumed parent writes the
    // missing `delegate_finished` after `job_completed`. "Events" names
    // that order at the event boundary.
    assert!(
        at < finish_at,
        "keeper completion precedes resumed delivery"
    );
    let logged: Vec<(String, Value)> = parent_lines
        .iter()
        .filter(|line| {
            line["kind"] == "usage_recorded" && line["payload"]["origin_session_id"] == child_id
        })
        .map(|line| {
            (
                line["payload"]["generation_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                line["payload"]["cost"].clone(),
            )
        })
        .collect();
    assert_eq!(logged, recorded, "exactly the missing records");
    for line in parent_lines.iter().take(at) {
        assert!(
            !(line["kind"] == "usage_recorded" && line["payload"]["origin_session_id"] == child_id),
            "no live copy before the marking: {line:?}"
        );
    }
    // The resume reports the missing finish and exactly the copied usage
    // records in delegate-log order. The keeper's earlier completion is
    // already in the log, not a new resume event.
    assert_eq!(
        out.iter()
            .filter(
                |line| line["kind"] == "delegate_finished" && line["payload"]["job_id"] == job_id
            )
            .count(),
        1
    );
    let reported: Vec<String> = out
        .iter()
        .filter(|line| {
            line["kind"] == "usage_recorded" && line["payload"]["origin_session_id"] == child_id
        })
        .map(|line| {
            line["payload"]["generation_id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        reported,
        recorded
            .iter()
            .map(|(generation, _)| generation.clone())
            .collect::<Vec<_>>(),
        "the resume reports exactly the appended lines"
    );
}

/// The ids of the delegates `workspace`'s sessions started, from every
/// `delegate_started` line in their logs.
fn started_delegates(setup: &support::Setup) -> Vec<String> {
    let sessions = sessions_in(&setup.home(), &setup.workspace());
    let Ok(entries) = fs::read_dir(&sessions) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        for line in read_lines(&entry.path().join("events.jsonl")) {
            if line["kind"] == "delegate_started" {
                ids.push(
                    line["payload"]["delegate_session_id"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                );
            }
        }
    }
    ids
}

/// The delegate `id`'s event log.
fn delegate_log(setup: &support::Setup, id: &str) -> PathBuf {
    sessions_in(&setup.home(), &setup.workspace())
        .join(id)
        .join("events.jsonl")
}

/// Whether the log at `path` holds a line of `kind` that mentions
/// `needle`: how a test knows a message reached the delegate's turn.
fn log_has(path: &Path, kind: &str, needle: &str) -> bool {
    read_lines(path)
        .iter()
        .any(|line| line["kind"] == kind && line.to_string().contains(needle))
}

/// Opens the delegate row that holds `row` from the typed `/delegates`
/// view and waits for its live view's breadcrumb.
fn open_delegate_view(run: &mut Run, row: &str, breadcrumb: &str) -> Mark {
    let list_mark = run.write(b"/delegates\r");
    let grid = run.wait_screen(list_mark, "the delegates list", delegates_list_header);
    focus_row(run, row, grid);
    let view_mark = run.write(b"\r");
    run.wait_screen(view_mark, "the delegate's view", |grid| {
        grid.contents.contains(breadcrumb)
    });
    view_mark
}

/// The terminal's environment: a fake key and truecolour.
fn terminal_env() -> Vec<(&'static str, &'static str)> {
    [("FIBER_TEST_FAKE_KEY", "sk-test")]
        .into_iter()
        .chain(support::TRUECOLOUR)
        .collect()
}

/// A config where the hub exits a second after its last client leaves, so
/// the run's wait sees it go.
fn short_hub_idle(setup: &support::Setup) {
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "hub": {"idle_exit_ms": 1000}}),
    );
}

/// The index of a row that draws a labelled rule whose label holds
/// `label`, with `text` on a row below it and no other rule between.
fn rule_over_text(grid: &Grid, label: &str, text: &str) -> Option<usize> {
    // settled: only a `wait_screen` predicate calls this, so the wait is the check.
    let rows = &grid.rows;
    let rule = rows
        .iter()
        .position(|row| row.contains(label) && row.contains(" · ") && row.contains('─'))?;
    let below = rows
        .iter()
        .skip(rule + 1)
        .position(|row| row.contains(text))?;
    rows[rule + 1..rule + 1 + below]
        .iter()
        .all(|row| !row.contains('─'))
        .then_some(rule)
}

/// `docs/delegates.md`, "Talking to a delegate", and `docs/tui.md`,
/// "Turns": a parent's `delegate_message` to a running delegate joins
/// the delegate's turn and draws in the delegate's card as a `steer` rule
/// over its text. The delegate's second model call is held while its view
/// opens, so the card is folded from the live stream, not a replay.
#[test]
fn a_parents_delegate_message_draws_a_steer_rule_in_the_delegates_card() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let parent = ProviderServer::start_responding(answering(
        support::stream(&[spawn_call("fiber:pb/m")]),
        text_reply("allow"),
        "call_message",
        |job| {
            support::stream(&[function_call(
                "call_message",
                "delegate_message",
                &json!({"id": job, "message": MARK}),
            )])
        },
        support::hello(),
    ))
    .unwrap();
    let child = ProviderServer::start([text_reply("first"), text_reply("after-steer")]).unwrap();
    child.hold();
    // The message call (the parent's third request, after the spawn and its
    // verdict) is held until the delegate's first model call is in flight:
    // a steer queued before the delegate's first step drains with that
    // step's request, and the delegate would make no second call.
    parent.hold_from(3, fakes::deadline::BUDGET);
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    // The hub exits a second after its last client leaves, so the run's
    // wait sees it go.
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "pa/m", "reviewer": {"model": "pa/m"},
            "hub": {"idle_exit_ms": 1000}}),
    );

    let env: Vec<(&str, &str)> = [("FIBER_TEST_FAKE_KEY", "sk-test")]
        .into_iter()
        .chain(support::TRUECOLOUR)
        .collect();
    let mut run = Run::spawn(&setup, 160, 48, &[], &env);
    run.ready();
    let scan_mark = run.write(b"scan the tree\r");
    assert!(
        child.await_requests(1, setup.deadline),
        "the delegate's first step is in flight"
    );
    assert!(
        parent.await_requests(3, setup.deadline),
        "the parent's message call is requested"
    );
    parent.release();
    // The parent's turn ends once the message call is answered, and the
    // answer comes after the steer is queued in the delegate's inbox.
    run.wait_screen(scan_mark, "the finished parent turn", |grid| {
        grid.contents.contains("completed ·")
    });
    child.release_one();
    assert!(
        child.await_requests(2, setup.deadline),
        "the delegate's second model call after the steer"
    );
    let delegate = started_delegates(&setup).remove(0);
    let log = delegate_log(&setup, &delegate);
    fakes::wait_until("the steering_applied line", setup.deadline, move || {
        log_has(&log, "steering_applied", MARK)
    });
    let view_mark = open_delegate_view(&mut run, "scan", "› ◆ scan");
    run.wait_screen(
        view_mark,
        "the steer rule over its text, no Fiber rule beside it",
        |grid| rule_over_text(grid, "steer", MARK).is_some() && !grid.contents.contains("Fiber ·"),
    );
    child.release();
    quit(run);
}

/// `docs/tui.md`, "Turns": a session message to a running delegate draws
/// as a labelled rule carrying the sender, not as a `steer` rule. The sender
/// is the receiver's sibling, and the message goes to the receiver's own door
/// as `session_message` sends it. The receiver's second model call is held
/// while its view opens, so the card is folded from the live stream, not a replay.
#[test]
fn a_siblings_session_message_draws_a_labelled_rule_with_its_name_in_the_delegates_card() {
    const MARK2: &str = "sibling-marker-3c5e8d12";
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let spawned = Arc::new(AtomicBool::new(false));
    let parent = ProviderServer::start_responding(move |request: &Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains(r#""name":"delegate_spawn""#) {
            return text_reply("allow");
        }
        if text.contains("Started delegate") || spawned.swap(true, Ordering::SeqCst) {
            return support::hello();
        }
        support::stream(&[
            spawn_scan("one", "fiber:pb/m"),
            spawn_scan("two", "fiber:pb/m"),
        ])
    })
    .unwrap();
    let child = ProviderServer::start_responding(|request: &Request| {
        if String::from_utf8_lossy(&request.body).contains(MARK2) {
            text_reply("after-message")
        } else {
            text_reply("first")
        }
    })
    .unwrap();
    child.hold();
    providers(&setup, &parent, &child);
    standing_allow(&setup);
    short_hub_idle(&setup);

    let mut run = Run::spawn(&setup, 160, 48, &[], &terminal_env());
    run.ready();
    let scans_mark = run.write(b"start the scans\r");
    assert!(
        child.await_requests(2, setup.deadline),
        "both delegates' first steps are in flight"
    );
    run.wait_screen(scans_mark, "the finished parent turn", |grid| {
        grid.contents.contains("completed ·")
    });
    let ids = started_delegates(&setup);
    let by_prompt = |prompt: &str| {
        ids.iter()
            .find(|id| {
                fs::read_to_string(delegate_log(&setup, id))
                    .unwrap_or_default()
                    .contains(prompt)
            })
            .unwrap_or_else(|| panic!("a delegate started on {prompt:?} in {ids:?}"))
            .clone()
    };
    let receiver = by_prompt("run scan one");
    let sender = by_prompt("run scan two");
    assert_ne!(receiver, sender);

    let socket = support::Socket::connect(setup.deadline, &setup.session_socket(&receiver));
    socket.send(r#"{"id":"c_sub","command":"subscribe","args":{"level":"summary"}}"#);
    support::recv_answer(&socket, "c_sub", "the subscription");
    socket.send(
        &json!({"id": "c_msg", "command": "message",
        "args": {"from_session_id": sender, "text": MARK2}})
        .to_string(),
    );
    admission_message_enqueued(&socket);
    child.release_one();
    child.release_one();
    let answer = support::recv_answer(&socket, "c_msg", "the message take");
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
    assert!(
        child.await_requests(3, setup.deadline),
        "the receiver's second model call after the message"
    );
    let log = delegate_log(&setup, &receiver);
    fakes::wait_until("the steering_applied line", setup.deadline, {
        let log = log.clone();
        move || log_has(&log, "steering_applied", MARK2)
    });
    let applied = read_lines(&log)
        .into_iter()
        .find(|line| line["kind"] == "steering_applied")
        .unwrap();
    assert_eq!(applied["payload"]["source"], "session", "{applied}");
    assert_eq!(applied["payload"]["from_session_id"], sender, "{applied}");

    let view_mark = open_delegate_view(&mut run, "scan one", "› ◆ scan");
    run.wait_screen(
        view_mark,
        "the labelled rule over the sibling's text, not steer",
        |grid| {
            rule_over_text(grid, &sender, MARK2).is_some()
                && !grid
                    .rows
                    .iter()
                    .any(|row| row.contains("steer") && row.contains(" · "))
        },
    );
    socket.send(r#"{"id":"c_close","command":"close"}"#);
    socket.send(
        &json!({"id": "c_after_close", "command": "message",
            "args": {"from_session_id": sender, "text": "after-close"}})
        .to_string(),
    );
    let refused = support::recv_answer(&socket, "c_after_close", "the post-close message refusal");
    assert_eq!(refused["kind"], "command_rejected", "{refused}");
    assert_eq!(refused["payload"]["code"], "closing", "{refused}");
    assert_eq!(
        refused["payload"]["message"], "The session is closing and takes no session message.",
        "{refused}"
    );
    child.release();
    let close_answer = support::recv_answer(&socket, "c_close", "the close acknowledgement");
    assert_eq!(close_answer["kind"], "command_accepted", "{close_answer}");
    fakes::wait_until("the delegate exit line", setup.deadline, {
        let log = log.clone();
        move || log_has(&log, "fiber_exited", "")
    });
    quit(run);
}

/// A reader-side command behind `message` proves it reached the inbox before
/// the test releases the provider. The message's own ack needs the loop to run.
fn admission_message_enqueued(socket: &support::Socket) {
    socket.send(r#"{"id":"c_enqueued","command":"tools"}"#);
    let answer = support::recv_answer(socket, "c_enqueued", "the reader's message enqueue barrier");
    assert_eq!(answer["kind"], "command_accepted", "{answer}");
}

#[test]
fn delegate_admission_forked_run_takes_a_message_and_exits_with_a_client_attached() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let reply = tree_answering(
        support::stream(&[fork_call("say hello")]),
        text_reply("allow"),
        support::hello(),
        text_reply("fork first"),
        support::hello(),
    );
    let held = Arc::new(AtomicBool::new(false));
    let server = ProviderServer::start_responding(move |request| {
        if String::from_utf8_lossy(&request.body).contains("you are a fork of session")
            && !held.swap(true, Ordering::SeqCst)
        {
            let release_rx = release_rx.lock().unwrap();
            entered_tx.send(()).unwrap();
            let _released = Deadline::after(Duration::from_secs(40)).recv(&release_rx);
        }
        reply(request)
    })
    .unwrap();
    fork_providers(&setup, &server);
    standing_allow(&setup);
    short_hub_idle(&setup);

    let mut run = Run::spawn(&setup, 160, 48, &[], &terminal_env());
    run.ready();
    run.write(b"scan the tree\r");
    assert!(
        Deadline::after(Duration::from_secs(40))
            .recv(&entered_rx)
            .is_ok(),
        "the fork's first model request is held"
    );
    let delegate = started_delegates(&setup).remove(0);
    let log = delegate_log(&setup, &delegate);
    let fork_started = one(&read_lines(&log), "session_started");
    let parent_id = fork_started["forked_from"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let socket = support::Socket::connect(setup.deadline, &setup.session_socket(&delegate));
    socket.send(r#"{"id":"c_sub","command":"subscribe","args":{"level":"full"}}"#);
    support::recv_answer(&socket, "c_sub", "the fork subscription");
    socket.send(
        &json!({"id": "c_message", "command": "message",
            "args": {"from_session_id": parent_id, "text": "fork-message-marker"}})
        .to_string(),
    );
    admission_message_enqueued(&socket);
    // The hook answers only after the held provider call returns; do not wait
    // for the message acknowledgement while the fork's loop is streaming.
    release_tx.send(()).unwrap();
    let accepted = support::recv_answer(&socket, "c_message", "the fork message take");
    assert_eq!(accepted["kind"], "command_accepted", "{accepted}");
    fakes::wait_until("the fork's applied session message", setup.deadline, {
        let log = log.clone();
        move || log_has(&log, "steering_applied", "fork-message-marker")
    });
    fakes::wait_until("the fork's exit", setup.deadline, move || {
        log_has(&log, "fiber_exited", "")
    });
    drop(socket);
    quit(run);
}

/// A seeded orphan and its exited delegate: the sessions directory holding
/// both logs, the parent session id, the delegate's job, and the recorded
/// worktree's canonicalized path and branch.
struct SeededDelegate {
    sessions: PathBuf,
    parent: String,
    job: String,
    worktree: String,
    branch: String,
}

/// The parent's opening line: this workspace, no parent, no worktree.
fn seeded_parent_started(workspace: &str) -> Event {
    Event::SessionStarted(SessionStarted {
        parent: None,
        forked_from: None,
        rewind: None,
        worktree: None,
        supervised: false,
        ..SessionStarted::new(
            workspace.into(),
            Variables {
                path: String::new(),
                names: Vec::new(),
                source: VariablesSource::Inherited,
            },
        )
    })
}

/// The parent's job line for the delegate spawn: started, never completed.
fn seeded_job_started(job: &str) -> Event {
    Event::JobStarted(JobStarted {
        job_id: JobId(job.into()),
        tool: Some("delegate_spawn".into()),
        extension: None,
        description: "scan".into(),
        output_path: format!("artifacts/{job}.log"),

        pgid: None,
        start_time: None,
        kind: None,
    })
}

/// The parent's delegate line: an isolated Fiber delegate on the configured
/// model, carrying the recorded worktree without its repository, as a
/// delegate event does.
fn seeded_delegate_started(job: &str, child: &str, worktree: &str, branch: &str) -> Event {
    Event::DelegateStarted(DelegateStarted {
        job_id: JobId(job.into()),
        delegate_session_id: SessionId(child.into()),
        model: "fake/m".into(),
        workspace: worktree.into(),
        worktree: Some(Worktree {
            path: worktree.into(),
            branch: branch.into(),
            repository: None,
        }),
        forked_from: None,
    })
}

/// The child's opening line: the delegate's own worktree with its path,
/// branch and repository, parented to the seeding session.
fn seeded_child_started(
    worktree: &str,
    branch: &str,
    repository: &str,
    parent: &str,
    job: &str,
) -> Event {
    Event::SessionStarted(SessionStarted {
        parent: Some(Parent {
            session_id: SessionId(parent.into()),
            delegate_id: JobId(job.into()),
        }),
        forked_from: None,
        rewind: None,
        worktree: Some(Worktree {
            path: worktree.into(),
            branch: branch.into(),
            repository: Some(repository.into()),
        }),
        supervised: false,
        ..SessionStarted::new(
            worktree.into(),
            Variables {
                path: String::new(),
                names: Vec::new(),
                source: VariablesSource::Inherited,
            },
        )
    })
}

/// The child's clean exit with its final message, as its writer left it.
fn seeded_child_exit() -> Event {
    Event::FiberExited(FiberExited {
        exit_code: 0,
        usage: Usage::default(),
        final_message: Some(FinalMessage {
            final_action_id: ActionId("a_1".into()),
            text: "seeded finish".into(),
        }),
        error: None,
        suspended_on: None,
        questions: None,
    })
}

/// Stages an orphaned isolated delegate and its exited child on disk: a
/// repository workspace with a clean linked worktree, a parent log holding
/// the spawn's start lines and no completion, and a child log ending in a
/// clean exit. No process runs, so no keeper can complete the job: the
/// resume settles it from the child's log (`docs/delegates.md`, "Lifetime").
fn seed_isolated_delegate(setup: &support::Setup) -> SeededDelegate {
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    fs::write(workspace.join("base.txt"), "parent repository").unwrap();
    fakes::git::git(&workspace, &["add", "."]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "base"]);
    let parent = ::support::mint("s_");
    let child = ::support::mint("s_");
    let job = ::support::mint("j_");
    let branch = format!("fiber/{child}");
    let raw = setup.root.path().join("wt").to_string_lossy().into_owned();
    fakes::git::git(&workspace, &["worktree", "add", "-b", &branch, &raw]);
    let worktree = fs::canonicalize(&raw)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let repository = worktree::project(&workspace).to_string_lossy().into_owned();
    let sessions = log::sessions_dir(&setup.home(), &worktree::project(&workspace));
    let parent_log = log::Log::create(
        &sessions,
        SessionId(parent.clone()),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    parent_log
        .append(
            &seeded_parent_started(&workspace.to_string_lossy()),
            None,
            None,
        )
        .unwrap();
    parent_log
        .append(&seeded_job_started(&job), None, None)
        .unwrap();
    parent_log
        .append(
            &seeded_delegate_started(&job, &child, &worktree, &branch),
            None,
            None,
        )
        .unwrap();
    let child_log = log::Log::create(
        &sessions,
        SessionId(child.clone()),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    child_log
        .append(
            &seeded_child_started(&worktree, &branch, &repository, &parent, &job),
            None,
            None,
        )
        .unwrap();
    child_log
        .append(
            &Event::FiberStarted(FiberStarted {
                version: "0.0.0".into(),
                resumed: false,
                gone: Vec::new(),
            }),
            None,
            None,
        )
        .unwrap();
    child_log.append(&seeded_child_exit(), None, None).unwrap();
    // Both locks release before the resume starts, so its first pass finds
    // them free.
    drop(parent_log);
    drop(child_log);
    SeededDelegate {
        sessions,
        parent,
        job,
        worktree,
        branch,
    }
}

#[test]
fn a_resumed_parent_delivers_a_keeper_completed_delegate_result() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let seeded = seed_isolated_delegate(&setup);
    let parent_log = Log::open(
        &seeded.sessions,
        SessionId(seeded.parent.clone()),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    parent_log
        .append(
            &Event::JobCompleted(JobCompleted {
                job_id: JobId(seeded.job.clone()),
                status: Outcome::Completed,
                error: None,
                process: None,
                output_tail: None,
                notice: None,
                changed_by: None,
                protected_paths: None,
            }),
            None,
            None,
        )
        .unwrap();
    drop(parent_log);

    let before = log::read(&seeded.sessions.join(&seeded.parent)).unwrap();
    let completed_at = before
        .iter()
        .position(|line| {
            line.kind() == EventKind::JobCompleted && line.payload["job_id"] == seeded.job
        })
        .unwrap();
    assert!(
        before.iter().all(|line| {
            line.kind() != EventKind::DelegateFinished || line.payload["job_id"] != seeded.job
        }),
        "the keeper-completed parent has no finish yet"
    );

    let mut resumed = Running::start(&setup, &seeded.parent, &["--resume"]);
    let delivered = resumed.wait_line("the resumed delegate finish", |line| {
        line["kind"] == "delegate_finished" && line["payload"]["job_id"] == seeded.job
    });
    let finished = delivered.last().unwrap();
    assert_eq!(finished["payload"]["text"], "seeded finish");
    let after = log::read(&seeded.sessions.join(&seeded.parent)).unwrap();
    let finished_at = after
        .iter()
        .position(|line| {
            line.kind() == EventKind::DelegateFinished && line.payload["job_id"] == seeded.job
        })
        .unwrap();
    // `docs/delegates.md`, "Events": the resumed parent writes the missing
    // `delegate_finished` after the keeper's `job_completed`; see also
    // "Lifetime" for the delivery trigger.
    assert!(
        completed_at < finished_at,
        "keeper completion precedes delivery"
    );
    assert_eq!(
        after
            .iter()
            .filter(|line| {
                line.kind() == EventKind::DelegateFinished && line.payload["job_id"] == seeded.job
            })
            .count(),
        1
    );

    let client = resumed.connect(&setup);
    support::subscribe_direct(&client);
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (status, _, stderr) = resumed.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
}

#[test]
fn a_resumed_parent_settles_a_seeded_isolated_delegate() {
    let setup = support::Setup::new();
    let _guard = arm(&setup);
    let seeded = seed_isolated_delegate(&setup);
    // No keeper ever ran, so nothing could have completed the job: the log
    // holds the spawn's start lines and no completion.
    let staged = log::read(&seeded.sessions.join(&seeded.parent)).unwrap();
    assert!(
        staged
            .iter()
            .all(|line| line.kind() != EventKind::JobCompleted),
        "the staged parent holds no completion"
    );
    // The resume settles the child's recorded exit: the settled finish
    // reports the recorded worktree's path and branch with the shared
    // inspection's dirty bit, and the paired completion carries the clean
    // exit. The settle reports only, so the worktree directory still stands
    // after the resume (`docs/delegates.md`, "Worktrees"). Every wait below
    // rides the one setup deadline (`docs/testing.md`, "Waits and timeouts").
    let mut resumed = Running::start(&setup, &seeded.parent, &["--resume"]);
    let settled = resumed.wait_line("the settled finish", |line| {
        line["kind"] == "delegate_finished" && line["payload"]["job_id"] == seeded.job
    });
    let finished = settled.last().unwrap();
    assert_eq!(finished["payload"]["worktree"]["path"], seeded.worktree);
    assert_eq!(finished["payload"]["worktree"]["branch"], seeded.branch);
    assert_eq!(finished["payload"]["text"], "seeded finish");
    assert_eq!(finished["payload"]["worktree"]["dirty"], false);
    let completed = resumed.wait_line("the settled completion", |line| {
        line["kind"] == "job_completed" && line["payload"]["job_id"] == seeded.job
    });
    let completed = completed.last().unwrap();
    assert_eq!(completed["payload"]["status"], "completed");
    assert!(
        Path::new(&seeded.worktree).exists(),
        "the settle reports only: the worktree stands"
    );
    let client = resumed.connect(&setup);
    support::subscribe_direct(&client);
    close_now(&client);
    let _tail = support::until_close(&client);
    drop(client);
    let (status, _, stderr) = resumed.wait();
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
}
