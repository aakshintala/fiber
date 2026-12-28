//! Binary-level tests of Fiber's own `web_search` over an installed search
//! backend (`docs/tools.md`, "Fiber's own, over a backend";
//! `docs/testing.md`, "Levels"): the built `fiber` runs in its own process
//! group with its own `FIBER_HOME`, holding an ordinary provider whose base
//! URL is the fake server, and the backend extensions under test.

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
use std::sync::mpsc;
use std::thread;

use fakes::{ProviderServer, Response, Watchdog};
use serde_json::{Value, json};
use support::{
    Run, Setup, function_call, hello_single_delta as hello, outputs_sent, stream, write_json,
};

fn run_from(output: Output) -> Run {
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines = stdout
        .lines()
        .filter(|line| !line.contains(r#""kind":"session_status""#))
        .map(|line| serde_json::from_str(line).unwrap_or(Value::Null))
        .collect();
    Run {
        code: output.status.code(),
        lines,
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

trait RunExt: Sized {
    fn payload(&self, kind: &str) -> &Value;
    fn sent_tool(&self, name: &str) -> &Value;
    fn notices(&self) -> Vec<(String, String)>;
    fn session_dir(&self, setup: &Setup) -> PathBuf;
}

impl RunExt for Run {
    fn payload(&self, kind: &str) -> &Value {
        &self
            .lines
            .iter()
            .find(|line| line["kind"] == kind)
            .unwrap_or_else(|| panic!("no {kind} line"))["payload"]
    }

    /// `preamble_built`'s row for the tool `name`.
    fn sent_tool(&self, name: &str) -> &Value {
        self.payload("preamble_built")["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("no tool {name} in preamble_built"))
    }

    /// Each notice's code and message.
    fn notices(&self) -> Vec<(String, String)> {
        self.all("notice")
            .iter()
            .map(|line| {
                (
                    line["payload"]["code"].as_str().unwrap().to_owned(),
                    line["payload"]["message"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    /// The session's directory, from its id.
    fn session_dir(&self, setup: &Setup) -> PathBuf {
        let workspace = fs::canonicalize(setup.workspace()).unwrap();
        let key = log::project_key(&workspace);
        setup
            .home()
            .join("projects")
            .join(key)
            .join("sessions")
            .join(self.session_id())
    }
}

/// Runs `fiber` with `args` in the workspace, in its own process group,
/// and waits for it under the test's deadline.
#[track_caller]
fn run_fiber(setup: &Setup, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut command = setup.fiber(args);
    command.envs(env.iter().copied());
    command.current_dir(setup.workspace());
    let child = command.spawn().unwrap();
    let group = child.id();
    let watchdog = Watchdog::group(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()).unwrap());
    let output = match setup.deadline.recv(&finished) {
        Ok(output) => output.unwrap(),
        Err(_) => support::expired(setup.deadline, group, &finished, "`fiber` to exit"),
    };
    assert!(
        !fakes::group_alive(group),
        "`fiber` left a process in its group behind"
    );
    watchdog.stand_down(setup.deadline.cleanup_phase());
    run_from(output)
}

/// Runs `fiber ask <prompt>` and asserts it exits 0.
#[track_caller]
fn ask(setup: &Setup, prompt: &str) -> Run {
    let run = run_fiber(setup, &["ask", prompt], &[]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    run
}

/// A server whose model makes `calls` in one step, then answers `Hello.`.
fn calling(calls: &[Value]) -> ProviderServer {
    ProviderServer::start([stream(calls), hello()]).unwrap()
}

/// The request `index`'s `tools`.
fn sent_tools(server: &ProviderServer, index: usize) -> Vec<Value> {
    let request: Value = serde_json::from_slice(&server.requests()[index].body).unwrap();
    request["tools"].as_array().unwrap().clone()
}

/// A search backend fixture: `fiber.test/<short>` registers `backend`,
/// whose one result carries `prefix` in its title and echoes the call's
/// argument as its snippet.
fn echo_backend(backend: &str, prefix: &str) -> String {
    format!(
        "fiber.search_backend(\"{backend}\", {{ timeout = 10000, run = function(arg) \
           return {{ {{ title = \"{prefix} 1\", url = \"https://example.com/1\", \
           snippet = json.encode(arg) }} }} end }})\n"
    )
}

/// Installs one echo backend; its search takes the network fast path.
fn echo_setup(short: &str, backend: &str, prefix: &str, setup: &Setup) {
    setup.lua(short, &echo_backend(backend, prefix));
}

/// Overwrites the session's `config.json` with `model` and `web_search`.
fn write_config(setup: &Setup, config: &Value) {
    fs::write(setup.home().join("config.json"), config.to_string()).unwrap();
}

const COUNT_DOC: &str = r#"`docs/testing.md`, "Event streams": - the event kinds as a set with counts, so a duplicated or missing event fails"#;

const SEARCH_CALL_START: &[&str] = &[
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
const SEARCH_CALL_MIDDLE: &[&str] = &[
    "assistant_message_completed",
    "tool_call_started",
    "tool_call_completed",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const SEARCH_CALL_END: &[&str] = &["fiber_exited"];

const HELLO_REPLY_START: &[&str] = &[
    "preamble_built",
    "opening_message",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
    "turn_completed",
];
const HELLO_REPLY_END: &[&str] = &["fiber_exited"];

const RESUMED_HELLO_START: &[&str] = &[
    "fiber_started",
    "extensions_loaded",
    "preamble_built",
    "turn_started",
    "step_started",
    "assistant_message_started",
    "assistant_message_delta",
    "text_completed",
    "usage_recorded",
    "assistant_message_completed",
];
const RESUMED_HELLO_END: &[&str] = &["turn_completed", "fiber_exited"];

/// Checks only documented session-order positions.
#[track_caller]
fn assert_session_order(kinds: &[impl AsRef<str>]) {
    let position = |kind: &str| kinds.iter().position(|actual| actual.as_ref() == kind);
    let session_started = position("session_started");
    if let Some(session_started) = session_started {
        assert_eq!(
            session_started, 0,
            "`session_started` must be first (`docs/events.md`, \"`session_started`\")"
        );
    }
    if let Some(fiber_exited) = position("fiber_exited") {
        assert_eq!(
            fiber_exited,
            kinds.len() - 1,
            r#"`fiber_exited` must be last (`docs/events.md`, "`fiber_exited`")"#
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
                    "`{kind}` must precede `preamble_built` (`docs/events.md`, \"`preamble_built`\")"
                );
            }
        }
    }
}

#[test]
fn session_order_asserts_documented_positions() {
    assert_session_order(&[
        "session_started",
        "fiber_started",
        "preamble_built",
        "fiber_exited",
    ]);
    for invalid in [
        vec![
            "fiber_started",
            "session_started",
            "preamble_built",
            "fiber_exited",
        ],
        vec![
            "session_started",
            "fiber_started",
            "preamble_built",
            "fiber_exited",
            "turn_completed",
        ],
        vec![
            "session_started",
            "preamble_built",
            "fiber_started",
            "fiber_exited",
        ],
    ] {
        assert!(std::panic::catch_unwind(|| assert_session_order(&invalid)).is_err());
    }
}

/// The complete event kinds of a run whose model calls `web_search` once
/// (allowed by the network fast path) then
/// answers `Hello.`: one `assistant_message_delta`, as this file's `hello`
/// streams one text fragment.
fn search_call_kinds() -> Vec<&'static str> {
    [SEARCH_CALL_START, SEARCH_CALL_MIDDLE, SEARCH_CALL_END].concat()
}

/// The complete event kinds of a run whose only reply is `hello`, with
/// `extra` notices between `extensions_loaded` and `preamble_built`.
fn hello_kinds(extra: &[&'static str]) -> Vec<&'static str> {
    let mut kinds = vec!["session_started", "fiber_started", "extensions_loaded"];
    kinds.extend(extra.iter().copied());
    kinds.extend([HELLO_REPLY_START, HELLO_REPLY_END].concat());
    kinds
}

/// The complete event kinds of a resumed run whose only reply is `hello`:
/// no `session_started` and no `opening_message`, as the log holds both.
fn resumed_hello_kinds() -> Vec<&'static str> {
    [RESUMED_HELLO_START, RESUMED_HELLO_END].concat()
}

/// Asserts two strings hold the same bytes, reporting only the lengths
/// and the first differing offset: both sides can be tens of kilobytes,
/// which `assert_eq!` would print whole into the CI log
/// (`docs/testing.md`, "What a test asserts").
fn assert_str_eq(expected: &str, actual: &str, what: &str) {
    let offset = expected
        .bytes()
        .zip(actual.bytes())
        .position(|(a, b)| a != b);
    let same = expected.len() == actual.len() && offset.is_none();
    assert!(
        same,
        "{what}: lengths {} vs {}, first difference at {}",
        expected.len(),
        actual.len(),
        offset.unwrap_or(expected.len().min(actual.len()))
    );
}

#[test]
fn one_backend_runs_the_search_and_writes_its_results() {
    let setup = Setup::new_with_fm_root();
    let server = calling(&[function_call(
        "call_search",
        "web_search",
        &json!({"query": "rust", "allowed_domains": ["rust-lang.org"]}),
    )]);
    setup.provider(&server);
    echo_setup("searcher", "brave", "T", &setup);
    let run = ask(&setup, "search the web for rust");
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &search_call_kinds(), &[], None, COUNT_DOC);
    assert_session_order(&kinds);

    let tools = sent_tools(&server, 0);
    let declared = tools
        .iter()
        .find(|tool| tool["name"] == "web_search")
        .expect("a web_search function in the request");
    assert_eq!(declared["type"], "function");
    assert_eq!(
        declared["parameters"]["properties"]["query"]["minLength"],
        json!(1)
    );
    assert_eq!(
        declared["parameters"]["required"],
        json!(["query"]),
        "the backend schema"
    );
    assert!(
        tools.iter().all(|tool| tool["type"] != "web_search"),
        "no hosted search: {tools:?}"
    );
    let row = run.sent_tool("web_search");
    assert_eq!(row["registered_by"], "builtin");
    let completed = run.payload("tool_call_completed");
    assert_eq!(completed["status"], "completed");
    let rendered = "1. T 1\nhttps://example.com/1\n{\"allowed_domains\":[\"rust-lang.org\"],\"query\":\"rust\"}";
    assert_eq!(
        completed["content"],
        json!([{"type": "text", "text": rendered}])
    );
    assert_eq!(outputs_sent(&server), [rendered]);
}

#[test]
fn a_hosted_search_stands_over_an_installed_backend() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    install_hosted_model(&setup, &server);
    setup.lua("searcher", &echo_backend("brave", "T"));
    let run = ask(&setup, "search the web for rust");
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &hello_kinds(&[]), &[], None, COUNT_DOC);
    assert_session_order(&kinds);

    let tools = sent_tools(&server, 0);
    assert!(
        tools.contains(&json!({"type": "web_search"})),
        "the hosted search is sent: {tools:?}"
    );
    assert!(
        tools
            .iter()
            .all(|tool| tool.get("name").is_none_or(|name| name != "web_search")),
        "no web_search function: {tools:?}"
    );
    let row = run.sent_tool("web_search");
    assert_eq!(row["definition"], json!({"type": "web_search"}));
}

/// Installs a provider `fake` with `r` on `openai-responses` declaring the
/// hosted search `web_search`, and makes it the configured model.
fn install_hosted_model(setup: &Setup, server: &ProviderServer) {
    let source = setup.root.path().join("src");
    write_json(
        &source.join("extension.json"),
        &json!({"name": "fake", "version": "v0.0.0", "fiber": "0.0.0", "api": 1, "providers": {"fake": [format!("{}/v1", server.url())]}}),
    );
    write_json(
        &source.join("providers/fake.json"),
        &json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models": [{"id": "r", "protocol": "openai-responses",
                        "base_url": format!("{}/v1", server.url()),
                        "context_window": 100000, "web_search": "web_search"}],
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
    write_json(
        &setup.home().join("config.json"),
        &json!({"model": "fake/r"}),
    );
}

#[test]
fn two_backends_with_no_setting_declare_nothing_and_name_the_setting() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    setup.lua("one", &echo_backend("one", "one"));
    setup.lua("two", &echo_backend("two", "two"));
    let run = ask(&setup, "search the web for rust");
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &hello_kinds(&["notice"]), &[], None, COUNT_DOC);
    assert_session_order(&kinds);

    let tools = sent_tools(&server, 0);
    assert!(
        tools
            .iter()
            .all(|tool| tool.get("name").is_none_or(|name| name != "web_search")),
        "no web_search is declared: {tools:?}"
    );
    let notices = run.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "web_search_unavailable");
    assert!(
        notices[0].1.contains("web_search.backend"),
        "{}",
        notices[0].1
    );
}

#[test]
fn two_backends_with_the_setting_run_the_named_one() {
    let setup = Setup::new_with_fm_root();
    let server = calling(&[function_call(
        "call_search",
        "web_search",
        &json!({"query": "rust"}),
    )]);
    setup.provider(&server);
    setup.lua("one", &echo_backend("one", "one"));
    setup.lua("two", &echo_backend("two", "two"));
    write_config(
        &setup,
        &json!({"model": "fake/m", "web_search": {"backend": "two"}}),
    );
    let run = ask(&setup, "search the web for rust");
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &search_call_kinds(), &[], None, COUNT_DOC);
    assert_session_order(&kinds);

    let completed = run.payload("tool_call_completed");
    assert_eq!(completed["status"], "completed");
    let text = completed["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("1. two 1\n"),
        "the named backend ran: {text}"
    );
}

#[test]
fn a_setting_naming_a_missing_backend_declares_nothing_and_names_it() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([hello()]).unwrap();
    setup.provider(&server);
    setup.lua("searcher", &echo_backend("brave", "T"));
    write_config(
        &setup,
        &json!({"model": "fake/m", "web_search": {"backend": "missing"}}),
    );
    let run = ask(&setup, "search the web for rust");
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &hello_kinds(&["notice"]), &[], None, COUNT_DOC);
    assert_session_order(&kinds);

    let tools = sent_tools(&server, 0);
    assert!(
        tools
            .iter()
            .all(|tool| tool.get("name").is_none_or(|name| name != "web_search")),
        "no web_search is declared: {tools:?}"
    );
    let notices = run.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "web_search_unavailable");
    assert!(notices[0].1.contains("missing"), "{}", notices[0].1);
}

