//! `anthropic-messages` through the provider crate's public API: the probe
//! recordings decoded, requests on the fake provider server, and
//! cancellation from another thread.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stdout,
    reason = "test code, helpers included"
)]

use crate::harness;
use crate::probes;
use crate::wire_tools;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use contract::events::{CacheLifetime, ReasoningCompleted, TextDelta, ToolCallRequested};
use contract::provider::ToolChoiceSupport;
use contract::provider::{
    CallError, Delta, Finish, Input, InputSize, ModelRequest, Provider, Reply, ReplyAction,
    ToolDefinition,
};
use contract::shapes::Tokens;
use contract::{ActionId, ErrorCode, GenerationId, ProviderCallId};
use fakes::{ProviderServer, Response, fingerprint};
use provider::Endpoint;
use provider::anthropic_messages::{Messages, decode};
use serde_json::{Value, json};

use crate::probes::Recorded;

use crate::harness::{
    anthropic_completed as completed_reply, anthropic_sse as stream, run, sent_body,
};

/// A call by `model` to `name`, answered under `id`.
fn call_input(id: &str, model: &str, name: &str, arguments: Value) -> Input {
    Input::ToolCall {
        action_id: ActionId(id.into()),
        model: model.into(),
        call: ToolCallRequested {
            name: name.into(),
            arguments,
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        },
    }
}

fn answer(id: &str, text: &str) -> Input {
    Input::ToolResult {
        action_id: ActionId(id.into()),
        text: text.into(),
        is_error: false,
        images: vec![],
        pdfs: vec![],
    }
}

fn found(id: &str, loaded: &[&str]) -> Input {
    Input::ToolSearchResult {
        action_id: ActionId(id.into()),
        loaded: loaded.iter().map(|name| (*name).to_owned()).collect(),
    }
}

/// `tools::ToolSearch`'s definition, copied: its `minLength` and `minimum`
/// keys put it outside the strict subset.
fn search_tool(deferred: bool) -> ToolDefinition {
    ToolDefinition {
        name: "tool_search".into(),
        description: "Search the deferred tools.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Words describing the tool you need."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "The most tools to load; 8 when absent."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        deferred,
        hosted: None,
    }
}

/// A tool whose schema fits the strict subset.
fn strict_tool(name: &str, deferred: bool) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        deferred,
        ..weather_tool()
    }
}

fn wired(protocol: &Messages, tools: &[ToolDefinition]) -> Vec<Value> {
    protocol
        .wire_tools(tools)
        .into_iter()
        .map(Value::Object)
        .collect()
}

/// The conversation of a `tool_search` call answered by `search`, with a
/// sibling call answered before or after it.
fn search_conversation(model: &str, search: Input, sibling_last: bool) -> Vec<Input> {
    let mut conversation = vec![
        Input::User {
            text: "Find a and b.".into(),
            images: Vec::new(),
        },
        call_input("a_1", model, "tool_search", json!({"query": "q"})),
        call_input("a_2", model, "sibling", json!({})),
    ];
    if sibling_last {
        conversation.push(search);
        conversation.push(answer("a_2", "sibling answer"));
    } else {
        conversation.push(answer("a_2", "sibling answer"));
        conversation.push(search);
    }
    conversation
}

fn references(names: &[&str]) -> Value {
    Value::Array(
        names
            .iter()
            .map(|name| json!({"tool_name": name, "type": "tool_reference"}))
            .collect(),
    )
}

#[test]
fn a_tool_search_result_is_sent_as_tool_references_in_loaded_order() {
    let server = ProviderServer::start(vec![
        harness::anthropic_completed(),
        harness::anthropic_completed(),
        harness::anthropic_completed(),
    ])
    .unwrap();
    let ep = endpoint(&server);
    let model = ep.reference();
    let protocol = Messages::new(ep);
    let mut req = request();
    req.conversation = (search_conversation(&model, found("a_1", &["b", "a"]), true)).into();
    run(protocol.call(&req)).0.unwrap();
    // The same request again sends the same bytes.
    run(protocol.call(&req)).0.unwrap();
    let requests = server.requests();
    assert_eq!(requests[0].body, requests[1].body);
    let body = sent_body(&server, 0);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["content"].as_array().unwrap().len(), 2);
    assert_eq!(
        messages[2]["content"][0],
        json!({
            "content": [
                {"tool_name": "b", "type": "tool_reference"},
                {"tool_name": "a", "type": "tool_reference"}
            ],
            "tool_use_id": "a_1",
            "type": "tool_result"
        })
    );
    assert_eq!(
        messages[2]["content"][1],
        json!({
            "content": "sibling answer",
            "tool_use_id": "a_2",
            "type": "tool_result",
            "cache_control": {"type": "ephemeral"}
        })
    );
    // The names keep the order `loaded` has.
    req.conversation = (search_conversation(&model, found("a_1", &["a", "b"]), true)).into();
    run(protocol.call(&req)).0.unwrap();
    assert_eq!(
        sent_body(&server, 2)["messages"][2]["content"][0]["content"],
        references(&["a", "b"])
    );
}

#[test]
fn the_cache_marker_lands_on_a_last_tool_search_result() {
    let server = ProviderServer::start(vec![harness::anthropic_completed()]).unwrap();
    let ep = endpoint(&server);
    let model = ep.reference();
    let mut req = request();
    req.conversation = (search_conversation(&model, found("a_1", &["a", "b"]), false)).into();
    run(Messages::new(ep).call(&req)).0.unwrap();
    let body = sent_body(&server, 0);
    let content = body["messages"][2]["content"].as_array().unwrap().clone();
    assert_eq!(content.len(), 2);
    assert_eq!(
        content[1],
        json!({
            "cache_control": {"type": "ephemeral"},
            "content": [
                {"tool_name": "a", "type": "tool_reference"},
                {"tool_name": "b", "type": "tool_reference"}
            ],
            "tool_use_id": "a_1",
            "type": "tool_result"
        })
    );
    assert!(content[0].get("cache_control").is_none());
}

#[test]
fn a_tool_search_result_uses_the_providers_call_id() {
    let server = ProviderServer::start(vec![harness::anthropic_completed()]).unwrap();
    let ep = endpoint(&server);
    let model = ep.reference();
    let mut req = request();
    let mut call = call_input("a_1", &model, "tool_search", json!({"query": "q"}));
    if let Input::ToolCall { call, .. } = &mut call {
        call.provider_id = Some(ProviderCallId("toolu_9".into()));
    }
    let mut conversation = req.conversation.to_vec();
    conversation.push(call);
    conversation.push(found("a_1", &["a"]));
    req.conversation = conversation.into();
    run(Messages::new(ep).call(&req)).0.unwrap();
    let body = sent_body(&server, 0);
    assert_eq!(body["messages"][1]["content"][0]["id"], "toolu_9");
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "toolu_9");
}

#[test]
fn defers_is_false_until_the_builder_says_so() {
    let server = ProviderServer::start(vec![]).unwrap();
    let ep = endpoint(&server);
    assert!(!Messages::new(ep.clone()).defers());
    assert!(Messages::new(ep.clone()).deferred_tools(true).defers());
    assert!(!Messages::new(ep).deferred_tools(false).defers());
}

#[test]
fn a_deferred_tool_is_declared_with_defer_loading_and_a_full_tool_is_not() {
    let server = ProviderServer::start(vec![harness::anthropic_completed()]).unwrap();
    let protocol = Messages::new(endpoint(&server)).deferred_tools(true);
    let tools = [
        strict_tool("b_deferred", true),
        strict_tool("a_full", false),
    ];
    let schema = weather_tool().input_schema;
    let expected = vec![
        json!({
            "description": "Weather for a city.",
            "input_schema": schema,
            "name": "a_full",
            "strict": true
        }),
        json!({
            "defer_loading": true,
            "description": "Weather for a city.",
            "input_schema": schema,
            "name": "b_deferred",
            "strict": true
        }),
    ];
    assert_eq!(wired(&protocol, &tools), expected);
    let mut req = request();
    req.tools = tools.to_vec();
    run(protocol.call(&req)).0.unwrap();
    assert_eq!(sent_body(&server, 0)["tools"], Value::Array(expected));
}

#[test]
fn a_deferred_tool_without_the_builder_flag_is_sent_in_full() {
    let server = ProviderServer::start(vec![
        harness::anthropic_completed(),
        harness::anthropic_completed(),
    ])
    .unwrap();
    let protocol = Messages::new(endpoint(&server));
    let mut req = request();
    req.tools = vec![strict_tool("later", true)];
    run(protocol.call(&req)).0.unwrap();
    req.tools = vec![strict_tool("later", false)];
    run(protocol.call(&req)).0.unwrap();
    let requests = server.requests();
    assert_eq!(requests[0].body, requests[1].body);
    assert!(
        sent_body(&server, 0)["tools"][0]
            .get("defer_loading")
            .is_none()
    );
}

#[test]
fn a_hosted_tool_is_never_sent_with_defer_loading() {
    let server = ProviderServer::start(vec![]).unwrap();
    let protocol = Messages::new(endpoint(&server)).deferred_tools(true);
    let hosted = ToolDefinition {
        name: "web_search".into(),
        description: String::new(),
        input_schema: json!({"type": "object"}),
        deferred: true,
        hosted: Some("web_search_20250305".into()),
    };
    assert_eq!(
        wired(&protocol, &[hosted]),
        vec![json!({"name": "web_search", "type": "web_search_20250305"})]
    );
}

#[test]
fn tool_search_is_sent_loose_and_never_deferred() {
    let server = ProviderServer::start(vec![]).unwrap();
    let protocol = Messages::new(endpoint(&server)).deferred_tools(true);
    for deferred in [false, true] {
        let search = search_tool(deferred);
        assert_eq!(
            wired(&protocol, std::slice::from_ref(&search)),
            vec![json!({
                "description": "Search the deferred tools.",
                "input_schema": search.input_schema,
                "name": "tool_search",
                "strict": false
            })],
            "deferred {deferred}"
        );
    }
}

#[test]
fn deferred_tools_spend_the_strict_budget_and_tool_search_takes_none() {
    let server = ProviderServer::start(vec![harness::anthropic_completed()]).unwrap();
    let protocol = Messages::new(endpoint(&server)).deferred_tools(true);
    let mut tools: Vec<ToolDefinition> = (0..21)
        .map(|i| strict_tool(&format!("tool_{i:02}"), true))
        .collect();
    tools.push(search_tool(false));
    let mut req = request();
    req.tools = tools;
    run(protocol.call(&req)).0.unwrap();
    let sent = sent_body(&server, 0)["tools"].clone();
    let sent = sent.as_array().unwrap();
    assert_eq!(sent.len(), 22);
    for (i, tool) in sent[..21].iter().enumerate() {
        assert_eq!(tool["name"], format!("tool_{i:02}"));
        assert_eq!(tool["defer_loading"], true, "tool_{i:02}");
        assert_eq!(tool["strict"], i < 20, "tool_{i:02}");
    }
    assert_eq!(sent[21]["name"], "tool_search");
    assert_eq!(sent[21]["strict"], false);
    assert!(sent[21].get("defer_loading").is_none());
}

fn no_strict_endpoint(server: &ProviderServer) -> Endpoint {
    Endpoint {
        compat: provider::Compat {
            no_strict: true,
            ..provider::Compat::default()
        },
        ..endpoint(server)
    }
}

#[test]
fn a_no_strict_model_sends_tools_with_no_strict_key() {
    // `docs/tools.md`, "Which tools the model sees": every tool is declared
    // on every request, in full or deferred. The Databricks gateway rejects
    // `strict` even as `false` on `claude-opus-4-1`, so its tools carry no
    // `strict` key at all: not a fitting tool, not a deferred one, not the
    // loose `tool_search`, not a hosted one, and not the tools past the
    // 20-tool budget.
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let protocol = Messages::new(no_strict_endpoint(&server)).deferred_tools(true);
    let mut tools: Vec<ToolDefinition> = (0..21)
        .map(|i| strict_tool(&format!("tool_{i:02}"), i == 0))
        .collect();
    tools.push(search_tool(false));
    tools.push(ToolDefinition {
        name: "web_search".into(),
        description: String::new(),
        input_schema: json!({"type": "object"}),
        deferred: true,
        hosted: Some("web_search_20250305".into()),
    });
    let wired = wired(&protocol, &tools);
    assert_eq!(wired.len(), tools.len());
    for tool in &wired {
        assert!(tool.get("strict").is_none(), "{tool}");
    }
    let mut req = request();
    req.tools = tools;
    run(protocol.call(&req)).0.unwrap();
    let sent = sent_body(&server, 0)["tools"].clone();
    assert_eq!(sent, Value::Array(wired));
    let sent = sent.as_array().unwrap();
    let by_name = |name: &str| {
        sent.iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    };
    assert_eq!(by_name("tool_00")["defer_loading"], true);
    for i in 1..21 {
        let name = format!("tool_{i:02}");
        assert!(
            by_name(&name).get("defer_loading").is_none(),
            "{name} is not deferred"
        );
        assert!(by_name(&name).get("strict").is_none(), "{name}");
    }
    assert!(by_name("tool_search").get("defer_loading").is_none());
    assert!(by_name("tool_search").get("strict").is_none());
    assert_eq!(
        by_name("web_search"),
        &json!({"name": "web_search", "type": "web_search_20250305"})
    );
}

