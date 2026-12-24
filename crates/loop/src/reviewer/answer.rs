//! How the reviewer asks for a verdict and reads it back
//! (`docs/permissions.md`, "Its verdict"): a call to the `verdict` tool
//! where the route takes a declared tool, prose where it ignores tools or
//! takes only `auto`. This module never names a vendor or a route: the
//! provider reports what the route takes, and the channel follows from that
//! and the stage.

use contract::provider::{Reply, ReplyAction, ToolChoiceSupport, ToolDefinition};
use serde_json::{Value, json};

use super::{First, Second, read_first, read_second};

/// The reviewer's own reply format, not a tool in the session's tool set.
/// Only routes that take a declared tool include it, so those routes share
/// the tool prefix in both chains and in the compaction selection
/// (`docs/prompt-cache.md`, "Rules for other areas").
pub(crate) const VERDICT_TOOL: &str = "verdict";

/// What the tool says it does.
const VERDICT_TOOL_DESCRIPTION: &str = "Return the review verdict for the call under review.";

/// Which question a request asks: the first stage's one word, or the second
/// stage's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ask {
    First,
    Second,
}

/// What one request declares and how its reply reads: prose with no tool,
/// or the `verdict` tool declared with one `tool_choice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Channel {
    /// The reply is read as text, and the request declares no tool.
    Prose,
    /// The request declares the `verdict` tool and its reply is read as a
    /// call.
    Tool(Choice),
}

/// The `tool_choice` of a request that declares the `verdict` tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    /// The model may call the tool or answer in text.
    Auto,
    /// The model may not call the tool.
    None,
    /// The model must call the `verdict` tool.
    Verdict,
}

impl Channel {
    /// The request's `tool_choice`: `auto`, `none` or [`VERDICT_TOOL`]. A
    /// prose request leaves it `auto`.
    pub(crate) fn choice(self) -> &'static str {
        match self {
            Self::Prose | Self::Tool(Choice::Auto) => "auto",
            Self::Tool(Choice::None) => "none",
            Self::Tool(Choice::Verdict) => VERDICT_TOOL,
        }
    }

    /// Whether the request declares the `verdict` tool, and so its reply is
    /// read as a call.
    fn declares_tool(self) -> bool {
        matches!(self, Self::Tool(_))
    }
}

/// The channel one ask uses on a route that reports `support`. The first
/// stage answers one word, so it asks the tool not to be called where the
/// route takes `none`, and leaves the choice open where it does not. The
/// second stage forces the tool where the route takes that, and offers it
/// otherwise. Routes that ignore tools or take only `auto` use prose and
/// declare no tool.
pub(crate) fn channel(ask: Ask, support: ToolChoiceSupport) -> Channel {
    Channel::Tool(match (ask, support) {
        (_, ToolChoiceSupport::Ignored | ToolChoiceSupport::AutoOnly) => {
            return Channel::Prose;
        }
        (Ask::First, ToolChoiceSupport::AutoOrNone | ToolChoiceSupport::Forced) => Choice::None,
        (Ask::Second, ToolChoiceSupport::AutoOrNone) => Choice::Auto,
        (Ask::Second, ToolChoiceSupport::Forced) => Choice::Verdict,
    })
}

/// The tools a request on `channel` declares: the `verdict` tool, or none.
pub(crate) fn tools(channel: Channel) -> Vec<ToolDefinition> {
    if channel.declares_tool() {
        vec![definition()]
    } else {
        Vec::new()
    }
}

/// The `verdict` tool. Its schema stays inside the keyword set a strict
/// route enforces (`docs/tools.md`, "Before a call runs"), so a route that
/// enforces it sends valid arguments. A `block` needs a reason, which no
/// such keyword can say: the reader checks it.
fn definition() -> ToolDefinition {
    ToolDefinition {
        name: VERDICT_TOOL.to_owned(),
        description: VERDICT_TOOL_DESCRIPTION.to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "One sentence explaining why the call should be allowed or blocked."
                },
                "verdict": {
                    "type": "string",
                    "enum": ["allow", "block"],
                    "description": "Use allow or block."
                }
            },
            "required": ["reason", "verdict"],
            "additionalProperties": false
        }),
        deferred: false,
        hosted: None,
    }
}

