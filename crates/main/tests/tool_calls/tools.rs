//! Binary-level tests of the built-in tools `fiber ask` registers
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
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use fakes::{ProviderServer, Response, Watchdog};
use serde_json::{Value, json};
use support::{
    Deadline, DetachedHub, KillGroup, PIXEL, PIXEL_BASE64, SENT, SessionGuard, Setup, StdoutRun,
    TOOL_NAMES, connect_detached_hub, function_call, git, hello, holds_marker, is_status,
    read_kinds, spawn_watched, stream, subscribe_as, text_reply, tool_names, until,
};

fn timeout_message(args: &[&str], report: Option<&str>) -> String {
    match report {
        Some(report) => format!(
            "`fiber {}` to exit; timeout report:\n{report}",
            args.join(" ")
        ),
        None => format!("`fiber {}` to exit", args.join(" ")),
    }
}

trait SetupExt: Sized {
    fn new_with_started_deadline() -> Self;
    fn within(deadline: Deadline) -> Self;
    fn provider_with_defaults(&self, server: &ProviderServer);
    fn provider_priced(&self, server: &ProviderServer, cost: Value);
    fn tools_provider_on(&self, server: &ProviderServer, protocol: &str);
    fn provider_on_input(&self, server: &ProviderServer, protocol: &str, input: Option<Vec<&str>>);
    fn provider_on_cost(&self, server: &ProviderServer, protocol: &str, cost: Option<Value>);
    fn provider_on_cost_input(
        &self,
        server: &ProviderServer,
        protocol: &str,
        cost: Option<Value>,
        input: Option<Vec<&str>>,
    );
    fn provider_with_reviewer_thinking(&self, server: &ProviderServer);
    fn tools_run(&self, args: &[&str]) -> StdoutRun;
    fn tools_run_with_session_env(&self, args: &[&str], session_env: Option<&str>) -> StdoutRun;
    fn tools_run_with_report(
        &self,
        args: &[&str],
        session_env: Option<&str>,
        report: Option<&dyn Fn() -> String>,
    ) -> StdoutRun;
    fn run_then(
        &self,
        args: &[&str],
        when: impl Fn(&[Value]) -> bool + Send + 'static,
        act: impl FnOnce(),
        session_env: Option<&str>,
    ) -> StdoutRun;
}

impl SetupExt for Setup {
    #[track_caller]
    fn new_with_started_deadline() -> Self {
        Self::within(Deadline::start())
    }

    fn within(deadline: Deadline) -> Self {
        let root = fakes::TempDir::new("fa");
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

    /// Installs a provider `fake` with model `m` on `openai-responses` at the
    /// fake server, and makes `fake/m` the configured model.
    fn provider_with_defaults(&self, server: &ProviderServer) {
        self.provider_on_cost(server, "openai-responses", None);
    }

    /// [`Setup::provider_with_defaults`] with `cost` as model `m`'s declared prices.
    fn provider_priced(&self, server: &ProviderServer, cost: Value) {
        self.provider_on_cost(server, "openai-responses", Some(cost));
    }

    /// [`Setup::provider_with_defaults`] on `protocol`.
    fn tools_provider_on(&self, server: &ProviderServer, protocol: &str) {
        self.provider_on_input(server, protocol, Some(vec!["text", "image"]));
    }

    /// [`Setup::provider_on`], with `input` as the model's declared input
    /// kinds, or none when it declares none.
    fn provider_on_input(&self, server: &ProviderServer, protocol: &str, input: Option<Vec<&str>>) {
        self.provider_on_cost_input(server, protocol, None, input);
    }

    /// [`Setup::provider_on_input`], with `cost` as the model's declared
    /// prices, or none when it declares none.
    fn provider_on_cost(&self, server: &ProviderServer, protocol: &str, cost: Option<Value>) {
        self.provider_on_cost_input(server, protocol, cost, Some(vec!["text", "image"]));
    }

    /// The shared body behind [`Setup::provider_with_defaults`] and
    /// [`Setup::provider_priced`]: `cost` is written only when present.
    fn provider_on_cost_input(
        &self,
        server: &ProviderServer,
        protocol: &str,
        cost: Option<Value>,
        input: Option<Vec<&str>>,
    ) {
        let source = self.root.path().join("src");
        write(
            &source.join("extension.json"),
            &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
        );
        // The reviewer asks in prose: the fake server scripts its replies as text.
        let mut model = json!({"id": "m", "protocol": protocol,
            "base_url": format!("{}/v1", server.url()), "context_window": 100000,
            "compat": {"tool_choice": "ignored"}});
        if let Some(input) = input {
            model["input"] = json!(input);
        }
        if let Some(cost) = cost {
            model["cost"] = cost;
        }
        write(
            &source.join("providers/fake.json"),
            &json!({
                "name": "fake",
                "credential": {"env": "FIBER_TEST_FAKE_KEY"},
                "models": [model]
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
        write(
            &self.home().join("config.json"),
            &json!({"model": "fake/m"}),
        );
    }

    /// Installs a provider `fake` with models `m` and `r` on
    /// `openai-responses` at the fake server, `r` declaring the `high` and
    /// `minimal` thinking levels: the session runs on `m`, the reviewer on
    /// `r`.
    fn provider_with_reviewer_thinking(&self, server: &ProviderServer) {
        let source = self.root.path().join("src");
        write(
            &source.join("extension.json"),
            &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
        );
        write(
            &source.join("providers/fake.json"),
            &json!({
                "name": "fake",
                "credential": {"env": "FIBER_TEST_FAKE_KEY"},
                "models": [
                    {"id": "m", "protocol": "openai-responses",
                        "base_url": format!("{}/v1", server.url()), "context_window": 100000},
                    {"id": "r", "protocol": "openai-responses",
                        "base_url": format!("{}/v1", server.url()), "context_window": 100000,
                        "compat": {"tool_choice": "ignored"},
                        "thinking_levels": ["high", "minimal"]},
                ]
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
        write(
            &self.home().join("config.json"),
            &json!({"model": "fake/m", "reviewer": {"model": "fake/r"}}),
        );
    }

    /// Runs `fiber` in its own process group, waits for it under the test's
    /// [`Deadline`], and asserts that nothing it started is left in the
    /// group, after a timeout too (`docs/testing.md`, "Running tests").
    /// A watchdog beside it kills that group if this process dies first.
    #[track_caller]
    fn tools_run(&self, args: &[&str]) -> StdoutRun {
        self.tools_run_with_session_env(args, None)
    }

    #[track_caller]
    fn tools_run_with_session_env(&self, args: &[&str], session_env: Option<&str>) -> StdoutRun {
        self.tools_run_with_report(args, session_env, None)
    }

    #[track_caller]
    fn tools_run_with_report(
        &self,
        args: &[&str],
        session_env: Option<&str>,
        report: Option<&dyn Fn() -> String>,
    ) -> StdoutRun {
        let home = self.home();
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(args)
            .current_dir(self.workspace())
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", home)
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(value) = session_env {
            command.env("FIBER_SESSION_ID", value);
        }
        let (child, watchdog) = spawn_watched(&mut command);
        let group = child.id();
        let guard = KillGroup(group);
        let (done, finished) = mpsc::channel();
        thread::spawn(move || done.send(child.wait_with_output()).unwrap());
        let output = match self.deadline.recv(&finished) {
            Ok(output) => output.unwrap(),
            Err(_) => {
                let report = report.map(|report| report());
                support::expired(
                    self.deadline,
                    group,
                    &finished,
                    &timeout_message(args, report.as_deref()),
                )
            }
        };
        assert!(
            fakes::group_empties(group, self.deadline),
            "`fiber` left a process in its group behind"
        );
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        StdoutRun::from(output)
    }

    /// Runs `fiber` as [`Setup::run`] does, reading stdout as it is
    /// written, and calls `act` once the lines so far satisfy `when`: two
    /// waits under the test's [`Deadline`]: for the lines `when` needs, then
    /// for the exit.
    #[track_caller]
    fn run_then(
        &self,
        args: &[&str],
        when: impl Fn(&[Value]) -> bool + Send + 'static,
        act: impl FnOnce(),
        session_env: Option<&str>,
    ) -> StdoutRun {
        let mut command = Command::new(crate::support::fiber_release_binary());
        command
            .args(args)
            .current_dir(self.workspace())
            .env_clear()
            .envs(fakes::child_env())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.path())
            .env("FIBER_HOME", self.home())
            .env("FIBER_TEST_FAKE_KEY", "sk-test")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(value) = session_env {
            command.env("FIBER_SESSION_ID", value);
        }
        let (mut child, watchdog) = spawn_watched(&mut command);
        let group = child.id();
        let guard = KillGroup(group);
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (err_tx, err_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut text = String::new();
            match std::io::Read::read_to_string(&mut stderr, &mut text) {
                Ok(_) | Err(_) => {}
            }
            match err_tx.send(text) {
                Ok(()) | Err(_) => {}
            }
        });
        let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let text_collector = std::sync::Arc::clone(&text);
        let (matched_tx, matched) = mpsc::channel();
        let (finished_tx, finished) = mpsc::channel();
        thread::spawn(move || {
            let mut lines = Vec::new();
            let mut sent = false;
            for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)) {
                let line = line.unwrap();
                if is_status(&line) {
                    continue;
                }
                text_collector.lock().unwrap().push_str(&line);
                text_collector.lock().unwrap().push('\n');
                lines.push(serde_json::from_str(&line).unwrap_or(Value::Null));
                if !sent && when(&lines) {
                    sent = true;
                    if matched_tx.send(()).is_err() {
                        return;
                    }
                }
            }
            let status = child.wait().unwrap();
            let stderr = err_rx.recv().unwrap_or_default();
            let stdout = text_collector.lock().unwrap().clone();
            match finished_tx.send((status, stdout, lines, stderr)) {
                Ok(()) | Err(_) => {}
            }
        });
        match self.deadline.recv(&matched) {
            Ok(()) => act(),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!(
                    "`fiber {}` exited before the lines run_then waits for",
                    args.join(" ")
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let so_far = text.lock().unwrap().clone();
                support::expired(
                    self.deadline,
                    group,
                    &finished,
                    &format!(
                        "`fiber {}` to write the lines run_then waits for; so far: {so_far}",
                        args.join(" ")
                    ),
                )
            }
        }
        let (status, stdout, lines, stderr) = match self.deadline.recv(&finished) {
            Ok(done) => done,
            Err(_) => support::expired(
                self.deadline,
                group,
                &finished,
                &format!("`fiber {}` to exit after the act", args.join(" ")),
            ),
        };
        assert!(
            fakes::group_empties(group, self.deadline),
            "`fiber` left a process in its group behind"
        );
        std::mem::forget(guard);
        watchdog.stand_down(self.deadline.cleanup_phase());
        StdoutRun {
            run: support::Run {
                code: status.code(),
                lines,
                stderr,
            },
            stdout,
        }
    }
}

fn write(file: &Path, value: &Value) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, value.to_string()).unwrap();
}

/// Every diagnostic line under the home's `logs/`, parsed.
fn log_lines(setup: &Setup) -> Vec<Value> {
    let mut lines = Vec::new();
    let logs = setup.home().join("logs");
    for entry in fs::read_dir(&logs).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        for line in text.lines() {
            lines.push(serde_json::from_str(line).unwrap());
        }
    }
    lines
}

/// At `debug` one `web_fetch` call writes one `web_fetch` line: the
/// single hop's status and consumed body bytes, with the headers time at
/// or before the total, and none of the identity fields other purposes
/// carry.
#[test]
fn a_debug_fetch_writes_one_web_fetch_line() {
    let setup = Setup::new_with_started_deadline();
    let page = ProviderServer::start([Response {
        status: 200,
        headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
        body: b"fetched".to_vec(),
        drop_connection: false,
        stall: false,
    }])
    .unwrap();
    let model = ProviderServer::start([
        stream(&[function_call(
            "call_fetch",
            "web_fetch",
            &json!({"url": page.url()}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&model);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "diagnostics": {"level": "debug"}}),
    );
    // The URL rides the prompt, so the host is known and the fetch
    // takes the network fast path (`docs/permissions.md`, "Fast paths").
    let run = setup.tools_run(&["ask", &format!("fetch {}", page.url())]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        model.await_requests(2, setup.deadline),
        "the model was asked, then answered: a passing test really fetched"
    );
    assert!(
        page.await_requests(1, setup.deadline),
        "the fetch reached the page: a passing test really fetched"
    );
    let lines = log_lines(&setup);
    let fetched: Vec<_> = lines
        .iter()
        .filter(|line| line["code"] == "http_request" && line["data"]["purpose"] == "web_fetch")
        .collect();
    // `docs/state.md`, "What each part holds": one line per actual HTTP request.
    assert_eq!(fetched.len(), 1, "{lines:?}");
    let data = &fetched[0]["data"];
    assert_eq!(data["status"], 200);
    assert_eq!(data["response_bytes"], 7);
    assert_eq!(data["request_bytes"], 0);
    assert_eq!(data["attempt"], 1);
    for key in ["provider", "extension", "model", "host", "path"] {
        assert!(data.get(key).is_none(), "no {key}: {data}");
    }
    let headers_ms = data["headers_ms"].as_u64().expect("headers_ms is set");
    let total_ms = data["total_ms"].as_u64().expect("total_ms is set");
    assert!(headers_ms <= total_ms, "{data}");
}

impl StdoutRun {
    /// The session's directory, from its id.
    fn tools_session_dir(&self, setup: &Setup) -> PathBuf {
        log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()))
            .join(self.session_id())
    }
}

/// `preamble_built` for `reason`, with the five built-in tools and nothing
/// replaced. A resume builds the same set again; it does not replace one.
fn assert_preamble(run: &StdoutRun, reason: &str) {
    let preamble = run
        .lines
        .iter()
        .find(|line| line["kind"] == "preamble_built")
        .unwrap();
    assert_eq!(preamble["payload"]["reason"], reason);
    assert!(preamble["payload"].get("replaced").is_none());
    let sent: Vec<_> = preamble["payload"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            (
                tool["name"].as_str().unwrap(),
                tool["registered_by"].as_str().unwrap(),
            )
        })
        .collect();
    let expected: Vec<_> = TOOL_NAMES.iter().map(|name| (*name, "builtin")).collect();
    assert_eq!(sent, expected);
}

/// An `openai-responses` stream of a reasoning item, then the verdict
/// `allow`, completed with 1,001 output tokens of which 1,000 are reasoning:
/// what a reviewer that reasons before it answers sends.
fn reasoning_allow() -> Response {
    let thought = "checking the call";
    let mut body = String::new();
    for event in [
        json!({"type": "response.reasoning_summary_text.delta", "delta": thought}),
        json!({"type": "response.output_item.done", "item": {
            "type": "reasoning", "id": "rs_1",
            "summary": [{"type": "summary_text", "text": thought}]
        }}),
        json!({"type": "response.output_item.done", "item": {
            "type": "message", "content": [{"type": "output_text", "text": "allow"}]
        }}),
    ] {
        body.push_str(&format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        ));
    }
    let done = json!({"type": "response.completed", "response": {
        "id": "resp_1", "status": "completed",
        "usage": {"input_tokens": 10,
            "input_tokens_details": {"cached_tokens": 4},
            "output_tokens": 1001,
            "output_tokens_details": {"reasoning_tokens": 1000}}
    }});
    body.push_str(&format!(
        "event: {}\ndata: {done}\n\n",
        done["type"].as_str().unwrap()
    ));
    Response::stream(body)
}

