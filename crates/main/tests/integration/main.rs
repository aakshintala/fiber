//! Binary-level integration tests. Journeys remain a separate opt-in program.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

#[path = "../extension_harness/mod.rs"]
mod extension_harness;
#[path = "../support/hub_start.rs"]
mod hub_start;
#[path = "../support/row_text.rs"]
mod row_text;
#[path = "../support/mod.rs"]
mod support;

#[path = "../commands/mod.rs"]
mod commands;
#[path = "../delegation/mod.rs"]
mod delegation;
#[path = "../extension_host/mod.rs"]
mod extension_host;
#[path = "../hub_daemon/mod.rs"]
mod hub_daemon;
#[path = "../providers/mod.rs"]
mod providers;
#[path = "../screen_looks/mod.rs"]
mod screen_looks;
#[path = "../screens/mod.rs"]
mod screens;
#[path = "../session_turns/mod.rs"]
mod session_turns;
#[path = "../timings/mod.rs"]
mod timings;
#[path = "../tool_calls/mod.rs"]
mod tool_calls;

mod hub_service;
mod leak_probe;
mod look_diff;
mod loop_job_cancel;
mod reviewer_disabled;
mod state_permissions;
