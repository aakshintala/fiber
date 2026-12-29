//! `fiber ask` retries a failed model call, then fails it once the retries run
//! out (`docs/model-routing.md`, "When a model call fails"): the built
//! binary against the fake provider server, with zero backoffs so nothing
//! sleeps (`docs/testing.md`, "Levels").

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
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;

use fakes::{ProviderServer, Response};
use serde_json::{Value, json};
use support::{Deadline, HELLO_KINDS, KillGroup, Run, Setup, is_status, spawn_watched};

trait SetupExt: Sized {
    fn new_with_started_deadline() -> Self;
    fn within(deadline: Deadline) -> Self;
    fn provider_with_retry(&self, server: &ProviderServer, protocol: &str, attempts: u64);
    fn retry_ask(&self) -> Run;
    fn ask_with(&self, extra: &[&str]) -> Run;
}

impl SetupExt for Setup {
    #[track_caller]
    fn new_with_started_deadline() -> Self {
        Self::within(Deadline::start())
    }

    fn within(deadline: Deadline) -> Self {
        let root = fakes::TempDir::under(std::path::Path::new("/tmp"), "fa-retry");
        fs::create_dir_all(root.path().join("h")).unwrap();
        fs::set_permissions(
            root.path().join("h"),
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        fs::create_dir_all(root.path().join("w")).unwrap();
        Self {
            deadline,
            root,
            hub_slots: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Installs a provider `fake` with model `m` speaking `protocol` at the
    /// fake server, and configures `fake/m` with zero backoffs and
    /// `attempts` retries.
    fn provider_with_retry(&self, server: &ProviderServer, protocol: &str, attempts: u64) {
        let source = self.root.path().join("src");
        write_file(
            &source.join("extension.json"),
            &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
        );
        write_file(
            &source.join("providers/fake.json"),
            &json!({
                "name": "fake",
                "credential": {"env": "FIBER_TEST_FAKE_KEY"},
                "models": [{"id": "m", "protocol": protocol,
                    "base_url": format!("{}/v1", server.url()), "context_window": 100000}]
            }),
        );
        let request = extensions::Request::Path(source);
        support::install_with_retry(
            &self.home(),
            self.deadline.start_wait(),
            &request,
            "0.0.0",
            None,
        );
        write_file(
            &self.home().join("config.json"),
            &json!({"model": "fake/m", "retry": {
                "attempts": attempts,
                "initial_delay_ms": 0,
                "max_delay_ms": 0,
            }}),
        );
    }

    /// Runs `fiber ask hi` in its own process group, waits for it under the
    /// test's [`Deadline`], and asserts that nothing it started is left in the
    /// group (`docs/testing.md`, "Running tests").
    #[track_caller]
    fn retry_ask(&self) -> Run {
        self.ask_with(&[])
    }

    /// Runs `fiber ask <extra...> hi`: `extra` holds flags such as `-c`,
    /// between `ask` and the prompt.
    #[track_caller]
    fn ask_with(&self, extra: &[&str]) -> Run {
        let mut argv = vec!["ask"];
        argv.extend_from_slice(extra);
        argv.push("hi");
        let what = format!("`fiber {}` to exit", argv.join(" "));
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(argv)
            .current_dir(self.root.path().join("w"))
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, watchdog) = spawn_watched(&mut command);
        let group = child.id();
        let guard = KillGroup(group);
        drop(child.stdin.take());
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(child.wait_with_output()).unwrap());
        let output = match self.deadline.recv(&finished) {
            Ok(output) => output.unwrap(),
            Err(_) => support::expired(self.deadline, group, &finished, &what),
        };
        assert!(
            !fakes::group_alive(group),
            "`fiber` left a process in its group behind"
        );
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        Run::from(output)
    }
}

fn write_file(file: &std::path::Path, value: &Value) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, value.to_string()).unwrap();
}