/// Every call the reply makes, in order. Text, reasoning and hosted actions
/// are not the model's answer.
fn calls(reply: &Reply) -> Vec<(&str, &Value)> {
    reply
        .actions
        .iter()
        .filter_map(|action| match action {
            ReplyAction::ToolCall(call) => Some((call.name.as_str(), &call.arguments)),
            ReplyAction::Text(_)
            | ReplyAction::Reasoning(_)
            | ReplyAction::Hosted(_)
            | ReplyAction::HostedResult { .. } => None,
        })
        .collect()
}

/// Reads a first-stage reply. The stage asks for one word. On a channel that
/// declares the `verdict` tool, a call to it is `check`, whatever its
/// arguments or text say. On a prose channel (`Ignored` or `AutoOnly`), only
/// the reply text is read.
pub(crate) fn read_first_reply(reply: &Reply, channel: Channel) -> Result<First, String> {
    if channel.declares_tool() && calls(reply).iter().any(|(name, _)| *name == VERDICT_TOOL) {
        return Ok(First::Check);
    }
    read_first(&reply.text())
}

/// Reads a second-stage reply: the arguments of its one `verdict` call on a
/// route that declares the tool, prose otherwise. Routes that ignore tools or
/// take only `auto` read only the reply text. A reply with no call, a call of
/// another name, more than one call, arguments that are not an object, a
/// `verdict` that is not exactly `allow` or `block`, a `reason` that is not a
/// string, or a `block` with no reason does not read. An `allow` may carry no
/// reason, and keys the schema does not name are ignored. The verdict is one
/// field, so no reason's last word can contradict it.
pub(crate) fn read_second_reply(reply: &Reply, channel: Channel) -> Result<Second, String> {
    if !channel.declares_tool() {
        return read_second(&reply.text());
    }
    read_verdict_call(&calls(reply)).map_err(|why| format!("invalid tool call: {why}"))
}

fn read_verdict_call(calls: &[(&str, &Value)]) -> Result<Second, String> {
    let [(name, arguments)] = calls else {
        return Err(if calls.is_empty() {
            format!("expected a call to the `{VERDICT_TOOL}` tool")
        } else {
            format!(
                "expected one call to the `{VERDICT_TOOL}` tool, got {}",
                calls.len()
            )
        });
    };
    if *name != VERDICT_TOOL {
        return Err(format!(
            "expected a call to the `{VERDICT_TOOL}` tool, got a call to `{name}`"
        ));
    }
    let Some(arguments) = arguments.as_object() else {
        return Err("expected the arguments to be a JSON object".to_owned());
    };
    let allow = match arguments.get("verdict") {
        None => return Err("expected a `verdict` argument".to_owned()),
        Some(Value::String(word)) if word == "allow" => true,
        Some(Value::String(word)) if word == "block" => false,
        Some(Value::String(_)) => {
            return Err("expected `verdict` to be `allow` or `block`".to_owned());
        }
        Some(_) => return Err("expected `verdict` to be a string".to_owned()),
    };
    let reason = match arguments.get("reason") {
        None => "",
        Some(Value::String(reason)) => reason.trim(),
        Some(_) => return Err("expected `reason` to be a string".to_owned()),
    };
    match (allow, reason) {
        (true, "") => Ok(Second::Allow { reason: None }),
        (true, reason) => Ok(Second::Allow {
            reason: Some(reason.to_owned()),
        }),
        (false, "") => Err("expected a reason for a `block`".to_owned()),
        (false, reason) => Ok(Second::Block {
            reason: reason.to_owned(),
        }),
    }
}

/// What an escalation quotes of an unreadable reply: a tool reply's
/// arguments as compact JSON, else the reply's text.
pub(crate) fn shown(reply: &Reply, channel: Channel) -> String {
    let called = calls(reply);
    if !channel.declares_tool() || called.is_empty() {
        return reply.text();
    }
    called
        .iter()
        .map(|(_, arguments)| arguments.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The note appended to a request that asks again after an unreadable
/// reply. Only the second stage on a tool channel is asked to call the
/// tool: the first stage asks for one word on every route.
pub(crate) fn reask_note(why: &str, ask: Ask, channel: Channel) -> String {
    if channel.declares_tool() && ask == Ask::Second {
        format!("Your reply could not be read: {why}. Reply by calling the `{VERDICT_TOOL}` tool.")
    } else {
        format!("Your reply could not be read: {why}. Reply in the form the instructions give.")
    }
}

#[cfg(test)]
#[path = "answer_tests.rs"]
mod tests;
