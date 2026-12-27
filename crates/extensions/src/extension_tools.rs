//! A Lua extension's tool on the tool seam (`docs/extensions.md`,
//! "Registering", and `docs/tools.md`, "What a tool declares"): its
//! definition, its effects as the extension declares them, and its run, in
//! the extension's VM.

use std::sync::Arc;

use contract::ErrorCode;
use contract::emit::Emit;
use contract::events::Control;
use contract::provider::ToolDefinition;
use contract::shapes::{ContentPart, Failure};
use contract::tool::{Ask, Bound, Cancel, Effects, EffectsError, Output, Tool};
use serde_json::{Map, Value};

use crate::lua::{DeclaredTool, effects_from, urls_from};
use crate::runtime::{FunctionRef, Runtime};
use crate::{Error, LuaExtension};

/// One tool a Lua extension registered with `fiber.tool`.
pub struct LuaTool {
    extension: Arc<LuaExtension>,
    declared: DeclaredTool,
}

/// One tool a process extension registered with `fiber.tool`: its
/// definition reads from the same declaration, and its `run` and computed
/// `effects` resolve behind the session's runtime.
pub(crate) struct ProcessTool {
    /// The session's runtime, holding the tool's references.
    runtime: Runtime,
    /// The extension that registered the tool.
    owner: String,
    /// The tool's declaration, as `fiber.tool` validated it.
    declared: DeclaredTool,
    /// Its `run` behind the runtime.
    run: FunctionRef,
    /// Its computed `effects` behind the runtime, when it declared a
    /// function instead of a table.
    effects: Option<FunctionRef>,
}

impl ProcessTool {
    /// The tool `declared` of `owner`, running `run` with computed
    /// `effects` behind `runtime`.
    pub(crate) fn new(
        runtime: Runtime,
        owner: String,
        declared: DeclaredTool,
        run: FunctionRef,
        effects: Option<FunctionRef>,
    ) -> Self {
        Self {
            runtime,
            owner,
            declared,
            run,
            effects,
        }
    }
}

impl LuaTool {
    pub(crate) fn new(extension: Arc<LuaExtension>, declared: DeclaredTool) -> Self {
        Self {
            extension,
            declared,
        }
    }

    /// The extension that registered it.
    pub fn extension(&self) -> &str {
        self.extension.name()
    }
}

impl Tool for LuaTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.declared.name.clone(),
            description: self.declared.description.clone(),
            input_schema: self.declared.input_schema.clone(),
            deferred: false,
            hosted: None,
        }
    }

    /// How a long result is cut: the tool's declared keep
    /// (`docs/tools.md`, "Bounded results"). A configured
    /// `tools."<name>".max_result_bytes` divides it in the tool's own
    /// start-to-end proportion.
    fn bound(&self) -> Bound {
        self.declared.keep
    }

    fn runs_scripts(&self) -> bool {
        self.declared.runs_scripts
    }

    /// The static effects, or what the effects function returns for these
    /// arguments. Its error, timeout or bad return fails the call before it
    /// runs (`docs/tools.md`, "Before a call runs"). An extension's tool
    /// has no primary argument, so a rule matches it by name
    /// (`docs/permissions.md`, "What a rule matches").
    fn effects(&self, arguments: &Map<String, Value>) -> Result<Effects, EffectsError> {
        let name = &self.declared.name;
        let (declared, hosts) = match &self.declared.effects {
            Some(fixed) => (fixed.declared.clone(), fixed.hosts.clone()),
            None => {
                let value = self
                    .extension
                    .tool_effects(name, Value::Object(arguments.clone()))
                    .map_err(|e| {
                        EffectsError::Tool(format!(
                            "the effects function of the tool `{name}` failed: {e}"
                        ))
                    })?;
                effects_from(&value).map_err(|why| {
                    EffectsError::Tool(format!(
                        "the effects function of the tool `{name}` of `{}` returned effects that do not read: {why}",
                        self.extension()
                    ))
                })?
            }
        };
        Ok(Effects {
            deny_paths: Vec::new(),
            declared,
            subject: Some(String::new()),
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts,
        })
    }

    /// Runs `run`. A callback past its timeout fails `timeout`; any other
    /// failure, a raised error or a return that does not read, fails
    /// `tool_error` (`docs/errors.md`). A call `cancel` stopped returns no
    /// content and no error, so the loop completes it `cancelled`
    /// (`docs/tools.md`, "Cancellation").
    fn run(&self, arguments: &Map<String, Value>, cancel: &dyn Cancel, _emit: &dyn Emit) -> Output {
        let returned = self.extension.tool_run(
            &self.declared.name,
            Value::Object(arguments.clone()),
            cancel,
        );
        self.output(returned)
    }

    /// Runs `run` as [`Tool::run`] does, handing the call's inner-call
    /// runner to the hub, so `host.tool` in the callback runs through the
    /// same path a model's call takes (`docs/extensions.md`, "Running a
    /// tool"). A call with no runner gets the same error as one `run`
    /// makes: it runs nowhere.
    fn run_asking(
        &self,
        arguments: &Map<String, Value>,
        cancel: &dyn Cancel,
        _emit: &dyn Emit,
        ask: &dyn Ask,
    ) -> Output {
        let returned = self.extension.tool_run_asking(
            &self.declared.name,
            Value::Object(arguments.clone()),
            cancel,
            ask.inner_calls(),
        );
        self.output(returned)
    }
}