/// One finished run: its exit code and stdout's lines, parsed.
impl From<Output> for Run {
    fn from(output: Output) -> Self {
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines = stdout
            .lines()
            .filter(|l| !is_status(l))
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        Self {
            code: output.status.code(),
            lines,
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

trait RunExt: Sized {
    fn last(&self) -> &Value;
    fn session_dir(&self, setup: &Setup) -> PathBuf;
    fn retried(&self) -> Vec<&str>;
    fn scheduled(&self) -> Vec<&Value>;
}

impl RunExt for Run {
    fn last(&self) -> &Value {
        self.lines.last().expect("stdout has a line")
    }

    /// The session's directory, from its id.
    fn session_dir(&self, setup: &Setup) -> PathBuf {
        let workspace = fs::canonicalize(setup.root.path().join("w")).unwrap();
        let key = log::project_key(&workspace);
        setup
            .home()
            .join("projects")
            .join(key)
            .join("sessions")
            .join(self.session_id())
    }

    /// The `code` of every `retry_scheduled`, in order.
    fn retried(&self) -> Vec<&str> {
        self.lines
            .iter()
            .filter(|l| l["kind"] == "retry_scheduled")
            .map(|l| l["payload"]["code"].as_str().unwrap())
            .collect()
    }

    /// The payload of every `retry_scheduled`, in order.
    fn scheduled(&self) -> Vec<&Value> {
        self.lines
            .iter()
            .filter(|l| l["kind"] == "retry_scheduled")
            .map(|l| &l["payload"])
            .collect()
    }
}

/// An `openai-responses` stream answering `Hello.` in two fragments.
fn responses_hello() -> Response {
    responses_stream(&[
        json!({"type": "response.output_text.delta", "delta": "Hel"}),
        json!({"type": "response.output_text.delta", "delta": "lo."}),
        json!({"type": "response.output_item.done", "item": {
            "type": "message", "content": [{"type": "output_text", "text": "Hello."}]
        }}),
        json!({"type": "response.completed", "response": {
            "id": "resp_1", "status": "completed",
            "usage": {"input_tokens": 10, "output_tokens": 3}
        }}),
    ])
}

fn responses_stream(events: &[Value]) -> Response {
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    Response::stream(body)
}

/// The same stream cut before its terminal event: no `response.completed`.
fn responses_cut() -> Response {
    responses_stream(&[
        json!({"type": "response.output_text.delta", "delta": "Hel"}),
        json!({"type": "response.output_item.done", "item": {
            "type": "message", "content": [{"type": "output_text", "text": "Hello."}]
        }}),
    ])
}

/// An `anthropic-messages` stream answering `Hello.`.
fn anthropic_hello() -> Response {
    anthropic_stream(&[
        json!({"type": "message_start", "message": {"id": "msg_1"}}),
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "Hello."}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 3}}),
        json!({"type": "message_stop"}),
    ])
}

fn anthropic_schema_enforcement_failed_empty() -> Response {
    anthropic_stream(&[
        json!({"type": "message_start", "message": {"id": "msg_1"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "schema_enforcement_failed"}}),
        json!({"type": "message_stop"}),
    ])
}

fn anthropic_schema_enforcement_failed_with_completed_tool() -> Response {
    anthropic_stream(&[
        json!({"type": "message_start", "message": {"id": "msg_1"}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "toolu_failed", "name": "read", "input": {}
        }}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": "{\"path\":\"read-me.txt\"}"
        }}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "schema_enforcement_failed"}}),
        json!({"type": "message_stop"}),
    ])
}

fn anthropic_stream(events: &[Value]) -> Response {
    let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    Response::stream(body)
}

/// The same stream cut before its terminal event: no `message_stop`.
fn anthropic_cut() -> Response {
    anthropic_stream(&[
        json!({"type": "message_start", "message": {"id": "msg_1"}}),
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "Hello."}}),
    ])
}

/// An `openai-completions` stream answering `hi`.
fn completions_hello() -> Response {
    let chunks = [
        json!({"id": "gen-1", "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": null}]}),
        json!({"id": "gen-1", "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        json!({"id": "gen-1", "choices": [],
            "usage": {"prompt_tokens": 10, "completion_tokens": 3}}),
    ];
    let mut body: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    Response::stream(body)
}

