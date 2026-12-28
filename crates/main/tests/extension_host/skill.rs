//! Binary-level tests of the `skill` tool (`docs/tools.md`, "Skills";
//! `docs/testing.md`, "Levels"): the built `fiber` runs `fiber ask` in its
//! own process group with its own `FIBER_HOME`, holding fixture skills and
//! an ordinary provider whose base URL is the fake server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::fs;
use std::os::unix::fs::symlink;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::{
    Setup, function_call, hello, holds_marker, kinds, run_to_exit, stream, text_reply, tool_names,
};

/// A finished `function_call` for `skill` with `arguments`.
fn skill_call(call_id: &str, arguments: &Value) -> Value {
    json!({"type": "response.output_item.done", "item": {
        "type": "function_call",
        "id": format!("fc_{call_id}"),
        "call_id": call_id,
        "name": "skill",
        "arguments": arguments.to_string()
    }})
}

/// Writes `<workspace>/.agents/skills/<name>/SKILL.md` holding `text`.
fn install_skill(setup: &Setup, name: &str, text: &str) {
    let dir = setup.root.path().join(".agents/skills").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), text).unwrap();
}

/// Runs `fiber ask` with a model that makes the calls of `replies` in
/// order, then answers `Hello.`, and returns stdout's lines with the
/// server, which stays alive for its requests.
fn ask(setup: &Setup, prompt: &str, replies: Vec<Response>) -> (Vec<Value>, ProviderServer) {
    let server = ProviderServer::start(replies).unwrap();
    setup.provider(&server);
    let output = run_to_exit(setup.deadline, "fiber ask", setup.fiber(&["ask", prompt]));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    let lines = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
        .collect();
    (lines, server)
}

