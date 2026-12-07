use std::io::{self, Cursor, Write};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use contract::ErrorCode;
use contract::provider::ToolDefinition;
use contract::shapes::{ContentPart, DeclaredEffects};
use contract::tool::{Effects, EffectsError, Output, Tool};
use fakes::Deadline;
use serde_json::{Map, Value, json};
use support::cancel::{Cancel, Token};
use support::clock::Wake;

use super::{ActiveCalls, MAX_LINE, ServeError, Server, State, id_key, lock, serve};

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        lock(&self.0).write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn run(input: &str) -> Vec<Value> {
    run_with_tools(input, Vec::new())
}

fn run_with_tools(input: &str, tools: Vec<Box<dyn Tool>>) -> Vec<Value> {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let writer = Capture(Arc::clone(&bytes));
    serve(tools, "test-version", Cursor::new(input.as_bytes()), writer).unwrap();
    let output = String::from_utf8(lock(&bytes).clone()).unwrap();
    output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[derive(Clone, Copy)]
enum Behavior {
    Echo,
    WaitForCancel,
    Panic,
}

struct TestTool {
    name: &'static str,
    behavior: Behavior,
}

impl Tool for TestTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_owned(),
            description: "test tool".to_owned(),
            input_schema: json!({"type": "object"}),
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _arguments: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            declared: DeclaredEffects {
                effects: Vec::new(),
                reversible: true,
                paths: None,
                confined: false,
            },
            subject: None,
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: Some(Vec::new()),
        })
    }

    fn run(
        &self,
        arguments: &Map<String, Value>,
        cancel: &dyn Cancel,
        _emit: &dyn contract::emit::Emit,
    ) -> Output {
        let text = match self.behavior {
            Behavior::Echo => arguments
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("echo")
                .to_owned(),
            Behavior::WaitForCancel => {
                let (wake, woke) = mpsc::channel();
                let wake: Arc<dyn Wake> = Arc::new(ChannelWake(wake));
                cancel.subscribe(Arc::downgrade(&wake));
                if !cancel.is_cancelled() {
                    let _received = Deadline::after(fakes::MUST_SUCCEED_WITHIN).recv(&woke);
                }
                if cancel.is_cancelled() {
                    "cancelled".to_owned()
                } else {
                    "not cancelled".to_owned()
                }
            }
            Behavior::Panic => panic!("test tool panicked"),
        };
        Output {
            content: vec![ContentPart::Text { text }],
            ..Output::default()
        }
    }
}

struct ChannelWake(Sender<()>);

impl Wake for ChannelWake {
    fn wake(&self) {
        let _sent = self.0.send(());
    }
}

#[test]
fn serve_errors_have_a_stable_code_for_every_case() {
    let io_error = || io::Error::other("test error");
    let cases = [
        (ServeError::Read(io_error()), ErrorCode::IoFailed),
        (ServeError::Write(io_error()), ErrorCode::IoFailed),
        (ServeError::RequestTooLong, ErrorCode::TooLarge),
        (
            ServeError::WorkerWrite("test error".to_owned()),
            ErrorCode::IoFailed,
        ),
        (ServeError::WorkerSpawn(io_error()), ErrorCode::IoFailed),
    ];
    for (error, expected) in cases {
        assert_eq!(error.code(), expected, "{error:?}");
    }
}

#[test]
fn initialize_ping_notification_tool_list_and_unknown_method_use_mcp_responses() {
    let responses = run(&format!(
        "{}\n{}\n{}\n{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": "init",
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"}
            }
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": "ping", "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "unknown"}),
    ));
    assert_eq!(responses.len(), 4, "notifications do not get responses");
    assert_eq!(responses[0]["id"], "init");
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(
        responses[0]["result"]["serverInfo"]["version"],
        "test-version"
    );
    assert_eq!(responses[1]["id"], "ping");
    assert_eq!(responses[1]["result"], json!({}));
    assert_eq!(responses[2]["result"]["tools"], json!([]));
    assert_eq!(responses[3]["error"]["code"], -32601);
}

#[test]
fn tools_call_runs_the_named_tool_and_reports_unknown_names() {
    let requests = format!(
        "{}\n{}\n{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": "init",
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18"}
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({
            "jsonrpc": "2.0",
            "id": "echo",
            "method": "tools/call",
            "params": {"name": "echo", "arguments": {"text": "hello"}}
        }),
        json!({
            "jsonrpc": "2.0",
            "id": "missing",
            "method": "tools/call",
            "params": {"name": "missing", "arguments": {}}
        }),
    );
    let responses = run_with_tools(
        &requests,
        vec![Box::new(TestTool {
            name: "echo",
            behavior: Behavior::Echo,
        })],
    );
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["id"], "init");
    let echo = responses
        .iter()
        .find(|response| response["id"] == "echo")
        .unwrap();
    assert_eq!(echo["result"]["isError"], false);
    assert_eq!(echo["result"]["content"][0]["text"], "hello");
    let missing = responses
        .iter()
        .find(|response| response["id"] == "missing")
        .unwrap();
    assert_eq!(missing["result"]["isError"], true);
    assert_eq!(
        missing["result"]["content"][0]["text"],
        "Unknown tool: missing"
    );
}

