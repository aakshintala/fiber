//! Integration tests for timings; module names retain the owning area.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

mod alloc_stats;
mod dhat_heap;
mod hub_timing;
mod jobs_timing;
mod log_search_timing;
mod loop_timing;
mod mcp_timing;
mod picture_timing;
mod startup_timing;
mod tool_timing;
mod tui_timing_tests;
mod worktree_timing;
