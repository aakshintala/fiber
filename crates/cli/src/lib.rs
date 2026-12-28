//! The commands that run no session: `fiber config`, `fiber login`,
//! `fiber logout`, `fiber approve`, `fiber sessions`, `fiber sessions export`,
//! `fiber sessions delete`, `fiber sessions prune`, `fiber sessions search`, `fiber models`,
//! `fiber extension install`, `fiber extension update`,
//! `fiber extension install`, `fiber extension update`,
//! `fiber extension remove`, `fiber extension list`, `fiber extension test`, `fiber mcp add`,
//! `fiber mcp remove`, `fiber mcp list`, `fiber mcp login`, `fiber mcp logout`, `fiber hub install`,
//! `fiber hub uninstall`, `fiber hub status`, `fiber hub refresh`, `fiber hub add`,
//! `fiber hub remove`, `fiber doctor`, and the hub restart
//! `fiber update` calls, `fiber setup`, and the release install step `install.sh` runs
//! (`docs/architecture.md`, "The modules"). `main` parses argv and
//! dispatches here; this crate takes plain values.

use std::fmt::Display;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use contract::ErrorCode;
use contract::shapes::Failure;
use doors::failure;

mod error;

pub use error::{CliError, Refusal};

mod approve;
mod config;
mod debug_writer;
mod doctor;
mod extension;
mod extension_test;
mod feedback;
mod hub_env;
mod hub_list;
mod hub_pair;
mod hub_refresh;
mod hub_service;
mod hub_status;
mod hub_token;
mod hub_unit;
mod import;
mod login;
mod mcp;
mod mcp_login;
mod model_lists;
mod models;
#[cfg(test)]
mod project_identity_tests;
mod prune;
mod release;
mod sessions;
mod sessions_list;
mod sessions_search;
mod setup;
mod stop;
mod table;
mod update;

#[cfg(test)]
mod test_support;

pub use approve::approve;
pub use config::{config_get, config_set, config_set_text};
pub use contract::feedback::FrameShape;
pub use doctor::{capture, capture_report, doctor, first_blocker, with_fix};
pub use extension::{
    FirstPartyInstall, Io, LoginNeed, extension_install, extension_install_with_commit,
    extension_list, extension_reinstall, extension_release_commit, extension_remove,
    extension_update, extension_update_with_bases, install_first_party,
    install_first_party_with_commit, install_first_party_with_release_commit,
};
pub use extension_test::extension_test;
pub use feedback::diagnostics;
pub use feedback::{FeedbackError, ReportContext, build_report, select_session, write};
pub use hub_env::{declared_names, hub_env, lookup, placeholder_lookup};
pub use hub_list::{hub_add, hub_remove};
pub use hub_pair::{Address, hub_pair};
pub use hub_refresh::hub_refresh;
pub use hub_service::{hub_install, hub_restart, hub_uninstall};
pub use hub_status::{hub_status, hub_status_selected};
pub use hub_token::{hub_token_list, hub_token_revoke};
pub use import::import;
pub use login::{
    LoginCancel, LoginName, LoginStored, LogoutTarget, ReviewerModels, browser_login, login_store,
    login_targets, providers_in, reviewer_models, reviewer_models_for_login, run_login, run_logout,
    save_host, set_reviewer,
};
pub use mcp::{DeclaredServer, McpDeclaration, declared_servers, mcp_add, mcp_list, mcp_remove};
pub use mcp_login::{login_target, mcp_login, mcp_logout};
pub use model_lists::{ModelLists, ModelListsError, model_lists, model_lists_grouped, roles_of};
pub use models::{models, providers_and_config, refresh_model_lists};
pub use prune::{
    HubDelete, HubPruneRemoved, HubPruneSelection, HubPruneSession, HubPruneWant, format_size,
    remove_for_hub, select_for_hub,
};
pub use prune::{PruneArgs, prune};
pub use release::release_install;
pub use sessions::{archive, delete, export};
pub use sessions_list::list as sessions_list;
pub use sessions_list::{latest_listed, resolve_listed};
pub use sessions_search::search as sessions_search;
pub use setup::{Completions, Hub, SetupFlags, setup};
pub use stop::{stop_local, stop_remote};
pub use update::{Channel, ChannelError, ReleaseBases, resolve_channel, update};

/// A workspace's project: its `sessions` directory and its key
/// (`docs/state.md`, "Projects"). The key comes from
/// `config::ProjectKey::for_project`.
pub fn project_key_of(workspace: &Path) -> Result<::config::ProjectKey, CliError> {
    project_key_for_identity(&worktree::project(workspace))
}

fn project_key_for_identity(identity: &Path) -> Result<::config::ProjectKey, CliError> {
    if identity.to_string_lossy().contains('\0') {
        return Ok(::config::ProjectKey::new(::log::project_key(identity))?);
    }
    Ok(::config::ProjectKey::for_project(identity))
}

