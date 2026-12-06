//! Reads a probe recording from `research/*-probe/raw/` as the responses it
//! holds. Shared by the provider tests and the `decode` jig.
//!
//! The probes saved their exchanges in six shapes:
//!
//! - a `.sse` file: the response stream's bytes
//! - a wrapper with the stream's bytes in `raw_sse`, or in `body` beside a
//!   `status` (`opencode-probe`)
//! - a wrapper with the stream as parsed `events`, each an `event` name and
//!   its `data` (`codex-responses-probe`); its bytes are rebuilt from them
//! - a non-streamed response object in `response` (`openai-responses-probe`);
//!   its stream is rebuilt as one `response.output_item.done` per output
//!   item, then `response.completed`
//! - a non-streamed Gemini `GenerateContentResponse` as text in `body`,
//!   beside a `status` (`google-generative-ai-probe`); a stream sends the
//!   same object as each event, so it is rebuilt as one `data:` event
//! - a non-streamed Anthropic Message object in `body`, beside a `status`
//!   (`anthropic-messages-probe`); its stream is rebuilt as one
//!   `content_block_start` and `content_block_stop` per content block, then
//!   `message_delta` and `message_stop`
//! - a wrapper with the stream as `events`, each a parsed chunk, the string
//!   `[DONE]`, or `RAW:` and a line sent as it was, such as a comment
//!   (`openai-completions-probe`)
//! - a non-streamed `chat.completion` object in `body`
//!   (`openai-completions-probe`); its stream is rebuilt as one chunk
//!   carrying the whole message, one carrying the usage, then `[DONE]`
//!
//! A file holds one wrapper or a list of them.

#![allow(dead_code, reason = "each user of this module needs only part of it")]

use std::path::Path;

use serde_json::{Value, json};

macro_rules! bytes_fixture {
    ($path:literal) => {
        ($crate::probes::repo_label($path), include_bytes!($path))
    };
    (file $path:literal) => {
        ($crate::probes::file_label($path), include_bytes!($path))
    };
    (stem $path:literal) => {
        ($crate::probes::stem_label($path), include_bytes!($path))
    };
}
pub(crate) use bytes_fixture;

macro_rules! str_fixture {
    ($path:literal) => {
        ($crate::probes::repo_label($path), include_str!($path))
    };
    (file $path:literal) => {
        ($crate::probes::file_label($path), include_str!($path))
    };
    (stem $path:literal) => {
        ($crate::probes::stem_label($path), include_str!($path))
    };
}
pub(crate) use str_fixture;

/// A repository-relative label derived from a source-relative fixture path.
pub(crate) fn repo_label(mut path: &str) -> &str {
    while path.len() >= 3
        && path.as_bytes()[0] == b'.'
        && path.as_bytes()[1] == b'.'
        && path.as_bytes()[2] == b'/'
    {
        path = &path[3..];
    }
    path
}

/// A file-name label derived from a source-relative fixture path.
pub(crate) fn file_label(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'/' {
            start = index + 1;
        }
        index += 1;
    }
    &path[start..]
}

/// A file-stem label derived from a source-relative fixture path.
pub(crate) fn stem_label(path: &str) -> &str {
    let file = file_label(path);
    let bytes = file.as_bytes();
    let mut end = bytes.len();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'.' {
            end = index;
        }
        index += 1;
    }
    &file[..end]
}

/// What a recorded exchange answered.
pub(crate) enum Recorded {
    /// A 200 stream's bytes.
    Stream(Vec<u8>),
    /// Another status, with its body.
    Status(u16, Vec<u8>),
}

/// One recorded exchange.
pub(crate) struct Exchange {
    /// Where it came from: the file, and its label within the file.
    pub(crate) label: String,
    /// What the provider answered.
    pub(crate) response: Recorded,
    /// The wrapper as saved, for the facts it records beside the stream.
    pub(crate) wrapper: Value,
}

/// The exchanges `path` holds.
pub(crate) fn read(path: &Path) -> Result<Vec<Exchange>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&path.display().to_string(), &bytes)
}

