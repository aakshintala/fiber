//! Talks to model APIs: each protocol's wire format, sending a request and
//! streaming its reply into actions (`docs/model-routing.md`). Reached only
//! through the provider seam in `contract` (`docs/architecture.md`,
//! "Provider seam").
//!
//! A protocol is native Rust here; a provider is data an extension declares,
//! which arrives as an [`Endpoint`].

pub mod anthropic_messages;
mod anthropic_messages_decode;
pub mod bedrock_converse;
mod bedrock_converse_decode;
mod bedrock_converse_request;
mod cache_diagnostics;
mod call;
mod error;
mod event_stream;
pub use call::RequestObservation;
pub mod google_generative_ai;
mod google_generative_ai_decode;
mod google_generative_ai_request;
mod hosted;
mod http;
mod images;
pub mod openai_completions;
mod openai_completions_messages;
mod openai_completions_tools;
pub mod openai_responses;
pub mod redact;
pub mod scripted;
mod sse;
mod strict;
mod unfinished;
mod wire;

pub use error::{Error, LoginAdvice};

use std::sync::Arc;

use contract::Secret;
use contract::provider::ToolChoiceSupport;
use contract::signing::Signer;
use serde_json::{Map, Value};

use crate::redact::Secrets;

/// One model of one provider, as its provider data declares it
/// (`docs/model-routing.md`, "What a provider extension declares").
#[derive(Clone, Default)]
pub struct Endpoint {
    /// The provider's name, the first half of the model reference.
    pub provider: String,
    /// The model's durable id, used in references, events and diagnostics.
    /// The request name may differ when `wire_model` is present.
    pub model: String,
    /// The optional request name sent to the provider; absent, `model` is sent.
    pub wire_model: Option<String>,
    /// The model's base URL. The protocol appends its own path, such as
    /// `/responses`.
    pub base_url: String,
    /// The key, sent as a bearer token; `None` sends no `Authorization`.
    pub key: Option<Secret>,
    /// Headers sent on every request, in order.
    pub headers: Vec<(String, String)>,
    /// Signs each request just before it is sent, a retry included
    /// (`docs/model-routing.md`, "Signing a request"); `None` sends the
    /// request as built.
    pub signer: Option<Arc<dyn Signer>>,
    /// The compatibility flags the protocol reads.
    pub compat: Compat,
    /// The model's output token limit, `max_output_tokens` in its data. A
    /// request's own limit never exceeds it (`docs/errors.md`, "Output
    /// tokens"); `None` when the data declares none.
    pub max_output_tokens: Option<u64>,
    /// Extra request body fields, added last.
    pub extra_body: Map<String, Value>,
    /// Connect without a proxy even when the environment names one. False
    /// by default, so production behaviour is unchanged; tests set it to
    /// reach a local server directly whatever the shell names
    /// (`docs/dependencies.md`, "Proxies").
    pub direct: bool,
    /// The socket limits the call runs under: 15 seconds per address to
    /// connect, 300 seconds without a byte in either direction
    /// (`docs/model-routing.md`, "When a model call fails"). The default
    /// is the production value; tests set a short one to stall a call.
    pub limits: net::Limits,
    /// True when the model's declared `input` lacks `image`
    /// (`docs/model-routing.md`, "What a provider extension declares").
    /// A request for such a model carries no image part on any protocol;
    /// each left-out image gets one text line saying so (`docs/tools.md`,
    /// "read"). False by default, so images are sent unchanged.
    pub text_only: bool,
    /// Whether a failure's sentence about the credential advises `fiber
    /// login` (`docs/errors.md`, "The shape").
    pub login_advice: LoginAdvice,
}

impl Endpoint {
    /// The model reference, `provider/model`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    /// The model name sent on the wire, or the durable id when absent.
    pub(crate) fn request_model(&self) -> &str {
        self.wire_model.as_deref().unwrap_or(&self.model)
    }

    /// The output limit to send: the smaller of the request's limit and the
    /// model's when both are set (`docs/errors.md`, "Output tokens").
    pub fn output_limit(&self, request: Option<u64>) -> Option<u64> {
        request.into_iter().chain(self.max_output_tokens).min()
    }