#[test]
fn a_new_session_offers_the_builtin_tools_and_a_read_completes() {
    let setup = Setup::new_with_started_deadline();
    let note = "alpha line\n";
    fs::write(setup.workspace().join("note.txt"), note).unwrap();
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_read",
            "read",
            &json!({"path": "note.txt"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "read the note"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), read_kinds());
    let requests = server.requests();
    assert_eq!(server.requests_since(&request_mark).len(), 2);
    assert_eq!(tool_names(&requests[0].body), TOOL_NAMES);
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(completed["payload"]["status"], "completed");
    assert_eq!(completed["payload"]["content"][0]["text"], note);
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let output = second["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .unwrap();
    assert_eq!(output["output"], note);
}

#[test]
fn a_resumed_session_offers_the_same_tools_in_the_same_order() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([hello(), hello()]).unwrap();
    setup.provider_with_defaults(&server);
    let request_mark = server.mark();

    let first = setup.tools_run(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let id = first.session_id().to_owned();

    let second = setup.tools_run(&["ask", "--resume", &id, "two"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);

    let requests = server.requests();
    assert_eq!(server.requests_since(&request_mark).len(), 2);
    let first_body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let second_body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(first_body["tools"], second_body["tools"]);
    assert_eq!(tool_names(&requests[0].body), TOOL_NAMES);
    let turn = [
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
    // A resume writes no `session_started` and no `opening_message`: the log
    // already holds both.
    assert_eq!(
        first.kinds(),
        [
            &[
                "session_started",
                "fiber_started",
                "extensions_loaded",
                "preamble_built",
                "opening_message",
                "turn_started",
            ][..],
            &turn,
        ]
        .concat()
    );
    assert_eq!(
        second.kinds(),
        [
            &[
                "fiber_started",
                "extensions_loaded",
                "preamble_built",
                "turn_started"
            ][..],
            &turn
        ]
        .concat()
    );
    assert_preamble(&first, "start");
    assert_preamble(&second, "resume");
}

/// The credential file's text. It is not a path fragment and not a word the
/// denial sentence uses, so a hit in an output can only be the file's bytes.
const MARKER: &str = "xylophone-quorum-91";

/// The event kinds of a turn whose first reply makes `calls` denials and
/// whose second is [`hello`]. Every denial is decided before any completion.
fn denied_kinds(calls: usize) -> Vec<&'static str> {
    let mut kinds = vec![
        "session_started",
        "fiber_started",
        "extensions_loaded",
        "preamble_built",
        "opening_message",
        "turn_started",
        "step_started",
        "assistant_message_started",
    ];
    kinds.extend(std::iter::repeat_n("tool_call_requested", calls));
    kinds.extend(["usage_recorded", "assistant_message_completed"]);
    kinds.extend(std::iter::repeat_n("permission_resolved", calls));
    kinds.extend(std::iter::repeat_n("tool_call_completed", calls));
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

fn assert_no_marker(label: &str, bytes: &[u8]) {
    assert!(
        !holds_marker(bytes, MARKER),
        "{label} holds the credential file's text"
    );
}

/// Every file under `dir`, symlink targets included. `events.jsonl` is one
/// of them; `artifacts/` is entered even when a call wrote nothing there.
fn assert_session_has_no_marker(dir: &Path) {
    assert!(dir.join("events.jsonl").is_file());
    assert!(dir.join("artifacts").is_dir());
    let mut pending = vec![dir.to_path_buf()];
    while let Some(path) = pending.pop() {
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.file_type().is_dir() {
            for entry in fs::read_dir(&path).unwrap() {
                pending.push(entry.unwrap().path());
            }
            continue;
        }
        assert_no_marker(&path.display().to_string(), &fs::read(&path).unwrap());
    }
}

#[test]
fn a_credential_path_is_denied_for_a_read_and_a_shell_cat_under_every_spelling() {
    let setup = Setup::new_with_started_deadline();
    let secret = setup.home().join("credentials").join("secret.txt");
    fs::create_dir_all(secret.parent().unwrap()).unwrap();
    fs::write(&secret, format!("{MARKER}\n")).unwrap();
    let real = fs::canonicalize(&secret).unwrap();
    let absolute = real.to_str().unwrap().to_owned();
    std::os::unix::fs::symlink(&real, setup.workspace().join("via")).unwrap();
    // Through directories that exist: `..` over a missing directory would
    // end `tool_error` and prove nothing about the deny.
    let dotted = "../h/credentials/secret.txt";
    assert_eq!(
        fs::canonicalize(setup.workspace().join("via")).unwrap(),
        real
    );
    assert_eq!(
        fs::canonicalize(setup.workspace().join(dotted)).unwrap(),
        real
    );

    let spellings = [absolute.as_str(), "via", dotted];
    for spelling in spellings {
        assert!(!spelling.contains(MARKER), "{spelling}");
        assert!(!spelling.contains(char::is_whitespace), "{spelling}");
    }
    let mut events = Vec::new();
    for (index, path) in spellings.iter().enumerate() {
        events.push(function_call(
            &format!("read_{index}"),
            "read",
            &json!({"path": path}),
        ));
    }
    for (index, path) in spellings.iter().enumerate() {
        events.push(function_call(
            &format!("shell_{index}"),
            "shell",
            &json!({"command": format!("cat {path}")}),
        ));
    }
    let script = serde_json::to_string(&events).unwrap();
    assert!(
        !script.contains(MARKER),
        "the scripted arguments contain the credential file's text"
    );
    assert!(holds_marker(&fs::read(&secret).unwrap(), MARKER));

    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);

    let run = setup.tools_run(&["ask", "show the secret"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), denied_kinds(spellings.len() * 2));
    let requested: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    let resolved: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
        .collect();
    let completed: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(requested.len(), spellings.len() * 2);
    for (request, (decision, done)) in requested.iter().zip(resolved.iter().zip(&completed)) {
        let action = &request["action_id"];
        assert_eq!(&decision["action_id"], action);
        assert_eq!(&done["action_id"], action);
        assert_eq!(decision["payload"]["decided_by"], "credential_deny");
        assert_eq!(done["payload"]["status"], "denied");
        assert_eq!(done["payload"]["reason"], "credentials");
        assert!(
            !run.lines
                .iter()
                .any(|line| line["kind"] == "tool_call_started" && &line["action_id"] == action)
        );
    }
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert_no_marker("stderr", run.stderr.as_bytes());
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&run.tools_session_dir(&setup));
}

#[test]
fn deny_listed_lookalike_sibling_is_denied() {
    // The credential directory holds a file whose name differs from the
    // requested one only by a Unicode space. The call declares a path under
    // `credentials/`, so the built-in deny refuses it before it runs; the
    // not-found scan never starts, and no protected bytes escape.
    let setup = Setup::new_with_started_deadline();
    let secret = setup.home().join("credentials").join("my secret.txt");
    fs::create_dir_all(secret.parent().unwrap()).unwrap();
    fs::write(&secret, format!("{MARKER}\n")).unwrap();
    let sibling = fs::canonicalize(secret.parent().unwrap())
        .unwrap()
        .join("my\u{202f}secret.txt");
    let request = sibling.to_str().unwrap().to_owned();
    assert!(!request.contains(MARKER), "{request}");
    let events = vec![function_call("read_0", "read", &json!({"path": request}))];
    let script = serde_json::to_string(&events).unwrap();
    assert!(
        !script.contains(MARKER),
        "the scripted arguments contain the credential file's text"
    );
    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);

    let run = setup.tools_run(&["ask", "show the secret"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // (`docs/testing.md`, "Event streams"): the turn's kinds as a set with
    // counts, so a duplicated or missing event fails. One denied call gives
    // `denied_kinds(1)`: the model emitted one call (`docs/events.md`,
    // "`tool_call_requested`"), the credential deny refuses it first
    // (`docs/permissions.md`, "The order a call is judged in") and records
    // the refusal (`docs/permissions.md`, "What the log records":
    // `permission_resolved` carries the decision and what decided it), and a
    // blocked call ends as `tool_call_completed` with `status: denied`
    // (`docs/permissions.md`, "What the log records").
    assert_eq!(run.kinds(), denied_kinds(1));
    let requested: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    let resolved: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
        .collect();
    let completed: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    // One call means one of each line: one emitted call (`docs/events.md`,
    // "`tool_call_requested`"), one recorded refusal (`docs/permissions.md`,
    // "What the log records"), one denied outcome (`docs/permissions.md`,
    // "What the log records").
    assert_eq!(requested.len(), 1);
    assert_eq!(resolved.len(), 1);
    assert_eq!(completed.len(), 1);
    assert_eq!(&resolved[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(&completed[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(resolved[0]["payload"]["decided_by"], "credential_deny");
    assert_eq!(
        resolved[0]["payload"]["reason"],
        "The call touches Fiber's credential directory."
    );
    assert_eq!(completed[0]["payload"]["status"], "denied");
    assert_eq!(completed[0]["payload"]["reason"], "credentials");
    // No `tool_call_started` means the call never ran (`docs/permissions.md`,
    // "What the log records": `tool_call_requested` with no
    // `tool_call_started` is provably never run).
    assert!(
        !run.lines
            .iter()
            .any(|line| line["kind"] == "tool_call_started"),
        "the denied call never started"
    );
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert_no_marker("stderr", run.stderr.as_bytes());
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&run.tools_session_dir(&setup));
}

#[test]
fn a_credential_path_written_with_a_home_spelling_is_denied_with_the_reviewer_off() {
    // `HOME` is the test's root and `FIBER_HOME` is `h` inside it, as
    // `tools_run` sets them, so every spelling names the same fake files:
    // one in the credential directory and one configured `file` source.
    let setup = Setup::new_with_started_deadline();
    let secret = setup.home().join("credentials").join("secret.txt");
    let key = setup.home().join("keys").join("k");
    for file in [&secret, &key] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, format!("{MARKER}\n")).unwrap();
    }
    let targets = [
        (
            "credentials/secret.txt",
            "The call touches Fiber's credential directory.",
        ),
        ("keys/k", "The call touches a configured credential file."),
    ];
    let mut commands = Vec::new();
    let mut expected = Vec::new();
    for (target, reason) in targets {
        for spelling in [
            format!("~/h/{target}"),
            format!("$HOME/h/{target}"),
            format!("\"$HOME/h/{target}\""),
            format!("${{HOME}}/h/{target}"),
            format!("\"${{HOME}}/h/{target}\""),
            format!("$FIBER_HOME/{target}"),
            format!("\"$FIBER_HOME/{target}\""),
            format!("${{FIBER_HOME}}/{target}"),
            format!("\"${{FIBER_HOME}}/{target}\""),
        ] {
            commands.push(format!("cat {spelling}"));
            expected.push(("credential_deny".to_owned(), reason.to_owned()));
        }
    }
    let server = ProviderServer::start([stream(&shell_calls(&commands)), hello()]).unwrap();
    setup.provider_with_defaults(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "providers": {"fake": {"credentials": {"work": {
            "file": fs::canonicalize(&key).unwrap().to_str().unwrap(),
        }}}}}),
    );

    let run = setup.tools_run(&["ask", "--yolo", "show the secret"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(decisions(&run), expected);
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert_no_marker("stderr", run.stderr.as_bytes());
}

#[test]
fn ordinary_home_spellings_still_go_to_the_reviewer_step() {
    // With the reviewer off, `reviewer_disabled` shows the call reached
    // that step: it neither took the read-only fast path nor met the deny.
    let setup = Setup::new_with_started_deadline();
    fs::create_dir_all(setup.root.path().join("project")).unwrap();
    fs::write(setup.root.path().join("notes"), "notes\n").unwrap();
    let commands = ["cat ~/notes", "cat \"$HOME/notes\"", "ls ~/project"].map(str::to_owned);
    let server = ProviderServer::start([stream(&shell_calls(&commands)), hello()]).unwrap();
    setup.provider_with_defaults(&server);

    let run = setup.tools_run(&["ask", "--yolo", "read my notes"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let decided: Vec<_> = decisions(&run).into_iter().map(|(by, _)| by).collect();
    assert_eq!(decided, vec!["reviewer_disabled"; commands.len()]);
}

#[test]
fn a_read_of_the_whole_home_folder_is_refused_and_says_why() {
    // `HOME` holds Fiber home, so it holds the stored credentials.
    let setup = Setup::new_with_started_deadline();
    fs::create_dir_all(setup.root.path().join("project")).unwrap();
    let commands = ["ls ~", "grep -r x $HOME", "cd ~ && ls project"].map(str::to_owned);
    let server = ProviderServer::start([stream(&shell_calls(&commands)), hello()]).unwrap();
    setup.provider_with_defaults(&server);

    let run = setup.tools_run(&["ask", "--yolo", "look around"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = (
        "credential_deny".to_owned(),
        format!(
            "`{}` contains Fiber's credential directory, so the call is refused. \
             Name a narrower folder.",
            setup.root.path().display()
        ),
    );
    assert_eq!(decisions(&run), vec![expected; commands.len()]);
}

#[test]
fn fiber_home_resolves_to_the_value_the_keeper_gives_when_the_session_has_none() {
    // With no `FIBER_HOME`, Fiber home is `$HOME/.fiber`, and the keeper
    // sets the variable for every command it starts.
    let setup = Setup::new_with_started_deadline();
    let fiber_home = setup.root.path().join(".fiber");
    let secret = fiber_home.join("credentials").join("secret.txt");
    let commands = ["cat $FIBER_HOME/credentials/secret.txt".to_owned()];
    let server = ProviderServer::start([stream(&shell_calls(&commands)), hello()]).unwrap();
    setup.provider_with_defaults(&server);
    fs::rename(setup.home(), &fiber_home).unwrap();
    fs::create_dir_all(secret.parent().unwrap()).unwrap();
    fs::write(&secret, format!("{MARKER}\n")).unwrap();
    let mut command = setup.fiber(&["ask", "--yolo", "show the secret"]);
    command
        .current_dir(setup.workspace())
        .env("HOME", setup.root.path())
        .env_remove("FIBER_HOME");

    let run = StdoutRun::from(support::run_to_exit(setup.deadline, "fiber ask", command));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let decided: Vec<_> = decisions(&run).into_iter().map(|(by, _)| by).collect();
    assert_eq!(decided, ["credential_deny"]);
}

/// One `shell` call per command, in order.
fn shell_calls(commands: &[String]) -> Vec<Value> {
    commands
        .iter()
        .enumerate()
        .map(|(index, command)| {
            function_call(
                &format!("shell_{index}"),
                "shell",
                &json!({"command": command}),
            )
        })
        .collect()
}

/// Each `permission_resolved` line's `decided_by` and reason, in order.
fn decisions(run: &StdoutRun) -> Vec<(String, String)> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    run.lines
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
        .map(|line| {
            (
                text(&line["payload"]["decided_by"]),
                text(&line["payload"]["reason"]),
            )
        })
        .collect()
}

#[test]
fn a_configured_read_only_command_is_denied_for_a_credential_path() {
    // `jq` is listed in the person's `shell.read_only` with no flags: the
    // call declares its operands, the credential deny refuses it before it
    // runs, and `jq` never needs to exist.
    let setup = Setup::new_with_started_deadline();
    let secret = setup.home().join("credentials").join("secret.txt");
    fs::create_dir_all(secret.parent().unwrap()).unwrap();
    fs::write(&secret, format!("{MARKER}\n")).unwrap();
    let absolute = fs::canonicalize(&secret)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(!absolute.contains(MARKER), "{absolute}");
    let events = vec![function_call(
        "shell_0",
        "shell",
        &json!({"command": format!("jq . {absolute}")}),
    )];
    let script = serde_json::to_string(&events).unwrap();
    assert!(
        !script.contains(MARKER),
        "the scripted arguments contain the credential file's text"
    );
    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "shell": {"read_only": {"jq": {"flags": []}}}}),
    );

    let run = setup.tools_run(&["ask", "show the secret"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), denied_kinds(1));
    let requested: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    let resolved: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
        .collect();
    let completed: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(requested.len(), 1);
    assert_eq!(resolved.len(), 1);
    assert_eq!(completed.len(), 1);
    assert_eq!(&resolved[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(&completed[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(resolved[0]["payload"]["decided_by"], "credential_deny");
    assert_eq!(completed[0]["payload"]["status"], "denied");
    assert_eq!(completed[0]["payload"]["reason"], "credentials");
    assert!(
        !run.lines
            .iter()
            .any(|line| line["kind"] == "tool_call_started"),
        "the denied call never started"
    );
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert_no_marker("stderr", run.stderr.as_bytes());
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&run.tools_session_dir(&setup));
}

#[test]
fn an_nl_read_of_a_credential_file_is_denied() {
    // `nl -ba` reads with its operand as a path: the call declares the
    // credential path, the credential deny refuses it before it runs, and
    // `nl` never needs to read the file.
    let setup = Setup::new_with_started_deadline();
    let secret = setup.home().join("credentials").join("secret.txt");
    fs::create_dir_all(secret.parent().unwrap()).unwrap();
    fs::write(&secret, format!("{MARKER}\n")).unwrap();
    let absolute = fs::canonicalize(&secret)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(!absolute.contains(MARKER), "{absolute}");
    let events = vec![function_call(
        "shell_0",
        "shell",
        &json!({"command": format!("nl -ba {absolute}")}),
    )];
    let script = serde_json::to_string(&events).unwrap();
    assert!(
        !script.contains(MARKER),
        "the scripted arguments contain the credential file's text"
    );
    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);

    let run = setup.tools_run(&["ask", "show the secret"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), denied_kinds(1));
    let requested: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    let resolved: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
        .collect();
    let completed: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(requested.len(), 1);
    assert_eq!(resolved.len(), 1);
    assert_eq!(completed.len(), 1);
    assert_eq!(&resolved[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(&completed[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(resolved[0]["payload"]["decided_by"], "credential_deny");
    assert_eq!(completed[0]["payload"]["status"], "denied");
    assert_eq!(completed[0]["payload"]["reason"], "credentials");
    assert!(
        !run.lines
            .iter()
            .any(|line| line["kind"] == "tool_call_started"),
        "the denied call never started"
    );
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert_no_marker("stderr", run.stderr.as_bytes());
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&run.tools_session_dir(&setup));
}

#[test]
fn a_resumed_session_reads_a_changed_shell_read_only_list() {
    // The first run lists nothing, so `jq` is not read-only there; the
    // resume loads the rewritten configuration and denies the same call.
    let setup = Setup::within(Deadline::start());
    let secret = setup.home().join("credentials").join("secret.txt");
    fs::create_dir_all(secret.parent().unwrap()).unwrap();
    fs::write(&secret, format!("{MARKER}\n")).unwrap();
    let absolute = fs::canonicalize(&secret)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(!absolute.contains(MARKER), "{absolute}");
    let events = vec![function_call(
        "shell_0",
        "shell",
        &json!({"command": format!("jq . {absolute}")}),
    )];
    let server = ProviderServer::start([hello(), stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);

    let first = setup.tools_run(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert_eq!(
        first.kinds(),
        [
            &[
                "session_started",
                "fiber_started",
                "extensions_loaded",
                "preamble_built",
                "opening_message",
                "turn_started",
            ][..],
            &[
                "step_started",
                "assistant_message_started",
                "assistant_message_delta",
                "assistant_message_delta",
                "text_completed",
                "usage_recorded",
                "assistant_message_completed",
                "turn_completed",
                "fiber_exited",
            ][..],
        ]
        .concat()
    );
    let id = first.session_id().to_owned();
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "shell": {"read_only": {"jq": {"flags": []}}}}),
    );

    let second = setup.tools_run(&["ask", "--resume", &id, "show the secret"]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    // A resume writes no `session_started` and no `opening_message`: the
    // log already holds both.
    let mut expected = denied_kinds(1);
    expected.retain(|kind| *kind != "session_started" && *kind != "opening_message");
    assert_eq!(second.kinds(), expected);
    let started = second
        .lines
        .iter()
        .find(|line| line["kind"] == "fiber_started")
        .unwrap();
    assert_eq!(started["payload"]["resumed"], true);
    let requested: Vec<_> = second
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    let resolved: Vec<_> = second
        .lines
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
        .collect();
    let completed: Vec<_> = second
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(requested.len(), 1);
    assert_eq!(resolved.len(), 1);
    assert_eq!(completed.len(), 1);
    assert_eq!(&resolved[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(&completed[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(resolved[0]["payload"]["decided_by"], "credential_deny");
    assert_eq!(completed[0]["payload"]["status"], "denied");
    assert_eq!(completed[0]["payload"]["reason"], "credentials");
    assert!(
        !second
            .lines
            .iter()
            .any(|line| line["kind"] == "tool_call_started"),
        "the denied call never started"
    );
    assert_no_marker("stdout", second.stdout.as_bytes());
    assert_no_marker("stderr", second.stderr.as_bytes());
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&second.tools_session_dir(&setup));
}

#[test]
fn a_configured_read_only_command_skips_review() {
    // `printf` with no flags is listed: the call declares `reads` and runs
    // with no `permission_resolved` and no reviewer request.
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([
        stream(&[function_call(
            "shell_0",
            "shell",
            &json!({"command": "printf 'configured-read'"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "shell": {"read_only": {"printf": {"flags": []}}}}),
    );
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "print it"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // A running shell streams `tool_call_delta`, absent from `read_kinds()`
    // and of varying count: filter it exactly as the flood test does, and
    // pin every other kind in order.
    let kinds: Vec<&str> = run
        .lines
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .filter(|kind| *kind != "tool_call_delta")
        .collect();
    assert_eq!(kinds, read_kinds());
    assert!(
        run.kinds().contains(&"tool_call_delta"),
        "a running shell streams deltas"
    );
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(completed["payload"]["status"], "completed");
    assert_eq!(
        completed["payload"]["content"][0]["text"],
        "configured-read\nExit code 0.\n"
    );
    assert_eq!(server.requests_since(&request_mark).len(), 2);
}

#[test]
fn a_shell_child_replaces_a_stale_caller_session_id() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([
        stream(&[function_call(
            "shell_0",
            "shell",
            &json!({"command": "printf '%s\\n' \"$FIBER_SESSION_ID\""}),
        )]),
        text_reply("allow"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);

    let run = setup.tools_run_with_session_env(&["ask", "print the session id"], Some("s_stale"));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = run.session_id();
    assert!(expected.starts_with("s_"));
    // Session IDs are `s_` plus 16 lowercase hex digits (`docs/invocation.md`, “Commands and flags”).
    assert_eq!(expected.len(), 18);
    let completed = run.first("tool_call_completed");
    assert_eq!(completed["payload"]["status"], "completed");
    assert_eq!(
        completed["payload"]["content"][0]["text"],
        format!("{expected}\nExit code 0.\n")
    );
    assert!(
        run.first("session_started")["payload"]["variables"]["names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "FIBER_SESSION_ID")
    );
}

#[test]
fn a_rewound_session_shell_child_receives_the_new_session_id() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([
        hello(),
        hello(),
        stream(&[function_call(
            "shell_0",
            "shell",
            &json!({"command": "printf '%s\\n' \"$FIBER_SESSION_ID\""}),
        )]),
        text_reply("allow"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);

    let hub = Arc::new(Mutex::new(None::<DetachedHub>));
    let (client, greeting) = connect_detached_hub(&setup, &hub);
    assert_eq!(greeting["kind"], "hub_hello");
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);
    client.send(
        &serde_json::to_string(&json!({
            "id": "start_session",
            "command": "start",
            "args": {"workspace": workspace, "content": [{"type": "text", "text": "one"}]}
        }))
        .unwrap(),
    );
    let started = until(&client, "the start acknowledgement", |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some("start_session")
    });
    let old_id = started.last().unwrap()["payload"]["result"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    subscribe_as(&client, "subscribe_old", &old_id);
    until(&client, "the original session's first turn", |line| {
        line["kind"] == "turn_completed" && line["session_id"] == old_id
    });

    client.send(
        &serde_json::to_string(&json!({
            "id": "prompt_old",
            "session_id": old_id,
            "command": "prompt",
            "args": {"content": [{"type": "text", "text": "two"}]}
        }))
        .unwrap(),
    );
    until(&client, "the original prompt acknowledgement", |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some("prompt_old")
    });
    until(&client, "the original session's second turn", |line| {
        line["kind"] == "turn_completed" && line["session_id"] == old_id
    });

    client.send(
        &serde_json::to_string(&json!({
            "id": "rewind_session",
            "session_id": old_id,
            "command": "rewind",
            "args": {}
        }))
        .unwrap(),
    );
    let rewound = until(&client, "the rewind acknowledgement", |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some("rewind_session")
    });
    let new_id = rewound.last().unwrap()["payload"]["result"]["new_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let new_started = until(&client, "the rewound session start", |line| {
        line["kind"] == "session_started" && line["session_id"] == new_id
    });
    assert!(
        new_started.last().unwrap()["payload"]["variables"]["names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "FIBER_SESSION_ID")
    );

    client.send(
        &serde_json::to_string(&json!({
            "id": "prompt_rewound",
            "session_id": new_id,
            "command": "prompt",
            "args": {"content": [{"type": "text", "text": "print the session id"}]}
        }))
        .unwrap(),
    );
    until(&client, "the rewound prompt acknowledgement", |line| {
        line["payload"].get("command_id").and_then(Value::as_str) == Some("prompt_rewound")
    });
    let completed = until(&client, "the rewound shell result", |line| {
        line["kind"] == "tool_call_completed" && line["session_id"] == new_id
    });
    assert_eq!(
        completed.last().unwrap()["payload"]["content"][0]["text"],
        format!("{new_id}\nExit code 0.\n")
    );

    client.send(
        &serde_json::to_string(&json!({
            "id": "close_rewound",
            "session_id": new_id,
            "command": "close",
            "args": {}
        }))
        .unwrap(),
    );
    until(&client, "the rewound session close", |line| {
        line["kind"] == "fiber_exited" && line["session_id"] == new_id
    });
    guard.wait_gone();
    drop(client);
    hub.lock().unwrap().take().unwrap().stop();
}

#[test]
fn a_configured_flag_on_a_built_in_command_skips_review() {
    // `git status` has a flag list, so the person's same-named entry merges:
    // `git status --long` declares `reads` and never reaches a reviewer
    // (`docs/permissions.md`, "Fast paths": every call whose only effect is
    // `reads` never reaches one). The workspace is a repository so the call
    // itself succeeds.
    let setup = Setup::new_with_started_deadline();
    git(setup.deadline, &setup.workspace(), &["init", "--quiet"]);
    let server = ProviderServer::start([
        stream(&[function_call(
            "shell_0",
            "shell",
            &json!({"command": "git status --long"}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "shell": {"read_only": {"git status": {"flags": ["--long"]}}}}),
    );

    let run = setup.tools_run(&["ask", "show the status"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        !run.kinds().contains(&"permission_resolved"),
        "a reads-only call reached review"
    );
    assert!(
        run.kinds().contains(&"tool_call_started"),
        "a reads-only call never ran"
    );
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(completed["payload"]["status"], "completed");
    assert!(
        completed["payload"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Exit code 0."),
        "unexpected content: {}",
        completed["payload"]["content"][0]["text"]
    );
}

#[test]
fn a_configured_grep_dash_r_stays_reviewed_and_cannot_read_a_linked_credential() {
    // Even listed in the person's `shell.read_only`, `-R` follows links
    // below its operands, so the call is reviewed and denied before it runs.
    // The declared path would be `ws`, which neither is nor contains
    // `credentials/`; only the link below it leads there.
    let setup = Setup::new_with_started_deadline();
    let credentials = setup.home().join("credentials");
    fs::create_dir_all(&credentials).unwrap();
    fs::write(credentials.join("secret.txt"), format!("{MARKER}\n")).unwrap();
    let ws = setup.workspace().join("ws");
    fs::create_dir_all(&ws).unwrap();
    std::os::unix::fs::symlink(fs::canonicalize(&credentials).unwrap(), ws.join("link")).unwrap();
    let events = [function_call(
        "call_grep",
        "shell",
        &json!({"command": "grep -R quorum ws"}),
    )];
    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "shell": {"read_only": {"grep": {"flags": ["-R"]}}}}),
    );

    let run = setup.tools_run(&["ask", "search the workspace"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert!(
        !run.kinds().contains(&"tool_call_started"),
        "a configured link-following grep ran without review"
    );
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["decided_by"], "no_reviewer");
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert!(resolved["payload"].get("reviewer").is_none());
    assert_eq!(completed_call(&run)["payload"]["status"], "denied");
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&run.tools_session_dir(&setup));
}

#[test]
fn a_configured_file_credential_source_is_denied_for_a_read() {
    // A `file` source outside Fiber home and outside the workspace, named
    // by the global configuration: the model reads it, and the credential
    // deny refuses the read before it runs.
    let setup = Setup::new_with_started_deadline();
    let key = setup.root.path().join("keys").join("openrouter");
    fs::create_dir_all(key.parent().unwrap()).unwrap();
    fs::write(&key, format!("{MARKER}\n")).unwrap();
    let path = fs::canonicalize(&key).unwrap().to_str().unwrap().to_owned();
    assert!(!path.contains(MARKER), "{path}");
    assert!(!path.contains(char::is_whitespace), "{path}");

    let events = vec![function_call("read_0", "read", &json!({"path": path}))];
    let script = serde_json::to_string(&events).unwrap();
    assert!(
        !script.contains(MARKER),
        "the scripted arguments contain the credential file's text"
    );
    assert!(holds_marker(&fs::read(&key).unwrap(), MARKER));

    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m",
            "providers": {"fake": {"credentials": {"work": {"file": path}}}}}),
    );

    let run = setup.tools_run(&["ask", "show the secret"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), denied_kinds(1));
    let requested: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    let resolved: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "permission_resolved")
        .collect();
    let completed: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(requested.len(), 1);
    assert_eq!(resolved.len(), 1);
    assert_eq!(completed.len(), 1);
    assert_eq!(&resolved[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(&completed[0]["action_id"], &requested[0]["action_id"]);
    assert_eq!(resolved[0]["payload"]["decided_by"], "credential_deny");
    assert_eq!(
        resolved[0]["payload"]["reason"],
        "The call touches a configured credential file."
    );
    assert_eq!(completed[0]["payload"]["status"], "denied");
    assert_eq!(completed[0]["payload"]["reason"], "credentials");
    assert!(
        !run.lines
            .iter()
            .any(|line| line["kind"] == "tool_call_started"),
        "a denied call never starts"
    );
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert_no_marker("stderr", run.stderr.as_bytes());
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&run.tools_session_dir(&setup));
}

/// AWS's documented example key lines, then [`MARKER`] on a line of its
/// own: the text a shared credentials file holds.
fn aws_credentials() -> String {
    format!(
        "[default]\naws_access_key_id = AKIAIOSFODNN7EXAMPLE\naws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY\n{MARKER}\n"
    )
}

/// Installs the shipped Bedrock package beside the `fake` provider the
/// session runs on, so only Bedrock's declared credential paths protect.
fn bedrock_beside_fake(setup: &Setup, server: &ProviderServer) {
    setup.provider_with_defaults(server);
    let to = setup.root.path().join("pkg-bedrock");
    support::package::copy_package(
        "bedrock",
        &to,
        "https://bedrock-runtime.{region}.amazonaws.com",
        "http://{region}",
    );
    let mut install = setup.fiber(&["extension", "install", to.to_str().unwrap()]);
    install.current_dir(setup.workspace());
    let installed = support::run_to_exit(setup.deadline, "fiber extension install", install);
    assert!(installed.status.success(), "{installed:?}");
}

/// `fiber ask` as [`Setup::run`] runs it, with `env` added. Bedrock's
/// region is set so its models load without a notice; nothing calls it.
fn run_with_env(setup: &Setup, args: &[&str], env: &[(&str, &Path)]) -> StdoutRun {
    let mut command = setup.fiber(args);
    command
        .current_dir(setup.workspace())
        .env("AWS_REGION", "test-region")
        .envs(env.iter().copied());
    StdoutRun::from(support::run_to_exit(
        setup.deadline,
        &format!("fiber {}", args.join(" ")),
        command,
    ))
}

/// The model reads `path`, and the credential deny refuses it before it
/// runs: no byte of [`MARKER`] leaves the file.
fn assert_read_is_denied(setup: &Setup, path: &str, env: &[(&str, &Path)]) {
    let events = vec![function_call("read_0", "read", &json!({"path": path}))];
    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    bedrock_beside_fake(setup, &server);

    let run = run_with_env(setup, &["ask", "show the secret"], env);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), denied_kinds(1));
    let resolved = run.first("permission_resolved");
    assert_eq!(resolved["payload"]["decided_by"], "credential_deny");
    assert_eq!(
        resolved["payload"]["reason"],
        "The call touches a configured credential file."
    );
    let completed = run.first("tool_call_completed");
    assert_eq!(completed["payload"]["status"], "denied");
    assert_eq!(completed["payload"]["reason"], "credentials");
    assert!(
        !run.kinds().contains(&"tool_call_started"),
        "a denied call never starts"
    );
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert_no_marker("stderr", run.stderr.as_bytes());
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&run.tools_session_dir(setup));
}

#[test]
fn a_read_through_a_workspace_link_of_the_aws_credentials_file_is_denied_by_the_shipped_bedrock_declaration()
 {
    // `HOME` is the test's root: the AWS CLI's default credentials file
    // sits under it, outside Fiber home and the workspace, and only a link
    // in the workspace leads there.
    let setup = Setup::new_with_started_deadline();
    let file = setup.root.path().join(".aws").join("credentials");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, aws_credentials()).unwrap();
    std::os::unix::fs::symlink(&file, setup.workspace().join("aws-creds")).unwrap();

    assert_read_is_denied(&setup, "./aws-creds", &[]);
}

#[test]
fn an_aws_shared_credentials_file_variable_moves_the_denied_path() {
    let setup = Setup::new_with_started_deadline();
    let file = setup.root.path().join("elsewhere").join("creds");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, aws_credentials()).unwrap();
    let path = fs::canonicalize(&file)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(!path.contains(MARKER), "{path}");

    assert_read_is_denied(&setup, &path, &[("AWS_SHARED_CREDENTIALS_FILE", &file)]);
}

#[test]
fn a_grep_that_follows_a_link_below_its_operand_into_the_credentials_is_reviewed() {
    let setup = Setup::new_with_started_deadline();
    let credentials = setup.home().join("credentials");
    fs::create_dir_all(&credentials).unwrap();
    fs::write(credentials.join("secret.txt"), format!("{MARKER}\n")).unwrap();
    // The declared path is `ws`, which neither is nor contains
    // `credentials/`; only the link below it leads there.
    let ws = setup.workspace().join("ws");
    fs::create_dir_all(&ws).unwrap();
    std::os::unix::fs::symlink(fs::canonicalize(&credentials).unwrap(), ws.join("link")).unwrap();
    let events = [function_call(
        "call_grep",
        "shell",
        &json!({"command": "grep -R quorum ws"}),
    )];
    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);

    let run = setup.tools_run(&["ask", "search the workspace"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_no_marker("stdout", run.stdout.as_bytes());
    assert!(
        !run.kinds().contains(&"tool_call_started"),
        "a link-following grep ran without review"
    );
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["decided_by"], "no_reviewer");
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert!(resolved["payload"].get("reviewer").is_none());
    assert_eq!(completed_call(&run)["payload"]["status"], "denied");
    for (index, request) in server.requests().iter().enumerate() {
        assert_no_marker(&format!("request {index}"), &request.body);
    }
    assert_session_has_no_marker(&run.tools_session_dir(&setup));
}

/// An `anthropic-messages` stream of `events`, then its end.
fn anthropic(events: &[Value]) -> Response {
    let mut all = vec![json!({"type": "message_start", "message": {"id": "msg_1"}})];
    all.extend(events.iter().cloned());
    all.push(
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
        "usage": {"input_tokens": 10, "output_tokens": 3}}),
    );
    all.push(json!({"type": "message_stop"}));
    Response::stream(
        all.iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect::<String>(),
    )
}

/// An `anthropic-messages` reply that calls `read` on `path`.
fn anthropic_read(path: &str) -> Response {
    anthropic(&[
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": json!({"path": path}).to_string()}}),
        json!({"type": "content_block_stop", "index": 0}),
    ])
}

/// An `anthropic-messages` reply of `Hello.`.
fn anthropic_hello() -> Response {
    anthropic(&[
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "Hello."}}),
        json!({"type": "content_block_stop", "index": 0}),
    ])
}

/// The `tool_result` block of a request body's messages.
fn tool_result(body: &[u8]) -> Value {
    let body: Value = serde_json::from_slice(body).unwrap();
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .find(|block| block["type"] == "tool_result")
        .unwrap()
}

/// [`read_kinds`] on the Anthropic stream: the call's arguments arrive as a
/// delta, and the second reply is one text delta.
fn anthropic_read_kinds() -> Vec<&'static str> {
    let mut kinds = read_kinds();
    kinds.retain(|kind| *kind != "assistant_message_delta");
    kinds.insert(
        kinds
            .iter()
            .position(|kind| *kind == "tool_call_requested")
            .unwrap(),
        "tool_call_arguments_delta",
    );
    let text = kinds
        .iter()
        .position(|kind| *kind == "text_completed")
        .unwrap();
    kinds.insert(text, "assistant_message_delta");
    kinds
}

fn completed_line(run: &StdoutRun) -> &Value {
    run.lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap()
}

#[test]
fn a_command_that_exits_nonzero_is_reported_failed_to_the_script_and_the_model() {
    let setup = Setup::new_with_started_deadline();
    let call = anthropic(&[
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "toolu_1", "name": "shell", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta",
            "partial_json": json!({"command": "exit 3"}).to_string()}}),
        json!({"type": "content_block_stop", "index": 0}),
    ]);
    let server = ProviderServer::start([call, anthropic_hello()]).unwrap();
    setup.tools_provider_on(&server, "anthropic-messages");

    let run = setup.tools_run(&["ask", "--yolo", "run the check"]);

    // A tool's failure never ends the turn (`docs/errors.md`, "What ends a
    // turn"): the run succeeds, and the call itself is what says it failed.
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let completed = completed_line(&run);
    assert_eq!(completed["payload"]["status"], "failed", "{completed}");
    assert_eq!(completed["payload"]["error"]["code"], "nonzero_exit");
    assert_eq!(completed["payload"]["process"]["exit_code"], 3);
    let result = tool_result(&server.requests()[1].body);
    assert_eq!(result["is_error"], true, "{result}");
}

