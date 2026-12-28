//! Integration tests for extensions.

#[path = "../common/mod.rs"]
mod common;
mod credential_headers;
mod credential_once;
mod credential_pair;
mod declared_secrets;
mod dep_require;
mod doctor_providers;
mod first_party_providers;
mod git_install;
mod host_delegate;
mod host_exec_env;
mod host_model;
mod host_script;
mod install;
mod lazy_commands;
mod login_discovery;
mod lua;
mod lua_hooks;
mod lua_provider;
mod lua_tools;
mod manifest_binary;
mod models;
mod oauth;
mod pin_check_jig;
mod pinned_copy;
mod pinned_depends;
mod placeholders;
mod process_activation;
mod provider_diagnostics;
mod providers_planned;
mod release;
mod repository_load;
mod session_login;
mod startable;