impl Tool for ProcessTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.declared.name.clone(),
            description: self.declared.description.clone(),
            input_schema: self.declared.input_schema.clone(),
            deferred: false,
            hosted: None,
        }
    }

    /// How a long result is cut: the same `keep` a Lua tool declares.
    fn bound(&self) -> Bound {
        self.declared.keep
    }

    fn runs_scripts(&self) -> bool {
        self.declared.runs_scripts
    }

    /// The static effects, or what the effects function behind the runtime
    /// returns for these arguments.
    fn effects(&self, arguments: &Map<String, Value>) -> Result<Effects, EffectsError> {
        let name = &self.declared.name;
        let (declared, hosts) = match &self.declared.effects {
            Some(fixed) => (fixed.declared.clone(), fixed.hosts.clone()),
            None => {
                let Some(reference) = &self.effects else {
                    return Err(EffectsError::Tool(format!(
                        "the effects function of the tool `{name}` of `{}` returned effects that do not read: no function",
                        self.owner
                    )));
                };
                let value = self
                    .runtime
                    .tool_effects(reference, Value::Object(arguments.clone()), None)
                    .map_err(|e| {
                        EffectsError::Tool(format!(
                            "the effects function of the tool `{name}` failed: {e}"
                        ))
                    })?;
                effects_from(&value).map_err(|why| {
                    EffectsError::Tool(format!(
                        "the effects function of the tool `{name}` of `{}` returned effects that do not read: {why}",
                        self.owner
                    ))
                })?
            }
        };
        Ok(Effects {
            deny_paths: Vec::new(),
            declared,
            subject: Some(String::new()),
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts,
        })
    }

    /// Runs `run` behind the runtime: a callback past its timeout fails
    /// `timeout`, and any other failure fails `tool_error`.
    fn run(&self, arguments: &Map<String, Value>, cancel: &dyn Cancel, _emit: &dyn Emit) -> Output {
        let returned =
            self.runtime
                .tool_run(&self.run, Value::Object(arguments.clone()), None, cancel);
        self.output(returned)
    }

    /// Runs `run` behind the runtime as [`Tool::run`] does, forwarding the
    /// asking tool's inner-call runner to the process callback.
    fn run_asking(
        &self,
        arguments: &Map<String, Value>,
        cancel: &dyn Cancel,
        _emit: &dyn Emit,
        ask: &dyn Ask,
    ) -> Output {
        let returned = self.runtime.tool_run_asking(
            &self.run,
            Value::Object(arguments.clone()),
            None,
            cancel,
            ask.inner_calls(),
        );
        self.output(returned)
    }
}

impl ProcessTool {
    /// What the tool call returned, as a result: the same contract
    /// `LuaTool` keeps.
    fn output(&self, returned: Result<Option<Value>, Error>) -> Output {
        output_from_returned(returned, &self.owner, &self.declared.name)
    }
}

impl LuaTool {
    /// What the tool call returned, as a result: no return is no content
    /// and no error, a timeout fails `timeout`, and any other failure
    /// fails `tool_error`.
    fn output(&self, returned: Result<Option<Value>, Error>) -> Output {
        output_from_returned(returned, self.extension(), &self.declared.name)
    }
}

/// What a tool call returned, as a result: the shared conversion behind
/// both backends' `output`. No return is no content and no error, a
/// timeout fails `timeout`, any other failure fails `tool_error`, and a
/// return that does not read names the tool and its owner.
fn output_from_returned(returned: Result<Option<Value>, Error>, owner: &str, name: &str) -> Output {
    let value = match returned {
        Ok(Some(value)) => value,
        Ok(None) => return Output::default(),
        Err(e @ Error::Timeout { .. }) => {
            return failed_output(failure(ErrorCode::Timeout, e.to_string()));
        }
        Err(e @ (Error::Abandoned { .. } | Error::Stopped { .. })) => {
            return failed_output(failure(ErrorCode::ExtensionUnavailable, e.to_string()));
        }
        Err(e) => return failed_output(failure(ErrorCode::ToolError, e.to_string())),
    };
    output_from(value).unwrap_or_else(|why| failed_output_for(owner, name, &why))
}