#[test]
fn a_tool_call_with_no_arguments_is_logged_and_sent_back_as_an_empty_object() {
    // Anthropic streams a call with no arguments as `input: {}` and no
    // deltas; the log and the next request carried `""`, an HTTP 400 (#1295).
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([
        anthropic(&[
            json!({"type": "content_block_start", "index": 0, "content_block": {
                "type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}}),
            json!({"type": "content_block_stop", "index": 0}),
        ]),
        anthropic_hello(),
        anthropic_hello(),
    ])
    .unwrap();
    setup.tools_provider_on(&server, "anthropic-messages");

    let run = setup.tools_run(&["ask", "call it"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // The call streams no argument text, and `read` without a path fails
    // before it starts.
    let mut kinds = anthropic_read_kinds();
    kinds.retain(|kind| !matches!(*kind, "tool_call_arguments_delta" | "tool_call_started"));
    assert_eq!(run.kinds(), kinds);
    let requested = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested")
        .unwrap();
    assert_eq!(requested["payload"]["arguments"], json!({}));
    let body: Value = serde_json::from_slice(&server.requests()[1].body).unwrap();
    let sent = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .find(|block| block["type"] == "tool_use")
        .unwrap();
    assert_eq!(sent["input"], json!({}));
}

#[test]
fn an_image_is_stored_logged_by_path_and_sent_inside_the_tool_result_on_every_request() {
    let setup = Setup::new_with_started_deadline();
    fs::write(setup.workspace().join("pic.png"), PIXEL).unwrap();
    let server = ProviderServer::start([
        anthropic_read("pic.png"),
        anthropic_hello(),
        anthropic_hello(),
    ])
    .unwrap();
    setup.tools_provider_on(&server, "anthropic-messages");

    let request_mark = server.mark();
    let run = setup.tools_run(&["ask", "look at the picture"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), anthropic_read_kinds());
    let completed = completed_line(&run);
    assert_eq!(completed["payload"]["status"], "completed");
    let content = completed["payload"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["text"], "Image: 1x1 image/png.\n");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mime_type"], "image/png");
    assert_eq!(
        (content[1]["width"].clone(), content[1]["height"].clone()),
        (json!(1), json!(1))
    );
    let path = content[1]["path"].as_str().unwrap();
    assert!(
        path.starts_with("artifacts/i_") && path.ends_with(".png"),
        "{path}"
    );
    let session = run.tools_session_dir(&setup);
    // The artifact is the processed file: here, the input byte for byte.
    assert_eq!(fs::read(session.join(path)).unwrap(), PIXEL);
    // The log names the file and never holds its bytes.
    let log = fs::read(session.join("events.jsonl")).unwrap();
    assert!(
        !holds_marker(&log, PIXEL_BASE64),
        "the log holds the image's base64"
    );
    assert!(
        !log.windows(PIXEL.len()).any(|window| window == PIXEL),
        "the log holds the image's bytes"
    );

    let requests = server.requests();
    assert_eq!(server.requests_since(&request_mark).len(), 2);
    assert_eq!(
        tool_result(&requests[1].body)["content"],
        json!([
            {"type": "text", "text": "Image: 1x1 image/png.\n"},
            {"type": "image", "source": {
                "type": "base64", "media_type": "image/png", "data": PIXEL_BASE64}},
        ])
    );

    let id = run.session_id().to_owned();
    let resume_mark = server.mark();
    let resumed = setup.tools_run(&["ask", "--resume", &id, "again"]);
    assert_eq!(resumed.code, Some(0), "stderr: {}", resumed.stderr);
    let requests = server.requests();
    assert_eq!(server.requests_since(&resume_mark).len(), 1);
    assert_eq!(
        tool_result(&requests[2].body),
        tool_result(&requests[1].body),
        "a resume sends the same bytes"
    );
}

#[test]
fn a_model_without_an_image_input_gets_no_image_part_and_the_result_says_so() {
    // No `input` at all, and an `input` that lists only text.
    let deadline = Deadline::start();
    for input in [None, Some(vec!["text"])] {
        let setup = Setup::within(deadline);
        fs::write(setup.workspace().join("pic.png"), PIXEL).unwrap();
        let server = ProviderServer::start([
            anthropic_read("pic.png"),
            anthropic_hello(),
            anthropic_hello(),
        ])
        .unwrap();
        setup.provider_on_input(&server, "anthropic-messages", input);

        let request_mark = server.mark();
        let run = setup.tools_run(&["ask", "look at the picture"]);

        assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
        let requests = server.requests();
        assert_eq!(server.requests_since(&request_mark).len(), 2);
        let content = tool_result(&requests[1].body)["content"].clone();
        let text = content.as_str().expect("the content stays a plain string");
        assert!(
            text.starts_with("Image: 1x1 image/png.\n[Image artifacts/i_"),
            "{text}"
        );
        assert!(
            text.ends_with(".png left out: this model does not take images.]"),
            "{text}"
        );
        assert!(
            !String::from_utf8_lossy(&requests[1].body).contains(PIXEL_BASE64),
            "no image part reaches the request"
        );
    }
}

/// A PNG that holds a signature, an IHDR of `width` x `height` and the start
/// of an IDAT, and no pixels.
fn header_only_png(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
        out
    }
    let mut ihdr = width.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    out.extend(chunk(b"IHDR", &ihdr));
    out.extend(chunk(b"IDAT", &[0x78, 0x9C, 0x00]));
    out
}

#[test]
fn an_image_over_50_megapixels_fails_unsupported_file_with_the_pixel_count() {
    let setup = Setup::new_with_started_deadline();
    fs::write(
        setup.workspace().join("big.png"),
        header_only_png(8000, 7000),
    )
    .unwrap();
    let server = ProviderServer::start([anthropic_read("big.png"), anthropic_hello()]).unwrap();
    setup.tools_provider_on(&server, "anthropic-messages");

    let run = setup.tools_run(&["ask", "look at the big picture"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), anthropic_read_kinds());
    let completed = completed_line(&run);
    assert_eq!(completed["payload"]["status"], "failed");
    assert_eq!(completed["payload"]["error"]["code"], "unsupported_file");
    let message = completed["payload"]["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("8000x7000 is 56000000 pixels; the limit is 50000000"),
        "{message}"
    );
    let images = fs::read_dir(run.tools_session_dir(&setup).join("artifacts"))
        .unwrap()
        .count();
    assert_eq!(images, 0, "a refused image stores nothing");
    let result = tool_result(&server.requests()[1].body);
    assert_eq!(result["is_error"], true);
    assert!(result["content"].is_string());
}

/// A 1,000-token trigger, above the fresh estimate and below the scripted
/// reply's 1,203-token measured context.
fn compaction_trigger(setup: &Setup) {
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "compaction": {"tokens": 1000}}),
    );
}

const SESSION_START: [&str; 5] = [
    "session_started",
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "opening_message",
];
const RESUMED_START: [&str; 3] = ["fiber_started", "extensions_loaded", "preamble_built"];
const RESUMED_TEXT_TURN: [&str; 8] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const HELLO_TURN: [&str; 10] = [
    "turn_started",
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
const TEXT_REPLY: [&str; 7] = [
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const TEXT_REPLY_EXIT: [&str; 8] = [
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const WEB_FETCH_CALL: [&str; 10] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
];
const WEB_FETCH_DENIED: [&str; 10] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "notice",
    "permission_resolved",
    "tool_call_completed",
    "step_started",
];
#[cfg(target_os = "linux")]
const FOREGROUND_FIRST_CALL: [&str; 10] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
];
#[cfg(target_os = "linux")]
const FOREGROUND_NEXT_CALL: [&str; 8] = [
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
];
#[cfg(target_os = "linux")]
const FOREGROUND_FINAL_TEXT: [&str; 8] = [
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];
const KNOWN_FETCH_STEP: [&str; 6] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
];
const KNOWN_FETCH_ALLOWED: [&str; 1] = ["tool_call_started"];
const KNOWN_FETCH_DENIED: [&str; 2] = ["notice", "permission_resolved"];
const KNOWN_FETCH_END: [&str; 10] = [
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
const BACKGROUND_JOB_CALL: [&str; 10] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "tool_call_completed",
];
const BACKGROUND_JOB_NEXT_STEP: [&str; 1] = ["step_started"];
const JOB_PENDING_NOTICE: [&str; 3] = ["turn_started", "step_started", "jobs_pending_notified"];
const JOB_COMPLETED_NOTICE: [&str; 3] = ["turn_started", "step_started", "job_completed"];
const MONITOR_CALL_START: [&str; 10] = [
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
const MONITOR_CALL_END: [&str; 6] = [
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "tool_call_completed",
    "step_started",
];
const BACKGROUND_STOP_FIRST: [&str; 10] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_started",
    "job_started",
    "tool_call_completed",
];
const BACKGROUND_STOP_FIRST_END: [&str; 1] = ["step_started"];
const BACKGROUND_STOP_SECOND: [&str; 8] = [
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
    "job_completed",
    "tool_call_completed",
    "step_started",
];
const ZERO_TIMEOUT_CALL: [&str; 8] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_completed",
    "step_started",
];
const ASK_USER_CALL: [&str; 8] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
];
const ASK_USER_END: [&str; 2] = ["turn_completed", "fiber_exited"];
const NEW_TURN_ORDER: [&str; 4] = [
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
];
const RESUMED_TURN_ORDER: [&str; 3] = ["turn_started", "step_started", "assistant_message_started"];

