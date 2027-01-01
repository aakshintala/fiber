//! One first-party provider file and the fields `cargo xtask models-dev`
//! keeps by hand for it, so a rerun reproduces the file exactly
//! (`docs/model-routing.md`, "What a provider extension declares").

mod bedrock;

use bedrock::BEDROCK;

/// How a package's models get their protocol.
pub(crate) enum ProtocolRule {
    /// Every model speaks this protocol.
    Fixed(&'static str),
    /// The protocol comes from models.dev's `provider.npm` field.
    ByNpm,
}

/// One first-party provider file and its hand-kept fields
/// (`docs/model-routing.md`, "What a provider extension declares"): the
/// provider-level fields, and the layers merged into each model after the
/// derived ones, with a later key replacing an earlier one.
pub(crate) struct Package {
    /// The file the generator writes, from the repository root.
    pub(crate) path: &'static str,
    /// The models.dev key its models come from.
    pub(crate) source: &'static str,
    /// A JSON object holding every provider-level field but `models`.
    pub(crate) provider: &'static str,
    /// How a model's protocol is decided.
    pub(crate) protocol: ProtocolRule,
    /// The base URL every model declares.
    pub(crate) base_url: &'static str,
    /// Whether a model with `status == "deprecated"` is left out.
    pub(crate) drop_deprecated: bool,
    /// Ids models.dev lists that the vendor rejects, or that no probe
    /// reaches: each skipped gateway id names its blocking probe under
    /// research/opencode-thinking/.
    pub(crate) skip: &'static [&'static str],
    /// Ids kept from models.dev: empty keeps every model, non-empty
    /// keeps just these ids and drops the rest silently. An id matching
    /// no generated model is an error, like a stale table entry.
    pub(crate) only: &'static [&'static str],
    /// A model's protocol, replacing the rule's, as `(id, protocol)`.
    pub(crate) protocol_overrides: &'static [(&'static str, &'static str)],
    /// A JSON object merged into every model.
    pub(crate) every_model: &'static str,
    /// A JSON object merged into each model on a protocol, as
    /// `(protocol, object)`.
    pub(crate) by_protocol: &'static [(&'static str, &'static str)],
    /// A JSON object merged into one model, as `(id, object)`.
    pub(crate) by_model: &'static [(&'static str, &'static str)],
    /// A model's thinking levels and default, as `(id, levels, default)`:
    /// merged after `by_model`, so it replaces a `by_model` layer naming
    /// the same keys. Every level is a thinking-vocabulary name (`off`,
    /// `minimal`, `low`, `medium`, `high`, `xhigh`, `max`); a `None`
    /// default leaves the vendor default in force by sending no level.
    /// An empty `levels` with no default means the model takes no level.
    /// A gateway (`opencode-go`, `opencode-zen`) model whose id no row
    /// here names takes the row of the direct-vendor package listing the
    /// same id exactly, else the levels models.dev's `reasoning_options`
    /// advertise.
    pub(crate) thinking: &'static [(&'static str, &'static [&'static str], Option<&'static str>)],
}

/// The level sets the thinking tables share, each in vocabulary order.
const OFF_LOW_MEDIUM_HIGH_MAX: &[&str] = &["off", "low", "medium", "high", "max"];
const OFF_LOW_MEDIUM_HIGH_XHIGH_MAX: &[&str] = &["off", "low", "medium", "high", "xhigh", "max"];
const OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX: &[&str] =
    &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const OFF_LOW_MEDIUM_HIGH: &[&str] = &["off", "low", "medium", "high"];
const OFF_LOW_HIGH_MAX: &[&str] = &["off", "low", "high", "max"];
const OFF_HIGH: &[&str] = &["off", "high"];
const OFF_LOW_HIGH: &[&str] = &["off", "low", "high"];
/// No thinking level: the model takes none that could be shown, so Fiber
/// never sends a level. Cited by the record that shows why.
const NO_LEVELS: &[&str] = &[];
const OFF_LOW_MEDIUM_HIGH_XHIGH: &[&str] = &["off", "low", "medium", "high", "xhigh"];
const MINIMAL_LOW_MEDIUM_HIGH: &[&str] = &["minimal", "low", "medium", "high"];
const MINIMAL_LOW_MEDIUM_HIGH_XHIGH: &[&str] = &["minimal", "low", "medium", "high", "xhigh"];
const MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX: &[&str] =
    &["minimal", "low", "medium", "high", "xhigh", "max"];
const MINIMAL_HIGH: &[&str] = &["minimal", "high"];
const LOW_MEDIUM_HIGH: &[&str] = &["low", "medium", "high"];
const LOW_HIGH_MAX: &[&str] = &["low", "high", "max"];
const LOW_MEDIUM_HIGH_XHIGH: &[&str] = &["low", "medium", "high", "xhigh"];
const LOW_MEDIUM_HIGH_XHIGH_MAX: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const LOW_MEDIUM_HIGH_MAX: &[&str] = &["low", "medium", "high", "max"];
const OFF_MINIMAL_LOW_MEDIUM_HIGH_MAX: &[&str] =
    &["off", "minimal", "low", "medium", "high", "max"];
const MEDIUM_HIGH_XHIGH: &[&str] = &["medium", "high", "xhigh"];
const MAX_ONLY: &[&str] = &["max"];
const OFF_MINIMAL_LOW_MEDIUM_HIGH: &[&str] = &["off", "minimal", "low", "medium", "high"];

/// Anthropic's adaptive models return summarized reasoning blocks.
const THINKING_DISPLAY: &str = r#"{"compat":{"thinking_display":true}}"#;
/// Anthropic's deferred adaptive models return summarized reasoning blocks.
const DEFERRED_THINKING_DISPLAY: &str =
    r#"{"compat":{"thinking_display":true},"deferred_tools":true}"#;

/// The compat layer for Codex's probed forced-choice model.
const CODEX_FORCED_TOOL_CHOICE: &str =
    r#"{"compat":{"cache_key_header":"session_id","store":false,"tool_choice":"forced"}}"#;

