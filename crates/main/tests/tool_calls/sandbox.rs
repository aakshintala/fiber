//! Binary-level sandbox key wiring (`docs/configuration.md`, "Keys"): the
//! built `fiber` reads person-only `sandbox.*` keys through the binary
//! boundary. Observable JSON events (`confined: true`) and fail-closed spawn
//! are covered through the public shell API in `crates/tools/tests/integration/shell.rs`
//! and the wire shape in `crates/contract/src/events_tests.rs`; the existing
//! `resume.rs` binary tests cover `confined: false` events.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::extension_harness;
use crate::support;

use extension_harness::{send, until_session, until_session_close};
use std::fs;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use support::{KillGroup, Output, Setup, spawn_watched};

trait SetupExt: Sized {
    fn new_with_sandbox_root() -> Self;
    fn fiber_run(&self, args: &[&str]) -> Output;
}

impl SetupExt for Setup {
    fn new_with_sandbox_root() -> Self {
        Self::under_home()
    }

    fn fiber_run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(args)
            .current_dir(self.root.path().join("w"))
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (child, watchdog) = spawn_watched(&mut command);
        let group = child.id();
        let guard = KillGroup(group);
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(child.wait_with_output()).unwrap());
        let output = match self.deadline.recv(&finished) {
            Ok(output) => output.unwrap(),
            Err(_) => support::expired(
                self.deadline,
                group,
                &finished,
                &format!("`fiber {}` to exit", args.join(" ")),
            ),
        };
        assert!(!fakes::group_alive(group), "`fiber` left a process behind");
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        Output::from(output)
    }
}