#[test]
fn a_backend_past_its_timeout_fails_and_the_turn_ends() {
    let setup = Setup::new_with_fm_root();
    let server = calling(&[function_call(
        "call_search",
        "web_search",
        &json!({"query": "rust"}),
    )]);
    setup.provider(&server);
    setup.lua(
        "searcher",
        "fiber.search_backend(\"brave\", { timeout = 50, run = function() while true do end end })\n",
    );
    let run = ask(&setup, "search the web for rust");
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &search_call_kinds(), &[], None, COUNT_DOC);
    assert_session_order(&kinds);

    let completed = run.payload("tool_call_completed");
    assert_eq!(completed["status"], "failed");
    assert_eq!(completed["error"]["code"], "timeout");
}

#[test]
fn a_result_past_the_default_cap_is_cut_to_its_start() {
    let setup = Setup::new_with_fm_root();
    let server = calling(&[function_call(
        "call_search",
        "web_search",
        &json!({"query": "rust"}),
    )]);
    setup.provider(&server);
    setup.lua(
        "searcher",
        "fiber.search_backend(\"brave\", { timeout = 10000, run = function() \
           local results = {} \
           for i = 1, 200 do \
             results[i] = { title = \"T \" .. i, url = \"https://example.com/\" .. i, \
             snippet = string.rep(\"s\", 200) } \
           end \
           return results end })\n",
    );
    let run = ask(&setup, "search the web for rust");
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &search_call_kinds(), &[], None, COUNT_DOC);
    assert_session_order(&kinds);

    let mut full = String::new();
    for i in 1..=200 {
        if i > 1 {
            full.push_str("\n\n");
        }
        full.push_str(&format!(
            "{i}. T {i}\nhttps://example.com/{i}\n{}",
            "s".repeat(200)
        ));
    }
    assert!(full.len() > 16_384, "the result passes the default cap");
    let completed = run.payload("tool_call_completed");
    assert_eq!(completed["status"], "completed");
    let completed_line = run.all("tool_call_completed");
    assert_eq!(completed_line.len(), 1);
    let action = completed_line[0]["action_id"].as_str().unwrap();
    let artifact = format!("artifacts/{action}.txt");
    assert_eq!(completed["artifact"], artifact.as_str());
    let dir = run.session_dir(&setup);
    let path = dir.join(&artifact);
    assert_str_eq(
        &full,
        &fs::read_to_string(&path).unwrap(),
        "the artifact holds the whole result",
    );
    assert_str_eq(
        &format!(
            "{}\n[{} bytes cut. The full output is in {}; read it with `read`.]",
            &full[..16_384],
            full.len() - 16_384,
            path.display()
        ),
        completed["content"][0]["text"].as_str().unwrap(),
        "the completed content keeps the start",
    );
}