/// The same stream cut before its terminal event: no `[DONE]`.
fn completions_cut() -> Response {
    let chunk = json!({"id": "gen-1", "object": "chat.completion.chunk",
        "choices": [{"index": 0, "delta": {"content": "hi"}, "finish_reason": "stop"}]});
    Response::stream(format!("data: {chunk}\n\n"))
}

/// A `google-generative-ai` stream answering `hi`.
fn gemini_hello() -> Response {
    gemini_stream(&[json!({"candidates": [{
        "content": {"role": "model", "parts": [{"text": "hi"}]},
        "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 3}})])
}

fn gemini_stream(chunks: &[Value]) -> Response {
    let body: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    Response::stream(body)
}

/// The same stream cut before its terminal event: no `finishReason`.
fn gemini_cut() -> Response {
    gemini_stream(&[json!({"candidates": [{
        "content": {"role": "model", "parts": [{"text": "hi"}]}}]})])
}

/// The event kinds of an ask that fails its first model call, then
/// answers `Hello.` in two fragments after one retry.
const RETRIED_HELLO_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "usage_recorded",
    "assistant_message_completed",
];
const RETRIED_HELLO_RETRY: &[&str] = &[
    "retry_scheduled",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const RETRIED_HELLO_KINDS: &[&[&str]] = &[RETRIED_HELLO_START, RETRIED_HELLO_RETRY];

/// The documented session/process order in a complete ask stream.
#[track_caller]
fn assert_session_order(lines: &[Value]) {
    let ordered: Vec<&Value> = lines
        .iter()
        .filter(|line| {
            !matches!(
                line["kind"].as_str(),
                Some("clients" | "session_status" | "attention" | "date_changed")
            )
        })
        .collect();
    let position = |kind: &str| ordered.iter().position(|line| line["kind"] == kind);
    let session_started = position("session_started");
    if let Some(session_started) = session_started {
        assert_eq!(
            session_started, 0,
            "`session_started` must be first (`docs/events.md`, `session_started`)",
        );
    }
    if let Some(fiber_exited) = position("fiber_exited") {
        assert_eq!(
            fiber_exited,
            ordered.len() - 1,
            "`fiber_exited` must be last (`docs/events.md`, `fiber_exited`)",
        );
    }
    if let Some(preamble_built) = position("preamble_built") {
        for (kind, start) in [
            ("session_started", session_started),
            ("fiber_started", position("fiber_started")),
        ] {
            if let Some(start) = start {
                assert!(
                    start < preamble_built,
                    "`{kind}` must precede `preamble_built` (`docs/events.md`, `Preamble`)",
                );
            }
        }
    }
}

fn assert_expected_kinds(lines: &[Value], segments: &[&[&str]]) {
    support::assert_kinds_multiset(lines, &segments.concat(), &[], None, support::COUNT_DOC);
    assert_session_order(lines);
}

/// Installs `fake/m` speaking `protocol` at `server` with `attempts`
/// retries, runs `fiber ask hi` against `[failure, success]`, and asserts
/// the ask succeeds after exactly one retry.
#[track_caller]
fn succeeds_after_one_retry(
    deadline: Deadline,
    protocol: &str,
    failure: Response,
    success: Response,
    code: &str,
    attempts: u64,
) {
    let setup = Setup::within(deadline);
    let server = ProviderServer::start([failure, success]).unwrap();
    setup.provider_with_retry(&server, protocol, attempts);
    let run = setup.retry_ask();
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, RETRIED_HELLO_KINDS);
    assert_eq!(run.last()["payload"]["text"], "Hello.");
    assert_eq!(run.retried(), [code]);
    assert_eq!(server.requests().len(), 2);
    let failed = run
        .lines
        .iter()
        .find(|l| l["kind"] == "assistant_message_completed" && l["payload"]["outcome"] == "failed")
        .unwrap();
    assert!(failed["payload"].get("attempt").is_none());
}

#[test]
fn a_429_asking_for_2_seconds_over_the_cap_records_retry_after_ms_2000() {
    let setup = Setup::new_with_started_deadline();
    let server =
        ProviderServer::start([Response::status(429, "{}").header("retry-after", "2")]).unwrap();
    setup.provider_with_retry(&server, "openai-responses", 3);
    let run = setup.retry_ask();
    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, FAILED_AT_ONCE_KINDS);
    let completed = run
        .lines
        .iter()
        .find(|l| l["kind"] == "assistant_message_completed")
        .unwrap();
    assert_eq!(completed["payload"]["error"]["code"], "rate_limited");
    assert_eq!(completed["payload"]["error"]["retry_after_ms"], 2000);
    assert!(completed["payload"]["error"].get("retry_after").is_none());
    assert!(completed["payload"].get("attempt").is_none());
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn repeated_provider_failure_exhausts_retries_and_fails_ask() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([
        Response::status(503, "{}"),
        Response::status(503, "{}"),
        Response::status(503, "{}"),
        Response::status(503, "{}"),
    ])
    .unwrap();
    setup.provider_with_retry(&server, "openai-responses", 3);

    let run = setup.retry_ask();
    let mut kinds = FAILED_AT_ONCE_START.to_vec();
    for _ in 0..3 {
        kinds.extend_from_slice(&[
            "retry_scheduled",
            "assistant_message_started",
            "usage_recorded",
            "assistant_message_completed",
        ]);
    }
    kinds.extend_from_slice(FAILED_AT_ONCE_END);
    support::assert_kinds_multiset(&run.lines, &kinds, &[], None, support::COUNT_DOC);
    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    assert_eq!(server.requests().len(), 4);
    assert_eq!(run.retried(), ["provider_unavailable"; 3]);
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "turn_completed")
        .unwrap();
    assert_eq!(completed["payload"]["outcome"], "failed");
    assert_eq!(
        completed["payload"]["error"]["code"],
        "provider_unavailable"
    );
}

#[test]
fn sigint_cancels_ask_during_retry_backoff() {
    let setup = Setup::new_with_started_deadline();
    let clock = support::moved_clock::MovedClock::new(setup.root.path());
    let server = ProviderServer::start([Response::status(503, "{}")]).unwrap();
    setup.provider_with_retry(&server, "openai-responses", 3);
    write_file(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "retry": {
            "attempts": 3, "initial_delay_ms": 60000, "max_delay_ms": 60000
        }}),
    );
    let (key, value) = clock.env();
    let mut command = setup.fiber_debug_build(&["ask", "hi"]);
    command
        .current_dir(setup.workspace())
        .env(key, value)
        .env("FIBER_TEST_FAKE_KEY", "sk-test");
    let mark = clock.mark("session.retry");
    let (mut child, watchdog) = spawn_watched(&mut command);
    let group = child.id();
    let guard = KillGroup(group);
    drop(child.stdin.take());
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()).unwrap());
    clock.wait_parked(mark, setup.deadline);
    assert!(fakes::kill_pid(group, "INT").unwrap());
    let output = match setup.deadline.recv(&finished) {
        Ok(output) => output.unwrap(),
        Err(_) => support::expired(setup.deadline, group, &finished, "interrupted ask to exit"),
    };
    assert!(!fakes::group_alive(group));
    std::mem::forget(guard);
    watchdog.stand_down(setup.deadline.cleanup_phase());
    let run = Run::from(output);
    assert_eq!(run.code, Some(130), "stderr: {}", run.stderr);
    assert_eq!(server.requests().len(), 1);
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "turn_completed")
        .unwrap();
    assert_eq!(completed["payload"]["outcome"], "interrupted");
    let mut kinds = FAILED_AT_ONCE_START.to_vec();
    kinds.push("retry_scheduled");
    kinds.extend_from_slice(FAILED_AT_ONCE_END);
    support::assert_kinds_multiset(&run.lines, &kinds, &[], None, support::COUNT_DOC);
}

