//! Binary-level tests of the first-party databricks package
//! (`docs/testing.md`, "Model calls"): the built `fiber` runs in its own
//! process group with its own `FIBER_HOME`, holding the package copied with
//! its origin rewritten to the fake server. Discovery answers the two Unity
//! Catalog endpoints and the serving-endpoint list, then each turn runs on
//! its protocol's stream.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test helpers; a failure is the test's"
)]

use crate::support;

use std::process::Output;
use std::sync::{Arc, Mutex};

use fakes::{ProviderServer, Request, Response, fingerprint};
use serde_json::{Value, json};
use support::{
    HELLO_KINDS, HubProc, Run, SessionGuard, Setup, connect_hub, hello, recv_answer, run_from,
    run_to_exit, subscribe, until, until_after, write_json,
};

trait RunExt: Sized {
    fn text_completed(&self) -> &str;
}

impl RunExt for Run {
    fn text_completed(&self) -> &str {
        self.lines
            .iter()
            .find(|line| line["kind"] == "text_completed")
            .unwrap()["payload"]["text"]
            .as_str()
            .unwrap()
    }
}

/// Runs `fiber` with `args` and the extra environment `env` to its exit
/// under the test's deadline.
#[track_caller]
fn run(setup: &Setup, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut command = setup.fiber(args);
    command.envs(env.iter().copied());
    run_from(run_to_exit(
        setup.deadline,
        &format!("fiber {}", args.join(" ")),
        command,
    ))
}

/// The recorded credential header equals the fingerprint of `value`, the
/// bytes the package sends (`docs/testing.md`, "Model calls").
fn assert_fingerprint(request: &Request, header: &str, value: &str) {
    assert_eq!(
        request.header(header),
        Some(fingerprint(value).as_str()),
        "{header}"
    );
}

/// Copies the `databricks` package with its origin rewritten to the fake
/// server and installs it with `fiber extension install` on closed stdin,
/// returning the fake host and port. The copy also carries the given
/// thinking table, which `copy_package` does not copy: it only copies
/// `extension.json` and `providers/`.
fn install(setup: &Setup, server: &ProviderServer, thinking: &str) -> String {
    let to = setup.root.path().join("pkg-databricks");
    support::package::copy_package("databricks", &to, "https://", "http://");
    std::fs::write(to.join("thinking.lua"), thinking).unwrap();
    let installed = run(setup, &["extension", "install", to.to_str().unwrap()], &[]);
    assert_eq!(installed.code, Some(0), "stderr: {}", installed.stderr);
    assert!(
        !installed.stderr.contains("Go ahead?"),
        "{}",
        installed.stderr
    );
    let config_path = setup.home().join("config.json");
    let mut config: Value = match std::fs::read(&config_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => panic!("reading {}: {error}", config_path.display()),
    };
    config["model_lists"]["models_dev"] = json!(false);
    write_json(&config_path, &config);
    server.url().strip_prefix("http://").unwrap().to_owned()
}

/// The model services the fake discovery serves: one Claude service on the
/// chat API, one Responses-capable service, and one chat-only service.
fn services_body() -> Value {
    json!({"model_services": [
        {"name": "model-services/system.ai.claude-opus-5",
         "supported_api_types": ["mlflow/v1/chat/completions"]},
        {"name": "model-services/system.ai.gpt-6-sol",
         "supported_api_types": ["openai/v1/responses", "mlflow/v1/chat/completions"]},
        {"name": "model-services/system.ai.glm-5.3",
         "supported_api_types": ["mlflow/v1/chat/completions"]},
    ]})
}

/// The catalog rows matching each discovered service.
fn catalog_body() -> Value {
    json!({"models": [
        {"model_name": "claude-opus-5", "mode": "chat", "provider_type": "ANTHROPIC",
         "context_window": {"max_input": 200000, "max_output": 64000},
         "capabilities": {"vision": true},
         "base_pricing": {"input_cost_per_million_tokens": 5,
                           "output_cost_per_million_tokens": 25,
                           "cache_read_input_cost_per_million_tokens": 0.5,
                           "cache_creation_input_cost_per_million_tokens": 6.25}},
        {"model_name": "gpt-6-sol", "mode": "chat", "provider_type": "OPENAI",
         "context_window": {"max_input": 400000, "max_output": 160000},
         "capabilities": {"vision": false},
         "base_pricing": {"input_per_million_tokens": 2,
                           "output_per_million_tokens": 8}},
        {"model_name": "glm-5.3", "mode": "chat", "provider_type": "MICROSOFT_FOUNDRY",
         "context_window": {"max_input": 200000, "max_tokens": 32000},
         "capabilities": {},
         "base_pricing": {"input_cost_per_million_tokens": 0.6,
                           "output_cost_per_million_tokens": 2.2,
                           "cache_read_input_cost_per_million_tokens": 0.06}},
    ]})
}

/// The serving endpoints backing each discovered service.
fn endpoints_body() -> Value {
    json!({"endpoints": [
        {"name": "claude-opus-5"},
        {"name": "gpt-6-sol"},
        {"name": "glm-5.3"},
    ]})
}

/// The discovery's three answers: one per listing the provider fetches.
fn discovery() -> [Response; 3] {
    [
        Response::status(200, services_body().to_string()),
        Response::status(200, catalog_body().to_string()),
        Response::status(200, endpoints_body().to_string()),
    ]
}

/// An Anthropic Messages stream answering `Hello.` in two fragments, on the
/// pattern of `tests/delegation/ask.rs`.
fn anthropic_hello() -> Response {
    let events = [
        json!({"type": "message_start", "message": {
            "id": "msg_1", "usage": {"input_tokens": 10, "output_tokens": 0}
        }}),
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "Hel"}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "lo."}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
            "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 3}}),
        json!({"type": "message_stop"}),
    ];
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    Response::stream(body)
}

/// An `openai-completions` stream answering `Hello.` in two fragments, on
/// the pattern of `tests/delegation/ask.rs`.
fn completions_hello() -> Response {
    let chunks = [
        json!({"id": "chatcmpl-1", "object": "chat.completion.chunk", "choices": [
            {"index": 0, "delta": {"role": "assistant", "content": "Hel"}}]}),
        json!({"id": "chatcmpl-1", "object": "chat.completion.chunk", "choices": [
            {"index": 0, "delta": {"content": "lo."}, "finish_reason": "stop"}]}),
        json!({"id": "chatcmpl-1", "choices": [], "usage": {"prompt_tokens": 15,
            "completion_tokens": 9, "total_tokens": 24,
            "prompt_tokens_details": {"cached_tokens": 14}}}),
    ];
    let mut body: String = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect();
    body.push_str("data: [DONE]\n\n");
    Response::stream(body)
}

/// The credential and workspace environment a child reads the session's key
/// and host from.
fn credentials(host: &str) -> [(&str, &str); 2] {
    [("DATABRICKS_TOKEN", "dapi-test"), ("DATABRICKS_HOST", host)]
}

/// A request's tags header, parsed.
fn tags_header(request: &Request) -> Value {
    let raw = request
        .header("databricks-ai-gateway-request-tags")
        .unwrap_or_else(|| panic!("no tags header: {request:?}"));
    serde_json::from_str(raw).unwrap()
}

/// The recorded request to `path`. The fake records every request and tests
/// assert on the path, the headers and the body (`docs/testing/fakes.md`,
/// "Model calls"); no doc promises discovery's order or count, so tests find
/// requests by path rather than pinning indices (`docs/testing.md`, "Event
/// streams").
fn find_request<'a>(requests: &'a [Request], path: &str) -> &'a Request {
    requests
        .iter()
        .find(|request| request.path.as_str() == path)
        .unwrap_or_else(|| panic!("no request to {path}: {requests:?}"))
}

/// Discovery's listing paths: the service list, the catalog, and the
/// serving-endpoint list.
const DISCOVERY_PATHS: [&str; 3] = [
    "/api/2.1/unity-catalog/model-services?parent=schemas%2Fsystem.ai&page_size=100",
    "/api/ai-gateway/v2/external-provider-models?page_size=1000",
    "/api/2.0/serving-endpoints",
];

/// Every discovery listing was fetched. Presence, not order or count: no doc
/// promises either (`docs/testing.md`, "Event streams").
fn assert_discovery_fetched(requests: &[Request]) {
    for path in DISCOVERY_PATHS {
        find_request(requests, path);
    }
}