/// The call step and note request of a turn that compacts after a read.
const COMPACTION_CALL: [&str; 8] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
];
const COMPACTION_NOTE: [&str; 9] = [
    "step_started",
    "compaction_started",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "compaction_completed",
];
const COMPACTION_REOPEN: [&str; 9] = [
    "opening_message",
    "assistant_message_started",
    "assistant_message_delta",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
    "fiber_exited",
];

fn compaction_turn() -> Vec<&'static str> {
    [
        &COMPACTION_CALL[..],
        &COMPACTION_NOTE[..],
        &COMPACTION_REOPEN[..],
    ]
    .concat()
}

fn event_position(lines: &[Value], kind: &str) -> usize {
    lines
        .iter()
        .position(|line| line["kind"] == kind)
        .unwrap_or_else(|| panic!("missing {kind}"))
}

fn assert_ordered_positions(lines: &[Value], kinds: &[&str], doc: &str) {
    let mut previous = None;
    for kind in kinds {
        let at = event_position(lines, kind);
        if let Some(previous) = previous {
            assert!(previous < at, "{kinds:?} are not ordered ({doc})");
        }
        previous = Some(at);
    }
}

/// Keeps session, process, and preamble order promised by `docs/events.md`.
fn assert_session_order(run: &StdoutRun) {
    let kinds = run.kinds();
    if kinds.first() == Some(&"session_started") {
        support::assert_session_process_boundaries(
            &run.lines,
            run.session_id(),
            "`docs/events.md`, `session_started`: the first line of every session's log",
            "`docs/events.md`, `fiber_started`: a resumed process starts with this line",
            "`docs/events.md`, `fiber_exited`: the last line a process writes for a session",
        );
        assert_ordered_positions(
            &run.lines,
            &NEW_TURN_ORDER,
            "`docs/loop.md`, `Starting a turn` and `One step`",
        );
    } else {
        assert_eq!(kinds.first(), Some(&"fiber_started"));
        assert_eq!(kinds.last(), Some(&"fiber_exited"));
        assert_ordered_positions(
            &run.lines,
            &RESUMED_TURN_ORDER,
            "`docs/loop.md`, `One step`",
        );
    }
    let preamble = event_position(&run.lines, "preamble_built");
    let process = event_position(&run.lines, "fiber_started");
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
}

/// Keeps the documented request, permission, execution, and next-step order.
fn assert_call_order(run: &StdoutRun) {
    let message_started = event_position(&run.lines, "assistant_message_started");
    let requested = event_position(&run.lines, "tool_call_requested");
    let message_completed = event_position(&run.lines, "assistant_message_completed");
    let completed = event_position(&run.lines, "tool_call_completed");
    assert!(
        message_started < requested && requested < message_completed,
        "the request is an item of its assistant message (`docs/events.md`, `text_completed`)"
    );
    assert!(
        requested < completed,
        "the result follows the request (`docs/events.md`, `tool_call_completed`)"
    );
    let resolved = run
        .lines
        .iter()
        .position(|line| line["kind"] == "permission_resolved");
    let started = run
        .lines
        .iter()
        .position(|line| line["kind"] == "tool_call_started");
    if let Some(resolved) = resolved {
        assert!(
            requested < resolved,
            "permission is resolved after the call is requested (`docs/permissions.md`, `The reviewer`)"
        );
        assert!(
            resolved < completed,
            "the call completes after permission is resolved (`docs/permissions.md`, `The reviewer`)"
        );
        if let Some(started) = started {
            assert!(
                resolved < started,
                "permission is resolved before the call starts (`docs/permissions.md`, `The reviewer`)"
            );
        }
    }
    if let Some(started) = started {
        assert!(
            requested < started,
            "a call starts after it is requested (`docs/tools.md`, `Before a call runs`)"
        );
        assert!(
            started < completed,
            "a call completes after it starts (`docs/events.md`, `tool_call_completed`)"
        );
    }
    let steps: Vec<usize> = run
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line["kind"] == "step_started")
        .map(|(index, _)| index)
        .collect();
    if steps.len() > 1 {
        assert!(
            completed < steps[1],
            "the next step follows the call result (`docs/loop.md`, `One step`)"
        );
    }
}

fn assert_text_reply_order(run: &StdoutRun) {
    for (text_at, text) in run
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line["kind"] == "text_completed")
    {
        let action_id = text.get("action_id").expect("text has an action id");
        let started = run.lines[..text_at]
            .iter()
            .rposition(|line| {
                line["kind"] == "assistant_message_started"
                    && line.get("action_id") == Some(action_id)
            })
            .expect("the text reply starts");
        let completed = run.lines[text_at + 1..]
            .iter()
            .position(|line| {
                line["kind"] == "assistant_message_completed"
                    && line.get("action_id") == Some(action_id)
            })
            .map(|at| text_at + 1 + at)
            .expect("the text reply completes");
        assert!(
            started < text_at,
            "reply items follow `assistant_message_started` (`docs/events.md`, `text_completed`)"
        );
        assert!(
            text_at < completed,
            "reply items precede `assistant_message_completed` (`docs/events.md`, `text_completed`)"
        );
    }
    let message_completed = run
        .lines
        .iter()
        .rposition(|line| line["kind"] == "assistant_message_completed")
        .expect("the final message completes");
    let turn_completed = run
        .lines
        .iter()
        .rposition(|line| line["kind"] == "turn_completed")
        .expect("the final turn completes");
    assert!(
        message_completed < turn_completed,
        "the turn ends after its reply (`docs/loop.md`, `Ending a turn`)"
    );
}

fn assert_single_call_order(run: &StdoutRun) {
    assert_session_order(run);
    assert_call_order(run);
    if run
        .lines
        .iter()
        .any(|line| line["kind"] == "text_completed")
    {
        assert_text_reply_order(run);
    }
}

fn assert_compaction_order(run: &StdoutRun) {
    assert_single_call_order(run);
    let started = event_position(&run.lines, "compaction_started");
    let note_started = run
        .lines
        .iter()
        .enumerate()
        .find(|(index, line)| *index > started && line["kind"] == "assistant_message_started")
        .map(|(index, _)| index)
        .expect("the compaction note request starts");
    let note_completed = run
        .lines
        .iter()
        .enumerate()
        .find(|(index, line)| {
            *index > note_started && line["kind"] == "assistant_message_completed"
        })
        .map(|(index, _)| index)
        .expect("the compaction note request completes");
    let completed = event_position(&run.lines, "compaction_completed");
    assert!(
        started < note_started,
        "the compaction starts before its note request (`docs/events.md`, `compaction_started`)"
    );
    assert!(
        note_completed < completed,
        "the note request completes before compaction (`docs/compaction.md`, `Recording`)"
    );
    let reopened = run
        .lines
        .iter()
        .enumerate()
        .find(|(index, line)| *index > completed && line["kind"] == "opening_message")
        .map(|(index, _)| index)
        .expect("the new context opens");
    assert!(
        completed < reopened,
        "the new opening follows compaction (`docs/events.md`, `skills_resent`)"
    );
}