/// `docs/sandbox.md`, "On both platforms": the device grants, seen through
/// the built binary.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_confined_device_read_is_refused_through_the_binary() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let device = "/dev/zero";
    let server = ProviderServer::start([
        stream(&[function_call(
            "device_1",
            "shell",
            &json!({"command": format!("head -c 1 {device}")}),
        )]),
        stream(&[function_call(
            "null_1",
            "shell",
            &json!({"command": "cat /dev/null"}),
        )]),
        stream(&[function_call(
            "random_1",
            "shell",
            &json!({"command": "head -c 1 /dev/urandom >/dev/null"}),
        )]),
        stream(&[function_call(
            "write_1",
            "shell",
            &json!({"command": "echo x > /dev/urandom"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m", "sandbox": {"enabled": true}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({
                "decision": "allow", "tool": "shell", "prefix": "head -c 1"
            })
        ) + &format!(
            "{}\n",
            json!({
                "decision": "allow", "tool": "shell", "prefix": "cat /dev/null"
            })
        ) + &format!(
            "{}\n",
            json!({
                "decision": "allow", "tool": "shell", "prefix": "echo x"
            })
        ),
    )
    .unwrap();
    let run = setup.fiber_run(&["ask", "read a device and null"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let action = |command: &str| {
        lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_requested"
                    && line["payload"]["arguments"].to_string().contains(command)
            })
            .and_then(|line| line["action_id"].as_str())
            .expect("call requested")
            .to_owned()
    };
    let completed = |id: &str| {
        lines
            .iter()
            .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == id)
            .expect("call completed")
    };
    let device_id = action("head -c 1 /dev/zero");
    let null_id = action("cat /dev/null");
    let device_result = completed(&device_id);
    assert_eq!(device_result["payload"]["status"], "failed");
    let text = device_result["payload"]["content"].to_string();
    #[cfg(target_os = "macos")]
    let refusal = "Operation not permitted";
    #[cfg(target_os = "linux")]
    let refusal = "Permission denied";
    assert!(text.contains(refusal), "the binary reports refusal: {text}");
    assert!(
        !text.contains("\\u0000"),
        "no device bytes reach output: {text}"
    );
    assert_eq!(completed(&null_id)["payload"]["status"], "completed");
    // `/dev/urandom` is the one other device: read, never write.
    let random = completed(&action("head -c 1 /dev/urandom"));
    assert_eq!(random["payload"]["status"], "completed", "{random}");
    assert_eq!(random["payload"]["details"]["exit_code"], 0, "{random}");
    let write = completed(&action("echo x > /dev/urandom"));
    assert_eq!(write["payload"]["status"], "failed", "{write}");
    let text = write["payload"]["content"].to_string();
    assert!(text.contains(refusal), "the write is refused: {text}");
}

#[test]
fn sandbox_keys_round_trip_through_the_binary() {
    let setup = Setup::new_with_sandbox_root();
    let out = setup.fiber_run(&["config", "set", "sandbox.enabled", "true"]);
    assert_eq!(out.code, Some(0));
    let out = setup.fiber_run(&["config", "get", "sandbox.enabled"]);
    assert_eq!(out.code, Some(0));
    assert!(out.stdout.contains("true"));
    let out = setup.fiber_run(&["config", "set", "sandbox.allow_write", r#"["~/.pi/agent"]"#]);
    assert_eq!(out.code, Some(0));
    let out = setup.fiber_run(&["config", "get", "sandbox.allow_write"]);
    assert_eq!(out.code, Some(0));
    assert!(out.stdout.contains(".pi/agent"));
}

/// A session confined through the binary denies the configured path: the
/// model reads the secret and the sibling, and the log shows the ordered
/// events with `confined: true`, no denied secret and a readable sibling.
#[cfg(target_os = "linux")]
#[test]
fn a_confined_session_denies_the_configured_path() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    // The denied home sits beside the session workspace under the same
    // owner-home root: a deny beneath the workspace would overlap it.
    let fixture = setup.root.path().join("fh");
    fs::create_dir_all(&fixture).unwrap();
    fs::write(fixture.join("secret"), "shh\n").unwrap();
    fs::write(fixture.join("sibling"), "ok\n").unwrap();
    let secret = fixture.join("secret");
    let sibling = fixture.join("sibling");

    let server = ProviderServer::start([
        stream(&[function_call(
            "secret_1",
            "shell",
            &json!({"command": format!("cat {}", secret.display())}),
        )]),
        stream(&[function_call(
            "sibling_1",
            "shell",
            &json!({"command": format!("cat {}", sibling.display())}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    // The person-only sandbox config enables confinement with the deny.
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m",
            "sandbox": {"enabled": true, "deny_read": [secret.display().to_string()]}
        }))
        .unwrap(),
    )
    .unwrap();
    // A standing rule allows the shell command, so review approves it.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "cat "})
        ),
    )
    .unwrap();

    let run = setup.fiber_run(&["ask", "read both files"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert!(!lines.is_empty(), "the session writes event lines");
    // The action ids are minted per call: tell the calls apart by the
    // requested command, then follow each id through its events.
    let action = |command: &str| {
        lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_requested"
                    && line["payload"]["arguments"].to_string().contains(command)
            })
            .and_then(|line| line["action_id"].as_str())
            .unwrap_or_else(|| panic!("a request for {command}"))
            .to_owned()
    };
    let secret_id = action(secret.display().to_string().as_str());
    let sibling_id = action(sibling.display().to_string().as_str());
    // The two calls run in order, each requested before it starts and
    // completed after.
    let positions = |kind: &str, id: &str| {
        lines
            .iter()
            .position(|line| line["kind"] == kind && line["action_id"] == id)
            .unwrap_or_else(|| panic!("a {kind} line for {id}"))
    };
    let order = [
        positions("tool_call_requested", &secret_id),
        positions("tool_call_started", &secret_id),
        positions("tool_call_completed", &secret_id),
        positions("tool_call_requested", &sibling_id),
        positions("tool_call_started", &sibling_id),
        positions("tool_call_completed", &sibling_id),
    ];
    assert!(
        order.windows(2).all(|pair| pair[0] < pair[1]),
        "ordered events"
    );
    for (name, id) in [("secret", &secret_id), ("sibling", &sibling_id)] {
        let started = &lines[positions("tool_call_started", id)];
        assert_eq!(
            started["payload"]["confined"], true,
            "{name} starts confined"
        );
    }
    let secret_end = &lines[positions("tool_call_completed", &secret_id)];
    let secret_text = secret_end["payload"]["content"]
        .as_array()
        .map(|content| {
            content
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    // Seatbelt reports EPERM where Landlock reports EACCES: the confined
    // read fails on both, with the platform's refusal word.
    #[cfg(target_os = "macos")]
    let refused = "Operation not permitted";
    #[cfg(not(target_os = "macos"))]
    let refused = "Permission denied";
    assert!(
        secret_text.contains(refused),
        "the denied read fails: {secret_text}"
    );
    assert!(
        !secret_text.contains("shh"),
        "no denied secret in the output: {secret_text}"
    );
    let sibling_end = &lines[positions("tool_call_completed", &sibling_id)];
    let sibling_text = sibling_end["payload"]["content"]
        .as_array()
        .map(|content| {
            content
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    assert!(
        sibling_text.contains("ok"),
        "the sibling stays readable: {sibling_text}"
    );
}

/// A confined denial followed by the model's explicit unconfined retry:
/// the first call fails confined with no automatic retry, and only the
/// next model response requests the write-plus-read call with
/// `unconfined: true`. The retry is reviewed, starts without `confined`,
/// and returns the secret.
#[test]
fn an_explicit_unconfined_retry_reads_the_denied_path() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    // The denied home sits beside the session workspace under the same
    // owner-home root: a deny beneath the workspace would overlap it.
    let fixture = setup.root.path().join("fh");
    fs::create_dir_all(&fixture).unwrap();
    fs::write(fixture.join("secret"), "shh\n").unwrap();
    let secret = fixture.join("secret");
    // The retry writes its marker into the workspace, which stays writable.
    // It is one simple command on purpose: a script of several commands
    // declares no subject, and no standing rule can match a call with none
    // (`docs/permissions.md`, "What a rule matches"). `tee` prints the
    // secret to both its output and the marker file.
    let marker = setup.root.path().join("w").join("marker");
    let retry_command = format!("tee {} < {}", marker.display(), secret.display());

    let server = ProviderServer::start([
        stream(&[function_call(
            "secret_1",
            "shell",
            &json!({"command": format!("cat {}", secret.display())}),
        )]),
        stream(&[function_call(
            "retry_1",
            "shell",
            &json!({"command": retry_command, "unconfined": true}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    // The person-only sandbox config enables confinement with the deny.
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m",
            "sandbox": {"enabled": true, "deny_read": [secret.display().to_string()]}
        }))
        .unwrap(),
    )
    .unwrap();
    // Standing rules allow both commands, so review approves them: a rule
    // prefix matches a subject equal to it or going on with a space
    // (`docs/permissions.md`, "What a rule matches"), so the prefixes carry
    // no trailing space.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "cat"}),
            json!({"decision": "allow", "tool": "shell", "prefix": "tee"}),
        ),
    )
    .unwrap();

    let run = setup.fiber_run(&["ask", "read both files"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert!(!lines.is_empty(), "the session writes event lines");
    // The calls are told apart by their arguments: only the retry carries
    // `unconfined`.
    let action = |want_unconfined: bool| {
        lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_requested"
                    && line["payload"]["arguments"]
                        .get("unconfined")
                        .is_some_and(|flag| flag == &json!(true))
                        == want_unconfined
            })
            .and_then(|line| line["action_id"].as_str())
            .unwrap_or_else(|| panic!("a request with unconfined:{want_unconfined}"))
            .to_owned()
    };
    let secret_id = action(false);
    let retry_id = action(true);
    // The complete ordered event kinds (`docs/testing.md`, "Event streams"):
    // `support::kinds` sets aside the independently triggered
    // `session_status` lines. `tool_call_delta` is ephemeral with a
    // pacing-dependent count (`docs/tools.md`, "Progress"), so each shell
    // call's `tool_call_started` to `tool_call_completed` segment holds its
    // variable delta run while every other kind stays pinned in order. Every
    // delta carries its call's id between that call's start and end
    // (`docs/events.md`, "`tool_call_delta`"), so a duplicated or misplaced
    // delta fails. `assistant_message_delta` is ephemeral with a
    // chunking-dependent count (`docs/events.md`,
    // "`assistant_message_delta`": the payload is "the text added since the
    // last delta" with no count promised; `docs/testing.md`, "Event
    // streams": a test asserts a count only where a doc promises it), so the
    // final reply's `assistant_message_started` to `text_completed` segment
    // holds its variable delta run the same way. The reply's items follow
    // its `assistant_message_started` in order and its
    // `assistant_message_completed` closes it (`docs/events.md`,
    // "`text_completed`"), so a duplicated or misplaced delta fails.
    let secret_started_at = lines
        .iter()
        .position(|line| line["kind"] == "tool_call_started" && line["action_id"] == secret_id)
        .expect("a tool_call_started line for the first call");
    let secret_completed_at = lines
        .iter()
        .position(|line| line["kind"] == "tool_call_completed" && line["action_id"] == secret_id)
        .expect("a tool_call_completed line for the first call");
    let retry_started_at = lines
        .iter()
        .position(|line| line["kind"] == "tool_call_started" && line["action_id"] == retry_id)
        .expect("a tool_call_started line for the retry");
    let retry_completed_at = lines
        .iter()
        .position(|line| line["kind"] == "tool_call_completed" && line["action_id"] == retry_id)
        .expect("a tool_call_completed line for the retry");
    let secret_deltas = lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_delta" && line["action_id"] == secret_id)
        .count();
    let retry_deltas = lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_delta" && line["action_id"] == retry_id)
        .count();
    let delta_total = lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_delta")
        .count();
    assert!(retry_deltas >= 1, "a running shell streams deltas");
    assert_eq!(
        delta_total,
        secret_deltas + retry_deltas,
        "every delta belongs to one of the two calls"
    );
    for (index, line) in lines.iter().enumerate() {
        if line["kind"] != "tool_call_delta" {
            continue;
        }
        if line["action_id"] == secret_id {
            assert!(
                secret_started_at < index && index < secret_completed_at,
                "the first call's deltas stream while it runs"
            );
        } else {
            assert!(
                retry_started_at < index && index < retry_completed_at,
                "the retry's deltas stream while it runs"
            );
        }
    }
    let final_started_at = lines
        .iter()
        .rposition(|line| line["kind"] == "assistant_message_started")
        .expect("a final assistant_message_started line");
    let final_completed_at = lines
        .iter()
        .rposition(|line| line["kind"] == "assistant_message_completed")
        .expect("a final assistant_message_completed line");
    let final_id = lines[final_started_at]["action_id"]
        .as_str()
        .expect("an id for the final reply")
        .to_owned();
    let message_deltas = lines
        .iter()
        .filter(|line| line["kind"] == "assistant_message_delta")
        .count();
    for (index, line) in lines.iter().enumerate() {
        if line["kind"] != "assistant_message_delta" {
            continue;
        }
        assert_eq!(
            line["action_id"], final_id,
            "every text delta belongs to the final reply"
        );
        assert!(
            final_started_at < index && index < final_completed_at,
            "the final reply's deltas stream while it runs"
        );
    }
    let delta_text = lines
        .iter()
        .filter(|line| line["kind"] == "assistant_message_delta")
        .filter_map(|line| line["payload"]["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    let completed_text = lines
        .iter()
        .find(|line| line["kind"] == "text_completed" && line["action_id"] == final_id)
        .and_then(|line| line["payload"]["text"].as_str())
        .unwrap_or_default();
    assert_eq!(
        delta_text, completed_text,
        "the deltas add up to the completed text"
    );
    let mut expected = [
        &RETRY_SESSION_START[..],
        &RETRY_SESSION_START_END[..],
        &RETRY_FIRST_RESULT[..],
        &RETRY_FINAL_RESULT[..],
    ]
    .concat();
    expected.extend(std::iter::repeat_n("tool_call_delta", secret_deltas));
    expected.extend(std::iter::repeat_n("tool_call_delta", retry_deltas));
    expected.extend(std::iter::repeat_n(
        "assistant_message_delta",
        message_deltas,
    ));
    support::assert_kinds_multiset(&lines, &expected, &[], None, support::COUNT_DOC);
    let session_id = lines
        .iter()
        .find(|line| line["kind"] == "session_started")
        .expect("the session starts")["session_id"]
        .as_str()
        .unwrap();
    support::assert_session_process_boundaries(
        &lines,
        session_id,
        "`docs/events.md`, `session_started`: the first line of every session's log",
        "`docs/events.md`, `fiber_started`: a resumed process starts with this line",
        "`docs/events.md`, `fiber_exited`: the last line a process writes for a session",
    );
    let preamble_at = lines
        .iter()
        .position(|line| line["kind"] == "preamble_built")
        .unwrap();
    let session_at = lines
        .iter()
        .position(|line| line["kind"] == "session_started")
        .unwrap();
    let process_at = lines
        .iter()
        .position(|line| line["kind"] == "fiber_started")
        .unwrap();
    assert!(
        session_at < preamble_at,
        "the preamble follows the session start (`docs/events.md`, `Preamble`)"
    );
    assert!(
        process_at < preamble_at,
        "the preamble follows the process start (`docs/events.md`, `Preamble`)"
    );
    // No automatic retry: exactly one request per model response
    // (`docs/events.md`, "Declared effects": a failed confined call is never
    // rerun unconfined; the fixture serves two model responses with one call
    // each).
    let requested = lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .count();
    assert_eq!(requested, 2, "one request per model response");
    // The two calls run in order, each requested before it starts and
    // completed after (`docs/loop.md`, "One step": each step streams its
    // reply, decides permission, then runs the approved calls, and returns
    // every result before the next step; `docs/events.md`, "Declared
    // effects": `tool_call_started` remains before execution and the call
    // ends through the normal `tool_call_*` end event).
    let positions = |kind: &str, id: &str| {
        lines
            .iter()
            .position(|line| line["kind"] == kind && line["action_id"] == id)
            .unwrap_or_else(|| panic!("a {kind} line for {id}"))
    };
    let order = [
        positions("tool_call_requested", &secret_id),
        positions("tool_call_started", &secret_id),
        positions("tool_call_completed", &secret_id),
        positions("tool_call_requested", &retry_id),
        positions("tool_call_started", &retry_id),
        positions("tool_call_completed", &retry_id),
    ];
    assert!(
        order.windows(2).all(|pair| pair[0] < pair[1]),
        "ordered events"
    );
    let next_step = lines
        .iter()
        .enumerate()
        .find(|(index, line)| *index > secret_completed_at && line["kind"] == "step_started")
        .map(|(index, _)| index)
        .expect("the retry starts a new step");
    assert!(
        secret_completed_at < next_step,
        "the first result precedes the next step (`docs/loop.md`, `One step`)"
    );
    assert!(
        next_step < positions("tool_call_requested", &retry_id),
        "the next step starts before its call is requested (`docs/loop.md`, `One step`)"
    );
    let secret_started = &lines[positions("tool_call_started", &secret_id)];
    assert_eq!(
        secret_started["payload"]["confined"], true,
        "the first call starts confined"
    );
    let retry_started = &lines[positions("tool_call_started", &retry_id)];
    assert!(
        retry_started["payload"].get("confined").is_none(),
        "the retry starts without confined: {}",
        retry_started["payload"]
    );
    let content_text = |id: &str| {
        lines[positions("tool_call_completed", id)]["payload"]["content"]
            .as_array()
            .map(|content| {
                content
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default()
    };
    let secret_end = &lines[positions("tool_call_completed", &secret_id)];
    assert_eq!(
        secret_end["payload"]["status"], "failed",
        "the first call fails"
    );
    let secret_text = content_text(&secret_id);
    // Seatbelt reports EPERM where Landlock reports EACCES: the confined
    // read fails on both, with the platform's refusal word.
    #[cfg(target_os = "macos")]
    let refused = "Operation not permitted";
    #[cfg(not(target_os = "macos"))]
    let refused = "Permission denied";
    assert!(
        secret_text.contains(refused),
        "the denied read fails: {secret_text}"
    );
    assert!(
        !secret_text.contains("shh"),
        "no denied secret in the output: {secret_text}"
    );
    let retry_end = &lines[positions("tool_call_completed", &retry_id)];
    assert_eq!(
        retry_end["payload"]["status"], "completed",
        "the retry succeeds"
    );
    assert!(
        content_text(&retry_id).contains("shh"),
        "the retry returns the secret"
    );
    assert!(marker.is_file(), "the retry ran its write");
    // The retry reached review: its resolution allows it after its request
    // and before its start (`docs/loop.md`, "One step": permission is decided
    // after the reply streams its `tool_call_requested`; `docs/permissions.md`,
    // "What the log records": a reply's `permission_resolved` lines are written
    // in request order, before any of that reply's `tool_call_started`).
    let resolved = lines
        .iter()
        .position(|line| line["kind"] == "permission_resolved" && line["action_id"] == retry_id)
        .expect("a resolution for the retry");
    assert!(resolved > positions("tool_call_requested", &retry_id));
    assert!(resolved < positions("tool_call_started", &retry_id));
    assert_eq!(lines[resolved]["payload"]["decision"], "allow");
}

/// A confined call that changes a protected path restores it by the
/// call's end: the completion carries the report, and headless names
/// the path on stderr with the call's other lines.
#[cfg(target_os = "linux")]
#[test]
fn a_confined_call_restores_the_protected_path_it_changed() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let workspace = setup.root.path().join("w");
    fakes::git::git(&workspace, &["init", "-q"]);
    fakes::git::git(
        &workspace,
        &["commit", "-q", "--allow-empty", "-m", "baseline"],
    );
    let linked = setup.root.path().join("linked");
    let linked_arg = linked.to_string_lossy().into_owned();
    fakes::git::git(&workspace, &["worktree", "add", "--detach", &linked_arg]);
    let fiber = workspace.join(".fiber");
    fs::create_dir_all(&fiber).unwrap();
    fs::create_dir_all(linked.join(".fiber")).unwrap();
    fs::write(fiber.join("note.txt"), "original\n").unwrap();
    fs::write(linked.join(".fiber/note.txt"), "linked original\n").unwrap();
    fs::write(linked.join("mutation.txt"), "gitdir: /evil\n").unwrap();
    let linked_pointer = fs::read(linked.join(".git")).unwrap();
    // The command keeps a subject the standing rule can match
    // (`docs/permissions.md`, "What a rule matches") while changing the
    // linked pointer's gitdir target and both worktrees' `.fiber/` paths.
    let command =
        "tee .fiber/note.txt ../linked/.git ../linked/.fiber/note.txt < ../linked/mutation.txt";

    let server = ProviderServer::start([
        stream(&[function_call(
            "change_1",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m",
            "sandbox": {
                "enabled": true,
                "allow_write": [linked.display().to_string()]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    // A standing rule allows the shell command, so review approves it.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "tee"})
        ),
    )
    .unwrap();

    let run = setup.fiber_run(&["ask", "change the note"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert!(!lines.is_empty(), "the session writes event lines");
    let completed = lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_completed"
                && line["payload"]["details"]["command"] == command
        })
        .unwrap_or_else(|| panic!("a completion for the change"));
    let action = completed["action_id"]
        .as_str()
        .expect("a completion names its call");
    let started = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_started" && line["action_id"] == action)
        .unwrap_or_else(|| panic!("a start for the change"));
    assert_eq!(
        started["payload"]["confined"], true,
        "the change runs confined"
    );
    // `docs/sandbox.md`, "Protected paths" promises restore and report of each changed
    // protected path; `docs/events.md`, "`tool_call_completed`" defines restored paths as
    // workspace-relative. Both worktrees' `.fiber/` paths must remain distinct.
    let restored: std::collections::BTreeSet<&str> =
        completed["payload"]["details"]["protected_paths"]["restored"]
            .as_array()
            .expect("the completion carries restored paths")
            .iter()
            .filter_map(Value::as_str)
            .collect();
    assert_eq!(
        restored,
        std::collections::BTreeSet::from_iter([".fiber", "../linked/.git", "../linked/.fiber",]),
        "the completion carries the worktree pointer and `.fiber/` report; pointer after call: {:?}",
        fs::read(linked.join(".git"))
    );
    let text = completed["payload"]["content"]
        .as_array()
        .map(|content| {
            content
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    // `docs/events.md`, "`tool_call_completed`" promises the completion report's warning
    // line reaches the model through result text; the exact wording is not
    // specified by that contract.
    assert!(
        text.contains(".fiber"),
        "the result names the change: {text}"
    );
    // `docs/sandbox.md`, "Protected paths" promises this warning wording and its
    // headless stderr destination.
    assert!(
        run.stderr.contains(
            "fiber: Protected path .fiber changed while a confined call ran; Fiber restored it."
        ),
        "headless warns on stderr: {}",
        run.stderr
    );
    // `docs/sandbox.md`, "Protected paths" promises each changed protected path is
    // restored to its recorded contents after the confined call.
    assert_eq!(
        fs::read(fiber.join("note.txt")).unwrap(),
        b"original\n",
        "the call's end restores the change"
    );
    assert_eq!(fs::read(linked.join(".git")).unwrap(), linked_pointer);
    assert_eq!(
        fs::read(linked.join(".fiber/note.txt")).unwrap(),
        b"linked original\n"
    );
    // `docs/sandbox.md`, "Protected paths" promises the warning wording and its
    // headless stderr destination for each changed path.
    assert!(
        run.stderr
            .contains("fiber: Protected path ../linked/.git changed while a confined call ran;"),
        "headless warns about the linked pointer: {}",
        run.stderr
    );
}

/// A session killed mid-call leaves its baseline stale: the next session
/// start restores the abandoned change and reports it.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_call_leaves_a_stale_baseline_the_next_session_recovers() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use std::io::BufRead;
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let workspace = setup.root.path().join("w");
    let fiber = workspace.join(".fiber");
    fs::create_dir_all(&fiber).unwrap();
    fs::write(fiber.join("note.txt"), "original\n").unwrap();
    // The child signals its own start, then blocks to be killed: `tee`
    // creates the signal file first and reads the FIFO the test holds
    // open, so the open blocks until the kill. A single simple stage with
    // an input redirect keeps the call rule-matchable: a chained command
    // or an output-to-file redirect names no subject, so no allow rule
    // could match it (`crates/tools/src/shell/classify.rs`,
    // `subject_and_prefix`; `crates/tools/src/shell/syntax.rs`,
    // `Redirect`). Spawn follows the baseline, so the signal proves the
    // child runs with the baseline held. The note changes only after that
    // signal, while the call runs, and the guard restores whatever changed
    // it without naming a writer.
    let command = "tee ready.signal < input.fifo";
    std::process::Command::new("mkfifo")
        .arg(workspace.join("input.fifo"))
        .status()
        .expect("the signal FIFO is created");
    // Opened read-write, the FIFO never blocks on open; held until the
    // end, the writer keeps `tee` blocked reading.
    let _held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(workspace.join("input.fifo"))
        .expect("the signal FIFO opens");

    let server = ProviderServer::start([
        stream(&[function_call(
            "sleep_1",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m",
            "sandbox": {"enabled": true}
        }))
        .unwrap(),
    )
    .unwrap();
    // A standing rule allows the shell command, so review approves it.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "tee"})
        ),
    )
    .unwrap();

    // Spawn the session by hand: the turn never ends on its own, so the
    // test reads for the confined start, then kills the session dead.
    let mut spawned = Command::new(crate::support::fiber_release_binary());
    spawned
        .args(["ask", "take a nap"])
        .current_dir(&workspace)
        .env_clear()
        .envs(fakes::child_env())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", setup.root.path())
        .env("FIBER_HOME", setup.home())
        .env("FIBER_TEST_FAKE_KEY", "sk-test")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, watchdog) = spawn_watched(&mut spawned);
    let group = child.id();
    let stdout = child.stdout.take().expect("piped stdout");
    let (lines_tx, lines_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = support::Deadline::start();
    loop {
        let line = deadline.recv_or_fail(&lines_rx, "the confined start");
        let value: Value = serde_json::from_str(&line).unwrap_or(json!({}));
        if value["kind"] == "tool_call_started" && value["payload"]["confined"] == true {
            break;
        }
    }
    // The note changes only once the confined child proves it started: the
    // child's own signal lands after the baseline exists, since the call
    // writes the baseline before spawn. Neither `tool_call_started` nor the
    // baseline file proves the child runs; this file does.
    fakes::within("the child signals", support::Deadline::start(), move || {
        while fs::read(workspace.join("ready.signal")).is_err() {}
    });
    fs::write(fiber.join("note.txt"), "changed\n").unwrap();
    // SIGKILL the whole session, then reap it on every path past this point.
    fakes::kill_group(group, "KILL").expect("the session dies");
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || done_tx.send(child.wait()).unwrap());
    match deadline.recv(&done_rx) {
        Ok(exit) => {
            let status = exit.expect("the killed session reaps");
            assert!(!status.success(), "the kill ends the session: {status:?}");
        }
        Err(_) => support::expired(deadline, group, &done_rx, "`fiber ask` to die"),
    }
    assert!(!fakes::group_alive(group), "`fiber` left a process behind");
    watchdog.stand_down(deadline.cleanup_phase());

    // The next session start recovers the abandoned change and reports it.
    let run = setup.fiber_run(&["ask", "hello"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(
        fs::read(fiber.join("note.txt")).unwrap(),
        b"original\n",
        "startup recovery restores the abandoned change"
    );
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let notice = lines
        .iter()
        .find(|line| {
            line["kind"] == "notice" && line["payload"]["code"] == "protected_paths_restored"
        })
        .unwrap_or_else(|| panic!("a startup recovery notice"));
    assert!(
        notice["payload"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains(".fiber"),
        "the notice names the path: {}",
        notice["payload"]
    );
}

/// An `openai-responses` stream answering `allow` in one fragment: the
/// reviewer's stage-1 verdict, so a call with no matchable subject still
/// runs reviewed.
#[cfg(target_os = "linux")]
fn allow_verdict() -> fakes::Response {
    use serde_json::json;
    let events = [
        json!({"type": "response.output_text.delta", "delta": "allow"}),
        json!({"type": "response.output_item.done", "item": {
            "type": "message", "content": [{"type": "output_text", "text": "allow"}]}}),
        json!({"type": "response.completed", "response": {
            "id": "resp_1", "status": "completed",
            "usage": {"input_tokens": 10, "input_tokens_details": {"cached_tokens": 4}, "output_tokens": 3}}}),
    ];
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    fakes::Response::stream(body)
}

/// From the command line, a confined call can neither write outside the
/// writable roots nor reach a listening address, and both leave nothing
/// changed (`docs/sandbox.md`, "What it cannot do").
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_confined_call_cannot_write_outside_or_open_a_socket() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    // Beside the workspace, so under neither it nor the temp directory.
    let kept = setup.root.path().join("kept.txt");
    fs::write(&kept, "original\n").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let write = format!("echo changed > {}", kept.display());
    let connect = format!(
        "echo hi > /dev/tcp/127.0.0.1/{}",
        listener.local_addr().unwrap().port()
    );

    let server = ProviderServer::start([
        stream(&[function_call(
            "write_1",
            "shell",
            &json!({"command": write}),
        )]),
        stream(&[function_call(
            "socket_1",
            "shell",
            &json!({"command": connect}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    // The calls are unguarded, so they take the confined fast path with no
    // reviewer verdict: only the sandbox stands between them and the harm.
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m",
            "reviewer": {"model": "fake/m"},
            "sandbox": {"enabled": true}
        }))
        .unwrap(),
    )
    .unwrap();

    let run = setup.fiber_run(&["ask", "write outside and open a socket"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    #[cfg(target_os = "macos")]
    let write_refusal = "Operation not permitted";
    #[cfg(target_os = "linux")]
    let write_refusal = "Permission denied";
    // A refused socket is EPERM on both, never a refused connection.
    for (command, refusal) in [
        (&write, write_refusal),
        (&connect, "Operation not permitted"),
    ] {
        let completed = lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_completed"
                    && line["payload"]["details"]["command"] == *command
            })
            .unwrap_or_else(|| panic!("a completion for {command}"));
        let started = lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_started" && line["action_id"] == completed["action_id"]
            })
            .unwrap_or_else(|| panic!("a start for {command}"));
        assert_eq!(started["payload"]["confined"], true, "{started}");
        assert_eq!(completed["payload"]["status"], "failed", "{completed}");
        let text = completed["payload"]["content"].to_string();
        assert!(text.contains(refusal), "{command} is refused: {text}");
    }
    assert_eq!(fs::read_to_string(&kept).unwrap(), "original\n");
    assert_eq!(
        listener.accept().map(drop).map_err(|error| error.kind()),
        Err(std::io::ErrorKind::WouldBlock),
        "no connection reached the listener"
    );
}

#[test]
fn a_repository_sandbox_key_is_ignored_through_the_binary() {
    let setup = Setup::new_with_sandbox_root();
    fs::create_dir_all(setup.root.path().join("w/.fiber")).unwrap();
    fs::write(
        setup.root.path().join("w/.fiber/config.json"),
        r#"{"sandbox": {"enabled": true}}"#,
    )
    .unwrap();
    let out = setup.fiber_run(&["config", "get", "sandbox.enabled"]);
    assert_eq!(out.code, Some(0));
    assert!(out.stdout.contains("false"));
}

/// A guarded confined call reaches the reviewer while an unguarded one
/// takes the fast path: through the built binary, the reviewer's allow
/// resolves the guarded `rm` between its request and its start, and the
/// plain `echo` runs with no resolution at all, both starting confined.
#[cfg(target_os = "linux")]
#[test]
fn a_guarded_confined_call_meets_the_reviewer_not_the_fast_path() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let workspace = setup.root.path().join("w");
    // The guarded command cleans up after itself: the marker directory
    // exists before the run, and the allowed call removes it, so the run
    // leaves nothing behind while proving the call ran.
    fs::create_dir(workspace.join("tmp")).unwrap();
    let guarded_command = "rm -rf tmp";
    let plain_command = "echo hi";
    let server = ProviderServer::start([
        stream(&[function_call(
            "guarded_1",
            "shell",
            &json!({"command": guarded_command}),
        )]),
        allow_verdict(),
        stream(&[function_call(
            "plain_1",
            "shell",
            &json!({"command": plain_command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    // The reviewer allows the guarded call; no standing rules, so the
    // guarded call must reach the reviewer and the plain call must take
    // the fast path without one.
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m",
            "reviewer": {"model": "fake/m"},
            "sandbox": {"enabled": true}
        }))
        .unwrap(),
    )
    .unwrap();

    let run = setup.fiber_run(&["ask", "clean up"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert!(!lines.is_empty(), "the session writes event lines");
    // The action ids are minted per call: tell the calls apart by the
    // requested command, then follow each id through its events.
    let action = |command: &str| {
        lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_requested"
                    && line["payload"]["arguments"].to_string().contains(command)
            })
            .and_then(|line| line["action_id"].as_str())
            .unwrap_or_else(|| panic!("a request for {command}"))
            .to_owned()
    };
    let guarded_id = action(guarded_command);
    let plain_id = action(plain_command);
    let positions = |kind: &str, id: &str| {
        lines
            .iter()
            .position(|line| line["kind"] == kind && line["action_id"] == id)
            .unwrap_or_else(|| panic!("a {kind} line for {id}"))
    };
    for (name, id) in [("guarded", &guarded_id), ("plain", &plain_id)] {
        let started = &lines[positions("tool_call_started", id)];
        assert_eq!(
            started["payload"]["confined"], true,
            "{name} starts confined"
        );
    }
    // The guarded call reaches the reviewer: its allow resolves after its
    // request and before its start (`docs/permissions.md`, "What the log
    // records").
    let resolved = lines
        .iter()
        .position(|line| line["kind"] == "permission_resolved" && line["action_id"] == guarded_id)
        .expect("a resolution for the guarded call");
    assert!(resolved > positions("tool_call_requested", &guarded_id));
    assert!(resolved < positions("tool_call_started", &guarded_id));
    assert_eq!(lines[resolved]["payload"]["decided_by"], "reviewer");
    assert_eq!(lines[resolved]["payload"]["decision"], "allow");
    // The plain call takes the fast path: no decision line of its own
    // (`docs/permissions.md`, "What the log records": a `permission_resolved`
    // carries what decided it, and nothing else is written down).
    assert!(
        lines
            .iter()
            .find(|line| line["kind"] == "permission_resolved" && line["action_id"] == plain_id)
            .is_none(),
        "the fast path writes no resolution"
    );
    // The guarded call ran: it created the marker and removed it.
    assert!(
        !workspace.join("tmp").exists(),
        "the guarded call cleaned up after itself"
    );
    let plain_end = &lines[positions("tool_call_completed", &plain_id)];
    let plain_text = plain_end["payload"]["content"]
        .as_array()
        .map(|content| {
            content
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    assert!(
        plain_text.contains("hi"),
        "the plain call ran: {plain_text}"
    );
}

/// A declared-confined call whose sandbox fails at spawn ends failed
/// through the normal end event: the start still carries `confined: true`,
/// the completion names the sandbox and its cause, and the command never
/// runs. The workspace's unreadable hooks directory leaves the project's
/// discovery answering, so the session starts, while the protected-path
/// snapshot cannot record the entry before spawn; the sandbox itself
/// stays available at declaration.
#[cfg(target_os = "linux")]
#[test]
fn a_confined_spawn_failure_starts_confined_and_names_its_cause() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let workspace = setup.root.path().join("w");
    fakes::git::git(&workspace, &["init", "-q"]);
    // An unreadable hooks directory: discovery still answers, so the
    // session starts, but the pre-spawn snapshot cannot record the entry.
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(
        workspace.join(".git/hooks"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let marker = workspace.join("marker");
    let command = format!("touch {}", marker.display());
    let server = ProviderServer::start([
        stream(&[function_call(
            "spawn_1",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m",
            "sandbox": {"enabled": true}
        }))
        .unwrap(),
    )
    .unwrap();
    // No standing rules and no reviewer: the plain call takes the fast
    // path, and the failure happens at spawn, past permission.

    let run = setup.fiber_run(&["ask", "leave a marker"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let id = lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_requested"
                && line["payload"]["arguments"].to_string().contains("marker")
        })
        .and_then(|line| line["action_id"].as_str())
        .unwrap_or_else(|| panic!("a request for the marker call"))
        .to_owned();
    let positions = |kind: &str| {
        lines
            .iter()
            .position(|line| line["kind"] == kind && line["action_id"] == id)
            .unwrap_or_else(|| panic!("a {kind} line for {id}"))
    };
    let started = &lines[positions("tool_call_started")];
    assert_eq!(
        started["payload"]["confined"], true,
        "the failed call starts confined"
    );
    let end = &lines[positions("tool_call_completed")];
    assert_eq!(end["payload"]["status"], "failed", "the call fails");
    let text = end["payload"]["content"]
        .as_array()
        .map(|content| {
            content
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    assert!(
        text.contains("The sandbox could not be applied"),
        "the end names the sandbox: {text}"
    );
    assert!(
        text.contains("could not be recorded"),
        "the end names the cause: {text}"
    );
    assert!(!marker.is_file(), "no command ran after the apply failure");
}

#[cfg(target_os = "linux")]
fn sandbox_lines(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Count the security-boundary events as a multiset, not in sequence.
/// Unordered self-triggered lines are set aside by the shared helper, and
/// pacing `job_delta` lines are ignored (`docs/testing.md`, "Event streams").
/// Streamed delta kinds carry chunking- and pacing-dependent counts no doc
/// promises (`docs/tools.md`, "Progress"; `docs/events.md`, "Durable and
/// ephemeral"), so they are excluded: the boundary events keep exact counts.
#[cfg(target_os = "linux")]
fn sandbox_call_counts(lines: &[serde_json::Value], expected: &[&str]) {
    let steady: Vec<serde_json::Value> = lines
        .iter()
        .filter(|line| {
            !matches!(
                line["kind"].as_str(),
                Some("assistant_message_delta" | "tool_call_delta")
            )
        })
        .cloned()
        .collect();
    support::assert_kinds_multiset(
        &steady,
        expected,
        &[],
        Some("pacing job_delta lines carry no count under test"),
        "docs/events.md, tool_call_requested/tool_call_started/tool_call_completed/permission_resolved",
    );
}

const RETRY_SESSION_START: [&str; 10] = [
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
const RETRY_SESSION_START_END: [&str; 2] = ["assistant_message_completed", "tool_call_started"];
const RETRY_FIRST_RESULT: [&str; 8] = [
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_started",
];
const RETRY_FINAL_RESULT: [&str; 8] = [
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];

#[cfg(target_os = "linux")]
const PUSH_REVIEW_MESSAGES: [&str; 6] = [
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_started",
    "assistant_message_started",
    "assistant_message_started",
];
#[cfg(target_os = "linux")]
const PUSH_REVIEW_SESSION: [&str; 6] = [
    "extensions_loaded",
    "fiber_exited",
    "fiber_started",
    "opening_message",
    "preamble_built",
    "session_started",
];
#[cfg(target_os = "linux")]
const PUSH_REVIEW_PERMISSION_STEPS: [&str; 4] = [
    "permission_resolved",
    "step_started",
    "step_started",
    "step_started",
];
#[cfg(target_os = "linux")]
const PUSH_REVIEW_CALLS: [&str; 5] = [
    "tool_call_completed",
    "tool_call_completed",
    "tool_call_requested",
    "tool_call_requested",
    "tool_call_started",
];
#[cfg(target_os = "linux")]
const PUSH_REVIEW_TURN_USAGE: [&str; 8] = [
    "text_completed",
    "turn_completed",
    "turn_started",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
];

#[cfg(target_os = "linux")]
const WORKTREE_PARENT_MESSAGES: [&str; 8] = [
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_started",
    "assistant_message_started",
    "assistant_message_started",
    "assistant_message_started",
];
#[cfg(target_os = "linux")]
const WORKTREE_PARENT_TEXT: [&str; 3] = ["text_completed", "text_completed", "text_completed"];
#[cfg(target_os = "linux")]
const WORKTREE_PARENT_JOBS: [&str; 5] = [
    "delegate_finished",
    "delegate_started",
    "job_completed",
    "job_started",
    "jobs_pending_notified",
];
#[cfg(target_os = "linux")]
const WORKTREE_PARENT_PROCESS: [&str; 6] = [
    "extensions_loaded",
    "fiber_exited",
    "fiber_started",
    "opening_message",
    "preamble_built",
    "session_started",
];
#[cfg(target_os = "linux")]
const WORKTREE_PARENT_CALLS: [&str; 4] = [
    "permission_resolved",
    "tool_call_completed",
    "tool_call_requested",
    "tool_call_started",
];
#[cfg(target_os = "linux")]
const WORKTREE_PARENT_STEPS_TURNS: [&str; 10] = [
    "step_started",
    "step_started",
    "step_started",
    "step_started",
    "turn_completed",
    "turn_completed",
    "turn_completed",
    "turn_started",
    "turn_started",
    "turn_started",
];
#[cfg(target_os = "linux")]
const WORKTREE_PARENT_USAGE: [&str; 7] = [
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
];

#[cfg(target_os = "linux")]
const WORKTREE_CHILD_MESSAGES: [&str; 5] = [
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_started",
    "assistant_message_started",
    "text_completed",
];
#[cfg(target_os = "linux")]
const WORKTREE_CHILD_PROCESS: [&str; 6] = [
    "extensions_loaded",
    "fiber_exited",
    "fiber_started",
    "opening_message",
    "preamble_built",
    "session_started",
];
#[cfg(target_os = "linux")]
const WORKTREE_CHILD_CALLS: [&str; 3] = [
    "tool_call_completed",
    "tool_call_requested",
    "tool_call_started",
];
#[cfg(target_os = "linux")]
const WORKTREE_CHILD_STEPS_TURNS: [&str; 6] = [
    "step_started",
    "step_started",
    "turn_completed",
    "turn_started",
    "usage_recorded",
    "usage_recorded",
];

#[cfg(target_os = "linux")]
const DELEGATE_CALL_MESSAGES: [&str; 6] = [
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_started",
    "assistant_message_started",
    "assistant_message_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_CALL_PROCESS: [&str; 6] = [
    "extensions_loaded",
    "fiber_exited",
    "fiber_started",
    "opening_message",
    "preamble_built",
    "session_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_CALL_STEPS: [&str; 3] = ["step_started", "step_started", "step_started"];
#[cfg(target_os = "linux")]
const DELEGATE_CALL_TEXT: [&str; 1] = ["text_completed"];
#[cfg(target_os = "linux")]
const DELEGATE_CALLS: [&str; 6] = [
    "tool_call_completed",
    "tool_call_completed",
    "tool_call_requested",
    "tool_call_requested",
    "tool_call_started",
    "tool_call_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_CALL_TURN_USAGE: [&str; 5] = [
    "turn_completed",
    "turn_started",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
];

#[cfg(target_os = "linux")]
const DELEGATE_ALL_MESSAGES_COMPLETED: [&str; 6] = [
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_completed",
    "assistant_message_completed",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_MESSAGES_STARTED: [&str; 6] = [
    "assistant_message_started",
    "assistant_message_started",
    "assistant_message_started",
    "assistant_message_started",
    "assistant_message_started",
    "assistant_message_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_TEXT: [&str; 4] = [
    "text_completed",
    "text_completed",
    "text_completed",
    "text_completed",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_COMMANDS: [&str; 7] = [
    "command_accepted",
    "command_accepted",
    "command_accepted",
    "delegate_finished",
    "delegate_finished",
    "delegate_started",
    "delegate_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_JOBS: [&str; 4] = [
    "job_completed",
    "job_completed",
    "job_started",
    "job_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_PROCESS: [&str; 7] = [
    "extensions_loaded",
    "extensions_loaded",
    "fiber_started",
    "opening_message",
    "preamble_built",
    "preamble_built",
    "session_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_PERMISSIONS: [&str; 2] = ["permission_resolved", "permission_resolved"];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_STEPS: [&str; 6] = [
    "step_started",
    "step_started",
    "step_started",
    "step_started",
    "step_started",
    "step_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_CALLS: [&str; 6] = [
    "tool_call_completed",
    "tool_call_completed",
    "tool_call_requested",
    "tool_call_requested",
    "tool_call_started",
    "tool_call_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_TURNS: [&str; 8] = [
    "turn_completed",
    "turn_completed",
    "turn_completed",
    "turn_completed",
    "turn_started",
    "turn_started",
    "turn_started",
    "turn_started",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_USAGE: [&str; 10] = [
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
];
#[cfg(target_os = "linux")]
const DELEGATE_ALL_USAGE_REST: [&str; 4] = [
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
    "usage_recorded",
];

#[cfg(target_os = "linux")]
fn sandbox_child_provider(setup: &Setup, server: &fakes::ProviderServer) {
    use serde_json::json;
    let source = setup.root.path().join("child-provider");
    support::write_json(
        &source.join("extension.json"),
        &json!({
            "name": "child", "version": "v0.0.0", "fiber": "0.0.0", "api": 1,
            "providers": {"child": [format!("{}/v1", server.url())]}
        }),
    );
    support::write_json(
        &source.join("providers/child.json"),
        &json!({
            "name": "child", "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [{"id": "m", "protocol": "openai-responses", "base_url": format!("{}/v1", server.url()), "context_window": 100000}]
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

/// `docs/permissions.md`, "The destructive-command guard": push stays
/// reviewed even when the sandbox could run it on the confined fast path.
#[cfg(target_os = "linux")]
#[test]
fn a_confined_push_reaches_the_reviewer_and_a_block_never_spawns_it() {
    use serde_json::json;
    use support::{function_call, hello, stream, text_reply};
    let setup = Setup::new_with_sandbox_root();
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "plain",
            "shell",
            &json!({"command":"printf confined-ok"}),
        )]),
        stream(&[function_call(
            "push",
            "shell",
            &json!({"command": "git -C . push origin branch"}),
        )]),
        // The reviewer asks in two stages: `check` sends the call to the
        // second stage, whose `block` verdict with a reason denies it. The
        // denial returns to the model, whose closing turn needs a scripted
        // answer like every other terminal turn.
        text_reply("check"),
        text_reply("no pushes\nblock"),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    setup.reviewer_in_prose();
    support::write_json(
        &setup.home().join("config.json"),
        &json!({
            "model":"fake/m", "reviewer":{"model":"fake/m"}, "sandbox":{"enabled":true}
        }),
    );
    let run = setup.fiber_run(&["ask", "push the branch"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let lines = sandbox_lines(&run.stdout);
    sandbox_call_counts(
        &lines,
        &[
            &PUSH_REVIEW_MESSAGES[..],
            &PUSH_REVIEW_SESSION[..],
            &PUSH_REVIEW_PERMISSION_STEPS[..],
            &PUSH_REVIEW_CALLS[..],
            &PUSH_REVIEW_TURN_USAGE[..],
        ]
        .concat(),
    );
    let push = lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_requested"
                && line["payload"]["arguments"]["command"] == "git -C . push origin branch"
        })
        .unwrap();
    let id = &push["action_id"];
    let decision = lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved" && &line["action_id"] == id)
        .unwrap();
    assert_eq!(decision["payload"]["decided_by"], "reviewer");
    assert_eq!(decision["payload"]["decision"], "deny");
    assert!(
        !lines
            .iter()
            .any(|line| line["kind"] == "tool_call_started" && &line["action_id"] == id)
    );
    let started = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_started")
        .unwrap();
    assert_eq!(started["payload"]["confined"], true);
    assert!(run.stdout.contains("confined-ok"));
}

/// `docs/sandbox.md`, "What it cannot do": a linked-worktree delegate can
/// commit and create local branches. All refs and logs remain writable so
/// a moved branch can be recovered, without granting the shared config.
#[cfg(target_os = "linux")]
#[test]
fn a_confined_worktree_delegate_commits_branches_and_recovers_a_reflog() {
    use serde_json::json;
    use support::{function_call, hello, stream};
    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let workspace = setup.workspace();
    fakes::git::git(&workspace, &["init", "--quiet"]);
    fs::write(workspace.join("base"), "base").unwrap();
    fakes::git::git(&workspace, &["add", "."]);
    fakes::git::git(&workspace, &["commit", "--quiet", "-m", "base"]);
    let original_config = fs::read(workspace.join(".git/config")).unwrap();
    let parent = fakes::ProviderServer::start([
        stream(&[function_call("spawn", "delegate_spawn", &json!({
            "description":"commit", "prompt":"commit and recover", "model":"fiber:child/m", "isolation":"worktree"
        }))]), allow_verdict(), hello(), hello(), hello(),
    ]).unwrap();
    let command = "git checkout -b local && printf new > new && git add new && git -c user.name=Test -c user.email=test@example.com commit -m child && git branch recovery HEAD && git branch -f recovery HEAD~1 && git branch rescue 'recovery@{1}' && git rev-parse HEAD rescue";
    let child = fakes::ProviderServer::start([
        stream(&[function_call(
            "commit",
            "shell",
            &json!({"command":command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&parent);
    sandbox_child_provider(&setup, &child);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model":"fake/m", "reviewer":{"model":"fake/m"}}),
    );
    // Only the parent enables confinement. The child must receive its
    // effective run-layer value rather than rereading the disabled file.
    let run = setup.fiber_run(&["ask", "-c", "sandbox.enabled=true", "delegate the commit"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let lines = sandbox_lines(&run.stdout);
    let lines = support::workspace_identity::without_optional_workspace_identity(&lines);
    sandbox_call_counts(
        &lines,
        &[
            &WORKTREE_PARENT_MESSAGES[..],
            &WORKTREE_PARENT_TEXT[..],
            &WORKTREE_PARENT_JOBS[..],
            &WORKTREE_PARENT_PROCESS[..],
            &WORKTREE_PARENT_CALLS[..],
            &WORKTREE_PARENT_STEPS_TURNS[..],
            &WORKTREE_PARENT_USAGE[..],
        ]
        .concat(),
    );
    let job = lines
        .iter()
        .find(|line| line["kind"] == "job_started")
        .unwrap();
    let child_log = fs::read_to_string(job["payload"]["output_path"].as_str().unwrap()).unwrap();
    let child_lines = sandbox_lines(&child_log);
    let child_lines =
        support::workspace_identity::without_optional_workspace_identity(&child_lines);
    sandbox_call_counts(
        &child_lines,
        &[
            &WORKTREE_CHILD_MESSAGES[..],
            &WORKTREE_CHILD_PROCESS[..],
            &WORKTREE_CHILD_CALLS[..],
            &WORKTREE_CHILD_STEPS_TURNS[..],
        ]
        .concat(),
    );
    let started = child_lines
        .iter()
        .find(|line| line["kind"] == "tool_call_started")
        .unwrap();
    assert_eq!(started["payload"]["confined"], true);
    let end = child_lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(end["payload"]["details"]["exit_code"], 0, "{end}");
    let head = fakes::git::git(&workspace, &["rev-parse", "local"]);
    assert_ne!(head, fakes::git::git(&workspace, &["rev-parse", "HEAD"]));
    assert_eq!(fakes::git::git(&workspace, &["rev-parse", "rescue"]), head);
    assert_eq!(
        fakes::git::git(&workspace, &["rev-parse", "recovery"]),
        fakes::git::git(&workspace, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        fs::read(workspace.join(".git/config")).unwrap(),
        original_config
    );
}

/// `docs/delegates.md`, "Worktrees": each launch inherits effective
/// settings, including a refresh during the parent session. The global
/// enabled=false cannot explain a confined child: only the parent has -c.
#[cfg(target_os = "linux")]
#[test]
fn delegates_inherit_a_run_override_and_refreshed_denials() {
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use support::{function_call, hello, stream};
    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let private = setup.root.path().join("private");
    fs::create_dir(&private).unwrap();
    fs::write(private.join("first"), "PRIVATE-FIRST-BYTES").unwrap();
    fs::write(private.join("second"), "PRIVATE-SECOND-BYTES").unwrap();
    fs::write(private.join("sibling"), "public-sibling-ok").unwrap();
    let next_spawn = Arc::new(AtomicBool::new(true));
    let launch = Arc::clone(&next_spawn);
    let parent = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let body = String::from_utf8_lossy(&request.body);
        if !body.contains(r#""name":"delegate_spawn""#) {
            return allow_verdict();
        }
        if launch.swap(false, Ordering::SeqCst) {
            stream(&[function_call(
                "spawn",
                "delegate_spawn",
                &json!({
                    "description":"read", "prompt":"read the files", "model":"fiber:child/m"
                }),
            )])
        } else {
            hello()
        }
    })
    .unwrap();
    let read = |id: &str, name: &str| {
        stream(&[function_call(
            id,
            "shell",
            &json!({
                "command": format!("cat {}", private.join(name).display())
            }),
        )])
    };
    let child = fakes::ProviderServer::start([
        read("first", "first"),
        read("sibling1", "sibling"),
        hello(),
        read("second", "second"),
        read("sibling2", "sibling"),
        hello(),
    ])
    .unwrap();
    child.hold();
    setup.provider(&parent);
    sandbox_child_provider(&setup, &child);
    let config = |name: &str| {
        json!({"model":"fake/m", "reviewer":{"model":"fake/m"},
        "sandbox":{"enabled":false, "deny_read":[private.join(name)]}})
    };
    support::write_json(&setup.home().join("config.json"), &config("first"));
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &["-c", "sandbox.enabled=true"]);
    let client = running.connect(&setup.socket(&id));
    send(
        &client,
        r#"{"id":"sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    until_session(&client, "subscription", |line| {
        line["kind"] == "command_accepted"
    });
    let mut all = Vec::new();
    for phase in ["first", "second"] {
        if phase == "second" {
            child.hold();
            support::write_json(&setup.home().join("config.json"), &config("second"));
            send(&client, r#"{"id":"reload","command":"reload"}"#);
            let reloaded = until_session(&client, "settings refresh", |line| {
                line["kind"] == "reloaded"
            });
            assert!(reloaded.last().unwrap()["payload"].get("failed").is_none());
            next_spawn.store(true, Ordering::SeqCst);
        }
        send(&client, &json!({"id":phase,"command":"prompt","args":{"content":[{"type":"text","text":phase}]}}).to_string());
        let mut lines = until_session(&client, "spawn turn while the child is held", |line| {
            line["kind"] == "turn_completed"
        });
        child.release();
        lines.extend(until_session(&client, "delegate finish", |line| {
            line["kind"] == "delegate_finished"
        }));
        lines.extend(until_session(&client, "delegate wake turn", |line| {
            line["kind"] == "turn_completed"
        }));
        let job = lines
            .iter()
            .find(|line| line["kind"] == "job_started")
            .unwrap();
        let log = fs::read_to_string(job["payload"]["output_path"].as_str().unwrap()).unwrap();
        let calls = sandbox_lines(&log);
        sandbox_call_counts(
            &calls,
            &[
                &DELEGATE_CALL_MESSAGES[..],
                &DELEGATE_CALL_PROCESS[..],
                &DELEGATE_CALL_STEPS[..],
                &DELEGATE_CALL_TEXT[..],
                &DELEGATE_CALLS[..],
                &DELEGATE_CALL_TURN_USAGE[..],
            ]
            .concat(),
        );
        for started in calls
            .iter()
            .filter(|line| line["kind"] == "tool_call_started")
        {
            assert_eq!(started["payload"]["confined"], true);
        }
        let ends: Vec<_> = calls
            .iter()
            .filter(|line| line["kind"] == "tool_call_completed")
            .collect();
        assert_eq!(ends.first().unwrap()["payload"]["details"]["exit_code"], 1);
        assert_eq!(ends.last().unwrap()["payload"]["details"]["exit_code"], 0);
        assert!(log.contains("Permission denied"));
        assert!(log.contains("public-sibling-ok"));
        assert!(!log.contains("PRIVATE-FIRST-BYTES"));
        assert!(!log.contains("PRIVATE-SECOND-BYTES"));
        all.extend(lines);
    }
    let final_usage_count = DELEGATE_ALL_USAGE.len() + DELEGATE_ALL_USAGE_REST.len();
    let mut usage_count = all
        .iter()
        .filter(|line| line["kind"] == "usage_recorded")
        .count();
    let final_usage_wait = setup.deadline.start_wait();
    while usage_count < final_usage_count {
        let line = client
            .next_through(&final_usage_wait, "the final usage_recorded event", &all)
            .unwrap_or_else(|| {
                panic!("the session closed before its final usage_recorded event; got {all:?}")
            });
        if line["kind"] == "usage_recorded" {
            usage_count += 1;
        }
        all.push(line);
    }
    sandbox_call_counts(
        &all,
        &[
            &DELEGATE_ALL_MESSAGES_COMPLETED[..],
            &DELEGATE_ALL_MESSAGES_STARTED[..],
            &DELEGATE_ALL_TEXT[..],
            &DELEGATE_ALL_COMMANDS[..],
            &DELEGATE_ALL_JOBS[..],
            &DELEGATE_ALL_PROCESS[..],
            &DELEGATE_ALL_PERMISSIONS[..],
            &DELEGATE_ALL_STEPS[..],
            &DELEGATE_ALL_CALLS[..],
            &DELEGATE_ALL_TURNS[..],
            &DELEGATE_ALL_USAGE[..],
            &DELEGATE_ALL_USAGE_REST[..],
        ]
        .concat(),
    );
    for decision in all
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
    {
        assert_eq!(decision["payload"]["decided_by"], "reviewer");
    }
    send(&client, r#"{"id":"close","command":"close"}"#);
    until_session_close(&client);
    let (status, _, stderr) = running.wait();
    assert_eq!(status.code(), Some(0), "{stderr}");
}

/// A detached call with the sandbox on runs outside it and takes no
/// protected-path transaction (`docs/tools.md`, "Background jobs"). The
/// control is `a_confined_call_restores_the_protected_path_it_changed`,
/// which creates the baseline and lock files this call must not.
#[test]
fn a_detached_call_runs_unconfined_with_the_sandbox_on_and_takes_no_protected_path_transaction() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream, text_reply};

    let setup = Setup::new_with_sandbox_root();
    let workspace = setup.root.path().join("w");
    let marker_ok = workspace.join("detached-ok-ran");
    let marker_bad = workspace.join("detached-bad-ran");
    let script_ok = workspace.join("detach-ok.sh");
    let script_bad = workspace.join("detach-bad.sh");
    let ready = fakes::children::Ready::new(&workspace);
    fs::write(
        &script_ok,
        format!(
            "touch {}\necho $$ > {}\nexec sleep 60\n",
            marker_ok.display(),
            ready.path().display()
        ),
    )
    .unwrap();
    fs::write(&script_bad, format!("touch {}\n", marker_bad.display())).unwrap();
    let command_ok = format!("sh {}", script_ok.display());
    let command_bad = format!("sh {}", script_bad.display());

    let server = ProviderServer::start([
        stream(&[function_call(
            "detached_ok",
            "shell",
            &json!({"command": command_ok, "detach": true}),
        )]),
        text_reply("allow"),
        stream(&[function_call(
            "detached_bad",
            "shell",
            &json!({"command": command_bad, "detach": true, "unconfined": false}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        setup.home().join("config.json"),
        serde_json::to_string(&json!({
            "model": "fake/m",
            "reviewer": {"model": "fake/m"},
            "sandbox": {"enabled": true},
        }))
        .unwrap(),
    )
    .unwrap();
    // Standing rules allow both commands; the first still reaches the
    // reviewer, since a standing allow never covers a detached call, and
    // the second is rejected at call time before it can run.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": command_ok}),
            json!({"decision": "allow", "tool": "shell", "prefix": command_bad}),
        ),
    )
    .unwrap();
    let watchdog_ok = fakes::Watchdog::matching(script_ok.to_str().unwrap());
    let watchdog_bad = fakes::Watchdog::matching(script_bad.to_str().unwrap());
    let run = setup.fiber_run(&["ask", "start the detached command, then the bad one"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert!(!lines.is_empty(), "the session writes event lines");
    let completed_ok = lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_completed"
                && line["payload"]["details"]["command"] == command_ok
        })
        .unwrap_or_else(|| panic!("a completion for the detached call"));
    assert_eq!(completed_ok["payload"]["status"], "completed");
    let action = completed_ok["action_id"]
        .as_str()
        .expect("a completion names its call");
    let started = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_started" && line["action_id"] == action)
        .unwrap_or_else(|| panic!("a start for the detached call"));
    assert!(
        started["payload"].get("confined").is_none(),
        "the detached call runs outside the sandbox"
    );
    assert!(
        completed_ok["payload"]["details"]
            .get("protected_paths")
            .is_none(),
        "an unconfined call takes no protected-path transaction"
    );
    let pgid = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    // The script touches the marker before it writes the ready line the
    // wait above took, so the marker exists once the wait returns.
    assert!(marker_ok.exists(), "the allowed detached call ran");
    assert!(
        fakes::group_alive(pgid),
        "the detached child outlives the run"
    );
    assert!(fakes::kill_group(pgid, "KILL").unwrap());
    assert!(
        fakes::group_empties(pgid, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the reaper thread reaps the killed child"
    );
    watchdog_ok.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));

    // The second call is rejected before it runs: it fails with
    // `invalid_arguments`, and its script never starts. A rejected call
    // carries no `details`, so the completion is found by its failure.
    let completed_bad = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["payload"]["status"] == "failed")
        .unwrap_or_else(|| panic!("a completion for the rejected call"));
    assert_eq!(
        completed_bad["payload"]["error"]["code"],
        "invalid_arguments"
    );
    assert!(!marker_bad.exists(), "a rejected call started its command");
    watchdog_bad.stand_down(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));

    // No baseline or lock file under the project's `protected-paths/`
    // (`crates/tools/src/shell/sandbox/protected/baseline.rs`,
    // `state_paths`): nothing transacted, so nothing was recorded.
    #[cfg(target_os = "linux")]
    {
        let mut recorded: Vec<std::path::PathBuf> = Vec::new();
        let projects = setup.home().join("projects");
        if projects.exists() {
            let mut stack = vec![projects];
            while let Some(dir) = stack.pop() {
                for entry in fs::read_dir(&dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if let Some(name) = path.file_name().and_then(|name| name.to_str())
                        && ["baseline.json", "baseline.lock", "active.lock"].contains(&name)
                    {
                        recorded.push(path);
                    }
                }
            }
        }
        assert!(
            recorded.is_empty(),
            "a detached call records no baseline or lock: {recorded:?}"
        );
    }
}

/// The `/sandbox` toggle's binary contract: an interactive session driven
/// over its socket. The toggle flips the session's handle, so the next
/// shell call confines only after `on`, reviews after `off`, and an
/// unavailable `on` sets the setting with one notice and reviews.
struct Live {
    running: extension_harness::Running,
    client: extension_harness::Socket,
    /// Every subscribed socket line taken so far.
    taken: Vec<serde_json::Value>,
}

/// Writes the toggle tests' `config` and standing `allow` rules for
/// `shell` and `delegate_spawn`.
fn prepare(setup: &Setup, config: &serde_json::Value) {
    support::write_json(&setup.home().join("config.json"), config);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n",
            serde_json::json!({"decision": "allow", "tool": "shell", "prefix": "cat "}),
            serde_json::json!({"decision": "allow", "tool": "delegate_spawn", "prefix": ""}),
        ),
    )
    .unwrap();
}

impl Live {
    /// Starts an interactive session with `config` and standing shell
    /// `allow` rules, subscribes full, and returns it ready for commands.
    fn start(setup: &Setup, id: &str, config: &serde_json::Value) -> Self {
        prepare(setup, config);
        let mut running = setup.start_session(id, &[]);
        let client = running.connect(&setup.socket(id));
        send(
            &client,
            r#"{"id":"sub","command":"subscribe","args":{"level":"full"}}"#,
        );
        let taken = until_session(&client, "subscription", |line| {
            line["kind"] == "command_accepted"
        });
        Self {
            running,
            client,
            taken,
        }
    }

    /// Takes socket lines until `cmd`'s accept, keeping every line.
    fn accept(&mut self, cmd: &str, what: &str) {
        let lines = until_session(&self.client, what, |line| {
            line["kind"] == "command_accepted" && line["payload"]["command_id"] == cmd
        });
        self.taken.extend(lines);
    }

    /// Sends `sandbox` with `enabled` and expects the accept.
    fn toggle(&mut self, cmd: &str, enabled: bool) {
        send(
            &self.client,
            &serde_json::json!({"id": cmd, "command": "sandbox", "args": {"enabled": enabled}})
                .to_string(),
        );
        self.accept(cmd, "the sandbox acknowledgement");
    }

    /// Prompts without waiting: the turn runs while the test drives other
    /// commands, for toggling mid-turn.
    fn prompt(&mut self, cmd: &str, text: &str) {
        send(
            &self.client,
            &serde_json::json!({"id": cmd, "command": "prompt", "args": {"content": [{"type": "text", "text": text}]}})
                .to_string(),
        );
        self.accept(cmd, "the prompt acknowledgement");
    }

    /// Waits out the running turn, keeping every line.
    fn wait_turn(&mut self, what: &str) {
        let lines = until_session(&self.client, what, |line| line["kind"] == "turn_completed");
        self.taken.extend(lines);
    }

    /// Prompts and runs one turn to completion, keeping every line.
    fn turn(&mut self, cmd: &str, text: &str) {
        self.prompt(cmd, text);
        self.wait_turn("the turn");
    }

    /// Waits for a socket line matching `done`, keeping every line.
    #[cfg(target_os = "linux")]
    fn wait_for(&mut self, what: &str, mut done: impl FnMut(&serde_json::Value) -> bool) {
        let lines = until_session(&self.client, what, &mut done);
        self.taken.extend(lines);
    }

    /// The subscribed `notice` lines whose message contains `needle`.
    fn notices(&self, needle: &str) -> Vec<&serde_json::Value> {
        self.taken
            .iter()
            .filter(|line| {
                line["kind"] == "notice"
                    && line["payload"]["message"]
                        .as_str()
                        .unwrap_or_default()
                        .contains(needle)
            })
            .collect()
    }

    /// Asks the `tools` command and returns its declared rows.
    #[cfg(target_os = "linux")]
    fn tools_rows(&mut self, cmd: &str) -> Vec<serde_json::Value> {
        send(
            &self.client,
            &serde_json::json!({"id": cmd, "command": "tools"}).to_string(),
        );
        self.accept(cmd, "the tools answer");
        let answered = self
            .taken
            .iter()
            .find(|line| line["kind"] == "command_accepted" && line["payload"]["command_id"] == cmd)
            .expect("the tools answer");
        answered["payload"]["result"]["tools"]
            .as_array()
            .expect("tools rows")
            .clone()
    }

    /// Closes the session and expects a clean exit.
    fn finish(self) {
        send(&self.client, r#"{"id":"close","command":"close"}"#);
        until_session_close(&self.client);
        let (status, _, stderr) = self.running.wait();
        assert_eq!(status.code(), Some(0), "{stderr}");
    }
}

/// The session log's JSON lines for `id`.
fn session_log(setup: &Setup, id: &str) -> Vec<serde_json::Value> {
    let text = fs::read_to_string(support::session_dir(setup, id).join("events.jsonl")).unwrap();
    support::complete_lines(&text)
}

/// Sorted declared-tool names of a `tools` answer.
#[cfg(target_os = "linux")]
fn row_names(rows: &[serde_json::Value]) -> Vec<String> {
    let mut names: Vec<String> = rows
        .iter()
        .filter_map(|row| row["name"].as_str().map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// Whether a `tools` answer lists `name`.
#[cfg(target_os = "linux")]
fn has_row(rows: &[serde_json::Value], name: &str) -> bool {
    rows.iter().any(|row| row["name"] == name)
}

/// The `bytes` of the `name` row in a `tools` answer.
#[cfg(target_os = "linux")]
fn row_bytes(rows: &[serde_json::Value], name: &str) -> u64 {
    rows.iter()
        .find(|row| row["name"] == name)
        .expect("the row is declared")
        .get("bytes")
        .and_then(|bytes| bytes.as_u64())
        .expect("the row carries bytes")
}

/// The registry `bytes` a `preamble_built` wire definition counts as:
/// inverts `wire_tools` (`crates/loop/src/prompt.rs`, the Responses
/// `{"type": "function", ...}` shape) back to `ToolDefinition` field
/// order (`crates/contract/src/provider.rs`: name, description,
/// input_schema, deferred, hosted). Every wire key the payload carries
/// is handled: `parameters` renames to `input_schema`, the wire-only
/// `strict` flag and `type` tag are pinned to today's values (a
/// `function` wire tool is never a hosted kind, and `hosted` stays
/// absent exactly as the loop's `skip_serializing_if` leaves it), and
/// any key the map does not know fails naming the key, so a wire-shape
/// change breaks the test loudly instead of shifting the target.
#[cfg(target_os = "linux")]
fn registry_bytes(definition: &serde_json::Map<String, serde_json::Value>, deferred: bool) -> u64 {
    let mut name = None;
    let mut description = None;
    let mut input_schema = None;
    let mut strict = None;
    for (key, value) in definition {
        match key.as_str() {
            "name" => name = Some(value.clone()),
            "description" => description = Some(value.clone()),
            "parameters" => input_schema = Some(value.clone()),
            // (`docs/tools.md`, "Shell": the shell schema is outside the strict subset, so it
            // is sent with `strict: false`.)
            "strict" => strict = Some(value.clone()),
            "type" => assert_eq!(
                value.as_str(),
                Some("function"),
                "the wire tool stays a plain function: {value}"
            ),
            unknown => panic!("the wire definition carries an unknown key: {unknown}"),
        }
    }
    assert_eq!(
        strict.as_ref(),
        Some(&serde_json::Value::Bool(false)),
        "the wire strict flag stays false: {strict:?}"
    );
    let mut rebuilt = serde_json::Map::new();
    rebuilt.insert("name".to_owned(), name.expect("the wire tool names itself"));
    rebuilt.insert(
        "description".to_owned(),
        description.expect("the wire tool describes itself"),
    );
    rebuilt.insert(
        "input_schema".to_owned(),
        input_schema.expect("the wire tool carries parameters"),
    );
    rebuilt.insert("deferred".to_owned(), serde_json::Value::Bool(deferred));
    serde_json::to_vec(&serde_json::Value::Object(rebuilt))
        .expect("the rebuilt definition serializes")
        .len() as u64
}

/// Polls the `tools` answer until the `shell` row bytes equal `expected`.
/// Each attempt sends under its own command id so the match is that
/// attempt's answer, never the first read's. One deadline bounds the whole
/// wait (`docs/testing.md`, "Waits and timeouts"): on expiry the test fails
/// naming what it waited for.
#[cfg(target_os = "linux")]
fn poll_rows_until(
    live: &mut Live,
    id_prefix: &str,
    expected: u64,
    deadline: &fakes::Deadline,
) -> Vec<serde_json::Value> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let rows = live.tools_rows(&format!("{id_prefix}_{attempt}"));
        let seen = row_bytes(&rows, "shell");
        if seen == expected {
            break rows;
        }
        assert!(
            !deadline.left().is_zero(),
            "the /tools rows refresh after the reload: shell still answers {seen}, want {expected}"
        );
    }
}

/// The `tool_call_started` line for the log's one `shell` call.
fn shell_started(lines: &[serde_json::Value]) -> &serde_json::Value {
    let requested = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == "shell")
        .expect("a shell request");
    let action = requested["action_id"].as_str().unwrap();
    lines
        .iter()
        .find(|line| line["kind"] == "tool_call_started" && line["action_id"] == action)
        .expect("a shell start")
}

/// The call ran reviewed, not confined: it starts without `confined` and
/// completes with the command's output. A standing `allow` rule approves
/// the call on the rule fast path, which writes no `permission_resolved`
/// of its own (`docs/permissions.md`, "What the log records").
fn reviewed(lines: &[serde_json::Value], started: &serde_json::Value, expected: &str) {
    assert!(
        started["payload"].get("confined").is_none(),
        "the call starts outside the sandbox"
    );
    let action = started["action_id"].as_str().unwrap();
    let completed = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
        .expect("a completion for the call");
    assert_eq!(completed["payload"]["status"], "completed", "{completed}");
    let text = completed["payload"]["content"]
        .as_array()
        .map(|content| {
            content
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    assert!(text.contains(expected), "the reviewed call ran: {text:?}");
}

/// Toggling on confines the next shell call: the accept carries the
/// lifetime notice, and the call starts with `confined: true`.
#[cfg(target_os = "linux")]
#[test]
fn toggle_on_confines_the_next_shell_call() {
    use serde_json::json;
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let command = format!("cat {}", probe.display());
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let id = ::support::mint("s_");
    let mut live = Live::start(&setup, &id, &json!({"model": "fake/m"}));
    live.toggle("sb_on", true);
    assert_eq!(
        live.notices("Sandbox on for this session until /reload.")
            .len(),
        1,
        "the on notice is the reply"
    );
    live.turn("p1", "read the probe");
    let log = session_log(&setup, &id);
    assert_eq!(
        shell_started(&log)["payload"]["confined"],
        true,
        "the call starts confined"
    );
    live.finish();
}

/// Toggling off reviews the next shell call: the off notice is the reply,
/// the start omits `confined`, and the review resolves it.
#[test]
fn toggle_off_reviews_the_next_shell_call() {
    use serde_json::json;
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let command = format!("cat {}", probe.display());
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let id = ::support::mint("s_");
    let mut live = Live::start(&setup, &id, &json!({"model": "fake/m"}));
    live.toggle("sb_on", true);
    live.toggle("sb_off", false);
    assert_eq!(
        live.notices("Sandbox on for this session until /reload.")
            .len(),
        1
    );
    assert_eq!(
        live.notices("Sandbox off for this session.").len(),
        1,
        "the off notice is the reply"
    );
    live.turn("p1", "read the probe");
    let log = session_log(&setup, &id);
    let started = shell_started(&log);
    assert!(
        started["payload"].get("confined").is_none(),
        "the call starts outside the sandbox"
    );
    reviewed(&log, started, "hi\n");
    live.finish();
}

/// Toggling on while unavailable sets the setting on with one notice and
/// reviews the next call: a repeated enable says the line once total.
#[test]
fn toggle_on_while_unavailable_reviews_and_says_so_once() {
    use serde_json::json;
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let secret = setup.workspace().join("secret");
    fs::write(&secret, "shh\n").unwrap();
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let command = format!("cat {}", probe.display());
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let id = ::support::mint("s_");
    let mut live = Live::start(
        &setup,
        &id,
        &json!({"model": "fake/m", "sandbox": {"enabled": false, "deny_read": [secret.display().to_string()]}}),
    );
    live.toggle("sb_on", true);
    live.toggle("sb_again", true);
    let unavailable = live.notices("sandbox unavailable: ");
    assert_eq!(unavailable.len(), 1, "the line lands once total");
    assert_eq!(unavailable[0]["payload"]["code"], "sandbox_unavailable");
    assert!(
        unavailable[0]["payload"]["message"]
            .as_str()
            .unwrap_or_default()
            .starts_with("sandbox unavailable: sandbox read-deny path "),
        "the reply names the deny: {}",
        unavailable[0]["payload"]
    );
    live.turn("p1", "read the probe");
    let log = session_log(&setup, &id);
    let started = shell_started(&log);
    assert!(
        started["payload"].get("confined").is_none(),
        "no call is confined"
    );
    reviewed(&log, started, "hi\n");
    live.finish();
}

/// A startup-unavailable session that is then enabled says the line once
/// total: the toggle's accept carries no second notice.
#[test]
fn startup_unavailable_session_then_enabled_says_so_once() {
    use serde_json::json;
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let secret = setup.workspace().join("secret");
    fs::write(&secret, "shh\n").unwrap();
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let command = format!("cat {}", probe.display());
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let deny = secret.display().to_string();
    let config = json!({"model": "fake/m", "sandbox": {"enabled": true, "deny_read": [deny]}});
    prepare(&setup, &config);
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    running.wait_for("notice");
    let startup_unavailable: Vec<serde_json::Value> = running
        .first
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|line: &serde_json::Value| {
            line["kind"] == "notice"
                && line["payload"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("sandbox unavailable: ")
        })
        .collect();
    assert_eq!(
        startup_unavailable.len(),
        1,
        "startup says the line once: {startup_unavailable:?}"
    );
    assert_eq!(
        startup_unavailable[0]["payload"]["code"],
        "sandbox_unavailable"
    );
    let client = running.connect(&setup.socket(&id));
    send(
        &client,
        r#"{"id":"sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    let taken = until_session(&client, "subscription", |line| {
        line["kind"] == "command_accepted"
    });
    let mut live = Live {
        running,
        client,
        taken,
    };
    live.toggle("sb_on", true);
    live.turn("p1", "read the probe");
    assert!(
        live.notices("sandbox unavailable: ").is_empty(),
        "the toggle adds no second line"
    );
    let log = session_log(&setup, &id);
    let started = shell_started(&log);
    assert!(
        started["payload"].get("confined").is_none(),
        "no call is confined"
    );
    reviewed(&log, started, "hi\n");
    live.finish();
}

/// An extension fetch in progress stages its scratch in Fiber home
/// (`docs/sandbox.md`, "What it cannot do"). The test holds a real fetch
/// open: a plan that cloned and staged an extension keeps its scratch until
/// it drops. A confined call can neither read nor change the staged source:
/// the refusal comes back, the staged bytes reach neither the output nor any
/// file under Fiber home, and the staged file is untouched.
#[cfg(target_os = "linux")]
#[test]
fn a_confined_call_cannot_read_or_change_an_extension_fetch_in_progress() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    const NAME: &str = "github.com/acme/fiber-staged";
    const STAGED: &str = "staged-source\n";

    /// Every regular file under `dir` whose bytes hold `needle`.
    fn holding(dir: &std::path::Path, needle: &[u8], found: &mut Vec<std::path::PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                holding(&path, needle, found);
            } else if fs::read(&path)
                .unwrap()
                .windows(needle.len())
                .any(|window| window == needle)
            {
                found.push(path);
            }
        }
    }

    let setup = Setup::new_with_sandbox_root();
    let home = setup.home();
    // The provider's script is fixed before the fetch exists, and the fetch
    // holds the extensions lock the provider's install needs; the commands
    // read their targets from files the test writes once the fetch is held.
    let read_pointer = setup.workspace().join("staging-path");
    let write_pointer = setup.workspace().join("staged-path");
    let server = ProviderServer::start([
        stream(&[function_call(
            "read_1",
            "shell",
            &json!({"command": format!("cat \"$(cat {})\"", read_pointer.display())}),
        )]),
        stream(&[function_call(
            "write_1",
            "shell",
            &json!({"command": format!("cat /dev/null > \"$(cat {})\"", write_pointer.display())}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    fs::write(
        home.join("config.json"),
        serde_json::to_string(&json!({"model": "fake/m", "sandbox": {"enabled": true}})).unwrap(),
    )
    .unwrap();
    fs::write(
        home.join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "cat "})
        ),
    )
    .unwrap();

    let repo = fakes::git::repo("fiber-fetch-in-progress");
    fs::write(
        repo.path().join("extension.json"),
        json!({"name": NAME, "version": "0.1.0", "fiber": "0.1.0", "api": 1}).to_string(),
    )
    .unwrap();
    fs::write(repo.path().join("source.txt"), STAGED).unwrap();
    fakes::git::git(repo.path(), &["add", "."]);
    fakes::git::git(repo.path(), &["commit", "--quiet", "-m", "extension"]);
    fakes::git::git(repo.path(), &["tag", "v0.1.0"]);
    let origin = extensions::Origin::new("git", {
        let url = format!("file://{}", repo.path().display());
        move |_| url.clone()
    });
    let clock = fakes::clock::FakeClock::new();
    // The fetch in progress: the plan holds the cloned source in its scratch
    // until it drops, at the end of the test.
    let fetch = extensions::plan(
        &home,
        &extensions::Request::Install(NAME.into()),
        "0.1.0",
        &origin,
        &*clock,
    )
    .unwrap();
    let staging = config::fetch_scratch_dir(&home);
    // The write aims at the source the supervisor installs: the plan's staged
    // item, which sits beside its install target, outside the staging
    // directory and not writable to a confined call.
    let staged = fetch
        .items()
        .next()
        .expect("the fetch plans one extension")
        .staged()
        .join("source.txt");
    assert_eq!(fs::read_to_string(&staged).unwrap(), STAGED);
    // The read aims at the fetch's clone in the staging directory, which a
    // confined call cannot read (`docs/sandbox.md`, "What a confined call can
    // do"); any file there holds the denied bytes, so the test needs one.
    let mut clones = Vec::new();
    holding(&staging, STAGED.as_bytes(), &mut clones);
    let clone = clones
        .first()
        .unwrap_or_else(|| panic!("the fetch holds its clone in {staging:?}"));
    fs::write(&read_pointer, clone.display().to_string()).unwrap();
    fs::write(&write_pointer, staged.display().to_string()).unwrap();

    let run = setup.fiber_run(&["ask", "poke the staged fetch"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    // `docs/sandbox.md` promises that a confined call can neither reach the
    // staging directory nor change a source before its install. The read of
    // the clone and the write over the staged source must each have started,
    // confined, and been refused.
    let call = |write: bool| -> (&Value, &Value) {
        let requested = lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_requested"
                    && line["payload"]["arguments"]["command"]
                        .as_str()
                        .is_some_and(|command| command.contains("/dev/null") == write)
            })
            .unwrap_or_else(|| panic!("the model requested the call (write: {write}): {lines:?}"));
        let find = |kind: &str| {
            lines
                .iter()
                .find(|line| line["kind"] == kind && line["action_id"] == requested["action_id"])
        };
        (
            find("tool_call_started")
                .unwrap_or_else(|| panic!("the call started (write: {write}): {lines:?}")),
            find("tool_call_completed")
                .unwrap_or_else(|| panic!("the call completed (write: {write}): {lines:?}")),
        )
    };
    for write in [false, true] {
        let (started, completed) = call(write);
        assert_eq!(started["payload"]["confined"], true, "{started}");
        let text = completed.to_string();
        assert!(text.contains("Permission denied"), "refused: {text}");
        assert!(!text.contains("staged-source"), "no staged bytes: {text}");
    }
    assert!(
        !run.stdout.contains("staged-source"),
        "no staged bytes reach the output: {}",
        run.stdout
    );
    assert_eq!(fs::read_to_string(&staged).unwrap(), STAGED);
    // No artifact the run wrote under Fiber home holds the bytes either: the
    // only copies are the fetch's own, its clone and the plan's staged item.
    let mut copies = Vec::new();
    holding(&home, STAGED.as_bytes(), &mut copies);
    let item_dirs: Vec<_> = fetch.items().map(extensions::Item::staged).collect();
    copies.retain(|path| {
        !path.starts_with(&staging) && !item_dirs.iter().any(|dir| path.starts_with(dir))
    });
    assert_eq!(copies, Vec::<std::path::PathBuf>::new());
    drop(fetch);
}

/// A write grant that covers the staging directory makes the sandbox
/// unavailable at startup, as one that covers `credentials/` does: the
/// session says so and the next call runs reviewed, not confined.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_write_grant_over_the_extension_fetch_staging_makes_the_sandbox_unavailable() {
    use serde_json::json;
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let cache = setup.home().join("cache");
    let staging = cache.join("extension-fetch");
    fs::create_dir_all(&staging).unwrap();
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": format!("cat {}", probe.display())}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let config = json!({
        "model": "fake/m",
        "sandbox": {"enabled": true, "allow_write": [cache.display().to_string()]}
    });
    prepare(&setup, &config);
    let id = ::support::mint("s_");
    let mut running = setup.start_session(&id, &[]);
    running.wait_for("notice");
    let unavailable: Vec<serde_json::Value> = running
        .first
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|line: &serde_json::Value| {
            line["kind"] == "notice"
                && line["payload"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("sandbox unavailable: ")
        })
        .collect();
    // `docs/sandbox.md`, "How read denies are built": the sandbox shows one
    // notice naming the path and falls back to ordinary review.
    assert_eq!(unavailable.len(), 1, "{unavailable:?}");
    let message = unavailable[0]["payload"]["message"].as_str().unwrap();
    assert!(
        message.contains(&*staging.to_string_lossy()),
        "names the staging directory: {message}"
    );
    let client = running.connect(&setup.socket(&id));
    send(
        &client,
        r#"{"id":"sub","command":"subscribe","args":{"level":"full"}}"#,
    );
    let taken = until_session(&client, "subscription", |line| {
        line["kind"] == "command_accepted"
    });
    let mut live = Live {
        running,
        client,
        taken,
    };
    live.turn("p1", "read the probe");
    let log = session_log(&setup, &id);
    reviewed(&log, shell_started(&log), "hi\n");
    live.finish();
}

/// An enable followed by a reload says the on line once total, and the
/// reload restores the configured off state for the next call.
#[cfg(target_os = "linux")]
#[test]
fn enable_then_reload_says_the_on_line_once_and_restores_config() {
    use serde_json::json;
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let command = format!("cat {}", probe.display());
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let id = ::support::mint("s_");
    let mut live = Live::start(&setup, &id, &json!({"model": "fake/m"}));
    live.toggle("sb_on", true);
    send(&live.client, r#"{"id":"rl","command":"reload"}"#);
    let reloaded = until_session(&live.client, "settings refresh", |line| {
        line["kind"] == "reloaded"
    });
    assert!(
        reloaded.last().unwrap()["payload"].get("failed").is_none(),
        "the reload applies"
    );
    assert_eq!(
        live.notices("Sandbox on for this session until /reload.")
            .len(),
        1,
        "the on line lands once total"
    );
    live.turn("p1", "read the probe");
    let log = session_log(&setup, &id);
    let started = shell_started(&log);
    assert!(
        started["payload"].get("confined").is_none(),
        "the reload restores the configured off state"
    );
    reviewed(&log, started, "hi\n");
    live.finish();
}

/// The toggle is per session with untouched config: only the toggled
/// session confines, the other's next call reviews with no `confined`,
/// and the config bytes are identical.
#[cfg(target_os = "linux")]
#[test]
fn toggle_is_per_session_with_untouched_config() {
    use serde_json::json;
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let command = format!("cat {}", probe.display());
    let call = || {
        stream(&[function_call(
            "call_shell",
            "shell",
            &json!({"command": command}),
        )])
    };
    let server = fakes::ProviderServer::start([call(), hello(), call(), hello()]).unwrap();
    setup.provider(&server);
    let config = json!({"model": "fake/m"});
    prepare(&setup, &config);
    let before = fs::read(setup.home().join("config.json")).unwrap();
    let id_a = ::support::mint("s_");
    let id_b = ::support::mint("s_");
    let mut session_a = Live::start(&setup, &id_a, &config);
    let mut session_b = Live::start(&setup, &id_b, &config);
    session_a.toggle("sb_on", true);
    session_a.turn("pa", "read the probe");
    session_b.turn("pb", "read the probe");
    let log_a = session_log(&setup, &id_a);
    assert_eq!(
        shell_started(&log_a)["payload"]["confined"],
        true,
        "only the toggled session confines"
    );
    let log_b = session_log(&setup, &id_b);
    let started_b = shell_started(&log_b);
    assert!(
        started_b["payload"].get("confined").is_none(),
        "the untouched session reviews with no confined"
    );
    reviewed(&log_b, started_b, "hi\n");
    assert!(
        session_b.notices("Sandbox on").is_empty(),
        "the line lands only on the toggled session"
    );
    assert_eq!(
        fs::read(setup.home().join("config.json")).unwrap(),
        before,
        "toggling writes no config"
    );
    session_a.finish();
    session_b.finish();
}

/// A detached call with the toggle-flipped sandbox on runs outside it:
/// reviewed, unconfined, and with no protected-path transaction.
#[cfg(target_os = "linux")]
#[test]
fn toggle_on_detach_runs_unconfined_reviewed_without_protected_transaction() {
    use serde_json::json;
    use support::{function_call, hello, stream, text_reply};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let workspace = setup.workspace();
    let marker = workspace.join("detached-toggle-ran");
    let script = workspace.join("detach-toggle.sh");
    let ready = fakes::children::Ready::new(&workspace);
    fs::write(
        &script,
        format!(
            "touch {}\necho $$ > {}\nexec sleep 60\n",
            marker.display(),
            ready.path().display()
        ),
    )
    .unwrap();
    let command = format!("sh {}", script.display());
    let server = fakes::ProviderServer::start([
        stream(&[function_call(
            "detached_toggle",
            "shell",
            &json!({"command": command, "detach": true}),
        )]),
        text_reply("allow"),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    let id = ::support::mint("s_");
    let mut live = Live::start(
        &setup,
        &id,
        &json!({"model": "fake/m", "reviewer": {"model": "fake/m"}}),
    );
    live.toggle("sb_on", true);
    let request_mark = server.mark();
    live.turn("p1", "start the detached command");
    let log = session_log(&setup, &id);
    let action = log
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == "shell")
        .expect("a shell request")["action_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let started = log
        .iter()
        .find(|line| line["kind"] == "tool_call_started" && line["action_id"] == action)
        .expect("a start for the detached call");
    assert!(
        started["payload"].get("confined").is_none(),
        "the detached call runs outside the sandbox"
    );
    let completed = log
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == action)
        .expect("a completion for the detached call");
    assert_eq!(
        completed["payload"]["status"], "completed",
        "the reviewed detach ran: {completed}"
    );
    // Model, reviewer verdict, model: the standing allow never covers a
    // detached call, so the reviewer is consulted.
    assert_eq!(
        server.requests_since(&request_mark).len(),
        3,
        "the detached call reaches the reviewer"
    );
    assert!(
        completed["payload"]["details"]
            .get("protected_paths")
            .is_none(),
        "an unconfined call takes no protected-path transaction"
    );
    let pgid = ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    assert!(marker.exists(), "the detached script ran");
    assert!(
        fakes::group_alive(pgid),
        "the detached child outlives the run"
    );
    assert!(fakes::kill_group(pgid, "KILL").unwrap());
    assert!(
        fakes::group_empties(pgid, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the reaper thread reaps the killed child"
    );
    // No baseline or lock file under the project's `protected-paths/`
    // (`crates/tools/src/shell/sandbox/protected/baseline.rs`,
    // `state_paths`): nothing transacted, so nothing was recorded.
    let mut recorded: Vec<std::path::PathBuf> = Vec::new();
    let projects = setup.home().join("projects");
    if projects.exists() {
        let mut stack = vec![projects];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Some(name) = path.file_name().and_then(|name| name.to_str())
                    && ["baseline.json", "baseline.lock", "active.lock"].contains(&name)
                {
                    recorded.push(path);
                }
            }
        }
    }
    assert!(
        recorded.is_empty(),
        "a detached call records no baseline or lock: {recorded:?}"
    );
    live.finish();
}

/// A delegate started after the toggle inherits it on: the child's shell
/// call starts confined.
#[cfg(target_os = "linux")]
#[test]
fn delegate_started_after_toggle_inherits_on() {
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use support::{function_call, hello, stream, text_reply};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let child_command = format!("cat {}", probe.display());
    let requested = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&requested);
    // The turn's model request comes first and carries no
    // `delegate_spawn`: it launches the delegate. Every later request,
    // reviewer verdict or follow-up turn, reads as an allow.
    let parent = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let _body = String::from_utf8_lossy(&request.body);
        if !seen.swap(true, Ordering::SeqCst) {
            stream(&[function_call(
                "spawn",
                "delegate_spawn",
                &json!({"description": "read", "prompt": "read the probe", "model": "fiber:child/m"}),
            )])
        } else {
            text_reply("allow")
        }
    })
    .unwrap();
    let child = fakes::ProviderServer::start([
        stream(&[function_call(
            "child_shell",
            "shell",
            &json!({"command": child_command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider(&parent);
    sandbox_child_provider(&setup, &child);
    let id = ::support::mint("s_");
    let mut live = Live::start(
        &setup,
        &id,
        &json!({"model": "fake/m", "reviewer": {"model": "fake/m"}}),
    );
    live.toggle("sb_on", true);
    live.turn("p1", "read the probe through a delegate");
    live.wait_for("the delegate's finish", |line| {
        line["kind"] == "delegate_finished"
    });
    let finished: Vec<_> = live
        .taken
        .iter()
        .filter(|line| line["kind"] == "delegate_finished")
        .collect();
    assert_eq!(finished.len(), 1, "the delegate ran");
    let job = live
        .taken
        .iter()
        .find(|line| line["kind"] == "job_started")
        .expect("a delegate job receipt");
    let log = fs::read_to_string(job["payload"]["output_path"].as_str().unwrap()).unwrap();
    let calls = sandbox_lines(&log);
    let started = calls
        .iter()
        .find(|line| line["kind"] == "tool_call_started")
        .expect("a child shell start");
    assert_eq!(
        started["payload"]["confined"], true,
        "the child inherits the toggled-on sandbox"
    );
    live.finish();
}

/// A delegate running across the toggle keeps its prior snapshot: toggled
/// on mid-run, its shell call still starts unconfined.
#[cfg(target_os = "linux")]
#[test]
fn running_delegate_keeps_prior() {
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use support::{function_call, stream, text_reply};

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let probe = setup.workspace().join("probe.txt");
    fs::write(&probe, "hi\n").unwrap();
    let child_command = format!("cat {}", probe.display());
    let requested = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&requested);
    // The turn's model request comes first and carries no
    // `delegate_spawn`: it launches the delegate. Every later request,
    // reviewer verdict or follow-up turn, reads as an allow.
    let parent = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let _body = String::from_utf8_lossy(&request.body);
        if !seen.swap(true, Ordering::SeqCst) {
            stream(&[function_call(
                "spawn",
                "delegate_spawn",
                &json!({"description": "read", "prompt": "read the probe", "model": "fiber:child/m"}),
            )])
        } else {
            text_reply("allow")
        }
    })
    .unwrap();
    let shelled = Arc::new(AtomicBool::new(true));
    let shell_launch = Arc::clone(&shelled);
    let child = fakes::ProviderServer::start_responding(move |request: &fakes::Request| {
        let _body = String::from_utf8_lossy(&request.body);
        if shell_launch.swap(false, Ordering::SeqCst) {
            stream(&[function_call(
                "child_shell",
                "shell",
                &json!({"command": child_command}),
            )])
        } else {
            text_reply("allow")
        }
    })
    .unwrap();
    child.hold();
    setup.provider(&parent);
    sandbox_child_provider(&setup, &child);
    let id = ::support::mint("s_");
    let mut live = Live::start(
        &setup,
        &id,
        &json!({"model": "fake/m", "reviewer": {"model": "fake/m"}}),
    );
    live.prompt("p1", "read the probe through a delegate");
    live.wait_for("the delegate's start", |line| {
        line["kind"] == "delegate_started"
    });
    live.toggle("sb_on", true);
    child.release();
    live.wait_turn("the delegate's turn");
    live.wait_for("the delegate's finish", |line| {
        line["kind"] == "delegate_finished"
    });
    let finished: Vec<_> = live
        .taken
        .iter()
        .filter(|line| line["kind"] == "delegate_finished")
        .collect();
    assert_eq!(finished.len(), 1, "the delegate ran");
    let job = live
        .taken
        .iter()
        .find(|line| line["kind"] == "job_started")
        .expect("a delegate job receipt");
    let log = fs::read_to_string(job["payload"]["output_path"].as_str().unwrap()).unwrap();
    let calls = sandbox_lines(&log);
    let started = calls
        .iter()
        .find(|line| line["kind"] == "tool_call_started")
        .expect("a child shell start");
    assert!(
        started["payload"].get("confined").is_none(),
        "the running delegate keeps its prior snapshot"
    );
    live.finish();
}

/// A toggle carries reason `sandbox` with fresh shell bytes: on adds the
/// confinement sentence to the sent definition, off removes it, and no
/// stale bytes remain in the rebuilt preamble.
#[cfg(target_os = "linux")]
#[test]
fn toggle_carries_reason_sandbox_with_fresh_shell_bytes() {
    use serde_json::json;

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let server = fakes::ProviderServer::start([support::hello()]).unwrap();
    setup.provider(&server);
    let id = ::support::mint("s_");
    let mut live = Live::start(&setup, &id, &json!({"model": "fake/m"}));
    live.toggle("sb_on", true);
    // (`docs/invocation.md`, "What each command does": the toggle reports its reply.)
    assert_eq!(
        live.notices("Sandbox on for this session until /reload.")
            .len(),
        1
    );
    let on_log = session_log(&setup, &id);
    let on_built: Vec<&serde_json::Value> = on_log
        .iter()
        .filter(|line| line["kind"] == "preamble_built" && line["payload"]["reason"] == "sandbox")
        .collect();
    // (`docs/events.md`, "`preamble_built`": one `sandbox` build follows a toggle that
    // changed the setting.)
    assert_eq!(
        on_built.len(),
        1,
        "the toggle builds once with reason sandbox"
    );
    let on_shell = on_built[0]["payload"]["tools"]
        .as_array()
        .expect("tools are sent")
        .iter()
        .find(|tool| tool["name"] == "shell")
        .expect("the shell is sent");
    assert!(
        on_shell["definition"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("confined"),
        "the sent bytes carry the fresh on-state sentence"
    );
    // (`docs/invocation.md`, "What each command does": `tools` answers every declared tool. The
    // rebuild re-derives the catalogue and rows from the refreshed registry.)
    let on_rows = live.tools_rows("tools_on");
    let on_names = row_names(&on_rows);
    assert!(
        has_row(&on_rows, "shell"),
        "the rows still declare shell: {on_names:?}"
    );
    let on_row_bytes = row_bytes(&on_rows, "shell");
    live.toggle("sb_off", false);
    // (`docs/invocation.md`, "What each command does": the toggle reports its reply.)
    assert_eq!(live.notices("Sandbox off for this session.").len(), 1);
    let off_log = session_log(&setup, &id);
    let off_built: Vec<&serde_json::Value> = off_log
        .iter()
        .filter(|line| line["kind"] == "preamble_built" && line["payload"]["reason"] == "sandbox")
        .collect();
    // (`docs/events.md`, "`preamble_built`": each flip builds, so two flips build
    // twice.)
    assert_eq!(off_built.len(), 2, "off rebuilds again with reason sandbox");
    let off_shell = off_built[1]["payload"]["tools"]
        .as_array()
        .expect("tools are sent")
        .iter()
        .find(|tool| tool["name"] == "shell")
        .expect("the shell is sent");
    assert!(
        !off_shell["definition"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("confined"),
        "the sent bytes carry the fresh off-state bytes"
    );
    // (`docs/invocation.md`, "What each command does": the rows still list every declared tool with
    // fresh sizes; the catalogue re-derivation drops and adds no row.
    // `docs/tools.md`, "Tool search": `tool_search` appears only with a deferred
    // tool.)
    let off_rows = live.tools_rows("tools_off");
    let off_names = row_names(&off_rows);
    assert_eq!(
        on_names, off_names,
        "the rebuild keeps the declared set: {on_names:?} vs {off_names:?}"
    );
    assert!(
        !off_names.iter().any(|name| name == "tool_search"),
        "no stale search row: {off_names:?}"
    );
    let off_row_bytes = row_bytes(&off_rows, "shell");
    assert_ne!(
        on_row_bytes, off_row_bytes,
        "the /tools shell bytes move with the toggle"
    );
    assert!(
        on_row_bytes > off_row_bytes,
        "the on-state row carries the longer confined description: {on_row_bytes} vs {off_row_bytes}"
    );
    live.finish();
}

/// A reload that changes the effective sandbox setting writes one flip
/// line and rebuilds with fresh shell bytes and reason `reload`.
#[cfg(target_os = "linux")]
#[test]
fn reload_with_changed_sandbox_writes_flip_line_with_fresh_bytes() {
    use serde_json::json;
    use support::hello;

    let setup = Setup::new_with_sandbox_root();
    let _guard = support::SessionGuard::arm(
        setup.deadline,
        &setup.home(),
        &setup.root.path().to_string_lossy(),
    );
    let server = fakes::ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    let id = ::support::mint("s_");
    let mut live = Live::start(&setup, &id, &json!({"model": "fake/m"}));
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "sandbox": {"enabled": true}}),
    );
    send(&live.client, r#"{"id":"rl_on","command":"reload"}"#);
    let reloaded = until_session(&live.client, "settings refresh", |line| {
        line["kind"] == "reloaded"
    });
    live.taken.extend(reloaded);
    // The flip notice follows `reloaded` and precedes the rebuilt build, so
    // wait for the rebuild to make the flip observable.
    let rebuilt = until_session(&live.client, "rebuild after reload", |line| {
        line["kind"] == "preamble_built" && line["payload"]["reason"] == "reload"
    });
    live.taken.extend(rebuilt);
    assert!(
        live.taken.iter().any(|line| line["kind"] == "reloaded"),
        "the reload applies"
    );
    // (`docs/events.md`, "`reloaded`": one flip notice on effective change, after
    // `reloaded` and before the rebuilt build.)
    assert_eq!(
        live.notices("Sandbox on after /reload.").len(),
        1,
        "the flip fires exactly once on effective change"
    );
    let on_log = session_log(&setup, &id);
    let on_built: Vec<&serde_json::Value> = on_log
        .iter()
        .filter(|line| line["kind"] == "preamble_built" && line["payload"]["reason"] == "reload")
        .collect();
    // (`docs/events.md`, "`reloaded`": the flip notice precedes the rebuilt
    // `preamble_built`.)
    assert!(!on_built.is_empty(), "the reload rebuilds");
    let on_shell = on_built.last().unwrap()["payload"]["tools"]
        .as_array()
        .expect("tools are sent")
        .iter()
        .find(|tool| tool["name"] == "shell")
        .expect("the shell is sent");
    assert!(
        on_shell["definition"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("confined"),
        "the rebuilt bytes carry the fresh on-state sentence"
    );
    // (`docs/invocation.md`, "What each command does": `tools` answers every declared tool. The
    // rebuild re-derives the catalogue and rows from the refreshed registry.)
    // The rebuilt build lands ahead of the refreshed rows, so a single read
    // can still answer pre-reload sizes: poll the `tools` answer until the
    // shell bytes equal the on-state definition the rebuild published. Each
    // attempt sends under its own command id so the match is that attempt's
    // answer, never the first read's. One deadline bounds the whole wait
    // (`docs/testing.md`, "Waits and timeouts").
    let on_expected = registry_bytes(
        on_shell["definition"]
            .as_object()
            .expect("the on-state definition is a map"),
        on_shell["deferred"]
            .as_bool()
            .expect("the on-state entry carries deferred"),
    );
    let fresh_on_rows = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let on_rows = poll_rows_until(&mut live, "tools_rl_on_fresh", on_expected, &fresh_on_rows);
    let on_names = row_names(&on_rows);
    assert!(
        has_row(&on_rows, "shell"),
        "the rows still declare shell: {on_names:?}"
    );
    support::write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "sandbox": {"enabled": false}}),
    );
    send(&live.client, r#"{"id":"rl_off","command":"reload"}"#);
    let reloaded = until_session(&live.client, "settings refresh", |line| {
        line["kind"] == "reloaded"
    });
    live.taken.extend(reloaded);
    let rebuilt = until_session(&live.client, "rebuild after reload", |line| {
        line["kind"] == "preamble_built" && line["payload"]["reason"] == "reload"
    });
    live.taken.extend(rebuilt);
    // (`docs/events.md`, "`reloaded`": one flip notice on effective change.)
    assert_eq!(
        live.notices("Sandbox off after /reload.").len(),
        1,
        "off stages one flip line"
    );
    let off_log = session_log(&setup, &id);
    let off_built: Vec<&serde_json::Value> = off_log
        .iter()
        .filter(|line| line["kind"] == "preamble_built" && line["payload"]["reason"] == "reload")
        .collect();
    let off_shell = off_built.last().unwrap()["payload"]["tools"]
        .as_array()
        .expect("tools are sent")
        .iter()
        .find(|tool| tool["name"] == "shell")
        .expect("the shell is sent");
    assert!(
        !off_shell["definition"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("confined"),
        "the rebuilt bytes carry the fresh off-state bytes"
    );
    // (`docs/invocation.md`, "What each command does": the rows still list every declared tool with
    // fresh sizes; the catalogue re-derivation drops and adds no row.
    // `docs/tools.md`, "Tool search": `tool_search` appears only with a deferred
    // tool.)
    // The rebuilt build lands ahead of the refreshed rows, so a single read
    // can still answer pre-reload sizes: poll the `tools` answer until the
    // shell bytes equal the off-state definition the rebuild published. Each
    // attempt sends under its own command id so the match is that attempt's
    // answer, never the first read's. One deadline bounds the whole wait
    // (`docs/testing.md`, "Waits and timeouts").
    let off_expected = registry_bytes(
        off_shell["definition"]
            .as_object()
            .expect("the off-state definition is a map"),
        off_shell["deferred"]
            .as_bool()
            .expect("the off-state entry carries deferred"),
    );
    let fresh_rows = fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
    let off_rows = poll_rows_until(&mut live, "tools_rl_off_fresh", off_expected, &fresh_rows);
    let off_names = row_names(&off_rows);
    assert_eq!(
        on_names, off_names,
        "the reload keeps the declared set: {on_names:?} vs {off_names:?}"
    );
    assert!(
        !off_names.iter().any(|name| name == "tool_search"),
        "no stale search row: {off_names:?}"
    );
    assert_ne!(
        on_expected, off_expected,
        "the /tools shell bytes move with the reload"
    );
    assert!(
        on_expected > off_expected,
        "the on-state row carries the longer confined description: {on_expected} vs {off_expected}"
    );
    live.finish();
}

/// A credential path absent at session startup is still denied when created
/// before the first confined spawn; its sibling remains readable. The `sh`
/// wrapper keeps the permission layer from short-circuiting the read, so this
/// exercises the OS sandbox's per-spawn deny.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_credential_created_after_session_start_is_denied() {
    use fakes::ProviderServer;
    use serde_json::{Value, json};
    use support::{function_call, hello, stream};

    let setup = Setup::new_with_sandbox_root();
    let fixture = setup.root.path().join("fh");
    fs::create_dir_all(&fixture).unwrap();
    let secret = fixture.join("late-credential");
    let sibling = fixture.join("sibling");
    assert!(
        !secret.exists(),
        "the credential is absent at session startup"
    );

    let server = ProviderServer::start([
        stream(&[function_call(
            "late_secret_1",
            "shell",
            &json!({"command": format!("sh -c 'cat {}'", secret.display())}),
        )]),
        stream(&[function_call(
            "sibling_1",
            "shell",
            &json!({"command": format!("sh -c 'cat {}'", sibling.display())}),
        )]),
        hello(),
    ])
    .unwrap();
    server.hold();
    setup.provider(&server);
    support::write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "sandbox": {"enabled": true},
            "providers": {"fake": {"credentials": {"work": {"file": secret}}}}
        }),
    );
    support::write_json(
        &setup.home().join("rules"),
        &json!({"decision": "allow", "tool": "shell", "prefix": "sh"}),
    );

    let run = thread::scope(|scope| {
        let fiber = scope.spawn(|| setup.fiber_run(&["ask", "read both files"]));
        assert!(
            server.await_requests(1, setup.deadline),
            "the session durably starts before its first provider request"
        );
        fs::write(&secret, "late-secret\n").unwrap();
        fs::write(&sibling, "ok\n").unwrap();
        server.release();
        fiber.join().unwrap()
    });
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<Value> = run
        .stdout
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let action = |command: &str| {
        lines
            .iter()
            .find(|line| {
                line["kind"] == "tool_call_requested"
                    && line["payload"]["arguments"].to_string().contains(command)
            })
            .and_then(|line| line["action_id"].as_str())
            .unwrap_or_else(|| panic!("a request for {command}"))
            .to_owned()
    };
    let late_id = action(secret.to_str().unwrap());
    let sibling_id = action(sibling.to_str().unwrap());
    let completed = |id: &str| {
        lines
            .iter()
            .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == id)
            .expect("the call completes")
    };
    let late_result = completed(&late_id);
    let late_text = late_result["payload"]["content"].to_string();
    #[cfg(target_os = "macos")]
    let refused = "Operation not permitted";
    #[cfg(target_os = "linux")]
    let refused = "Permission denied";
    assert!(
        late_text.contains(refused),
        "the late credential is denied: {late_text}"
    );
    assert_eq!(late_result["payload"]["status"], "failed");
    assert!(
        !late_text.contains("late-secret"),
        "the late credential is absent from output: {late_text}"
    );
    let sibling_result = completed(&sibling_id);
    assert_eq!(sibling_result["payload"]["status"], "completed");
    assert!(
        sibling_result["payload"]["content"]
            .to_string()
            .contains("ok"),
        "the sibling remains readable: {}",
        sibling_result["payload"]["content"]
    );
}