#[test]
fn a_no_strict_model_strips_strict_from_rewound_tools() {
    // `docs/events.md`, "Rewind": a rewound session's first request sends its
    // parent's logged build verbatim. With `compat.no_strict` that build's
    // `strict` keys still go out, so they are stripped here; every other key
    // stays as logged.
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let protocol = Messages::new(no_strict_endpoint(&server)).deferred_tools(true);
    let schema = weather_tool().input_schema;
    let rewound = vec![
        json!({
            "name": "a_full",
            "description": "Weather for a city.",
            "input_schema": schema.clone(),
            "strict": true,
        })
        .as_object()
        .unwrap()
        .clone(),
        json!({
            "name": "b_deferred",
            "description": "Weather for a city.",
            "input_schema": schema,
            "strict": false,
            "defer_loading": true,
        })
        .as_object()
        .unwrap()
        .clone(),
    ];
    let mut req = request();
    req.tools = vec![];
    req.sent_tools = Some(rewound);
    run(protocol.call(&req)).0.unwrap();
    let sent = sent_body(&server, 0)["tools"].clone();
    let sent = sent.as_array().unwrap();
    assert_eq!(sent.len(), 2);
    for tool in sent {
        assert!(tool.get("strict").is_none(), "{tool}");
    }
    let by_name = |name: &str| {
        sent.iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    };
    assert_eq!(by_name("b_deferred")["defer_loading"], true);
    assert!(by_name("a_full").get("defer_loading").is_none());
}

/// Every probe recording compiled into this test, in the order the old
/// directory walk read them: the raw directory sorted by file name.
/// Names are repo-relative paths, used as parse labels.
static RECORDINGS: LazyLock<Vec<(&str, &[u8])>> = LazyLock::new(|| {
    vec![
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/anthropic-messages-probe/raw/beta.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/anthropic-messages-probe/raw/cache.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/anthropic-messages-probe/raw/caller.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/anthropic-messages-probe/raw/choice.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/anthropic-messages-probe/raw/ptc.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/anthropic-messages-probe/raw/stream.json"
        )),
        probes::bytes_fixture!(include_bytes!(
            "../../../../research/anthropic-messages-probe/raw/thinking-enabled.json"
        )),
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

fn assert_fixture_label_contract() {
    assert_eq!(probes::repo_label(""), "");
    assert_eq!(probes::repo_label(".."), "..");
    assert_eq!(probes::repo_label("../"), "");
    assert_eq!(
        probes::repo_label("research/fixture.json"),
        "research/fixture.json"
    );
    assert_eq!(
        probes::repo_label("../../research/fixture.json"),
        "research/fixture.json"
    );

    assert_eq!(probes::file_label(""), "");
    assert_eq!(probes::file_label("fixture.json"), "fixture.json");
    assert_eq!(
        probes::file_label("research/raw/fixture.json"),
        "fixture.json"
    );
    assert_eq!(probes::file_label("research/raw/"), "");

    assert_eq!(probes::stem_label(""), "");
    assert_eq!(probes::stem_label("fixture"), "fixture");
    assert_eq!(probes::stem_label("fixture.json"), "fixture");
    assert_eq!(
        probes::stem_label("research/raw/fixture.data.json"),
        "fixture.data"
    );

    let panic = std::panic::catch_unwind(|| probes::lookup(&[], "absent"))
        .expect_err("unknown recording should panic");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied());
    assert_eq!(message, Some("unknown recording absent"));
}

fn decoded(bytes: &[u8]) -> (Result<Reply, provider::Error>, Vec<Delta>) {
    let mut deltas = Vec::new();
    let reply = decode(bytes, &mut |d| deltas.push(d));
    (reply, deltas)
}

fn endpoint(server: &ProviderServer) -> Endpoint {
    Endpoint {
        model: "claude-sonnet-5-5".into(),
        ..harness::endpoint("anthropic", server)
    }
}

#[test]
fn wire_model_uses_override_and_id_fallback() {
    const ID: &str = "stable-model";
    const WIRE: &str = "system.ai.example";
    let server = ProviderServer::start(
        (0..6)
            .map(|_| Response::stream(Vec::new()))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let base = Endpoint {
        model: ID.into(),
        ..endpoint(&server)
    };
    let send = |endpoint| {
        let (reply, _) = run(Box::new(Messages::new(endpoint).request(&request())));
        assert!(
            reply.is_err(),
            "empty response stream should fail: {reply:?}"
        );
    };

    send(Endpoint {
        wire_model: Some(WIRE.into()),
        ..base.clone()
    });
    send(Endpoint {
        wire_model: None,
        ..base.clone()
    });
    send(Endpoint {
        wire_model: Some(WIRE.into()),
        compat: provider::Compat {
            bedrock_invoke: true,
            ..provider::Compat::default()
        },
        ..base.clone()
    });
    send(Endpoint {
        wire_model: None,
        compat: provider::Compat {
            bedrock_invoke: true,
            ..provider::Compat::default()
        },
        ..base.clone()
    });
    send(Endpoint {
        wire_model: Some(WIRE.into()),
        compat: provider::Compat {
            vertex_raw_predict: true,
            ..provider::Compat::default()
        },
        ..base.clone()
    });
    send(Endpoint {
        wire_model: None,
        compat: provider::Compat {
            vertex_raw_predict: true,
            ..provider::Compat::default()
        },
        ..base
    });

    let requests = server.requests();
    assert_eq!(requests[0].path, "/v1/messages");
    assert_eq!(requests[1].path, "/v1/messages");
    assert_eq!(
        serde_json::from_slice::<Value>(&requests[0].body).unwrap()["model"],
        WIRE
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&requests[1].body).unwrap()["model"],
        ID
    );
    assert_eq!(
        requests[2].path,
        format!("/v1/model/{WIRE}/invoke-with-response-stream")
    );
    assert_eq!(
        requests[3].path,
        format!("/v1/model/{ID}/invoke-with-response-stream")
    );
    assert_eq!(
        requests[4].path,
        format!("/v1/models/{WIRE}:streamRawPredict")
    );
    assert_eq!(
        requests[5].path,
        format!("/v1/models/{ID}:streamRawPredict")
    );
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

fn request() -> ModelRequest {
    ModelRequest {
        tools: vec![weather_tool()],
        cache_lifetime: CacheLifetime::FiveMinutes,
        conversation: (vec![Input::User {
            text: "What is the weather in Paris? Use the tool.".into(),
            images: Vec::new(),
        }])
        .into(),
        ..harness::request()
    }
}

fn text_block(index: u64, text: &str) -> [Value; 2] {
    [
        json!({"type": "content_block_start", "index": index, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": text}}),
    ]
}

fn stopped(index: u64) -> Value {
    json!({"type": "content_block_stop", "index": index})
}

fn finished(stop_reason: &str) -> [Value; 2] {
    [
        json!({"type": "message_delta", "delta": {"stop_reason": stop_reason}, "usage": {"input_tokens": 10, "cache_read_input_tokens": 4, "output_tokens": 3}}),
        json!({"type": "message_stop"}),
    ]
}

fn started() -> Value {
    json!({"type": "message_start", "message": {"id": "msg_1"}})
}

fn error_code(result: Result<Reply, provider::Error>) -> (ErrorCode, String) {
    let error = result.unwrap_err();
    (error.code(), error.to_string())
}

// The facts a non-streamed probe wrapper (`body`, a full Anthropic Message)
// records beside the content Fiber decodes.
struct Expected {
    text: String,
    calls: Vec<Value>,
    reasoning: usize,
}

/// The usage a recording holds: a non-streamed body's `usage`, or for a
/// real stream (`raw_sse`), the input counts and cache-write split from
/// `message_start` and the output count from the last `message_delta`.
fn recorded_usage(wrapper: &Value) -> Value {
    if let Some(usage) = wrapper.pointer("/body/usage") {
        return usage.clone();
    }
    let events: Vec<Value> = wrapper["raw_sse"]
        .as_str()
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect();
    let start = events
        .iter()
        .find(|e| e["type"] == "message_start")
        .unwrap();
    let delta = events
        .iter()
        .rfind(|e| e["type"] == "message_delta")
        .unwrap();
    let mut usage = start["message"]["usage"].clone();
    usage["output_tokens"] = delta["usage"]["output_tokens"].clone();
    usage
}

fn expected(wrapper: &Value) -> Option<Expected> {
    let body = wrapper.get("body")?.as_object()?;
    let content = body.get("content")?.as_array()?.clone();
    let text = content
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    Some(Expected {
        text,
        calls: content
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .cloned()
            .collect(),
        reasoning: content.iter().filter(|b| b["type"] == "thinking").count(),
    })
}

#[test]
fn every_probe_recording_decodes_into_the_actions_and_usage_it_holds() {
    assert_fixture_label_contract();
    let (mut streams, mut checked, mut statuses, mut usages) = (0, 0, 0, 0);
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
            let (reply, deltas) = decoded(&bytes);
            let reply = reply.unwrap_or_else(|e| panic!("{label}: {e}"));
            assert!(
                matches!(reply.finish, Finish::Completed | Finish::OutputLimit),
                "{label}"
            );

            // Text deltas add up to the reply's text, and each call's
            // argument deltas to its arguments.
            let text: String = deltas
                .iter()
                .filter_map(|d| match d {
                    Delta::Text(t) => Some(t.text.as_str()),
                    Delta::Reasoning(_) | Delta::ToolCallArguments(_) => None,
                })
                .collect();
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
            let streamed = deltas
                .iter()
                .any(|d| matches!(d, Delta::Text(_) | Delta::ToolCallArguments(_)));
            if streamed {
                assert_eq!(text, reply.text(), "{label}");
                for (index, call) in calls.iter().enumerate() {
                    let raw: String = deltas
                        .iter()
                        .filter_map(|d| match d {
                            Delta::ToolCallArguments(a) if a.index as usize == index => {
                                assert_eq!(a.name.as_deref(), Some(call.name.as_str()));
                                Some(a.text.as_str())
                            }
                            Delta::Text(_) | Delta::Reasoning(_) | Delta::ToolCallArguments(_) => {
                                None
                            }
                        })
                        .collect();
                    let parsed: Value = serde_json::from_str(&raw).unwrap();
                    assert_eq!(parsed, call.arguments, "{label}: call {index}");
                }
            }

            let usage = recorded_usage(&exchange.wrapper);
            let count = |key: &str| usage[key].as_u64().unwrap();
            let split = |key: &str| usage["cache_creation"][key].as_u64().unwrap();
            let cache_write: BTreeMap<String, u64> = [
                ("5m", split("ephemeral_5m_input_tokens")),
                ("1h", split("ephemeral_1h_input_tokens")),
            ]
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(k, n)| (k.to_owned(), n))
            .collect();
            assert_eq!(
                reply.tokens,
                Tokens {
                    input: count("input_tokens"),
                    cache_read: count("cache_read_input_tokens"),
                    cache_write,
                    output: count("output_tokens"),
                },
                "{label}"
            );
            usages += 1;

            let Some(want) = expected(&exchange.wrapper) else {
                continue;
            };
            checked += 1;
            assert_eq!(reply.text(), want.text, "{label}");
            assert_eq!(calls.len(), want.calls.len(), "{label}");
            for (call, item) in calls.iter().zip(&want.calls) {
                assert_eq!(call.name, item["name"].as_str().unwrap(), "{label}");
                assert_eq!(
                    call.provider_id,
                    Some(ProviderCallId(item["id"].as_str().unwrap().into())),
                    "{label}"
                );
                assert_eq!(&call.arguments, &item["input"], "{label}");
            }
            let reasoning = reply
                .actions
                .iter()
                .filter(|action| matches!(action, ReplyAction::Reasoning(_)))
                .count();
            assert_eq!(reasoning, want.reasoning, "{label}");
        }
    }
    // 26 streams (16 non-streamed Message bodies, 10 real SSE recordings),
    // every one's usage checked, and 8 HTTP error statuses.
    assert_eq!((streams, checked, usages, statuses), (26, 16, 26, 8));
}

#[test]
fn the_hard_question_stream_decodes_thinking_then_text() {
    let exchanges = parsed("research/anthropic-messages-probe/raw/stream.json");
    let exchange = exchanges
        .into_iter()
        .find(|e| e.label.contains("thinking forced"))
        .unwrap();
    let Recorded::Stream(bytes) = exchange.response else {
        panic!("expected a stream");
    };
    let reply = decoded(&bytes).0.unwrap();
    assert!(
        reply.text().starts_with("There are **62**"),
        "{}",
        reply.text()
    );
    let [
        ReplyAction::Reasoning(ReasoningCompleted {
            text,
            provider_item,
        }),
        ReplyAction::Text(part),
    ] = reply.actions.as_slice()
    else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(part.text, reply.text());
    // The model streamed a signature but no readable summary for this
    // question (`docs/events.md`: "`""` when the provider sent none").
    assert_eq!(text, "");
    let item = provider_item.as_ref().unwrap();
    assert_eq!(item["type"], "thinking");
    assert!(item["signature"].as_str().unwrap().len() > 100);
}