/// The compiled-in bytes recorded under `name`: the row `table` holds
/// for it, so the three probe suites share one lookup and no copy.
#[allow(
    clippy::panic,
    reason = "test and jig lookup; a missing row is the test's failure (docs/testing.md, \"Jigs\")"
)]
pub(crate) fn lookup<'a>(table: &'a [(&str, &[u8])], name: &str) -> &'a [u8] {
    table
        .iter()
        .find(|(entry, _)| *entry == name)
        .unwrap_or_else(|| panic!("unknown recording {name}"))
        .1
}

/// The exchanges `bytes` hold, named `name` in labels and failures:
/// the same decoding as `read`, for bytes compiled into the test.
pub(crate) fn parse(name: &str, bytes: &[u8]) -> Result<Vec<Exchange>, String> {
    if Path::new(name).extension().is_some_and(|e| e == "sse") {
        return Ok(vec![Exchange {
            label: name.to_owned(),
            response: Recorded::Stream(bytes.to_vec()),
            wrapper: Value::Null,
        }]);
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("{name}: not JSON ({e})"))?;
    let wrappers = if let Value::Array(list) = value {
        list
    } else {
        vec![value]
    };
    wrappers
        .into_iter()
        .enumerate()
        .map(|(n, wrapper)| {
            let label = match wrapper.get("label").or_else(|| wrapper.get("name")) {
                Some(Value::String(l)) => format!("{name} [{n}] {l}"),
                _ => format!("{name} [{n}]"),
            };
            let response = response(&wrapper).ok_or_else(|| format!("{label}: no stream"))?;
            Ok(Exchange {
                label,
                response,
                wrapper,
            })
        })
        .collect()
}

fn response(wrapper: &Value) -> Option<Recorded> {
    let status = wrapper
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|s| u16::try_from(s).ok())
        .unwrap_or(200);
    if let Some(Value::String(raw)) = wrapper.get("raw_sse") {
        return Some(Recorded::Stream(raw.clone().into_bytes()));
    }
    if let Some(Value::String(body)) = wrapper.get("body") {
        if let (200, Ok(object @ Value::Object(_))) = (status, serde_json::from_str(body)) {
            return Some(Recorded::Stream(format!("data: {object}\n\n").into_bytes()));
        }
        let body = body.clone().into_bytes();
        return Some(if status == 200 {
            Recorded::Stream(body)
        } else {
            Recorded::Status(status, body)
        });
    }
    if let Some(body @ Value::Object(_)) = wrapper.get("body") {
        return Some(if status != 200 {
            Recorded::Status(status, body.to_string().into_bytes())
        } else if body.get("object").and_then(Value::as_str) == Some("chat.completion") {
            Recorded::Stream(chat_completion_stream(body))
        } else {
            Recorded::Stream(anthropic_message_stream(body))
        });
    }
    if let Some(Value::Array(events)) = wrapper.get("events") {
        let mut stream = String::new();
        for event in events {
            if let Value::String(raw) = event {
                match raw.strip_prefix("RAW:") {
                    Some(line) => stream.push_str(&format!("{line}\n\n")),
                    None => stream.push_str(&format!("data: {raw}\n\n")),
                }
            } else if let Some(name) = event.get("event") {
                let name = name.as_str()?;
                stream.push_str(&format!("event: {name}\ndata: {}\n\n", event.get("data")?));
            } else {
                stream.push_str(&format!("data: {event}\n\n"));
            }
        }
        return Some(Recorded::Stream(stream.into_bytes()));
    }
    let response = wrapper.get("response")?;
    if let Some(status) = response.get("http_error").and_then(Value::as_u64) {
        let body = response.get("body").cloned().unwrap_or(Value::Null);
        return Some(Recorded::Status(
            u16::try_from(status).ok()?,
            body.to_string().into_bytes(),
        ));
    }
    let mut stream = String::new();
    for item in response.get("output")?.as_array()? {
        let done = json!({"type": "response.output_item.done", "item": item});
        stream.push_str(&format!("data: {done}\n\n"));
    }
    let completed = json!({"type": "response.completed", "response": response});
    stream.push_str(&format!("data: {completed}\n\n"));
    Some(Recorded::Stream(stream.into_bytes()))
}