/// A turn's requests: discovery's answers, then the model's. All three
/// discovery requests carry the source-only header; the model's carries
/// `model_tags`, parsed.
fn assert_tagged_turn(requests: &[Request], model_path: &str, model_tags: &Value) {
    let model = find_request(requests, model_path);
    for path in DISCOVERY_PATHS {
        let request = find_request(requests, path);
        assert_eq!(
            tags_header(request),
            json!({"source": "fiber"}),
            "{request:?}"
        );
    }
    assert_eq!(tags_header(model), *model_tags, "{model:?}");
    for request in requests {
        assert_fingerprint(request, "authorization", "Bearer dapi-test");
    }
}

/// A turn's requests with the default, source-only model header.
fn assert_turn(requests: &[Request], model_path: &str) {
    assert_tagged_turn(requests, model_path, &json!({"source": "fiber"}));
}

#[test]
fn claude_completes_a_turn_on_the_anthropic_route() {
    let setup = Setup::new();
    let server = ProviderServer::start(discovery().into_iter().chain([anthropic_hello()])).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let run = run(
        &setup,
        &[
            "ask",
            "--model",
            "databricks/databricks-claude-opus-5",
            "hi",
        ],
        &credentials(&host),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), HELLO_KINDS);
    assert_eq!(run.text_completed(), "Hello.");
    let requests = server.requests();
    assert_turn(&requests, "/ai-gateway/anthropic/v1/messages");
    let model = find_request(&requests, "/ai-gateway/anthropic/v1/messages");
    assert!(model.header("x-api-key").is_none());
    let body: Value = serde_json::from_slice(&model.body).unwrap();
    assert!(body.get("reasoning_effort").is_none(), "{body}");
}

#[test]
fn responses_model_completes_a_turn_on_the_codex_route() {
    let setup = Setup::new();
    let server = ProviderServer::start(discovery().into_iter().chain([hello()])).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let run = run(
        &setup,
        &["ask", "--model", "databricks/databricks-gpt-6-sol", "hi"],
        &credentials(&host),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), support::new_model_hello_kinds());
    assert_eq!(run.text_completed(), "Hello.");
    assert_turn(&server.requests(), "/ai-gateway/codex/v1/responses");
}

#[test]
fn completions_model_completes_a_turn_on_the_mlflow_route() {
    let setup = Setup::new();
    let server =
        ProviderServer::start(discovery().into_iter().chain([completions_hello()])).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let run = run(
        &setup,
        &["ask", "--model", "databricks/databricks-glm-5.3", "hi"],
        &credentials(&host),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), support::new_model_hello_kinds());
    assert_eq!(run.text_completed(), "Hello.");
    assert_turn(&server.requests(), "/ai-gateway/mlflow/v1/chat/completions");
}

#[test]
fn models_lists_exactly_the_three_discovered_references() {
    let setup = Setup::without_provider();
    let server = ProviderServer::start(discovery()).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let run = run(&setup, &["models", "--json"], &credentials(&host));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let mut models: Vec<String> = run
        .lines
        .iter()
        .map(|line| line["model"].as_str().unwrap().to_owned())
        .collect();
    models.sort();
    assert_eq!(
        models,
        [
            "databricks/databricks-claude-opus-5",
            "databricks/databricks-glm-5.3",
            "databricks/databricks-gpt-6-sol",
        ]
    );
    let requests = server.requests();
    assert_discovery_fetched(&requests);
}

#[test]
fn the_setting_wins_over_the_environment() {
    let setup = Setup::new();
    let server =
        ProviderServer::start(discovery().into_iter().chain([completions_hello()])).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );
    // The person's setting names the fake server while the environment
    // names the refused address (`docs/testing/fakes.md`, "Fakes").
    write_json(
        &setup.home().join("config/databricks.json"),
        &json!({"workspace": host}),
    );

    let run = run(
        &setup,
        &["ask", "--model", "databricks/databricks-glm-5.3", "hi"],
        &[
            ("DATABRICKS_TOKEN", "dapi-test"),
            ("DATABRICKS_HOST", "127.0.0.1:1"),
        ],
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), support::new_model_hello_kinds());
    assert_eq!(run.text_completed(), "Hello.");
    assert_turn(&server.requests(), "/ai-gateway/mlflow/v1/chat/completions");
}

/// The one line stdout holds when the process failed before any session:
/// kind `fiber_exited`, no `session_id`, the exit code and error, and the
/// message as one stderr sentence. Returns the message.
fn assert_pre_session(output: &Output, exit: i32, code: &str) -> String {
    assert_eq!(output.status.code(), Some(exit), "{output:?}");
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{stdout:?}");
    let line: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(line["kind"], "fiber_exited");
    assert_eq!(line.get("session_id"), None);
    assert_eq!(line["payload"]["exit_code"], exit);
    assert_eq!(line["payload"]["error"]["code"], code);
    let message = line["payload"]["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    assert_eq!(stderr, format!("fiber: {message}\n"), "{stderr:?}");
    message
}

#[test]
fn unset_workspace_leaves_the_seed_model_out() {
    let setup = Setup::new();
    let server = ProviderServer::start([]).unwrap();
    install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let mut command = setup.fiber(&[
        "ask",
        "--model",
        "databricks/databricks-claude-opus-5",
        "hi",
    ]);
    command.env("DATABRICKS_TOKEN", "dapi-test");
    let output = run_to_exit(setup.deadline, "fiber ask", command);

    let message = assert_pre_session(&output, 1, "model_unconfigured");
    assert_eq!(
        message,
        "The model `databricks/databricks-claude-opus-5` needs the setting \
         `workspace` for its base URL, which has no value, and \
         `DATABRICKS_HOST` is not set in the hub's environment (your login shell). \
         Run `fiber login databricks`, or set `workspace` in \
         `config/databricks.json` in Fiber home, or export it in your shell profile \
         and run `fiber hub refresh`."
    );
    assert!(server.requests().is_empty());
}

/// A full catalog page of realistic rows decodes under the manifest's
/// memory cap on the production path, which honors it: one service, one
/// page of 1,000 `chat` rows, only one of them matching.
#[test]
fn a_thousand_row_catalog_page_fits_the_memory_cap() {
    let setup = Setup::without_provider();
    let mut rows = vec![json!({
        "model_name": "bulk-model", "mode": "chat", "provider_type": "MICROSOFT_FOUNDRY",
        "context_window": {"max_input": 64000, "max_output": 8000},
        "capabilities": {"vision": true, "reasoning": true},
        "base_pricing": {"input_cost_per_million_tokens": 1,
                         "output_cost_per_million_tokens": 3,
                         "cache_read_input_cost_per_million_tokens": 0.1,
                         "cache_creation_input_cost_per_million_tokens": 0.2,
                         "long_context": [{"threshold_tokens": 200000,
                                           "input_cost_per_million_tokens": 2,
                                           "output_cost_per_million_tokens": 6}]},
    })];
    for i in 1..1000 {
        rows.push(json!({
            "model_name": format!("filler-{i:04}"), "mode": "chat",
            "provider_type": "MICROSOFT_FOUNDRY",
            "context_window": {"max_input": 32000, "max_output": 4000},
            "capabilities": {"vision": false, "reasoning": true},
            "base_pricing": {"input_cost_per_million_tokens": 0.5,
                             "output_cost_per_million_tokens": 1.5,
                             "cache_read_input_cost_per_million_tokens": 0.05,
                             "cache_write_per_million_tokens": 0.1,
                             "long_context": [{"threshold_tokens": 128000,
                                               "input_cost_per_million_tokens": 1,
                                               "output_cost_per_million_tokens": 3}]},
        }));
    }
    let server = ProviderServer::start([
        Response::status(
            200,
            json!({"model_services": [{"name": "model-services/system.ai.bulk-model",
                                       "supported_api_types":
                                           ["mlflow/v1/chat/completions"]}]})
            .to_string(),
        ),
        Response::status(200, json!({"models": rows}).to_string()),
        Response::status(
            200,
            json!({"endpoints": [{"name": "bulk-model"}]}).to_string(),
        ),
    ])
    .unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let run = run(&setup, &["models", "--json"], &credentials(&host));

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let models: Vec<&str> = run
        .lines
        .iter()
        .map(|line| line["model"].as_str().unwrap())
        .collect();
    assert_eq!(models, ["databricks/databricks-bulk-model"]);
    assert_discovery_fetched(&server.requests());
}

/// A `:level` suffix on a discovered Claude model reaches the Anthropic
/// route as adaptive thinking (`docs/model-routing.md`, "Thinking").
#[test]
fn claude_thinking_suffix_sends_adaptive_thinking() {
    let setup = Setup::new();
    let server = ProviderServer::start(discovery().into_iter().chain([anthropic_hello()])).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let run = run(
        &setup,
        &[
            "ask",
            "--model",
            "databricks/databricks-claude-opus-5:high",
            "hi",
        ],
        &credentials(&host),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), HELLO_KINDS);
    assert_eq!(run.text_completed(), "Hello.");
    let requests = server.requests();
    assert_turn(&requests, "/ai-gateway/anthropic/v1/messages");
    let model = find_request(&requests, "/ai-gateway/anthropic/v1/messages");
    let body: Value = serde_json::from_slice(&model.body).unwrap();
    assert_eq!(body["thinking"], json!({"type": "adaptive"}));
    assert_eq!(body["output_config"], json!({"effort": "high"}));
}