#[test]
fn the_tool_use_stream_decodes_the_call() {
    let exchanges = parsed("research/anthropic-messages-probe/raw/stream.json");
    let exchange = exchanges
        .into_iter()
        .find(|e| e.label.contains("stream tool use"))
        .unwrap();
    let Recorded::Stream(bytes) = exchange.response else {
        panic!("expected a stream");
    };
    let (reply, deltas) = decoded(&bytes);
    let reply = reply.unwrap();
    let [ReplyAction::ToolCall(call)] = reply.actions.as_slice() else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(
        call,
        &ToolCallRequested {
            name: "get_weather".into(),
            arguments: json!({"city": "Paris"}),
            provider_id: Some(ProviderCallId("toolu_01AXa3EtWnvLzfgA63BeZm68".into())),
            repair: None,
            ran_by: None,
            provider_item: None,
        }
    );
    assert!(deltas.iter().any(
        |d| matches!(d, Delta::ToolCallArguments(a) if a.name.as_deref() == Some("get_weather"))
    ));
    assert_eq!(reply.finish, Finish::Completed);
    assert_eq!(
        reply.generation_id,
        Some(GenerationId("msg_011CfXSx5JPwTKf8hnNi81M7".into()))
    );
}

fn single_call(events: &[Value]) -> Value {
    let reply = decoded(&stream(events)).0.unwrap();
    let [ReplyAction::ToolCall(call)] = reply.actions.as_slice() else {
        panic!("{:?}", reply.actions);
    };
    call.arguments.clone()
}

#[test]
fn a_tool_use_with_no_input_text_records_an_empty_object() {
    // A tool that takes no arguments streams `input: {}` and no deltas.
    let arguments = single_call(&[
        started(),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "t1", "name": "f", "input": {}}}),
        stopped(0),
        finished("tool_use")[0].clone(),
        finished("tool_use")[1].clone(),
    ]);
    assert_eq!(arguments, json!({}));
}

#[test]
fn a_call_with_no_input_text_is_sent_back_as_an_empty_object() {
    // The request after the tool result carries the call back; `input: ""`
    // there is an HTTP 400 (#1295).
    let events = [
        started(),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "toolu_1", "name": "ping", "input": {}}}),
        stopped(0),
        finished("tool_use")[0].clone(),
        finished("tool_use")[1].clone(),
    ];
    let reply = decoded(&stream(&events)).0.unwrap();
    let [ReplyAction::ToolCall(call)] = reply.actions.as_slice() else {
        panic!("{:?}", reply.actions);
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let request = ModelRequest {
        conversation: (vec![
            Input::ToolCall {
                action_id: ActionId("a_1".into()),
                call: call.clone(),
                model: "anthropic/claude-sonnet-5-5".into(),
            },
            Input::ToolResult {
                pdfs: Vec::new(),
                action_id: ActionId("a_1".into()),
                text: "pong".into(),
                is_error: false,
                images: Vec::new(),
            },
        ])
        .into(),
        ..request()
    };
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let sent = sent_body(&server, 0)["messages"][0]["content"].clone();
    let tool_use = sent
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "tool_use")
        .unwrap_or_else(|| panic!("{sent}"));
    assert_eq!(tool_use["input"], json!({}));
}

#[test]
fn a_tool_use_whose_input_text_does_not_parse_records_the_raw_text() {
    let arguments = single_call(&[
        started(),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "t1", "name": "f", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": "{\"a\":"}}),
        stopped(0),
        finished("tool_use")[0].clone(),
        finished("tool_use")[1].clone(),
    ]);
    assert_eq!(arguments, json!("{\"a\":"));
}

#[test]
fn a_tool_uses_empty_array_input_is_not_sent_as_a_seed() {
    // The `Value::Array` arm of the seed filter (`Decoder::start`) has no
    // probed example: every recorded tool call takes an object. An empty
    // array must be treated the same as an empty object, a placeholder the
    // deltas fill in, or the two tool calls below would glue their
    // arguments onto a stray `[]`.
    let (reply, _) = decoded(&stream(&[
        started(),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "t1", "name": "f", "input": []}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": "[1,2]"}}),
        stopped(0),
        finished("tool_use")[0].clone(),
        finished("tool_use")[1].clone(),
    ]));
    let reply = reply.unwrap();
    let [ReplyAction::ToolCall(call)] = reply.actions.as_slice() else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(call.arguments, json!([1, 2]));
}

#[test]
fn interleaved_tool_use_blocks_decode_independently_by_index() {
    // Two tool calls whose deltas interleave before either closes, so a
    // decoder that confused their indices would merge their arguments.
    let (reply, deltas) = decoded(&stream(&[
        started(),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "t0", "name": "first", "input": {}}}),
        json!({"type": "content_block_start", "index": 1, "content_block": {
            "type": "tool_use", "id": "t1", "name": "second", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": "{\"a\":1}"}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {
            "type": "input_json_delta", "partial_json": "{\"b\":2}"}}),
        stopped(0),
        stopped(1),
        finished("tool_use")[0].clone(),
        finished("tool_use")[1].clone(),
    ]));
    let reply = reply.unwrap();
    let [ReplyAction::ToolCall(first), ReplyAction::ToolCall(second)] = reply.actions.as_slice()
    else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(first.name, "first");
    assert_eq!(first.arguments, json!({"a": 1}));
    assert_eq!(second.name, "second");
    assert_eq!(second.arguments, json!({"b": 2}));
    let indices: Vec<u32> = deltas
        .iter()
        .filter_map(|d| match d {
            Delta::ToolCallArguments(a) => Some(a.index),
            Delta::Text(_) | Delta::Reasoning(_) => None,
        })
        .collect();
    assert_eq!(indices, [0, 1]);
}

#[test]
fn thinking_delta_text_streams_as_reasoning_and_joins_in_order() {
    let (reply, deltas) = decoded(&stream(&[
        started(),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "thinking_delta", "thinking": "Let"}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "thinking_delta", "thinking": " me think."}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "signature_delta", "signature": "sig"}}),
        stopped(0),
        finished("end_turn")[0].clone(),
        finished("end_turn")[1].clone(),
    ]));
    let reply = reply.unwrap();
    let [
        ReplyAction::Reasoning(ReasoningCompleted {
            text,
            provider_item,
        }),
    ] = reply.actions.as_slice()
    else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(text, "Let me think.");
    assert_eq!(provider_item.as_ref().unwrap()["signature"], "sig");
    assert_eq!(
        deltas,
        [
            Delta::Reasoning(TextDelta { text: "Let".into() }),
            Delta::Reasoning(TextDelta {
                text: " me think.".into()
            }),
        ]
    );
}

#[test]
fn a_recording_served_by_the_fake_server_runs_through_the_seam() {
    let exchanges = parsed("research/anthropic-messages-probe/raw/stream.json");
    let exchange = exchanges
        .into_iter()
        .find(|e| e.label.contains("plain text"))
        .unwrap();
    let Recorded::Stream(bytes) = exchange.response else {
        panic!("expected a stream");
    };
    let server = ProviderServer::start([Response::stream(bytes.clone())]).unwrap();
    let provider: Box<dyn Provider> = Box::new(Messages::new(endpoint(&server)));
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
    assert_eq!(sent.path, "/v1/messages");
    assert_ne!(sent.header("x-api-key"), None);
    assert!(!String::from_utf8_lossy(&sent.body).contains("sk-secret"));
    assert_eq!(sent.header("anthropic-version"), Some("2023-06-01"));
    assert!(sent.header("user-agent").unwrap().starts_with("fiber/"));
    assert_eq!(sent.header("accept"), Some("text/event-stream"));
}

#[test]
fn a_request_body_has_anthropics_shape() {
    let server = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    let messages = Messages::new(endpoint(&server));
    let mut reordered = request();
    reordered.tools.push(ToolDefinition {
        name: "aaa_tool".into(),
        description: "First alphabetically.".into(),
        input_schema: json!({"type": "object", "properties": {}, "required": []}),
        deferred: false,
        hosted: None,
    });
    for request in [request(), reordered] {
        run(Box::new(messages.request(&request))).0.unwrap();
    }
    let body = sent_body(&server, 0);
    assert_eq!(body["model"], "claude-sonnet-5-5");
    let marker = json!({"type": "ephemeral"});
    assert_eq!(
        body["system"],
        json!([{"type": "text", "text": "You are terse.", "cache_control": marker}])
    );
    assert_eq!(body["stream"], true);
    assert_eq!(body["tool_choice"], json!({"type": "auto"}));
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": [
            {"type": "text", "text": "What is the weather in Paris? Use the tool.",
             "cache_control": marker}]}])
    );
    assert_eq!(
        body["tools"],
        json!([{"name": "get_weather", "description": "Weather for a city.",
            "input_schema": weather_tool().input_schema, "strict": true}])
    );
    let reordered = sent_body(&server, 1);
    assert_eq!(reordered["tools"][0]["name"], "aaa_tool");
    assert_eq!(
        reordered["tools"][0]["strict"], false,
        "its schema does not fit the strict subset"
    );
    assert_eq!(body.get("thinking"), None);
    assert_eq!(body.get("output_config"), None);
}

#[test]
fn adaptive_thinking_is_sent_as_an_effort_not_a_token_budget() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    request.thinking = Some(contract::ThinkingLevel::Medium);
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let body = sent_body(&server, 0);
    assert_eq!(body["thinking"], json!({"type": "adaptive"}));
    assert_eq!(body["output_config"], json!({"effort": "medium"}));
    assert_eq!(body.get("max_tokens"), None);
}

#[test]
fn thinking_display_is_summarized_only_for_opted_in_adaptive_requests() {
    let server = ProviderServer::start(
        (0..5)
            .map(|_| Response::stream(Vec::new()))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let send = |compat: Value, level| {
        let mut request = request();
        request.thinking = Some(level);
        let endpoint = Endpoint {
            compat: provider::Compat::from_data(compat.as_object().unwrap()),
            ..endpoint(&server)
        };
        let (reply, _) = run(Box::new(Messages::new(endpoint).request(&request)));
        assert!(reply.is_err(), "the intentionally empty response must fail");
    };

    send(
        json!({"thinking_display": true}),
        contract::ThinkingLevel::Medium,
    );
    send(
        json!({"thinking_display": true, "bedrock_invoke": true}),
        contract::ThinkingLevel::Medium,
    );
    send(
        json!({"thinking_display": true, "thinking_budget": true}),
        contract::ThinkingLevel::Medium,
    );
    send(json!({}), contract::ThinkingLevel::Medium);
    send(
        json!({"thinking_display": true}),
        contract::ThinkingLevel::Off,
    );

    let bodies: Vec<Value> = (0..5).map(|index| sent_body(&server, index)).collect();
    assert_eq!(
        bodies[0]["thinking"],
        json!({"type": "adaptive", "display": "summarized"})
    );
    assert_eq!(bodies[0]["output_config"], json!({"effort": "medium"}));
    assert_eq!(
        bodies[1]["thinking"],
        json!({"type": "adaptive", "display": "summarized"})
    );
    assert_eq!(bodies[1]["output_config"], json!({"effort": "medium"}));
    assert_eq!(
        bodies[2]["thinking"],
        json!({"type": "enabled", "budget_tokens": 8192})
    );
    assert_eq!(bodies[2].get("output_config"), None);
    assert_eq!(bodies[2]["thinking"].get("display"), None);
    assert_eq!(bodies[3]["thinking"], json!({"type": "adaptive"}));
    assert_eq!(bodies[3]["thinking"].get("display"), None);
    assert_eq!(bodies[4]["thinking"], json!({"type": "disabled"}));
    assert_eq!(bodies[4].get("output_config"), None);
}

#[test]
fn thinking_off_disables_adaptive_thinking() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    request.thinking = Some(contract::ThinkingLevel::Off);
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["thinking"],
        json!({"type": "disabled"})
    );
}

#[test]
fn tool_choice_names_a_tool_outside_anthropics_own_values() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    request.tool_choice = "get_weather".into();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["tool_choice"],
        json!({"type": "tool", "name": "get_weather"})
    );
}

#[test]
fn max_tokens_is_the_models_limit_and_never_exceeds_it() {
    let server =
        ProviderServer::start([completed_reply(), completed_reply(), completed_reply()]).unwrap();
    let limited = |extra: Value| Endpoint {
        max_output_tokens: Some(64_000),
        extra_body: extra.as_object().unwrap().clone(),
        ..endpoint(&server)
    };
    for extra in [
        json!({}),
        json!({"max_tokens": 1024}),
        json!({"max_tokens": 200_000}),
    ] {
        run(Box::new(Messages::new(limited(extra)).request(&request())))
            .0
            .unwrap();
    }
    let sent: Vec<Value> = (0..3)
        .map(|n| sent_body(&server, n)["max_tokens"].clone())
        .collect();
    assert_eq!(sent, [json!(64_000), json!(1024), json!(64_000)]);
}

