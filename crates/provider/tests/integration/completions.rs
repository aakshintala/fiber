//! `openai-completions` through the provider crate's public API: the probe
//! recordings decoded, requests on the fake provider server, and
//! cancellation from another thread.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code, helpers included"
)]

use crate::harness;
use crate::probes;
use crate::wire_tools;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use contract::events::{
    CacheLifetime, CallStatus, ReasoningCompleted, TextCompleted, TextDelta, ToolCallRequested,
};
use contract::provider::ToolChoiceSupport;
use contract::provider::{
    CallError, Delta, Finish, Input, InputSize, ModelCall, ModelRequest, Provider, Reply,
    ReplyAction, ToolDefinition,
};
use contract::shapes::Tokens;
use contract::{ActionId, ErrorCode, ProviderCallId};
use fakes::{ProviderServer, Response};
use provider::openai_completions::{Completions, decode};
use provider::{Compat, Endpoint};
use serde_json::{Value, json};

use crate::probes::Recorded;

use crate::harness::{
    completions_completed as completed_reply, completions_sse as stream, run, sent_body,
};

#[test]
fn tool_search_results_send_the_same_bytes_as_successful_text_results() {
    let server = ProviderServer::start(vec![completed_reply(), completed_reply()]).unwrap();
    let ep = endpoint(&server);
    let model = ep.reference();
    let mut req = request();
    let mut conversation = req.conversation.to_vec();
    conversation.push(Input::ToolCall {
        action_id: ActionId("a_1".into()),
        model: model.clone(),
        call: ToolCallRequested {
            name: "tool_search".into(),
            arguments: json!({"query":"q"}),
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        },
    });
    conversation.push(Input::ToolSearchResult {
        action_id: ActionId("a_1".into()),
        loaded: vec!["a".into(), "b".into()],
    });
    req.conversation = conversation.into();

    let protocol = Completions::new(ep.clone());
    run(protocol.call(&req)).0.unwrap();
    let mut conversation = req.conversation.to_vec();
    conversation[2] = Input::ToolResult {
        action_id: ActionId("a_1".into()),
        text: "Loaded: a, b.".into(),
        is_error: false,
        images: vec![],
        pdfs: vec![],
    };
    req.conversation = conversation.into();
    run(protocol.call(&req)).0.unwrap();
    let requests = server.requests();
    let pair = &requests[requests.len() - 2..];
    assert_eq!(pair[0].body, pair[1].body);
    let body: Value = serde_json::from_slice(&pair[0].body).unwrap();
    assert_eq!(
        body["messages"][3],
        json!({"role":"tool", "tool_call_id":"a_1", "content":"Loaded: a, b."})
    );
}

/// Every probe recording compiled into this test, in the order the old
/// directory walk read them: the raw directory sorted by file name.
/// Names are repo-relative paths, used as parse labels.
static RECORDINGS: LazyLock<Vec<(&str, &[u8])>> = LazyLock::new(|| {
    vec![
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openai-cache_control-on-openai.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openai-mt-max_completion_tokens.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openai-mt-max_tokens.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openai-stream-include_usage.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openai-stream-length.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openai-stream-no_include_usage.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openai-stream-reasoning-low.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openai-stream-tool.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-cc-bogus-type.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-cc-last-message.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-cc-last-tool-in-function.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-cc-last-tool-top.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-cc-system-ttl1h.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-cc-system-ttl5m.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-cc-system.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-effort-none-400.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-max_completion_tokens.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-max_tokens.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-pinned-replay-none.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-pinned-replay-reasoning.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-pinned-replay-reasoning_content.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-pinned-replay-reasoning_details.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-replay-none.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-replay-reasoning.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-replay-reasoning_content.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-replay-reasoning_details.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-stream-include_usage.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-stream-length.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-stream-no_include_usage.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-stream-reasoning.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-stream-tool.json"
        )),
    ]
});

/// The cache-shape recordings compiled into the cache-split test, sorted
/// by file name like the old directory walk.
static CACHE_RECORDINGS: LazyLock<Vec<(&str, &[u8])>> = LazyLock::new(|| {
    vec![
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-anthropic-cache/last_message.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-anthropic-cache/none.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-anthropic-cache/system.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-anthropic-cache/system_ttl_1h.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/openai-completions-probe/raw/openrouter-anthropic-cache/tool.json"
        )),
    ]
});

/// The provider-error bodies compiled into the overflow test, keyed by
/// the short name the old `recorded` closure interpolated into its path.
static PROVIDER_ERRORS: LazyLock<Vec<(&str, &[u8])>> = LazyLock::new(|| {
    vec![
        probes::bytes_fixture!(stem include_bytes!("../../../../research/provider-errors/raw/or-completions-luna.max-tokens-huge.json")),
        probes::bytes_fixture!(stem include_bytes!("../../../../research/provider-errors/raw/or-completions-luna.overflow.json")),
    ]
});

/// The compiled-in bytes recorded under `name`.
fn recording(name: &str) -> &'static [u8] {
    probes::lookup(&RECORDINGS, name)
}

/// The exchanges the probe recording `name` holds.
fn parsed(name: &str) -> Vec<probes::Exchange> {
    probes::parse(name, recording(name)).unwrap()
}

fn decoded(bytes: &[u8]) -> (Result<Reply, provider::Error>, Vec<Delta>) {
    let mut deltas = Vec::new();
    let reply = decode(bytes, &CacheLifetime::FiveMinutes, &mut |d| deltas.push(d));
    (reply, deltas)
}

fn endpoint(server: &ProviderServer) -> Endpoint {
    Endpoint {
        model: "z-ai/glm-5.3-flash".into(),
        ..harness::endpoint("openrouter", server)
    }
}

#[test]
fn wire_model_uses_override_and_id_fallback() {
    const ID: &str = "stable-model";
    const WIRE: &str = "system.ai.example";
    let server =
        ProviderServer::start([Response::stream(Vec::new()), Response::stream(Vec::new())])
            .unwrap();
    let base = Endpoint {
        model: ID.into(),
        ..endpoint(&server)
    };
    for wire_model in [Some(WIRE.to_owned()), None] {
        let (reply, _) = run(Box::new(
            Completions::new(Endpoint {
                wire_model,
                ..base.clone()
            })
            .request(&request()),
        ));
        assert!(
            reply.is_err(),
            "empty response stream should fail: {reply:?}"
        );
    }
    let requests = server.requests();
    assert_eq!(sent_body(&server, 0)["model"], WIRE);
    assert_eq!(sent_body(&server, 1)["model"], ID);
    assert_eq!(requests[0].path, "/v1/chat/completions");
    assert_eq!(requests[1].path, "/v1/chat/completions");
}

fn weather_tool() -> ToolDefinition {
    ToolDefinition {
        name: "get_weather".into(),
        description: "Weather for a city.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {"city": {"type": "string"}},
            "required": ["city"],
            "additionalProperties": false
        }),
        deferred: false,
        hosted: None,
    }
}

fn loose_tool() -> ToolDefinition {
    // research/openai-responses-probe: outside the strict subset.
    ToolDefinition {
        name: "f".into(),
        description: "Takes a and maybe b.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
            "required": ["a"]
        }),
        deferred: false,
        hosted: None,
    }
}

fn request() -> ModelRequest {
    ModelRequest {
        tools: vec![weather_tool(), loose_tool()],
        cache_lifetime: CacheLifetime::FiveMinutes,
        cache_key: "s_root".into(),
        conversation: (vec![Input::User {
            text: "What is the weather in Paris? Use the tool.".into(),
            images: Vec::new(),
        }])
        .into(),
        ..harness::request()
    }
}

fn chunk(delta: Value, finish_reason: Option<&str>) -> Value {
    json!({"id": "gen-1", "object": "chat.completion.chunk",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]})
}

fn usage(prompt: u64, cached: u64, output: u64) -> Value {
    json!({"id": "gen-1", "choices": [], "usage": {"prompt_tokens": prompt,
        "completion_tokens": output, "prompt_tokens_details": {"cached_tokens": cached}}})
}

#[track_caller]
fn send(endpoint: Endpoint, request: &ModelRequest) {
    run(Box::new(Completions::new(endpoint).request(request)))
        .0
        .unwrap();
}

fn error_code(result: Result<Reply, provider::Error>) -> (ErrorCode, String) {
    let error = result.unwrap_err();
    (error.code(), error.to_string())
}

/// What a recording holds: its text, its tool calls as (id, name, raw
/// arguments), the reasoning text, its last finish reason and its usage.
#[derive(Default)]
struct Expected {
    text: String,
    calls: BTreeMap<u64, (String, String, String)>,
    reasoning: String,
    finish: String,
    usage: Value,
}

fn expected(bytes: &[u8]) -> Expected {
    let mut want = Expected::default();
    for line in String::from_utf8_lossy(bytes).lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if chunk["usage"].is_object() {
            want.usage = chunk["usage"].clone();
        }
        let Some(choice) = chunk["choices"].get(0) else {
            continue;
        };
        let delta = &choice["delta"];
        want.text.push_str(delta["content"].as_str().unwrap_or(""));
        want.reasoning
            .push_str(delta["reasoning"].as_str().unwrap_or(""));
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            let slot = want
                .calls
                .entry(call["index"].as_u64().unwrap())
                .or_default();
            slot.0.push_str(call["id"].as_str().unwrap_or(""));
            slot.1
                .push_str(call["function"]["name"].as_str().unwrap_or(""));
            slot.2
                .push_str(call["function"]["arguments"].as_str().unwrap_or(""));
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            want.finish = reason.to_owned();
        }
    }
    want
}

/// `usage` as Fiber's tokens: OpenAI and OpenRouter count cache reads and
/// writes inside `prompt_tokens` (`docs/model-routing.md`, "openai-completions
/// facts"), and a write is always keyed `5m`.
fn tokens(usage: &Value) -> Tokens {
    let count = |pointer: &str| usage.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
    let read = count("/prompt_tokens_details/cached_tokens");
    let write = count("/prompt_tokens_details/cache_write_tokens");
    Tokens {
        input: count("/prompt_tokens") - read - write,
        cache_read: read,
        cache_write: if write > 0 {
            BTreeMap::from([("5m".to_owned(), write)])
        } else {
            BTreeMap::new()
        },
        output: count("/completion_tokens"),
    }
}