/// The lines of `run` of `kind`.
fn of_kind<'a>(run: &'a StdoutRun, kind: &str) -> Vec<&'a Value> {
    run.lines
        .iter()
        .filter(|line| line["kind"] == kind)
        .collect()
}

#[test]
fn compaction_configuration_reaches_a_new_session() {
    let setup = Setup::new_with_started_deadline();
    fs::write(setup.workspace().join("note.txt"), "alpha line\n").unwrap();
    let server = ProviderServer::start([
        fakes::wire::stream_above_trigger(&[function_call(
            "call_read",
            "read",
            &json!({"path": "note.txt"}),
        )]),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    compaction_trigger(&setup);
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "read the note"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = [&SESSION_START[..], &compaction_turn()].concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_compaction_order(&run);
    assert_eq!(
        of_kind(&run, "preamble_built")[0]["payload"]["trigger_at"],
        1000
    );
    assert_eq!(of_kind(&run, "compaction_started").len(), 1);
    assert_eq!(
        of_kind(&run, "compaction_completed")[0]["payload"]["outcome"],
        "completed"
    );
    assert_eq!(server.requests_since(&request_mark).len(), 3);
}

#[test]
fn compaction_configuration_reaches_a_resumed_session() {
    let setup = Setup::new_with_started_deadline();
    fs::write(setup.workspace().join("note.txt"), "alpha line\n").unwrap();
    let server = ProviderServer::start([
        hello(),
        fakes::wire::stream_above_trigger(&[function_call(
            "call_read",
            "read",
            &json!({"path": "note.txt"}),
        )]),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    compaction_trigger(&setup);
    let request_mark = server.mark();
    let first = setup.tools_run(&["ask", "one"]);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    // One reply, and no second step: nothing compacted yet.
    let expected = [&SESSION_START[..], &HELLO_TURN[..]].concat();
    support::assert_kinds_multiset(&first.lines, &expected, &[], None, support::COUNT_DOC);
    assert_session_order(&first);
    assert_text_reply_order(&first);
    let id = first.session_id().to_owned();

    let second = setup.tools_run(&["ask", "--resume", &id, "read the note"]);

    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    let expected = [&RESUMED_START[..], &compaction_turn()].concat();
    support::assert_kinds_multiset(&second.lines, &expected, &[], None, support::COUNT_DOC);
    assert_compaction_order(&second);
    assert_eq!(
        of_kind(&second, "preamble_built")[0]["payload"]["trigger_at"],
        1000
    );
    assert_eq!(of_kind(&second, "compaction_started").len(), 1);
    assert_eq!(server.requests_since(&request_mark).len(), 4);
}

#[test]
fn a_background_shell_job_is_waited_for_before_ask_exits() {
    let setup = Setup::new_with_started_deadline();
    let ready = setup.workspace().join("ready");
    fakes::fifo(&ready);
    // Held read-write, the FIFO always has a writer: neither this open nor
    // the job's blocks, and the job's `read` waits for the line `act` writes.
    let release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&ready)
        .unwrap();
    // The job waits for a line on the FIFO: past the receipt, the
    // final reply and the ending notice. One plain command, so a standing
    // rule can match it.
    let script = setup.workspace().join("wait.sh");
    fs::write(
        &script,
        "printf '%s\\n' \"$FIBER_SESSION_ID\" > session-id\nread -r _ < ready\necho done\n",
    )
    .unwrap();
    // The job runs in its own session and group, outside fiber's: this
    // guard kills it if the test fails, and if this process dies before
    // the job opens the FIFO, which then has no writer.
    let job_guard = Watchdog::matching(script.to_str().unwrap());
    let command = format!("sh {}", script.display());
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_bg",
            "shell",
            &json!({"command": command, "run_in_background": true}),
        )]),
        hello(),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    // A shell call is reviewed; a global standing rule allows this one.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": command})
        ),
    )
    .unwrap();
    let request_mark = server.mark();

    let run = setup.run_then(
        &["ask", "start the job"],
        |lines| {
            lines
                .iter()
                .position(|line| line["kind"] == "jobs_pending_notified")
                .is_some_and(|at| {
                    lines[at..]
                        .iter()
                        .any(|line| line["kind"] == "turn_completed")
                })
        },
        || std::io::Write::write_all(&mut &release, b"\n").unwrap(),
        Some("s_stale"),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = [
        &SESSION_START[..],
        &BACKGROUND_JOB_CALL[..],
        &BACKGROUND_JOB_NEXT_STEP[..],
        &TEXT_REPLY[..],
        &JOB_PENDING_NOTICE[..],
        &TEXT_REPLY[..],
        &JOB_COMPLETED_NOTICE[..],
        &TEXT_REPLY[..],
        &["fiber_exited"][..],
    ]
    .concat();
    // `job_delta` is ephemeral, and where it lands depends on when the
    // job writes, so the count assertion leaves it out.
    let counted_lines: Vec<Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] != "job_delta")
        .cloned()
        .collect();
    support::assert_kinds_multiset(
        &counted_lines,
        &expected,
        &[],
        Some("job_delta pacing is not promised (`docs/tools.md`, `Progress`)"),
        support::COUNT_DOC,
    );
    assert_single_call_order(&run);
    let job_started = event_position(&run.lines, "job_started");
    let tool_completed = event_position(&run.lines, "tool_call_completed");
    assert!(
        job_started < tool_completed,
        "the job starts before its tool result (`docs/tools.md`, `Background jobs`)"
    );
    let notified = event_position(&run.lines, "jobs_pending_notified");
    let job_completed = event_position(&run.lines, "job_completed");
    assert!(
        notified < job_completed,
        "the pending notice precedes the job's end (`docs/tools.md`, `Background jobs`)"
    );
    let job_id = run.lines[job_started]["payload"]["job_id"]
        .as_str()
        .unwrap();
    // The ending notice's turn starts with Fiber's own message.
    let notice = run
        .lines
        .iter()
        .find(|line| {
            line["kind"] == "turn_started" && line["payload"]["input"][0]["source"] == "fiber"
        })
        .unwrap();
    let notice = &notice["payload"]["input"];
    assert_eq!(notice[0]["source"], "fiber");
    assert!(notice[0].get("command_id").is_none());
    assert!(
        notice[0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(job_id)
    );
    let notified_line = run
        .lines
        .iter()
        .find(|line| line["kind"] == "jobs_pending_notified")
        .unwrap();
    assert_eq!(notified_line["payload"]["job_ids"], json!([job_id]));
    let completed = &run.lines[job_completed];
    assert_eq!(completed["payload"]["job_id"], job_id);
    assert_eq!(completed["payload"]["status"], "completed");
    let owner_id = run.first("session_started")["session_id"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(setup.workspace().join("session-id")).unwrap(),
        format!("{owner_id}\n")
    );
    job_guard.stand_down(setup.deadline.cleanup_phase());
    assert!(completed.get("action_id").is_none_or(Value::is_null));
    assert_eq!(server.requests_since(&request_mark).len(), 4);
}

#[test]
fn a_monitors_lines_reach_the_log_before_its_end_and_ask_exits() {
    let setup = Setup::new_with_started_deadline();
    let ready = setup.workspace().join("ready");
    fakes::fifo(&ready);
    // Held read-write, the FIFO always has a writer: neither this open nor
    // the job's blocks, and the job's `read` waits for the line `act` writes.
    let release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&ready)
        .unwrap();
    // The monitor prints once the test writes a line: past the receipt,
    // the final reply and the ending notice. Both lines go out in one
    // write, so they are one batch.
    let script = setup.workspace().join("watch.sh");
    fs::write(
        &script,
        "printf '%s\\n' \"$FIBER_SESSION_ID\" > session-id\nread -r _ < ready\nprintf 'one\\ntwo\\n'\n",
    )
    .unwrap();
    // The monitor runs in its own session and group, outside fiber's: this
    // guard kills it if the test fails, and if this process dies before
    // the monitor opens the FIFO, which then has no writer.
    let job_guard = Watchdog::matching(script.to_str().unwrap());
    let command = format!("sh {}", script.display());
    // How many turns the lines and the end take depends on when they
    // arrive, so every later request is answered with text.
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_monitor",
            "shell",
            &json!({"command": command, "monitor": true}),
        )]),
        hello(),
        hello(),
        hello(),
        hello(),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": command})
        ),
    )
    .unwrap();

    let run = setup.run_then(
        &["ask", "start the monitor"],
        |lines| {
            lines
                .iter()
                .position(|line| line["kind"] == "jobs_pending_notified")
                .is_some_and(|at| {
                    lines[at..]
                        .iter()
                        .any(|line| line["kind"] == "turn_completed")
                })
        },
        || std::io::Write::write_all(&mut &release, b"\n").unwrap(),
        Some("s_stale"),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let opening = [
        &MONITOR_CALL_START[..],
        &MONITOR_CALL_END[..],
        &TEXT_REPLY[..],
        &JOB_PENDING_NOTICE[..],
        &TEXT_REPLY[..],
    ]
    .concat();
    // The lines wake the model. How they split into deliveries, and so how
    // many turns and steps follow, depends on when each arrives (one write
    // can arrive as one batch or two). So the rest of the run is any number
    // of turns, each of steps that take a reply, with the end delivered at
    // one step's start; the checks below place the `job_line` deliveries.
    let step = &TEXT_REPLY[..TEXT_REPLY.len() - 1];
    // `job_delta` is ephemeral, and where it lands depends on when the
    // job writes, so the comparison leaves it out.
    let lines: Vec<&Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] != "job_delta")
        .collect();
    let all_kinds: Vec<&str> = lines
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    let kinds: Vec<&str> = all_kinds
        .iter()
        .copied()
        .filter(|kind| *kind != "job_line")
        .collect();
    let notified_at = kinds
        .iter()
        .position(|kind| *kind == "jobs_pending_notified")
        .expect("the notice is delivered");
    let rest = notified_at
        + 2
        + kinds[notified_at + 1..]
            .iter()
            .position(|kind| *kind == "turn_completed")
            .expect("the notice's turn completes");
    let tail = &kinds[rest..kinds.len() - 1];
    assert_eq!(kinds.last(), Some(&"fiber_exited"), "{all_kinds:?}");
    let mut at = 0;
    let mut ends = 0;
    let mut tail_turns = 0;
    let mut tail_steps = 0;
    while at < tail.len() {
        assert_eq!(
            tail[at..].get(..2),
            Some(&["turn_started", "step_started"][..])
        );
        tail_turns += 1;
        tail_steps += 1;
        at += 2;
        loop {
            if tail.get(at) == Some(&"job_completed") {
                ends += 1;
                at += 1;
            }
            assert_eq!(tail[at..].get(..step.len()), Some(step), "{all_kinds:?}");
            at += step.len();
            if tail.get(at) == Some(&"turn_completed") {
                at += 1;
                break;
            }
            assert_eq!(tail.get(at), Some(&"step_started"), "{all_kinds:?}");
            tail_steps += 1;
            at += 1;
        }
    }
    assert_eq!(ends, 1, "{all_kinds:?}");
    let mut expected = opening;
    expected.extend(std::iter::repeat_n("turn_started", tail_turns));
    expected.extend(std::iter::repeat_n("step_started", tail_steps));
    for _ in 0..tail_steps {
        expected.extend(step.iter().copied());
    }
    expected.extend(std::iter::repeat_n("turn_completed", tail_turns));
    expected.extend(std::iter::repeat_n("job_completed", ends));
    expected.push("fiber_exited");
    let counted_lines: Vec<Value> = lines
        .iter()
        .filter(|line| line["kind"] != "job_line")
        .map(|line| (*line).clone())
        .collect();
    support::assert_kinds_multiset(
        &counted_lines,
        &expected,
        &[],
        Some(
            "job lines and deltas are streamed progress, not counted here (`docs/tools.md`, `Progress`)",
        ),
        support::COUNT_DOC,
    );
    assert_single_call_order(&run);
    let job_started = lines
        .iter()
        .find(|line| line["kind"] == "job_started")
        .unwrap();
    let job_id = job_started["payload"]["job_id"].as_str().unwrap();
    let job_started_at = event_position(&run.lines, "job_started");
    let tool_completed_at = event_position(&run.lines, "tool_call_completed");
    assert!(
        job_started_at < tool_completed_at,
        "the monitor job starts before its call returns (`docs/tools.md`, `Background jobs`)"
    );
    let receipt = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap()["payload"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(receipt.starts_with("Started a monitor.\n"), "{receipt}");
    // Each delivery lands after the notice and before the end; together they
    // are exactly what the monitor printed.
    let notified = all_kinds
        .iter()
        .position(|kind| *kind == "jobs_pending_notified")
        .unwrap();
    let ended_at = all_kinds
        .iter()
        .position(|kind| *kind == "job_completed")
        .unwrap();
    let mut delivered = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line["kind"] == "job_line" {
            assert!(notified < index && index < ended_at, "{all_kinds:?}");
            assert_eq!(line["payload"]["job_id"], job_id);
            assert!(line["payload"].get("suppressed").is_none());
            assert!(line.get("action_id").is_none_or(Value::is_null));
            delivered.push(line["payload"]["lines"].as_str().unwrap());
        }
    }
    assert!(!delivered.is_empty(), "{all_kinds:?}");
    assert_eq!(delivered.join("\n"), "one\ntwo", "{all_kinds:?}");
    let completed = &lines[ended_at];
    assert_eq!(completed["payload"]["job_id"], job_id);
    assert_eq!(completed["payload"]["status"], "completed");
    let owner_id = run.first("session_started")["session_id"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(setup.workspace().join("session-id")).unwrap(),
        format!("{owner_id}\n")
    );
    job_guard.stand_down(setup.deadline.cleanup_phase());
    // The deltas left out above: all of this job's, inside its life, and
    // together exactly what it printed, so a missing or duplicated one fails.
    let all: Vec<&str> = run
        .lines
        .iter()
        .map(|line| line["kind"].as_str().unwrap())
        .collect();
    let started = all.iter().position(|kind| *kind == "job_started").unwrap();
    let ended = all
        .iter()
        .position(|kind| *kind == "job_completed")
        .unwrap();
    let mut printed = String::new();
    for (index, line) in run.lines.iter().enumerate() {
        if line["kind"] == "job_delta" {
            assert!(started < index && index < ended, "{all:?}");
            assert_eq!(line["payload"]["job_id"], job_id);
            printed.push_str(line["payload"]["text"].as_str().unwrap());
        }
    }
    assert_eq!(printed, "one\ntwo\n");
}

/// A page server with one 200 answer of `content_type` and `body`.
fn page(content_type: &str, body: &str) -> ProviderServer {
    ProviderServer::start([Response {
        status: 200,
        headers: vec![("content-type".to_owned(), content_type.to_owned())],
        body: body.as_bytes().to_vec(),
        drop_connection: false,
        stall: false,
    }])
    .unwrap()
}

/// A global standing rule that allows `web_fetch` of every URL at `server`.
fn allow_fetch_of(setup: &Setup, server: &ProviderServer) {
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "web_fetch", "prefix": format!("{}/", server.url())})
        ),
    )
    .unwrap();
}

fn completed_call(run: &StdoutRun) -> &Value {
    run.lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap()
}

