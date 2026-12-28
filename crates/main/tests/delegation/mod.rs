//! Integration tests for delegation; module names retain the owning area.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

mod ask;
mod ask_worktree;
mod delegate_final_message;
mod delegate_provider_message;
mod delegates;
mod supervised;
mod tool_modes;