/// A discovered model's default level applies with no suffix: one synthetic
/// row overlaid onto the copied package's thinking table chooses `medium`.
#[test]
fn discovered_default_level_sends_without_a_suffix() {
    let setup = Setup::new();
    let server = ProviderServer::start(discovery().into_iter().chain([anthropic_hello()])).unwrap();
    let host = install(
        &setup,
        &server,
        "return {[\"claude-opus-5\"]={levels={\"low\",\"medium\",\"high\"},default=\"medium\"}}\n",
    );

    let run = run(
        &setup,
        &[
            "ask",
            "--model",
            "databricks/databricks-claude-opus-5",
            "hi",
        ],
        &credentials(&host),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), HELLO_KINDS);
    assert_eq!(run.text_completed(), "Hello.");
    let requests = server.requests();
    assert_turn(&requests, "/ai-gateway/anthropic/v1/messages");
    let model = find_request(&requests, "/ai-gateway/anthropic/v1/messages");
    let body: Value = serde_json::from_slice(&model.body).unwrap();
    assert_eq!(body["thinking"], json!({"type": "adaptive"}));
    assert_eq!(body["output_config"], json!({"effort": "medium"}));
}

/// One `fiber ask` turn on `model` with `-c providers.databricks.request_tags=<tags>`:
/// the run and the requests the fake server saw.
fn tagged_ask(model: &str, reply: Response, tags: &str) -> (Run, Vec<Request>) {
    let setup = Setup::new();
    let server = ProviderServer::start(discovery().into_iter().chain([reply])).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );
    let flag = format!("providers.databricks.request_tags={tags}");
    let run = run(
        &setup,
        &["ask", "-c", &flag, "--model", model, "hi"],
        &credentials(&host),
    );
    (run, server.requests())
}

#[test]
fn request_tags_ask_accepts_native_objects() {
    let routes = [
        (
            "databricks/databricks-claude-opus-5",
            anthropic_hello(),
            "/ai-gateway/anthropic/v1/messages",
        ),
        (
            "databricks/databricks-gpt-6-sol",
            hello(),
            "/ai-gateway/codex/v1/responses",
        ),
        (
            "databricks/databricks-glm-5.3",
            completions_hello(),
            "/ai-gateway/mlflow/v1/chat/completions",
        ),
    ];
    for (model, reply, path) in routes {
        let (run, requests) = tagged_ask(model, reply, r#"{"run":"r1"}"#);
        assert_eq!(run.code, Some(0), "{model}: {}", run.stderr);
        // Only Claude Opus is a model the package's table names.
        let kinds = if model.ends_with("claude-opus-5") {
            support::HELLO_KINDS.to_vec()
        } else {
            support::new_model_hello_kinds()
        };
        assert_eq!(run.kinds(), kinds, "{model}");
        assert_tagged_turn(&requests, path, &json!({"source": "fiber", "run": "r1"}));
    }
    // A `source` in the value never replaces `fiber`.
    let (run, requests) = tagged_ask(
        "databricks/databricks-glm-5.3",
        completions_hello(),
        r#"{"run":"r1","source":"mine"}"#,
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_tagged_turn(
        &requests,
        "/ai-gateway/mlflow/v1/chat/completions",
        &json!({"source": "fiber", "run": "r1"}),
    );
}

#[test]
fn request_tags_invalid_value_uses_default() {
    let (run, requests) = tagged_ask(
        "databricks/databricks-glm-5.3",
        completions_hello(),
        r#"{"run":"r1","bad":7}"#,
    );
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let notices: Vec<&Value> = run
        .lines
        .iter()
        .filter(|line| line["kind"] == "notice" && line["payload"]["code"] != "model_guessed")
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["payload"]["code"], "config_invalid");
    let message = notices[0]["payload"]["message"].as_str().unwrap();
    assert!(
        message.contains("providers.databricks.request_tags"),
        "{message}"
    );
    assert!(!message.contains("r1"), "{message}");
    let kinds: Vec<&str> = run
        .kinds()
        .into_iter()
        .filter(|kind| *kind != "notice")
        .collect();
    assert_eq!(kinds, HELLO_KINDS);
    assert_eq!(run.text_completed(), "Hello.");
    assert_turn(&requests, "/ai-gateway/mlflow/v1/chat/completions");
}

/// Starts a session through the hub with `overrides` on the glm model,
/// waits for its turn, closes it and waits for it to exit. Returns the
/// stream's `config_invalid` notices.
fn hub_turn(
    setup: &Setup,
    client: &support::Socket,
    workspace: &str,
    id: &str,
    overrides: &[&str],
) -> (Vec<Value>, String) {
    // #4901, RULING-4901-5: snapshot discovery-cache state at this turn's failure point.
    let cache_path = setup.home().join("cache/models/databricks.json");
    let dump = format!(
        "read_model_cache_at_turn={:?}",
        std::fs::read_to_string(cache_path)
            .unwrap_or_else(|error| format!("<cache read failed: {error}>")),
    );
    let mut all = vec!["model=databricks/databricks-glm-5.3"];
    all.extend(overrides);
    client.send(
        &json!({
            "id": id,
            "command": "start",
            "args": {"workspace": workspace, "overrides": all,
                     "content": [{"type": "text", "text": "hi"}]},
        })
        .to_string(),
    );
    let started = recv_answer(client, id, "the start acknowledgement");
    assert_eq!(started["kind"], "command_accepted", "{started}\n{dump}");
    let session = started["payload"]["result"]["session_id"]
        .as_str()
        .expect("the start answers with a session id")
        .to_owned();
    let sub = subscribe(client, &session);
    let mut stream = until(client, "turn_completed", |line| {
        line["kind"] == "turn_completed"
    });
    client.send(
        &json!({"id": format!("{id}_close"), "session_id": session, "command": "close"})
            .to_string(),
    );
    stream.extend(until_after(client, &sub, "fiber_exited", |line| {
        line["kind"] == "fiber_exited"
    }));
    let notices = stream
        .into_iter()
        .filter(|line| line["kind"] == "notice" && line["payload"]["code"] == "config_invalid")
        .collect();
    (notices, dump)
}

#[test]
fn request_tags_hub_overrides_are_session_local() {
    const MODEL_PATH: &str = "/ai-gateway/mlflow/v1/chat/completions";
    let setup = Setup::new();
    let server = ProviderServer::start_responding(|request| {
        if request
            .path
            .starts_with("/api/2.1/unity-catalog/model-services")
        {
            Response::status(200, services_body().to_string())
        } else if request
            .path
            .starts_with("/api/ai-gateway/v2/external-provider-models")
        {
            Response::status(200, catalog_body().to_string())
        } else if request.path.starts_with("/api/2.0/serving-endpoints") {
            Response::status(200, endpoints_body().to_string())
        } else {
            completions_hello()
        }
    })
    .unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );
    // The hub's environment is empty, so the host and the token come from
    // configuration.
    write_json(
        &setup.home().join("config/databricks.json"),
        &json!({"workspace": host}),
    );
    write_json(
        &setup.home().join("config.json"),
        &json!({"providers": {"databricks": {"credentials": {
            "default": {"command": ["echo", "dapi-test"]}
        }}}}),
    );

    let hub: Arc<Mutex<Option<HubProc>>> = Arc::new(Mutex::new(None));
    let (client, _) = connect_hub(&setup, &hub);
    let workspace = setup.workspace().to_string_lossy().into_owned();
    let guard = SessionGuard::arm(setup.deadline, &setup.home(), &workspace);

    // The same literal ask takes, then a second tag set, then none.
    let first = r#"providers.databricks.request_tags={"run":"r1"}"#;
    let second = r#"providers.databricks.request_tags={"run":"r2","source":"mine"}"#;
    let mut invalid = Vec::new();
    let mut dumps = Vec::new();
    for (id, overrides) in [
        ("c_one", vec![first]),
        ("c_two", vec![second]),
        ("c_none", vec![]),
    ] {
        let (notices, dump) = hub_turn(&setup, &client, &workspace, id, &overrides);
        invalid.extend(notices);
        dumps.push(dump);
    }
    let dumps = dumps.join("\n");
    assert!(invalid.is_empty(), "{invalid:?}\n{dumps}");

    let requests = server.requests();
    let models: Vec<&Request> = requests.iter().filter(|r| r.path == MODEL_PATH).collect();
    let tags: Vec<Value> = models.iter().map(|r| tags_header(r)).collect();
    assert_eq!(
        tags,
        [
            json!({"source": "fiber", "run": "r1"}),
            json!({"source": "fiber", "run": "r2"}),
            json!({"source": "fiber"}),
        ],
        "{requests:?}\n{dumps}"
    );
    // Discovery, wherever a session ran it, stays source-only.
    for request in requests.iter().filter(|r| r.path != MODEL_PATH) {
        assert_eq!(
            tags_header(request),
            json!({"source": "fiber"}),
            "{request:?}\n{dumps}"
        );
    }

    guard.wait_gone();
    drop(client);
    hub.lock()
        .unwrap()
        .take()
        .expect("the hub ran")
        .kill_and_wait();
}

