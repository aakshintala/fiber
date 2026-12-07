use std::io::{self, Cursor, Write};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use support::cancel::{Cancel, Token};

use super::{ActiveCalls, MAX_LINE, ServeError, Server, State, id_key, lock, serve_io};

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
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let writer = Capture(Arc::clone(&bytes));
    serve_io(
        Vec::new(),
        "test-version",
        Cursor::new(input.as_bytes()),
        writer,
    )
    .unwrap();
    let output = String::from_utf8(lock(&bytes).clone()).unwrap();
    output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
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
    let error = serve_io(Vec::new(), "test", Cursor::new(input), writer).unwrap_err();
    assert!(matches!(error, ServeError::RequestTooLong));
    assert!(lock(&bytes).is_empty(), "oversized input has no response");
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