/// The sessions directory and project key for a workspace's resolved identity.
pub fn project_of(
    home: &Path,
    workspace: &Path,
) -> Result<(PathBuf, ::config::ProjectKey), CliError> {
    let (_, sessions, key) = identified_project_of(home, workspace)?;
    Ok((sessions, key))
}

/// [`project_of`] with the identity path to record first. That path is
/// `None` outside git when its last component is `.git`, which would read as
/// git's shared directory and name the project after its parent
/// (`docs/state.md`, "Projects").
pub fn identified_project_of(
    home: &Path,
    workspace: &Path,
) -> Result<(Option<PathBuf>, PathBuf, ::config::ProjectKey), CliError> {
    let project = worktree::resolve_project(workspace);
    let sessions = log::sessions_dir(home, &project.path);
    let key = project_key_for_identity(&project.path)?;
    let named = project.in_repository || !project.path.ends_with(".git");
    Ok((named.then_some(project.path), sessions, key))
}

fn failed(code: ErrorCode, e: impl Display) -> Failure {
    failure(code, e.to_string())
}

/// Prints a failure the way every command does, and gives its exit code.
fn fail(e: Failure) -> i32 {
    // A closed stderr leaves nobody to tell.
    writeln!(io::stderr(), "fiber: {}", e.message).unwrap_or(());
    doors::exit_code(&e)
}

/// Maps a command result to its exit code through the one error branch.
fn finish<E: Into<CliError>>(result: Result<(), E>) -> i32 {
    finish_code(result.map(|()| 0))
}

/// Maps an integer command result to its exit code: the value on success,
/// the failure's code once printed on error.
fn finish_code<E: Into<CliError>>(result: Result<i32, E>) -> i32 {
    match result.map_err(Into::into) {
        Ok(code) => code,
        Err(CliError::StandardOutput(source)) => match doors::stdout_write_outcome(source) {
            Ok(()) => 0,
            Err(doors::SessionError::StdoutFailed { source }) => {
                fail(CliError::StandardOutput(source).into())
            }
            Err(error) => fail(error.into()),
        },
        Err(CliError::DoctorReport(source)) => match doors::stdout_write_outcome(source) {
            Ok(()) => 0,
            Err(doors::SessionError::StdoutFailed { source }) => {
                fail(CliError::DoctorReport(source).into())
            }
            Err(error) => fail(error.into()),
        },
        Err(error) => fail(error.into()),
    }
}

/// Writes one line to `out`: the line plus one line feed. A write failure
/// is the shared standard-output failure, for the caller to propagate or
/// ignore as it already did.
#[allow(
    clippy::result_large_err,
    reason = "keep the typed stdout error and its original io::Error by value until shared finalization"
)]
fn write_line(out: &mut dyn Write, line: &str) -> Result<(), CliError> {
    writeln!(out, "{line}").map_err(CliError::StandardOutput)
}

/// Runs `run` with Fiber home and the current directory, mapping any
/// failure to its exit code.
fn with_dirs<E: Into<CliError>>(run: impl FnOnce(&Path, &Path) -> Result<(), E>) -> i32 {
    with_dirs_code(|home, workspace| run(home, workspace).map(|()| 0))
}

/// Runs `run` with Fiber home and the current directory, keeping its
/// integer success code and mapping any failure to its exit code. Home
/// is read before the current directory, as each wrapper did.
fn with_dirs_code<E: Into<CliError>>(run: impl FnOnce(&Path, &Path) -> Result<i32, E>) -> i32 {
    let ran = match ::config::fiber_home_from_env() {
        Ok(home) => match std::env::current_dir() {
            Ok(workspace) => run(&home, &workspace).map_err(Into::into),
            Err(error) => Err(CliError::Forwarded(failed(
                ErrorCode::IoFailed,
                format!("the current directory: {error}"),
            ))),
        },
        Err(error) => Err(CliError::Forwarded(failed(error.code(), error))),
    };
    finish_code(ran)
}

#[cfg(test)]
mod stdout_write_tests {
    use super::{CliError, finish_code};

    #[test]
    fn finish_code_quiets_only_broken_pipe_for_both_stdout_errors() {
        for error in [
            CliError::StandardOutput(std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
            CliError::DoctorReport(std::io::Error::from(std::io::ErrorKind::BrokenPipe)),
        ] {
            assert_eq!(finish_code(Err::<i32, _>(error)), 0);
        }
        for error in [
            CliError::StandardOutput(std::io::Error::other("full disk")),
            CliError::DoctorReport(std::io::Error::other("full disk")),
        ] {
            assert_eq!(finish_code(Err::<i32, _>(error)), 1);
        }
    }
}