/// `docs/testing.md`, "Event streams": the event kinds as a set with counts.
const COUNT_DOC: &str = r#"`docs/testing.md`, "Event streams": - the event kinds as a set with counts, so a duplicated or missing event fails"#;

/// Every diagnostic line under the home's `logs/`, parsed: the witness for
/// an omission is the session's diagnostic log, read after the child exits
/// (`crates/main/tests/extension_host/extension_diagnostics.rs`).
fn log_lines(setup: &Setup) -> Vec<Value> {
    let mut lines = Vec::new();
    let logs = setup.home().join("logs");
    if !logs.exists() {
        return lines;
    }
    for entry in std::fs::read_dir(&logs).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        for line in text.lines() {
            lines.push(serde_json::from_str(line).unwrap());
        }
    }
    lines
}

/// A chat service with no serving endpoint keeps its stable id and wire name;
/// it needs no diagnostic log entry, and a backed model still answers
/// (`docs/model-routing.md`, "Model discovery").
#[test]
fn service_without_an_endpoint_is_listed_with_stable_id() {
    let setup = Setup::new();
    let server = ProviderServer::start(
        [
            Response::status(200, services_body().to_string()),
            Response::status(200, catalog_body().to_string()),
            Response::status(
                200,
                json!({"endpoints": [{"name": "claude-opus-5"}, {"name": "gpt-6-sol"}]})
                    .to_string(),
            ),
        ]
        .into_iter()
        .chain([hello()]),
    )
    .unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let ask = run(
        &setup,
        &["ask", "--model", "databricks/databricks-gpt-6-sol", "hi"],
        &credentials(&host),
    );

    assert_eq!(ask.code, Some(0), "stderr: {}", ask.stderr);
    let stream: Vec<Value> = ask
        .lines
        .iter()
        .filter(|line| line["kind"] != "extension_log")
        .cloned()
        .collect();
    support::assert_kinds_multiset(
        &stream,
        &support::new_model_hello_kinds(),
        &[],
        None,
        COUNT_DOC,
    );
    assert_eq!(ask.text_completed(), "Hello.");
    assert_turn(&server.requests(), "/ai-gateway/codex/v1/responses");

    let models = run(&setup, &["models", "--json"], &credentials(&host));
    assert_eq!(models.code, Some(0), "stderr: {}", models.stderr);
    assert!(
        !models.stderr.contains("model_omitted"),
        "{}",
        models.stderr
    );
    let mut listed: Vec<&str> = models
        .lines
        .iter()
        .map(|line| line["model"].as_str().unwrap())
        .filter(|model| model.starts_with("databricks/"))
        .collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        [
            "databricks/databricks-claude-opus-5",
            "databricks/databricks-glm-5.3",
            "databricks/databricks-gpt-6-sol",
        ],
        "{listed:?}"
    );

    let lines = log_lines(&setup);
    let endpointless_logs: Vec<&Value> = lines
        .iter()
        .filter(|line| {
            line["code"] == "extension_log"
                && line["message"]
                    .as_str()
                    .unwrap()
                    .contains("has no serving endpoint")
        })
        .collect();
    assert!(endpointless_logs.is_empty(), "{lines:?}");
    for log in lines.iter().filter(|line| line["code"] == "extension_log") {
        let message = log["message"].as_str().unwrap();
        assert!(!message.contains("dapi-test"), "{log}");
        assert!(!message.contains("authorization"), "{log}");
    }
}

/// Two services without endpoints keep their stable ids and do not produce
/// a `model_omitted` notice (`docs/model-routing.md`, "Model discovery").
#[test]
fn services_without_endpoints_are_listed_without_notices() {
    let setup = Setup::without_provider();
    let server = ProviderServer::start([
        Response::status(200, services_body().to_string()),
        Response::status(200, catalog_body().to_string()),
        Response::status(
            200,
            json!({"endpoints": [{"name": "gpt-6-sol"}]}).to_string(),
        ),
    ])
    .unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let models = run(&setup, &["models", "--json"], &credentials(&host));
    assert_eq!(models.code, Some(0), "stderr: {}", models.stderr);
    assert!(
        !models.stderr.contains("model_omitted"),
        "{}",
        models.stderr
    );
    let mut listed: Vec<&str> = models
        .lines
        .iter()
        .map(|line| line["model"].as_str().unwrap())
        .collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        [
            "databricks/databricks-claude-opus-5",
            "databricks/databricks-glm-5.3",
            "databricks/databricks-gpt-6-sol",
        ],
        "{listed:?}"
    );
}

/// A warm cache keeps an endpointless service usable without a repeat
/// discovery or a misleading endpointless diagnostic (`docs/model-routing.md`, "Model discovery").
#[test]
fn a_warm_cache_keeps_endpointless_service_usable() {
    let setup = Setup::new();
    let server = ProviderServer::start(
        [
            Response::status(200, services_body().to_string()),
            Response::status(200, catalog_body().to_string()),
            Response::status(
                200,
                json!({"endpoints": [{"name": "claude-opus-5"}, {"name": "gpt-6-sol"}]})
                    .to_string(),
            ),
        ]
        .into_iter()
        .chain([hello(), hello()]),
    )
    .unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let first = run(
        &setup,
        &["ask", "--model", "databricks/databricks-gpt-6-sol", "hi"],
        &credentials(&host),
    );
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);
    assert!(
        first
            .lines
            .iter()
            .all(|line| line["kind"] != "notice" || line["payload"]["code"] == "model_guessed"),
        "{:?}",
        first.lines
    );

    let ask = run(
        &setup,
        &["ask", "--model", "databricks/databricks-gpt-6-sol", "hi"],
        &credentials(&host),
    );
    assert_eq!(ask.code, Some(0), "stderr: {}", ask.stderr);
    assert!(
        ask.lines
            .iter()
            .all(|line| line["kind"] != "notice" || line["payload"]["code"] == "model_guessed"),
        "{:?}",
        ask.lines
    );
    let stream: Vec<Value> = ask
        .lines
        .iter()
        .filter(|line| line["kind"] != "extension_log")
        .cloned()
        .collect();
    support::assert_kinds_multiset(
        &stream,
        &support::new_model_hello_kinds(),
        &[],
        None,
        COUNT_DOC,
    );
    assert_eq!(ask.text_completed(), "Hello.");
    assert_turn(&server.requests(), "/ai-gateway/codex/v1/responses");

    let lines = log_lines(&setup);
    let endpointless_logs: Vec<&Value> = lines
        .iter()
        .filter(|line| {
            line["code"] == "extension_log"
                && line["message"].as_str().unwrap().contains("left out")
        })
        .collect();
    assert!(endpointless_logs.is_empty(), "{lines:?}");
}