#[test]
fn invalid_params_use_the_json_rpc_invalid_params_code() {
    let responses = run(&format!(
        "{}\n{}\n{}\n{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": []}),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18"}
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": []}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": []}),
    ));
    assert_eq!(responses.len(), 4);
    assert_eq!(responses[0]["error"]["code"], -32602);
    assert_eq!(responses[2]["error"]["code"], -32602);
    assert_eq!(responses[3]["error"]["code"], -32602);
}

#[test]
fn notification_methods_with_request_ids_are_invalid_requests() {
    let responses = run(&format!(
        "{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": 1, "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "notifications/cancelled"}),
    ));
    assert_eq!(responses.len(), 2);
    assert!(
        responses
            .iter()
            .all(|response| response["error"]["code"] == -32600)
    );
}

#[test]
fn malformed_json_and_uninitialized_tool_requests_return_json_rpc_errors() {
    let responses = run(&format!(
        "not json\n{}\n[]\n",
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list", "params": {}})
    ));
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["error"]["code"], -32700);
    assert_eq!(responses[0]["id"], Value::Null);
    assert_eq!(responses[1]["error"]["code"], -32002);
    assert_eq!(responses[2]["error"]["code"], -32600);
}

#[test]
fn a_request_line_at_the_input_limit_is_accepted() {
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();
    let input = format!("{request}{}\n", " ".repeat(MAX_LINE - request.len()));
    let responses = run(&input);
    assert_eq!(responses[0]["result"], json!({}));
}

#[test]
fn an_oversized_request_line_is_rejected_before_parsing() {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let writer = Capture(Arc::clone(&bytes));
    let input = vec![b'x'; MAX_LINE + 1];
    let error = serve(Vec::new(), "test", Cursor::new(input), writer).unwrap_err();
    assert!(matches!(error, ServeError::RequestTooLong));
    assert!(lock(&bytes).is_empty(), "oversized input has no response");
}

#[test]
fn stdin_eof_cancels_and_joins_an_in_flight_tool() {
    let requests = format!(
        "{}\n{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": "init",
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18"}
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({
            "jsonrpc": "2.0",
            "id": "waiting",
            "method": "tools/call",
            "params": {"name": "wait", "arguments": {}}
        }),
    );
    let responses = run_with_tools(
        &requests,
        vec![Box::new(TestTool {
            name: "wait",
            behavior: Behavior::WaitForCancel,
        })],
    );
    assert_eq!(responses[1]["id"], "waiting");
    assert_eq!(responses[1]["result"]["content"][0]["text"], "cancelled");
}

#[test]
fn a_panicking_tool_returns_a_tool_error_and_server_serves_subsequent_calls() {
    let requests = format!(
        "{}\n{}\n{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": "init",
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18"}
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({
            "jsonrpc": "2.0",
            "id": "panic",
            "method": "tools/call",
            "params": {"name": "panic", "arguments": {}}
        }),
        json!({
            "jsonrpc": "2.0",
            "id": "after-panic",
            "method": "tools/call",
            "params": {"name": "echo", "arguments": {"text": "still serving"}}
        }),
    );
    let responses = run_with_tools(
        &requests,
        vec![
            Box::new(TestTool {
                name: "panic",
                behavior: Behavior::Panic,
            }),
            Box::new(TestTool {
                name: "echo",
                behavior: Behavior::Echo,
            }),
        ],
    );

    assert_eq!(responses.len(), 3);
    let panic = responses
        .iter()
        .find(|response| response["id"] == "panic")
        .unwrap();
    assert_eq!(panic["result"]["isError"], true);
    assert_eq!(panic["result"]["content"][0]["text"], "MCP tool panicked");

    let subsequent = responses
        .iter()
        .find(|response| response["id"] == "after-panic")
        .unwrap();
    assert_eq!(subsequent["result"]["isError"], false);
    assert_eq!(subsequent["result"]["content"][0]["text"], "still serving");
}

#[test]
fn request_ids_have_distinct_cancellation_keys() {
    assert_ne!(id_key(&json!("call-1")), id_key(&json!("call-2")));
    assert_ne!(id_key(&json!("1")), id_key(&json!(1)));
}

#[test]
fn cancelled_notification_finds_the_in_flight_request_id() {
    let active: ActiveCalls = Arc::new(Mutex::new(Default::default()));
    let token = Token::new();
    lock(&active).insert(id_key(&json!("call-1")).unwrap(), token.clone());
    let mut server = Server {
        tools: Vec::new(),
        version: "test".to_owned(),
        state: State::Ready,
    };
    server.notification(
        "notifications/cancelled",
        &json!({"requestId": "call-1"}),
        &active,
    );
    assert!(token.is_cancelled());
}