    /// The secrets to redact from a logged failure: the raw key's value,
    /// cloned, and every fixed request-header value of 8 or more characters.
    /// Header values and credentials the signer supplies join per attempt in
    /// `http`.
    pub fn secrets(&self) -> Secrets {
        let mut secrets = Secrets::default();
        if let Some(key) = &self.key {
            secrets.add(key.clone());
        }
        for (name, value) in &self.headers {
            if value.chars().count() >= 8 {
                secrets.add_header(name, value);
            }
        }
        secrets
    }
}

// `Arc<dyn Signer>` has no `Debug`: a debug print names the field without
// reaching into it. A header value can hold a key, so only names print
// (`docs/code-quality.md`, "Errors").
impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("wire_model", &self.wire_model)
            .field("base_url", &self.base_url)
            .field("key", &self.key)
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| (name, "redacted"))
                    .collect::<Vec<_>>(),
            )
            .field("signer", &self.signer.as_ref().map(|_| "Signer"))
            .field("compat", &self.compat)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("extra_body", &self.extra_body)
            .field("direct", &self.direct)
            .field("limits", &self.limits)
            .field("text_only", &self.text_only)
            .field("login_advice", &self.login_advice)
            .finish()
    }
}

/// Compatibility flags (`docs/configuration.md`, "A provider's data"). A
/// flag the model's data does not declare is not set: Fiber never guesses
/// one from a URL or a provider name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Compat {
    /// `store`, sent when declared; absent, the request has no `store` key.
    pub store: Option<bool>,
    /// `openai-completions`: the output limit goes in `max_tokens`, not
    /// `max_completion_tokens`. OpenAI's `gpt-6-luna` rejects `max_tokens`
    /// (`docs/model-routing.md`, "openai-completions facts").
    pub max_tokens: bool,
    /// `openai-completions`: the level goes in `reasoning: {effort}`, as
    /// OpenRouter takes it, not in `reasoning_effort`.
    pub reasoning_object: bool,
    /// `openai-completions`: the model is Anthropic's, reached through a
    /// gateway such as OpenRouter. It takes Anthropic's `cache_control`
    /// markers on content parts, which OpenRouter passes through
    /// (`research/openai-completions-probe`), and Anthropic's strict-tool
    /// limits apply.
    pub anthropic: bool,
    /// `openai-completions`: the model is Gemini behind a gateway such as
    /// Databricks. Requests carry no `stream_options` or `prompt_cache_key`,
    /// and nullable `type` arrays are rewritten.
    pub gemini: bool,
    /// `openai-completions`: the body field that also carries the cache key,
    /// such as OpenRouter's `session_id` (`docs/prompt-cache.md`, "Cache
    /// markers and keys").
    pub cache_key_field: Option<String>,
    /// `anthropic-messages`: the thinking level goes in
    /// `thinking: {type: "enabled", budget_tokens}`, not in
    /// `thinking: {type: "adaptive"}` and `output_config: {effort}`.
    pub thinking_budget: bool,
    /// `anthropic-messages`: the adaptive thinking request asks Anthropic to
    /// return summarized thinking in reasoning blocks; budget-form requests
    /// do not use this flag.
    pub thinking_display: bool,
    /// `openai-responses`: a request with thinking on asks for a readable
    /// reasoning summary, `reasoning.summary: "auto"`.
    pub reasoning_summary: bool,
    /// `anthropic-messages`: the key goes in `authorization: Bearer`, not
    /// `x-api-key`, as the Databricks gateway's Anthropic route takes it
    /// (`docs/configuration.md`, "A provider's data").
    pub bearer: bool,
    /// `anthropic-messages`: the request carries no `strict` key on any
    /// tool. The Databricks gateway rejects `strict` even as `false` on
    /// `claude-opus-4-1`.
    pub no_strict: bool,
    /// `anthropic-messages`: the model is Claude on AWS Bedrock's Invoke
    /// API. The request goes to `<base_url>/model/<id>/invoke-with-response-stream`
    /// with `anthropic_version` in the body and no `model` or `stream`, the
    /// key goes in `authorization: Bearer`, and the reply is read in AWS
    /// event-stream framing (`docs/model-routing.md`, "Protocols and
    /// providers").
    pub bedrock_invoke: bool,
    /// `anthropic-messages`: the model is Claude on Google Vertex. The
    /// request goes to `<base_url>/models/<id>:streamRawPredict` with
    /// `anthropic_version` in the body and no `model`, and an error body
    /// wrapped in a one-element list is read as the object inside it
    /// (`docs/model-routing.md`, "Google Vertex wire facts").
    pub vertex_raw_predict: bool,
    /// `bedrock-converse`: the model takes `cachePoint` blocks, placed where
    /// Anthropic's cache markers go, each after a text block
    /// (`docs/prompt-cache.md`, "Cache markers and keys"). Absent, a
    /// request carries no marker.
    pub cache_point: bool,
    /// `bedrock-converse`: the `additionalModelRequestFields` field that
    /// carries the thinking level (`docs/model-routing.md`, "Thinking").
    /// Absent, no level is sent.
    pub reasoning_field: Option<ReasoningField>,
    /// What the route takes as `tool_choice`: `ignored`, `auto`, `none` or
    /// `forced`. Absent, the route takes `auto` only, so a caller may offer a
    /// tool but cannot force it. The reviewer does not offer its verdict tool
    /// on this route.
    pub tool_choice: Option<ToolChoiceSupport>,
}