#[test]
fn a_resumed_session_lists_the_backend_search() {
    let setup = Setup::new_with_fm_root();
    let server = ProviderServer::start([
        stream(&[function_call(
            "call_search",
            "web_search",
            &json!({"query": "rust"}),
        )]),
        hello(),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    echo_setup("searcher", "brave", "T", &setup);
    let first = ask(&setup, "search the web for rust");
    let first_kinds = first.kinds();
    support::assert_kinds_multiset(&first_kinds, &search_call_kinds(), &[], None, COUNT_DOC);
    assert_session_order(&first_kinds);
    let id = first.session_id().to_owned();

    let second = run_fiber(&setup, &["ask", "--resume", &id, "two"], &[]);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);
    let second_kinds = second.kinds();
    support::assert_kinds_multiset(&second_kinds, &resumed_hello_kinds(), &[], None, COUNT_DOC);
    assert_session_order(&second_kinds);
    let row = second.sent_tool("web_search");
    assert_eq!(row["registered_by"], "builtin");
}

fn result_page() -> ProviderServer {
    ProviderServer::start([fakes::Response {
        status: 200,
        headers: vec![("content-type".into(), "text/plain".into())],
        body: b"search result page".to_vec(),
        drop_connection: false,
        stall: false,
    }])
    .unwrap()
}

#[test]
fn backend_search_surfaces_a_host_for_the_next_fetch_without_review() {
    let setup = Setup::new_with_fm_root();
    let site = result_page();
    let url = format!("{}/doc", site.url());
    let server = ProviderServer::start([
        stream(&[function_call(
            "search",
            "web_search",
            &json!({"query":"rust"}),
        )]),
        stream(&[function_call("fetch", "web_fetch", &json!({"url":url}))]),
        hello(),
    ])
    .unwrap();
    setup.provider(&server);
    setup.lua(
        "searcher",
        &echo_backend("brave", "T").replace("https://example.com/1", &url),
    );
    let site_mark = site.mark();
    let run = ask(&setup, "search the web then read the result");
    let mut expected = search_call_kinds();
    expected.splice(
        13..13,
        [
            "step_started",
            "assistant_message_started",
            "tool_call_requested",
            "usage_recorded",
            "assistant_message_completed",
            "tool_call_started",
            "tool_call_completed",
        ],
    );
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &expected, &[], None, COUNT_DOC);
    assert_session_order(&kinds);
    let results = run.all("tool_call_completed");
    assert_eq!(results[0]["payload"]["hosts_surfaced"], json!([url]));
    assert_eq!(results[1]["payload"]["status"], "completed");
    assert_eq!(site.requests_since(&site_mark).len(), 1);
    assert_eq!(site.requests()[0].path, "/doc");
}