#[test]
fn every_probe_recording_decodes_into_the_actions_and_usage_it_holds() {
    let (mut streams, mut calls_seen, mut reasoned, mut statuses) = (0, 0, 0, 0);
    for (name, bytes) in RECORDINGS.iter() {
        for exchange in probes::parse(name, bytes).unwrap() {
            let label = &exchange.label;
            let bytes = match exchange.response {
                Recorded::Stream(bytes) => bytes,
                Recorded::Status(..) => {
                    statuses += 1;
                    continue;
                }
            };
            streams += 1;
            let want = expected(&bytes);
            let (reply, deltas) = decoded(&bytes);
            let reply = reply.unwrap_or_else(|e| panic!("{label}: {e}"));
            let finish = match want.finish.as_str() {
                "length" => Finish::OutputLimit,
                _ => Finish::Completed,
            };
            assert_eq!(reply.finish, finish, "{label}");
            assert_eq!(reply.text(), want.text, "{label}");
            assert_eq!(reply.tokens, tokens(&want.usage), "{label}");
            assert!(reply.generation_id.is_some(), "{label}");

            // Text deltas add up to the reply's text.
            let text: String = deltas
                .iter()
                .filter_map(|d| match d {
                    Delta::Text(t) => Some(t.text.as_str()),
                    Delta::Reasoning(_) | Delta::ToolCallArguments(_) => None,
                })
                .collect();
            assert_eq!(text, reply.text(), "{label}");

            let calls: Vec<&ToolCallRequested> = reply
                .actions
                .iter()
                .filter_map(|a| match a {
                    ReplyAction::ToolCall(c) => Some(c),
                    ReplyAction::Reasoning(_)
                    | ReplyAction::Text(_)
                    | ReplyAction::Hosted(_)
                    | ReplyAction::HostedResult { .. } => None,
                })
                .collect();
            assert_eq!(calls.len(), want.calls.len(), "{label}");
            for (n, (call, (id, name, raw))) in calls.iter().zip(want.calls.values()).enumerate() {
                calls_seen += 1;
                assert_eq!(&call.name, name, "{label}");
                assert_eq!(
                    call.provider_id,
                    Some(ProviderCallId(id.clone())),
                    "{label}"
                );
                let parsed: Value = serde_json::from_str(raw).unwrap();
                assert_eq!(call.arguments, parsed, "{label}");
                let streamed: String = deltas
                    .iter()
                    .filter_map(|d| match d {
                        Delta::ToolCallArguments(a) if a.index as usize == n => {
                            assert_eq!(a.name.as_deref(), Some(name.as_str()), "{label}");
                            Some(a.text.as_str())
                        }
                        Delta::Text(_) | Delta::Reasoning(_) | Delta::ToolCallArguments(_) => None,
                    })
                    .collect();
                assert_eq!(&streamed, raw, "{label}");
            }

            let reasoning: Vec<&ReasoningCompleted> = reply
                .actions
                .iter()
                .filter_map(|a| match a {
                    ReplyAction::Reasoning(r) => Some(r),
                    ReplyAction::ToolCall(_)
                    | ReplyAction::Text(_)
                    | ReplyAction::Hosted(_)
                    | ReplyAction::HostedResult { .. } => None,
                })
                .collect();
            if want.reasoning.is_empty() {
                assert!(reasoning.is_empty(), "{label}");
            } else {
                reasoned += 1;
                assert_eq!(reasoning.len(), 1, "{label}");
                assert_eq!(reasoning[0].text, want.reasoning, "{label}");
            }
        }
    }
    // 29 replies (8 real streams, 21 non-streamed bodies), 2 tool calls,
    // 13 with reasoning, and 2 HTTP 400s.
    assert_eq!((streams, calls_seen, reasoned, statuses), (29, 2, 13, 2));
}

#[test]
fn cache_reads_and_writes_from_openrouter_to_anthropic_are_split_out_of_input() {
    let dir = CACHE_RECORDINGS.as_slice();
    let mut runs = 0;
    for (name, bytes) in dir {
        let recorded: Value = serde_json::from_slice(bytes).unwrap();
        let hour = name.contains("1h");
        let lifetime = if hour {
            CacheLifetime::OneHour
        } else {
            CacheLifetime::FiveMinutes
        };
        for run in recorded["runs"].as_array().unwrap() {
            let bytes = stream(&[
                chunk(json!({"content": "ok"}), Some("stop")),
                json!({"id": "gen-1", "choices": [], "usage": run["usage"]}),
            ]);
            let reply = decode(&bytes[..], &lifetime, &mut |_| {}).unwrap();
            assert_eq!(reply.tokens, tokens(&run["usage"]), "{name}");
            runs += 1;
        }
    }
    assert_eq!(runs, 10);
}

#[test]
fn a_recording_served_by_the_fake_server_runs_through_the_seam() {
    let exchange = parsed("research/openai-completions-probe/raw/openrouter-stream-tool.json")
        .pop()
        .unwrap();
    let Recorded::Stream(bytes) = exchange.response else {
        panic!("expected a stream");
    };
    let server = ProviderServer::start([Response::stream(bytes.clone())]).unwrap();
    let provider: Box<dyn Provider> = Box::new(Completions::new(endpoint(&server)));
    let (reply, deltas) = run(provider.call(&request()));
    let (want, want_deltas) = decoded(&bytes);
    let mut want = want.unwrap();
    want.input_size = InputSize {
        bytes: u64::try_from(server.requests()[0].body.len()).unwrap(),
        media: false,
    };
    assert_eq!(reply.unwrap(), want);
    assert_eq!(deltas, want_deltas);

    let sent = &server.requests()[0];
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.path, "/v1/chat/completions");
    assert_ne!(sent.header("authorization"), None);
    assert!(!String::from_utf8_lossy(&sent.body).contains("sk-secret"));
    assert!(sent.header("user-agent").unwrap().starts_with("fiber/"));
    assert_eq!(sent.header("accept"), Some("text/event-stream"));
}

#[test]
fn a_request_body_has_the_chat_completions_shape() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    send(endpoint(&server), &request());
    let body = sent_body(&server, 0);
    assert_eq!(
        body,
        json!({
            "model": "z-ai/glm-5.3-flash",
            "messages": [
                {"role": "system", "content": "You are terse."},
                {"role": "user", "content": "What is the weather in Paris? Use the tool."},
            ],
            "tools": [
                {"type": "function", "function": {"name": "f",
                    "description": "Takes a and maybe b.",
                    "parameters": loose_tool().input_schema, "strict": false}},
                {"type": "function", "function": {"name": "get_weather",
                    "description": "Weather for a city.",
                    "parameters": weather_tool().input_schema, "strict": true}},
            ],
            "tool_choice": "auto",
            "prompt_cache_key": "s_root",
            "stream": true,
            "stream_options": {"include_usage": true},
        })
    );
}

#[test]
fn tool_choice_is_left_out_without_tools_and_names_a_tool_otherwise() {
    let server =
        ProviderServer::start([completed_reply(), completed_reply(), completed_reply()]).unwrap();
    let mut bare = request();
    bare.tools.clear();
    let mut named = request();
    named.tool_choice = "get_weather".into();
    let mut required = request();
    required.tool_choice = "required".into();
    for request in [bare, named, required] {
        send(endpoint(&server), &request);
    }
    let bare = sent_body(&server, 0);
    assert_eq!((bare.get("tools"), bare.get("tool_choice")), (None, None));
    assert_eq!(
        sent_body(&server, 1)["tool_choice"],
        json!({"type": "function", "function": {"name": "get_weather"}})
    );
    assert_eq!(sent_body(&server, 2)["tool_choice"], "required");
}

#[test]
fn compat_flags_and_extra_fields_come_from_model_data_only() {
    let server =
        ProviderServer::start([completed_reply(), completed_reply(), completed_reply()]).unwrap();
    let mut thinking = request();
    thinking.thinking = Some(contract::ThinkingLevel::Medium);
    // The same base URL with and without the flags: only the data decides.
    send(endpoint(&server), &thinking);
    let declared = Endpoint {
        compat: Compat {
            store: Some(false),
            max_tokens: true,
            reasoning_object: true,
            ..Compat::default()
        },
        max_output_tokens: Some(4096),
        extra_body: json!({"provider": {"sort": "price"}})
            .as_object()
            .unwrap()
            .clone(),
        ..endpoint(&server)
    };
    send(declared, &thinking);
    let limited = Endpoint {
        max_output_tokens: Some(4096),
        ..endpoint(&server)
    };
    send(limited, &thinking);

    let undeclared = sent_body(&server, 0);
    assert_eq!(undeclared["reasoning_effort"], "medium");
    for key in [
        "store",
        "provider",
        "reasoning",
        "max_tokens",
        "max_completion_tokens",
    ] {
        assert_eq!(undeclared.get(key), None, "{key}");
    }
    let body = sent_body(&server, 1);
    assert_eq!(body["store"], false);
    assert_eq!(body["provider"], json!({"sort": "price"}));
    assert_eq!(body["reasoning"], json!({"effort": "medium"}));
    assert_eq!(body.get("reasoning_effort"), None);
    assert_eq!(body["max_tokens"], 4096);
    assert_eq!(body.get("max_completion_tokens"), None);
    assert_eq!(sent_body(&server, 2)["max_completion_tokens"], 4096);
}

/// A `compat.max_tokens` endpoint sends the output limit as `max_tokens`
/// with no `max_completion_tokens`: the Databricks open-weight route
/// rejects the latter with a 400. The endpoint below carries the flag, the
/// shape `entry_for` builds for those services once the catalog row's
/// `provider_type` is neither `OPENAI` nor `GEMINI_ENTERPRISE`.
#[test]
fn a_max_tokens_endpoint_sends_the_limit_as_max_tokens() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut endpoint = endpoint(&server);
    endpoint.compat = Compat {
        max_tokens: true,
        ..Compat::default()
    };
    endpoint.max_output_tokens = Some(4096);
    let req = request();
    send(endpoint, &req);
    let body = sent_body(&server, 0);
    assert_eq!(body["max_tokens"], 4096);
    assert_eq!(body.get("max_completion_tokens"), None);
}

#[test]
fn the_output_limit_never_exceeds_the_models_limit() {
    let server =
        ProviderServer::start([completed_reply(), completed_reply(), completed_reply()]).unwrap();
    for extra in [
        json!({}),
        json!({"max_completion_tokens": 1024}),
        json!({"max_completion_tokens": 200_000}),
    ] {
        let limited = Endpoint {
            max_output_tokens: Some(64_000),
            extra_body: extra.as_object().unwrap().clone(),
            ..endpoint(&server)
        };
        send(limited, &request());
    }
    let sent: Vec<Value> = (0..3)
        .map(|n| sent_body(&server, n)["max_completion_tokens"].clone())
        .collect();
    assert_eq!(sent, [json!(64_000), json!(1024), json!(64_000)]);
}

