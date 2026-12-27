//! Integration tests for commands; module names retain the owning area.

#![allow(
    clippy::unwrap_used,
    reason = "the shared support modules unwrap as a failing test would"
)]

mod archive;
mod change_workspace;
mod changed_files_editor;
mod clear;
mod completion;
mod config;
mod delete;
mod diagnostics;
mod doctor;
mod doctor_command;
mod exit_alias;
mod feedback;
mod import;
mod install_script;
mod name_session;
mod project_path;
mod prune;
mod pwd;
mod release_install;
mod release_notes;
mod release_pack;
mod resume;
mod setup;
mod slash_aliases;
mod startup_log;
mod stdout_errors;
mod tui_silent_exit;
mod tui_startup_failure;
mod update;