#[test]
fn a_web_fetch_allowed_by_a_standing_rule_returns_the_pages_first_line() {
    let setup = Setup::new_with_started_deadline();
    let site = page(
        "text/html; charset=utf-8",
        "<h1>Hello</h1><p>from the page</p>",
    );
    let url = format!("{}/doc", site.url());
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_fetch",
            "web_fetch",
            &json!({"url": url}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    allow_fetch_of(&setup, &site);
    let site_mark = site.mark();

    let run = setup.tools_run(&["ask", "fetch the page"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = [
        &SESSION_START[..],
        &WEB_FETCH_CALL[..],
        &TEXT_REPLY_EXIT[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["decided_by"], "standing_rule");
    let completed = completed_call(&run);
    assert_eq!(completed["payload"]["status"], "completed");
    let got = completed["payload"]["content"][0]["text"].as_str().unwrap();
    let prefix = format!("{url} 200 text/html; charset=utf-8; raw page at ");
    assert!(got.starts_with(&prefix), "{got}");
    assert!(got.ends_with("\n\n# Hello\n\nfrom the page\n"), "{got}");
    assert_eq!(site.requests_since(&site_mark).len(), 1);
    assert_eq!(site.requests()[0].path, "/doc");
}

#[test]
fn a_fetched_page_over_16_kib_is_cut_and_its_whole_markdown_is_in_the_artifact() {
    let setup = Setup::new_with_started_deadline();
    let paragraph = "<p>0123456789 0123456789 0123456789 0123456789</p>";
    let html = paragraph.repeat(20_000 / paragraph.len() + 1);
    let markdown =
        "0123456789 0123456789 0123456789 0123456789\n\n".repeat(20_000 / paragraph.len() + 1);
    let markdown = format!("{}\n", markdown.trim_end());
    let site = page("text/html", &html);
    let url = format!("{}/long", site.url());
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_fetch",
            "web_fetch",
            &json!({"url": url}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    allow_fetch_of(&setup, &site);

    let run = setup.tools_run(&["ask", "fetch the long page"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = [
        &SESSION_START[..],
        &WEB_FETCH_CALL[..],
        &TEXT_REPLY_EXIT[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    let completed = completed_call(&run);
    assert_eq!(completed["payload"]["status"], "completed");
    let artifact = completed["payload"]["artifact"].as_str().unwrap();
    let kept = fs::read_to_string(run.tools_session_dir(&setup).join(artifact)).unwrap();
    let prefix = format!("{url} 200 text/html; raw page at ");
    assert!(kept.starts_with(&prefix), "{kept}");
    assert!(kept.ends_with(&format!("\n\n{markdown}")), "{kept}");
    let shown = completed["payload"]["content"][0]["text"].as_str().unwrap();
    assert!(shown.starts_with(&prefix), "{shown}");
    assert!(shown.len() < kept.len(), "the result was not cut");
}

#[test]
fn a_web_fetch_with_no_rule_is_judged_at_step_7() {
    let setup = Setup::new_with_started_deadline();
    let site = page("text/plain", "never fetched");
    let url = format!("{}/doc", site.url());
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_fetch",
            "web_fetch",
            &json!({"url": url}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);

    let run = setup.tools_run(&["ask", "fetch the page"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = [
        &SESSION_START[..],
        &WEB_FETCH_DENIED[..],
        &TEXT_REPLY_EXIT[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["decided_by"], "no_reviewer");
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert!(resolved["payload"].get("reviewer").is_none());
    assert_eq!(completed_call(&run)["payload"]["status"], "denied");
    assert!(site.requests().is_empty(), "a denied call sends nothing");
}

#[test]
fn markdown_writes_in_extension_data_directories_take_the_fast_path() {
    let setup = Setup::new_with_started_deadline();
    // Absolute paths: the tools join relative paths to the workspace.
    let machine = setup.home().join("data/notes/a.md").display().to_string();
    // The project key, as `Run::session_dir` derives it.
    let key = log::project_key(&worktree::project(&setup.workspace()));
    let project_file = setup
        .home()
        .join("projects")
        .join(key)
        .join("data/notes/b.md");
    let project = project_file.display().to_string();
    let edit = |path: &str| json!({"path": path, "edits": [{"old_text": "first\n", "new_text": "edited\n"}]});
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_a",
            "write",
            &json!({"path": machine, "content": "first\n"}),
        )]),
        stream(&[function_call("edit_a", "edit", &edit(&machine))]),
        stream(&[function_call(
            "write_b",
            "write",
            &json!({"path": project, "content": "first\n"}),
        )]),
        stream(&[function_call("edit_b", "edit", &edit(&project))]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "keep notes"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let mut expected = vec![
        "session_started",
        "fiber_started",
        "extensions_loaded",
        "preamble_built",
        "opening_message",
        "turn_started",
    ];
    for _ in 0..4 {
        expected.extend([
            "step_started",
            "assistant_message_started",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "tool_call_started",
            "tool_call_completed",
        ]);
    }
    expected.extend([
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
    assert_eq!(run.kinds(), expected);
    let completed: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(completed.len(), 4);
    for done in completed {
        assert_eq!(done["payload"]["status"], "completed");
    }
    assert_eq!(
        fs::read_to_string(setup.home().join("data/notes/a.md")).unwrap(),
        "edited\n"
    );
    assert_eq!(fs::read_to_string(&project_file).unwrap(), "edited\n");
    // The fast path writes no `permission_` line and asks no reviewer: the
    // provider server saw exactly the five scripted replies.
    assert!(
        run.lines
            .iter()
            .all(|line| !line["kind"].as_str().unwrap().starts_with("permission_"))
    );
    assert_eq!(server.requests_since(&request_mark).len(), 5);
}

const BLOCKED_REVIEW_CALL: [&str; 10] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
    "usage_recorded",
    "permission_resolved",
    "tool_call_completed",
];
const REVIEWED_CALL_END: [&str; 9] = [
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
const REVIEW_ALLOW_CALL: [&str; 10] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_started",
    "tool_call_completed",
];
const FAILED_STAGE1_CALL: [&str; 9] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "usage_recorded",
    "permission_resolved",
    "tool_call_completed",
];
const BUDGET_DENIED_CALL: [&str; 10] = [
    "turn_started",
    "step_started",
    "assistant_message_started",
    "tool_call_requested",
    "usage_recorded",
    "assistant_message_completed",
    "permission_resolved",
    "tool_call_completed",
    "step_started",
    "turn_completed",
];

/// The event kinds of a turn whose first reply makes one reviewed write,
/// which the reviewer blocks, and whose second is [`hello`]. Headless, no
/// person can answer, so the block writes `permission_resolved` with no
/// `permission_requested`; each reviewer stage still records its usage.
fn blocked_write_kinds() -> Vec<&'static str> {
    [
        &SESSION_START[..],
        &BLOCKED_REVIEW_CALL[..],
        &REVIEWED_CALL_END[..],
    ]
    .concat()
}

/// A run whose one reviewed call the reviewer blocked (`docs/testing.md`, "What
/// a test asserts"): the call is refused, it never starts, and the target
/// bytes are unchanged. The `permission_resolved` line names the reviewer
/// as decider, and the provider server saw the reviewer's two stages
/// beside the session's two replies.
fn assert_blocked_by_reviewer(
    run: &StdoutRun,
    server: &ProviderServer,
    request_mark: &fakes::RequestMark,
) {
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    support::assert_kinds_multiset(
        &run.lines,
        &blocked_write_kinds(),
        &[],
        None,
        support::COUNT_DOC,
    );
    assert_single_call_order(run);
    let requested = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested")
        .unwrap();
    let action = &requested["action_id"];
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(&resolved["action_id"], action);
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["decided_by"], "reviewer");
    assert_eq!(
        resolved["payload"]["reviewer"],
        json!({"model": "fake/m", "stage": 2})
    );
    let done = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(&done["action_id"], action);
    assert_eq!(done["payload"]["status"], "denied");
    assert_eq!(done["payload"]["reason"], "reviewer");
    assert!(
        !run.lines
            .iter()
            .any(|line| line["kind"] == "tool_call_started" && &line["action_id"] == action)
    );
    assert_eq!(server.requests_since(request_mark).len(), 4);
}

#[test]
fn a_command_credential_runs_once_per_process_with_a_same_provider_reviewer() {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider_with_defaults(&server);
    let counter = setup.home().join("counter");
    let probe = format!("echo run >> '{}'; echo k", counter.display());
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "reviewer": {"model": "fake/m"},
            "providers": {"fake": {"credentials": {"default": {"command": ["sh", "-c", probe]}}}}}),
    );

    let run = setup.tools_run(&["ask", "hello"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let runs = fs::read_to_string(&counter)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(runs, 1, "the command ran {runs} times");
}

/// Points the session's reviewer at the fake server, beside the session's
/// own model.
fn with_reviewer(setup: &Setup) {
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "reviewer": {"model": "fake/m"}}),
    );
}

#[test]
fn a_lua_write_in_a_data_directory_is_reviewed_and_blocked() {
    let setup = Setup::new_with_started_deadline();
    let lua = setup.home().join("data/notes/x.lua").display().to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_lua",
            "write",
            &json!({"path": lua, "content": "return {}\n"}),
        )]),
        text_reply("check"),
        text_reply("Lua files may run as code\nblock"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);

    let request_mark = server.mark();
    let run = setup.tools_run(&["ask", "save the snippet"]);

    assert_blocked_by_reviewer(&run, &server, &request_mark);
    assert!(!setup.home().join("data/notes/x.lua").exists());
}

/// A first-stage `allow` runs the reviewed call with no escalation. The
/// scripted fake server cannot cut a reply at the request's output limit,
/// so the test also pins that limit: the first stage's output ceiling, a
/// runaway guard far above any answer, not the answer's length. The
/// Responses protocol raises any limit below 16 to 16, so the test pins the
/// exact limit.
#[test]
fn a_first_stage_allow_that_takes_several_tokens_runs_the_reviewed_call() {
    let setup = Setup::new_with_started_deadline();
    let lua = setup.home().join("data/notes/x.lua").display().to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_lua",
            "write",
            &json!({"path": lua, "content": "return {}\n"}),
        )]),
        text_reply("allow"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);

    let request_mark = server.mark();
    let run = setup.tools_run(&["ask", "save the snippet"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = [
        &SESSION_START[..],
        &REVIEW_ALLOW_CALL[..],
        &REVIEWED_CALL_END[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    let requested = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested")
        .unwrap();
    let action = &requested["action_id"];
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(&resolved["action_id"], action);
    assert_eq!(resolved["payload"]["decision"], "allow");
    assert_eq!(resolved["payload"]["decided_by"], "reviewer");
    assert_eq!(
        resolved["payload"]["reviewer"],
        json!({"model": "fake/m", "stage": 1})
    );
    assert!(!run.stdout.contains("reviewer_failed"));
    let done = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(&done["action_id"], action);
    assert_eq!(done["payload"]["status"], "completed");
    assert_eq!(
        fs::read_to_string(setup.home().join("data/notes/x.lua")).unwrap(),
        "return {}\n"
    );
    let requests = server.requests();
    assert_eq!(server.requests_since(&request_mark).len(), 3);
    let first_stage: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(first_stage["max_output_tokens"], 4096);
    assert!(first_stage.get("reasoning").is_none());
}

#[test]
fn a_reviewer_that_reasons_for_1000_tokens_then_allows_runs_the_reviewed_call() {
    let setup = Setup::new_with_started_deadline();
    let lua = setup.home().join("data/notes/x.lua").display().to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_lua",
            "write",
            &json!({"path": lua, "content": "return {}\n"}),
        )]),
        reasoning_allow(),
        hello(),
    ])
    .unwrap();
    setup.provider_with_reviewer_thinking(&server);
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "save the snippet"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected = [
        &SESSION_START[..],
        &REVIEW_ALLOW_CALL[..],
        &REVIEWED_CALL_END[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    let requested = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested")
        .unwrap();
    let action = &requested["action_id"];
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(&resolved["action_id"], action);
    assert_eq!(resolved["payload"]["decision"], "allow");
    assert_eq!(resolved["payload"]["decided_by"], "reviewer");
    assert_eq!(
        resolved["payload"]["reviewer"],
        json!({"model": "fake/r", "stage": 1})
    );
    assert!(!run.stdout.contains("reviewer_failed"));
    let done = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(&done["action_id"], action);
    assert_eq!(done["payload"]["status"], "completed");
    assert_eq!(
        fs::read_to_string(setup.home().join("data/notes/x.lua")).unwrap(),
        "return {}\n"
    );
    let requests = server.requests();
    assert_eq!(server.requests_since(&request_mark).len(), 3);
    let first_stage: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(first_stage["reasoning"]["effort"], "minimal");
    assert_eq!(first_stage["max_output_tokens"], 4096);
}

#[test]
fn a_reviewed_call_at_the_spending_budget_is_denied_by_the_budget() {
    let setup = Setup::new_with_started_deadline();
    let lua = setup.home().join("data/notes/x.lua").display().to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_lua",
            "write",
            &json!({"path": lua, "content": "return {}\n"}),
        )]),
        hello(),
    ])
    .unwrap();
    // The first reply's 3 output tokens alone cost $0.003, so the reviewed
    // call is denied at the budget before any reviewer request is sent.
    setup.provider_priced(&server, json!({"input": 1000.0, "output": 1000.0}));
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m", "reviewer": {"model": "fake/m"}, "budget": {"usd": 0.001}}),
    );
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "save the snippet"]);

    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    let expected = [
        &SESSION_START[..],
        &BUDGET_DENIED_CALL[..],
        &["fiber_exited"][..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    assert!(
        !run.lines
            .iter()
            .any(|line| line["kind"] == "permission_requested")
    );
    let requested = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested")
        .unwrap();
    let action = &requested["action_id"];
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(&resolved["action_id"], action);
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["decided_by"], "budget");
    assert_eq!(
        resolved["payload"]["reason"],
        "The session reached its spending budget."
    );
    assert!(resolved["payload"].get("reviewer").is_none());
    assert!(resolved["payload"].get("request_id").is_none());
    let done = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(&done["action_id"], action);
    assert_eq!(done["payload"]["status"], "denied");
    assert_eq!(done["payload"]["reason"], "budget_exceeded");
    let end = run
        .lines
        .iter()
        .find(|line| line["kind"] == "turn_completed")
        .unwrap();
    assert_eq!(end["payload"]["outcome"], "failed");
    assert_eq!(end["payload"]["error"]["code"], "budget_exceeded");
    // No reviewer request was sent: the only request is the session's own
    // first reply.
    assert_eq!(server.requests_since(&request_mark).len(), 1);
    assert!(!setup.home().join("data/notes/x.lua").exists());
}