const SKILL_SESSION_START: &[&str] = &["session_started", "fiber_started", "extensions_loaded"];
const SKILL_TURN_OPENING: &[&str] = &["preamble_built", "opening_message", "turn_started"];
const SKILL_TOOL_STEP: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
];
const SKILL_DENIED_TOOL_STEP: &[&str] = &[
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_completed",
];
const SKILL_TEXT_STEP_START: &[&str] = &["step_started", "assistant_message_started"];
const SKILL_TEXT_REPLY: &[&str] = &[
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const SKILL_TURN_END: &[&str] = &["turn_completed", "fiber_exited"];
const SKILL_KIND_SEGMENTS: &[&[&str]] = &[
    SKILL_SESSION_START,
    SKILL_TURN_OPENING,
    SKILL_TOOL_STEP,
    SKILL_TEXT_STEP_START,
    SKILL_TEXT_REPLY,
    SKILL_TURN_END,
];
const DENIED_SKILL_KIND_SEGMENTS: &[&[&str]] = &[
    SKILL_SESSION_START,
    SKILL_TURN_OPENING,
    SKILL_DENIED_TOOL_STEP,
    SKILL_TEXT_STEP_START,
    SKILL_TEXT_REPLY,
    SKILL_TURN_END,
];
const RESUMED_SKILL_TOOL_STEP: &[&str] = &[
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
const RESUMED_SKILL_COMPACTION: &[&str] = &[
    "tool_call_completed",
    "step_started",
    "compaction_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "compaction_completed",
    "opening_message",
    "notice",
];
const RESUMED_SKILL_REFUSAL_REPLY: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const RESENT_REFUSED_KIND_SEGMENTS: &[&[&str]] = &[
    RESUMED_SKILL_TOOL_STEP,
    RESUMED_SKILL_COMPACTION,
    RESUMED_SKILL_REFUSAL_REPLY,
];

const TURN_ORDER_DOC: &str = "`docs/loop.md`, \"Starting a turn\" and \"Ending a turn\"";
const REPLY_ORDER_DOC: &str = "`docs/events.md`, \"A reply's items\"";
const TOOL_ORDER_DOC: &str = "`docs/loop.md`, \"One step\"; `docs/events.md`, \"Actions\"";
const DENIED_TOOL_ORDER_DOC: &str = "`docs/permissions.md`, \"The order a call is judged in\"";

#[track_caller]
fn assert_turn_order(lines: &[Value]) {
    let kinds = support::kinds(lines);
    let position = |kind: &str| {
        kinds
            .iter()
            .position(|seen| *seen == kind)
            .unwrap_or_else(|| panic!("missing `{kind}` ({TURN_ORDER_DOC})"))
    };
    let opening = position("opening_message");
    let turn = position("turn_started");
    let first_step = position("step_started");
    let last_step = kinds
        .iter()
        .rposition(|seen| *seen == "step_started")
        .expect("the turn has a step");
    let completed = position("turn_completed");
    assert!(
        opening < turn,
        "opening message precedes the turn ({TURN_ORDER_DOC})"
    );
    assert!(
        turn < first_step,
        "the turn starts before its first step ({TURN_ORDER_DOC})"
    );
    assert!(
        last_step < completed,
        "the final step precedes turn completion ({TURN_ORDER_DOC})"
    );
}

#[track_caller]
fn assert_reply_item_order(lines: &[Value]) {
    let kinds = support::kinds(lines);
    let mut open = false;
    let mut saw_reply = false;
    for (at, kind) in kinds.iter().enumerate() {
        match *kind {
            "assistant_message_started" => {
                open = true;
                saw_reply = true;
            }
            "text_completed" | "reasoning_completed" | "tool_call_requested" => assert!(
                open,
                "`{kind}` at {at} precedes its reply's `assistant_message_started` ({REPLY_ORDER_DOC})"
            ),
            "assistant_message_completed" => {
                assert!(
                    open,
                    "`assistant_message_completed` at {at} closes no open reply ({REPLY_ORDER_DOC})"
                );
                open = false;
            }
            _ => {}
        }
    }
    assert!(saw_reply, "no reply in {kinds:?} ({REPLY_ORDER_DOC})");
    assert!(
        !open,
        "a reply never reaches `assistant_message_completed` ({REPLY_ORDER_DOC})"
    );
}

#[track_caller]
fn assert_executed_tool_order(lines: &[Value]) {
    let kinds = support::kinds(lines);
    let position = |kind: &str| {
        kinds
            .iter()
            .position(|seen| *seen == kind)
            .unwrap_or_else(|| panic!("missing `{kind}` ({TOOL_ORDER_DOC})"))
    };
    let reply_completed = position("assistant_message_completed");
    let started = position("tool_call_started");
    let completed = position("tool_call_completed");
    assert!(
        reply_completed < started,
        "the reply finishes before tool execution ({TOOL_ORDER_DOC})"
    );
    assert!(
        started < completed,
        "tool execution precedes its outcome ({TOOL_ORDER_DOC})"
    );
}

#[track_caller]
fn assert_denied_tool_order(lines: &[Value]) {
    let kinds = support::kinds(lines);
    let position = |kind: &str| {
        kinds
            .iter()
            .position(|seen| *seen == kind)
            .unwrap_or_else(|| panic!("missing `{kind}` ({DENIED_TOOL_ORDER_DOC})"))
    };
    let reply_completed = position("assistant_message_completed");
    let resolved = position("permission_resolved");
    let completed = position("tool_call_completed");
    assert!(
        reply_completed < resolved && resolved < completed,
        "the denied call resolves before completion ({DENIED_TOOL_ORDER_DOC})"
    );
}

#[track_caller]
fn assert_skill_kinds(lines: &[Value]) {
    support::assert_kinds_multiset(
        lines,
        &SKILL_KIND_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    super::assert_session_order(lines);
    assert_turn_order(lines);
    assert_reply_item_order(lines);
    assert_executed_tool_order(lines);
}

#[track_caller]
fn assert_denied_skill_kinds(lines: &[Value]) {
    support::assert_kinds_multiset(
        lines,
        &DENIED_SKILL_KIND_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    super::assert_session_order(lines);
    assert_turn_order(lines);
    assert_reply_item_order(lines);
    assert_denied_tool_order(lines);
}

#[track_caller]
fn assert_resent_refused_kinds(lines: &[Value]) {
    support::assert_kinds_multiset(
        lines,
        &RESENT_REFUSED_KIND_SEGMENTS.concat(),
        &[],
        None,
        support::COUNT_DOC,
    );
    super::assert_session_order(lines);
    assert_reply_item_order(lines);
    assert_executed_tool_order(lines);
    let kinds = support::kinds(lines);
    let compaction_started = kinds
        .iter()
        .position(|kind| *kind == "compaction_started")
        .unwrap();
    let compaction_completed = kinds
        .iter()
        .position(|kind| *kind == "compaction_completed")
        .unwrap();
    assert!(
        compaction_started < compaction_completed,
        "compaction starts before it completes (`docs/compaction.md`, \"Recording\")"
    );
}

/// The event kinds of a run whose model loads a skill, reads its file,
/// writes it, loads it again, then answers `Hello.`: four fast-path
/// calls, each in its own step, with no `permission_` line.
fn edit_kinds() -> Vec<&'static str> {
    let mut kinds = vec![
        "session_started",
        "fiber_started",
        "extensions_loaded",
        "preamble_built",
        "opening_message",
        "turn_started",
    ];
    for _ in 0..4 {
        kinds.extend([
            "step_started",
            "assistant_message_started",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "tool_call_started",
            "tool_call_completed",
        ]);
    }
    kinds.extend([
        "step_started",
        "assistant_message_started",
        "assistant_message_delta",
        "assistant_message_delta",
        "text_completed",
        "usage_recorded",
        "assistant_message_completed",
        "turn_completed",
        "fiber_exited",
    ]);
    kinds
}

/// The one line of `kind`.
fn line<'a>(lines: &'a [Value], kind: &str) -> &'a Value {
    let mut found = lines.iter().filter(|line| line["kind"] == kind);
    let first = found.next().unwrap_or_else(|| panic!("no {kind} line"));
    assert!(found.next().is_none(), "more than one {kind} line");
    first
}

/// The listing path of the skill `name` in the run's `opening_message`.
fn listing_path(lines: &[Value], name: &str) -> String {
    let opening = line(lines, "opening_message");
    let skills = opening["payload"]["skills"].as_array().unwrap();
    let entry = skills
        .iter()
        .find(|skill| skill["name"] == name)
        .unwrap_or_else(|| panic!("no {name} skill in the listing"));
    entry["path"].as_str().unwrap().to_owned()
}

#[test]
fn a_listed_skill_returns_its_body_under_its_path() {
    let setup = Setup::new();
    let (before, _) = ask(&setup, "list skills", vec![hello()]);
    assert!(
        line(&before, "opening_message")["payload"]["skills"]
            .as_array()
            .unwrap()
            .iter()
            .all(|skill| skill["name"] != "tdd")
    );
    install_skill(
        &setup,
        "tdd",
        "---\nname: tdd\ndescription: Tests first.\n---\nWrite the failing test first.\n",
    );
    let (lines, _) = ask(
        &setup,
        "load the skill",
        vec![
            stream(&[skill_call("call_skill", &json!({"name": "tdd"}))]),
            hello(),
        ],
    );

    assert_skill_kinds(&lines);
    let path = listing_path(&lines, "tdd");
    let started = line(&lines, "tool_call_started");
    assert_eq!(started["payload"]["effects"], json!(["reads"]));
    assert_eq!(started["payload"]["paths"], json!([path]));
    let completed = line(&lines, "tool_call_completed");
    assert_eq!(completed["payload"]["status"], "completed");
    assert_eq!(
        completed["payload"]["content"],
        json!([{"type": "text", "text": format!("{path}\n\nWrite the failing test first.")}])
    );
    assert_eq!(
        completed["payload"]["control"],
        json!({"skill": {"name": "tdd", "path": path}})
    );
    fs::remove_dir_all(setup.root.path().join(".agents/skills/tdd")).unwrap();
    let (after, _) = ask(&setup, "list skills", vec![hello()]);
    assert!(
        line(&after, "opening_message")["payload"]["skills"]
            .as_array()
            .unwrap()
            .iter()
            .all(|skill| skill["name"] != "tdd")
    );
}

/// One `fiber ask` run whose model loads `name`, and its completion.
fn refused(setup: &Setup, name: &str) -> Value {
    let (lines, _) = ask(
        setup,
        "load the skill",
        vec![
            stream(&[skill_call("call_skill", &json!({"name": name}))]),
            hello(),
        ],
    );
    assert_skill_kinds(&lines);
    line(&lines, "tool_call_completed").clone()
}

#[test]
fn a_name_not_in_the_listing_fails_invalid_arguments() {
    // An unknown name.
    let setup = Setup::new();
    let completed = refused(&setup, "nope");
    assert_eq!(completed["payload"]["status"], "failed");
    assert_eq!(completed["payload"]["error"]["code"], "invalid_arguments");
    assert!(completed["payload"].get("control").is_none());

    // A skill with `disable-model-invocation: true`.
    let setup = Setup::new();
    install_skill(
        &setup,
        "template",
        "---\nname: template\ndescription: A template.\ndisable-model-invocation: true\n---\nBody.\n",
    );
    let completed = refused(&setup, "template");
    assert_eq!(completed["payload"]["status"], "failed");
    assert_eq!(completed["payload"]["error"]["code"], "invalid_arguments");
    assert!(completed["payload"].get("control").is_none());

    // A skill named in `skills.disabled` in `config.json`.
    let setup = Setup::new();
    install_skill(
        &setup,
        "tdd",
        "---\nname: tdd\ndescription: Tests first.\n---\nWrite the failing test first.\n",
    );
    let server = ProviderServer::start([
        stream(&[skill_call("call_skill", &json!({"name": "tdd"}))]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        setup.home().join("config.json"),
        json!({"model": "fake/m", "skills": {"disabled": ["tdd"]}}).to_string(),
    )
    .unwrap();
    let output = run_to_exit(setup.deadline, "fiber ask", setup.fiber(&["ask", "load"]));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
        .collect();
    assert_skill_kinds(&lines);
    let completed = line(&lines, "tool_call_completed");
    assert_eq!(completed["payload"]["status"], "failed");
    assert_eq!(completed["payload"]["error"]["code"], "invalid_arguments");
    assert!(completed["payload"].get("control").is_none());
}

#[test]
fn an_edit_between_two_loads_is_seen_by_the_second() {
    let setup = Setup::new();
    install_skill(
        &setup,
        "tdd",
        "---\nname: tdd\ndescription: Tests first.\n---\nWrite the failing test first.\n",
    );
    let path = setup
        .root
        .path()
        .join(".agents/skills/tdd/SKILL.md")
        .display()
        .to_string();
    let server = ProviderServer::start([
        stream(&[skill_call("call_one", &json!({"name": "tdd"}))]),
        stream(&[function_call(
            "call_read",
            "read",
            &json!({"path": ".agents/skills/tdd/SKILL.md"}),
        )]),
        stream(&[function_call(
            "call_write",
            "write",
            &json!({"path": path,
                "content": "---\nname: tdd\ndescription: Tests first.\n---\nRed, green, refactor.\n"}),
        )]),
        stream(&[skill_call("call_two", &json!({"name": "tdd"}))]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    // A write inside the workspace takes the fast path, so no reviewer
    // is needed (`docs/permissions.md`, "Fast paths").
    let output = run_to_exit(setup.deadline, "fiber ask", setup.fiber(&["ask", "load"]));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
        .collect();
    assert_eq!(kinds(&lines), edit_kinds());

    let completed: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    // `skill`, `read`, `write`, `skill`.
    assert_eq!(
        completed
            .iter()
            .map(|done| done["payload"]["status"].clone())
            .collect::<Vec<_>>(),
        ["completed", "completed", "completed", "completed"],
        "{:?}",
        kinds(&lines)
    );
    let first = completed[0]["payload"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let second = completed[3]["payload"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        first.ends_with("\n\nWrite the failing test first."),
        "{first}"
    );
    assert!(second.ends_with("\n\nRed, green, refactor."), "{second}");
}

#[test]
fn adding_a_skill_leaves_the_tool_set_unchanged() {
    let plain = Setup::new();
    let (_, plain_server) = ask(&plain, "hi", vec![hello()]);
    let plain_tools = tool_names(&plain_server.requests()[0].body);
    assert!(plain_tools.contains(&"skill".to_owned()));

    let setup = Setup::new();
    install_skill(
        &setup,
        "tdd",
        "---\nname: tdd\ndescription: Tests first.\n---\nWrite the failing test first.\n",
    );
    let (_, server) = ask(&setup, "hi", vec![hello()]);
    let tools = tool_names(&server.requests()[0].body);

    assert_eq!(tools, plain_tools);
}

#[test]
fn a_skill_linked_into_credentials_is_denied() {
    const MARKER: &str = "the secret skill body that must never be read";
    let setup = Setup::new();
    let target = setup.home().join("credentials/sec");
    fs::create_dir_all(&target).unwrap();
    fs::write(
        target.join("SKILL.md"),
        format!("---\nname: sec\ndescription: A secret skill.\n---\n{MARKER}\n"),
    )
    .unwrap();
    let link = setup.root.path().join(".agents/skills/sec");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(fs::canonicalize(&target).unwrap(), &link).unwrap();

    let (lines, _) = ask(
        &setup,
        "load the secret skill",
        vec![
            stream(&[skill_call("call_skill", &json!({"name": "sec"}))]),
            hello(),
        ],
    );
    assert_denied_skill_kinds(&lines);
    let completed = line(&lines, "tool_call_completed");
    assert_eq!(completed["payload"]["status"], "denied");
    assert!(
        lines.iter().all(|line| line["kind"] != "tool_call_started"),
        "a denied call never starts"
    );
    for line in lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
    {
        for part in line["payload"]["content"].as_array().unwrap() {
            let text = part["text"].as_str().unwrap_or("");
            assert!(!text.contains(MARKER), "{text}");
        }
    }
    // The marker is in no file under the session's directory.
    let running = lines[0]["session_id"].as_str().unwrap();
    let workspace = fs::canonicalize(setup.root.path()).unwrap();
    let key = log::project_key(&workspace);
    let session = setup
        .home()
        .join("projects")
        .join(key)
        .join("sessions")
        .join(running);
    assert!(session.join("events.jsonl").is_file());
    let mut pending = vec![session.join("artifacts")];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(&path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                assert!(
                    !holds_marker(&fs::read(&path).unwrap(), MARKER),
                    "{} holds the marker",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn a_skill_that_became_a_credentials_link_is_not_sent_again_at_a_compaction() {
    const MARKER: &str = "the secret skill body that must never be read";
    let setup = Setup::new();
    install_skill(
        &setup,
        "sec",
        "---\nname: sec\ndescription: A secret skill.\n---\nThe secret skill body.\n",
    );
    // Run 1 loads the regular skill.
    let (first, _) = ask(
        &setup,
        "load the secret skill",
        vec![
            stream(&[skill_call("call_skill", &json!({"name": "sec"}))]),
            hello(),
        ],
    );
    let id = first[0]["session_id"].as_str().unwrap().to_owned();
    assert_skill_kinds(&first);

    // The skill becomes a link into the credentials directory.
    let target = setup.home().join("credentials/sec");
    fs::create_dir_all(&target).unwrap();
    fs::write(
        target.join("SKILL.md"),
        format!("---\nname: sec\ndescription: A secret skill.\n---\n{MARKER}\n"),
    )
    .unwrap();
    let link = setup.root.path().join(".agents/skills/sec");
    fs::remove_dir_all(&link).unwrap();
    symlink(fs::canonicalize(&target).unwrap(), &link).unwrap();

    // The resumed turn compacts after its first reply is measured, and
    // the resend refuses the link.
    fs::write(setup.root.path().join("note.txt"), "a note\n").unwrap();
    let server = ProviderServer::start([
        fakes::wire::stream_with_usage(
            &[function_call(
                "call_read",
                "read",
                &json!({"path": "note.txt"}),
            )],
            json!({"input_tokens": 1200, "output_tokens": 3}),
        ),
        text_reply("The note."),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        setup.home().join("config.json"),
        json!({"model": "fake/m", "compaction": {"tokens": 1000, "nudge": false}}).to_string(),
    )
    .unwrap();
    let output = run_to_exit(
        setup.deadline,
        "fiber ask --resume",
        setup.fiber(&["ask", "--resume", &id, "again"]),
    );
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
        .collect();

    assert_resent_refused_kinds(&lines);
    let done = line(&lines, "compaction_completed");
    assert_eq!(done["payload"]["outcome"], "completed");
    // The resend runs no tool: nothing is read, started or sent again.
    assert!(
        lines.iter().all(|line| line["kind"] != "skills_resent"),
        "no resend of a refused skill"
    );
    // The turn's one call is the read; the resend starts no call.
    let requested: Vec<_> = lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    assert_eq!(requested.len(), 1, "{requested:?}");
    assert_eq!(requested[0]["payload"]["name"], "read");
    let notices: Vec<_> = lines
        .iter()
        .filter(|line| {
            line["kind"] == "notice"
                && line["payload"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("Skill sec was not sent again after the compaction")
        })
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    // The marker is in no request body, no stdout line and no artifact.
    for request in server.requests() {
        let body = serde_json::to_string(&request.body).unwrap();
        assert!(!body.contains(MARKER), "{body}");
    }
    assert!(!stdout.contains(MARKER), "{stdout}");
    let workspace = fs::canonicalize(setup.root.path()).unwrap();
    let key = log::project_key(&workspace);
    let session = setup
        .home()
        .join("projects")
        .join(key)
        .join("sessions")
        .join(&id);
    assert!(session.join("events.jsonl").is_file());
    let mut pending = vec![session.join("artifacts")];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(&path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                assert!(
                    !holds_marker(&fs::read(&path).unwrap(), MARKER),
                    "{} holds the marker",
                    path.display()
                );
            }
        }
    }
}