#[test]
fn hosted_search_surfaces_a_host_before_a_fetch_in_the_same_reply() {
    let setup = Setup::new_with_fm_root();
    let site = result_page();
    let url = format!("{}/doc", site.url());
    let hosted = json!({"type":"response.output_item.done", "item":{"type":"web_search_call", "id":"ws_search", "status":"completed", "action":{"type":"search", "query":"rust", "sources":[{"url":url}]}}});
    let server = ProviderServer::start([
        stream(&[
            hosted,
            function_call("fetch", "web_fetch", &json!({"url":url})),
        ]),
        hello(),
    ])
    .unwrap();
    install_hosted_model(&setup, &server);
    let site_mark = site.mark();
    let run = ask(&setup, "search the web then read the result");
    let mut expected = search_call_kinds();
    expected.splice(
        8..8,
        [
            "tool_call_requested",
            "tool_call_started",
            "tool_call_completed",
        ],
    );
    let kinds = run.kinds();
    support::assert_kinds_multiset(&kinds, &expected, &[], None, COUNT_DOC);
    assert_session_order(&kinds);
    let results = run.all("tool_call_completed");
    assert_eq!(results[0]["payload"]["hosts_surfaced"], json!([url]));
    assert_eq!(results[1]["payload"]["status"], "completed");
    assert_eq!(site.requests_since(&site_mark).len(), 1);
    assert_eq!(site.requests()[0].path, "/doc");
}

