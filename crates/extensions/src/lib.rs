//! Installs extensions into Fiber home and registers what they provide
//! (`docs/extensions.md`). It holds only what a data-only provider needs:
//! installing from a local path or from git by name, reading each installed provider's data
//! through `config`, and choosing the session's model from them
//! (`docs/model-routing.md`, "Naming a model" and "Choosing the model"). It
//! also hosts the Lua runtime a Lua extension runs in (`docs/extensions.md`,
//! "Lua extensions"), and a provider's Lua: `models()`, `credential()` and
//! `sign()` (`docs/model-routing.md`, "Model discovery", "Signing a request"
//! and "Credentials"). A shutdown stops every running extension callback
//! through [`stop_every_callback`], so an in-flight hook and its `host.exec`
//! group end as a tool call's does (`docs/invocation.md`, "Shutdown").

mod attend;
#[cfg(test)]
mod attend_tests;
pub mod case;
mod commands;
mod extension_tools;
mod first_party;
mod git;
mod hooks;
mod host;
mod install;
mod installed;
mod login;
mod lua;
#[cfg(any(test, debug_assertions))]
#[doc(hidden)]
pub use lua::observe_load;

#[cfg(any(test, debug_assertions))]
type LoginWaitObserver = (String, Box<dyn FnOnce(std::thread::ThreadId) + Send>);
#[cfg(any(test, debug_assertions))]
static LOGIN_WAIT_OBSERVERS: std::sync::Mutex<Vec<LoginWaitObserver>> =
    std::sync::Mutex::new(Vec::new());

/// Runs `notify` once with the VM thread's id when the extension records a login wait.
#[cfg(any(test, debug_assertions))]
#[doc(hidden)]
pub fn observe_login_wait(
    extension: String,
    notify: Box<dyn FnOnce(std::thread::ThreadId) + Send>,
) {
    support::lock(&LOGIN_WAIT_OBSERVERS).push((extension, notify));
}

/// Fires one login-wait observer, holding no lock while it runs.
#[cfg(any(test, debug_assertions))]
pub(crate) fn login_wait_recorded(extension: &str) {
    let notify = {
        let mut observers = support::lock(&LOGIN_WAIT_OBSERVERS);
        observers
            .iter()
            .position(|(name, _)| name == extension)
            .map(|index| observers.remove(index).1)
    };
    if let Some(notify) = notify {
        notify(std::thread::current().id());
    }
}
mod lua_cost;
mod lua_provider;
mod manage;
pub mod models_dev;
mod oauth;
mod package;
#[cfg(test)]
mod package_tests;
mod prepare;
mod process;
#[cfg(test)]
#[path = "process_tests.rs"]
mod process_tests;
mod providers;
mod release;
mod repository;
mod resolve;
mod runtime;
#[cfg(test)]
#[path = "runtime_tests.rs"]
mod runtime_tests;
mod search;
#[cfg(test)]
mod stall;
mod startable;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod timing_tests;
mod tui_vm;
#[cfg(test)]
mod tui_vm_tests;
mod update;

use std::io;
use std::path::PathBuf;

use config::ConfigError;
use contract::ErrorCode;