/// Four turns: user, assistant tool call, tool result, user.
fn four_turn_conversation() -> Vec<Input> {
    vec![
        Input::User {
            text: "What is the weather in Paris?".into(),
            images: Vec::new(),
        },
        Input::ToolCall {
            action_id: ActionId("a_1".into()),
            call: ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: Some(ProviderCallId("call_1".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "openrouter/z-ai/glm-5.3-flash".into(),
        },
        Input::ToolResult {
            pdfs: Vec::new(),
            action_id: ActionId("a_1".into()),
            text: "18 C, clear".into(),
            is_error: false,
            images: Vec::new(),
        },
        Input::User {
            text: "And Rome?".into(),
            images: Vec::new(),
        },
    ]
}

fn markers() -> Endpoint {
    Endpoint {
        compat: Compat {
            anthropic: true,
            ..Compat::default()
        },
        direct: true,
        ..Endpoint::default()
    }
}

#[test]
fn declared_cache_markers_go_on_the_system_prompt_the_previous_end_and_the_new_end() {
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    let request = ModelRequest {
        conversation: (four_turn_conversation()).into(),
        previous_end: Some(3),
        sent_tools: None,
        cache_lifetime: CacheLifetime::OneHour,
        ..request()
    };
    send(
        Endpoint {
            base_url: endpoint(&server).base_url,
            ..markers()
        },
        &request,
    );
    send(endpoint(&server), &request);
    let hour = json!({"type": "ephemeral", "ttl": "1h"});
    let part = |text: &str| json!([{"type": "text", "text": text, "cache_control": hour}]);
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([
            {"role": "system", "content": part("You are terse.")},
            {"role": "user", "content": "What is the weather in Paris?"},
            {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": part("18 C, clear")},
            {"role": "user", "content": part("And Rome?")},
        ])
    );
    let unmarked = sent_body(&server, 1);
    assert!(!unmarked.to_string().contains("cache_control"));
    assert_eq!(unmarked["messages"][3]["content"], "18 C, clear");
}

#[test]
fn reasoning_goes_back_unchanged_only_to_the_model_reference_that_produced_it() {
    let exchange = parsed("research/openai-completions-probe/raw/openrouter-stream-reasoning.json")
        .pop()
        .unwrap();
    let Recorded::Stream(bytes) = exchange.response else {
        panic!("expected a stream");
    };
    let (reply, deltas) = decoded(&bytes);
    let reply = reply.unwrap();
    assert_eq!(
        deltas[..2],
        [
            Delta::Reasoning(TextDelta { text: "39".into() }),
            Delta::Reasoning(TextDelta { text: "1".into() }),
        ]
    );
    let ReplyAction::Reasoning(reasoning) = &reply.actions[0] else {
        panic!("{:?}", reply.actions);
    };
    // The streamed entries, merged by index into one.
    let item = json!({"reasoning_details": [
        {"type": "reasoning.text", "text": "391", "format": "unknown", "index": 0}]});
    assert_eq!(
        reasoning,
        &ReasoningCompleted {
            text: "391".into(),
            provider_item: Some(item.clone()),
        }
    );

    let mut conversation = request().conversation.to_vec();
    conversation.extend([
        Input::Reasoning {
            model: "openai/gpt-6-luna".into(),
            text: "another model's thoughts".into(),
            provider_item: Some(json!({"reasoning_content": "other"})),
        },
        Input::Reasoning {
            model: "openrouter/z-ai/glm-5.3-flash".into(),
            text: "391".into(),
            provider_item: Some(item),
        },
        Input::Assistant {
            model: "openrouter/z-ai/glm-5.3-flash".into(),
            text: "Checking.".into(),
            provider_item: None,
        },
        Input::ToolCall {
            action_id: ActionId("a_1".into()),
            call: ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: None,
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "openrouter/z-ai/glm-5.3-flash".into(),
        },
        Input::ToolResult {
            pdfs: Vec::new(),
            action_id: ActionId("a_1".into()),
            text: "18 C, clear".into(),
            is_error: false,
            images: Vec::new(),
        },
        Input::Assistant {
            model: "openrouter/z-ai/glm-5.3-flash".into(),
            text: String::new(),
            provider_item: None,
        },
    ]);
    let server = ProviderServer::start([completed_reply()]).unwrap();
    send(
        endpoint(&server),
        &ModelRequest {
            conversation: conversation.into(),
            ..request()
        },
    );
    let body = sent_body(&server, 0);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "You are terse."},
            {"role": "user", "content": "What is the weather in Paris? Use the tool."},
            {"role": "assistant", "content": "Checking.",
             "reasoning_details": [{"type": "reasoning.text", "text": "391",
                "format": "unknown", "index": 0}],
             "tool_calls": [{"id": "a_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "a_1", "content": "18 C, clear"},
        ])
    );
    assert!(!body.to_string().contains("another model"));
}

#[test]
fn a_tool_call_with_empty_argument_text_records_an_empty_object() {
    let call = |arguments: &str| {
        let chunks = [chunk(
            json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
                "function": {"name": "f", "arguments": arguments}}]}),
            Some("tool_calls"),
        )];
        let reply = decoded(&stream(&chunks)).0.unwrap();
        let [ReplyAction::ToolCall(call)] = reply.actions.as_slice() else {
            panic!("{:?}", reply.actions);
        };
        call.arguments.clone()
    };
    assert_eq!(call(""), json!({}));
    assert_eq!(call("{\"a\":"), json!("{\"a\":"));
}

#[test]
fn a_tool_call_whose_arguments_are_an_array_records_the_array() {
    let chunks = [chunk(
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
            "function": {"name": "f", "arguments": "[1,2]"}}]}),
        Some("tool_calls"),
    )];
    let reply = decoded(&stream(&chunks)).0.unwrap();
    let [ReplyAction::ToolCall(call)] = reply.actions.as_slice() else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(call.arguments, json!([1, 2]));
}

#[test]
fn each_finish_reason_maps_as_the_docs_say_and_an_unknown_one_fails() {
    let end = |reason: &str| decoded(&stream(&[chunk(json!({"content": "a"}), Some(reason))])).0;
    for reason in ["stop", "tool_calls", "function_call"] {
        assert_eq!(end(reason).unwrap().finish, Finish::Completed, "{reason}");
    }
    assert_eq!(end("length").unwrap().finish, Finish::OutputLimit);
    assert_eq!(error_code(end("content_filter")).0, ErrorCode::Refused);
    let (code, message) = error_code(end("network_error"));
    assert_eq!(code, ErrorCode::UnknownStopReason);
    assert!(message.contains("network_error"), "{message}");
    // OpenRouter's `error` with no error body.
    assert_eq!(error_code(end("error")).0, ErrorCode::StreamIncomplete);
}

#[test]
fn a_stream_cut_short_fails_the_call() {
    let no_done = format!("data: {}\n\n", chunk(json!({"content": "a"}), Some("stop")));
    let (code, message) = error_code(decoded(no_done.as_bytes()).0);
    assert_eq!(code, ErrorCode::StreamIncomplete);
    assert!(message.contains("[DONE]"), "{message}");
    let (code, _) = error_code(decoded(&stream(&[chunk(json!({"content": "a"}), None)])).0);
    assert_eq!(code, ErrorCode::StreamIncomplete);
    let (code, _) = error_code(decoded(b"data: {not json}\n\n").0);
    assert_eq!(code, ErrorCode::StreamIncomplete);
}

#[test]
fn a_policy_refusal_fails_the_call_as_refused() {
    let (code, message) = error_code(
        decoded(&stream(&[
            chunk(json!({"refusal": "I can't help"}), None),
            chunk(json!({"refusal": " with that."}), Some("stop")),
        ]))
        .0,
    );
    assert_eq!(code, ErrorCode::Refused);
    assert!(message.contains("I can't help with that."), "{message}");
}

#[test]
fn an_error_chunk_mid_stream_fails_the_call_and_drops_what_it_streamed() {
    // research/provider-errors/raw/or-completions-luna.overflow-dense-stream.json
    let overflow = json!({"id": "gen-1", "object": "chat.completion.chunk", "choices": [],
        "error": {"code": 400, "message": "Your input exceeds the context window of this model. Please adjust your input and try again.",
        "metadata": {"error_type": "invalid_request", "provider_code": "context_length_exceeded"}}});
    let mut bytes = b": OPENROUTER PROCESSING\n\n".to_vec();
    bytes.extend(stream(&[
        chunk(json!({"content": "Checking"}), None),
        overflow,
    ]));
    let server = ProviderServer::start([Response::stream(bytes)]).unwrap();
    let (result, deltas) = run(Box::new(
        Completions::new(endpoint(&server)).request(&request()),
    ));
    let Err(CallError::Failed { failure, .. }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(failure.code, ErrorCode::ContextOverflow);
    assert_eq!(failure.provider.unwrap().status.unwrap(), 200);
    assert_eq!(
        deltas,
        [Delta::Text(TextDelta {
            text: "Checking".into()
        })]
    );
    let failed = |code: Value| {
        let error = json!({"choices": [], "error": {"code": code, "message": "m"}});
        error_code(decoded(&stream(&[error])).0).0
    };
    assert_eq!(
        failed(json!("server_error")),
        ErrorCode::ProviderUnavailable
    );
    assert_eq!(failed(json!(502)), ErrorCode::StreamIncomplete);
}

#[test]
fn an_overflow_status_is_told_apart_from_a_max_tokens_one() {
    let recorded = |name: &str| -> String {
        let bytes = PROVIDER_ERRORS
            .iter()
            .find(|(entry, _)| *entry == name)
            .unwrap_or_else(|| panic!("unknown provider error {name}"))
            .1;
        let wrapper: Value = serde_json::from_slice(bytes).unwrap();
        wrapper["body"].as_str().unwrap().to_owned()
    };
    let server = ProviderServer::start([
        // OpenRouter's own size check: an input too long, then a `max_tokens`
        // too large, which its numbers tell apart (`docs/errors.md`,
        // "Recognising a context overflow").
        Response::status(400, recorded("or-completions-luna.overflow")),
        Response::status(400, recorded("or-completions-luna.max-tokens-huge")),
        Response::status(
            400,
            json!({"error": {"code": "context_length_exceeded", "message": "Too long."}})
                .to_string(),
        ),
        Response::status(429, "{}").header("retry-after", "7"),
    ])
    .unwrap();
    let completions = Completions::new(endpoint(&server));
    let failures: Vec<_> = (0..4)
        .map(|_| match run(Box::new(completions.request(&request()))).0 {
            Err(CallError::Failed { failure, .. }) => failure,
            other => panic!("{other:?}"),
        })
        .collect();
    let codes: Vec<ErrorCode> = failures.iter().map(|f| f.code.clone()).collect();
    assert_eq!(
        codes,
        [
            ErrorCode::ContextOverflow,
            ErrorCode::InvalidRequest,
            ErrorCode::ContextOverflow,
            ErrorCode::RateLimited,
        ]
    );
    assert_eq!(failures[3].retry_after_ms, Some(7000));
}

#[test]
fn an_assistants_calls_fold_into_one_message_and_reasoning_alone_keeps_a_content() {
    let call = |id: &str| Input::ToolCall {
        action_id: ActionId(id.into()),
        call: ToolCallRequested {
            name: "get_weather".into(),
            arguments: json!({"city": id}),
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        },
        model: "openrouter/z-ai/glm-5.3-flash".into(),
    };
    let result = |id: &str| Input::ToolResult {
        pdfs: Vec::new(),
        action_id: ActionId(id.into()),
        text: "ok".into(),
        is_error: false,
        images: Vec::new(),
    };
    let reasoning = Input::Reasoning {
        model: "openrouter/z-ai/glm-5.3-flash".into(),
        text: "hm".into(),
        provider_item: Some(json!({"reasoning_content": "hm"})),
    };
    let mut conversation = request().conversation.to_vec();
    conversation.extend([call("a"), call("b"), result("a"), result("b"), reasoning]);
    let server = ProviderServer::start([completed_reply()]).unwrap();
    send(
        endpoint(&server),
        &ModelRequest {
            conversation: conversation.into(),
            ..request()
        },
    );
    let messages = sent_body(&server, 0)["messages"].clone();
    let ids: Vec<&str> = messages[2]["tool_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a", "b"]);
    assert_eq!(messages[2].get("content"), None);
    assert_eq!(
        messages[5],
        json!({"role": "assistant", "content": "", "reasoning_content": "hm"})
    );
}