#[test]
fn web_search_offered_after_anthropic_discovery() {
    discovered_package_search_is_sent(
        "anthropic",
        include_str!("../../../../providers/anthropic/providers/anthropic.json"),
        "web_search_20250305",
    );
}

#[test]
fn web_search_offered_after_openai_discovery() {
    discovered_package_search_is_sent(
        "openai",
        include_str!("../../../../providers/openai/providers/openai.json"),
        "web_search",
    );
}

#[test]
fn web_search_offered_after_gemini_discovery() {
    discovered_package_search_is_sent(
        "gemini",
        include_str!("../../../../providers/gemini/providers/gemini.json"),
        "google_search",
    );
}

#[test]
fn web_search_offered_after_muse_discovery() {
    discovered_package_search_is_sent(
        "muse",
        include_str!("../../../../providers/muse/providers/muse.json"),
        "web_search",
    );
}

#[test]
fn web_search_offered_after_openrouter_discovery() {
    openrouter_discovered_search_is_sent();
}

fn openrouter_discovered_search_is_sent() {
    let setup = Setup::without_provider();
    let searchable_id = "anthropic/claude-sonnet-5.5";
    let unmarked_id = "z-ai/glm-5.3-flash";
    let empty_price_id = "tencent/hy-mt2-7b";
    let listing = json!({
        "data": [
            {
                "id": searchable_id,
                "name": "Anthropic: Claude Sonnet 5.5",
                "context_length": 1000000,
                "top_provider": {"max_completion_tokens": 128000},
                "architecture": {"input_modalities": ["text", "image"]},
                "pricing": {
                    "prompt": "0.000002",
                    "completion": "0.00001",
                    "web_search": "0.01"
                },
                "supported_parameters": ["tools"]
            },
            {
                "id": unmarked_id,
                "name": "Z.ai: GLM 5.3 Flash",
                "supported_parameters": ["tools"],
                "pricing": {"prompt": "0.00000015", "completion": "0.0000005"}
            },
            {
                "id": empty_price_id,
                "name": "Tencent: Hy-MT2-7B",
                "supported_parameters": ["tools"],
                "pricing": {"web_search": ""}
            }
        ]
    });
    let rejected = Response::status(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"captured by the test"}}"#,
    );
    let server = ProviderServer::start([
        Response::status(200, listing.to_string()),
        rejected.clone(),
        rejected.clone(),
        rejected,
    ])
    .unwrap();
    let source = setup.root.path().join("pkg-openrouter");
    support::package::copy_package(
        "openrouter",
        &source,
        "https://openrouter.ai",
        &server.url(),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    // The last model call here fails and is retried: back off in
    // milliseconds, not 2, 4 and 8 seconds.
    write_config(
        &setup,
        &json!({"model_lists": {"models_dev": false}, "retry": {"initial_delay_ms": 1}}),
    );

    let listed = support::run_to_exit(
        setup.deadline,
        "`fiber models --json` to exit",
        setup.fiber(&["models", "--json"]),
    );
    assert_eq!(
        listed.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let search_cases = [
        (searchable_id, true),
        (unmarked_id, false),
        (empty_price_id, false),
    ];
    for (id, should_offer_search) in search_cases {
        let reference = format!("openrouter/{id}");
        let run = run_fiber(
            &setup,
            &["ask", "--model", &reference, "hi"],
            &[("OPENROUTER_API_KEY", "test-key")],
        );
        let tools = run.payload("preamble_built")["tools"].as_array().unwrap();
        let offered = tools.iter().any(|tool| tool["name"] == "web_search");
        assert_eq!(
            offered, should_offer_search,
            "unexpected hosted-search offer for openrouter/{id}"
        );
    }

    let requests = server.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.path == "/api/v1/models"),
        "the OpenRouter models callback did not run: {requests:?}"
    );
    let model_requests: Vec<_> = requests
        .iter()
        .filter(|request| request.path == "/api/v1/chat/completions")
        .collect();
    let expected_tool = json!({
        "type": "openrouter:web_search",
        "parameters": {"max_results": 5, "max_uses": 5}
    });
    for (id, should_offer_search) in search_cases {
        let bodies = model_requests
            .iter()
            .filter_map(|request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                (body["model"].as_str() == Some(id)).then_some(body)
            })
            .collect::<Vec<_>>();
        assert!(
            !bodies.is_empty(),
            "no OpenRouter request for {id}: {requests:?}"
        );
        for body in bodies {
            let tools = body["tools"].as_array().unwrap();
            assert_eq!(
                tools.contains(&expected_tool),
                should_offer_search,
                "unexpected hosted-search request for openrouter/{id}"
            );
        }
    }
}