#[test]
fn an_enum_with_an_object_or_array_value_is_sent_not_strict() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let with_enum = |name: &str, values: Value| ToolDefinition {
        name: name.into(),
        input_schema: json!({
            "type": "object",
            "properties": {"pick": {"type": "string", "enum": values}},
            "required": ["pick"],
            "additionalProperties": false
        }),
        ..weather_tool()
    };
    let mut request = request();
    request.tools = vec![
        with_enum("a_array", json!([["x"]])),
        with_enum("b_object", json!([{"x": 1}])),
        with_enum("c_plain", json!(["x", 1, null])),
    ];
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let strict: Vec<bool> = sent_body(&server, 0)["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["strict"].as_bool().unwrap())
        .collect();
    assert_eq!(strict, [false, false, true]);
}

#[test]
fn past_twenty_strict_tools_the_rest_are_sent_not_strict() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    request.tools = (0..22)
        .map(|i| ToolDefinition {
            name: format!("tool_{i:02}"),
            ..weather_tool()
        })
        .collect();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let strict: Vec<bool> = sent_body(&server, 0)["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["strict"].as_bool().unwrap())
        .collect();
    assert_eq!(strict.iter().filter(|s| **s).count(), 20);
    assert_eq!(&strict[20..], [false, false]);
}

/// Four turns: user, assistant tool call, tool result, user. `previous_end`
/// names the boundary after the first two inputs, so its marker lands on the
/// assistant's tool-call block, not the system prompt or the final message
/// (`docs/prompt-cache.md`, "Cache markers and keys").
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
                provider_id: Some(ProviderCallId("toolu_1".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "anthropic/claude-sonnet-5-5".into(),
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

#[test]
fn the_previous_end_marker_lands_on_the_boundary_it_names() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let request = ModelRequest {
        conversation: (four_turn_conversation()).into(),
        previous_end: Some(2),
        sent_tools: None,
        cache_lifetime: CacheLifetime::OneHour,
        ..request()
    };
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let hour = json!({"type": "ephemeral", "ttl": "1h"});
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([
            {"role": "user", "content": "What is the weather in Paris?"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "get_weather",
                 "input": {"city": "Paris"}, "cache_control": hour}]},
            // The tool result and the next user turn share one message: both
            // are Anthropic's `user` role, and nothing in the conversation
            // starts a new one between them.
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "18 C, clear"},
                {"type": "text", "text": "And Rome?", "cache_control": hour}]},
        ])
    );
}

#[test]
fn reasoning_goes_back_unchanged_only_to_the_model_reference_that_produced_it() {
    let exchanges = parsed("research/anthropic-messages-probe/raw/stream.json");
    let exchange = exchanges
        .into_iter()
        .find(|e| e.label.contains("thinking forced"))
        .unwrap();
    let Recorded::Stream(bytes) = exchange.response else {
        panic!("expected a stream");
    };
    let reply = decoded(&bytes).0.unwrap();
    let ReplyAction::Reasoning(ReasoningCompleted {
        provider_item: Some(item),
        ..
    }) = &reply.actions[0]
    else {
        panic!("{:?}", reply.actions);
    };

    let mut conversation = request().conversation.to_vec();
    conversation.extend([
        Input::Reasoning {
            model: "openai/gpt-6-luna".into(),
            text: "another model's thoughts".into(),
            provider_item: Some(json!({"type": "reasoning", "encrypted_content": "other"})),
        },
        Input::Reasoning {
            model: "anthropic/claude-sonnet-5-5".into(),
            text: String::new(),
            provider_item: Some(item.clone()),
        },
        Input::Assistant {
            model: "anthropic/claude-sonnet-5-5".into(),
            text: reply.text().clone(),
            provider_item: None,
        },
        Input::ToolCall {
            action_id: ActionId("a_1".into()),
            call: ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: Some(ProviderCallId("toolu_1".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "anthropic/claude-sonnet-5-5".into(),
        },
        Input::ToolResult {
            pdfs: Vec::new(),
            action_id: ActionId("a_1".into()),
            text: "18 C, clear".into(),
            is_error: false,
            images: Vec::new(),
        },
    ]);
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let request = ModelRequest {
        conversation: conversation.into(),
        ..request()
    };
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let body = sent_body(&server, 0);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": "What is the weather in Paris? Use the tool."},
            {"role": "assistant", "content": [item, {"type": "text", "text": reply.text()},
                {"type": "tool_use", "id": "toolu_1", "name": "get_weather", "input": {"city": "Paris"}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "18 C, clear",
                 "cache_control": {"type": "ephemeral"}}]},
        ])
    );
    let sent = String::from_utf8(server.requests()[0].body.clone()).unwrap();
    assert!(!sent.contains("another model"));
    assert!(!sent.contains("\"other\""));
    assert!(sent.contains(item["signature"].as_str().unwrap()));
}

#[test]
fn an_error_event_mid_stream_fails_the_call_and_drops_what_it_streamed() {
    let overloaded = stream(&[
        started(),
        text_block(0, "Checking")[0].clone(),
        text_block(0, "Checking")[1].clone(),
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
    ]);
    let server = ProviderServer::start([
        Response::stream(overloaded.clone()),
        Response::stream(overloaded).header("x-should-retry", "false"),
    ])
    .unwrap();
    let messages = Messages::new(endpoint(&server));
    let (result, deltas) = run(Box::new(messages.request(&request())));
    let Err(CallError::Failed {
        failure,
        should_retry: None,
        ..
    }) = result
    else {
        panic!("{result:?}");
    };
    let (vetoed, _) = run(Box::new(messages.request(&request())));
    let Err(CallError::Failed {
        should_retry: Some(false),
        ..
    }) = vetoed
    else {
        panic!("{vetoed:?}");
    };
    assert_eq!(failure.code, ErrorCode::ProviderUnavailable);
    let said = failure.provider.unwrap();
    assert_eq!(
        said.code.as_deref().map(String::as_str),
        Some("overloaded_error")
    );
    assert_eq!(
        (
            said.name.as_ref(),
            said.status.unwrap(),
            said.message.as_str()
        ),
        ("anthropic", 200, "Overloaded")
    );
    assert_eq!(
        deltas,
        [Delta::Text(TextDelta {
            text: "Checking".into()
        })]
    );

    let error = |t: &str| stream(&[json!({"type": "error", "error": {"type": t, "message": ""}})]);
    assert_eq!(
        error_code(decoded(&error("rate_limit_error")).0).0,
        ErrorCode::RateLimited
    );
    assert_eq!(
        error_code(decoded(&error("api_error")).0).0,
        ErrorCode::ProviderUnavailable
    );
    assert_eq!(
        error_code(decoded(&error("not_found_error")).0).0,
        ErrorCode::StreamIncomplete
    );
}

#[test]
fn a_stream_cut_short_fails_the_call() {
    let (code, message) =
        error_code(decoded(&stream(&[started(), text_block(0, "a")[0].clone()])).0);
    assert_eq!(code, ErrorCode::StreamIncomplete);
    assert!(message.contains("message_stop"), "{message}");
    let (code, _) = error_code(decoded(b"data: {not json}\n\n").0);
    assert_eq!(code, ErrorCode::StreamIncomplete);
}

#[test]
fn each_stop_reason_maps_as_the_docs_say_and_an_unknown_one_fails() {
    let end = |stop_reason: &str| {
        decoded(&stream(&[
            started(),
            finished(stop_reason)[0].clone(),
            finished(stop_reason)[1].clone(),
        ]))
        .0
    };
    for reason in ["end_turn", "tool_use", "stop_sequence"] {
        assert_eq!(end(reason).unwrap().finish, Finish::Completed, "{reason}");
    }
    assert_eq!(end("max_tokens").unwrap().finish, Finish::OutputLimit);
    assert_eq!(
        error_code(end("model_context_window_exceeded")).0,
        ErrorCode::ContextOverflow
    );
    let (code, message) = error_code(end("refusal"));
    assert_eq!(code, ErrorCode::Refused);
    assert!(message.contains("refusal"), "{message}");
    let (code, message) = error_code(
        decoded(&stream(&[
            started(),
            json!({"type": "message_delta", "delta": {"stop_reason": "refusal",
                "stop_details": {"type": "refusal", "category": "cyber",
                "explanation": "This looks like malware."}}}),
            json!({"type": "message_stop"}),
        ]))
        .0,
    );
    assert_eq!(code, ErrorCode::Refused);
    assert!(message.contains("This looks like malware."), "{message}");
    // A paused hosted-tool loop comes back as `Paused` with its blocks.
    let (reply, _) = decoded(&stream(&[
        started(),
        text_block(0, "searching")[0].clone(),
        text_block(0, "searching")[1].clone(),
        stopped(0),
        finished("pause_turn")[0].clone(),
        finished("pause_turn")[1].clone(),
    ]));
    let reply = reply.unwrap();
    assert_eq!(
        reply.finish,
        Finish::Paused {
            content: vec![json!({"type": "text", "text": "searching"})],
        }
    );
    // A reason no protocol maps still fails as unknown.
    let (code, message) = error_code(end("frobnicate"));
    assert_eq!(code, ErrorCode::UnknownStopReason);
    assert!(message.contains("frobnicate"), "{message}");
}

#[test]
fn schema_enforcement_failure_is_stream_incomplete() {
    let end = finished("schema_enforcement_failed");
    let server = ProviderServer::start([Response::stream(stream(&[
        started(),
        end[0].clone(),
        end[1].clone(),
    ]))])
    .unwrap();
    let result = run(Box::new(
        Messages::new(endpoint(&server)).request(&request()),
    ))
    .0;
    let Err(CallError::Failed { failure, .. }) = result else {
        panic!("expected the provider to fail");
    };
    assert_eq!(failure.code, ErrorCode::StreamIncomplete);
    let provider = failure.provider.unwrap();
    assert_eq!(provider.status, Some(200));
    assert!(
        provider.message.contains("schema_enforcement_failed"),
        "{}",
        provider.message
    );
}

#[test]
fn a_context_overflow_is_recognised_only_in_its_seen_shape() {
    let body = |message: &str| {
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
            .to_string()
    };
    let server = ProviderServer::start([
        Response::status(
            400,
            body("prompt is too long: 220000 tokens > 200000 maximum"),
        ),
        Response::status(400, body("Your prompt was flagged.")),
    ])
    .unwrap();
    let messages = Messages::new(endpoint(&server));
    let codes: Vec<ErrorCode> = (0..2)
        .map(|_| match run(Box::new(messages.request(&request()))).0 {
            Err(CallError::Failed { failure, .. }) => failure.code,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        codes,
        [ErrorCode::ContextOverflow, ErrorCode::InvalidRequest]
    );
}

#[test]
fn an_empty_reply_text_is_not_sent() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    let mut conversation = request.conversation.to_vec();
    conversation.push(Input::Assistant {
        model: "anthropic/claude-sonnet-5-5".into(),
        text: String::new(),
        provider_item: None,
    });
    request.conversation = conversation.into();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([{"role": "user", "content": [
            {"type": "text", "text": "What is the weather in Paris? Use the tool.",
             "cache_control": {"type": "ephemeral"}}]}])
    );
}

#[test]
fn redacted_thinking_is_kept_and_sent_back_unchanged() {
    let redacted = json!({"type": "redacted_thinking", "data": "EmwKAhgBEgy3va3pzix"});
    let (reply, deltas) = decoded(&stream(&[
        started(),
        json!({"type": "content_block_start", "index": 0, "content_block": redacted}),
        stopped(0),
        finished("end_turn")[0].clone(),
        finished("end_turn")[1].clone(),
    ]));
    assert_eq!(deltas, []);
    let reply = reply.unwrap();
    assert_eq!(
        reply.actions,
        [ReplyAction::Reasoning(ReasoningCompleted {
            text: String::new(),
            provider_item: Some(redacted.clone()),
        })]
    );

    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    let mut conversation = request.conversation.to_vec();
    conversation.extend([
        Input::Reasoning {
            model: "anthropic/claude-sonnet-5-5".into(),
            text: String::new(),
            provider_item: Some(redacted.clone()),
        },
        Input::Assistant {
            model: "anthropic/claude-sonnet-5-5".into(),
            text: "Done.".into(),
            provider_item: None,
        },
    ]);
    request.conversation = conversation.into();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(sent_body(&server, 0)["messages"][1]["content"][0], redacted);
}

#[test]
fn cache_writes_are_split_by_lifetime_from_message_start() {
    let (reply, _) = decoded(&stream(&[
        json!({"type": "message_start", "message": {"id": "msg_1", "usage": {
            "input_tokens": 3, "cache_creation_input_tokens": 1500,
            "cache_read_input_tokens": 0,
            "cache_creation": {"ephemeral_5m_input_tokens": 500,
                "ephemeral_1h_input_tokens": 1000},
            "output_tokens": 1}}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {
            "input_tokens": 3, "cache_creation_input_tokens": 1500,
            "cache_read_input_tokens": 0, "output_tokens": 9}}),
        json!({"type": "message_stop"}),
    ]));
    assert_eq!(
        reply.unwrap().tokens,
        Tokens {
            input: 3,
            cache_read: 0,
            cache_write: BTreeMap::from([("1h".into(), 1000), ("5m".into(), 500)]),
            output: 9,
        }
    );
}