/// The compat layer for OpenCode Go's probed completions models.
const OPENCODE_GO_FORCED_TOOL_CHOICE: &str = r#"{"compat":{"cache_key_header":"x-opencode-session","max_tokens":true,"store":false,"tool_choice":"forced"}}"#;

/// The compat layer of a probed Anthropic model that takes a token budget.
const THINKING_BUDGET_DEFERRED: &str =
    r#"{"compat":{"thinking_budget":true},"deferred_tools":true}"#;

/// Anthropic's models, all on `anthropic-messages` with its search tool.
const ANTHROPIC: Package = Package {
    path: "providers/anthropic/providers/anthropic.json",
    source: "anthropic",
    provider: r#"{"credential":{"env":"ANTHROPIC_API_KEY"},"name":"anthropic","recommended":["claude-fable-5-2","claude-opus-5-5","claude-sonnet-5-5","claude-haiku-5-5"],"reviewer_model":"claude-sonnet-5-5"}"#,
    protocol: ProtocolRule::Fixed("anthropic-messages"),
    base_url: "https://api.anthropic.com/v1",
    drop_deprecated: true,
    skip: &[],
    only: &[],
    protocol_overrides: &[],
    every_model: r#"{}"#,
    by_protocol: &[(
        "anthropic-messages",
        r#"{"web_search":"web_search_20250305"}"#,
    )],
    by_model: &[
        ("claude-haiku-4-5", THINKING_BUDGET_DEFERRED),
        ("claude-haiku-4-5-20251001", THINKING_BUDGET_DEFERRED),
        ("claude-opus-4-5", THINKING_BUDGET_DEFERRED),
        ("claude-opus-4-5-20251101", THINKING_BUDGET_DEFERRED),
        ("claude-fable-5", DEFERRED_THINKING_DISPLAY),
        ("claude-fable-5-1", DEFERRED_THINKING_DISPLAY),
        ("claude-fable-5-2", DEFERRED_THINKING_DISPLAY),
        ("claude-haiku-5-5", DEFERRED_THINKING_DISPLAY),
        ("claude-opus-4-6", DEFERRED_THINKING_DISPLAY),
        ("claude-opus-4-7", DEFERRED_THINKING_DISPLAY),
        ("claude-opus-4-8", DEFERRED_THINKING_DISPLAY),
        ("claude-opus-5", THINKING_DISPLAY),
        ("claude-opus-5-5", DEFERRED_THINKING_DISPLAY),
        ("claude-opus-5-6", DEFERRED_THINKING_DISPLAY),
        ("claude-sonnet-4-6", DEFERRED_THINKING_DISPLAY),
        ("claude-sonnet-5", DEFERRED_THINKING_DISPLAY),
        ("claude-sonnet-5-5", DEFERRED_THINKING_DISPLAY),
        ("claude-sonnet-5-6", DEFERRED_THINKING_DISPLAY),
    ],
    thinking: &[
        ("claude-fable-5", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-fable-5-1", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-fable-5-2", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-opus-4-6", OFF_LOW_MEDIUM_HIGH_MAX, None),
        ("claude-opus-4-7", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-opus-4-8", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-opus-5", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-haiku-5-5", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-opus-5-5", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-opus-5-6", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-sonnet-4-6", OFF_LOW_MEDIUM_HIGH_MAX, None),
        ("claude-sonnet-5", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-sonnet-5-5", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-sonnet-5-6", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-haiku-4-5", OFF_MINIMAL_LOW_MEDIUM_HIGH, None),
        (
            "claude-haiku-4-5-20251001",
            OFF_MINIMAL_LOW_MEDIUM_HIGH,
            None,
        ),
        ("claude-opus-4-5", OFF_MINIMAL_LOW_MEDIUM_HIGH, None),
        (
            "claude-opus-4-5-20251101",
            OFF_MINIMAL_LOW_MEDIUM_HIGH,
            None,
        ),
    ],
};

/// The hosted search the probed Gemini models accept (October 9, 2026); a
/// model not probed declares none.
const GOOGLE_SEARCH: &str = r#"{"web_search":"google_search"}"#;

/// Gemini's models, all on `google-generative-ai`.
const GEMINI: Package = Package {
    path: "providers/gemini/providers/gemini.json",
    source: "google",
    provider: r#"{"credential":{"env":"GEMINI_API_KEY"},"name":"gemini","recommended":["gemini-3.8-flash","gemini-3.1-pro-preview","gemini-3.5-flash-lite"],"reviewer_model":"gemini-3.8-flash"}"#,
    protocol: ProtocolRule::Fixed("google-generative-ai"),
    base_url: "https://generativelanguage.googleapis.com/v1beta",
    drop_deprecated: true,
    skip: &[],
    only: &[],
    protocol_overrides: &[],
    every_model: r#"{}"#,
    by_protocol: &[],
    by_model: &[
        ("gemini-3.1-flash-lite", GOOGLE_SEARCH),
        ("gemini-3.1-pro-preview", GOOGLE_SEARCH),
        ("gemini-3.1-pro-preview-customtools", GOOGLE_SEARCH),
        ("gemini-3.5-flash", GOOGLE_SEARCH),
        ("gemini-3.5-flash-lite", GOOGLE_SEARCH),
        ("gemini-3.6-flash", GOOGLE_SEARCH),
        ("gemini-3.7-flash", GOOGLE_SEARCH),
        ("gemini-3.8-flash", GOOGLE_SEARCH),
        ("gemini-3-flash-preview", GOOGLE_SEARCH),
        ("gemini-flash-latest", GOOGLE_SEARCH),
        ("gemini-flash-lite-latest", GOOGLE_SEARCH),
        ("gemma-4-26b-a4b-it", GOOGLE_SEARCH),
        ("gemma-4-31b-it", GOOGLE_SEARCH),
    ],
    thinking: &[
        ("gemini-3-flash-preview", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-3.1-flash-lite", MINIMAL_LOW_MEDIUM_HIGH, None),
        (
            "gemini-3.1-flash-live-preview",
            MINIMAL_LOW_MEDIUM_HIGH,
            None,
        ),
        ("gemini-3.1-pro-preview", LOW_MEDIUM_HIGH, None),
        ("gemini-3.1-pro-preview-customtools", LOW_MEDIUM_HIGH, None),
        ("gemini-3.5-flash", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-3.5-flash-lite", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-3.6-flash", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-3.7-flash", LOW_MEDIUM_HIGH, None),
        ("gemini-3.8-flash", LOW_MEDIUM_HIGH, None),
        // https://ai.google.dev/gemini-api/docs/thinking (Gemini API
        // thinking-level table, fetched 2026-12-15): `low`, `medium`
        // and `high` for carbon, which defaults to `medium`;
        // `low` through `xhigh` for hydrogen, which defaults to `high`.
        ("gemini-4-carbon", LOW_MEDIUM_HIGH, Some("medium")),
        ("gemini-4-hydrogen", LOW_MEDIUM_HIGH_XHIGH, Some("high")),
        ("gemini-flash-latest", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-flash-lite-latest", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemma-4-26b-a4b-it", MINIMAL_HIGH, None),
        ("gemma-4-31b-it", MINIMAL_HIGH, None),
    ],
};

/// The hosted search the probed OpenAI models accept (October 16, 2026);
/// a refused model declares none.
const OPENAI_SEARCH: &str = r#"{"web_search":"web_search"}"#;

/// The hosted search of a probed OpenAI model: search stays, deferral works.
const OPENAI_SEARCH_DEFERRED: &str = r#"{"web_search":"web_search","deferred_tools":true}"#;

/// OpenAI's models, all on `openai-responses` with `store: false`.
const OPENAI: Package = Package {
    path: "providers/openai/providers/openai.json",
    source: "openai",
    provider: r#"{"credential":{"env":"OPENAI_API_KEY"},"name":"openai","recommended":["gpt-6-luna","gpt-6-sol","gpt-6-astra","gpt-6.3-astra"],"reviewer_model":"gpt-6-luna"}"#,
    protocol: ProtocolRule::Fixed("openai-responses"),
    base_url: "https://api.openai.com/v1",
    drop_deprecated: true,
    skip: &["gpt-5.6"],
    only: &[],
    protocol_overrides: &[],
    every_model: r#"{"compat":{"store":false}}"#,
    by_protocol: &[],
    by_model: &[
        ("gpt-4.1", OPENAI_SEARCH),
        ("gpt-4.1-mini", OPENAI_SEARCH),
        ("gpt-4o", OPENAI_SEARCH),
        ("gpt-4o-2024-08-06", OPENAI_SEARCH),
        ("gpt-4o-2024-11-20", OPENAI_SEARCH),
        ("gpt-4o-mini", OPENAI_SEARCH),
        ("gpt-5.1", OPENAI_SEARCH),
        ("gpt-5.2", OPENAI_SEARCH),
        ("gpt-5.2-pro", OPENAI_SEARCH),
        ("gpt-5.3-codex", OPENAI_SEARCH),
        ("gpt-5.4", OPENAI_SEARCH_DEFERRED),
        ("gpt-5.4-mini", OPENAI_SEARCH_DEFERRED),
        ("gpt-5.4-nano", OPENAI_SEARCH),
        ("gpt-5.4-pro", OPENAI_SEARCH),
        ("gpt-5.5", OPENAI_SEARCH_DEFERRED),
        ("gpt-5.5-pro", OPENAI_SEARCH),
        ("gpt-5.6-luna", OPENAI_SEARCH_DEFERRED),
        ("gpt-5.6-sol", OPENAI_SEARCH_DEFERRED),
        ("gpt-5.6-terra", OPENAI_SEARCH_DEFERRED),
        ("gpt-6-astra", OPENAI_SEARCH),
        ("gpt-6-luna", OPENAI_SEARCH_DEFERRED),
        ("gpt-6-sol", OPENAI_SEARCH_DEFERRED),
        ("gpt-6.1-sol", OPENAI_SEARCH),
    ],
    thinking: &[
        ("gpt-5.1", OFF_LOW_MEDIUM_HIGH, None),
        ("gpt-5.2", OFF_LOW_MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.2-pro", MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.3-codex", OFF_LOW_MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.4", OFF_LOW_MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.4-mini", OFF_LOW_MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.4-nano", OFF_LOW_MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.4-pro", MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.5", OFF_LOW_MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.5-pro", MEDIUM_HIGH_XHIGH, None),
        ("gpt-5.6-luna", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("gpt-5.6-sol", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("gpt-5.6-terra", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("gpt-6-astra", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("gpt-6-luna", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("gpt-6-sol", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("gpt-6.1-sol", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://developers.openai.com/api/docs/models/gpt-6.1-terra
        // (fetched 2026-12-15): `reasoning.effort` supports `none`,
        // `low`, `medium` (default), `high`, `xhigh` and `max`.
        (
            "gpt-6.1-terra",
            OFF_LOW_MEDIUM_HIGH_XHIGH_MAX,
            Some("medium"),
        ),
        ("gpt-6.2-astra", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
        (
            "gpt-6.2-astra-healthcare",
            LOW_MEDIUM_HIGH_XHIGH_MAX,
            Some("low"),
        ),
        ("gpt-6.2-sol", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
        (
            "gpt-6.2-sol-healthcare",
            LOW_MEDIUM_HIGH_XHIGH_MAX,
            Some("low"),
        ),
        ("gpt-6.3-astra", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
        (
            "gpt-daybreak-blue-latest",
            OFF_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        (
            "gpt-daybreak-red-latest",
            OFF_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
    ],
};

/// Codex's subscription models from models.dev's `openai` source, all on
/// `openai-responses` with the session cache-key header. The table pins the
/// windows OpenAI's Codex client sets for the ChatGPT backend, rather than the
/// OpenAI API windows listed by models.dev.
const CODEX: Package = Package {
    path: "providers/codex/providers/codex.json",
    source: "openai",
    provider: r#"{"headers":{"originator":"fiber"},"login":"browser","name":"codex","recommended":["gpt-6-luna","gpt-6-sol","gpt-6-astra","gpt-6.3-astra"],"reviewer_model":"gpt-6-luna"}"#,
    protocol: ProtocolRule::Fixed("openai-responses"),
    base_url: "https://chatgpt.com/backend-api/codex",
    drop_deprecated: true,
    skip: &[],
    only: &[
        "gpt-6-astra",
        "gpt-6-luna",
        "gpt-6-sol",
        "gpt-6.1-sol",
        "gpt-6.1-terra",
        "gpt-6.2-astra",
        "gpt-6.2-sol",
        "gpt-6.3-astra",
    ],
    protocol_overrides: &[],
    every_model: r#"{"compat":{"cache_key_header":"session_id","store":false},"context_window":272000,"subscription":true}"#,
    by_protocol: &[],
    by_model: &[
        // openai/codex@f8cc658d4616, codex-rs/models-manager/models.json.
        ("gpt-6.1-sol", r#"{"context_window":500000}"#),
        ("gpt-6.1-terra", r#"{"context_window":500000}"#),
        ("gpt-6.2-sol", r#"{"context_window":500000}"#),
        // research/codex-responses-probe/raw/f-toolchoice-required.json.
        ("gpt-6-luna", CODEX_FORCED_TOOL_CHOICE),
    ],
    thinking: &[
        ("gpt-6.1-sol", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
        ("gpt-6-sol", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("medium")),
        ("gpt-6-astra", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
        ("gpt-6-luna", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("medium")),
        ("gpt-6.1-terra", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
        ("gpt-6.2-astra", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
        ("gpt-6.2-sol", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
        ("gpt-6.3-astra", LOW_MEDIUM_HIGH_XHIGH_MAX, Some("low")),
    ],
};

/// Meta's models, all on `openai-responses` with its search tool.
const MUSE: Package = Package {
    path: "providers/muse/providers/muse.json",
    source: "meta",
    provider: r#"{"credential":{"env":"META_API_KEY"},"name":"muse","recommended":["muse-spark-1.3","muse-ember-1.1","muse-wonder-1.0"],"reviewer_model":"muse-spark-1.3"}"#,
    protocol: ProtocolRule::Fixed("openai-responses"),
    base_url: "https://api.meta.ai/v1",
    drop_deprecated: true,
    skip: &[],
    only: &[],
    protocol_overrides: &[],
    every_model: r#"{}"#,
    by_protocol: &[(
        "openai-responses",
        r#"{"extra_body":{"include":["reasoning.encrypted_content","web_search_call.results"]},"web_search":"web_search"}"#,
    )],
    by_model: &[],
    thinking: &[
        ("muse-spark-1.3", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("muse-ember-1.0", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("muse-wonder-1.0", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
    ],
};

/// The cache-key header every OpenCode model sends.
const OPENCODE_SESSION: &str = r#"{"compat":{"cache_key_header":"x-opencode-session"}}"#;
/// The same, plus the token-limit field for `openai-completions` models.
const OPENCODE_COMPLETIONS: &str =
    r#"{"compat":{"cache_key_header":"x-opencode-session","max_tokens":true}}"#;
/// The Go `openai-responses` layer: the header plus `store: false`, since
/// a table layer replaces the whole `compat` object rather than
/// deep-merging it.
const OPENCODE_GO_RESPONSES: &str =
    r#"{"compat":{"cache_key_header":"x-opencode-session","store":false}}"#;
/// The Go `openai-completions` layer: the header, the token-limit field,
/// and `store: false`.
const OPENCODE_GO_COMPLETIONS: &str =
    r#"{"compat":{"cache_key_header":"x-opencode-session","max_tokens":true,"store":false}}"#;
/// A gateway Claude model on a legacy budget tier: the budget flag beside
/// the gateway cache-key header, since a table layer replaces the whole
/// `compat` object rather than deep-merging it.
const GATEWAY_THINKING_BUDGET: &str =
    r#"{"compat":{"cache_key_header":"x-opencode-session","thinking_budget":true}}"#;

/// OpenCode Go: a subscription, priced at the API rates.
const OPENCODE_GO: Package = Package {
    path: "providers/opencode/providers/opencode-go.json",
    source: "opencode-go",
    provider: r#"{"credential":{"env":"OPENCODE_API_KEY"},"credential_name":"opencode","name":"opencode-go","recommended":["gpt-6-luna","claude-haiku-5-5","deepseek-v4-pro","glm-5.4"]}"#,
    protocol: ProtocolRule::ByNpm,
    base_url: "https://opencode.ai/zen/go/v1",
    drop_deprecated: true,
    skip: &[
        // Free OpenCode models: served for OpenCode's own harness only, so Fiber doesn't list them (owner, #5103).
        "hungerg-free",
        // Unprobed: reasoning per models.dev, levels unknown.
        "longcat-2.5",
        // Free OpenCode models: served for OpenCode's own harness only, so Fiber doesn't list them (owner, #5103).
        "hy4-flash-free",
        // Unprobed: reasoning per models.dev, levels unknown.
        "qwen4-max",
    ],
    only: &[],
    // No overrides: minimax-m2.7 speaks anthropic-messages on this route
    // (raw/go-minimax-m2.7.json 200s every level there, while
    // raw/go-minimax-m2.7-completions.json answers ModelProtocolUnsupported),
    // which ByNpm already gives it from its `@ai-sdk/anthropic` npm field.
    protocol_overrides: &[],
    every_model: r#"{"subscription":true}"#,
    by_protocol: &[
        // x-api-key alone authenticates Go's /v1/messages
        // (research/opencode-xapikey-probe).
        ("anthropic-messages", OPENCODE_SESSION),
        ("openai-completions", OPENCODE_GO_COMPLETIONS),
        ("openai-responses", OPENCODE_GO_RESPONSES),
        ("google-generative-ai", OPENCODE_SESSION),
    ],
    by_model: &[
        // research/reviewer-verdict-tool/raw/deepseek-v4.1-flash.json.
        (
            "deepseek-v4.1-flash",
            r#"{"compat":{"cache_key_header":"x-opencode-session","max_tokens":true,"store":false,"tool_choice":"forced"},"reviewer_history_cutting":true}"#,
        ),
        // research/reviewer-verdict-tool/raw/glm-5.3-flash.json.
        ("glm-5.3-flash", OPENCODE_GO_FORCED_TOOL_CHOICE),
    ],
    thinking: &[
        // https://models.dev/api.json (fetched 2026-12-02): reasoning
        // options for this unprobed id are low through max.
        ("beam-contributor", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-beam-free.json (low through
        // max 200; off and minimal are rejected as unsupported) and
        // models.dev's effort values for this id.
        ("beam-free", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-deepseek-v4-pro.json (every
        // level 200s).
        (
            "deepseek-v4-pro",
            OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        // research/opencode-thinking/raw/go-deepseek-v4.1-flash.json
        // (every level 200s).
        (
            "deepseek-v4.1-flash",
            OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        // https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/guides/gemini-4-argon:
        // thinking levels LOW, MEDIUM (default) and HIGH; models.dev
        // names the same three for this id.
        ("gemini-4-argon", LOW_MEDIUM_HIGH, None),
        // research/opencode-thinking/raw/go-glm-5.2.json (`off` is
        // rejected: a thinking-only model).
        ("glm-5.2", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-glm-5.3.json (reasoning tokens
        // move with the level).
        ("glm-5.3", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://models.dev/api.json (fetched 2026-12-04): reasoning
        // options for this unprobed id are low, high and max.
        ("glm-5.4", LOW_HIGH_MAX, None),
        // research/opencode-thinking/raw/go-glm-5.3-flash.json
        ("glm-5.3-flash", OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://docs.x.ai/developers/model-capabilities/text/reasoning:
        // `reasoning.effort` takes low, medium, high and xhigh (4.6 and
        // later); reasoning cannot be disabled, so no `off`.
        ("grok-4.7", LOW_MEDIUM_HIGH_XHIGH, None),
        // research/opencode-thinking/raw/go-hy3.json
        ("hy3", OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // models.dev names effort values none and high for this id.
        ("hy4", OFF_HIGH, None),
        // https://models.dev/api.json (fetched 2026-12-02): reasoning
        // options for this unprobed id are none and high.
        ("hy4-flash", OFF_HIGH, None),
        // research/opencode-thinking/raw/go-hy4-preview.json
        ("hy4-preview", OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-iceman-contributor-free.json:
        // the route enumerates low, medium, high and xhigh as the
        // supported values (max 400s).
        ("iceman-contributor-free", LOW_MEDIUM_HIGH_XHIGH, None),
        // https://platform.moonshot.ai/docs/guide/use-reasoning-effort:
        // K3 configures reasoning effort with top-level `reasoning_effort`,
        // supporting low, high and max with a max default.
        ("kimi-k3", LOW_HIGH_MAX, None),
        // https://platform.moonshot.ai/docs/guide/use-reasoning-effort:
        // K3.1 Pro configures reasoning effort with top-level
        // `reasoning_effort`, supporting low, high and max with a max
        // default; models.dev names the same three for this id.
        ("kimi-k3.1-pro", LOW_HIGH_MAX, None),
        // research/opencode-thinking/raw/go-longcat-2.0.json
        ("longcat-2.0", OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-longcat-2.5-free.json (every
        // level 200s, as on longcat-2.0 and longcat-2.5-preview-free).
        (
            "longcat-2.5-free",
            OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        // research/opencode-thinking/raw/go-mimo-v2.5.json
        ("mimo-v2.5", OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-mimo-v2.5-pro.json: upstream
        // enumerates none, low, medium, high (plus max, accepted).
        ("mimo-v2.5-pro", OFF_LOW_MEDIUM_HIGH_MAX, None),
        // research/opencode-thinking/raw/go-mimo-v2.6-flash.json
        ("mimo-v2.6-flash", OFF_LOW_MEDIUM_HIGH_MAX, None),
        // research/opencode-thinking/raw/go-mimo-v2.6-pro.json
        ("mimo-v2.6-pro", OFF_LOW_MEDIUM_HIGH_MAX, None),
        // research/opencode-thinking/raw/go-minimax-m3.json
        ("minimax-m3", OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://models.dev/api.json (fetched 2026-12-04): reasoning
        // options for this unprobed id are low, medium, high, xhigh and max.
        ("minimax-m4", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://platform.minimax.io/docs/guides/text-generation: effort
        // accepts low, medium, high, xhigh and max (thinking cannot be
        // disabled); models.dev names the same five for this id.
        ("minimax-m3.1-flash", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://models.dev/api.json (fetched 2026-12-09): reasoning
        // options are minimal, low, medium, high, xhigh and max.
        (
            "muse-ember-1.1-free",
            MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        // research/opencode-thinking/raw/go-muse-spark-1.2-contributor.json:
        // the route enumerates minimal through xhigh.
        (
            "muse-spark-1.2-contributor",
            MINIMAL_LOW_MEDIUM_HIGH_XHIGH,
            None,
        ),
        // research/opencode-thinking/raw/go-qwen3.7-plus.json
        ("qwen3.7-plus", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-qwen3.8-flash.json
        ("qwen3.8-flash", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-qwen3.8-max.json
        ("qwen3.8-max", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://models.dev/api.json (fetched 2026-12-06): reasoning
        // options for this unprobed id are low, high and max.
        ("subq-savant-1.4-free", LOW_HIGH_MAX, None),
        // https://models.dev/api.json (fetched 2026-12-02): this OpenCode
        // Go entry has no reasoning options, so Fiber sends no level.
        ("step-5", NO_LEVELS, None),
        // https://platform.stepfun.ai/docs/en/guides/models/step-5-preview:
        // reasoning effort supports low, medium and high; models.dev names
        // the same three for this id.
        ("step-5-preview", LOW_MEDIUM_HIGH, None),
    ],
};

/// OpenCode Zen: billed per token. Its Gemini models are kept: one request
/// to each of two answered 200 (research/opencode-zen-gemini-probe).
const OPENCODE_ZEN: Package = Package {
    path: "providers/opencode/providers/opencode-zen.json",
    source: "opencode",
    provider: r#"{"credential":{"env":"OPENCODE_API_KEY"},"credential_name":"opencode","name":"opencode-zen","recommended":["muse-spark-1.3","claude-opus-5-5","gpt-6-luna","gemini-3.8-flash"],"reviewer_model":"muse-spark-1.3"}"#,
    protocol: ProtocolRule::ByNpm,
    base_url: "https://opencode.ai/zen/v1",
    drop_deprecated: true,
    skip: &[
        // FreeTierError outside OpenCode
        // (research/opencode-thinking/raw/zen-big-pickle.json).
        "big-pickle",
        // Endpoint is unavailable on Zen; the Go row cites the same-model
        // Go probe (research/opencode-thinking/raw/zen-deepseek-v4-flash-vision-exp.json).
        "deepseek-v4-flash-vision-exp",
        // The route retired this model
        // (research/opencode-thinking/raw/zen-exo-free.json).
        "exo-free",
        // Model is unavailable on Go; FreeUsageLimitError on Zen
        // (research/opencode-thinking/raw/go-iceman-free.json and
        // raw/zen-iceman-free.json).
        "iceman-free",
        // Endpoint is unavailable on Zen, unavailable on Go
        // (research/opencode-thinking/raw/zen-kimi-k2.5.json and
        // raw/go-kimi-k2.5.json).
        "kimi-k2.5",
        // Upstream reports these models unavailable
        // (research/opencode-thinking/raw/zen-ling-3.0-flash-fin-free.json
        // and raw/zen-ling-3.1-flash-free.json).
        "ling-3.0-flash-fin-free",
        "ling-3.1-flash-free",
        // FreeTierError outside OpenCode; the Go row cites the same-model
        // Go probe
        // (research/opencode-thinking/raw/zen-longcat-2.5-preview-free.json).
        "longcat-2.5-preview-free",
        // FreeTierError outside OpenCode
        // (research/opencode-thinking/raw/zen-mimo-v2.6-flash-free.json).
        "mimo-v2.6-flash-free",
        // FreeTierError outside OpenCode
        // (research/opencode-thinking/raw/zen-muse-spark-1.3-contributor-free.json).
        "muse-spark-1.3-contributor-free",
        // FreeTierError outside OpenCode
        // (research/opencode-thinking/raw/zen-nemotron-3-ultra-free.json
        // and raw/zen-nemotron-3.5-lightning-free.json).
        "nemotron-3-ultra-free",
        "nemotron-3.5-lightning-free",
        // FreeTierError outside OpenCode
        // (research/opencode-thinking/raw/zen-space-bunny-free.json).
        "space-bunny-free",
        // FreeTierError outside OpenCode; the Go row cites the same-model
        // Go probe
        // (research/opencode-thinking/raw/zen-step-5-preview-free.json).
        "step-5-preview-free",
        // Unprobed: reasoning per models.dev, levels unknown.
        "gemini-4-neon",
        // Unprobed: reasoning per models.dev, levels unknown.
        "gpt-6.2-astra",
        // Unprobed: reasoning per models.dev, levels unknown.
        "gpt-6.2-sol",
        // Free OpenCode models: served for OpenCode's own harness only, so Fiber doesn't list them (owner, #5103).
        "hy4-flash-free",
        // Unprobed: reasoning per models.dev, levels unknown.
        "kimi-k3.1-pro",
        // Free OpenCode models: served for OpenCode's own harness only, so Fiber doesn't list them (owner, #5103).
        "seaglass-alpha-free",
        // Free OpenCode models: served for OpenCode's own harness only, so Fiber doesn't list them (owner, #5103).
        "tidepool-alpha-free",
    ],
    only: &[],
    protocol_overrides: &[],
    every_model: r#"{}"#,
    by_protocol: &[
        // provisional: x-api-key-only auth is unprobed on OpenCode;
        // research/opencode-probe/probe.py sent Authorization and x-api-key together.
        ("anthropic-messages", OPENCODE_SESSION),
        ("openai-completions", OPENCODE_COMPLETIONS),
        ("openai-responses", OPENCODE_SESSION),
        ("google-generative-ai", OPENCODE_SESSION),
    ],
    by_model: &[
        (
            "deepseek-v4.1-flash",
            r#"{"reviewer_history_cutting":true}"#,
        ),
        (
            "gpt-6.1-sol",
            r#"{"extra_body":{"include":["reasoning.encrypted_content","web_search_call.action.sources"]},"web_search":"web_search"}"#,
        ),
        // Each inherits a legacy Claude budget-tier row (off, minimal, low,
        // medium, high), so it takes the token budget instead of adaptive
        // thinking (`docs/model-routing.md`, "Thinking").
        ("claude-haiku-4-5", GATEWAY_THINKING_BUDGET),
        ("claude-opus-4-5", GATEWAY_THINKING_BUDGET),
        ("claude-sonnet-4-5", GATEWAY_THINKING_BUDGET),
    ],
    thinking: &[
        // https://models.dev/api.json (fetched 2026-12-08): reasoning
        // options for this unprobed id are low, medium, high, xhigh and max.
        ("amazon-ergo-1.0", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/go-beam-free.json (low through
        // max 200); Zen answers FreeUsageLimitError
        // (research/opencode-thinking/raw/zen-beam-free.json); models.dev
        // names the same five for this id.
        ("beam-free", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://ngrok.com/changelog/ai-gateway-claude-fable-5-2: adaptive
        // thinking is always on; effort sets low, medium, high, xhigh or
        // max; models.dev names the same five for this id.
        ("claude-fable-5-2", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        ("claude-sonnet-4-5", OFF_MINIMAL_LOW_MEDIUM_HIGH, None),
        // research/opencode-thinking/raw/zen-deepseek-v4-pro.json (every
        // level 200s).
        (
            "deepseek-v4-pro",
            OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        // research/opencode-thinking/raw/zen-deepseek-v4.1-flash.json
        (
            "deepseek-v4.1-flash",
            OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        // https://docs.anyfast.ai/guides/model-api/deepseek/deepseek-v4-1-flash:
        // reasoning_effort takes none, low, high and max; models.dev names
        // effort values low, high and max for this id.
        ("deepseek-v4.1-flash-free", OFF_LOW_HIGH_MAX, None),
        // https://models.dev/api.json (fetched 2026-12-08): reasoning
        // options for this unprobed id are low, high and max.
        ("deepseek-v4.1-flash-ultra-fast", LOW_HIGH_MAX, None),
        // https://docs.recursive.com/guides/coding-agents: leave reasoning
        // effort out, since Flint always reasons, so Fiber sends no level.
        ("flint-40b-free", NO_LEVELS, None),
        // https://models.dev/api.json (fetched 2026-12-28): no reasoning
        // options, so Fiber sends no level. A row, unlike other new free
        // models (owner, P-19598).
        ("flint-v1.1-free", NO_LEVELS, None),
        // research/opencode-thinking/raw/zen-gemini-3-flash.json (every
        // level but xhigh 200s; xhigh 400s as an invalid thinking level).
        ("gemini-3-flash", OFF_MINIMAL_LOW_MEDIUM_HIGH_MAX, None),
        // research/opencode-thinking/raw/zen-gemini-3.1-pro.json (low,
        // medium, high and max 200; off, minimal and xhigh 400).
        ("gemini-3.1-pro", LOW_MEDIUM_HIGH_MAX, None),
        // https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/guides/gemini-4-argon:
        // thinking levels LOW, MEDIUM (default) and HIGH; models.dev
        // names the same three for this id.
        ("gemini-4-argon", LOW_MEDIUM_HIGH, None),
        // https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/guides/gemini-4-carbon:
        // thinking levels LOW, MEDIUM (default) and HIGH; models.dev
        // names the same three for this id.
        ("gemini-4-carbon", LOW_MEDIUM_HIGH, None),
        // https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/guides/gemini-4-hydrogen:
        // thinking levels LOW, MEDIUM, HIGH (default) and XHIGH.
        ("gemini-4-hydrogen", LOW_MEDIUM_HIGH_XHIGH, None),
        // research/opencode-thinking/raw/zen-glm-5.json (minimal through
        // max 200; off 400: a thinking-only model).
        ("glm-5", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-glm-5.1.json (minimal through
        // max 200; off 400: a thinking-only model).
        ("glm-5.1", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-glm-5.2.json (minimal through
        // max 200; off 400: a thinking-only model).
        ("glm-5.2", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-glm-5.3.json (minimal through
        // max 200; off 400: a thinking-only model).
        ("glm-5.3", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-glm-5.3-flash.json
        ("glm-5.3-flash", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://docs.z.ai/guides/llm/glm-5.3: always reasons; effort
        // takes low, high and max; models.dev names the same three for
        // this id.
        ("glm-5.3-flash-free", LOW_HIGH_MAX, None),
        // Minimal through high; OpenAI keeps no row for this id, so Zen's
        // own row carries it.
        ("gpt-5", MINIMAL_LOW_MEDIUM_HIGH, None),
        // research/opencode-thinking/raw/zen-gpt-5-codex.json: the route
        // enumerates low, medium and high as the supported efforts.
        ("gpt-5-codex", LOW_MEDIUM_HIGH, None),
        // Minimal through high, as for `gpt-5`.
        ("gpt-5-nano", MINIMAL_LOW_MEDIUM_HIGH, None),
        // research/opencode-thinking/raw/zen-gpt-5.1-codex.json: the route
        // enumerates low, medium and high as the supported efforts.
        ("gpt-5.1-codex", LOW_MEDIUM_HIGH, None),
        // research/opencode-thinking/raw/zen-gpt-5.1-codex-max.json: the
        // route enumerates low, medium, high and xhigh.
        ("gpt-5.1-codex-max", LOW_MEDIUM_HIGH_XHIGH, None),
        // research/opencode-thinking/raw/zen-gpt-5.1-codex-mini.json: the
        // route enumerates low, medium and high.
        ("gpt-5.1-codex-mini", LOW_MEDIUM_HIGH, None),
        // research/opencode-thinking/raw/zen-gpt-5.2-codex.json: the route
        // enumerates low, medium, high and xhigh.
        ("gpt-5.2-codex", LOW_MEDIUM_HIGH_XHIGH, None),
        // research/opencode-thinking/raw/zen-grok-build-0.1.json: every
        // level 400s `reasoningEffort` unsupported, so the model takes no
        // level and Fiber sends none.
        ("grok-build-0.1", NO_LEVELS, None),
        // https://docs.x.ai/developers/model-capabilities/text/reasoning:
        // `reasoning.effort` takes low, medium and high on 4.5, plus xhigh
        // on 4.6 and later; reasoning cannot be disabled, so no `off`.
        ("grok-4.5", LOW_MEDIUM_HIGH, None),
        ("grok-4.6", LOW_MEDIUM_HIGH_XHIGH, None),
        ("grok-4.7", LOW_MEDIUM_HIGH_XHIGH, None),
        // https://docs.nvidia.com/dynamo/dev/recipes/inkling: named levels
        // none, minimal, low, medium, high and max (default high);
        // models.dev names the same six for this id.
        (
            "inkling-2-small-free",
            OFF_MINIMAL_LOW_MEDIUM_HIGH_MAX,
            None,
        ),
        // research/opencode-thinking/raw/go-kimi-k2.6.json (every level
        // 200s, including `off`); Zen answers `Endpoint is unavailable`
        // (research/opencode-thinking/raw/zen-kimi-k2.6.json).
        ("kimi-k2.6", OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://platform.moonshot.ai/docs/guide/use-reasoning-effort:
        // K3 configures reasoning effort with top-level `reasoning_effort`,
        // supporting low, high and max with a max default.
        ("kimi-k3", LOW_HIGH_MAX, None),
        // research/opencode-thinking/raw/go-longcat-2.5-free.json (every
        // level 200s); Zen answers FreeUsageLimitError
        // (research/opencode-thinking/raw/zen-longcat-2.5-free.json).
        (
            "longcat-2.5-free",
            OFF_MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        // research/opencode-thinking/raw/zen-minimax-m2.5.json (every level
        // but minimal 200s).
        ("minimax-m2.5", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-minimax-m2.7.json (every level
        // but minimal 200s).
        ("minimax-m2.7", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-minimax-m3.json (every level
        // but minimal 200s).
        ("minimax-m3", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://platform.minimax.io/docs/guides/text-generation: effort
        // accepts low, medium, high, xhigh and max; models.dev names the
        // same five for this free-tier id.
        ("minimax-m3.1-flash-free", LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-mistral-large-4.json (the
        // `high` reply carries a thinking chunk) and
        // https://docs.mistral.ai/capabilities/reasoning.
        ("mistral-large-4", OFF_HIGH, None),
        // research/opencode-thinking/raw/zen-muse-spark-1.2.json (minimal
        // through xhigh 200; off and max are rejected with the supported
        // set).
        ("muse-spark-1.2", MINIMAL_LOW_MEDIUM_HIGH_XHIGH, None),
        // https://models.dev/api.json (fetched 2026-12-09): reasoning
        // options are minimal, low, medium, high, xhigh and max.
        (
            "muse-ember-1.1-free",
            MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX,
            None,
        ),
        // Same levels as the vendor muse package's row for this id.
        ("muse-spark-1.3", MINIMAL_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://docs.api.nvidia.com/nim/reference/nvidia-nemotron-3_5-super-vl-120b-a12b-infer:
        // reasoning_effort takes none, low and high (default high).
        ("nemotron-3.5-super-vl-free", OFF_LOW_HIGH, None),
        // research/opencode-thinking/raw/zen-qwen3.5-plus.json (every level
        // but minimal 200s).
        ("qwen3.5-plus", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-qwen3.6-plus.json (every level
        // but minimal 200s).
        ("qwen3.6-plus", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-qwen3.8-flash.json
        ("qwen3.8-flash", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // research/opencode-thinking/raw/zen-qwen3.8-max.json
        ("qwen3.8-max", OFF_LOW_MEDIUM_HIGH_XHIGH_MAX, None),
        // https://models.dev/api.json (fetched 2026-12-04): reasoning
        // options for this unprobed id are low, high and max.
        ("subq-savant-1.4-free", LOW_HIGH_MAX, None),
        // https://models.dev/api.json (fetched 2026-12-05): reasoning
        // options for this unprobed id are max.
        ("tinsel-alpha-free", MAX_ONLY, None),
        // Carries the inherited openai row over unchanged (#5098, RULING-5098-1).
        ("gpt-5.3-codex-spark", LOW_MEDIUM_HIGH_XHIGH, None),
    ],
};

/// Gemini on Google Vertex: models.dev's `google-vertex` Gemini 3 and later
/// models, at the `global` location, each of which answered a tool call
/// there (research/vertex-probe/raw/gemini-models.json). `gemini-4-argon`
/// answered once and then refused every request
/// (research/vertex-probe/raw/gemini-argon-refused.json), and Claude
/// answered for no model on the probe's project, so neither is kept. The
/// base URL's `{project}` is the package's `project` setting, read from
/// `GOOGLE_CLOUD_PROJECT` when unset. Each thinking row is the `gemini`
/// table's row for the same model.
const VERTEX: Package = Package {
    path: "providers/vertex/providers/vertex.json",
    source: "google-vertex",
    provider: r#"{"credential_label":{"credential_paths":[{"env":"CLOUDSDK_CONFIG","join":"access_tokens.db","path":"~/.config/gcloud"},{"env":"CLOUDSDK_CONFIG","join":"application_default_credentials.json","path":"~/.config/gcloud"},{"env":"CLOUDSDK_CONFIG","join":"credentials.db","path":"~/.config/gcloud"},{"env":"CLOUDSDK_CONFIG","join":"legacy_credentials","path":"~/.config/gcloud"}],"default":"the active gcloud configuration, or Application Default Credentials","names":"gcloud configuration"},"name":"vertex","placeholders":{"project":{"env":"GOOGLE_CLOUD_PROJECT"}},"recommended":["gemini-3.8-flash","gemini-3.1-pro-preview","gemini-3.5-flash"],"reviewer_model":"gemini-3.8-flash"}"#,
    protocol: ProtocolRule::Fixed("google-generative-ai"),
    base_url: "https://aiplatform.googleapis.com/v1/projects/{project}/locations/global/publishers/google",
    drop_deprecated: true,
    skip: &[],
    only: &[
        "gemini-3-flash-preview",
        "gemini-3.1-flash-lite",
        "gemini-3.1-pro-preview",
        "gemini-3.1-pro-preview-customtools",
        "gemini-3.5-flash",
        "gemini-3.5-flash-lite",
        "gemini-3.7-flash",
        "gemini-3.8-flash",
    ],
    protocol_overrides: &[],
    every_model: r#"{}"#,
    by_protocol: &[],
    by_model: &[],
    thinking: &[
        ("gemini-3-flash-preview", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-3.1-flash-lite", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-3.1-pro-preview", LOW_MEDIUM_HIGH, None),
        ("gemini-3.1-pro-preview-customtools", LOW_MEDIUM_HIGH, None),
        ("gemini-3.5-flash", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-3.5-flash-lite", MINIMAL_LOW_MEDIUM_HIGH, None),
        ("gemini-3.7-flash", LOW_MEDIUM_HIGH, None),
        ("gemini-3.8-flash", LOW_MEDIUM_HIGH, None),
    ],
};

/// The nine first-party provider files generated from models.dev.
pub(crate) const PACKAGES: [Package; 9] = [
    ANTHROPIC,
    GEMINI,
    OPENAI,
    CODEX,
    MUSE,
    OPENCODE_GO,
    OPENCODE_ZEN,
    BEDROCK,
    VERTEX,
];