fn discovered_package_search_is_sent(provider: &str, raw_package: &str, hosted_type: &str) {
    let package: Value = serde_json::from_str(raw_package).unwrap();
    let model = package["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["web_search"].as_str() == Some(hosted_type))
        .cloned()
        .unwrap_or_else(|| panic!("{provider} has no {hosted_type} model"));
    let id = model["id"].as_str().unwrap().to_owned();
    let protocol = model["protocol"].as_str().unwrap().to_owned();

    let setup = Setup::without_provider();
    let server = ProviderServer::start([fakes::Response::status(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"captured by the test"}}"#,
    )])
    .unwrap();
    let base_url = format!("{}/v1", server.url());
    let mut model = model;
    model["base_url"] = json!(base_url);

    let source = setup.root.path().join("src");
    let mut providers = serde_json::Map::new();
    providers.insert(provider.to_owned(), json!([base_url]));
    write_json(
        &source.join("extension.json"),
        &json!({
            "name": "test-web-search",
            "version": "v0.0.0",
            "fiber": "0.0.0",
            "api": 1,
            "providers": providers
        }),
    );
    write_json(
        &source.join(format!("providers/{provider}.json")),
        &json!({
            "name": provider,
            "credential": {"env": "FIBER_TEST_WEB_SEARCH_KEY"},
            "models_dev": package["models_dev"],
            "models": [model]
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
    write_config(&setup, &json!({"model_lists": {"models_dev": false}}));
    // The cached bare row is the result of models(); package metadata is merged before the preamble is built.
    config::write_model_cache(
        &setup.home(),
        provider,
        &json!([{"id": id, "protocol": protocol, "base_url": base_url}]),
    )
    .unwrap();

    let reference = format!("{provider}/{id}");
    let run = run_fiber(
        &setup,
        &["ask", "--model", &reference, "hi"],
        &[("FIBER_TEST_WEB_SEARCH_KEY", "test-key")],
    );
    assert_eq!(run.sent_tool("web_search")["name"], "web_search");

    let requests = server.requests();
    let request = requests
        .first()
        .unwrap_or_else(|| panic!("no {provider} model request"));
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    let tools = body["tools"].as_array().unwrap();
    let expected_tool = match hosted_type {
        "web_search_20250305" => json!({"name": "web_search", "type": hosted_type}),
        "web_search" => json!({"type": hosted_type}),
        "google_search" => json!({"google_search": {}}),
        "openrouter:web_search" => json!({
            "type": hosted_type,
            "parameters": {"max_results": 5, "max_uses": 5}
        }),
        other => panic!("unexpected hosted search type {other}"),
    };
    assert!(
        tools.contains(&expected_tool),
        "{provider} request lost hosted {hosted_type}: {body}"
    );
}

#[test]
fn openrouter_discovery_sets_web_search_from_recorded_models() {
    let setup = Setup::without_provider();
    let completion = || {
        let chunks = [
            json!({"id": "chatcmpl-test", "object": "chat.completion.chunk", "choices": [
                {"index": 0, "delta": {"role": "assistant", "content": "Hello."}}
            ]}),
            json!({"id": "chatcmpl-test", "object": "chat.completion.chunk", "choices": [
                {"index": 0, "delta": {}, "finish_reason": "stop"}
            ]}),
            json!({"id": "chatcmpl-test", "choices": [], "usage": {
                "prompt_tokens": 15, "completion_tokens": 9, "total_tokens": 24
            }}),
        ];
        let mut body: String = chunks
            .iter()
            .map(|chunk| format!("data: {chunk}\n\n"))
            .collect();
        body.push_str("data: [DONE]\n\n");
        fakes::Response::stream(body)
    };
    let server = support::package::openrouter_ask_server(vec![completion(), completion()]);
    let source = setup.root.path().join("pkg-openrouter");
    support::package::copy_package(
        "openrouter",
        &source,
        "https://openrouter.ai",
        &server.url(),
    );
    let request = extensions::Request::Path(source);
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &request,
        "0.0.0",
        None,
    );
    config::store_credential(
        &setup.home(),
        "openrouter",
        "default",
        &config::Secret::new("test-openrouter-key".into()),
    )
    .unwrap();
    write_config(&setup, &json!({"model_lists": {"models_dev": false}}));

    let cases = [
        ("anthropic/claude-sonnet-5.5", true),
        ("z-ai/glm-5.3-flash", false),
    ];
    let expected_tool = json!({
        "type": "openrouter:web_search",
        "parameters": {"max_results": 5, "max_uses": 5}
    });
    for (id, should_offer_search) in cases {
        let reference = format!("openrouter/{id}");
        let run = run_fiber(&setup, &["ask", "--model", &reference, "hi"], &[]);
        let preamble_tools = run.payload("preamble_built")["tools"].as_array().unwrap();
        let preamble_has_search = preamble_tools
            .iter()
            .any(|tool| tool["name"] == "web_search");
        assert_eq!(
            preamble_has_search, should_offer_search,
            "unexpected hosted-search preamble for openrouter/{id}"
        );
        if should_offer_search {
            assert_eq!(
                run.sent_tool("web_search")["definition"],
                expected_tool,
                "unexpected hosted-search definition for openrouter/{id}"
            );
        }
    }

    let requests = server.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.path == "/api/v1/models"),
        "the OpenRouter models callback did not run: {requests:?}"
    );
    let chat_requests: Vec<_> = requests
        .iter()
        .filter(|request| request.path == "/api/v1/chat/completions")
        .collect();
    for (id, should_offer_search) in cases {
        let body = chat_requests
            .iter()
            .find_map(|request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                (body["model"].as_str() == Some(id)).then_some(body)
            })
            .unwrap_or_else(|| panic!("no OpenRouter request for {id}: {requests:?}"));
        let request_has_search = body["tools"]
            .as_array()
            .is_some_and(|tools| tools.contains(&expected_tool));
        assert_eq!(
            request_has_search, should_offer_search,
            "unexpected hosted-search request for openrouter/{id}"
        );
    }

    let edge_setup = Setup::without_provider();
    let mut listing: Value =
        serde_json::from_slice(&support::package::openrouter_listing()).unwrap();
    let recorded_model = listing["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == "z-ai/glm-5.3-flash")
        .unwrap()
        .clone();
    let mut empty_price = recorded_model.clone();
    empty_price["id"] = json!("test/empty-search-price");
    empty_price["pricing"]["web_search"] = json!("");
    let mut non_string_price = recorded_model.clone();
    non_string_price["id"] = json!("test/non-string-search-price");
    non_string_price["pricing"]["web_search"] = json!(0);
    let mut missing_pricing = recorded_model;
    missing_pricing["id"] = json!("test/missing-pricing");
    assert!(
        missing_pricing
            .as_object_mut()
            .unwrap()
            .remove("pricing")
            .is_some()
    );
    let models = listing["data"].as_array_mut().unwrap();
    models.extend([empty_price, non_string_price, missing_pricing]);
    let listing = listing.to_string();
    let quota = support::package::openrouter_quota();
    let completion = completion();
    let edge_server = ProviderServer::start_responding(move |request| {
        match request.path.split('?').next().unwrap_or_default() {
            "/api/v1/key" => fakes::Response::status(200, quota.clone()),
            "/api/v1/models" => fakes::Response::status(200, listing.clone()),
            "/api/v1/chat/completions" => completion.clone(),
            _ => fakes::Response::status(
                500,
                r#"{"error":"fakes: no scripted response for this request"}"#,
            ),
        }
    })
    .unwrap();
    let edge_source = edge_setup.root.path().join("pkg-openrouter");
    support::package::copy_package(
        "openrouter",
        &edge_source,
        "https://openrouter.ai",
        &edge_server.url(),
    );
    let edge_request = extensions::Request::Path(edge_source);
    support::install_with_retry(
        &edge_setup.home(),
        edge_setup.deadline.start_wait(),
        &edge_request,
        "0.0.0",
        None,
    );
    config::store_credential(
        &edge_setup.home(),
        "openrouter",
        "default",
        &config::Secret::new("test-openrouter-key".into()),
    )
    .unwrap();
    write_config(&edge_setup, &json!({"model_lists": {"models_dev": false}}));
    for id in [
        "test/empty-search-price",
        "test/non-string-search-price",
        "test/missing-pricing",
    ] {
        let reference = format!("openrouter/{id}");
        let run = run_fiber(&edge_setup, &["ask", "--model", &reference, "hi"], &[]);
        assert!(
            run.payload("preamble_built")["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|tool| tool["name"] != "web_search"),
            "unexpected hosted-search preamble for openrouter/{id}"
        );
    }
    let edge_requests = edge_server.requests();
    for id in [
        "test/empty-search-price",
        "test/non-string-search-price",
        "test/missing-pricing",
    ] {
        let body = edge_requests
            .iter()
            .filter(|request| request.path == "/api/v1/chat/completions")
            .find_map(|request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                (body["model"].as_str() == Some(id)).then_some(body)
            })
            .unwrap_or_else(|| panic!("no OpenRouter request for {id}: {edge_requests:?}"));
        assert!(
            !body["tools"]
                .as_array()
                .is_some_and(|tools| tools.contains(&expected_tool)),
            "unexpected hosted-search request for openrouter/{id}"
        );
    }
}
