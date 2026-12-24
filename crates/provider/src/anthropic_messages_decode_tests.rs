use std::io::Cursor;

use serde_json::{Value, json};

use super::decode;
use crate::Error;

fn assert_schema_enforcement_failure(events: &[Value]) {
    let stream: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    let error = match decode(Cursor::new(stream), &mut |_| {}) {
        Err(error) => error,
        Ok(_) => panic!("schema enforcement failure returned a reply"),
    };
    let Error::ReplyFailed { code, message } = error else {
        panic!("expected a reply failure, got {error:?}");
    };
    assert_eq!(code.as_deref(), Some("schema_enforcement_failed"));
    assert!(message.contains("schema_enforcement_failed"), "{message}");
}

fn failed_end() -> [Value; 2] {
    [
        json!({"type": "message_delta", "delta": {"stop_reason": "schema_enforcement_failed"}}),
        json!({"type": "message_stop"}),
    ]
}

#[test]
fn empty_schema_enforcement_failure_is_stream_incomplete() {
    let end = failed_end();
    assert_schema_enforcement_failure(&[
        json!({"type": "message_start", "message": {"id": "msg_1"}}),
        end[0].clone(),
        end[1].clone(),
    ]);
}

#[test]
fn closed_tool_before_schema_enforcement_failure_is_discarded() {
    let end = failed_end();
    assert_schema_enforcement_failure(&[
        json!({"type": "message_start", "message": {"id": "msg_1"}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "toolu_1", "name": "read", "input": {}
        }}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": "{\"path\":\"secret.txt\"}"
        }}),
        json!({"type": "content_block_stop", "index": 0}),
        end[0].clone(),
        end[1].clone(),
    ]);
}

#[test]
fn open_tool_before_schema_enforcement_failure_is_discarded() {
    let end = failed_end();
    assert_schema_enforcement_failure(&[
        json!({"type": "message_start", "message": {"id": "msg_1"}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "toolu_1", "name": "read", "input": {}
        }}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": "{\"path\":\"secret.txt\"}"
        }}),
        end[0].clone(),
        end[1].clone(),
    ]);
}