pub use contract::hook::StateSeed;
pub use extension_tools::LuaTool;
pub use first_party::{not_installed_providers, serving_package};
pub use git::{Origin, SHORT_NAMES, full_name, is_path};
pub use hooks::{
    DataDirBases, HooksState, SessionExtensions, StartContext, WatcherError, dep_dirs, hooks_state,
};
pub use host::Session;
pub use host::script::{ExecEnd, ExecEntry, ExecReply, HostScript, HttpEntry, json_matches};
pub use install::Provenance;
pub use installed::{
    Damaged, Installed, Listing, Removal, is_enabled, list, package_names, removal,
};
pub use login::login_provider;
pub use lua::hub::stop_every_callback;
pub use lua::{LuaExtension, MEMORY_CAP};
pub use lua_provider::{
    CredentialPair, LoggedIn, LoginMethod, LuaProvider, ModelsArg, Quota, QuotaEntry,
    REFRESH_BEFORE, StoredLogin, Window, WindowUse,
};
pub use manage::{Item, MovedTag, Plan, Request, plan, plan_with_release_commit};
pub use oauth::{Browser, SystemBrowser};
pub use package::{Package, PackageOptions};
pub use prepare::{Observe, platform};
pub use providers::{
    Model, ProviderDiscoveryNotice, Providers, START_ONLY, StartedRefresh, Unconfigured,
    UnconfiguredModel, leave_out_invalid, leave_out_omitted, refresh_lists,
};
pub use providers::{closest_refs, distance, roles_line};
pub use release::Release;
pub use release::fetch_tag_commit_observed;
pub use release::install_release_observed;
pub use release::{fetch_nightly_tag_observed, latest_stable_tag_observed};
pub use repository::{
    ApprovedExtension, ApprovedServer, CopyHold, CopyRemoval, Decision, Fetch, Index, KeptCopy,
    Pending, RepoItem, RepositorySet, ServerApproval, SessionOffer, SpawnGuard, Store,
    approved_extension, approved_extensions, declared_items, hash, kind_name, mcp_server_item,
    pending, repository_servers,
};
pub use resolve::{VersionKey, VersionStage, minimum};
pub use resolve::{nightly_parts, version, version_key};
pub use startable::{context_window, takes, thinking_refusal};
pub use tui_vm::TuiHandlerResult;
pub use tui_vm::{
    CommandRejection, FocusRejection, KeyBinding, KeyForm, KeyRejection, LayoutRect, OnKeyInput,
    RenderOut, Span, TuiCommand, TuiVm,
};
pub use update::release_triple;
pub use update::{
    BinaryDestinations, StagedExtensionsUpdate, StagedUpdate, Target,
    stage_extensions_update_observed, stage_extensions_update_observed_with_commit, stage_update,
    stage_update_observed, stage_update_observed_with_commit,
};

/// The extension API's major version this Fiber speaks
/// (`docs/extensions.md`, "The extension API version").
pub const API: u64 = 1;

/// Who required one side of a dependency's major-version conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictRequirer {
    /// The version named directly by the current request.
    ThisRequest,
    /// The version already requested by the person's install.
    YourInstall,
    /// A minimum preserved by a previous update.
    YourUpdate,
    /// An extension that declares the minimum.
    Extension(String),
}

impl std::fmt::Display for ConflictRequirer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ThisRequest => formatter.write_str("this request"),
            Self::YourInstall => formatter.write_str("your install"),
            Self::YourUpdate => formatter.write_str("your update"),
            Self::Extension(name) => formatter.write_str(name),
        }
    }
}

/// One typed side of a major-version conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSide {
    /// The request or extension that set this minimum.
    pub requirer: ConflictRequirer,
    /// The minimum version it requires.
    pub minimum: String,
}

impl std::fmt::Display for ConflictSide {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "`{}` needs {}", self.requirer, self.minimum)
    }
}

/// Where a major-version conflict was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictContext {
    /// An ordinary extension install or dependency resolution.
    Resolution,
    /// A conflict limited to the Fiber update request and its bundled extensions.
    BundledUpdate,
}