#[test]
fn text_around_a_tool_call_decodes_and_replays_in_that_order() {
    let (reply, _) = decoded(&stream(&[
        started(),
        text_block(0, "A")[0].clone(),
        text_block(0, "A")[1].clone(),
        stopped(0),
        json!({"type": "content_block_start", "index": 1, "content_block": {
            "type": "tool_use", "id": "t1", "name": "get_weather", "input": {"city": "Paris"}}}),
        stopped(1),
        text_block(2, "B")[0].clone(),
        text_block(2, "B")[1].clone(),
        stopped(2),
        finished("tool_use")[0].clone(),
        finished("tool_use")[1].clone(),
    ]));
    let reply = reply.unwrap();
    assert!(matches!(
        reply.actions.as_slice(),
        [
            ReplyAction::Text(a),
            ReplyAction::ToolCall(_),
            ReplyAction::Text(b),
        ] if a.text == "A" && a.provider_item.is_none() && b.text == "B"
    ));

    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    request.previous_end = Some(2);
    let mut conversation = request.conversation.to_vec();
    conversation.extend([
        Input::Assistant {
            model: "anthropic/claude-sonnet-5-5".into(),
            text: "A".into(),
            provider_item: None,
        },
        Input::ToolCall {
            action_id: ActionId("a_1".into()),
            call: ToolCallRequested {
                name: "get_weather".into(),
                arguments: json!({"city": "Paris"}),
                provider_id: Some(ProviderCallId("t1".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "anthropic/claude-sonnet-5-5".into(),
        },
        Input::Assistant {
            model: "anthropic/claude-sonnet-5-5".into(),
            text: "B".into(),
            provider_item: None,
        },
    ]);
    request.conversation = conversation.into();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let marker = json!({"type": "ephemeral"});
    assert_eq!(
        sent_body(&server, 0)["messages"][1],
        json!({"role": "assistant", "content": [
            {"type": "text", "text": "A", "cache_control": marker},
            {"type": "tool_use", "id": "t1", "name": "get_weather", "input": {"city": "Paris"}},
            // A trailing assistant message carries no last-block marker, so
            // a paused reply goes back unchanged.
            {"type": "text", "text": "B"},
        ]})
    );
}

#[test]
fn an_empty_text_block_is_not_logged() {
    // A text block with no deltas, then one that has text. A part with
    // neither text nor a provider item is not logged.
    let (reply, _) = decoded(&stream(&[
        started(),
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        stopped(0),
        text_block(1, "B")[0].clone(),
        text_block(1, "B")[1].clone(),
        stopped(1),
        finished("end_turn")[0].clone(),
        finished("end_turn")[1].clone(),
    ]));
    let reply = reply.unwrap();
    assert_eq!(reply.text(), "B");
    assert!(matches!(
        reply.actions.as_slice(),
        [ReplyAction::Text(part)] if part.text == "B" && part.provider_item.is_none()
    ));
}

#[test]
fn corrected_lua_schema_takes_twentieth_strict_slot_by_name() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let protocol = Messages::new(endpoint(&server));
    let mut tools: Vec<ToolDefinition> = (0..19)
        .map(|i| strict_tool(&format!("a_{i:02}"), false))
        .collect();
    tools.push(harness::lua_empty_tool());
    tools.push(strict_tool("z_later", false));
    let mut req = request();
    req.tools = tools;
    run(protocol.call(&req)).0.unwrap();
    let sent = sent_body(&server, 0)["tools"].clone();
    let find = |name: &str| {
        sent.as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()
    };
    // The 20-tool cap and name-order overflow are documented in
    // `docs/model-routing.md`, "Anthropic messages wire facts"; name sorting
    // is also described in `docs/prompt-cache.md`, "Bytes", and implemented
    // by `wire_tools` in `anthropic_messages.rs`.
    assert_eq!(find("lua_empty")["strict"], json!(true));
    assert_eq!(find("z_later")["strict"], json!(false));
}

#[test]
fn wire_tools_is_what_the_request_sends() {
    let tools = wire_tools::wire_tools_fixture();
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let messages = Messages::new(endpoint(&server));
    let wired: Vec<Value> = messages
        .wire_tools(&tools)
        .into_iter()
        .map(Value::Object)
        .collect();
    let mut request = request();
    request.tools = tools;
    run(Box::new(messages.request(&request))).0.unwrap();
    let sent = sent_body(&server, 0)["tools"].clone();
    assert_eq!(Value::Array(wired), sent);
    let strict: Vec<bool> = sent
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["strict"].as_bool().unwrap())
        .collect();
    assert_eq!(strict.iter().filter(|s| **s).count(), 20);
    let by_name = |name: &str| {
        sent.as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()["strict"]
            .clone()
    };
    assert_eq!(by_name("a_loose"), json!(false));
    assert_eq!(by_name("z_enum"), json!(false));
}

#[test]
fn a_failed_tool_result_sends_is_error_and_a_success_sends_none() {
    // `is_error` is Anthropic's `tool_result` flag
    // (platform.claude.com/docs/en/agents-and-tools/tool-use/handle-tool-calls).
    let conversation = |is_error: bool| {
        vec![
            Input::ToolCall {
                action_id: ActionId("a_1".into()),
                call: ToolCallRequested {
                    name: "get_weather".into(),
                    arguments: json!({"city": "Paris"}),
                    provider_id: Some(ProviderCallId("toolu_1".into())),
                    repair: None,
                    ran_by: None,
                    provider_item: None,
                },
                model: "anthropic/claude-sonnet-5-5".into(),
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
    let block = |is_error: bool| {
        let server = ProviderServer::start([completed_reply()]).unwrap();
        let request = ModelRequest {
            conversation: (conversation(is_error)).into(),
            ..request()
        };
        run(Box::new(Messages::new(endpoint(&server)).request(&request)))
            .0
            .unwrap();
        sent_body(&server, 0)["messages"][1]["content"][0].clone()
    };
    assert_eq!(
        block(true),
        json!({"type": "tool_result", "tool_use_id": "toolu_1", "content": "boom",
               "is_error": true, "cache_control": {"type": "ephemeral"}})
    );
    let success = block(false);
    assert_eq!(
        success,
        json!({"type": "tool_result", "tool_use_id": "toolu_1", "content": "boom",
               "cache_control": {"type": "ephemeral"}})
    );
    assert!(success.get("is_error").is_none());
}

/// A conversation whose one tool result carries `images`.
fn image_conversation(is_error: bool, images: Vec<contract::provider::ImageRef>) -> Vec<Input> {
    vec![
        Input::ToolCall {
            action_id: ActionId("a_1".into()),
            call: ToolCallRequested {
                name: "read".into(),
                arguments: json!({"path": "a.png"}),
                provider_id: Some(ProviderCallId("toolu_1".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "anthropic/claude-sonnet-5-5".into(),
        },
        Input::ToolResult {
            pdfs: Vec::new(),
            action_id: ActionId("a_1".into()),
            text: "Image: 2x1 image/png.\n".into(),
            is_error,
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

/// The request bodies the server saw for `request`, sent `times` times.
#[track_caller]
fn bodies_of(request: &ModelRequest, times: usize) -> Vec<Vec<u8>> {
    let server = ProviderServer::start((0..times).map(|_| completed_reply())).unwrap();
    for _ in 0..times {
        run(Box::new(Messages::new(endpoint(&server)).request(request)))
            .0
            .unwrap();
    }
    server.requests().into_iter().map(|r| r.body).collect()
}

#[test]
fn a_stored_image_is_sent_inside_the_tool_result_after_its_text() {
    let request = ModelRequest {
        conversation: (image_conversation(false, vec![png_ref("artifacts/i_1.png")])).into(),
        media: harness::media(&[("artifacts/i_1.png", b"abcd")]),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["messages"][1]["content"][0],
        json!({
            "type": "tool_result",
            "tool_use_id": "toolu_1",
            "content": [
                {"type": "text", "text": "Image: 2x1 image/png.\n"},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": "YWJjZA=="}},
            ],
            "cache_control": {"type": "ephemeral"},
        })
    );
}

#[test]
fn a_failed_result_with_an_image_still_sets_is_error() {
    let request = ModelRequest {
        conversation: (image_conversation(true, vec![png_ref("i.png")])).into(),
        media: harness::media(&[("i.png", b"abcd")]),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let block = sent_body(&server, 0)["messages"][1]["content"][0].clone();
    assert_eq!(block["is_error"], true);
    assert_eq!(block["content"][1]["type"], "image");
}

#[test]
fn an_image_that_cannot_be_read_is_named_in_the_text_and_not_sent() {
    let request = ModelRequest {
        conversation: (image_conversation(false, vec![png_ref("artifacts/gone.png")])).into(),
        media: Default::default(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["messages"][1]["content"][0]["content"],
        "Image: 2x1 image/png.\n[Image artifacts/gone.png could not be read.]"
    );
}

#[test]
fn a_resume_sends_the_same_bytes() {
    let request = ModelRequest {
        conversation: (image_conversation(false, vec![png_ref("i.png")])).into(),
        media: harness::media(&[("i.png", b"\x89PNG bytes that are not a png")]),
        ..request()
    };
    let bodies = bodies_of(&request, 2);
    assert_eq!(bodies[0], bodies[1]);
}

/// A conversation whose one tool result carries a PDF with two pages.
fn pdf_conversation(pdf: contract::provider::PdfRef) -> Vec<Input> {
    vec![
        Input::ToolCall {
            action_id: ActionId("a_1".into()),
            call: ToolCallRequested {
                name: "read".into(),
                arguments: json!({"path": "a.pdf"}),
                provider_id: Some(ProviderCallId("toolu_1".into())),
                repair: None,
                ran_by: None,
                provider_item: None,
            },
            model: "anthropic/claude-sonnet-5-5".into(),
        },
        Input::ToolResult {
            action_id: ActionId("a_1".into()),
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
fn a_stored_pdf_is_sent_inside_the_tool_result_as_a_document() {
    let request = ModelRequest {
        conversation: (pdf_conversation(pdf_ref("artifacts/p_1.pdf", None))).into(),
        media: harness::media(&[("artifacts/p_1.pdf", b"abcd")]),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["messages"][1]["content"][0],
        json!({
            "type": "tool_result",
            "tool_use_id": "toolu_1",
            "content": [
                {"type": "text", "text": "PDF: 2 pages.\n"},
                {"type": "document", "source": {
                    "type": "base64", "media_type": "application/pdf", "data": "YWJjZA=="}},
            ],
            "cache_control": {"type": "ephemeral"},
        })
    );
}

#[test]
fn a_result_without_an_image_keeps_a_string_content() {
    let request = ModelRequest {
        conversation: (image_conversation(false, Vec::new())).into(),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["messages"][1]["content"][0]["content"],
        "Image: 2x1 image/png.\n"
    );
}

#[test]
fn a_text_only_model_gets_no_image_part_and_the_result_says_so() {
    let request = ModelRequest {
        conversation: (image_conversation(false, vec![png_ref("artifacts/i_1.png")])).into(),
        media: harness::media(&[("artifacts/i_1.png", b"abcd")]),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let endpoint = Endpoint {
        text_only: true,
        ..endpoint(&server)
    };
    run(Box::new(Messages::new(endpoint).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["messages"][1]["content"][0]["content"],
        "Image: 2x1 image/png.\n[Image artifacts/i_1.png left out: this model does not take images.]"
    );
}

#[test]
fn web_search_requests_in_usage_become_the_reply_count() {
    // Count on message_delta.
    let (reply, _) = decoded(&stream(&[
        started(),
        text_block(0, "hi")[0].clone(),
        text_block(0, "hi")[1].clone(),
        stopped(0),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 9,
                "server_tool_use": {"web_search_requests": 2}}}),
        json!({"type": "message_stop"}),
    ]));
    assert_eq!(reply.unwrap().web_searches, Some(2));

    // Count only on message_start, untouched by the delta, is kept.
    let (reply, _) = decoded(&stream(&[
        json!({"type": "message_start", "message": {"id": "msg_1", "usage": {
            "input_tokens": 3, "output_tokens": 1,
            "server_tool_use": {"web_search_requests": 3}}}}),
        text_block(0, "hi")[0].clone(),
        text_block(0, "hi")[1].clone(),
        stopped(0),
        finished("end_turn")[0].clone(),
        finished("end_turn")[1].clone(),
    ]));
    assert_eq!(reply.unwrap().web_searches, Some(3));

    // Zero and absent give None.
    let (reply, _) = decoded(&stream(&[
        started(),
        text_block(0, "hi")[0].clone(),
        text_block(0, "hi")[1].clone(),
        stopped(0),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 9,
                "server_tool_use": {"web_search_requests": 0}}}),
        json!({"type": "message_stop"}),
    ]));
    assert_eq!(reply.unwrap().web_searches, None);

    let (reply, _) = decoded(&stream(&[
        started(),
        text_block(0, "hi")[0].clone(),
        text_block(0, "hi")[1].clone(),
        stopped(0),
        finished("end_turn")[0].clone(),
        finished("end_turn")[1].clone(),
    ]));
    assert_eq!(reply.unwrap().web_searches, None);
}

fn search_call(index: u64, id: &str) -> Vec<Value> {
    vec![
        json!({"type": "content_block_start", "index": index, "content_block":
            {"type": "server_tool_use", "id": id, "name": "web_search", "input": {}}}),
        json!({"type": "content_block_delta", "index": index, "delta":
            {"type": "input_json_delta", "partial_json": "{\"query\":"}}),
        json!({"type": "content_block_delta", "index": index, "delta":
            {"type": "input_json_delta", "partial_json": "\"rust 1.90\"}"}}),
        stopped(index),
    ]
}

fn search_result(index: u64, tool_use_id: &str, content: Value) -> Vec<Value> {
    vec![
        json!({"type": "content_block_start", "index": index, "content_block":
            {"type": "web_search_tool_result", "tool_use_id": tool_use_id, "content": content}}),
        stopped(index),
    ]
}

fn two_results() -> Value {
    json!([
        {"type": "web_search_result", "url": "https://blog.rust-lang.org/",
         "title": "Rust Blog", "encrypted_content": "Eq", "page_age": null},
        {"type": "web_search_result", "url": "https://doc.rust-lang.org/",
         "title": "Docs", "encrypted_content": "Er", "page_age": "May 1, 2026"}
    ])
}

fn citation(url: &str) -> Value {
    json!({"type": "web_search_result_location", "url": url, "title": "T",
        "encrypted_index": "Eo", "cited_text": "c"})
}

fn hosted_stream(parts: Vec<Vec<Value>>) -> Vec<u8> {
    let mut events = vec![started()];
    events.extend(parts.into_iter().flatten());
    events.extend(finished("end_turn"));
    stream(&events)
}

#[test]
fn a_hosted_search_decodes_with_its_result_and_the_citing_text_around_it() {
    let mut events = search_call(0, "srvtoolu_01");
    events.extend(search_result(1, "srvtoolu_01", two_results()));
    events.push(json!({"type": "content_block_start", "index": 2,
        "content_block": {"type": "text", "text": ""}}));
    events.push(json!({"type": "content_block_delta", "index": 2,
        "delta": {"type": "text_delta", "text": "Rust 1.90 is out."}}));
    for url in ["https://blog.rust-lang.org/", "https://doc.rust-lang.org/"] {
        events.push(json!({"type": "content_block_delta", "index": 2,
            "delta": {"type": "citations_delta", "citation": citation(url)}}));
    }
    events.push(stopped(2));
    let (reply, deltas) = decoded(&hosted_stream(vec![events]));
    let reply = reply.unwrap();
    assert!(
        deltas
            .iter()
            .all(|d| !matches!(d, Delta::ToolCallArguments(_))),
        "a hosted call streams no arguments"
    );
    let [ReplyAction::Hosted(hosted), ReplyAction::Text(text)] = reply.actions.as_slice() else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(hosted.call.name, "web_search");
    assert_eq!(hosted.call.arguments, json!({"query": "rust 1.90"}));
    assert_eq!(
        hosted.call.provider_id,
        Some(ProviderCallId("srvtoolu_01".into()))
    );
    assert_eq!(
        hosted.call.provider_item,
        Some(json!({"type": "server_tool_use", "id": "srvtoolu_01",
            "name": "web_search", "input": {"query": "rust 1.90"}}))
    );
    assert_eq!(
        hosted.completed.status,
        contract::events::CallStatus::Completed
    );
    assert_eq!(
        hosted.completed.content,
        vec![contract::shapes::ContentPart::Text {
            text: "https://blog.rust-lang.org/\nhttps://doc.rust-lang.org/".into()
        }]
    );
    assert_eq!(
        hosted.completed.provider_item,
        Some(
            json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_01",
            "content": two_results()})
        )
    );
    assert_eq!(text.text, "Rust 1.90 is out.");
    assert_eq!(
        text.provider_item,
        Some(
            json!({"type": "text", "text": "Rust 1.90 is out.", "citations": [
            citation("https://blog.rust-lang.org/"), citation("https://doc.rust-lang.org/")]})
        )
    );
    assert_eq!(reply.text(), "Rust 1.90 is out.");
}

#[test]
fn a_hosted_search_that_failed_completes_failed_with_the_vendors_code() {
    let mut events = search_call(0, "srvtoolu_01");
    let error = json!({"type": "web_search_tool_result_error", "error_code": "max_uses_exceeded"});
    events.extend(search_result(1, "srvtoolu_01", error.clone()));
    let (reply, _) = decoded(&hosted_stream(vec![events]));
    let reply = reply.unwrap();
    let [ReplyAction::Hosted(hosted)] = reply.actions.as_slice() else {
        panic!("{:?}", reply.actions);
    };
    let done = &hosted.completed;
    assert_eq!(done.status, contract::events::CallStatus::Failed);
    let failure = done.error.as_ref().unwrap();
    assert_eq!(failure.code, ErrorCode::ToolError);
    assert_eq!(
        failure.message,
        "The provider's search failed: max_uses_exceeded."
    );
    assert_eq!(
        done.content,
        vec![contract::shapes::ContentPart::Text {
            text: failure.message.clone()
        }]
    );
    assert_eq!(
        done.provider_item,
        Some(
            json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_01",
            "content": error})
        )
    );
}

#[test]
fn a_hosted_call_with_no_result_and_a_result_with_no_call_are_left_out() {
    // No result by `message_stop`: no search ran.
    let (reply, _) = decoded(&hosted_stream(vec![search_call(0, "srvtoolu_01")]));
    assert!(reply.unwrap().actions.is_empty());
    // A result whose call is unknown.
    let (reply, _) = decoded(&hosted_stream(vec![search_result(
        0,
        "srvtoolu_99",
        two_results(),
    )]));
    assert!(reply.unwrap().actions.is_empty());
    // A result pairs with its own call by id, not by position.
    let mut events = search_call(0, "srvtoolu_01");
    events.extend(search_call(1, "srvtoolu_02"));
    events.extend(search_result(2, "srvtoolu_02", two_results()));
    let (reply, _) = decoded(&hosted_stream(vec![events]));
    let reply = reply.unwrap();
    let [ReplyAction::Hosted(hosted)] = reply.actions.as_slice() else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(
        hosted.call.provider_id,
        Some(ProviderCallId("srvtoolu_02".into()))
    );
}

/// A paused stream: `started`, `events`, then a `pause_turn` close.
fn paused(events: Vec<Value>) -> Vec<u8> {
    let mut all = vec![started()];
    all.extend(events);
    all.extend(finished("pause_turn"));
    stream(&all)
}

#[test]
fn a_paused_server_tool_use_decodes_to_paused_with_its_block() {
    let (reply, _) = decoded(&paused(search_call(0, "srvtoolu_01")));
    let reply = reply.unwrap();
    assert_eq!(
        reply.finish,
        Finish::Paused {
            content: vec![json!({"type": "server_tool_use", "id": "srvtoolu_01",
                "name": "web_search", "input": {"query": "rust 1.90"}})],
        }
    );
    assert!(reply.actions.is_empty());
}

#[test]
fn a_paused_reply_comes_back_block_for_block_as_sent() {
    let cite = citation("https://blog.rust-lang.org/");
    let text = "Rust 1.90 is out.";
    let thinking_block =
        json!({"type": "thinking", "thinking": "let me search", "signature": "sig1"});
    let call_block = json!({"type": "server_tool_use", "id": "srvtoolu_01",
        "name": "web_search", "caller": {"type": "direct"}, "input": {"query": "fiber"}});
    let result_block = json!({"type": "web_search_tool_result",
        "tool_use_id": "srvtoolu_01", "content": two_results()});
    let unknown_block = json!({"type": "input_something_new", "opaque": [1, 2]});
    let mut events = vec![
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": text}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "citations_delta", "citation": cite}}),
        stopped(0),
        json!({"type": "content_block_start", "index": 1, "content_block": thinking_block}),
        stopped(1),
        json!({"type": "content_block_start", "index": 2, "content_block":
            {"type": "server_tool_use", "id": "srvtoolu_01", "name": "web_search",
             "caller": {"type": "direct"}, "input": {}}}),
        json!({"type": "content_block_delta", "index": 2,
            "delta": {"type": "input_json_delta", "partial_json": "{\"query\":\"fiber\"}" }}),
        stopped(2),
    ];
    events.extend(search_result(3, "srvtoolu_01", two_results()));
    events.push(json!({"type": "content_block_start", "index": 4, "content_block": unknown_block}));
    events.push(stopped(4));
    let (reply, _) = decoded(&paused(events));
    let reply = reply.unwrap();
    assert_eq!(
        reply.finish,
        Finish::Paused {
            content: vec![
                json!({"type": "text", "text": text, "citations": [cite]}),
                thinking_block,
                call_block,
                result_block,
                unknown_block,
            ],
        }
    );
    assert!(
        reply
            .actions
            .iter()
            .any(|action| matches!(action, ReplyAction::Hosted(_))),
        "a pair inside one reply still decodes as a hosted action"
    );
}

#[test]
fn a_pause_with_no_blocks_is_completed() {
    let (reply, _) = decoded(&paused(Vec::new()));
    assert_eq!(reply.unwrap().finish, Finish::Completed);
    // An empty text block is no resendable block either.
    let (reply, _) = decoded(&paused(vec![
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        stopped(0),
    ]));
    assert_eq!(reply.unwrap().finish, Finish::Completed);
}

#[test]
fn a_pause_holding_a_client_tool_use_is_completed() {
    let events = vec![
        json!({"type": "content_block_start", "index": 0, "content_block":
            {"type": "tool_use", "id": "toolu_01", "name": "get_weather", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": "{\"city\":"}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": "\"Paris\"}" }}),
        stopped(0),
    ];
    let (reply, _) = decoded(&paused(events));
    let reply = reply.unwrap();
    assert_eq!(reply.finish, Finish::Completed);
    assert!(
        reply
            .actions
            .iter()
            .any(|action| matches!(action, ReplyAction::ToolCall(_)))
    );
}

#[test]
fn a_one_shot_pause_equals_its_streamed_form_and_keeps_a_null_citations() {
    // A streamed text whose start carries `"citations": null` and no
    // citations delta comes back with `"citations": null`, not `[]`.
    let streamed = vec![
        json!({"type": "content_block_start", "index": 0, "content_block":
            {"type": "text", "text": "", "citations": null}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "hi"}}),
        stopped(0),
    ];
    let (reply, _) = decoded(&paused(streamed));
    assert_eq!(
        reply.unwrap().finish,
        Finish::Paused {
            content: vec![json!({"type": "text", "text": "hi", "citations": null})],
        }
    );

    // One-shot blocks, carrying their whole value in the start event, come
    // back equal to the blocks sent, as their streamed forms do.
    let cite = citation("https://blog.rust-lang.org/");
    let text = json!({"type": "text", "text": "hi", "citations": [cite]});
    let call = json!({"type": "server_tool_use", "id": "srvtoolu_01",
        "name": "web_search", "input": {"query": "rust 1.90"}});
    let thinking = json!({"type": "thinking", "thinking": "hmm", "signature": "sig"});
    let one_shot = vec![
        json!({"type": "content_block_start", "index": 0, "content_block": text}),
        stopped(0),
        json!({"type": "content_block_start", "index": 1, "content_block": call}),
        stopped(1),
        json!({"type": "content_block_start", "index": 2, "content_block": thinking}),
        stopped(2),
    ];
    let mut streamed_same = vec![
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "hi"}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "citations_delta", "citation": cite}}),
        stopped(0),
    ];
    streamed_same.extend(search_call(1, "srvtoolu_01"));
    streamed_same.extend(vec![
        json!({"type": "content_block_start", "index": 2, "content_block":
            {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 2,
            "delta": {"type": "thinking_delta", "thinking": "hmm"}}),
        json!({"type": "content_block_delta", "index": 2,
            "delta": {"type": "signature_delta", "signature": "sig"}}),
        stopped(2),
    ]);
    let (one, _) = decoded(&paused(one_shot));
    let (two, _) = decoded(&paused(streamed_same));
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one.finish, two.finish);
    assert_eq!(
        one.finish,
        Finish::Paused {
            content: vec![text, call, thinking],
        }
    );
}

#[test]
fn a_result_with_no_call_is_a_hosted_result_on_the_call_path_and_nothing_on_decode() {
    let block = json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_99",
        "content": two_results()});
    let bytes = hosted_stream(vec![search_result(0, "srvtoolu_99", two_results())]);
    let (reply, _) = decoded(&bytes);
    assert!(reply.unwrap().actions.is_empty());
    let server = ProviderServer::start([Response::stream(bytes)]).unwrap();
    let (reply, _) = run(Box::new(
        Messages::new(endpoint(&server)).request(&request()),
    ));
    let reply = reply.unwrap();
    let [
        ReplyAction::HostedResult {
            provider_id,
            completed,
        },
    ] = reply.actions.as_slice()
    else {
        panic!("{:?}", reply.actions);
    };
    assert_eq!(provider_id, &ProviderCallId("srvtoolu_99".into()));
    assert_eq!(completed.provider_item, Some(block));
    assert_eq!(reply.finish, Finish::Completed);
}