/// A disabled package's warm cache reports the marked service once, during
/// load, and no discovery runs (`docs/model-routing.md`, "Model discovery").
#[test]
fn a_disabled_package_warm_cache_names_the_omission_once() {
    let setup = Setup::new();
    let server = ProviderServer::start([hello()]).unwrap();
    let to = setup.root.path().join("pkg-databricks-disabled");
    support::package::copy_package("databricks", &to, "https://", "http://");
    support::install_with_retry(
        &setup.home(),
        setup.deadline.start_wait(),
        &extensions::Request::Path(to),
        "0.1.0",
        None,
    );
    write_json(
        &setup.home().join("config.json"),
        &json!({
            "model": "fake/m",
            "extensions": {"github.com/aakshintala/fiber/providers/databricks": {"enabled": false}}
        }),
    );
    let server_url = server.url();
    let host = server_url.strip_prefix("http://").unwrap();
    let base = "http://{workspace}/ai-gateway";
    config::write_model_cache(&setup.home(), "databricks", &json!([
        {"id":"databricks-claude-opus-5", "protocol":"anthropic-messages", "base_url":format!("{base}/anthropic/v1"), "context_window":200000},
        {"id":"databricks-gpt-6-sol", "protocol":"openai-responses", "base_url":format!("{base}/codex/v1"), "context_window":400000},
        {"id":"databricks-responses-only", "protocol":"openai-responses", "base_url":format!("{base}/codex/v1"), "context_window":200000, "omit_reason":"no serving endpoint with a matching name"}
    ])).unwrap();
    let ask = run(
        &setup,
        &["ask", "--model", "databricks/databricks-gpt-6-sol", "hi"],
        &credentials(host),
    );
    assert_eq!(ask.code, Some(0), "stderr: {}", ask.stderr);
    let notices: Vec<_> = ask
        .lines
        .iter()
        .filter(|line| line["kind"] == "notice" && line["payload"]["code"] != "model_guessed")
        .collect();
    // The load emits one notice per marked entry (`docs/model-routing.md`, "Model discovery").
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["payload"]["code"], "model_omitted");
    assert_eq!(
        notices[0]["payload"]["message"],
        "The model `databricks/databricks-responses-only` was left out of the model list: no serving endpoint with a matching name."
    );
    assert_eq!(
        notices[0]["payload"]["extension"],
        "github.com/aakshintala/fiber/providers/databricks"
    );
    let rest: Vec<Value> = ask
        .lines
        .iter()
        .filter(|line| line["kind"] != "notice")
        .cloned()
        .collect();
    support::assert_kinds_multiset(&rest, &HELLO_KINDS, &[], None, COUNT_DOC);
    assert_eq!(ask.text_completed(), "Hello.");
    let requests = server.requests();
    let model = find_request(&requests, "/ai-gateway/codex/v1/responses");
    assert_eq!(tags_header(model), json!({"source":"fiber"}));
    for request in &requests {
        assert_fingerprint(request, "authorization", "Bearer dapi-test");
    }
    assert!(
        !requests
            .iter()
            .any(|request| DISCOVERY_PATHS.contains(&request.path.as_str())),
        "{requests:?}"
    );
}

/// Every service backed by an endpoint turns with no omission line in the
/// diagnostic log.
#[test]
fn all_services_backed_logs_no_omission() {
    let setup = Setup::new();
    let server =
        ProviderServer::start(discovery().into_iter().chain([completions_hello()])).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let run = run(
        &setup,
        &["ask", "--model", "databricks/databricks-glm-5.3", "hi"],
        &credentials(&host),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    support::assert_kinds_multiset(
        &run.lines,
        &support::new_model_hello_kinds(),
        &[],
        None,
        COUNT_DOC,
    );
    assert_eq!(run.text_completed(), "Hello.");
    assert_turn(&server.requests(), "/ai-gateway/mlflow/v1/chat/completions");
    let lines = log_lines(&setup);
    let omissions: Vec<&Value> = lines
        .iter()
        .filter(|line| {
            line["code"] == "extension_log"
                && line["message"].as_str().unwrap().contains("left out")
        })
        .collect();
    // Every service is backed, so there is no deliberate omission to name
    // (`docs/model-routing.md`, "Model discovery"): no line.
    assert!(omissions.is_empty(), "{lines:?}");
}

/// The discovery answers for one Databricks Gemini service: the service
/// list, its catalog row and its serving endpoint.
fn argon_discovery() -> [Response; 3] {
    [
        Response::status(
            200,
            json!({"model_services": [
                {"name": "model-services/system.ai.gemini-4-argon",
                 "supported_api_types": ["mlflow/v1/chat/completions", "mlflow/v1/responses"]},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"models": [
                {"model_name": "gemini-4-argon", "mode": "chat",
                 "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1000000, "max_output": 64000},
                 "capabilities": {"vision": false},
                 "base_pricing": {"input_per_million_tokens": 0.5,
                                  "output_per_million_tokens": 2}},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"endpoints": [{"name": "gemini-4-argon"}]}).to_string(),
        ),
    ]
}

/// A discovered `gemini-4-argon` service takes a thinking level on Open
/// Responses at the MLflow route (`docs/model-routing.md`, "Thinking").
#[test]
fn gemini_4_argon_takes_thinking_levels() {
    let setup = Setup::new();
    let server = ProviderServer::start(argon_discovery().into_iter().chain([hello()])).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let run = run(
        &setup,
        &[
            "ask",
            "--model",
            "databricks/databricks-gemini-4-argon:medium",
            "hi",
        ],
        &credentials(&host),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), support::new_model_hello_kinds());
    assert_eq!(run.text_completed(), "Hello.");
    let requests = server.requests();
    assert_turn(&requests, "/ai-gateway/mlflow/v1/responses");
    let model = find_request(&requests, "/ai-gateway/mlflow/v1/responses");
    let body: Value = serde_json::from_slice(&model.body).unwrap();
    assert_eq!(body["reasoning"]["effort"], "medium");
}

/// The Gemini 4 catalog service exposes all three levels on its Responses
/// route; without a suffix the model uses its declared `medium` default.
#[test]
fn gemini_4_responses_route_sends_each_thinking_level() {
    let setup = Setup::new();
    let server = ProviderServer::start(gemini4_responses_discovery().into_iter().chain([
        hello(),
        hello(),
        hello(),
        hello(),
        completions_hello(),
        completions_hello(),
        completions_hello(),
    ]))
    .unwrap();
    let host = install(
        &setup,
        &server,
        "return {[\"gemini-4-carbon\"]={levels={\"low\",\"medium\",\"high\"},default=\"medium\"}}\n",
    );

    for suffix in ["", ":low", ":medium", ":high"] {
        let model = format!("databricks/databricks-gemini-4-carbon{suffix}");
        let run = run(
            &setup,
            &["ask", "--model", &model, "hi"],
            &credentials(&host),
        );
        let requests = server.requests();
        assert_eq!(
            requests.last().map(|request| request.path.as_str()),
            Some("/ai-gateway/mlflow/v1/responses")
        );
        assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
        assert_eq!(run.text_completed(), "Hello.");
    }
    for name in ["gemini-3-carbon", "gemini-5-carbon", "gemini-4-chat"] {
        let model = format!("databricks/databricks-{name}");
        let run = run(
            &setup,
            &["ask", "--model", &model, "hi"],
            &credentials(&host),
        );
        let requests = server.requests();
        assert_eq!(
            requests.last().map(|request| request.path.as_str()),
            Some("/ai-gateway/mlflow/v1/chat/completions"),
            "{name}"
        );
        assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
        assert_eq!(run.text_completed(), "Hello.");
    }

    let requests = server.requests();
    let model_requests: Vec<&Request> = requests
        .iter()
        .filter(|request| request.path == "/ai-gateway/mlflow/v1/responses")
        .collect();
    assert_eq!(model_requests.len(), 4, "{requests:?}");
    let mut efforts: Vec<String> = model_requests
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            body["reasoning"]["effort"].as_str().unwrap().to_owned()
        })
        .collect();
    efforts.sort_unstable();
    assert_eq!(
        efforts,
        ["high", "low", "medium", "medium"].map(str::to_owned)
    );
    let completions: Vec<&Request> = requests
        .iter()
        .filter(|request| request.path == "/ai-gateway/mlflow/v1/chat/completions")
        .collect();
    assert_eq!(completions.len(), 3, "{requests:?}");
    assert_turn(&requests, "/ai-gateway/mlflow/v1/responses");
}

