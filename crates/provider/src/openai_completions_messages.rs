//! The `openai-completions` messages: the conversation as Chat Completions
//! messages, after the system prompt.

use std::collections::BTreeMap;

use contract::ActionId;
use contract::events::CacheLifetime;
use contract::provider::{Input, ModelRequest};
use serde_json::{Map, Value, json};

use crate::Endpoint;
use crate::anthropic_messages::cache_control;

/// The conversation as Chat Completions messages, after the system prompt.
/// An assistant's reasoning, text and tool calls fold into one message; each
/// tool result is a `tool` message of its own. A tool result's images do
/// not fit in a tool message, so they go in one user message after the run
/// of consecutive tool messages that holds them, as rendered PDF pages do
/// (`docs/tools.md`, "read").
///
/// With [`crate::Compat::anthropic`], it carries the markers Anthropic
/// takes (`docs/prompt-cache.md`, "Cache markers and keys"): the end of the
/// system prompt, the point where the previous request ended, and the new
/// end.
pub(crate) fn messages(endpoint: &Endpoint, request: &ModelRequest) -> Vec<Value> {
    let reference = endpoint.reference();
    // A call's `id` is the provider's id for it, or its action id when the
    // reply carried none; its result names the same one.
    let call_ids: BTreeMap<&ActionId, &str> = request
        .conversation
        .iter()
        .filter_map(|input| match input {
            Input::ToolCall {
                action_id, call, ..
            } => Some((
                action_id,
                call.provider_id
                    .as_ref()
                    .map_or(action_id.0.as_str(), |id| id.0.as_str()),
            )),
            Input::User { .. }
            | Input::Assistant { .. }
            | Input::Reasoning { .. }
            | Input::ToolResult { .. }
            | Input::ToolSearchResult { .. } => None,
        })
        .collect();
    let call_id = |action_id: &ActionId| {
        call_ids
            .get(action_id)
            .copied()
            .unwrap_or(action_id.0.as_str())
            .to_owned()
    };

    // An `extra_content` carrier waiting for its own-model tool call, which
    // replays it back under `compat.gemini`. Any other input leaves it for
    // a later own call, except a user turn, a tool result or a
    // foreign-model call, which clear it, and the end of the conversation,
    // which drops it: Chat Completions has no empty-text-part carrier.
    let mut waiting: Option<Value> = None;
    let mut out: Vec<Map<String, Value>> = Vec::new();
    let mut system = None;
    if !request.system_prompt.is_empty() {
        out.push(message(
            json!({"role": "system", "content": request.system_prompt}),
        ));
        system = Some(0);
    }
    // How many messages there are after each conversation input: the last
    // of them holds that input, or the nearest earlier one when the input
    // added nothing.
    let mut ends: Vec<usize> = Vec::with_capacity(request.conversation.len());
    // Images waiting for the user message after the current run of tool
    // messages, and the run's last tool result, whose `ends` entry moves
    // to cover that message.
    let mut pending: Vec<crate::images::Encoded> = Vec::new();
    let mut last_tool = None;
    let names = crate::wire::declares_no_tool(request).then(|| crate::wire::call_names(request));
    for (index, input) in request.conversation.iter().enumerate() {
        if let Some(names) = &names
            && push_as_text(&mut out, endpoint, request, input, names)
        {
            waiting = None;
            ends.push(out.len());
            continue;
        }
        match input {
            Input::User { text, images } => {
                waiting = None;
                flush_images(&mut out, &mut ends, &mut pending, last_tool);
                let prepared = crate::images::prepare(
                    text,
                    images,
                    &[],
                    &request.media,
                    endpoint.text_only,
                    crate::images::PdfForm::Pages,
                );
                out.push(message(user_content(prepared)));
            }
            Input::ToolSearchResult { action_id, loaded } => {
                waiting = None;
                out.push(message(json!({
                    "role": "tool",
                    "tool_call_id": call_id(action_id),
                    "content": contract::provider::loaded_text(loaded),
                })));
                last_tool = Some(index);
            }
            // The flag is ignored: Chat Completions defines no error field
            // on a tool message (`ChatCompletionRequestToolMessage`: `role,
            // content, tool_call_id`), so a failed result sends the same
            // bytes as a success.
            Input::ToolResult {
                action_id,
                text,
                images,
                pdfs,
                ..
            } => {
                waiting = None;
                let prepared = crate::images::prepare(
                    text,
                    images,
                    pdfs,
                    &request.media,
                    endpoint.text_only,
                    crate::images::PdfForm::Pages,
                );
                out.push(message(json!({
                    "role": "tool",
                    "tool_call_id": call_id(action_id),
                    "content": prepared.text,
                })));
                pending.extend(prepared.images);
                last_tool = Some(index);
            }
            Input::Assistant { text, .. } if text.is_empty() => {}
            Input::Assistant { text, .. } => {
                flush_images(&mut out, &mut ends, &mut pending, last_tool);
                let mut m = take_assistant(&mut out, &["content"]);
                m.insert("content".into(), json!(text));
                out.push(m);
            }
            // A bare `extra_content` carrier waits for its own-model tool
            // call instead of merging into the message.
            Input::Reasoning {
                model,
                provider_item: Some(item),
                ..
            } if *model == reference && is_extra_content_carrier(item) => {
                waiting = Some(item["extra_content"].clone());
            }
            // Reasoning goes back unchanged, only to the model that produced
            // it, and never as plain text.
            Input::Reasoning {
                model,
                provider_item: Some(Value::Object(fields)),
                ..
            } if *model == reference => {
                flush_images(&mut out, &mut ends, &mut pending, last_tool);
                let keys: Vec<&str> = fields.keys().map(String::as_str).collect();
                let mut m = take_assistant(&mut out, &keys);
                m.extend(fields.clone());
                out.push(m);
            }
            Input::Reasoning { .. } => {}
            Input::ToolCall {
                action_id,
                call,
                model,
            } => {
                flush_images(&mut out, &mut ends, &mut pending, last_tool);
                let mut m = take_assistant(&mut out, &[]);
                let mut call = json!({
                    "id": call_id(action_id),
                    "type": "function",
                    "function": {"name": call.name, "arguments": arguments_text(&call.arguments)},
                });
                // A waiting `extra_content` replays back on its own-model
                // call, only under `compat.gemini`; a foreign-model call
                // never carries it.
                if *model != reference {
                    waiting = None;
                } else if endpoint.compat.gemini
                    && let (Some(extra), Some(map)) = (waiting.take(), call.as_object_mut())
                {
                    map.insert("extra_content".into(), extra);
                }
                match m.get_mut("tool_calls") {
                    Some(Value::Array(calls)) => calls.push(call),
                    _ => {
                        m.insert("tool_calls".into(), json!([call]));
                    }
                }
                out.push(m);
            }
        }
        ends.push(out.len());
    }
    flush_images(&mut out, &mut ends, &mut pending, last_tool);
    // An assistant message with neither text nor tool calls, only reasoning,
    // still needs its `content`.
    for m in &mut out {
        if m.get("role") == Some(&json!("assistant"))
            && !m.contains_key("content")
            && !m.contains_key("tool_calls")
        {
            m.insert("content".into(), json!(""));
        }
    }

    if endpoint.compat.anthropic {
        // The message the previous request ended on.
        let previous_end = request
            .previous_end
            .and_then(|end| ends.get(end.checked_sub(1)?)?.checked_sub(1));
        let last = out.len().checked_sub(1);
        // A message named twice is marked once: its content is no longer
        // a string the second time.
        for at in [system, previous_end, last].into_iter().flatten() {
            if let Some(m) = out.get_mut(at) {
                mark(m, &request.cache_lifetime);
            }
        }
    }
    out.into_iter().map(Value::Object).collect()
}