#[test]
fn server_errors_timeouts_and_conflicts_are_retried() {
    let deadline = Deadline::start();
    for status in [500, 503, 529, 408, 409] {
        succeeds_after_one_retry(
            deadline,
            "openai-responses",
            Response::status(status, "{}"),
            responses_hello(),
            "provider_unavailable",
            3,
        );
    }
}

#[test]
fn a_dropped_connection_is_retried() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([Response::drop_connection(), responses_hello()]).unwrap();
    setup.provider_with_retry(&server, "openai-responses", 3);
    let run = setup.retry_ask();
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, RETRIED_HELLO_KINDS);
    assert_eq!(run.last()["payload"]["text"], "Hello.");
    assert_eq!(run.retried(), ["connection_failed"]);
    assert!(
        server.await_requests(2, setup.deadline),
        "both attempts reach the server"
    );
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn a_stream_cut_short_is_retried_on_every_protocol() {
    let deadline = Deadline::start();
    // Each cut stream emits one fragment before it ends: the failed attempt
    // is one `assistant_message_delta`, then the retry answers `Hello.`.
    // Only `openai-responses` answers in two fragments, so only it has a
    // second delta after its `retry_scheduled`. Every cut writes its
    // zero-count `usage_recorded` before it fails, under the generation it
    // named or, for a cut before any id, one Fiber minted (`docs/events.md`,
    // "Usage and notices"). The model declares no prices, so each `cost` is
    // `null`.
    for (protocol, cut, hello, retried_deltas, cut_usage) in [
        (
            "openai-responses",
            responses_cut(),
            responses_hello(),
            2,
            None,
        ),
        (
            "anthropic-messages",
            anthropic_cut(),
            anthropic_hello(),
            1,
            Some("msg_1"),
        ),
        (
            "openai-completions",
            completions_cut(),
            completions_hello(),
            1,
            Some("gen-1"),
        ),
        (
            "google-generative-ai",
            gemini_cut(),
            gemini_hello(),
            1,
            None,
        ),
    ] {
        let setup = Setup::within(deadline);
        let server = ProviderServer::start([Response::stream(cut.body), hello]).unwrap();
        setup.provider_with_retry(&server, protocol, 3);
        let run = setup.retry_ask();
        let mut expected = vec![
            "session_started",
            "fiber_started",
            "extensions_loaded",
            "preamble_built",
            "opening_message",
            "turn_started",
            "step_started",
            "assistant_message_started",
            "assistant_message_delta",
            "usage_recorded",
        ];
        expected.extend([
            "assistant_message_completed",
            "retry_scheduled",
            "assistant_message_started",
        ]);
        expected.extend(std::iter::repeat_n(
            "assistant_message_delta",
            retried_deltas,
        ));
        expected.extend([
            "text_completed",
            "usage_recorded",
            "assistant_message_completed",
            "turn_completed",
            "fiber_exited",
        ]);
        assert_eq!(run.code, Some(0), "{protocol}: {}", run.stderr);
        support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
        assert_session_order(&run.lines);
        assert_eq!(run.retried(), ["stream_incomplete"], "{protocol}");
        assert_eq!(server.requests().len(), 2, "{protocol}");
        let usages: Vec<&Value> = run
            .lines
            .iter()
            .filter(|l| l["kind"] == "usage_recorded")
            .collect();
        assert_eq!(usages.len(), 2, "{protocol}");
        let id = usages[0]["payload"]["generation_id"].as_str().unwrap();
        match cut_usage {
            Some(generation) => assert_eq!(id, generation, "{protocol}"),
            None => assert!(id.starts_with("fiber-"), "{protocol}: {id}"),
        }
        assert_eq!(usages[0]["payload"]["tokens"]["input"], 0);
        assert_eq!(usages[0]["payload"]["tokens"]["cache_read"], 0);
        assert_eq!(usages[0]["payload"]["tokens"]["output"], 0);
        assert_eq!(
            usages[0]["payload"]["input_bytes"].as_u64().unwrap(),
            u64::try_from(server.requests()[0].body.len()).unwrap(),
            "{protocol}"
        );
        for usage in &usages {
            assert!(usage["payload"]["cost"].is_null(), "{protocol}");
        }
    }
}

