//! Integration tests for tool_calls; module names retain the owning area.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

mod approve;
mod driver_shell_no_timeout;
mod driver_shell_sent;
mod driver_shell_spill;
mod failed_tool_result_text;
mod jobs_wait_output_tail;
mod mcp;
mod mcp_commands;
mod mcp_elicit;
mod mcp_login;
mod mcp_remote;
mod mcp_view;
mod replay_arguments;
mod result_caps;
mod sandbox;
mod search;
mod tool_search;
mod tools;
mod tools_tokens;
mod watchers;