/// Pushes a call or result as plain messages, for a request that declares
/// no tool: a call joins its assistant message's `content`, a result is a
/// user message. `false` for any other input, which is left alone.
fn push_as_text(
    out: &mut Vec<Map<String, Value>>,
    endpoint: &Endpoint,
    request: &ModelRequest,
    input: &Input,
    names: &BTreeMap<&ActionId, &str>,
) -> bool {
    let name = |id| names.get(id).copied().unwrap_or("");
    let (line, images, pdfs) = match input {
        Input::ToolCall { call, model, .. } => {
            let mut line = crate::wire::call_line(model, &call.name, &call.arguments);
            let mut m = take_assistant(out, &[]);
            if let Some(Value::String(before)) = m.get("content") {
                line = format!("{before}\n{line}");
            }
            m.insert("content".into(), json!(line));
            out.push(m);
            return true;
        }
        Input::ToolSearchResult { action_id, loaded } => (
            crate::wire::result_line(
                name(action_id),
                false,
                &contract::provider::loaded_text(loaded),
            ),
            &[][..],
            &[][..],
        ),
        Input::ToolResult {
            action_id,
            text,
            is_error,
            images,
            pdfs,
        } => (
            crate::wire::result_line(name(action_id), *is_error, text),
            images.as_slice(),
            pdfs.as_slice(),
        ),
        Input::User { .. } | Input::Assistant { .. } | Input::Reasoning { .. } => return false,
    };
    let prepared = crate::images::prepare(
        &line,
        images,
        pdfs,
        &request.media,
        endpoint.text_only,
        crate::images::PdfForm::Pages,
    );
    out.push(message(user_content(prepared)));
    true
}