/// A failure of the `extensions` crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading a manifest or a provider's data failed.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// An extension case file is malformed.
    #[error("{0}")]
    Case(String),
    /// Starting an extension case driver thread failed.
    #[error("starting the case driver: {0}")]
    CaseDriver(#[source] io::Error),
    /// Copying or moving an extension's files failed.
    #[error("{}: {source}", path.display())]
    Io {
        /// The path.
        path: PathBuf,
        /// Why.
        source: io::Error,
    },
    /// A source that holds Fiber home's `extensions/`, or lies inside it.
    #[error("{} holds Fiber home's extensions or lies inside them; install from a directory outside Fiber home.", path.display())]
    Overlaps {
        /// The source, resolved.
        path: PathBuf,
    },
    /// The manifest's `fiber` is newer than the running Fiber.
    #[error(
        "`{name}` needs Fiber {needs} or later, and this is Fiber {running}. Run `fiber upgrade`."
    )]
    NeedsNewerFiber {
        /// The extension.
        name: String,
        /// Its lowest Fiber version.
        needs: String,
        /// The running Fiber's version.
        running: String,
    },
    /// The manifest's `api` is not this Fiber's.
    #[error("`{name}` was written for extension API {api}, and this Fiber speaks API {API}.")]
    ApiVersion {
        /// The extension.
        name: String,
        /// Its `api`.
        api: u64,
    },
    /// A version that is not three numbers, such as `0.3.0` or `v1.4.0`.
    #[error("`{text}` is not a version such as `0.3.0`.")]
    BadVersion {
        /// The text.
        text: String,
    },
    /// An extension name that does not slug to one file name.
    #[error("`{name}` is not an extension name such as `github.com/acme/fiber-acme`.")]
    BadName {
        /// The name.
        name: String,
    },
    /// `git` is not on the `PATH`.
    #[error("`git` is not installed. Install git, then run the command again.")]
    GitMissing,
    /// An installed member needs `git` to update.
    #[error("`{name}` needs git to update. Install git, then run the command again.")]
    GitMissingMember {
        /// The installed member.
        name: String,
    },
    /// A `git` command failed.
    #[error("`git {command}` failed: {why}")]
    Git {
        /// The arguments.
        command: String,
        /// What `git` said.
        why: String,
    },
    /// `git ls-remote` reported that the repository does not exist.
    #[error("`{name}` was not found: {why}")]
    NoRepository {
        /// The repository `git` was asked for.
        name: String,
        /// What `git` said.
        why: String,
    },
    /// Dependents that need different major versions of one extension.
    #[error("{a} `{name}` and {b} `{name}`: two major versions cannot both be installed.")]
    MajorConflict {
        /// The dependency.
        name: String,
        /// One dependent and the minimum it states.
        a: Box<ConflictSide>,
        /// A dependent of another major version and the minimum it states.
        b: Box<ConflictSide>,
        /// Whether this is an ordinary conflict or a bundled update conflict.
        context: ConflictContext,
    },
    /// No tag meets the minimums.
    #[error("No version of `{name}` is {needs} or later.")]
    NoVersion {
        /// The dependency.
        name: String,
        /// The highest minimum asked.
        needs: String,
    },
    /// The dependencies' versions kept changing one another.
    #[error("The dependencies' versions could not be settled.")]
    Unresolved,
    /// An extension that is not installed.
    #[error("`{name}` is not installed.")]
    NotInstalled {
        /// The name.
        name: String,
    },
    /// `remove` names an extension with no directory to delete.
    #[error("`{name}` is not installed: there is no directory `{dir}`.")]
    NothingToRemove {
        /// The name as asked for.
        name: String,
        /// The directory looked for.
        dir: String,
    },
    /// A fetched manifest names another extension than the one asked for.
    #[error("Fetched `{asked}`, but its manifest names `{found}`.")]
    WrongName {
        /// The name asked for.
        asked: String,
        /// The name in the manifest.
        found: String,
    },
    /// Another install, update or remove holds the lock over `extensions/`.
    #[error(
        "Another `fiber extension install`, `update` or `remove` is running. Run the command again when it ends."
    )]
    Busy,
    /// Two names whose directory is the same.
    #[error(
        "`{name}` and `{other}` would both be installed at `extensions/{}`.",
        config::dir_name(name)
    )]
    SlugTaken {
        /// The name being installed.
        name: String,
        /// The name that has the directory.
        other: String,
    },
    /// A repository with no version tag.
    #[error("`{name}` has no version tag, such as `v1.0.0`. A version is a git tag.")]
    NoTag {
        /// The name.
        name: String,
    },
    /// A first-party release tag does not name the running release's code.
    #[error(
        "Tag `{tag}` names commit {actual}, but this Fiber release was built from {expected}. Nothing was installed."
    )]
    ReleaseCommitMismatch {
        /// The selected release tag.
        tag: String,
        /// The running release's commit.
        expected: String,
        /// The cloned commit.
        actual: String,
    },
    /// The repository holds no release tag asked for.
    #[error("`{repo}` does not have the tag `{tag}`.")]
    MissingTag {
        /// The repository `git` was asked for.
        repo: String,
        /// The tag looked for.
        tag: String,
    },
    /// The stable channel has no release yet.
    #[error("The stable channel has no release yet. Run `fiber update --channel nightly`.")]
    StableNoRelease,
    /// The nightly channel holds no matching release.
    #[error("No `nightly` release at {url}: {why}.")]
    NoNightly {
        /// The release list read.
        url: String,
        /// What was looked for.
        why: String,
    },
    /// An extension whose install record is missing or unreadable:
    /// `fiber extension reinstall <name>` fixes it (`docs/extensions.md`,
    /// "Installing").
    #[error("{0}")]
    Damaged(Damaged),
    /// An install record that is missing or does not read.
    #[error("{}: {why}", path.display())]
    BadRecord {
        /// The record file.
        path: PathBuf,
        /// Why.
        why: String,
    },
    /// An extension's install step could not be started.
    #[error("`{name}`: its install step failed: {why}")]
    InstallStep {
        /// The extension.
        name: String,
        /// Why.
        why: String,
    },
    /// An extension's install step exited nonzero.
    #[error("`{name}`: its install step failed: {why}")]
    InstallExited {
        /// The extension.
        name: String,
        /// Why, including what the step wrote.
        why: String,
    },
    /// A download failed: an extension's binary, or a release file.
    #[error("`{name}`: a download failed: {why}")]
    Download {
        /// The extension, or the release file.
        name: String,
        /// Why.
        why: String,
    },
    /// A binary whose SHA-256 is not the manifest's.
    #[error("`{name}`: the binary at {url} does not match the sha256 in its manifest.")]
    BinaryChecksum {
        /// The extension.
        name: String,
        /// Where it was downloaded from.
        url: String,
    },
    /// A release archive whose SHA-256 is not the one its `.sha256` file
    /// holds.
    #[error("`{archive}` from {url} does not match its .sha256 file.")]
    ArchiveChecksum {
        /// The archive's file name.
        archive: String,
        /// Where it was downloaded from.
        url: String,
    },
    /// A release archive Fiber will not unpack: not gzip, not plain ustar, a
    /// member that is not a file, a directory or a relative symlink inside
    /// its directory, or a layout that is not the release's.
    #[error("`{archive}`: {why}")]
    BadArchive {
        /// The archive's file name.
        archive: String,
        /// Why, naming the member.
        why: String,
    },
    /// The running binary's platform has no published release archive,
    /// so `fiber update` names no archive to download: a wrong
    /// invocation on this platform, which maps to the existing `usage`
    /// code.
    #[error(
        "`{triple}` has no published `fiber update` archive; the release publishes only {archives:?}."
    )]
    UnsupportedPlatform {
        /// The running binary's target triple.
        triple: String,
        /// Every published binary archive file name.
        archives: [String; 3],
    },
    /// A move failed and some extensions could not be put back.
    #[error("The install failed ({why}) and these could not be put back: {}", stuck.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "))]
    Rollback {
        /// What failed first.
        why: String,
        /// The directories left as they are.
        stuck: Vec<PathBuf>,
    },
    /// An extension that registers a provider its manifest does not
    /// declare under `providers`: loading skips the registration
    /// (`docs/extensions.md`, "What a package holds").
    #[error(
        "The extension `{extension}` registers the provider `{provider}`, which its manifest does not declare under `providers`."
    )]
    UndeclaredProvider {
        /// The extension.
        extension: String,
        /// The provider it registered.
        provider: String,
    },
    /// A model reference whose provider is not installed.
    #[error(
        "The provider `{provider}` is not installed. {}",
        first_party::install_hint(provider)
    )]
    ProviderMissing {
        /// The provider.
        provider: String,
    },
    /// A bare model id no installed provider has.
    #[error("No installed model matches `{id}`. Run `fiber models` to list them.")]
    ModelMissing {
        /// The id as typed.
        id: String,
    },
    /// An installed provider that does not list the model.
    #[error(
        "The provider `{provider}` has no model `{model}`. Run `fiber models` and name one it lists."
    )]
    UnknownModel {
        /// The provider.
        provider: String,
        /// The model id.
        model: String,
    },
    /// A model that declares no `context_window`, or a zero one: it
    /// cannot start.
    #[error("The model `{reference}` declares no `context_window`.")]
    NoContextWindow {
        /// The model, as typed.
        reference: String,
    },
    /// The session's model, or one named, is left out for its per-account host.
    #[error("{message}")]
    Unconfigured {
        /// Its `model_unconfigured` message.
        message: String,
    },
    /// A bare model id that more than one installed provider has.
    #[error("The model `{id}` is offered by more than one provider: {}. Name one as `provider/model`.", matches.join(", "))]
    Ambiguous {
        /// The id as typed.
        id: String,
        /// Each match, as `provider/model`.
        matches: Vec<String>,
    },
    /// A switch to a `scripted/` model the session did not start with:
    /// the registry a session switches within is fixed at start.
    #[error("{}", crate::START_ONLY)]
    ScriptedStartOnly,
    /// A Lua extension's code failed: a Lua error, its memory cap, or its
    /// entry script. Lua starts the message with the file and line.
    #[error("`{extension}`: {message}")]
    Lua {
        /// The extension.
        extension: String,
        /// Lua's message.
        message: String,
    },
    /// Model discovery's `credential()` call failed. The message carries
    /// none of the callback's text; `cause` is for the startup failure of a
    /// session that asked for this provider.
    #[error("`{extension}`: model discovery could not refresh the stored credential")]
    ModelCredential {
        /// The extension.
        extension: String,
        /// The failure as the signing seam carries it.
        cause: contract::signing::Error,
    },
    /// The token endpoint rejected a `host.oauth.refresh`, so the function
    /// passed to it raised after a reply.
    #[error("`{extension}`: the OAuth refresh was rejected: {message}. Log in again.")]
    RefreshRejected {
        /// The extension.
        extension: String,
        /// What the refresh function raised.
        message: String,
    },
    /// A `host.oauth.refresh` never reached the token endpoint.
    #[error("`{extension}`: the OAuth refresh could not reach the token endpoint: {message}")]
    RefreshUnreachable {
        /// The extension.
        extension: String,
        /// What the refresh function raised.
        message: String,
        /// The raised table's `code`: only `tls_failed` changes the
        /// reported code (`docs/model-routing.md`, "Keys, tokens and
        /// OAuth").
        code: ErrorCode,
    },
    /// An interactive `host.oauth` helper needed a person to log in, and
    /// nobody was attached (`docs/model-routing.md`, "Keys, tokens and
    /// OAuth").
    #[error(
        "`{extension}`: host.oauth.{call} needs a person to log in, and nobody is attached. Log in again."
    )]
    Unattended {
        /// The extension.
        extension: String,
        /// `open`, `callback` or `poll`.
        call: String,
    },
    /// A credential still waiting on a callback or poll sleep when its timeout passed.
    #[error(
        "`{extension}`: `{callback}` waited {timeout_ms} ms for a login that did not finish, and was stopped. Log in again."
    )]
    LoginTimedOut {
        /// The extension.
        extension: String,
        /// The credential callback.
        callback: String,
        /// The timeout it declared.
        timeout_ms: u64,
    },
    /// A callback ran past the timeout it declared, and was stopped.
    #[error("`{extension}`: `{callback}` passed its {timeout_ms} ms timeout and was stopped.")]
    Timeout {
        /// The extension.
        extension: String,
        /// The callback: a command's name, `<provider>.<function>`, or the
        /// entry script.
        callback: String,
        /// The timeout it declared.
        timeout_ms: u64,
    },
    /// A command the extension never registered.
    #[error("`{extension}` has no command `{command}`.")]
    UnknownCommand {
        /// The extension.
        extension: String,
        /// The command asked for.
        command: String,
    },
    /// A provider function the extension never registered.
    #[error("`{extension}` registered no `{callback}`.")]
    UnknownCallback {
        /// The extension.
        extension: String,
        /// `<provider>.<function>`.
        callback: String,
    },
    /// A provider function returned something other than what Fiber asked
    /// for, such as a `credential()` with no token.
    #[error("`{extension}`: `{callback}` returned {why}.")]
    BadReturn {
        /// The extension.
        extension: String,
        /// `<provider>.<function>`.
        callback: String,
        /// What was wrong.
        why: String,
    },
    /// A callback the runtime could not stop at its timeout, such as a loop
    /// in a `__gc` finalizer or a long C call. Its VM is abandoned.
    #[error(
        "`{extension}`: `{callback}` could not be stopped at its timeout, so the extension is stopped for the rest of the session."
    )]
    Abandoned {
        /// The extension.
        extension: String,
        /// The command that was called.
        callback: String,
    },
    /// The extension was stopped, or its thread is gone, and takes no more
    /// calls.
    #[error("`{extension}` is stopped and takes no more calls.")]
    Stopped {
        /// The extension.
        extension: String,
    },
    /// Neither a resumed session nor configuration chose a model.
    #[error("No model was chosen. Pass `--model provider/model`, or set `model` in configuration.")]
    NoModel,
    /// A `credential()` call failed. Only from [`LuaProvider::fetch_token`].
    #[error(transparent)]
    Credential(Box<Error>),
    /// A TUI extension's renderer raised a Lua error
    /// (`docs/tui.md`, "When an extension fails"). A Lua error while the
    /// extension loads is [`Error::Lua`].
    #[error("{0}")]
    TuiLua(String),
    /// A TUI extension's callback passed its declared timeout.
    #[error("the callback passed its timeout")]
    TuiTimeout,
    /// An earlier timeout switched a TUI extension's VM off.
    #[error("the extension is switched off until /reload")]
    TuiOff,
    /// A TUI extension registered no such slot.
    #[error("the extension registers no slot `{0}`")]
    TuiNoSlot(String),
    /// A TUI renderer returned the wrong shape, or was given one.
    #[error("wrong shape: {0}")]
    TuiShape(String),
    /// `fiber.slot` refused a registration.
    #[error("{0}")]
    TuiRegistration(String),
    /// A `repository_extensions` path that is not a package directory inside
    /// the repository.
    #[error("`repository_extensions` path `{path}` {why}.")]
    BadRepositoryPath {
        /// The path as the repository wrote it.
        path: String,
        /// What is wrong with it.
        why: &'static str,
    },
    /// Reading, hashing or copying what a repository ships failed.
    #[error("`{item}`: {why}")]
    Pin {
        /// The extension, hook or MCP server.
        item: String,
        /// Why.
        why: String,
    },
    /// A file that is not the one hashed was found when copying it.
    #[error("`{item}` changed while it was being copied. Run `fiber approve` again.")]
    ChangedWhileCopying {
        /// The extension, hook or MCP server.
        item: String,
    },
}