#[test]
fn reasoning_in_its_own_field_is_kept_under_that_field() {
    let (reply, deltas) = decoded(&stream(&[
        chunk(json!({"reasoning_content": "Think"}), None),
        chunk(
            json!({"reasoning_content": "ing.", "content": "Done."}),
            Some("stop"),
        ),
    ]));
    assert_eq!(
        reply.unwrap().actions,
        [
            ReplyAction::Reasoning(ReasoningCompleted {
                text: "Thinking.".into(),
                provider_item: Some(json!({"reasoning_content": "Thinking."})),
            }),
            ReplyAction::Text(TextCompleted {
                text: "Done.".into(),
                provider_item: None,
            }),
        ]
    );
    assert_eq!(
        deltas[0],
        Delta::Reasoning(TextDelta {
            text: "Think".into()
        })
    );
}

#[test]
fn reasoning_details_merge_by_index_and_type() {
    let details = |entries: Value| chunk(json!({"reasoning_details": entries}), None);
    let (reply, deltas) = decoded(&stream(&[
        details(json!([{"type": "reasoning.text", "index": 0, "text": "a"},
            {"type": "reasoning.encrypted", "index": 0, "data": "x"}])),
        details(json!([{"type": "reasoning.text", "index": 0, "text": "b", "signature": "sig"}])),
        details(json!([{"type": "reasoning.text", "index": 0, "signature": null}])),
        chunk(json!({}), Some("stop")),
    ]));
    let ReplyAction::Reasoning(reasoning) = &reply.unwrap().actions[0] else {
        panic!("expected reasoning");
    };
    assert_eq!(
        reasoning.provider_item,
        Some(json!({"reasoning_details": [
            {"type": "reasoning.text", "index": 0, "text": "ab", "signature": "sig"},
            {"type": "reasoning.encrypted", "index": 0, "data": "x"},
        ]}))
    );
    assert_eq!(reasoning.text, "ab");
    assert_eq!(deltas.len(), 2);
}

#[test]
fn tool_call_deltas_without_an_index_are_told_apart_by_id() {
    let calls = |calls: Value| chunk(json!({"tool_calls": calls}), None);
    let (reply, deltas) = decoded(&stream(&[
        calls(
            json!([{"id": "c1", "function": {"name": "get_weather", "arguments": "{\"city\":"}}]),
        ),
        calls(json!([{"function": {"arguments": "\"Paris\"}"}}])),
        calls(json!([{"id": "c2", "function": {"name": "f", "arguments": "{}"}}])),
        chunk(json!({}), Some("tool_calls")),
    ]));
    let actions = reply.unwrap().actions;
    assert_eq!(
        actions,
        [
            ReplyAction::ToolCall(ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: Some(ProviderCallId("c1".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            }),
            ReplyAction::ToolCall(ToolCallRequested {
                name: "f".into(),
                arguments: json!({}),
                provider_id: Some(ProviderCallId("c2".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            }),
        ]
    );
    let indices: Vec<u32> = deltas
        .iter()
        .map(|d| match d {
            Delta::ToolCallArguments(a) => a.index,
            Delta::Text(_) | Delta::Reasoning(_) => panic!("{d:?}"),
        })
        .collect();
    assert_eq!(indices, [0, 0, 1]);
}

#[test]
fn compat_flags_are_read_from_the_models_data_and_unset_when_absent() {
    let data = json!({"store": false, "max_tokens": true, "reasoning_object": "yes",
        "anthropic": true, "gemini": true, "cache_key_field": "session_id"});
    assert_eq!(
        Compat::from_data(data.as_object().unwrap()),
        Compat {
            store: Some(false),
            max_tokens: true,
            reasoning_object: false,
            anthropic: true,
            gemini: true,
            cache_key_field: Some("session_id".into()),
            thinking_budget: false,
            thinking_display: false,
            reasoning_summary: false,
            bearer: false,
            no_strict: false,
            bedrock_invoke: false,
            vertex_raw_predict: false,
            cache_point: false,
            reasoning_field: None,
            tool_choice: None,
        }
    );
    assert_eq!(
        Compat::from_data(&serde_json::Map::new()),
        Compat::default()
    );
}

#[test]
fn an_anthropic_model_gets_anthropics_strict_limits() {
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    let mut tools: Vec<ToolDefinition> = (0..21)
        .map(|i| ToolDefinition {
            name: format!("tool_{i:02}"),
            ..weather_tool()
        })
        .collect();
    tools.push(ToolDefinition {
        name: "a_enum".into(),
        input_schema: json!({
            "type": "object",
            "properties": {"pick": {"type": "string", "enum": [["x"]]}},
            "required": ["pick"],
            "additionalProperties": false
        }),
        ..weather_tool()
    });
    let request = ModelRequest { tools, ..request() };
    let strict = |n: usize| -> Vec<bool> {
        sent_body(&server, n)["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["strict"].as_bool().unwrap())
            .collect()
    };
    send(
        Endpoint {
            base_url: endpoint(&server).base_url,
            ..markers()
        },
        &request,
    );
    send(endpoint(&server), &request);
    let anthropic = strict(0);
    assert!(!anthropic[0], "an enum with an array value");
    assert_eq!(anthropic.iter().filter(|s| **s).count(), 20);
    assert!(!anthropic[21]);
    assert!(strict(1).iter().all(|s| *s), "OpenAI's own limits only");
}

#[test]
fn reasoning_details_without_an_index_are_kept_as_they_came() {
    let details = |entries: Value| chunk(json!({"reasoning_details": entries}), None);
    let first = json!({"type": "reasoning.encrypted", "id": "r1", "data": "x"});
    let second = json!({"type": "reasoning.encrypted", "id": "r2", "data": "y"});
    let (reply, _) = decoded(&stream(&[
        details(json!([first])),
        details(json!([second])),
        details(json!([{"type": "reasoning.text", "index": 0, "id": "a", "text": "p"}])),
        details(json!([{"type": "reasoning.text", "index": 0, "id": "b", "text": "q"}])),
        // A piece without an id continues the one with its index.
        details(json!([{"type": "reasoning.text", "index": 0, "text": "r"}])),
        chunk(json!({}), Some("stop")),
    ]));
    let ReplyAction::Reasoning(reasoning) = &reply.unwrap().actions[0] else {
        panic!("expected reasoning");
    };
    assert_eq!(
        reasoning.provider_item,
        Some(json!({"reasoning_details": [first, second,
            {"type": "reasoning.text", "index": 0, "id": "a", "text": "p"},
            {"type": "reasoning.text", "index": 0, "id": "b", "text": "qr"}]}))
    );
}

#[test]
fn a_declared_cache_key_field_carries_the_cache_key() {
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    send(
        Endpoint {
            compat: Compat {
                cache_key_field: Some("session_id".into()),
                ..Compat::default()
            },
            ..endpoint(&server)
        },
        &request(),
    );
    send(endpoint(&server), &request());
    let body = sent_body(&server, 0);
    assert_eq!(body["session_id"], "s_root");
    assert_eq!(body["prompt_cache_key"], "s_root");
    assert_eq!(sent_body(&server, 1).get("session_id"), None);
}

/// A Gemini endpoint: the flag as the model's data declares it.
fn gemini_endpoint(server: &ProviderServer) -> Endpoint {
    let data = json!({"gemini": true});
    Endpoint {
        compat: Compat::from_data(data.as_object().unwrap()),
        ..endpoint(server)
    }
}

#[test]
fn gemini_body_omits_stream_options_and_prompt_cache_key() {
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    send(gemini_endpoint(&server), &request());
    // An `extra_body` naming both keys still sends neither on a Gemini
    // endpoint: the gating strips them after the merge.
    send(
        Endpoint {
            extra_body: json!({"prompt_cache_key": "smuggled",
                "stream_options": {"include_usage": true}})
            .as_object()
            .unwrap()
            .clone(),
            ..gemini_endpoint(&server)
        },
        &request(),
    );
    for n in 0..2 {
        let body = sent_body(&server, n);
        assert_eq!(body.get("prompt_cache_key"), None, "request {n}: {body}");
        assert_eq!(body.get("stream_options"), None, "request {n}: {body}");
    }
}

#[test]
fn a_write_decodes_under_five_minutes_for_an_hour_request() {
    let bytes = stream(&[
        chunk(json!({"content": "hi"}), Some("stop")),
        json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 1,
            "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 8}}}),
    ]);
    let reply = decode(&bytes[..], &CacheLifetime::OneHour, &mut |_| {}).unwrap();
    assert_eq!(
        reply.tokens.cache_write,
        BTreeMap::from([("5m".to_owned(), 8)])
    );
}

#[test]
fn a_cache_write_is_keyed_five_minutes_whatever_the_request_lifetime() {
    let written = || {
        Response::stream(stream(&[
            chunk(json!({"content": "hi"}), Some("stop")),
            json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 1,
                "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 8}}}),
        ]))
    };
    let server = ProviderServer::start([written(), written(), written()]).unwrap();
    let hour = ModelRequest {
        cache_lifetime: CacheLifetime::OneHour,
        ..request()
    };
    let five = ModelRequest {
        cache_lifetime: CacheLifetime::FiveMinutes,
        ..request()
    };
    let base_url = endpoint(&server).base_url;
    // Fiber's own markers, at the request's lifetime: 1 hour, then 5
    // minutes. The write still counts under 5 minutes either way.
    let marked_hour = Endpoint {
        base_url: base_url.clone(),
        ..markers()
    };
    let marked_five = Endpoint {
        base_url: base_url.clone(),
        ..markers()
    };
    let mut keys = Vec::new();
    for (endpoint, request) in [
        (marked_hour, &hour),
        (marked_five, &five),
        (endpoint(&server), &hour),
    ] {
        let reply = run(Box::new(Completions::new(endpoint).request(request)))
            .0
            .unwrap();
        keys.push(reply.tokens.cache_write.into_keys().collect::<Vec<_>>());
    }
    assert_eq!(keys, [["5m"], ["5m"], ["5m"]]);
}

#[test]
fn wire_tools_is_what_the_request_sends() {
    let tools = wire_tools::wire_tools_fixture();
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let endpoint = Endpoint {
        compat: provider::Compat {
            anthropic: true,
            ..Default::default()
        },
        ..endpoint(&server)
    };
    let completions = Completions::new(endpoint.clone());
    let wired: Vec<Value> = completions
        .wire_tools(&tools)
        .into_iter()
        .map(Value::Object)
        .collect();
    let mut request = request();
    request.tools = tools;
    send(endpoint, &request);
    let sent = sent_body(&server, 0)["tools"].clone();
    assert_eq!(Value::Array(wired), sent);
    let strict: Vec<bool> = sent
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["strict"].as_bool().unwrap())
        .collect();
    assert_eq!(strict.iter().filter(|s| **s).count(), 20);
    let by_name = |name: &str| {
        sent.as_array()
            .unwrap()
            .iter()
            .find(|t| t["function"]["name"] == name)
            .unwrap()["function"]["strict"]
            .clone()
    };
    assert_eq!(by_name("a_loose"), json!(false));
    assert_eq!(by_name("z_enum"), json!(false));
}

/// A tool whose nullable unions nest in objects and arrays, in both orders.
fn nullable_tool() -> ToolDefinition {
    ToolDefinition {
        name: "lookup".into(),
        description: "Looks things up.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "city": {"type": ["string", "null"]},
                "tags": {"type": "array", "items": {"type": ["null", "integer"]}},
                "filter": {"type": "object", "properties": {
                    "since": {"type": ["string", "null"]},
                    "depth": {"type": "array", "items": {"type": "object",
                        "properties": {"level": {"type": ["boolean", "null"]}}}}
                }}
            },
            "required": ["city"],
            "additionalProperties": false
        }),
        deferred: false,
        hosted: None,
    }
}

