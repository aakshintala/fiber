//! Integration tests for screens; module names retain the owning area.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

mod ask_user_form;
mod at_path_search;
mod attach_first_frame;
mod call_view;
mod delegate_status;
mod exit_window;
mod home_drop;
mod home_rail;
mod home_resume_count;
mod image_png;
mod inline_images;
mod journeys;
mod key_sources;
mod killed_resume;
mod line_start_end;
mod overlay_scroll;
mod pinned_call_row;
mod placeholders_picker;
mod pty_sync_output;
mod rail_focus;
mod rail_resume;
mod rail_shown;
mod rail_state_tints;
mod reopen_closed;
mod required_mcp_start;
mod resume_bind_timeout;
mod resume_missing_worktree;
mod retry_backoff;
mod shell_exit_line;
mod spending_budget;
mod steer_drawn;
mod stopped_terminal;
mod terminal;
mod terminal_overrides;
mod tui_click_extension;
mod tui_command_extension;
mod tui_context_after_cd;
mod tui_key_whole_screen;
mod unborn_branch;
mod wheel_garble;
mod wheel_scroll;
mod workspace_picker;
mod worktree_edit;