#[test]
fn a_text_block_without_citations_keeps_no_provider_item() {
    let (reply, _) = decoded(&hosted_stream(vec![
        text_block(0, "plain").to_vec(),
        vec![stopped(0)],
    ]));
    let reply = reply.unwrap();
    assert!(matches!(
        reply.actions.as_slice(),
        [ReplyAction::Text(part)] if part.text == "plain" && part.provider_item.is_none()
    ));
}

fn hosted_tool() -> ToolDefinition {
    ToolDefinition {
        name: "web_search".into(),
        description: String::new(),
        input_schema: json!({}),
        deferred: false,
        hosted: Some("web_search_20250305".into()),
    }
}

#[test]
fn a_hosted_tool_is_sent_as_its_type_and_name_and_takes_no_strict_slot() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut request = request();
    request.tools = (0..20)
        .map(|i| ToolDefinition {
            name: format!("tool_{i:02}"),
            ..weather_tool()
        })
        .collect();
    request.tools.insert(0, hosted_tool());
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let tools = sent_body(&server, 0)["tools"].as_array().unwrap().clone();
    assert_eq!(tools.len(), 21);
    let search: Vec<&Value> = tools.iter().filter(|t| t["name"] == "web_search").collect();
    assert_eq!(
        search,
        [&json!({"name": "web_search", "type": "web_search_20250305"})]
    );
    let strict = tools.iter().filter(|t| t["strict"] == json!(true)).count();
    assert_eq!(strict, 20);
}