#[test]
fn gemini_nullable_type_arrays_rewrite_at_every_depth() {
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    for endpoint in [gemini_endpoint(&server), endpoint(&server)] {
        let request = ModelRequest {
            tools: vec![nullable_tool()],
            ..request()
        };
        send(endpoint, &request);
    }
    let gemini = &sent_body(&server, 0)["tools"][0]["function"]["parameters"];
    assert_eq!(
        gemini["properties"]["city"],
        json!({"type": "string", "nullable": true})
    );
    assert_eq!(
        gemini["properties"]["tags"]["items"],
        json!({"type": "integer", "nullable": true})
    );
    assert_eq!(
        gemini["properties"]["filter"]["properties"]["since"],
        json!({"type": "string", "nullable": true})
    );
    assert_eq!(
        gemini["properties"]["filter"]["properties"]["depth"]["items"]["properties"]["level"],
        json!({"type": "boolean", "nullable": true})
    );
    // The rewrite keeps what it does not rewrite.
    assert_eq!(gemini["required"], json!(["city"]));
    assert_eq!(gemini["additionalProperties"], json!(false));
    // Without the flag the schema goes over exactly as declared.
    assert_eq!(
        sent_body(&server, 1)["tools"][0]["function"]["parameters"],
        nullable_tool().input_schema
    );
}

/// Unions the rewrite must refuse, beside the one it forces: two non-null
/// members, exactly `["null"]`, two nulls, three members and bare `"null"`
/// stay as declared; a required `nullable: true` wins over `false`; and an
/// object inside an `enum` value is data, not a schema, so it stays
/// byte-identical.
fn degenerate_tool() -> ToolDefinition {
    ToolDefinition {
        name: "f".into(),
        description: "Degenerate unions.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "pair": {"type": ["string", "number"]},
                "nothing": {"type": ["null"]},
                "duo": {"type": ["null", "null"]},
                "trio": {"type": ["string", "null", "integer"]},
                "nil": {"type": "null"},
                "forced": {"type": ["string", "null"], "nullable": false},
                "picked": {"type": "string", "enum": [{"type": ["string", "null"]}]},
            },
            "required": ["pair", "nothing", "duo", "trio", "nil", "forced", "picked"],
            "additionalProperties": false
        }),
        deferred: false,
        hosted: None,
    }
}

#[test]
fn gemini_nullable_rewrite_leaves_degenerate_alone_and_forces_nullable_true() {
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    for endpoint in [gemini_endpoint(&server), endpoint(&server)] {
        let request = ModelRequest {
            tools: vec![degenerate_tool()],
            ..request()
        };
        send(endpoint, &request);
    }
    let mut rewritten = degenerate_tool().input_schema;
    rewritten["properties"]["forced"] = json!({"type": "string", "nullable": true});
    assert_eq!(
        sent_body(&server, 0)["tools"][0]["function"]["parameters"],
        rewritten
    );
    assert_eq!(
        sent_body(&server, 1)["tools"][0]["function"]["parameters"],
        degenerate_tool().input_schema
    );
}

#[test]
fn a_failed_tool_result_sends_the_same_bytes_as_a_success() {
    // Chat Completions defines no error field on a tool message
    // (`ChatCompletionRequestToolMessage`: `role, content, tool_call_id`),
    // so the flag is ignored.
    let conversation = |is_error: bool| {
        vec![
            Input::ToolCall {
                action_id: ActionId("a_1".into()),
                call: ToolCallRequested {
                    name: "get_weather".into(),
                    arguments: json!({"city": "Paris"}),
                    provider_id: Some(ProviderCallId("call_1".into())),
                    repair: None,
                    ran_by: None,
                    provider_item: None,
                },
                model: "openrouter/z-ai/glm-5.3-flash".into(),
            },
            Input::ToolResult {
                pdfs: Vec::new(),
                action_id: ActionId("a_1".into()),
                text: "boom".into(),
                is_error,
                images: Vec::new(),
            },
        ]
    };
    let messages = |is_error: bool| {
        let server = ProviderServer::start([completed_reply()]).unwrap();
        send(
            endpoint(&server),
            &ModelRequest {
                conversation: (conversation(is_error)).into(),
                ..request()
            },
        );
        sent_body(&server, 0)["messages"].clone()
    };
    assert_eq!(
        messages(true),
        json!([
            {"role": "system", "content": "You are terse."},
            {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "boom"},
        ])
    );
    assert_eq!(messages(true), messages(false));
}