impl Error {
    /// The stable code a caller switches on.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Config(e) => e.code(),
            Self::CaseDriver(_) => ErrorCode::IoFailed,
            Self::Io { .. } | Self::Pin { .. } | Self::ChangedWhileCopying { .. } => {
                ErrorCode::IoFailed
            }
            Self::BadRepositoryPath { .. } => ErrorCode::ConfigInvalid,
            Self::Overlaps { .. }
            | Self::GitMissing
            | Self::GitMissingMember { .. }
            | Self::SlugTaken { .. } => ErrorCode::Usage,
            Self::UnsupportedPlatform { .. } => ErrorCode::Usage,
            Self::Git { .. } | Self::Download { .. } => ErrorCode::FetchFailed,
            Self::Busy
            | Self::BadRecord { .. }
            | Self::InstallStep { .. }
            | Self::ReleaseCommitMismatch { .. }
            | Self::BinaryChecksum { .. }
            | Self::ArchiveChecksum { .. }
            | Self::BadArchive { .. }
            | Self::Rollback { .. } => ErrorCode::IoFailed,
            Self::InstallExited { .. } => ErrorCode::NonzeroExit,
            Self::MajorConflict { .. } | Self::NoVersion { .. } | Self::Unresolved => {
                ErrorCode::VersionConflict
            }
            Self::NoRepository { .. } | Self::NoTag { .. } | Self::WrongName { .. } => {
                ErrorCode::ExtensionNotFound
            }
            Self::MissingTag { .. } | Self::NoNightly { .. } | Self::StableNoRelease => {
                ErrorCode::ExtensionNotFound
            }
            Self::NotInstalled { .. } => ErrorCode::ExtensionMissing,
            Self::NothingToRemove { .. } => ErrorCode::ExtensionNotInstalled,
            Self::NeedsNewerFiber { .. } | Self::ApiVersion { .. } => {
                ErrorCode::ExtensionIncompatible
            }
            Self::BadVersion { .. } | Self::BadName { .. } => ErrorCode::ConfigInvalid,
            Self::ProviderMissing { .. } => ErrorCode::ExtensionMissing,
            Self::Damaged(_)
            | Self::Lua { .. }
            | Self::ModelCredential { .. }
            | Self::UndeclaredProvider { .. }
            | Self::Timeout { .. }
            | Self::Abandoned { .. }
            | Self::UnknownCallback { .. }
            | Self::BadReturn { .. }
            | Self::Stopped { .. }
            | Self::TuiTimeout
            | Self::TuiOff
            | Self::TuiNoSlot(_)
            | Self::TuiRegistration(_) => ErrorCode::ExtensionFailed,
            // A renderer that errored or returned the wrong shape
            // (`docs/errors.md`, `hook_failed`).
            Self::TuiLua(_) | Self::TuiShape(_) => ErrorCode::HookFailed,
            Self::UnknownCommand { .. } => ErrorCode::UnknownCommand,
            Self::UnknownModel { .. }
            | Self::ModelMissing { .. }
            | Self::NoModel
            | Self::NoContextWindow { .. } => ErrorCode::NoModel,
            Self::Unconfigured { .. } => ErrorCode::ModelUnconfigured,
            Self::Ambiguous { .. } => ErrorCode::ModelAmbiguous,
            Self::ScriptedStartOnly | Self::Case(_) => ErrorCode::InvalidArguments,
            Self::Credential(_) => ErrorCode::CredentialFailed,
            Self::RefreshRejected { .. } | Self::Unattended { .. } | Self::LoginTimedOut { .. } => {
                ErrorCode::AuthenticationFailed
            }
            Self::RefreshUnreachable {
                code: ErrorCode::TlsFailed,
                ..
            } => ErrorCode::TlsFailed,
            Self::RefreshUnreachable { .. } => ErrorCode::ConnectionFailed,
        }
    }
}