/// A gateway Claude model with budget thinking sends the selected level as a
/// token budget rather than adaptive thinking (`docs/model-routing.md`,
/// "Thinking").
#[test]
fn claude_opus_4_1_sends_budget_thinking() {
    let setup = Setup::new();
    let server = ProviderServer::start(
        claude_opus_4_1_discovery()
            .into_iter()
            .chain([anthropic_hello()]),
    )
    .unwrap();
    let host = install(
        &setup,
        &server,
        "return {[\"claude-opus-4-1\"]={levels={\"off\",\"minimal\",\"low\",\"medium\",\"high\"}}}\n",
    );

    let run = run(
        &setup,
        &[
            "ask",
            "--model",
            "databricks/databricks-claude-opus-4-1:medium",
            "hi",
        ],
        &credentials(&host),
    );

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert_eq!(run.kinds(), support::new_model_hello_kinds());
    assert_eq!(run.text_completed(), "Hello.");
    let requests = server.requests();
    assert_turn(&requests, "/ai-gateway/anthropic/v1/messages");
    let model = find_request(&requests, "/ai-gateway/anthropic/v1/messages");
    let body: Value = serde_json::from_slice(&model.body).unwrap();
    // The provider-declared 32,000-token output cap leaves room for the full
    // medium budget.
    assert_eq!(
        body["thinking"],
        json!({"type": "enabled", "budget_tokens": 8192})
    );
    assert!(body.get("output_config").is_none(), "{body}");
}

