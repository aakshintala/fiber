//! Integration tests for session_turns; module names retain the owning area.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

mod compaction_kept;
mod continue_session;
mod from_session;
mod history_page_failed;
mod instructions;
mod keeper_missing;
mod quit_after_completed;
mod reload;
mod resume;
mod retry;
mod rewind;
mod session_command;
mod session_list;
mod session_message;
mod session_search;
mod sessions;
mod sessions_search;
mod stop;
mod tool_modes;