/// The event kinds of a cold `ask --resume` that fails its first model
/// call, then answers after one retry: the resumed process writes no
/// `session_started`, starting at `fiber_started` (`docs/events.md`,
/// "Process boundary").
const RESUMED_RETRIED_START: &[&str] = &[
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "usage_recorded",
    "assistant_message_completed",
    "retry_scheduled",
];
const RESUMED_RETRIED_END: &[&str] = &[
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const RESUMED_RETRIED_KINDS: &[&[&str]] = &[RESUMED_RETRIED_START, RESUMED_RETRIED_END];

#[test]
fn a_resumed_run_takes_its_retry_attempts_from_dash_c() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([
        responses_hello(),
        Response::status(503, "{}"),
        responses_hello(),
    ])
    .unwrap();
    setup.provider_with_retry(&server, "openai-responses", 0);
    let first = setup.retry_ask();
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    support::assert_kinds_multiset(&first.lines, &HELLO_KINDS, &[], None, support::COUNT_DOC);
    assert_session_order(&first.lines);
    let id = first.session_id().to_owned();
    // The resume starts a process, so `-c` is its per-run layer: without
    // it attempts 0 would fail the resumed ask at once.
    let run = setup.ask_with(&["--resume", &id, "-c", "retry.attempts=2"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, RESUMED_RETRIED_KINDS);
    assert_eq!(run.retried(), ["provider_unavailable"]);
    let scheduled = run.scheduled();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0]["last_attempt"], json!(3));
    assert_eq!(server.requests().len(), 3);
}