/// Why a tool call failed, worded for the model and the log: the shared
/// tail of both backends' `output`.
fn failed_output_for(owner: &str, name: &str, why: &str) -> Output {
    failed_output(failure(
        ErrorCode::ToolError,
        format!("the tool `{name}` of `{owner}` returned {why}"),
    ))
}

fn failure(code: ErrorCode, message: String) -> Failure {
    Failure {
        code,
        message,
        retry_after_ms: None,
        provider: None,
    }
}

fn failed_output(error: Failure) -> Output {
    Output {
        error: Some(error),
        ..Output::default()
    }
}

/// What `run` returned, as a result (`docs/extensions.md`, "Registering"):
/// a string is one text part; a table whose `type` is set is one text part;
/// any other table holds `content` (a string or a list of text parts) and
/// may hold `details`, `error = { code, message }`, `control` and
/// `hosts_surfaced`, the hosts the result surfaced as `http` or `https`
/// URLs (`docs/tools.md`, "What a result carries"). Anything
/// else says what was wrong, for the caller's message.
fn output_from(value: Value) -> Result<Output, String> {
    let mut map = match value {
        Value::String(text) => return Ok(text_output(vec![ContentPart::Text { text }])),
        Value::Object(map) if map.contains_key("type") => {
            return Ok(text_output(vec![part(&Value::Object(map))?]));
        }
        Value::Object(map) => map,
        Value::Null => return Err("nothing".to_owned()),
        Value::Bool(_) => return Err("a boolean".to_owned()),
        Value::Number(_) => return Err("a number".to_owned()),
        Value::Array(_) => return Err("a list with no `content`".to_owned()),
    };
    let hosts_surfaced = match map.remove("hosts_surfaced") {
        None => Vec::new(),
        Some(value) => urls_from(&value).ok_or_else(|| {
            "a `hosts_surfaced` that is not a list of http or https URLs".to_owned()
        })?,
    };
    if let Some(key) = map
        .keys()
        .find(|key| !matches!(key.as_str(), "content" | "details" | "error" | "control"))
    {
        return Err(format!(
            "`{key}`, which is not `content`, `details`, `error`, `control` or `hosts_surfaced`"
        ));
    }
    let content = match map.remove("content") {
        Some(Value::String(text)) => vec![ContentPart::Text { text }],
        Some(Value::Array(parts)) => parts.iter().map(part).collect::<Result<_, _>>()?,
        Some(_) => return Err("a `content` that is not a string or a list of parts".to_owned()),
        None => return Err("no `content`".to_owned()),
    };
    let error = map.remove("error").map(error_from).transpose()?;
    let control = map
        .remove("control")
        .map(|value| {
            serde_json::from_value::<Control>(value)
                .map_err(|e| format!("a `control` that does not read: {e}"))
        })
        .transpose()?;
    Ok(Output {
        content,
        error,
        details: map.remove("details"),
        control,
        hosts_surfaced,
        ..Output::default()
    })
}

fn text_output(content: Vec<ContentPart>) -> Output {
    Output {
        content,
        ..Output::default()
    }
}

/// One text part: `{ type = "text", text = <string> }` and nothing else.
fn part(value: &Value) -> Result<ContentPart, String> {
    let Value::Object(map) = value else {
        return Err(format!("{value} where a part belongs"));
    };
    match map.get("type").and_then(Value::as_str) {
        Some("text") => {}
        Some(kind) => return Err(format!("a `{kind}` part; a tool returns only text parts")),
        None => return Err("a part with no `type`".to_owned()),
    }
    if let Some(key) = map
        .keys()
        .find(|key| !matches!(key.as_str(), "type" | "text"))
    {
        return Err(format!("a text part holding `{key}`"));
    }
    match map.get("text") {
        Some(Value::String(text)) => Ok(ContentPart::Text { text: text.clone() }),
        _ => Err("a text part whose `text` is not a string".to_owned()),
    }
}

/// `error = { code, message }`: any code string, a known one or not.
fn error_from(value: Value) -> Result<Failure, String> {
    let wrong = || "an `error` that is not `{ code, message }` of two strings".to_owned();
    let Value::Object(mut map) = value else {
        return Err(wrong());
    };
    let (Some(Value::String(code)), Some(Value::String(message))) =
        (map.remove("code"), map.remove("message"))
    else {
        return Err(wrong());
    };
    if !map.is_empty() {
        return Err(wrong());
    }
    let code = serde_json::from_value::<ErrorCode>(Value::String(code)).map_err(|_| wrong())?;
    Ok(failure(code, message))
}

#[cfg(test)]
#[path = "extension_tools_tests.rs"]
mod tests;
