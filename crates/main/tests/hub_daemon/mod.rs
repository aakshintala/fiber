//! Integration tests for hub_daemon; module names retain the owning area.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

mod changed_files_remote;
mod deadline;
mod feed;
mod hub;
mod hub_delegate_resume;
mod hub_environment;
mod hub_exit_window;
mod hub_exit_window_clock;
mod hub_list;
mod hub_login;
mod hub_pairing;
mod hub_prune;
mod hub_remote_config;
mod hub_remote_refusal;
mod hub_remote_terminal;
mod hub_restart_feed;
mod hub_resume;
mod hub_resume_ack;
mod hub_start_overrides;
mod hub_start_worktree;
mod hub_status;
mod hub_stream_closed;
mod hub_version;
mod keeper;
mod keeper_clock;
mod keeper_version;
mod moved_clock;
mod shutdown;
mod socket;
mod stop_cross_version;
mod stream_closed_notice;
mod subscribe_read_error;
mod support_helpers;
mod tmp_home_reuse;