/// A bare `{"extra_content": ...}` carrier, waiting for the tool call it
/// arrived on. Any wider object is a replayed field set, not this.
fn is_extra_content_carrier(item: &Value) -> bool {
    item.as_object()
        .is_some_and(|map| map.len() == 1 && map.contains_key("extra_content"))
}

/// A message object from `value`, which is always one.
fn message(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            Map::new()
        }
    }
}

/// The assistant message to fold into, taken off `out`: the last message
/// when it is an assistant's that has none of `keys` yet, else a new one.
/// The caller pushes it back.
fn take_assistant(out: &mut Vec<Map<String, Value>>, keys: &[&str]) -> Map<String, Value> {
    let fits = out.last().is_some_and(|m| {
        m.get("role") == Some(&json!("assistant")) && keys.iter().all(|k| !m.contains_key(*k))
    });
    match out.pop() {
        Some(m) if fits => m,
        last => {
            out.extend(last);
            message(json!({"role": "assistant"}))
        }
    }
}

/// Marks a message with a cache breakpoint: its text `content` becomes one
/// text part carrying `cache_control`, `{"type": "ephemeral"}` with `ttl`
/// for a 1-hour cache, which OpenRouter passes through to Anthropic
/// (`research/openai-completions-probe`).
///
/// debt: an assistant message holding only tool calls has no text part
/// to mark and is left unmarked; mark its last call if a session's cache
/// shows the gap.
fn mark(message: &mut Map<String, Value>, lifetime: &CacheLifetime) {
    if let Some(Value::String(text)) = message.get("content") {
        let text = text.clone();
        let part =
            json!([{"type": "text", "text": text, "cache_control": cache_control(lifetime)}]);
        message.insert("content".into(), part);
        return;
    }
    // An array content, such as the image user message's, is marked on its
    // last part.
    if let Some(Value::Array(parts)) = message.get_mut("content")
        && let Some(Value::Object(last)) = parts.last_mut()
    {
        last.insert("cache_control".into(), cache_control(lifetime));
    }
}

/// Pushes one user message carrying the run's images, each as an `image_url`
/// part with no text part, after the run's last tool message. Every `ends`
/// entry from the run's last tool result to the end moves to cover it,
/// so `previous_end` lands where the previous request's last marker was,
/// including when a dropped input sits between the result and the flush.
/// Nothing is pushed when the run held no image.
/// A user message's content: the plain text when no image is sent,
/// otherwise an array holding one `text` part, when the text is
/// non-empty, then one `image_url` part per image.
fn user_content(prepared: crate::images::Prepared) -> Value {
    if prepared.images.is_empty() {
        return json!({"role": "user", "content": prepared.text});
    }
    let mut parts = Vec::new();
    if !prepared.text.is_empty() {
        parts.push(json!({"type": "text", "text": prepared.text}));
    }
    for image in &prepared.images {
        parts.push(
            json!({"type": "image_url", "image_url": {"url": crate::images::data_url(image)}}),
        );
    }
    json!({"role": "user", "content": parts})
}

fn flush_images(
    out: &mut Vec<Map<String, Value>>,
    ends: &mut [usize],
    pending: &mut Vec<crate::images::Encoded>,
    last_tool: Option<usize>,
) {
    if pending.is_empty() {
        return;
    }
    let parts: Vec<Value> = pending
        .drain(..)
        .map(|image| {
            json!({"type": "image_url", "image_url": {"url": crate::images::data_url(&image)}})
        })
        .collect();
    out.push(message(json!({"role": "user", "content": parts})));
    if let Some(last) = last_tool {
        for end in ends.iter_mut().skip(last) {
            *end = out.len();
        }
    }
}

/// Arguments as the text Chat Completions carries: a raw string as it was,
/// an object serialised.
fn arguments_text(arguments: &Value) -> String {
    if let Value::String(raw) = arguments {
        raw.clone()
    } else {
        arguments.to_string()
    }
}
