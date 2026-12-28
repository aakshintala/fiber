//! Integration tests for providers; module names retain the owning area.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

mod anthropic;
mod bedrock;
mod cache_countdown;
mod codex;
mod credential_signals;
mod credential_timeout;
mod databricks;
mod live_codex;
mod live_databricks;
mod live_opencode;
mod live_openrouter;
mod login;
mod model_guessed;
mod model_picker_keys;
mod model_picker_name;
mod model_switch;
mod models;
mod models_hub_env;
mod no_tools;
mod opencode;
mod opencode_go_store_false;
mod placeholders;
mod provider_diagnostics;
mod provider_request_builtin_tools;
mod quota;
mod quota_fetch_session;
mod scripted;
mod unconfigured_notices;
mod vertex;
mod web_search;