/// The discovery answers for one Databricks Gemini 4 service on the MLflow
/// Responses surface.
fn gemini4_responses_discovery() -> [Response; 3] {
    [
        Response::status(
            200,
            json!({"model_services": [
                {"name": "model-services/system.ai.gemini-3-carbon",
                 "supported_api_types": ["mlflow/v1/chat/completions", "mlflow/v1/responses"]},
                {"name": "model-services/system.ai.gemini-4-carbon",
                 "supported_api_types": ["mlflow/v1/chat/completions", "mlflow/v1/responses"]},
                {"name": "model-services/system.ai.gemini-5-carbon",
                 "supported_api_types": ["mlflow/v1/chat/completions", "mlflow/v1/responses"]},
                {"name": "model-services/system.ai.gemini-4-chat",
                 "supported_api_types": ["mlflow/v1/chat/completions"]},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"models": [
                {"model_name": "gemini-3-carbon", "mode": "chat",
                 "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1048576, "max_output": 65536}},
                {"model_name": "gemini-4-carbon", "mode": "chat",
                 "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1048576, "max_output": 65536}},
                {"model_name": "gemini-5-carbon", "mode": "chat",
                 "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1048576, "max_output": 65536}},
                {"model_name": "gemini-4-chat", "mode": "chat",
                 "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1048576, "max_output": 65536}},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"endpoints": [
                {"name": "gemini-3-carbon"},
                {"name": "gemini-4-carbon"},
                {"name": "gemini-5-carbon"},
                {"name": "gemini-4-chat"},
            ]})
            .to_string(),
        ),
    ]
}

fn claude_opus_4_1_discovery() -> [Response; 3] {
    [
        Response::status(
            200,
            json!({"model_services": [
                {"name": "model-services/system.ai.claude-opus-4-1",
                 "supported_api_types": ["mlflow/v1/chat/completions", "anthropic/v1/messages"]},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"models": [
                {"model_name": "claude-opus-4-1", "mode": "chat",
                 "provider_type": "ANTHROPIC",
                 "context_window": {"max_input": 200000, "max_output": 32000}},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"endpoints": [{"name": "claude-opus-4-1"}]}).to_string(),
        ),
    ]
}

/// A fake Gateway listing all eight chat-capable services without legacy endpoints.
fn gateway_only_discovery() -> [Response; 3] {
    [
        Response::status(
            200,
            json!({"model_services": [
                {"name": "model-services/system.ai.kimi-k3-1-pro",
                 "supported_api_types": ["mlflow/v1/chat/completions"]},
                {"name": "model-services/system.ai.gemini-4-neon",
                 "supported_api_types": ["mlflow/v1/chat/completions", "mlflow/v1/responses"]},
                {"name": "model-services/system.ai.gpt-6-2-sol",
                 "supported_api_types": ["mlflow/v1/chat/completions"]},
                {"name": "model-services/system.ai.claude-fable-5-2",
                 "supported_api_types": ["mlflow/v1/chat/completions", "anthropic/v1/messages"]},
                {"name": "model-services/system.ai.gemini-nano-banana-2-1",
                 "supported_api_types": ["mlflow/v1/chat/completions"]},
                {"name": "model-services/system.ai.gemini-4-carbon",
                 "supported_api_types": ["mlflow/v1/chat/completions", "mlflow/v1/responses"]},
                {"name": "model-services/system.ai.gpt-6-2-astra",
                 "supported_api_types": ["mlflow/v1/chat/completions"]},
                {"name": "model-services/system.ai.gemini-4-hydrogen",
                 "supported_api_types": ["mlflow/v1/chat/completions", "mlflow/v1/responses"]},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"models": [
                {"model_name": "claude-fable-5-2", "mode": "chat", "provider_type": "ANTHROPIC",
                 "context_window": {"max_input": 200000, "max_output": 64000}},
                {"model_name": "gemini-4-carbon", "mode": "chat", "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1000000, "max_output": 65536}},
                {"model_name": "gemini-4-hydrogen", "mode": "chat", "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1000000, "max_output": 65536}},
                {"model_name": "gemini-4-neon", "mode": "chat", "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1000000, "max_output": 65536}},
                {"model_name": "gemini-nano-banana-2-1", "mode": "chat", "provider_type": "GEMINI_ENTERPRISE",
                 "context_window": {"max_input": 1000000, "max_output": 65536}},
                {"model_name": "gpt-6-2-astra", "mode": "chat", "provider_type": "OPENAI",
                 "context_window": {"max_input": 400000, "max_output": 160000}},
                {"model_name": "gpt-6-2-sol", "mode": "chat", "provider_type": "OPENAI",
                 "context_window": {"max_input": 400000, "max_output": 160000}},
                {"model_name": "kimi-k3-1-pro", "mode": "chat", "provider_type": "MICROSOFT_FOUNDRY",
                 "context_window": {"max_input": 200000, "max_output": 32000}},
            ]})
            .to_string(),
        ),
        Response::status(200, json!({"endpoints": []}).to_string()),
    ]
}

/// Serves Gateway discovery and fake protocol streams, optionally rate-limiting one wire name.
fn gateway_only_server(rate_limited_model: Option<&str>) -> ProviderServer {
    let discovery = gateway_only_discovery();
    let rate_limited_model = rate_limited_model.map(str::to_owned);
    ProviderServer::start_responding(move |request| {
        if request.path == DISCOVERY_PATHS[0] {
            return discovery[0].clone();
        }
        if request.path == DISCOVERY_PATHS[1] {
            return discovery[1].clone();
        }
        if request.path == DISCOVERY_PATHS[2] {
            return discovery[2].clone();
        }
        match request.path.as_str() {
            "/ai-gateway/anthropic/v1/messages" => anthropic_hello(),
            "/ai-gateway/mlflow/v1/responses" => hello(),
            "/ai-gateway/mlflow/v1/chat/completions" => {
                let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
                if rate_limited_model.as_deref() == body["model"].as_str() {
                    Response::status(
                        429,
                        json!({"error": {"message": "rate limited"}}).to_string(),
                    )
                } else {
                    completions_hello()
                }
            }
            _ => Response::status(404, b"{}".to_vec()),
        }
    })
    .unwrap()
}

/// A chat-only Claude service without a legacy endpoint, for the fallback route.
fn claude_chat_fallback_discovery() -> [Response; 3] {
    [
        Response::status(
            200,
            json!({"model_services": [
                {"name": "model-services/system.ai.claude-fable-5",
                 "supported_api_types": ["mlflow/v1/chat/completions"]},
                {"name": "model-services/system.ai.claude-opus-4-1",
                 "supported_api_types": ["mlflow/v1/chat/completions"]},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"models": [
                {"model_name": "claude-fable-5", "mode": "chat", "provider_type": "ANTHROPIC",
                 "context_window": {"max_input": 200000, "max_output": 64000}},
                {"model_name": "claude-opus-4-1", "mode": "chat", "provider_type": "ANTHROPIC",
                 "context_window": {"max_input": 200000, "max_output": 32000}},
            ]})
            .to_string(),
        ),
        Response::status(200, json!({"endpoints": []}).to_string()),
    ]
}

/// Serves the chat-only Claude listing and its OpenAI Chat Completions reply.
fn claude_chat_fallback_server() -> ProviderServer {
    let discovery = claude_chat_fallback_discovery();
    ProviderServer::start_responding(move |request| {
        if request.path == DISCOVERY_PATHS[0] {
            return discovery[0].clone();
        }
        if request.path == DISCOVERY_PATHS[1] {
            return discovery[1].clone();
        }
        if request.path == DISCOVERY_PATHS[2] {
            return discovery[2].clone();
        }
        if request.path == "/ai-gateway/mlflow/v1/chat/completions" {
            return completions_hello();
        }
        Response::status(404, b"{}".to_vec())
    })
    .unwrap()
}

/// A Responses-only service cannot be called without a legacy endpoint.
fn responses_only_discovery() -> [Response; 3] {
    [
        Response::status(
            200,
            json!({"model_services": [
                {"name": "model-services/system.ai.responses-only",
                 "supported_api_types": ["openai/v1/responses"]},
            ]})
            .to_string(),
        ),
        Response::status(
            200,
            json!({"models": [
                {"model_name": "responses-only", "mode": "chat", "provider_type": "OPENAI",
                 "context_window": {"max_input": 128000, "max_output": 16000}},
            ]})
            .to_string(),
        ),
        Response::status(200, json!({"endpoints": []}).to_string()),
    ]
}

#[test]
fn gateway_only_services_are_listed_sorted_and_routed_by_surface() {
    let setup = Setup::without_provider();
    let server = gateway_only_server(Some("system.ai.gpt-6-2-astra"));
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );
    // The rate-limited service is retried: back off in milliseconds, not
    // 2, 4 and 8 seconds.
    let config_path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["retry"] = json!({"initial_delay_ms": 1});
    write_json(&config_path, &config);
    let services = [
        ("claude-fable-5-2", "/ai-gateway/anthropic/v1/messages"),
        ("gemini-4-carbon", "/ai-gateway/mlflow/v1/responses"),
        ("gemini-4-hydrogen", "/ai-gateway/mlflow/v1/responses"),
        ("gemini-4-neon", "/ai-gateway/mlflow/v1/responses"),
        ("gpt-6-2-astra", "/ai-gateway/mlflow/v1/chat/completions"),
        ("gpt-6-2-sol", "/ai-gateway/mlflow/v1/chat/completions"),
        ("kimi-k3-1-pro", "/ai-gateway/mlflow/v1/chat/completions"),
    ];

    let models = run(&setup, &["models", "--json"], &credentials(&host));
    assert_eq!(models.code, Some(0), "stderr: {}", models.stderr);
    let listed: Vec<String> = models
        .lines
        .iter()
        .map(|line| line["model"].as_str().unwrap().to_owned())
        .collect();
    let expected: Vec<String> = services
        .iter()
        .map(|(service, _)| format!("databricks/databricks-{service}"))
        .collect();
    // The returned list has one entry per chat service, sorted by id (`docs/model-routing.md`, "Protocols and providers").
    assert_eq!(listed, expected);
    assert!(
        !listed
            .iter()
            .any(|model| model == "databricks/databricks-gemini-nano-banana-2-1"),
        "filtered non-chat service appeared in fiber models"
    );

    let model = "databricks/databricks-gemini-nano-banana-2-1";
    let mut command = setup.fiber(&["ask", "--model", model, "hi"]);
    command.envs(credentials(&host));
    let output = run_to_exit(
        setup.deadline,
        "fiber ask for filtered Databricks model",
        command,
    );
    assert_pre_session(&output, 1, "no_model");

    for (service, path) in services {
        let model = format!("databricks/databricks-{service}");
        let wire = format!("system.ai.{service}");
        let result = run(
            &setup,
            &["ask", "--model", &model, "hi"],
            &credentials(&host),
        );
        if service == "gpt-6-2-astra" {
            assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
            let failure = result
                .lines
                .iter()
                .find(|line| {
                    line["kind"] == "assistant_message_completed"
                        && line["payload"]["outcome"] == "failed"
                })
                .unwrap();
            assert_eq!(failure["payload"]["error"]["code"], "rate_limited");
        } else {
            assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
            assert_eq!(result.kinds(), support::new_model_hello_kinds());
            let usage = result
                .lines
                .iter()
                .find(|line| line["kind"] == "usage_recorded")
                .unwrap();
            assert_eq!(usage["payload"]["model"], model);
        }
        let requests = server.requests();
        let sent = requests.last().expect("model request was sent");
        assert_eq!(sent.path, path);
        let body: Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!(body["model"], wire);
    }
}

#[test]
fn gateway_only_picker_shows_the_stable_id() {
    let setup = Setup::without_provider();
    let server = gateway_only_server(None);
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );
    let config_path = setup.home().join("config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["model"] = json!("databricks/databricks-claude-fable-5-2");
    config["hub"]["idle_exit_ms"] = json!(200);
    write_json(&config_path, &config);

    let mut tui = support::pty::Run::spawn(&setup, 120, 32, &[], &credentials(&host));
    tui.ready();
    let picker_mark = tui.write(b"/model\r");
    let picker = tui.wait_screen(picker_mark, "the settled Databricks model picker", |grid| {
        grid.rows.iter().any(|row| row.contains("Type to search"))
            && grid
                .rows
                .iter()
                .any(|row| row.contains("databricks-claude-fable-5-2"))
            && grid
                .rows
                .iter()
                .all(|row| !row.contains("Reading the model lists"))
    });
    assert!(
        picker
            // settled: the grid the wait above returned
            .rows
            .iter()
            .any(|row| row.contains("databricks-claude-fable-5-2")),
        "the picker names the stable id: {:?}",
        // settled: the grid the wait above returned
        picker.rows
    );
    assert!(
        picker
            // settled: the grid the wait above returned
            .rows
            .iter()
            .all(|row| !row.contains("system.ai.claude-fable-5-2")),
        "the picker does not show the wire name: {:?}",
        // settled: the grid the wait above returned
        picker.rows
    );
    let quit_mark = tui.write(b"\x03\x03\r");
    tui.wait_screen(quit_mark, "the restored terminal", |s| {
        !s.alternate_screen && !s.hide_cursor
    });
    assert_eq!(tui.wait().status.code(), Some(0));
}

#[test]
fn gateway_only_claude_chat_fallback_drops_claude_route_flags() {
    let setup = Setup::without_provider();
    let server = claude_chat_fallback_server();
    let host = install(
        &setup,
        &server,
        "return {[\"claude-fable-5\"]={levels={\"low\",\"medium\"},default=\"medium\"},[\"claude-opus-4-1\"]={levels={\"low\",\"medium\"},default=\"medium\"}}\n",
    );
    for service in ["claude-fable-5", "claude-opus-4-1"] {
        let model = format!("databricks/databricks-{service}");
        let result = run(
            &setup,
            &["ask", "--model", &model, "hi"],
            &credentials(&host),
        );
        assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
        assert_eq!(result.kinds(), support::new_model_hello_kinds());
        let requests = server.requests();
        let request = requests.last().expect("chat model request was sent");
        assert_eq!(request.path, "/ai-gateway/mlflow/v1/chat/completions");
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["model"], format!("system.ai.{service}"));
        assert!(body.get("reasoning_effort").is_none(), "{body}");
        let tools = body["tools"].as_array().expect("chat request has tools");
        assert!(
            tools
                .iter()
                .all(|tool| tool["function"]["name"] != "tool_search"),
            "Claude's deferred Anthropic tools are not declared on the chat route: {body}"
        );
    }
}

#[test]
fn responses_only_service_keeps_its_omission_reason() {
    let setup = Setup::without_provider();
    let server = ProviderServer::start(responses_only_discovery()).unwrap();
    let host = install(
        &setup,
        &server,
        include_str!("../../../../providers/databricks/thinking.lua"),
    );

    let models = run(&setup, &["models", "--json"], &credentials(&host));
    assert_eq!(models.code, Some(0), "stderr: {}", models.stderr);
    assert!(
        models.stderr.contains(
            "The model `databricks/databricks-responses-only` was left out of the model list: no serving endpoint with a matching name."
        ),
        "{}",
        models.stderr
    );
    let requests = server.requests();
    assert_discovery_fetched(&requests);
    assert!(
        requests
            .iter()
            .all(|request| DISCOVERY_PATHS.contains(&request.path.as_str())),
        "no model request was sent: {requests:?}"
    );
}

// Capture lines as they arrive: waiting for `wait_with_output` would lose the
// evidence while the process is stuck.
fn package_wait(
    mut command: std::process::Command,
    deadline: ::support::deadline::Deadline,
) -> Result<Output, String> {
    use contract::clock::Clock;
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc;

    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let pid = child.id();
    let watchdog = fakes::Watchdog::group(pid);
    let start = fakes::clock::SystemClock.now();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let mut readers = Vec::new();
    for (name, pipe) in [
        (
            "stdout",
            Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
        ),
        (
            "stderr",
            Box::new(child.stderr.take().unwrap()) as Box<dyn std::io::Read + Send>,
        ),
    ] {
        let lines = Arc::clone(&lines);
        readers.push(std::thread::spawn(move || {
            for line in BufReader::new(pipe).split(b'\n') {
                match line {
                    Ok(line) => lines.lock().unwrap().push((
                        fakes::clock::SystemClock
                            .now()
                            .saturating_duration_since(start),
                        name,
                        line,
                    )),
                    Err(_) => break,
                }
            }
        }));
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        assert!(
            tx.send(child.wait()).is_ok(),
            "package wait receiver dropped"
        );
    });
    let status = match deadline.recv(&rx) {
        Ok(status) => status.unwrap(),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let snapshot = package_process_snapshot(pid);
            let captured = lines
                .lock()
                .unwrap()
                .iter()
                .map(|(elapsed, name, line)| {
                    format!(
                        "[{:.3}s] {name}: {}\n",
                        elapsed.as_secs_f64(),
                        String::from_utf8_lossy(line)
                    )
                })
                .collect::<String>();
            let kill = fakes::kill_group(pid, "KILL");
            let cleanup = ::support::deadline::Deadline::after(fakes::MUST_SUCCEED_WITHIN);
            let reaped = cleanup.recv(&rx);
            let emptied = fakes::group_empties(pid, cleanup);
            watchdog.stand_down(cleanup);
            let mut cleanup_errors = String::new();
            if !matches!(kill, Ok(true)) {
                cleanup_errors.push_str(&format!("kill group: {kill:?}\n"));
            }
            if !matches!(reaped, Ok(Ok(_))) {
                cleanup_errors.push_str(&format!("reap child: {reaped:?}\n"));
            }
            return Err(format!(
                "package test timed out (group emptied: {emptied})\n{captured}{snapshot}{cleanup_errors}"
            ));
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("package wait thread disconnected"),
    };
    assert!(
        !fakes::group_alive(pid),
        "package test left a process behind"
    );
    for reader in readers {
        reader.join().unwrap();
    }
    watchdog.stand_down(deadline.cleanup_phase());
    let lines = lines.lock().unwrap();
    let bytes = |name| {
        lines
            .iter()
            .filter(|(_, stream, _)| *stream == name)
            .flat_map(|(_, _, line)| line.iter().copied().chain(std::iter::once(b'\n')))
            .collect()
    };
    Ok(Output {
        status,
        stdout: bytes("stdout"),
        stderr: bytes("stderr"),
    })
}

fn package_process_snapshot(root: u32) -> String {
    use std::process::Command;
    let mut report = String::new();
    let listing = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output();
    let mut pids = vec![root];
    if let Ok(listing) = listing {
        let rows: Vec<(u32, u32)> = String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
            })
            .collect();
        let mut index = 0;
        while index < pids.len() {
            for &(pid, parent) in &rows {
                if parent == pids[index] && !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
            index += 1;
        }
    } else {
        report.push_str(&format!("could not list descendants: {listing:?}\n"));
    }
    for pid in pids {
        report.push_str(&format!("process {pid} and threads:\n"));
        #[cfg(target_os = "linux")]
        let args = [
            "-L",
            "-p",
            &pid.to_string(),
            "-o",
            "pid,ppid,tid,stat,time,wchan:32,args",
        ]
        .map(str::to_owned);
        #[cfg(not(target_os = "linux"))]
        let args = [
            "-M",
            "-p",
            &pid.to_string(),
            "-o",
            "pid,ppid,stat,time,wchan,command",
        ]
        .map(str::to_owned);
        match Command::new("ps").args(args).output() {
            Ok(output) => {
                report.push_str(&format!(
                    "{}{}\n",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            Err(error) => {
                report.push_str(&format!("ps failed: {error}\n"));
            }
        }
    }
    #[cfg(target_os = "linux")]
    for resource in ["cpu", "io", "memory"] {
        report.push_str(&format!(
            "/proc/pressure/{resource}:\n{}\n",
            std::fs::read_to_string(format!("/proc/pressure/{resource}"))
                .unwrap_or_else(|error| error.to_string())
        ));
    }
    report
}

#[test]
fn package_timeout_reports_output_and_processes() {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new("sh");
    command.args(["-c", "echo case-started; echo problem >&2; sleep 30 & wait"]);
    command.process_group(0);
    let report = package_wait(
        command,
        ::support::deadline::Deadline::after(fakes::MUST_SUCCEED_WITHIN),
    )
    .unwrap_err();
    assert!(report.contains("stdout: case-started"), "{report}");
    assert!(report.contains("stderr: problem"), "{report}");
    assert!(report.matches("process ").count() >= 2, "{report}");
    assert!(report.contains("sleep 30"), "{report}");
    #[cfg(target_os = "linux")]
    for resource in ["cpu", "io", "memory"] {
        assert!(
            report.contains(&format!("/proc/pressure/{resource}")),
            "{report}"
        );
    }
}

/// The package's cases are split into this many tests, so each group has
/// one test's deadline to itself (`docs/testing.md`, "Waits and timeouts").
const CASE_GROUPS: usize = 5;

/// Copies the directory `from` to `to`, leaving out the entry named `skip`.
fn copy_except(from: &std::path::Path, to: &std::path::Path, skip: Option<&str>) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name.to_str() == skip {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            copy_except(&entry.path(), &to.join(name), None);
        } else {
            std::fs::copy(entry.path(), to.join(name)).unwrap();
        }
    }
}

/// Runs `fiber extension test` on a copy of the package holding every
/// `CASE_GROUPS`th case file, starting at position `group` of the sorted list.
fn package_case_group(group: usize) {
    let setup = Setup::without_provider();
    let source =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers/databricks");
    let package = setup.root.path().join("databricks");
    copy_except(&source, &package, Some("tests"));
    std::fs::create_dir_all(package.join("tests")).unwrap();

    let mut cases: Vec<_> = std::fs::read_dir(source.join("tests"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    cases.sort();
    let cases: Vec<_> = cases.into_iter().skip(group).step_by(CASE_GROUPS).collect();
    assert!(!cases.is_empty(), "case group {group} is empty");
    for case in &cases {
        let to = package.join("tests").join(case.file_name().unwrap());
        std::fs::copy(case, to).unwrap();
    }

    let command = setup.fiber(&[
        "extension",
        "test",
        package.to_str().expect("Databricks package path is UTF-8"),
    ]);
    let output = package_wait(command, setup.deadline).unwrap_or_else(|report| panic!("{report}"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "fiber extension test exited {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code(),
    );
    for case in &cases {
        let ok = format!("ok {}", case.file_stem().unwrap().to_str().unwrap());
        assert!(
            stdout.lines().any(|line| line == ok),
            "no `{ok}` line\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}

/// Defines one test per case group, and the check that no group lacks one.
macro_rules! package_case_group_tests {
    ($($name:ident: $group:literal,)+) => {
        $(
            #[test]
            fn $name() {
                package_case_group($group);
            }
        )+

        #[test]
        fn every_databricks_package_case_group_has_a_test() {
            assert_eq!(vec![$($group),+], (0..CASE_GROUPS).collect::<Vec<_>>());
        }
    };
}

package_case_group_tests! {
    first_party_databricks_package_cases_group_0_succeed: 0,
    first_party_databricks_package_cases_group_1_succeed: 1,
    first_party_databricks_package_cases_group_2_succeed: 2,
    first_party_databricks_package_cases_group_3_succeed: 3,
    first_party_databricks_package_cases_group_4_succeed: 4,
}