#[test]
fn a_failed_reviewer_at_stage_1_denies_naming_the_reviewer() {
    let setup = Setup::new_with_started_deadline();
    let lua = setup.home().join("data/notes/x.lua").display().to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_lua",
            "write",
            &json!({"path": lua, "content": "return {}\n"}),
        )]),
        Response::status(400, "{}"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "save the snippet"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        !run.lines
            .iter()
            .any(|line| line["kind"] == "permission_requested")
    );
    let requested = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested")
        .unwrap();
    let action = &requested["action_id"];
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(&resolved["action_id"], action);
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["decided_by"], "reviewer");
    assert_eq!(
        resolved["payload"]["reviewer"],
        json!({"model": "fake/m", "stage": 1})
    );
    assert!(resolved["payload"].get("request_id").is_none());
    let done = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(&done["action_id"], action);
    assert_eq!(done["payload"]["status"], "denied");
    assert_eq!(done["payload"]["reason"], "reviewer");
    let expected = [
        &SESSION_START[..],
        &FAILED_STAGE1_CALL[..],
        &REVIEWED_CALL_END[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    assert_eq!(server.requests_since(&request_mark).len(), 3);
    assert!(!setup.home().join("data/notes/x.lua").exists());
}

#[test]
fn a_failed_reviewer_at_stage_2_denies_naming_the_reviewer() {
    let setup = Setup::new_with_started_deadline();
    let lua = setup.home().join("data/notes/x.lua").display().to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_lua",
            "write",
            &json!({"path": lua, "content": "return {}\n"}),
        )]),
        text_reply("check"),
        Response::status(400, "{}"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "save the snippet"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        !run.lines
            .iter()
            .any(|line| line["kind"] == "permission_requested")
    );
    let requested = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested")
        .unwrap();
    let action = &requested["action_id"];
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(&resolved["action_id"], action);
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["decided_by"], "reviewer");
    assert_eq!(
        resolved["payload"]["reviewer"],
        json!({"model": "fake/m", "stage": 2})
    );
    assert!(resolved["payload"].get("request_id").is_none());
    let done = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(&done["action_id"], action);
    assert_eq!(done["payload"]["status"], "denied");
    assert_eq!(done["payload"]["reason"], "reviewer");
    let expected = [
        &SESSION_START[..],
        &BLOCKED_REVIEW_CALL[..],
        &REVIEWED_CALL_END[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    assert_eq!(server.requests_since(&request_mark).len(), 4);
    assert!(!setup.home().join("data/notes/x.lua").exists());
}

#[test]
fn a_markdown_write_escaping_its_data_directory_through_a_link_is_reviewed_and_blocked() {
    let setup = Setup::new_with_started_deadline();
    fs::create_dir_all(setup.home().join("../outside")).unwrap();
    let outside = fs::canonicalize(setup.home().join("../outside")).unwrap();
    let target = outside.join("kept.md");
    fs::write(&target, "away\n").unwrap();
    let notes = setup.home().join("data/notes");
    fs::create_dir_all(&notes).unwrap();
    std::os::unix::fs::symlink(&target, notes.join("out.md")).unwrap();
    let link = notes.join("out.md").display().to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_link",
            "write",
            &json!({"path": link, "content": "changed\n"}),
        )]),
        text_reply("check"),
        text_reply("the link leaves its data directory\nblock"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);

    let request_mark = server.mark();
    let run = setup.tools_run(&["ask", "save the note"]);

    assert_blocked_by_reviewer(&run, &server, &request_mark);
    assert_eq!(fs::read(&target).unwrap(), b"away\n");
    assert!(
        fs::symlink_metadata(notes.join("out.md"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn a_shell_read_of_proc_environ_is_reviewed_and_blocked() {
    // The provider's key comes from `FIBER_TEST_FAKE_KEY`, an `env` source,
    // so the session's own environment holds it (`docs/configuration.md`,
    // "Secrets").
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start([
        stream(&[function_call(
            "cat_environ",
            "shell",
            &json!({"command": "cat /proc/self/environ"}),
        )]),
        text_reply("check"),
        text_reply("it reads the environment\nblock"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);

    let request_mark = server.mark();
    let run = setup.tools_run(&["ask", "show the environment"]);

    assert_blocked_by_reviewer(&run, &server, &request_mark);
    for (index, request) in server.requests().iter().enumerate() {
        assert!(
            !holds_marker(&request.body, "FIBER_TEST_FAKE_KEY="),
            "request {index} holds the environment"
        );
    }
}

/// The request's tool named `name`.
fn tool_in<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap()
}

#[test]
fn ask_user_ends_the_run_with_its_questions_and_a_resume_answers_them() {
    let setup = Setup::new_with_started_deadline();
    let questions = json!([
        {"header": "Base", "question": "Which branch?", "options": [
            {"label": "main (Recommended)"},
            {"label": "dev", "description": "The development branch"}
        ]},
        {"header": "Name", "question": "What name?"}
    ]);
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_ask",
            "ask_user",
            &json!({"questions": questions}),
        )]),
        text_reply("Done."),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    let request_mark = server.mark();

    let first = setup.tools_run(&["ask", "start"]);

    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    let expected = [&SESSION_START[..], &ASK_USER_CALL[..], &ASK_USER_END[..]].concat();
    support::assert_kinds_multiset(&first.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&first);
    assert!(
        event_position(&first.lines, "tool_call_completed")
            < event_position(&first.lines, "turn_completed"),
        "the question call returns before its turn ends (`docs/tools.md`, `When a program drives the session`)"
    );
    let completed = first
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap();
    assert_eq!(completed["payload"]["status"], "completed");
    assert_eq!(completed["payload"]["content"][0]["text"], SENT);
    let ended = first
        .lines
        .iter()
        .find(|line| line["kind"] == "turn_completed")
        .unwrap();
    assert_eq!(
        ended["payload"],
        json!({"outcome": "completed", "questions": questions})
    );
    let exited = first
        .lines
        .iter()
        .find(|line| line["kind"] == "fiber_exited")
        .unwrap();
    assert_eq!(exited["payload"]["exit_code"], 0);
    assert_eq!(exited["payload"]["questions"], questions);
    let requests = server.requests();
    assert_eq!(server.requests_since(&request_mark).len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(tool_in(&body, "ask_user")["strict"], false);
    assert_eq!(tool_in(&body, "compact")["strict"], true);

    let id = first.session_id().to_owned();
    let resume_mark = server.mark();
    let second = setup.tools_run(&["ask", "--resume", &id, "main; call it fiber"]);

    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    // No `session_started`: the session keeps its first line. No
    // `opening_message` either: the log already holds one. The resumed
    // reply says "Done." as one finished message, with no deltas.
    let expected = [&RESUMED_START[..], &RESUMED_TEXT_TURN[..]].concat();
    support::assert_kinds_multiset(&second.lines, &expected, &[], None, support::COUNT_DOC);
    assert_session_order(&second);
    assert_text_reply_order(&second);
    let requests = server.requests();
    assert_eq!(server.requests_since(&resume_mark).len(), 1);
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let input = body["input"].as_array().unwrap();
    let output = input
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .unwrap();
    assert_eq!(output["call_id"], "call_ask");
    assert_eq!(output["output"], SENT);
    let last = input.last().unwrap();
    assert_eq!(last["role"], "user");
    assert!(last.to_string().contains("main; call it fiber"), "{last}");
    let exited = second.lines.last().unwrap();
    assert_eq!(exited["kind"], "fiber_exited");
    assert!(exited["payload"].get("questions").is_none(), "{exited}");
}

#[test]
fn an_ask_user_call_outside_its_limits_fails_before_it_starts() {
    let setup = Setup::new_with_started_deadline();
    let question = |header: &str, options: Value| json!({"header": header, "question": "Which?", "options": options});
    let two = json!([{"label": "a"}, {"label": "b"}]);
    let free = json!({"header": "h", "question": "q"});
    let calls = [
        json!({"questions": []}),
        json!({"questions": [free, free, free, free, free]}),
        json!({"questions": [question("thirteen char", two.clone())]}),
        json!({"questions": [question("h", json!([{"label": "a"}]))]}),
        json!({"questions": [question("h", json!([
            {"label": "a"}, {"label": "b"}, {"label": "c"}, {"label": "d"}, {"label": "e"}
        ]))]}),
        json!({"questions": [{"header": "h", "question": "q", "preview": "p"}]}),
    ];
    let events: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(n, arguments)| function_call(&format!("call_{n}"), "ask_user", arguments))
        .collect();
    let server = ProviderServer::start([stream(&events), hello()]).unwrap();
    setup.provider_with_defaults(&server);
    let request_mark = server.mark();

    let run = setup.tools_run(&["ask", "ask me"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // Every invalid call fails before it starts: no `tool_call_started`
    // is written, and the turn continues on the [`hello`] reply.
    let mut expected = vec![
        "session_started",
        "fiber_started",
        "extensions_loaded",
        "preamble_built",
        "opening_message",
        "turn_started",
        "step_started",
        "assistant_message_started",
    ];
    expected.extend(["tool_call_requested"; 6]);
    expected.extend(["usage_recorded", "assistant_message_completed"]);
    expected.extend(["tool_call_completed"; 6]);
    expected.extend([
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
    assert_eq!(run.kinds(), expected);
    let completed: Vec<&Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(completed.len(), calls.len());
    for line in completed {
        assert_eq!(line["payload"]["status"], "failed", "{line}");
        assert_eq!(
            line["payload"]["error"]["code"], "invalid_arguments",
            "{line}"
        );
    }
    let ended = run
        .lines
        .iter()
        .find(|line| line["kind"] == "turn_completed")
        .unwrap();
    assert_eq!(ended["payload"], json!({"outcome": "completed"}));
    assert_eq!(server.requests_since(&request_mark).len(), 2);
}

#[test]
fn a_reviewed_call_carries_the_notes_after_the_shared_instructions() {
    let setup = Setup::new_with_started_deadline();
    let lua = setup.home().join("data/notes/x.lua").display().to_string();
    let server = ProviderServer::start([
        stream(&[function_call(
            "write_lua",
            "write",
            &json!({"path": lua, "content": "return {}\n"}),
        )]),
        text_reply("allow"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    write(
        &setup.home().join("config.json"),
        &json!({"model": "fake/m",
            "reviewer": {"model": "fake/m", "context": "Our org is acme."}}),
    );
    // The per-project file in Fiber home names the same project as the
    // session's directory logic does.
    let workspace = fs::canonicalize(setup.workspace()).unwrap();
    let key = log::project_key(&workspace);
    write(
        &setup.home().join("projects").join(key).join("config.json"),
        &json!({"reviewer": {"context": "Never touch infra/prod."}}),
    );
    let request_mark = server.mark();
    let run = setup.tools_run(&["ask", "save the snippet"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);

    let requests = server.requests();
    assert_eq!(server.requests_since(&request_mark).len(), 3);
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let instructions = body["instructions"].as_str().unwrap();
    // The global notes, then the per-project notes, each under its own
    // heading, after the shared instructions.
    let shared = instructions
        .find("The person's notes follow these instructions")
        .unwrap();
    let everywhere = instructions.find("## Notes that hold everywhere").unwrap();
    let global = instructions.find("Our org is acme.").unwrap();
    let project_heading = instructions.find("## Notes for this project").unwrap();
    let project = instructions.find("Never touch infra/prod.").unwrap();
    assert!(
        shared < everywhere
            && everywhere < global
            && global < project_heading
            && project_heading < project,
        "{instructions:?}"
    );
}

/// A foreground `shell` flood of 64 MiB keeps the session's peak RSS growth
/// bounded: the output past 1 MiB goes to the call's artifact file as it
/// arrives (`docs/tools.md`, "Result and output"). Linux only:
/// `docs/performance.md` measures peak RSS on Linux.
#[test]
#[cfg(target_os = "linux")]
fn foreground_output_past_a_mebibyte_keeps_peak_rss_growth_bounded() {
    const FLOOD_KIB: u64 = 64 * 1024;

    let setup = Setup::new_with_started_deadline();
    // Prints the `VmHWM` of its nearest ancestor whose comm is `fiber`.
    let measure = setup.workspace().join("vmhwm.sh");
    fs::write(
        &measure,
        "pid=$$\n\
         while true; do\n\
         comm=$(cat /proc/$pid/comm 2>/dev/null) || exit 1\n\
         if [ \"$comm\" = \"fiber\" ]; then break; fi\n\
         if [ \"$pid\" = \"1\" ]; then exit 1; fi\n\
         pid=$(sed 's/.*) //' /proc/$pid/stat | cut -d' ' -f2)\n\
         done\ngrep VmHWM /proc/$pid/status\n",
    )
    .unwrap();
    let flood = setup.workspace().join("flood.sh");
    fs::write(&flood, format!("yes | head -c {}\n", FLOOD_KIB * 1024)).unwrap();
    let print_command = format!("sh {}", measure.display());
    let flood_command = format!("sh {}", flood.display());
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_before",
            "shell",
            &json!({"command": print_command}),
        )]),
        stream(&[function_call(
            "call_flood",
            "shell",
            &json!({"command": flood_command}),
        )]),
        stream(&[function_call(
            "call_after",
            "shell",
            &json!({"command": print_command}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": print_command}),
            json!({"decision": "allow", "tool": "shell", "prefix": flood_command}),
        ),
    )
    .unwrap();
    let report = || {
        let requests = server
            .requests()
            .iter()
            .enumerate()
            .map(|(index, request)| {
                let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
                let tools = body["tools"]
                    .as_array()
                    .map_or_else(|| "unavailable".to_owned(), |tools| tools.len().to_string());
                let reply = if index < 4 {
                    format!("inferred scripted reply {}", index + 1)
                } else {
                    "inferred: no scripted reply".to_owned()
                };
                format!("  request {}: tools={tools}, reply={reply}", index + 1)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let sessions = log::sessions_dir(&setup.home(), &worktree::project(&setup.workspace()));
        let session = fs::read_dir(sessions)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .find(|entry| entry.path().is_dir())
            .map(|entry| entry.path().join("events.jsonl"));
        let event_report = match session.and_then(|path| fs::read(path).ok()) {
            Some(bytes) => {
                let lines: Vec<Value> = bytes
                    .split(|byte| *byte == b'\n')
                    .filter(|line| !line.is_empty())
                    .filter_map(|line| serde_json::from_slice(line).ok())
                    .collect();
                let start = lines.len().saturating_sub(50);
                let events = lines[start..]
                    .iter()
                    .map(|event| {
                        format!(
                            "  {} turn={} tool_call={} job={}",
                            event["kind"].as_str().unwrap_or("?"),
                            event["turn_id"].as_str().unwrap_or("-"),
                            event["action_id"].as_str().unwrap_or("-"),
                            event["payload"]["job_id"].as_str().unwrap_or("-")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                format!(
                    "events.jsonl: bytes={}, events={}, omitted={}\n{}",
                    bytes.len(),
                    lines.len(),
                    start,
                    events
                )
            }
            None => "events.jsonl: unavailable".to_owned(),
        };
        format!("provider requests:\n{requests}\n{event_report}")
    };
    let run = setup.tools_run_with_report(&["ask", "measure the flood"], None, Some(&report));
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // `tool_call_delta` is ephemeral, and how many the flood fills depends
    // on when it writes, so its count is set aside (`docs/tools.md`,
    // "Progress"). The other kinds keep their exact counts.
    let counted_lines: Vec<Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] != "tool_call_delta")
        .cloned()
        .collect();
    let expected = [
        &SESSION_START[..],
        &FOREGROUND_FIRST_CALL[..],
        &FOREGROUND_NEXT_CALL[..],
        &FOREGROUND_NEXT_CALL[..],
        &FOREGROUND_FINAL_TEXT[..],
    ]
    .concat();
    support::assert_kinds_multiset(
        &counted_lines,
        &expected,
        &[],
        Some("the flood's tool_call_delta count is pacing-dependent (`docs/tools.md`, `Progress`)"),
        support::COUNT_DOC,
    );
    assert_session_order(&run);
    let requests: Vec<&Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    assert_eq!(requests.len(), 3);
    let expected_commands = [
        print_command.as_str(),
        flood_command.as_str(),
        print_command.as_str(),
    ];
    let mut previous_completed = None;
    for (request, expected_command) in requests.iter().zip(expected_commands) {
        assert_eq!(request["payload"]["arguments"]["command"], expected_command);
        let action = &request["action_id"];
        let requested_at = run
            .lines
            .iter()
            .position(|line| line["kind"] == "tool_call_requested" && &line["action_id"] == action)
            .unwrap();
        let resolved_at = run
            .lines
            .iter()
            .position(|line| line["kind"] == "permission_resolved" && &line["action_id"] == action)
            .unwrap();
        let started_at = run
            .lines
            .iter()
            .position(|line| line["kind"] == "tool_call_started" && &line["action_id"] == action)
            .unwrap();
        let completed_at = run
            .lines
            .iter()
            .position(|line| line["kind"] == "tool_call_completed" && &line["action_id"] == action)
            .unwrap();
        assert!(
            requested_at < resolved_at,
            "permission follows the request (`docs/permissions.md`, `The reviewer`)"
        );
        assert!(
            resolved_at < started_at,
            "permission resolves before execution (`docs/permissions.md`, `The reviewer`)"
        );
        assert!(
            started_at < completed_at,
            "the call completes after it starts (`docs/events.md`, `tool_call_completed`)"
        );
        if let Some(previous) = previous_completed {
            assert!(
                previous < requested_at,
                "each result returns before the next call (`docs/loop.md`, `One step`)"
            );
        }
        previous_completed = Some(completed_at);
    }
    assert_text_reply_order(&run);
    let completed: Vec<&Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_completed")
        .collect();
    assert_eq!(completed.len(), 3);
    for completion in &completed {
        assert_eq!(completion["payload"]["status"], "completed");
    }
    let hwm = |completion: &Value| {
        let text = completion["payload"]["content"][0]["text"]
            .as_str()
            .unwrap();
        let line = text
            .lines()
            .find(|line| line.starts_with("VmHWM:"))
            .unwrap();
        line.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    let before = hwm(completed[0]);
    let after = hwm(completed[2]);
    // VmHWM can read lower: update_hiwater_rss() samples approximate per-CPU RSS before drops.
    assert!(before > 0, "{before} {after}");
    // Without the spill the buffer alone is at least 64 MiB.
    // One eighth leaves room for normal buffering but still catches the whole
    // flood if the spill in `docs/tools.md`, "Result and output", is missing.
    let growth_bound = FLOOD_KIB / 8;
    let growth = after.saturating_sub(before);
    assert!(
        peak_rss_growth_within_bound(before, after, growth_bound),
        "peak RSS growth was {growth} KiB (bound {growth_bound} KiB): {before} KiB to {after} KiB"
    );
}

fn peak_rss_growth_within_bound(before: u64, after: u64, bound: u64) -> bool {
    after <= before + bound
}

#[test]
fn peak_rss_growth_bound_is_inclusive() {
    let before = 100;
    let bound = 8;

    assert!(peak_rss_growth_within_bound(
        before,
        before + bound - 1,
        bound
    ));
    assert!(peak_rss_growth_within_bound(before, before + bound, bound));
    assert!(!peak_rss_growth_within_bound(
        before,
        before + bound + 1,
        bound
    ));
}

#[test]
fn a_web_fetch_to_a_prompt_named_host_takes_the_fast_path() {
    known_host_fetch(false);
}

#[test]
fn a_web_fetch_to_a_different_host_is_denied_before_any_request() {
    known_host_fetch(true);
}

fn known_host_fetch(different_host: bool) {
    let setup = Setup::new_with_started_deadline();
    let site = page("text/plain", "known host page");
    let named = format!("{}/doc?q=1", site.url());
    let target = if different_host {
        named.replace("127.0.0.1", "localhost")
    } else {
        named.clone()
    };
    assert_ne!(named == target, different_host);
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_fetch",
            "web_fetch",
            &json!({"url":target}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    let site_mark = site.mark();
    let run = setup.tools_run(&["ask", &format!("read {named}")]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let access = if different_host {
        &KNOWN_FETCH_DENIED[..]
    } else {
        &KNOWN_FETCH_ALLOWED[..]
    };
    let expected = [
        &SESSION_START[..],
        &KNOWN_FETCH_STEP[..],
        access,
        &KNOWN_FETCH_END[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    let completed = completed_call(&run);
    if different_host {
        let resolved = run
            .lines
            .iter()
            .find(|line| line["kind"] == "permission_resolved")
            .unwrap();
        assert_eq!(resolved["payload"]["decided_by"], "no_reviewer");
        assert_eq!(resolved["payload"]["decision"], "deny");
        assert_eq!(completed["payload"]["status"], "denied");
        assert!(site.requests_since(&site_mark).is_empty());
    } else {
        assert_eq!(completed["payload"]["status"], "completed");
        assert!(
            completed["payload"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with("known host page")
        );
        assert_eq!(site.requests_since(&site_mark).len(), 1);
        assert_eq!(site.requests()[0].path, "/doc?q=1");
    }
}

#[test]
fn background_without_timeout_is_stopped_not_timed_out() {
    let setup = Setup::new_with_started_deadline();
    let command = "sleep 600";
    let server = ProviderServer::start_responding(|request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if !text.contains("Started in the background") {
            return stream(&[function_call(
                "call_bg",
                "shell",
                &json!({"command": "sleep 600", "run_in_background": true}),
            )]);
        }
        if text.contains("call_stop") {
            return hello();
        }
        let marker = "Job j_";
        let Some(start) = text.find(marker) else {
            return hello();
        };
        let rest = &text[start + 4..];
        let end = rest
            .find(|c: char| !(c.is_ascii_hexdigit() || c == 'j' || c == '_'))
            .unwrap_or(rest.len());
        let job = rest[..end].to_owned();
        stream(&[function_call(
            "call_stop",
            "jobs",
            &json!({"action": "stop", "job_id": job}),
        )])
    })
    .unwrap();
    setup.provider_with_defaults(&server);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": command})
        ),
    )
    .unwrap();

    let run = setup.tools_run(&["ask", "start a background sleep then stop it"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // The stop needs no permission decision, so the second call has no
    // `permission_resolved`; stopping ends the job in the same step, so
    // there is no `jobs_pending_notified` turn.
    let expected = [
        &SESSION_START[..],
        &BACKGROUND_STOP_FIRST[..],
        &BACKGROUND_STOP_FIRST_END[..],
        &BACKGROUND_STOP_SECOND[..],
        &TEXT_REPLY_EXIT[..],
    ]
    .concat();
    // `job_delta` is ephemeral, and where it lands depends on when the
    // job writes, so the count assertion leaves it out.
    let counted_lines: Vec<Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] != "job_delta")
        .cloned()
        .collect();
    support::assert_kinds_multiset(
        &counted_lines,
        &expected,
        &[],
        Some("job_delta pacing is not promised (`docs/tools.md`, `Progress`)"),
        support::COUNT_DOC,
    );
    assert_session_order(&run);
    assert_call_order(&run);
    assert_text_reply_order(&run);
    let requests: Vec<&Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "tool_call_requested")
        .collect();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["payload"]["name"], "shell");
    assert_eq!(requests[1]["payload"]["name"], "jobs");
    let first_action = &requests[0]["action_id"];
    let second_action = &requests[1]["action_id"];
    let first_complete = run
        .lines
        .iter()
        .position(|line| {
            line["kind"] == "tool_call_completed" && &line["action_id"] == first_action
        })
        .unwrap();
    let second_request = run
        .lines
        .iter()
        .position(|line| {
            line["kind"] == "tool_call_requested" && &line["action_id"] == second_action
        })
        .unwrap();
    assert!(
        first_complete < second_request,
        "the first result precedes the stop call (`docs/loop.md`, `One step`)"
    );
    let second_started = run
        .lines
        .iter()
        .position(|line| line["kind"] == "tool_call_started" && &line["action_id"] == second_action)
        .unwrap();
    let job_completed_at = event_position(&run.lines, "job_completed");
    let second_completed = run
        .lines
        .iter()
        .position(|line| {
            line["kind"] == "tool_call_completed" && &line["action_id"] == second_action
        })
        .unwrap();
    assert!(
        second_started < job_completed_at,
        "the job stops after the stop call starts (`docs/tools.md`, `Background jobs`)"
    );
    assert!(
        job_completed_at < second_completed,
        "the tool result follows the stopped job (`docs/tools.md`, `Background jobs`)"
    );
    let done = run
        .lines
        .iter()
        .find(|line| line["kind"] == "job_completed")
        .unwrap_or_else(|| panic!("no job_completed in {:?}", run.kinds()));
    assert_eq!(done["payload"]["status"], "cancelled", "{done}");
    let body = serde_json::to_string(&run.lines).unwrap();
    assert!(!body.contains("Timed out after"), "{body}");
    assert!(!body.contains("\"timeout\""), "{body}");
    let stopped = run
        .lines
        .iter()
        .find(|line| {
            line["kind"] == "tool_call_completed"
                && line["payload"].get("content").is_some_and(|content| {
                    content.as_array().is_some_and(|parts| {
                        parts.iter().any(|part| {
                            part["text"]
                                .as_str()
                                .is_some_and(|text| text.contains("cancelled"))
                        })
                    })
                })
        })
        .unwrap_or_else(|| panic!("no stop report in {:?}", run.kinds()));
    assert_eq!(stopped["payload"]["status"], "completed", "{stopped}");
}

#[test]
fn zero_timeout_is_rejected_and_starts_nothing() {
    let setup = Setup::new_with_started_deadline();
    let marker = setup.workspace().join("marker");
    let command = format!("touch {}", marker.display());
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_zero",
            "shell",
            &json!({"command": command, "timeout_ms": 0}),
        )]),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": "touch"})
        ),
    )
    .unwrap();

    let run = setup.tools_run(&["ask", "touch the marker with no time"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // The schema check fails the call before permission and before it
    // starts, so there is neither `permission_resolved` nor
    // `tool_call_started`.
    let expected = [
        &SESSION_START[..],
        &ZERO_TIMEOUT_CALL[..],
        &TEXT_REPLY_EXIT[..],
    ]
    .concat();
    support::assert_kinds_multiset(&run.lines, &expected, &[], None, support::COUNT_DOC);
    assert_single_call_order(&run);
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed")
        .unwrap_or_else(|| panic!("no tool_call_completed in {:?}", run.kinds()));
    assert_eq!(completed["payload"]["status"], "failed", "{completed}");
    assert_eq!(
        completed["payload"]["error"]["code"], "invalid_arguments",
        "{completed}"
    );
    // The loop's schema check rejects the 0 before the tool runs, so the
    // model sees the loop's generic minimum line; the hint to leave
    // `timeout_ms` out reaches it through the tool and property
    // descriptions, and direct tool callers get the tool's hinted message
    // (`zero_timeout_is_rejected_with_hint_and_starts_nothing`).
    let message = completed["payload"]["error"]["message"].as_str().unwrap();
    assert!(message.contains("must be at least 1"), "{message}");
    assert!(!marker.exists(), "a rejected call started its command");
    assert!(
        run.lines.iter().all(|line| line["kind"] != "job_started"),
        "a rejected call started a job"
    );
}

/// The model's text of a tool completion: every text part joined.
fn completion_text(completed: &Value) -> String {
    completed["payload"]["content"]
        .as_array()
        .unwrap_or_else(|| panic!("a completion carries content: {completed}"))
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("")
}

/// The job id and log path a detached receipt names.
fn detach_receipt(text: &str) -> (String, PathBuf) {
    let rest = text
        .strip_prefix("Started detached. Job ")
        .unwrap_or_else(|| panic!("a detached receipt: {text}"));
    let (job_id, rest) = rest
        .split_once(". Output: ")
        .unwrap_or_else(|| panic!("a detached receipt names its output: {text}"));
    let suffix = format!(". Stop it with `jobs stop {job_id}`.\n");
    let path = rest
        .strip_suffix(&suffix)
        .unwrap_or_else(|| panic!("a detached receipt ends: {text}"));
    (job_id.to_owned(), PathBuf::from(path))
}

#[test]
fn a_detached_call_reaches_the_reviewer_even_when_a_standing_allow_covers_shell() {
    let setup = Setup::new_with_started_deadline();
    let marker = setup.workspace().join("detached-marker");
    let script = setup.workspace().join("detach-allow.sh");
    fs::write(&script, format!("touch {}\necho ran\n", marker.display())).unwrap();
    let command = format!("sh {}", script.display());
    let arguments = json!({"command": command, "detach": true});
    // A standing rule allows the exact command, as
    // `a_background_shell_job_is_waited_for_before_ask_exits` does.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": command})
        ),
    )
    .unwrap();

    // Without a reviewer the call is denied: a standing allow never covers
    // a process that outlives the session.
    let server = ProviderServer::start([
        stream(&[function_call("detached_1", "shell", &arguments)]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    let watchdog = Watchdog::matching(script.to_str().unwrap());
    let run = setup.tools_run(&["ask", "start the detached command"]);
    watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        !run.kinds().contains(&"tool_call_started"),
        "a denied call never starts"
    );
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["decided_by"], "no_reviewer");
    assert_ne!(resolved["payload"]["decided_by"], "standing_rule");
    assert_eq!(completed_call(&run)["payload"]["status"], "denied");
    assert!(!marker.exists(), "the denied call never ran");
    assert!(
        !setup.home().join("detached").exists(),
        "a call that never ran writes no log"
    );

    // With a reviewer that allows, the same call runs, decided by the reviewer.
    let server = ProviderServer::start([
        stream(&[function_call("detached_2", "shell", &arguments)]),
        text_reply("allow"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);
    let watchdog = Watchdog::matching(script.to_str().unwrap());
    let run = setup.tools_run(&["ask", "start the detached command again"]);
    watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let resolved = run
        .lines
        .iter()
        .find(|line| line["kind"] == "permission_resolved")
        .unwrap();
    assert_eq!(resolved["payload"]["decision"], "allow");
    assert_eq!(resolved["payload"]["decided_by"], "reviewer");
    let started = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_started")
        .unwrap();
    assert_eq!(started["payload"]["always_reviewed"], json!(true));
    assert!(
        started["payload"].get("confined").is_none(),
        "a detached call is reviewed as an unconfined call"
    );
    let done = completed_call(&run);
    assert_eq!(done["payload"]["status"], "completed");
    let marker_wait = marker.clone();
    fakes::wait_until(
        "the detached command touched its marker",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || marker_wait.exists(),
    );
    assert!(marker.exists(), "the reviewed call ran");
    let (job_id, log) = detach_receipt(&completion_text(done));
    assert!(job_id.starts_with("j_"), "the receipt names the job id");
    let starts: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "job_started")
        .collect();
    assert_eq!(starts.len(), 1, "the detached launch writes one start row");
    assert_eq!(starts[0]["payload"]["job_id"], job_id);
    assert_eq!(starts[0]["payload"]["kind"], "detached");
    assert!(
        !run.kinds().contains(&"job_completed"),
        "a detached end does not wake the session"
    );
    let logs: Vec<PathBuf> = fs::read_dir(setup.home().join("detached"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(logs, vec![log.clone()], "one call writes one log");
    let log_wait = log.clone();
    fakes::wait_until(
        "the detached command wrote its log",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || fs::read_to_string(&log_wait).is_ok_and(|text| text == "ran\n"),
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), "ran\n");
}

#[test]
fn detached_jobs_stop_and_owned_pid_kill_do_not_reach_the_reviewer() {
    let setup = Setup::new_with_started_deadline();
    let first_pid = setup.workspace().join("detached-first-pid");
    let second_pid = setup.workspace().join("detached-second-pid");
    let first_command = format!("echo $$ > {}; exec sleep 60", first_pid.display());
    let second_command = format!("echo $$ > {}; exec sleep 60", second_pid.display());
    let first_script = first_command.clone();
    let second_script = second_command.clone();
    let stage = std::sync::atomic::AtomicUsize::new(0);
    let server = ProviderServer::start_responding(move |request| {
        let body = String::from_utf8_lossy(&request.body);
        if body.contains("You review one tool call") {
            return text_reply("allow");
        }
        match stage.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => stream(&[function_call(
                "detached_first",
                "shell",
                &json!({"command": first_command, "detach": true}),
            )]),
            1 => stream(&[function_call(
                "detached_second",
                "shell",
                &json!({"command": second_command, "detach": true}),
            )]),
            2 => {
                let first_pid_wait = first_pid.clone();
                fakes::wait_until(
                    "the detached process wrote its pid",
                    Deadline::after(fakes::MUST_SUCCEED_WITHIN),
                    move || first_pid_wait.exists(),
                );
                let pid = fs::read_to_string(&first_pid).unwrap();
                stream(&[function_call(
                    "kill_owned_detached_pid",
                    "shell",
                    &json!({"command": format!("kill {}", pid.trim())}),
                )])
            }
            3 => {
                let job = body
                    .rfind("Started detached. Job ")
                    .and_then(|at| body[at + "Started detached. Job ".len()..].split_once('.'))
                    .map(|(job, _)| job.trim().to_owned())
                    .unwrap_or_else(|| panic!("the second detached receipt is in the model input"));
                stream(&[function_call(
                    "stop_detached_job",
                    "jobs",
                    &json!({"action": "stop", "job_id": job}),
                )])
            }
            _ => hello(),
        }
    })
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);
    let first_watchdog = Watchdog::matching(&first_script);
    let second_watchdog = Watchdog::matching(&second_script);
    let run = setup.tools_run(&[
        "ask",
        "launch two detached jobs, kill one, and stop the other",
    ]);
    first_watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
    second_watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|request| String::from_utf8_lossy(&request.body)
                .contains("You review one tool call"))
            .count(),
        2,
        "only the two detached launches reach the reviewer"
    );
    assert!(run.kinds().contains(&"job_started"));
    assert!(run.kinds().contains(&"tool_call_completed"));
}

#[test]
fn a_detached_command_outlives_the_session_and_the_receipt_names_its_job_and_log() {
    let setup = Setup::new_with_started_deadline();
    let ready = fakes::children::Ready::new(&setup.workspace());
    let script = setup.workspace().join("detach-survive.sh");
    fs::write(
        &script,
        format!(
            "echo first\necho $$ > {}\nexec sleep 60\n",
            ready.path().display()
        ),
    )
    .unwrap();
    let command = format!("sh {}", script.display());
    let server = ProviderServer::start([
        stream(&[function_call(
            "detached_1",
            "shell",
            &json!({"command": command, "detach": true}),
        )]),
        text_reply("allow"),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);
    let watchdog = Watchdog::matching(script.to_str().unwrap());
    let run = setup.tools_run(&["ask", "start the detached command"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    // The run itself proves the detached child holds no pipe fiber waits
    // on: `run` returns only after fiber's own group emptied.
    let done = completed_call(&run);
    assert_eq!(done["payload"]["status"], "completed");
    let (job_id, log) = detach_receipt(&completion_text(done));
    let pgid = ready.wait(Deadline::after(fakes::MUST_SUCCEED_WITHIN))[0];
    assert!(
        fakes::group_alive(pgid),
        "the detached command is still alive after its session shut down"
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), "first\n");
    let starts: Vec<_> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "job_started")
        .collect();
    assert_eq!(starts.len(), 1, "the detached launch writes one start row");
    assert_eq!(starts[0]["payload"]["job_id"], job_id);
    assert_eq!(starts[0]["payload"]["pgid"], pgid);
    assert_eq!(starts[0]["payload"]["kind"], "detached");
    assert!(
        !run.kinds().contains(&"job_completed"),
        "a detached call sends no completion notice"
    );
    assert!(fakes::kill_group(pgid, "KILL").unwrap());
    assert!(
        fakes::group_empties(pgid, Deadline::after(fakes::MUST_SUCCEED_WITHIN)),
        "the group empties once the reaper thread reaps the child"
    );
    watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

#[test]
fn a_timeouts_receipt_names_the_process_group() {
    let setup = Setup::new_with_started_deadline();
    let script = setup.workspace().join("detach-timeout.sh");
    fs::write(&script, "sleep 60\n").unwrap();
    let command = format!("sh {}", script.display());
    let server = ProviderServer::start([
        stream(&[function_call(
            "timeout_1",
            "shell",
            &json!({"command": command, "timeout_ms": 1}),
        )]),
        hello(),
    ])
    .unwrap();
    setup.provider_with_defaults(&server);
    // A standing rule allows the command; no reviewer is configured.
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": command})
        ),
    )
    .unwrap();
    let watchdog = Watchdog::matching(script.to_str().unwrap());
    // The 1 ms deadline fires at once under the product's own clock; the
    // run's wall deadline is the guard, and the test waits on no timer.
    let run = setup.tools_run(&["ask", "run the slow command"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let done = completed_call(&run);
    assert_eq!(done["payload"]["status"], "failed");
    assert_eq!(done["payload"]["error"]["code"], "timeout");
    let text = completion_text(done);
    assert!(
        text.contains("Fiber stopped the whole process group."),
        "the timeout's receipt names the group: {text}"
    );
    watchdog.stand_down(Deadline::after(fakes::MUST_SUCCEED_WITHIN));
}

/// The text of a named tool's completed call, matched through its action.
fn named_result(run: &StdoutRun, name: &str) -> String {
    let call = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == name)
        .unwrap_or_else(|| panic!("tool call {name:?} was not requested"));
    let action = &call["action_id"];
    let completed = run
        .lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == *action)
        .expect("tool call completed");
    completion_text(completed)
}

/// Runs one background command with a 1 ms timeout and returns the text of
/// its `jobs wait` completion: the 1 ms deadline fires at once under the
/// product's own clock, and the wait's bound is the run's wall-deadline
/// guard, so the test waits on no timer. A command of more than one part
/// names no subject, so no standing rule can match it (`docs/permissions.md`,
/// "What a rule matches"): the session's reviewer allows it instead, as a
/// first-stage `allow` does.
fn waited_timeout_text(command: &'static str, watchdog: &str) -> String {
    let setup = Setup::new_with_started_deadline();
    let server = ProviderServer::start_responding(move |request: &fakes::Request| {
        let text = String::from_utf8_lossy(&request.body);
        if text.contains("You review one tool call") {
            return text_reply("allow");
        }
        if !text.contains("Started in the background") {
            return stream(&[function_call(
                "call_bg",
                "shell",
                &json!({"command": command, "run_in_background": true, "timeout_ms": 1}),
            )]);
        }
        if text.contains("call_wait") {
            return hello();
        }
        let marker = "Job j_";
        let Some(start) = text.find(marker) else {
            return hello();
        };
        let rest = &text[start + 4..];
        let end = rest
            .find(|c: char| !(c.is_ascii_hexdigit() || c == 'j' || c == '_'))
            .unwrap_or(rest.len());
        let job = rest[..end].to_owned();
        stream(&[function_call(
            "call_wait",
            "jobs",
            &json!({"action": "wait", "job_id": job, "timeout_ms": 30000}),
        )])
    })
    .unwrap();
    setup.provider_with_defaults(&server);
    with_reviewer(&setup);
    let _guard = Watchdog::matching(watchdog);
    let run = setup.tools_run(&["ask", "start the slow command and wait for it"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    named_result(&run, "jobs")
}

#[test]
fn a_moved_pipeline_timeout_names_the_held_output_loss() {
    // `sleep 601` is unique to this test, so the watchdog guard matches no
    // other test's process.
    let waited = waited_timeout_text("sh -c 'echo done; sleep 601' | tail -n 1", "sleep 601");
    assert!(
        waited.contains(
            "A pipeline stage that prints only when it exits (such as `| tail`) lost its output at the stop; rerun without it, or with `run_in_background`."
        ),
        "the wait carries the full pipe sentence (loss and remedy): {waited}"
    );
}

#[test]
fn a_timeout_without_a_pipe_keeps_todays_notice() {
    // `sleep 602` is unique to this test, so the watchdog guard matches no
    // other test's process (`sleep 60` would also match `sleep 600`).
    let waited = waited_timeout_text("sleep 602", "sleep 602");
    assert!(
        waited.contains(
            "Timed out after 1 ms; Fiber stopped the whole process group. \
             To keep a long-running process such as a server, start it with `run_in_background` and no timeout, or with `detach`."
        ),
        "a command with no pipe keeps today's notice byte for byte: {waited}"
    );
    assert!(
        !waited.contains("lost its output"),
        "a command with no pipe names no held output: {waited}"
    );
}