/// A call and its result, the result carrying `images`.
fn image_turn(
    action: &str,
    call_id: &str,
    text: &str,
    images: Vec<contract::provider::ImageRef>,
) -> Vec<Input> {
    vec![
        Input::ToolCall {
            action_id: ActionId(action.into()),
            call: ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: Some(ProviderCallId(call_id.into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "openrouter/z-ai/glm-5.3-flash".into(),
        },
        Input::ToolResult {
            pdfs: Vec::new(),
            action_id: ActionId(action.into()),
            text: text.into(),
            is_error: false,
            images,
        },
    ]
}

fn png_ref(path: &str) -> contract::provider::ImageRef {
    contract::provider::ImageRef {
        path: path.into(),
        mime_type: "image/png".into(),
        width: 2,
        height: 1,
    }
}

fn image_media() -> std::sync::Arc<contract::provider::Media> {
    // "abcd" is `YWJjZA==`, "wxyz" is `d3h5eg==`.
    harness::media(&[
        ("artifacts/i_1.png", b"abcd"),
        ("artifacts/i_2.png", b"wxyz"),
    ])
}

fn image_url(data: &str) -> Value {
    json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{data}")}})
}

#[test]
fn a_tool_results_image_goes_in_a_user_message_after_the_tool_message() {
    let media = image_media();
    let mut conversation = vec![Input::User {
        text: "What is the weather in Paris?".into(),
        images: Vec::new(),
    }];
    conversation.extend(image_turn(
        "a_1",
        "call_1",
        "Image: 2x1 image/png.\n",
        vec![png_ref("artifacts/i_1.png")],
    ));
    let request = ModelRequest {
        conversation: conversation.into(),
        media: media.clone(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    let endpoint = endpoint(&server);
    send(endpoint.clone(), &request);
    send(endpoint, &request);
    let bodies: Vec<Vec<u8>> = server.requests().into_iter().map(|r| r.body).collect();
    assert_eq!(bodies[0], bodies[1], "a resume sends the same bytes");
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([
            {"role": "system", "content": "You are terse."},
            {"role": "user", "content": "What is the weather in Paris?"},
            {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "Image: 2x1 image/png.\n"},
            {"role": "user", "content": [image_url("YWJjZA==")]},
        ])
    );
}

/// A call and its result, the result carrying a PDF.
fn pdf_turn(action: &str, call_id: &str, pdf: contract::provider::PdfRef) -> Vec<Input> {
    vec![
        Input::ToolCall {
            action_id: ActionId(action.into()),
            call: ToolCallRequested {
                name: "read".into(),
                arguments: json!({"path": "a.pdf"}),
                provider_id: Some(ProviderCallId(call_id.into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "openrouter/z-ai/glm-5.3-flash".into(),
        },
        Input::ToolResult {
            action_id: ActionId(action.into()),
            text: "PDF: 2 pages.\n".into(),
            is_error: false,
            images: Vec::new(),
            pdfs: vec![pdf],
        },
    ]
}

fn pdf_ref(
    path: &str,
    pages: Option<Vec<contract::provider::ImageRef>>,
) -> contract::provider::PdfRef {
    contract::provider::PdfRef {
        path: path.into(),
        page_count: 2,
        pages,
    }
}

#[test]
fn a_tool_results_pdf_pages_go_in_a_user_message_after_the_tool_message() {
    let media = image_media();
    let conversation = pdf_turn(
        "a_1",
        "call_1",
        pdf_ref(
            "artifacts/p_1.pdf",
            Some(vec![
                png_ref("artifacts/i_1.png"),
                png_ref("artifacts/i_2.png"),
            ]),
        ),
    );
    let request = ModelRequest {
        conversation: conversation.into(),
        media: media.clone(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    let endpoint = endpoint(&server);
    send(endpoint.clone(), &request);
    send(endpoint, &request);
    let bodies: Vec<Vec<u8>> = server.requests().into_iter().map(|r| r.body).collect();
    assert_eq!(bodies[0], bodies[1], "a resume sends the same bytes");
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([
            {"role": "system", "content": "You are terse."},
            {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "read", "arguments": "{\"path\":\"a.pdf\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "PDF: 2 pages.\n"},
            {"role": "user", "content": [image_url("YWJjZA=="), image_url("d3h5eg==")]},
        ])
    );
}

#[test]
fn a_pdf_without_pages_adds_no_user_message() {
    let media = image_media();
    let conversation = pdf_turn("a_1", "call_1", pdf_ref("artifacts/p_1.pdf", None));
    let request = ModelRequest {
        conversation: conversation.into(),
        media: media.clone(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    send(endpoint(&server), &request);
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([
            {"role": "system", "content": "You are terse."},
            {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "read", "arguments": "{\"path\":\"a.pdf\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "PDF: 2 pages.\n"},
        ])
    );
}

#[test]
fn pdf_pages_from_parallel_results_share_one_user_message_in_order() {
    let media = image_media();
    // Two parallel calls, then their results: one run of tool messages,
    // the first carrying a PDF with two pages.
    let (first, second) = (
        pdf_turn(
            "a_1",
            "call_1",
            pdf_ref(
                "artifacts/p_1.pdf",
                Some(vec![
                    png_ref("artifacts/i_1.png"),
                    png_ref("artifacts/i_2.png"),
                ]),
            ),
        ),
        image_turn(
            "a_2",
            "call_2",
            "Image: 2x1 image/png.\n",
            vec![png_ref("artifacts/i_1.png")],
        ),
    );
    let conversation = vec![
        first[0].clone(),
        second[0].clone(),
        first[1].clone(),
        second[1].clone(),
    ];
    let request = ModelRequest {
        conversation: conversation.into(),
        media: media.clone(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    send(endpoint(&server), &request);
    let messages = sent_body(&server, 0)["messages"].clone();
    let roles: Vec<&str> = messages
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["system", "assistant", "tool", "tool", "user"]);
    assert_eq!(
        messages[4]["content"],
        json!([
            image_url("YWJjZA=="),
            image_url("d3h5eg=="),
            image_url("YWJjZA==")
        ])
    );
}

#[test]
fn images_from_parallel_results_share_one_user_message_in_order() {
    let media = image_media();
    // Two parallel calls, then their results: one run of tool messages.
    let (first, second) = (
        image_turn(
            "a_1",
            "call_1",
            "Image: 2x1 image/png.\n",
            vec![png_ref("artifacts/i_1.png")],
        ),
        image_turn(
            "a_2",
            "call_2",
            "Image: 2x1 image/png.\n",
            vec![png_ref("artifacts/i_2.png")],
        ),
    );
    let conversation = vec![
        first[0].clone(),
        second[0].clone(),
        first[1].clone(),
        second[1].clone(),
    ];
    let request = ModelRequest {
        conversation: conversation.into(),
        media: media.clone(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    send(endpoint(&server), &request);
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([
            {"role": "system", "content": "You are terse."},
            {"role": "assistant", "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}},
                {"id": "call_2", "type": "function",
                 "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "Image: 2x1 image/png.\n"},
            {"role": "tool", "tool_call_id": "call_2", "content": "Image: 2x1 image/png.\n"},
            {"role": "user", "content": [image_url("YWJjZA=="), image_url("d3h5eg==")]},
        ])
    );
}

#[test]
fn a_user_turn_after_a_tool_result_comes_after_the_image_message() {
    let media = image_media();
    let mut conversation = vec![Input::User {
        text: "What is the weather in Paris?".into(),
        images: Vec::new(),
    }];
    conversation.extend(image_turn(
        "a_1",
        "call_1",
        "Image: 2x1 image/png.\n",
        vec![png_ref("artifacts/i_1.png")],
    ));
    conversation.push(Input::User {
        text: "And Rome?".into(),
        images: Vec::new(),
    });
    let request = ModelRequest {
        conversation: conversation.into(),
        media: media.clone(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    send(endpoint(&server), &request);
    let messages = sent_body(&server, 0)["messages"].clone();
    let roles: Vec<&str> = messages
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        ["system", "user", "assistant", "tool", "user", "user"]
    );
    assert_eq!(messages[3]["content"], "Image: 2x1 image/png.\n");
    assert_eq!(messages[4]["content"], json!([image_url("YWJjZA==")]));
    assert_eq!(messages[5]["content"], "And Rome?");
}

#[test]
fn a_text_only_model_sends_no_image_message_and_the_result_says_so() {
    let media = image_media();
    let mut conversation = vec![Input::User {
        text: "What is the weather in Paris?".into(),
        images: Vec::new(),
    }];
    conversation.extend(image_turn(
        "a_1",
        "call_1",
        "Image: 2x1 image/png.\n",
        vec![png_ref("artifacts/i_1.png")],
    ));
    let request = ModelRequest {
        conversation: conversation.into(),
        media: media.clone(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let endpoint = Endpoint {
        text_only: true,
        ..endpoint(&server)
    };
    send(endpoint, &request);
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([
            {"role": "system", "content": "You are terse."},
            {"role": "user", "content": "What is the weather in Paris?"},
            {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1",
             "content": "Image: 2x1 image/png.\n[Image artifacts/i_1.png left out: this model does not take images.]"},
        ])
    );
}

#[test]
fn the_image_message_carries_the_cache_marker_as_the_new_and_previous_end() {
    let media = image_media();
    let mut conversation = vec![Input::User {
        text: "What is the weather in Paris?".into(),
        images: Vec::new(),
    }];
    conversation.extend(image_turn(
        "a_1",
        "call_1",
        "18 C, clear",
        vec![png_ref("artifacts/i_1.png")],
    ));
    let hour = json!({"type": "ephemeral", "ttl": "1h"});
    let marked_image = |lifetime: &Value| {
        json!([{"type": "image_url",
            "image_url": {"url": "data:image/png;base64,YWJjZA=="},
            "cache_control": lifetime}])
    };
    let send_with = |server: &ProviderServer, previous_end: Option<usize>| {
        send(
            Endpoint {
                base_url: endpoint(server).base_url,
                ..markers()
            },
            &ModelRequest {
                conversation: (conversation.clone()).into(),
                media: media.clone(),
                previous_end,
                cache_lifetime: CacheLifetime::OneHour,
                ..request()
            },
        );
    };
    // As the last message, the image message carries the new end's marker
    // on its last part.
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    send_with(&server, None);
    send_with(&server, Some(3));
    let new_end = sent_body(&server, 0);
    assert_eq!(
        new_end["messages"][4]["content"],
        marked_image(&hour),
        "the image message is the last message"
    );
    assert_eq!(new_end["messages"][3]["content"], "18 C, clear");
    // With `previous_end` on the tool result, the marker lands on the image
    // message the run ends with, not the tool message.
    let previous_end = sent_body(&server, 1);
    assert_eq!(previous_end["messages"][4]["content"], marked_image(&hour));
    assert_eq!(previous_end["messages"][3]["content"], "18 C, clear");
}

#[test]
fn a_dropped_input_after_a_tool_result_does_not_break_the_previous_end() {
    // A reasoning input for another model reference adds no message, so its
    // `ends` entry still points at the tool message when the image message
    // is flushed. The previous-end marker must land on the image message
    // the run ends with, not the tool message.
    let media = image_media();
    let mut conversation = image_turn(
        "a_1",
        "call_1",
        "18 C, clear",
        vec![png_ref("artifacts/i_1.png")],
    );
    conversation.push(Input::Reasoning {
        model: "openai/gpt-6-luna".into(),
        text: "another model's thoughts".into(),
        provider_item: Some(json!({"reasoning_content": "other"})),
    });
    let server = ProviderServer::start([completed_reply()]).unwrap();
    send(
        Endpoint {
            base_url: endpoint(&server).base_url,
            ..markers()
        },
        &ModelRequest {
            conversation: conversation.into(),
            media: media.clone(),
            previous_end: Some(3),
            sent_tools: None,
            ..request()
        },
    );
    let messages = sent_body(&server, 0)["messages"].clone();
    assert_eq!(messages[2]["content"], "18 C, clear");
    assert_eq!(
        messages[3]["content"],
        json!([{"type": "image_url",
            "image_url": {"url": "data:image/png;base64,YWJjZA=="},
            "cache_control": {"type": "ephemeral"}}])
    );
}

/// A usage chunk with `cost` added: `usage()` carries none.
fn usage_cost(cost: Value) -> Value {
    let mut chunk = usage(15, 14, 9);
    chunk["usage"]["cost"] = cost;
    chunk
}

fn costed_stream(costs: &[Value]) -> Vec<u8> {
    let mut chunks = vec![chunk(json!({"content": "ok"}), Some("stop"))];
    chunks.extend(costs.iter().cloned());
    stream(&chunks)
}

#[test]
fn usage_without_a_cost_carries_no_inline_cost() {
    let bytes = costed_stream(&[usage(15, 14, 9)]);
    let (reply, _) = decoded(&bytes);
    assert_eq!(reply.unwrap().cost, None);
}

#[test]
fn a_null_string_or_negative_cost_carries_no_inline_cost() {
    for cost in [json!(null), json!("0.1"), json!(-1)] {
        let bytes = costed_stream(&[usage_cost(cost.clone())]);
        let (reply, _) = decoded(&bytes);
        assert_eq!(reply.unwrap().cost, None, "{cost}");
    }
}

#[test]
fn a_zero_cost_is_a_reported_cost() {
    let bytes = costed_stream(&[usage_cost(json!(0))]);
    let (reply, _) = decoded(&bytes);
    assert_eq!(reply.unwrap().cost, Some(0.0));
}

#[test]
fn where_usage_repeats_the_last_chunks_cost_wins() {
    let bytes = costed_stream(&[usage_cost(json!(0.5)), usage_cost(json!(0.000123))]);
    let (reply, _) = decoded(&bytes);
    assert_eq!(reply.unwrap().cost, Some(0.000123));
}

#[test]
fn an_openrouter_stream_decodes_its_inline_cost() {
    let recorded: Value = serde_json::from_slice(include_bytes!(
        "../../../../research/openrouter-cost/raw/results.json"
    ))
    .unwrap();
    let run = recorded
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["stream"].as_bool().unwrap_or(false))
        .unwrap();
    let mut sse = String::new();
    for chunk in run["chunks"].as_array().unwrap() {
        if let Some(done) = chunk.as_str() {
            sse.push_str(&format!("data: {done}\n\n"));
        } else {
            sse.push_str(&format!("data: {chunk}\n\n"));
        }
    }
    let (reply, _) = decoded(sse.as_bytes());
    let reply = reply.unwrap();
    assert_eq!(
        reply.cost,
        run["inline_usage"]["cost"].as_f64(),
        "the stream's own cost"
    );
    assert_eq!(reply.tokens, tokens(&run["inline_usage"]));
}

#[test]
fn thinking_levels_map_to_either_reasoning_field() {
    use contract::ThinkingLevel::{Low, Off, Xhigh};
    let server = ProviderServer::start([
        completed_reply(),
        completed_reply(),
        completed_reply(),
        completed_reply(),
        completed_reply(),
        completed_reply(),
        completed_reply(),
        completed_reply(),
    ])
    .unwrap();
    for level in [None, Some(Off), Some(Low), Some(Xhigh)] {
        let mut req = request();
        req.thinking = level;
        send(endpoint(&server), &req);
    }
    let plain = Endpoint {
        compat: Compat {
            reasoning_object: true,
            ..Compat::default()
        },
        ..endpoint(&server)
    };
    for level in [None, Some(Off), Some(Low), Some(Xhigh)] {
        let mut req = request();
        req.thinking = level;
        send(plain.clone(), &req);
    }
    let none = sent_body(&server, 0);
    assert_eq!(none.get("reasoning"), None);
    assert_eq!(none.get("reasoning_effort"), None);
    assert_eq!(sent_body(&server, 1)["reasoning_effort"], "none");
    assert_eq!(sent_body(&server, 2)["reasoning_effort"], "low");
    assert_eq!(sent_body(&server, 3)["reasoning_effort"], "xhigh");
    let none = sent_body(&server, 4);
    assert_eq!(none.get("reasoning"), None);
    assert_eq!(none.get("reasoning_effort"), None);
    assert_eq!(
        sent_body(&server, 5)["reasoning"],
        json!({"effort": "none"})
    );
    assert_eq!(sent_body(&server, 5).get("reasoning_effort"), None);
    assert_eq!(sent_body(&server, 6)["reasoning"], json!({"effort": "low"}));
    assert_eq!(
        sent_body(&server, 7)["reasoning"],
        json!({"effort": "xhigh"})
    );
}

/// A conversation whose one user message carries `images`.
fn user_conversation(text: &str, images: Vec<contract::provider::ImageRef>) -> Vec<Input> {
    vec![Input::User {
        text: text.into(),
        images,
    }]
}

fn user_message(server: &ProviderServer) -> Value {
    sent_body(server, 0)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap()
        .clone()
}

#[test]
fn a_users_image_is_sent_as_image_url_parts_after_the_text() {
    let media = image_media();
    let request = ModelRequest {
        conversation: (user_conversation("look", vec![png_ref("artifacts/i_1.png")])).into(),
        media: media.clone(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    let endpoint = endpoint(&server);
    send(endpoint.clone(), &request);
    send(endpoint, &request);
    let bodies: Vec<Vec<u8>> = server.requests().into_iter().map(|r| r.body).collect();
    assert_eq!(bodies[0], bodies[1], "a resume sends the same bytes");
    assert_eq!(
        user_message(&server),
        json!({"role": "user", "content": [
            {"type": "text", "text": "look"},
            image_url("YWJjZA=="),
        ]})
    );
}

#[test]
fn a_required_nullable_property_uses_strict_mode() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    request.tools = vec![ToolDefinition {
        input_schema: json!({
            "type": "object",
            "properties": {"offset": {"type": ["integer", "null"]}},
            "required": ["offset"],
            "additionalProperties": false
        }),
        ..weather_tool()
    }];
    run(Box::new(
        Completions::new(endpoint(&server)).request(&request),
    ))
    .0
    .unwrap();
    assert_eq!(
        sent_body(&server, 0)["tools"][0]["function"]["strict"],
        true
    );
}

fn hosted_search_tool() -> ToolDefinition {
    ToolDefinition {
        name: "web_search".into(),
        description: String::new(),
        input_schema: json!({}),
        deferred: false,
        hosted: Some("openrouter:web_search".into()),
    }
}

#[test]
fn hosted_search_tool_is_sent_in_its_own_shape() {
    let tools = vec![hosted_search_tool()];
    let wired: Vec<Value> = Completions::new(Endpoint::default())
        .wire_tools(&tools)
        .into_iter()
        .map(Value::Object)
        .collect();
    let want = vec![json!({"type": "openrouter:web_search",
        "parameters": {"max_results": 5, "max_uses": 5}})];
    assert_eq!(wired, want);
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut sent = request();
    sent.tools = tools;
    run(Box::new(Completions::new(endpoint(&server)).request(&sent)))
        .0
        .unwrap();
    assert_eq!(sent_body(&server, 0)["tools"], Value::Array(want));
}

fn web_search_recording() -> Vec<u8> {
    include_bytes!("../recordings/openrouter-web-search.sse").to_vec()
}

fn annotation(url: &str) -> Value {
    json!({"type": "url_citation",
        "url_citation": {"url": url, "title": url,
            "start_index": 0, "end_index": 1}})
}

fn annotated_chunk(annotations: Value) -> Value {
    chunk(json!({"content": "a", "annotations": annotations}), None)
}

fn usage_with_searches(searches: Option<u64>) -> Value {
    let mut details = json!({});
    if let Some(n) = searches {
        details["server_tool_use_details"] = json!({"web_search_requests": n});
    }
    json!({"id": "gen-1", "choices": [], "usage": details})
}

fn hosted_calls(reply: &Reply) -> Vec<&contract::provider::HostedCall> {
    reply
        .actions
        .iter()
        .filter_map(|action| match action {
            ReplyAction::Hosted(hosted) => Some(hosted),
            ReplyAction::Text(_)
            | ReplyAction::Reasoning(_)
            | ReplyAction::ToolCall(_)
            | ReplyAction::HostedResult { .. } => None,
        })
        .collect()
}

#[test]
fn hosted_search_reads_annotations_as_one_call() {
    let bytes = web_search_recording();
    let (reply, _) = decoded(&bytes);
    let reply = reply.unwrap();
    assert_eq!(reply.finish, Finish::Completed);
    assert_eq!(reply.web_searches, Some(2));
    let hosted = hosted_calls(&reply);
    let [hosted] = hosted.as_slice() else {
        panic!("expected one hosted call, got {:?}", reply.actions);
    };
    assert_eq!(hosted.call.name, "web_search");
    assert_eq!(hosted.call.arguments, json!({}));
    let annotations = json!([{"type": "url_citation",
        "url_citation": {"url": "https://rust-lang.org/",
            "title": "Rust Programming Language",
            "start_index": 95, "end_index": 136}}]);
    assert_eq!(
        hosted.completed.provider_item.as_ref().unwrap(),
        &annotations
    );
    assert_eq!(hosted.completed.status, CallStatus::Completed);
    assert_eq!(
        hosted.completed.content,
        vec![contract::shapes::ContentPart::Text {
            text: "https://rust-lang.org/".into()
        }]
    );
    assert_eq!(
        hosted.completed.hosts_surfaced,
        vec!["https://rust-lang.org/"]
    );
    assert_eq!(
        reply.text(),
        "The latest stable version of the Rust compiler is **Rust 1.99.1** \
         (as shown on rust-lang.org). ([rust-lang.org](https://rust-lang.org/))"
    );
    // The hosted call comes before the text.
    let hosted_at = reply
        .actions
        .iter()
        .position(|a| matches!(a, ReplyAction::Hosted(_)))
        .unwrap();
    let text_at = reply
        .actions
        .iter()
        .position(|a| matches!(a, ReplyAction::Text(_)))
        .unwrap();
    assert!(hosted_at < text_at);

    // Annotations split across chunks append in order, and a repeated URL
    // is kept once, in the order it first arrived.
    let chunks = vec![
        annotated_chunk(json!([annotation("https://a.example/")])),
        annotated_chunk(json!([
            annotation("https://a.example/"),
            annotation("https://b.example/")
        ])),
        chunk(json!({"content": ""}), Some("stop")),
        usage_with_searches(None),
    ];
    let (split, _) = decoded(&stream(&chunks));
    let split = split.unwrap();
    let hosted = hosted_calls(&split);
    let [hosted] = hosted.as_slice() else {
        panic!("expected one hosted call, got {:?}", split.actions);
    };
    assert_eq!(
        hosted.completed.provider_item.as_ref().unwrap(),
        &json!([
            annotation("https://a.example/"),
            annotation("https://a.example/"),
            annotation("https://b.example/")
        ])
    );
    assert_eq!(
        hosted.completed.content,
        vec![contract::shapes::ContentPart::Text {
            text: "https://a.example/\nhttps://b.example/".into()
        }]
    );
    assert_eq!(
        hosted.completed.hosts_surfaced,
        vec!["https://a.example/", "https://b.example/"]
    );
}

#[test]
fn search_count_comes_from_server_tool_use_details() {
    for (searches, want) in [
        (Some(2), Some(2)),
        (Some(1), Some(1)),
        (Some(0), None),
        (None, None),
    ] {
        let chunks = vec![
            chunk(json!({"content": "hi"}), Some("stop")),
            usage_with_searches(searches),
        ];
        let (reply, _) = decoded(&stream(&chunks));
        assert_eq!(reply.unwrap().web_searches, want, "{searches:?}");
    }
}

#[test]
fn reply_without_annotations_has_no_hosted_call() {
    let (reply, _) = decoded(&stream(&[
        chunk(json!({"content": "hi"}), Some("stop")),
        usage(10, 4, 3),
    ]));
    let reply = reply.unwrap();
    assert!(hosted_calls(&reply).is_empty());
    assert_eq!(reply.web_searches, None);
    assert_eq!(reply.text(), "hi");
}

/// The generated opencode-go file's entry for `id`, such as its `compat`.
fn generated_opencode_go_model(id: &str) -> Value {
    let file: Value = serde_json::from_str(include_str!(
        "../../../../providers/opencode/providers/opencode-go.json"
    ))
    .unwrap();
    file["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == id)
        .unwrap()
        .clone()
}

/// What the Completions route reports for a generated OpenCode Go model at
/// thinking off.
fn generated_opencode_go_tool_choice_support(id: &str) -> ToolChoiceSupport {
    let model = generated_opencode_go_model(id);
    assert_eq!(model["protocol"], "openai-completions", "{id}");
    let endpoint = Endpoint {
        model: model["id"].as_str().unwrap().into(),
        compat: Compat::from_data(model["compat"].as_object().unwrap()),
        ..Endpoint::default()
    };
    Completions::new(endpoint).tool_choice_support(Some(contract::ThinkingLevel::Off))
}

#[test]
fn an_opencode_go_completions_request_sends_store_false() {
    // The endpoint's compat comes from the generated opencode-go file's
    // completions entry, not from a hand-set flag, so the capture fails
    // when the table stops declaring store:false there.
    let model = generated_opencode_go_model("beam-contributor");
    assert_eq!(model["protocol"], "openai-completions");
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let endpoint = Endpoint {
        model: model["id"].as_str().unwrap().into(),
        base_url: format!("{}/zen/go/v1", server.url()),
        compat: Compat::from_data(model["compat"].as_object().unwrap()),
        ..endpoint(&server)
    };
    send(endpoint, &request());
    assert_eq!(sent_body(&server, 0)["store"], false);
}

#[test]
fn generated_opencode_go_completions_routes_keep_tool_choice_model_scoped() {
    for id in ["deepseek-v4.1-flash", "glm-5.3-flash"] {
        assert_eq!(
            generated_opencode_go_tool_choice_support(id),
            ToolChoiceSupport::Forced,
            "{id}"
        );
    }
    for id in ["beam-contributor", "minimax-m4"] {
        assert_eq!(
            generated_opencode_go_tool_choice_support(id),
            ToolChoiceSupport::AutoOnly,
            "{id}"
        );
    }
}

#[test]
fn non_citation_annotations_yield_no_hosted_call() {
    let chunks = vec![
        annotated_chunk(json!([
            {"type": "file_citation", "file_citation": {"file_id": "f-1"}},
            {"type": "other", "text": "x"},
        ])),
        chunk(json!({"content": "hi"}), Some("stop")),
        usage_with_searches(None),
    ];
    let (reply, _) = decoded(&stream(&chunks));
    let reply = reply.unwrap();
    assert!(hosted_calls(&reply).is_empty());
    assert_eq!(reply.text(), "ahi");
}

/// How long the live search may take.
const LIVE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// One live hosted search through OpenRouter. The fixture
/// `recordings/openrouter-web-search.sse` is the probe's reply, copied from
/// `research/web-tools/openrouter-web-search-probe-2026-10-18.json`. This test
/// is `#[ignore]`d and panics without
/// `FIBER_LIVE_OPENROUTER_KEY`; it never runs in CI. The call runs on a
/// thread bounded by a channel deadline instead of hanging the test.
#[test]
#[ignore = "live/needs FIBER_LIVE_OPENROUTER_KEY; run with --run-ignored only"]
fn live_openrouter_web_search_completes_a_turn() {
    let Ok(key) = std::env::var("FIBER_LIVE_OPENROUTER_KEY") else {
        panic!("the live openrouter test needs FIBER_LIVE_OPENROUTER_KEY set");
    };
    let endpoint = Endpoint {
        provider: "openrouter".into(),
        model: "openai/gpt-5.2".into(),
        base_url: "https://openrouter.ai/api/v1".into(),
        key: Some(contract::Secret::new(key)),
        direct: true,
        ..Endpoint::default()
    };
    let request = ModelRequest {
        tools: vec![hosted_search_tool()],
        conversation: (vec![Input::User {
            text: "Search the web: what is the latest stable version of the Rust \
                     compiler? Answer in one sentence and cite the source."
                .into(),
            images: Vec::new(),
        }])
        .into(),
        ..request()
    };
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut deltas = Vec::new();
        let reply = Completions::new(endpoint)
            .request(&request)
            .run(&mut |d| deltas.push(d));
        done.send(reply).unwrap();
    });
    let reply = fakes::Deadline::after(LIVE_DEADLINE)
        .recv(&finished)
        .expect("the live search never returned")
        .expect("the live search failed");
    assert_eq!(reply.finish, Finish::Completed);
    let hosted = hosted_calls(&reply);
    let [hosted] = hosted.as_slice() else {
        panic!("expected one hosted call, got {:?}", reply.actions);
    };
    assert!(!hosted.completed.hosts_surfaced.is_empty());
}

/// The malformed text #3017 leaves alone on string-carrying protocols: the
/// wire keeps the raw text byte for byte, never an empty object.
const MALFORMED_ARGUMENTS: &str = "{\"command\":\"ls\"]}";

/// The `arguments` string the request sends for one call with `arguments`.
fn sent_arguments(arguments: Value) -> String {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let request = ModelRequest {
        conversation: vec![
            Input::ToolCall {
                action_id: ActionId("a_1".into()),
                call: ToolCallRequested {
                    name: "get_weather".into(),
                    arguments,
                    provider_id: None,
                    repair: None,
                    ran_by: None,
                    provider_item: None,
                },
                model: "openrouter/z-ai/glm-5.3-flash".into(),
            },
            Input::ToolResult {
                pdfs: Vec::new(),
                action_id: ActionId("a_1".into()),
                text: "18 C, clear".into(),
                is_error: false,
                images: Vec::new(),
            },
        ]
        .into(),
        ..request()
    };
    send(endpoint(&server), &request);
    sent_body(&server, 0)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| {
            message["tool_calls"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .find(|call| call["id"] == "a_1")
        .unwrap_or_else(|| panic!("no tool call in {:?}", sent_body(&server, 0)))
        ["function"]["arguments"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A gateway serving Gemini over `openai-completions` returns each tool
/// call's `extra_content` on the call. Decode keeps it verbatim on a carrier
/// `Reasoning` immediately before that call; when one call's deltas carry
/// several, the last wins.
#[test]
fn tool_call_extra_content_decodes_to_a_carrier_before_its_call() {
    let overwritten = json!({"google": {"thought_signature": "sig-old"}});
    let first = json!({"google": {"thought_signature": "sig-1"}});
    let second = json!({"other": {"blob": [1, 2]}});
    let call = |index: u64, id: &str, extra: Value| {
        chunk(
            json!({"tool_calls": [{"index": index, "id": id, "type": "function",
                "function": {"name": "f", "arguments": "{}"},
                "extra_content": extra}]}),
            None,
        )
    };
    let again = |index: u64, extra: Value| {
        chunk(
            json!({"tool_calls": [{"index": index, "extra_content": extra}]}),
            None,
        )
    };
    let reply = decoded(&stream(&[
        call(0, "c1", overwritten),
        again(0, first.clone()),
        call(1, "c2", second.clone()),
        chunk(json!({}), Some("tool_calls")),
    ]))
    .0
    .unwrap();
    // Carrier-before-call order, call order and counts
    // (`docs/model-routing.md`, "openai-completions facts").
    assert_eq!(
        reply.actions,
        [
            ReplyAction::Reasoning(ReasoningCompleted {
                text: String::new(),
                provider_item: Some(json!({"extra_content": first})),
            }),
            ReplyAction::ToolCall(ToolCallRequested {
                name: "f".into(),
                arguments: json!({}),
                provider_id: Some(ProviderCallId("c1".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            }),
            ReplyAction::Reasoning(ReasoningCompleted {
                text: String::new(),
                provider_item: Some(json!({"extra_content": second})),
            }),
            ReplyAction::ToolCall(ToolCallRequested {
                name: "f".into(),
                arguments: json!({}),
                provider_id: Some(ProviderCallId("c2".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            }),
        ]
    );
}

/// Under `compat.gemini`, each carrier `Reasoning` replays its
/// `extra_content` back on its own tool call, byte-identical, with no
/// cross-attach between the two calls.
#[test]
fn tool_call_extra_content_replays_on_its_own_call() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let endpoint = gemini_endpoint(&server);
    let model = endpoint.reference();
    let first = json!({"google": {"thought_signature": "sig-1"}});
    let second = json!({"other": {"blob": [1, 2]}});
    let carrier = |extra: Value| Input::Reasoning {
        model: model.clone(),
        text: String::new(),
        provider_item: Some(json!({"extra_content": extra})),
    };
    let call = |id: &str| Input::ToolCall {
        action_id: ActionId(id.into()),
        model: model.clone(),
        call: ToolCallRequested {
            name: "get_weather".into(),
            arguments: json!({"city": "Paris"}),
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        },
    };
    let mut req = request();
    req.conversation = vec![
        carrier(first.clone()),
        call("a_1"),
        carrier(second.clone()),
        call("a_2"),
    ]
    .into();
    send(endpoint, &req);
    let body = sent_body(&server, 0);
    // Per-call pairing, call order and count
    // (`docs/model-routing.md`, "openai-completions facts").
    assert_eq!(
        body["messages"][1]["tool_calls"],
        json!([
            {"id": "a_1", "type": "function",
             "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"},
             "extra_content": first},
            {"id": "a_2", "type": "function",
             "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"},
             "extra_content": second},
        ])
    );
}

/// Without `compat.gemini`, a gemini-turn conversation sends no
/// `extra_content`: the carrier never merges into a message and nothing
/// attaches to a call.
#[test]
fn tool_call_extra_content_is_absent_without_the_gemini_flag() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let model = endpoint(&server).reference();
    let extra = json!({"google": {"thought_signature": "sig-1"}});
    let mut req = request();
    req.conversation = vec![
        Input::Reasoning {
            model: model.clone(),
            text: String::new(),
            provider_item: Some(json!({"extra_content": extra})),
        },
        Input::ToolCall {
            action_id: ActionId("a_1".into()),
            model: model.clone(),
            call: ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: None,
                repair: None,
                ran_by: None,
                provider_item: None,
            },
        },
    ]
    .into();
    send(endpoint(&server), &req);
    let body = sent_body(&server, 0);
    assert!(!body.to_string().contains("extra_content"), "{body}");
    // Single call, still exactly one entry with no `extra_content`
    // (`docs/model-routing.md`, "openai-completions facts").
    assert_eq!(
        body["messages"][1]["tool_calls"],
        json!([
            {"id": "a_1", "type": "function",
             "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}},
        ])
    );
}

/// A carrier with no following own call leaves no trace on a `compat.gemini`
/// request: a later user turn and a foreign-model call both clear it, and a
/// trailing orphan is dropped.
#[test]
fn tool_call_extra_content_orphan_and_foreign_call_leave_no_trace() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let endpoint = gemini_endpoint(&server);
    let model = endpoint.reference();
    let extra = json!({"google": {"thought_signature": "sig-1"}});
    let carrier = || Input::Reasoning {
        model: model.clone(),
        text: String::new(),
        provider_item: Some(json!({"extra_content": extra})),
    };
    let mut req = request();
    req.conversation = vec![
        carrier(),
        Input::User {
            text: "hi".into(),
            images: Vec::new(),
        },
        carrier(),
        Input::ToolCall {
            action_id: ActionId("a_9".into()),
            model: "another/model".into(),
            call: ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: None,
                repair: None,
                ran_by: None,
                provider_item: None,
            },
        },
        carrier(),
    ]
    .into();
    send(endpoint, &req);
    let body = sent_body(&server, 0);
    assert!(!body.to_string().contains("extra_content"), "{body}");
}

/// Only a bare `{"extra_content": ...}` carrier is held for replay: a wider
/// object still merges into the assistant message, and a foreign-model
/// carrier never merges.
#[test]
fn tool_call_extra_content_carrier_must_be_bare_and_own_model() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let endpoint = gemini_endpoint(&server);
    let model = endpoint.reference();
    let extra = json!({"google": {"thought_signature": "sig-1"}});
    let mut req = request();
    req.conversation = vec![
        Input::Reasoning {
            model: model.clone(),
            text: "thoughts".into(),
            provider_item: Some(json!({"extra_content": extra, "note": "kept"})),
        },
        Input::Reasoning {
            model: "another/model".into(),
            text: String::new(),
            provider_item: Some(json!({"extra_content": extra})),
        },
        Input::ToolCall {
            action_id: ActionId("a_1".into()),
            model: model.clone(),
            call: ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: None,
                repair: None,
                ran_by: None,
                provider_item: None,
            },
        },
    ]
    .into();
    send(endpoint, &req);
    let body = sent_body(&server, 0);
    // Wider object merged, foreign carrier dropped, one bare call
    // (`docs/model-routing.md`, "openai-completions facts").
    assert_eq!(
        body["messages"][1],
        json!({"role": "assistant", "extra_content": extra, "note": "kept",
            "tool_calls": [{"id": "a_1", "type": "function",
                "function": {"name": "get_weather",
                    "arguments": "{\"city\":\"Paris\"}"}}]})
    );
}

#[test]
fn non_object_arguments_are_sent_as_the_model_sent_them() {
    // A raw malformed string stays byte-for-byte equal, and an array stays
    // its serialized array text: neither becomes an empty object.
    assert_eq!(
        sent_arguments(Value::String(MALFORMED_ARGUMENTS.into())),
        MALFORMED_ARGUMENTS
    );
    assert_eq!(sent_arguments(json!([1, 2])), "[1,2]");
    assert_eq!(sent_arguments(json!([])), "[]");
    // Objects keep their members, serialized the same way.
    assert_eq!(
        sent_arguments(json!({"city": "Paris"})),
        "{\"city\":\"Paris\"}"
    );
}

/// What `Completions` reports for a model that declares `declared`, at `thinking`.
fn support(
    declared: Option<ToolChoiceSupport>,
    thinking: Option<contract::ThinkingLevel>,
) -> ToolChoiceSupport {
    harness::reported_support(Completions::new, endpoint, declared, thinking)
}

#[test]
fn tool_choice_support_is_the_declared_value_at_every_thinking_level() {
    harness::assert_support_is_the_declared_value(support);
}