/// The field a `bedrock-converse` model reads its thinking level from,
/// inside `additionalModelRequestFields` (`docs/model-routing.md`,
/// "Thinking").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningField {
    /// `reasoning_effort: <level>`, as gpt-oss takes it.
    ReasoningEffort,
    /// `reasoningConfig: {type: "enabled", maxReasoningEffort: <level>}`,
    /// as Nova 2 Lite takes it; at `high` no `maxTokens` is sent beside it.
    ReasoningConfig,
}

impl Compat {
    /// The flags a model's `compat` object declares. A flag that is absent,
    /// or not a boolean, is not set.
    pub fn from_data(data: &Map<String, Value>) -> Self {
        let flag = |name: &str| data.get(name).and_then(Value::as_bool);
        Self {
            store: flag("store"),
            max_tokens: flag("max_tokens").unwrap_or(false),
            reasoning_object: flag("reasoning_object").unwrap_or(false),
            anthropic: flag("anthropic").unwrap_or(false),
            gemini: flag("gemini").unwrap_or(false),
            cache_key_field: data
                .get("cache_key_field")
                .and_then(Value::as_str)
                .map(str::to_owned),
            thinking_budget: flag("thinking_budget").unwrap_or(false),
            thinking_display: flag("thinking_display").unwrap_or(false),
            reasoning_summary: flag("reasoning_summary").unwrap_or(false),
            bearer: flag("bearer").unwrap_or(false),
            no_strict: flag("no_strict").unwrap_or(false),
            bedrock_invoke: flag("bedrock_invoke").unwrap_or(false),
            vertex_raw_predict: flag("vertex_raw_predict").unwrap_or(false),
            cache_point: flag("cache_point").unwrap_or(false),
            reasoning_field: match data.get("reasoning_field").and_then(Value::as_str) {
                Some("reasoning_effort") => Some(ReasoningField::ReasoningEffort),
                Some("reasoningConfig") => Some(ReasoningField::ReasoningConfig),
                Some(_) | None => None,
            },
            tool_choice: match data.get("tool_choice").and_then(Value::as_str) {
                Some("ignored") => Some(ToolChoiceSupport::Ignored),
                Some("auto") => Some(ToolChoiceSupport::AutoOnly),
                Some("none") => Some(ToolChoiceSupport::AutoOrNone),
                Some("forced") => Some(ToolChoiceSupport::Forced),
                Some(_) | None => None,
            },
        }
    }

    /// The declared `tool_choice`, or `auto` only when the model declares
    /// none.
    pub fn tool_choice_support(&self) -> ToolChoiceSupport {
        self.tool_choice.unwrap_or(ToolChoiceSupport::AutoOnly)
    }
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod endpoint_tests;

#[cfg(test)]
#[path = "error_tests.rs"]
mod error_tests;