/// Rebuilds a non-streamed Anthropic Message object as the stream it would
/// have sent: one `content_block_start`/`content_block_stop` pair per
/// content block, each block seeded with its own full content, then
/// `message_delta` and `message_stop`.
fn anthropic_message_stream(message: &Value) -> Vec<u8> {
    let mut stream = String::new();
    let start = json!({"type": "message_start", "message": {"id": message.get("id")}});
    stream.push_str(&format!("data: {start}\n\n"));
    for (index, block) in message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let open = json!({"type": "content_block_start", "index": index, "content_block": block});
        stream.push_str(&format!("data: {open}\n\n"));
        let close = json!({"type": "content_block_stop", "index": index});
        stream.push_str(&format!("data: {close}\n\n"));
    }
    let delta = json!({
        "type": "message_delta",
        "delta": {"stop_reason": message.get("stop_reason")},
        "usage": message.get("usage"),
    });
    stream.push_str(&format!("data: {delta}\n\n"));
    stream.push_str("data: {\"type\": \"message_stop\"}\n\n");
    stream.into_bytes()
}

/// Rebuilds a non-streamed `chat.completion` object as the stream it would
/// have sent: one chunk whose delta is the whole message (each tool call
/// given its `index`), one with the usage and no choices, then `[DONE]`.
fn chat_completion_stream(completion: &Value) -> Vec<u8> {
    let Some(mut chunk) = completion.as_object().cloned() else {
        return Vec::new();
    };
    chunk.insert("object".into(), json!("chat.completion.chunk"));
    if let Some(choices) = chunk.get_mut("choices").and_then(Value::as_array_mut) {
        for choice in choices {
            let Some(Value::Object(mut message)) = choice.get_mut("message").map(Value::take)
            else {
                continue;
            };
            if let Some(Value::Array(calls)) = message.get_mut("tool_calls") {
                for (index, call) in calls.iter_mut().enumerate() {
                    if let Some(call) = call.as_object_mut() {
                        call.insert("index".into(), json!(index));
                    }
                }
            }
            if let Some(choice) = choice.as_object_mut() {
                choice.remove("message");
                choice.insert("delta".into(), Value::Object(message));
            }
        }
    }
    let usage = chunk.remove("usage");
    let mut stream = format!("data: {}\n\n", Value::Object(chunk));
    let tail = json!({"id": completion.get("id"), "choices": [], "usage": usage});
    stream.push_str(&format!("data: {tail}\n\ndata: [DONE]\n\n"));
    stream.into_bytes()
}

#[cfg(test)]
mod fixture_label_tests {
    use super::*;

    #[test]
    fn fixture_label_derives_each_path_form() {
        assert_eq!(repo_label(""), "");
        assert_eq!(repo_label(".."), "..");
        assert_eq!(repo_label("../"), "");
        assert_eq!(repo_label("research/fixture.json"), "research/fixture.json");
        assert_eq!(
            repo_label("../../research/fixture.json"),
            "research/fixture.json"
        );

        assert_eq!(file_label(""), "");
        assert_eq!(file_label("fixture.json"), "fixture.json");
        assert_eq!(file_label("research/raw/fixture.json"), "fixture.json");
        assert_eq!(file_label("research/raw/"), "");

        assert_eq!(stem_label(""), "");
        assert_eq!(stem_label("fixture"), "fixture");
        assert_eq!(stem_label("fixture.json"), "fixture");
        assert_eq!(stem_label("research/raw/fixture.data.json"), "fixture.data");
    }

    #[test]
    #[should_panic(expected = "unknown recording absent")]
    fn fixture_label_unknown_name_keeps_the_lookup_panic() {
        lookup(&[], "absent");
    }
}