fn hosted_conversation(model: &str) -> Vec<Input> {
    let mut conversation = request().conversation.to_vec();
    conversation.extend([
        Input::Assistant {
            model: model.into(),
            text: String::new(),
            provider_item: Some(json!({"type": "server_tool_use", "id": "srvtoolu_01",
                "name": "web_search", "input": {"query": "rust 1.90"}})),
        },
        Input::Assistant {
            model: model.into(),
            text: String::new(),
            provider_item: Some(json!({"type": "web_search_tool_result",
                "tool_use_id": "srvtoolu_01", "content": []})),
        },
        Input::Assistant {
            model: model.into(),
            text: "Rust 1.90 is out.".into(),
            provider_item: Some(json!({"type": "text", "text": "Rust 1.90 is out.",
                "citations": [{"type": "web_search_result_location", "url": "u"}]})),
        },
        Input::User {
            text: "Thanks.".into(),
            images: Vec::new(),
        },
    ]);
    conversation
}

#[track_caller]
fn sent_messages(conversation: Vec<Input>) -> Value {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let request = ModelRequest {
        conversation: conversation.into(),
        ..request()
    };
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    sent_body(&server, 0)["messages"].clone()
}

#[test]
fn a_hosted_pair_goes_back_unchanged_to_the_model_that_produced_it() {
    let messages = sent_messages(hosted_conversation("anthropic/claude-sonnet-5-5"));
    assert_eq!(
        messages,
        json!([
            {"role": "user", "content": "What is the weather in Paris? Use the tool."},
            {"role": "assistant", "content": [
                {"type": "server_tool_use", "id": "srvtoolu_01", "name": "web_search",
                 "input": {"query": "rust 1.90"}},
                {"type": "web_search_tool_result", "tool_use_id": "srvtoolu_01", "content": []},
                {"type": "text", "text": "Rust 1.90 is out.",
                 "citations": [{"type": "web_search_result_location", "url": "u"}]}]},
            {"role": "user", "content": [
                {"type": "text", "text": "Thanks.", "cache_control": {"type": "ephemeral"}}]},
        ])
    );
}

#[test]
fn a_hosted_pair_is_left_out_for_another_model_and_its_citing_text_goes_as_plain_text() {
    let messages = sent_messages(hosted_conversation("openai/gpt-6-luna"));
    assert_eq!(
        messages,
        json!([
            {"role": "user", "content": "What is the weather in Paris? Use the tool."},
            {"role": "assistant", "content": "Rust 1.90 is out."},
            {"role": "user", "content": [
                {"type": "text", "text": "Thanks.", "cache_control": {"type": "ephemeral"}}]},
        ])
    );
}

#[test]
fn a_cache_marker_on_a_hosted_block_is_the_only_key_added() {
    let mut conversation = hosted_conversation("anthropic/claude-sonnet-5-5");
    conversation.truncate(3);
    // A trailing assistant message carries no last-block marker, so the
    // marker here is the previous request's end: the point is what a marker
    // adds to a hosted block, not which boundary put it there.
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let request = ModelRequest {
        conversation: conversation.into(),
        previous_end: Some(3),
        ..request()
    };
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    let messages = sent_body(&server, 0)["messages"].clone();
    assert_eq!(
        messages[1]["content"][1],
        json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_01", "content": [],
            "cache_control": {"type": "ephemeral"}})
    );
    assert_eq!(
        messages[1]["content"][0],
        json!({"type": "server_tool_use", "id": "srvtoolu_01", "name": "web_search",
            "input": {"query": "rust 1.90"}})
    );
}

#[test]
fn a_trailing_paused_block_is_sent_with_no_cache_marker() {
    let block = json!({"type": "server_tool_use", "id": "srvtoolu_01",
        "name": "web_search", "input": {"query": "rust 1.90"}});
    let mut conversation = request().conversation.to_vec();
    conversation.push(Input::Assistant {
        model: "anthropic/claude-sonnet-5-5".into(),
        text: String::new(),
        provider_item: Some(block.clone()),
    });
    assert_eq!(
        sent_messages(conversation),
        json!([
            {"role": "user", "content": "What is the weather in Paris? Use the tool."},
            {"role": "assistant", "content": [block]},
        ])
    );
}

#[test]
fn a_trailing_thinking_block_is_sent_with_no_cache_marker() {
    let block = json!({"type": "thinking", "thinking": "hmm", "signature": "sig"});
    let mut conversation = request().conversation.to_vec();
    conversation.push(Input::Reasoning {
        model: "anthropic/claude-sonnet-5-5".into(),
        text: "hmm".into(),
        provider_item: Some(block.clone()),
    });
    assert_eq!(
        sent_messages(conversation),
        json!([
            {"role": "user", "content": "What is the weather in Paris? Use the tool."},
            {"role": "assistant", "content": [block]},
        ])
    );
}

/// One live hosted search on `claude-sonnet-5-5`, recorded with the `record`
/// jig from the request Fiber builds for a model whose `web_search` is
/// `web_search_20250305`, compiled in (`docs/ci.md`, "Selection").
fn web_search_recording() -> Vec<u8> {
    probes::bytes_fixture!(file include_bytes!("../recordings/anthropic-web-search.sse"))
        .1
        .to_vec()
}