/// The event kinds of an ask whose model call fails without a retry.
const FAILED_AT_ONCE_START: &[&str] = &[
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "usage_recorded",
    "assistant_message_completed",
];
const FAILED_AT_ONCE_END: &[&str] = &["turn_completed", "fiber_exited"];
const FAILED_AT_ONCE_KINDS: &[&[&str]] = &[FAILED_AT_ONCE_START, FAILED_AT_ONCE_END];

const SCHEMA_FAILURE_TOOL_DELTA: &[&str] = &["tool_call_arguments_delta"];
const SCHEMA_FAILURE_RETRIED_END: &[&str] = &[
    "retry_scheduled",
    "assistant_message_started",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const SCHEMA_FAILURE_RETRIED_KINDS: &[&[&str]] = &[
    RETRIED_HELLO_START,
    SCHEMA_FAILURE_TOOL_DELTA,
    SCHEMA_FAILURE_RETRIED_END,
];
const SCHEMA_FAILURE_EXHAUSTED_END: &[&str] = &[
    "retry_scheduled",
    "assistant_message_started",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const SCHEMA_FAILURE_EXHAUSTED_KINDS: &[&[&str]] =
    &[RETRIED_HELLO_START, SCHEMA_FAILURE_EXHAUSTED_END];

#[test]
fn retry_scheduled_carries_last_attempt_from_configured_attempts() {
    // `last_attempt` is 1 + the config-file attempts: each run fails
    // once with a 503, then answers.
    for (attempts, last_attempt) in [(2, 3), (1, 2)] {
        let setup = Setup::new_with_started_deadline();
        let server =
            ProviderServer::start([Response::status(503, "{}"), responses_hello()]).unwrap();
        setup.provider_with_retry(&server, "openai-responses", attempts);
        let run = setup.retry_ask();
        assert_eq!(run.code, Some(0), "attempts {attempts}: {}", run.stderr);
        assert_eq!(
            run.retried(),
            ["provider_unavailable"],
            "attempts {attempts}"
        );
        assert_eq!(server.requests().len(), 2, "attempts {attempts}");
        let scheduled = run.scheduled();
        assert_eq!(scheduled.len(), 1, "attempts {attempts}");
        assert_eq!(
            scheduled[0]["last_attempt"],
            json!(last_attempt),
            "attempts {attempts}"
        );
    }
    // A per-run `-c retry.attempts=2` wins over attempts 0 in the file:
    // without it the ask below would fail at once.
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([Response::status(503, "{}"), responses_hello()]).unwrap();
    setup.provider_with_retry(&server, "openai-responses", 0);
    let run = setup.ask_with(&["-c", "retry.attempts=2"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, RETRIED_HELLO_KINDS);
    assert_eq!(run.retried(), ["provider_unavailable"]);
    assert_eq!(server.requests().len(), 2);
    let scheduled = run.scheduled();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0]["last_attempt"], json!(3));
}

#[test]
fn a_401_that_echoes_the_key_is_logged_redacted() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([Response::status(
        401,
        r#"{"error":{"message":"Incorrect API key provided: sk-test"}}"#,
    )])
    .unwrap();
    setup.provider_with_retry(&server, "openai-responses", 3);
    let run = setup.retry_ask();
    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, FAILED_AT_ONCE_KINDS);
    let message = run
        .lines
        .iter()
        .find(|l| l["kind"] == "assistant_message_completed")
        .unwrap();
    assert_eq!(
        message["payload"]["error"]["provider"]["message"],
        "Incorrect API key provided: [redacted]"
    );
    // A key provider reads the key `fiber login` stores, so the sentence
    // advises it (`docs/errors.md`, "The shape").
    assert_eq!(
        message["payload"]["error"]["message"],
        "fake rejected the credential (HTTP 401). Check the key it is configured with, or log \
         in again with `fiber login fake`."
    );
    for line in &run.lines {
        assert!(
            !serde_json::to_string(line).unwrap().contains("sk-test"),
            "stdout echoes the key: {line}"
        );
    }
    let log = fs::read_to_string(run.session_dir(&setup).join("events.jsonl")).unwrap();
    assert!(log.contains("[redacted]"), "the log redacts the key");
    assert!(!log.contains("sk-test"), "the log echoes the key");
}

