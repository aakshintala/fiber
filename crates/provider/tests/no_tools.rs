//! A request that declares no tool, on every protocol: no tool field at all,
//! and past calls and results sent as text (`docs/tools.md`, "Which tools
//! the model sees").

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

#[path = "support/harness.rs"]
mod harness;

use contract::ActionId;
use contract::events::ToolCallRequested;
use contract::provider::{ImageRef, Input, ModelCall, ModelRequest, Provider, ToolDefinition};
use fakes::{ProviderServer, Response};
use provider::Endpoint;
use serde_json::{Value, json};

use harness::{media, run, sent_body};

/// One protocol's call, and the wire key that carries its conversation.
struct Protocol {
    name: &'static str,
    provider: &'static str,
    call: fn(&Endpoint, &ModelRequest) -> Box<dyn ModelCall>,
    conversation: &'static str,
}

fn protocols() -> [Protocol; 5] {
    [
        Protocol {
            name: "anthropic-messages",
            provider: "anthropic",
            call: |e, r| {
                Box::new(provider::anthropic_messages::Messages::new(e.clone()).request(r))
            },
            conversation: "messages",
        },
        Protocol {
            name: "openai-responses",
            provider: "opencode",
            call: |e, r| Box::new(provider::openai_responses::Responses::new(e.clone()).request(r)),
            conversation: "input",
        },
        Protocol {
            name: "openai-completions",
            provider: "openrouter",
            call: |e, r| {
                Box::new(provider::openai_completions::Completions::new(e.clone()).request(r))
            },
            conversation: "messages",
        },
        Protocol {
            name: "google-generative-ai",
            provider: "gemini",
            call: |e, r| {
                Box::new(provider::google_generative_ai::Gemini::new(e.clone()).request(r))
            },
            conversation: "contents",
        },
        Protocol {
            name: "bedrock-converse",
            provider: "bedrock",
            call: |e, r| provider::bedrock_converse::Converse::new(e.clone()).call(r),
            conversation: "messages",
        },
    ]
}

/// The body `request` sends. The reply is empty, so the call itself fails.
fn sent(protocol: &Protocol, request: &ModelRequest) -> Value {
    let server = ProviderServer::start([Response::stream(Vec::new())]).unwrap();
    let endpoint = harness::endpoint(protocol.provider, &server);
    let (reply, _) = run((protocol.call)(&endpoint, request));
    assert!(reply.is_err(), "an empty stream fails: {reply:?}");
    sent_body(&server, 0)
}

fn call(id: &str, name: &str) -> Input {
    Input::ToolCall {
        action_id: ActionId(id.into()),
        call: ToolCallRequested {
            name: name.into(),
            arguments: json!({"path": "a.txt"}),
            provider_id: None,
            provider_item: None,
            ran_by: None,
            repair: None,
        },
        model: "other/model".into(),
    }
}

fn result(id: &str, text: &str, is_error: bool) -> Input {
    Input::ToolResult {
        action_id: ActionId(id.into()),
        text: text.into(),
        is_error,
        images: Vec::new(),
        pdfs: Vec::new(),
    }
}

fn user(text: &str) -> Input {
    Input::User {
        text: text.into(),
        images: Vec::new(),
    }
}

/// A conversation that used tools, one call failing, one answered with an
/// image, and one a tool search.
fn history() -> ModelRequest {
    let mut request = harness::request();
    request.conversation = vec![
        user("go"),
        Input::Assistant {
            model: "other/model".into(),
            text: "Reading.".into(),
            provider_item: None,
        },
        call("a_1", "read"),
        call("a_2", "shell"),
        Input::ToolResult {
            action_id: ActionId("a_1".into()),
            text: "contents".into(),
            is_error: false,
            images: vec![ImageRef {
                path: "artifacts/a.png".into(),
                mime_type: "image/png".into(),
                width: 1,
                height: 1,
            }],
            pdfs: Vec::new(),
        },
        result("a_2", "boom", true),
        call("a_3", "tool_search"),
        Input::ToolSearchResult {
            action_id: ActionId("a_3".into()),
            loaded: vec!["web_fetch".into()],
        },
        user("and now?"),
    ]
    .into();
    request.media = media(&[("artifacts/a.png", b"png bytes")]);
    request
}

/// Every key in `body`, at any depth.
fn keys(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                out.push(key.clone());
                keys(value, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| keys(item, out)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

#[test]
fn a_request_with_no_tools_has_no_tool_field_or_block_and_tells_the_history_as_text() {
    for protocol in &protocols() {
        let body = sent(protocol, &history());
        let name = protocol.name;
        let mut found = Vec::new();
        keys(&body, &mut found);
        for forbidden in [
            "tools",
            "tool_choice",
            "toolConfig",
            "toolChoice",
            "tool_calls",
            "tool_call_id",
            "call_id",
            "tool_use_id",
            "toolUse",
            "toolResult",
            "functionCall",
            "functionResponse",
        ] {
            assert!(
                !found.iter().any(|key| key == forbidden),
                "{name} sent {forbidden}: {body}"
            );
        }
        assert!(
            !body.to_string().contains("\"tool_use\"")
                && !body.to_string().contains("\"function_call"),
            "{name}: {body}"
        );
        let conversation = body[protocol.conversation].to_string();
        for expected in [
            r#"other/model called the tool read with arguments {\"path\":\"a.txt\"}"#,
            "other/model called the tool shell",
            r"The tool read returned:\ncontents",
            r"The tool shell failed:\nboom",
            r"The tool tool_search returned:\n",
            "web_fetch",
            "and now?",
        ] {
            assert!(
                conversation.contains(expected),
                "{name} lacks {expected:?}: {conversation}"
            );
        }
        // The result's image still reaches the model.
        assert!(
            conversation.contains("cG5nIGJ5dGVz"),
            "{name}: {conversation}"
        );
    }
}

#[test]
fn a_rewound_builds_empty_sent_list_is_a_request_with_no_tools() {
    for protocol in &protocols() {
        let mut request = history();
        request.tools = vec![ToolDefinition {
            name: "read".into(),
            description: "Reads.".into(),
            input_schema: json!({"type": "object", "properties": {}}),
            deferred: false,
            hosted: None,
        }];
        request.sent_tools = Some(Vec::new());
        let body = sent(protocol, &request);
        let text = body.to_string();
        assert!(
            body.get("tools").is_none() && body.get("toolConfig").is_none(),
            "{}: {text}",
            protocol.name
        );
        assert!(
            text.contains("called the tool read"),
            "{}: {text}",
            protocol.name
        );
    }
}

#[test]
fn a_request_with_a_tool_keeps_the_history_in_its_own_form() {
    for protocol in &protocols() {
        let mut request = history();
        request.tools = vec![ToolDefinition {
            name: "read".into(),
            description: "Reads.".into(),
            input_schema: json!({"type": "object", "properties": {}}),
            deferred: false,
            hosted: None,
        }];
        let text = sent(protocol, &request).to_string();
        // Gemini sends another model's calls as text whatever is declared.
        if protocol.name != "google-generative-ai" {
            assert!(
                !text.contains("called the tool"),
                "{}: {text}",
                protocol.name
            );
        }
    }
}