#[test]
fn the_recorded_hosted_search_runs_through_the_seam_and_replays_its_blocks() {
    let bytes = web_search_recording();
    let server = ProviderServer::start([Response::stream(bytes), completed_reply()]).unwrap();
    let provider: Box<dyn Provider> = Box::new(Messages::new(endpoint(&server)));
    let (reply, _) = run(provider.call(&request()));
    let reply = reply.unwrap();
    assert_eq!(reply.finish, Finish::Completed);
    assert_eq!(reply.web_searches, Some(1));

    let hosted: Vec<_> = reply
        .actions
        .iter()
        .filter_map(|action| match action {
            ReplyAction::Hosted(hosted) => Some(hosted),
            ReplyAction::Text(_)
            | ReplyAction::Reasoning(_)
            | ReplyAction::ToolCall(_)
            | ReplyAction::HostedResult { .. } => None,
        })
        .collect();
    let [hosted] = hosted.as_slice() else {
        panic!("expected one hosted call, got {:?}", reply.actions);
    };
    let call_item = hosted.call.provider_item.as_ref().unwrap();
    assert_eq!(hosted.call.name, "web_search");
    assert_eq!(call_item["type"], "server_tool_use");
    assert_eq!(
        hosted.call.provider_id.as_ref().unwrap().0,
        call_item["id"].as_str().unwrap()
    );
    assert!(hosted.call.arguments["query"].is_string());
    assert_eq!(call_item["input"], hosted.call.arguments);

    let result_item = hosted.completed.provider_item.as_ref().unwrap();
    assert_eq!(result_item["type"], "web_search_tool_result");
    assert_eq!(result_item["tool_use_id"], call_item["id"]);
    let urls: Vec<&str> = result_item["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| result["url"].as_str().unwrap())
        .collect();
    assert!(!urls.is_empty());
    assert_eq!(
        hosted.completed.status,
        contract::events::CallStatus::Completed
    );
    assert_eq!(
        hosted.completed.content,
        vec![contract::shapes::ContentPart::Text {
            text: urls.join("\n")
        }]
    );

    assert_eq!(hosted.completed.hosts_surfaced, urls);
    let cited: Vec<&Value> = reply
        .actions
        .iter()
        .filter_map(|action| match action {
            ReplyAction::Text(part) => part.provider_item.as_ref(),
            ReplyAction::Reasoning(_)
            | ReplyAction::ToolCall(_)
            | ReplyAction::Hosted(_)
            | ReplyAction::HostedResult { .. } => None,
        })
        .collect();
    assert!(!cited.is_empty(), "the answer cites the search");
    assert!(
        cited
            .iter()
            .all(|item| item["citations"][0]["encrypted_index"].is_string())
    );

    // The next request to the same model sends both raw blocks back
    // unchanged, in order, in the assistant message.
    let reference = "anthropic/claude-sonnet-5-5".to_owned();
    let mut next = request();
    let mut conversation = next.conversation.to_vec();
    conversation.extend([
        Input::Assistant {
            model: reference.clone(),
            text: String::new(),
            provider_item: Some(call_item.clone()),
        },
        Input::Assistant {
            model: reference,
            text: String::new(),
            provider_item: Some(result_item.clone()),
        },
        Input::User {
            text: "Thanks.".into(),
            images: Vec::new(),
        },
    ]);
    next.conversation = conversation.into();
    let (second, _) = run(provider.call(&next));
    second.unwrap();
    let sent = sent_body(&server, 1);
    let blocks = sent["messages"][1]["content"].as_array().unwrap();
    assert_eq!(blocks, &vec![call_item.clone(), result_item.clone()]);
}

#[test]
fn thinking_levels_map_to_adaptive_thinking_and_effort() {
    use contract::ThinkingLevel::{Low, Off, Xhigh};
    let server = ProviderServer::start([
        completed_reply(),
        completed_reply(),
        completed_reply(),
        completed_reply(),
    ])
    .unwrap();
    for level in [None, Some(Off), Some(Low), Some(Xhigh)] {
        let mut req = request();
        req.thinking = level;
        run(Box::new(Messages::new(endpoint(&server)).request(&req)))
            .0
            .unwrap();
    }
    let none = sent_body(&server, 0);
    assert_eq!(none.get("thinking"), None);
    assert_eq!(none.get("output_config"), None);
    let off = sent_body(&server, 1);
    assert_eq!(off["thinking"], json!({"type": "disabled"}));
    assert_eq!(off.get("output_config"), None);
    let low = sent_body(&server, 2);
    assert_eq!(low["thinking"], json!({"type": "adaptive"}));
    assert_eq!(low["output_config"], json!({"effort": "low"}));
    let xhigh = sent_body(&server, 3);
    assert_eq!(xhigh["thinking"], json!({"type": "adaptive"}));
    assert_eq!(xhigh["output_config"], json!({"effort": "xhigh"}));
}

/// A conversation whose one user message carries `images`.
fn user_conversation(text: &str, images: Vec<contract::provider::ImageRef>) -> Vec<Input> {
    vec![Input::User {
        text: text.into(),
        images,
    }]
}

#[test]
fn a_users_image_is_sent_as_image_blocks_after_the_text() {
    let request = ModelRequest {
        conversation: (user_conversation("look", vec![png_ref("artifacts/i_1.png")])).into(),
        media: harness::media(&[("artifacts/i_1.png", b"abcd")]),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([{"role": "user", "content": [
            {"type": "text", "text": "look"},
            {"type": "image", "source": {
                "type": "base64", "media_type": "image/png", "data": "YWJjZA=="},
             "cache_control": {"type": "ephemeral"}},
        ]}])
    );
}

#[test]
fn the_previous_end_marker_lands_on_a_multi_block_users_last_block() {
    let request = ModelRequest {
        conversation: (vec![
            Input::User {
                text: "look".into(),
                images: vec![png_ref("artifacts/i_1.png")],
            },
            Input::User {
                text: "again".into(),
                images: Vec::new(),
            },
        ])
        .into(),
        previous_end: Some(1),
        sent_tools: None,
        media: harness::media(&[("artifacts/i_1.png", b"abcd")]),
        ..request()
    };
    let server = ProviderServer::start([completed_reply()]).unwrap();
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    // Both inputs share one user message; the marker for the boundary after
    // the first input lands on its last block, the image, and the last
    // block overall carries the other marker.
    assert_eq!(
        sent_body(&server, 0)["messages"],
        json!([{"role": "user", "content": [
            {"type": "text", "text": "look"},
            {"type": "image", "source": {
                "type": "base64", "media_type": "image/png", "data": "YWJjZA=="},
             "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": "again", "cache_control": {"type": "ephemeral"}},
        ]}])
    );
}

fn budget_endpoint(server: &ProviderServer) -> Endpoint {
    Endpoint {
        compat: provider::Compat {
            thinking_budget: true,
            ..provider::Compat::default()
        },
        max_output_tokens: Some(64_000),
        ..endpoint(server)
    }
}

#[test]
fn a_budget_model_sends_each_level_as_pis_token_budget() {
    use contract::ThinkingLevel::{High, Low, Max, Medium, Minimal, Off, Xhigh};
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
    let levels = [
        None,
        Some(Off),
        Some(Minimal),
        Some(Low),
        Some(Medium),
        Some(High),
        Some(Xhigh),
        Some(Max),
    ];
    for level in levels {
        let mut req = request();
        req.thinking = level;
        run(Box::new(
            Messages::new(budget_endpoint(&server)).request(&req),
        ))
        .0
        .unwrap();
    }
    for n in [0, 1] {
        let body = sent_body(&server, n);
        assert_eq!(body.get("thinking"), None, "{n}");
        assert_eq!(body.get("output_config"), None, "{n}");
    }
    for (n, budget) in [
        (2, 1024),
        (3, 2048),
        (4, 8192),
        (5, 16384),
        (6, 16384),
        (7, 16384),
    ] {
        let body = sent_body(&server, n);
        assert_eq!(
            body["thinking"],
            json!({"type": "enabled", "budget_tokens": budget}),
            "{n}"
        );
        assert_eq!(body.get("output_config"), None, "{n}");
        assert_eq!(body["max_tokens"], json!(64_000), "{n}");
    }
}

#[test]
fn a_budget_stays_at_least_1024_below_max_tokens() {
    use contract::ThinkingLevel::{High, Minimal};
    let cases: Vec<(u64, Option<u64>)> = vec![
        (1023, None),
        (1024, None),
        (1025, Some(1024)),
        (2047, Some(1024)),
        (2048, Some(1024)),
        (2049, Some(1025)),
        (17407, Some(16383)),
        (17408, Some(16384)),
        (17409, Some(16384)),
    ];
    let server =
        ProviderServer::start(cases.iter().map(|_| completed_reply()).collect::<Vec<_>>()).unwrap();
    for (m, _) in &cases {
        let mut req = request();
        req.thinking = Some(High);
        req.max_output_tokens = Some(*m);
        run(Box::new(
            Messages::new(budget_endpoint(&server)).request(&req),
        ))
        .0
        .unwrap();
    }
    for (n, (m, want)) in cases.iter().enumerate() {
        let body = sent_body(&server, n);
        assert_eq!(body["max_tokens"], json!(*m), "{m}");
        match want {
            None => assert_eq!(body.get("thinking"), None, "{m}"),
            Some(budget) => {
                assert_eq!(
                    body["thinking"],
                    json!({"type": "enabled", "budget_tokens": budget}),
                    "{m}"
                );
                assert!(budget < m, "budget_tokens {budget} < max_tokens {m}");
            }
        }
    }
    let minimal = ProviderServer::start([completed_reply(), completed_reply()]).unwrap();
    for m in [2048, 2049] {
        let mut req = request();
        req.thinking = Some(Minimal);
        req.max_output_tokens = Some(m);
        run(Box::new(
            Messages::new(budget_endpoint(&minimal)).request(&req),
        ))
        .0
        .unwrap();
    }
    for (n, m) in [2048, 2049].iter().enumerate() {
        let body = sent_body(&minimal, n);
        assert_eq!(
            body["thinking"],
            json!({"type": "enabled", "budget_tokens": 1024}),
            "{m}"
        );
    }
}

#[test]
fn a_budget_is_measured_against_extra_body_max_tokens() {
    use contract::ThinkingLevel::High;
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut end = budget_endpoint(&server);
    end.extra_body = json!({"max_tokens": 4096}).as_object().unwrap().clone();
    let mut req = request();
    req.thinking = Some(High);
    run(Box::new(Messages::new(end).request(&req))).0.unwrap();
    let body = sent_body(&server, 0);
    assert_eq!(body["max_tokens"], json!(4096));
    assert_eq!(
        body["thinking"],
        json!({"type": "enabled", "budget_tokens": 3072})
    );
}

#[test]
fn extra_body_thinking_replaces_the_budget() {
    use contract::ThinkingLevel::High;
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut end = budget_endpoint(&server);
    end.extra_body = json!({"thinking": {"type": "disabled"}})
        .as_object()
        .unwrap()
        .clone();
    let mut req = request();
    req.thinking = Some(High);
    run(Box::new(Messages::new(end).request(&req))).0.unwrap();
    assert_eq!(
        sent_body(&server, 0)["thinking"],
        json!({"type": "disabled"})
    );
}

#[test]
fn a_budget_model_with_no_max_tokens_sends_the_full_budget() {
    use contract::ThinkingLevel::Medium;
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let end = Endpoint {
        compat: provider::Compat {
            thinking_budget: true,
            ..provider::Compat::default()
        },
        ..endpoint(&server)
    };
    let mut req = request();
    req.thinking = Some(Medium);
    run(Box::new(Messages::new(end).request(&req))).0.unwrap();
    let body = sent_body(&server, 0);
    assert_eq!(
        body["thinking"],
        json!({"type": "enabled", "budget_tokens": 8192})
    );
    assert_eq!(body.get("max_tokens"), None);
    assert_eq!(body.get("output_config"), None);
}

#[test]
fn a_malformed_extra_body_cap_is_kept_and_not_measured() {
    use contract::ThinkingLevel::Medium;
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut end = Endpoint {
        compat: provider::Compat {
            thinking_budget: true,
            ..provider::Compat::default()
        },
        ..endpoint(&server)
    };
    end.extra_body = json!({"max_tokens": 1.0}).as_object().unwrap().clone();
    let mut req = request();
    req.thinking = Some(Medium);
    run(Box::new(Messages::new(end).request(&req))).0.unwrap();
    let body = sent_body(&server, 0);
    assert_eq!(body["max_tokens"], json!(1.0));
    assert_eq!(
        body["thinking"],
        json!({"type": "enabled", "budget_tokens": 8192})
    );
}

#[test]
fn a_malformed_extra_body_cap_on_an_adaptive_model_is_todays_bytes() {
    use contract::ThinkingLevel::Medium;
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let mut end = endpoint(&server);
    end.extra_body = json!({"max_tokens": 1.0}).as_object().unwrap().clone();
    let mut req = request();
    req.thinking = Some(Medium);
    run(Box::new(Messages::new(end).request(&req))).0.unwrap();
    let body = sent_body(&server, 0);
    assert_eq!(body["max_tokens"], json!(1.0));
    assert_eq!(body["thinking"], json!({"type": "adaptive"}));
    assert_eq!(body["output_config"], json!({"effort": "medium"}));
}

#[test]
fn only_a_token_budget_level_does_not_warm() {
    use contract::ThinkingLevel::{Low, Off};
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let budget = Messages::new(budget_endpoint(&server));
    let adaptive = Messages::new(endpoint(&server));
    let at = |level| {
        let mut req = request();
        req.thinking = level;
        req
    };
    assert!(!budget.warms(&at(Some(Low))));
    assert!(budget.warms(&at(Some(Off))));
    assert!(budget.warms(&at(None)));
    assert!(adaptive.warms(&at(Some(Low))));
}

#[test]
fn a_bearer_model_sends_authorization_bearer_and_no_api_key() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let end = Endpoint {
        compat: provider::Compat {
            bearer: true,
            ..provider::Compat::default()
        },
        ..endpoint(&server)
    };
    run(Box::new(Messages::new(end).request(&request())))
        .0
        .unwrap();
    let sent = &server.requests()[0];
    assert_eq!(
        sent.header("authorization"),
        Some(fingerprint("Bearer sk-secret").as_str())
    );
    assert_eq!(sent.header("x-api-key"), None);
}

#[test]
fn a_default_model_sends_x_api_key_and_no_authorization() {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    run(Box::new(
        Messages::new(endpoint(&server)).request(&request()),
    ))
    .0
    .unwrap();
    let sent = &server.requests()[0];
    assert_ne!(sent.header("x-api-key"), None);
    assert_eq!(sent.header("authorization"), None);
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
    run(Box::new(Messages::new(endpoint(&server)).request(&request)))
        .0
        .unwrap();
    assert_eq!(sent_body(&server, 0)["tools"][0]["strict"], true);
}

/// The malformed text #3017 replays safely: it parses as neither an object
/// nor an array, so the decoder keeps the raw text for the loop to quote.
const MALFORMED_ARGUMENTS: &str = "{\"command\":\"ls\"]}";

/// The replayed `tool_use` block and its paired `tool_result` for one call
/// with `arguments` beside a completed result.
fn replayed_blocks(arguments: Value, provider_id: Option<ProviderCallId>) -> (Value, Value) {
    let server = ProviderServer::start([completed_reply()]).unwrap();
    let ep = endpoint(&server);
    let model = ep.reference();
    let action = ActionId("a_1".into());
    let request = ModelRequest {
        conversation: vec![
            Input::ToolCall {
                action_id: action.clone(),
                model: model.clone(),
                call: ToolCallRequested {
                    name: "get_weather".into(),
                    arguments,
                    provider_id,
                    repair: None,
                    ran_by: None,
                    provider_item: None,
                },
            },
            Input::ToolResult {
                pdfs: Vec::new(),
                action_id: action,
                text: "18 C, clear".into(),
                is_error: false,
                images: Vec::new(),
            },
        ]
        .into(),
        ..request()
    };
    run(Box::new(Messages::new(ep).request(&request)))
        .0
        .unwrap();
    let body = sent_body(&server, 0);
    let mut blocks = Vec::new();
    for message in body["messages"].as_array().unwrap() {
        match &message["content"] {
            Value::Array(content) => blocks.extend(content.clone()),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Object(_) => panic!("no block array in {body}"),
        }
    }
    let tool_use = blocks
        .iter()
        .find(|block| block["type"] == "tool_use")
        .unwrap_or_else(|| panic!("no tool_use in {body}"))
        .clone();
    let tool_result = blocks
        .iter()
        .find(|block| block["type"] == "tool_result")
        .unwrap_or_else(|| panic!("no tool_result in {body}"))
        .clone();
    (tool_use, tool_result)
}

#[test]
fn non_object_tool_arguments_replay_as_an_empty_object() {
    // Every non-object class replays as exactly the empty object, while
    // objects keep their members.
    for (label, arguments) in [
        (
            "malformed string",
            Value::String(MALFORMED_ARGUMENTS.into()),
        ),
        ("empty array", json!([])),
        ("nonempty array", json!([1, 2])),
        ("null", Value::Null),
        ("boolean", json!(true)),
        ("number", json!(3)),
    ] {
        let (tool_use, tool_result) = replayed_blocks(arguments, None);
        assert_eq!(tool_use["input"], json!({}), "{label}");
        assert_eq!(tool_result["tool_use_id"], tool_use["id"], "{label}");
    }
    for (label, arguments) in [
        ("empty object", json!({})),
        ("nonempty object", json!({"city": "Paris"})),
    ] {
        let (tool_use, _) = replayed_blocks(arguments.clone(), None);
        assert_eq!(tool_use["input"], arguments, "{label}");
    }
}

#[test]
fn a_non_object_call_replays_under_its_provider_id_with_its_paired_result() {
    let (tool_use, tool_result) = replayed_blocks(
        Value::String(MALFORMED_ARGUMENTS.into()),
        Some(ProviderCallId("toolu_1".into())),
    );
    assert_eq!(tool_use["id"], "toolu_1");
    assert_eq!(tool_use["input"], json!({}));
    assert_eq!(tool_result["tool_use_id"], "toolu_1");
}

/// What `Messages` reports for a model that declares `declared`, at `thinking`.
fn support(
    declared: Option<ToolChoiceSupport>,
    thinking: Option<contract::ThinkingLevel>,
) -> ToolChoiceSupport {
    harness::reported_support(Messages::new, endpoint, declared, thinking)
}

#[test]
fn tool_choice_support_drops_forced_to_none_only_while_thinking_is_on() {
    use contract::ThinkingLevel::{Max, Minimal, Off};
    let forced = Some(ToolChoiceSupport::Forced);
    // `Off` is no thinking: the forced choice stands.
    for level in [None, Some(Off)] {
        assert_eq!(
            support(forced, level),
            ToolChoiceSupport::Forced,
            "{level:?}"
        );
    }
    for level in [Some(Minimal), Some(Max)] {
        assert_eq!(
            support(forced, level),
            ToolChoiceSupport::AutoOrNone,
            "{level:?}"
        );
    }
}

#[test]
fn tool_choice_support_keeps_the_other_declarations_at_every_thinking_level() {
    for level in [
        None,
        Some(contract::ThinkingLevel::Off),
        Some(contract::ThinkingLevel::Minimal),
        Some(contract::ThinkingLevel::Max),
    ] {
        assert_eq!(
            support(Some(ToolChoiceSupport::AutoOrNone), level),
            ToolChoiceSupport::AutoOrNone,
            "none at {level:?}"
        );
        assert_eq!(
            support(None, level),
            ToolChoiceSupport::AutoOnly,
            "undeclared at {level:?}"
        );
        assert_eq!(
            support(Some(ToolChoiceSupport::Ignored), level),
            ToolChoiceSupport::Ignored,
            "ignored at {level:?}"
        );
        assert_eq!(
            support(Some(ToolChoiceSupport::AutoOnly), level),
            ToolChoiceSupport::AutoOnly,
            "auto at {level:?}"
        );
    }
}