#[test]
fn a_schema_enforcement_failure_retries_without_running_or_recording_its_tool_call() {
    let deadline = Deadline::start();
    let setup = Setup::within(deadline);
    fs::write(setup.root.path().join("w/read-me.txt"), "fixture content").unwrap();
    let server = ProviderServer::start([
        anthropic_schema_enforcement_failed_with_completed_tool(),
        anthropic_hello(),
    ])
    .unwrap();
    setup.provider_with_retry(&server, "anthropic-messages", 1);

    let run = setup.retry_ask();
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, SCHEMA_FAILURE_RETRIED_KINDS);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body, requests[1].body);

    let history = fs::read_to_string(run.session_dir(&setup).join("events.jsonl")).unwrap();
    let history: Vec<Value> = history
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(history.iter().all(|line| {
        !matches!(
            line["kind"].as_str(),
            Some("tool_call_requested" | "tool_call_started" | "tool_call_completed")
        )
    }));
}

#[test]
fn schema_enforcement_failure_after_retries_fails_the_turn_as_stream_incomplete() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([
        anthropic_schema_enforcement_failed_empty(),
        anthropic_schema_enforcement_failed_empty(),
    ])
    .unwrap();
    setup.provider_with_retry(&server, "anthropic-messages", 1);

    let run = setup.retry_ask();
    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    assert_expected_kinds(&run.lines, SCHEMA_FAILURE_EXHAUSTED_KINDS);
    assert_eq!(run.retried(), ["stream_incomplete"]);
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "turn_completed")
        .unwrap();
    assert_eq!(completed["payload"]["outcome"], "failed");
    assert_eq!(completed["payload"]["error"]["code"], "stream_incomplete");
    assert_eq!(server.requests().len(), 2);
    let scheduled = run.scheduled();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0]["last_attempt"], json!(2));
}
