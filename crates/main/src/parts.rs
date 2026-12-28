//! What a session is built from, read before it exists
//! (`docs/architecture.md`): the parts a door runs, composed once from
//! configuration, the installed providers and the credential.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use config::{Config, Sources};
use contract::diag::DebugLog as _;
use contract::diag::{Observe, Op};
use contract::events::Notice;
use contract::provider::Provider;
use contract::shapes::Failure;
use contract::{ErrorCode, ThinkingLevel};
use doors::failure;
use extensions::Providers;
use r#loop::Model;
use routing::{Here, connect_observed};

use crate::{
    compaction, failed, lua_providers, mcp_servers, placeholders, prompt_files, scripted,
    session_extensions, settings, switch,
};

/// What a session is built from, read before it exists.
pub(crate) struct Parts {
    pub(crate) sources: Sources,
    pub(crate) home: PathBuf,
    pub(crate) sessions: PathBuf,
    pub(crate) workspace: PathBuf,
    pub(crate) project: config::ProjectKey,
    /// The project's identity path, when it can name the project
    /// ([`::cli::identified_project_of`]).
    pub(crate) project_path: Option<PathBuf>,
    pub(crate) provider: Arc<dyn Provider>,
    /// Builds the session's observed model calls; `None` calls the
    /// provider directly.
    pub(crate) observe: Option<Observe>,
    /// Builds the reviewer's observed calls; `None` calls the reviewer's
    /// provider directly.
    pub(crate) reviewer_observe: Option<Observe>,
    /// The session's diagnostic writer, at the configured level.
    pub(crate) diag: Arc<log::diag::Diag>,
    pub(crate) model: Model,
    pub(crate) prompt: r#loop::PromptInputs,
    /// Who judges step 7's calls; `Err` leaves every reviewed call to a
    /// person (`docs/permissions.md`, "How it runs").
    pub(crate) reviewer: Result<r#loop::Reviewer, Failure>,
    /// Whether reviewer fallback is disabled for this session.
    pub(crate) reviewer_enabled: bool,
    /// When a reviewer block hands the call to a person.
    pub(crate) limits: r#loop::BlockLimits,
    /// The person's `reviewer.context` notes, rendered once from the
    /// session's configuration (`docs/permissions.md`, "What the person
    /// tells it").
    pub(crate) reviewer_notes: String,
    /// `budget.usd`, or none when the key is absent or not a number.
    pub(crate) budget: Option<f64>,
    /// How a failed model call is retried (`docs/model-routing.md`, "When
    /// a model call fails").
    pub(crate) retry: r#loop::Retry,
    /// `compaction.*` for the session's model.
    pub(crate) compaction: r#loop::CompactionSettings,
    /// How long an idle session waits before it exits.
    pub(crate) idle: Option<Duration>,
    /// How many cache lifetimes an idle session keeps its cache warm;
    /// `None` never warms.
    pub(crate) warm: Option<u32>,
    /// Each configured `tools."<name>".max_result_bytes`, by the tool's
    /// registered name (`docs/tools.md`, "Bounded results").
    pub(crate) caps: r#loop::ResultCaps,
    /// The person's `shell.read_only` entries, read from the session's
    /// configuration and shared with the model shell (`docs/tools.md`,
    /// "Other command-line tools").
    pub(crate) shell_read_only: crate::settings::ShellReadOnly,
    /// The person's OS sandbox settings, read from the session's
    /// configuration and shared with the model shell (`docs/sandbox.md`).
    pub(crate) sandbox: crate::settings::SandboxHandle,
    /// The session's protected paths, shared with the file tools and the
    /// model shell: confined Linux calls take their guard from it, and a
    /// stale baseline recovered at open reported in the startup notices.
    pub(crate) protection: Arc<tools::ProtectedPaths>,
    /// Client environment pairs for model shell children, restored from the
    /// session's `session_started` event on resume.
    pub(crate) session_env: Vec<String>,
    /// Every configured `file` credential source, relative paths joined
    /// with the workspace the reader reads them from
    /// (`docs/permissions.md`, "Credentials").
    pub(crate) credential_files: Vec<PathBuf>,
    /// The installed extensions, started, and their hooks.
    pub(crate) extensions: Arc<extensions::SessionExtensions>,
    /// Where the session's repository extensions are read, resolved to
    /// the workspace whose declarations count.
    pub(crate) repository: session_extensions::RepositoryScope,
    /// The session's per-path lock, shared by the file tools and `host.fs`.
    pub(crate) locks: Arc<tools::PathLocks>,
    /// What the model's context has seen: the history fold's resolved
    /// paths and whole-file hashes, seeding the session's file tools
    /// (`docs/tools.md`, "Stale files"). Empty for a new session; a resume
    /// or continuation fills it from the fold through its point.
    pub(crate) seen_files: BTreeMap<PathBuf, u64>,
    /// A rewind's or fork's parent tools list, from
    /// [`r#loop::Resumed::listed_tools`].
    pub(crate) inherited_tools: Option<(bool, std::collections::BTreeSet<String>)>,
    pub(crate) mcp: mcp_servers::Specs,
    /// MCP starts while the session extensions load; joined before tools register.
    pub(crate) pending_mcp: Option<mcp_servers::PendingMcp>,
    /// The second-model preparation, for `Loop::switcher`.
    pub(crate) switching: switch::Switching,
    /// How a `fiber:` reference resolves for this session's delegates.
    pub(crate) resolve: jobs::Resolve,
    /// The session's own thinking choice at start.
    pub(crate) switchable: r#loop::Switchable,
    /// The session model's hosted search type, such as `web_search_20250305`.
    pub(crate) web_search: Option<String>,
}

/// The per-run layer: `--model <m>` reads as a `-c model=<m>` given before
/// every `-c`, so an explicit `-c model=` wins, and among `-c` flags the
/// later one wins.
pub(crate) fn per_run(model: Option<String>, overrides: Vec<String>) -> Vec<String> {
    model
        .map(|model| format!("model={model}"))
        .into_iter()
        .chain(overrides)
        .collect()
}

/// As [`parts_in`], for the Fiber home and workspace the environment
/// names: a live session composes process extensions under its launch
/// identity, starting pending MCP before extension/provider waits.
#[allow(
    clippy::too_many_arguments,
    reason = "one entry composition: the recorded model, credential, thinking, clock, host, reads and diagnostic process"
)]
pub(crate) fn parts_with_session<'a>(
    overrides: Vec<String>,
    recorded: Option<&str>,
    recorded_credential: impl Into<crate::credential::Labels<'a>>,
    recorded_thinking: Option<ThinkingLevel>,
    clock: Arc<dyn contract::clock::Clock>,
    host: Option<Arc<extensions::HostScript>>,
    reads: Arc<switch::Reads>,
    process: log::diag::Process,
    seed: extensions::StateSeed,
    repository: session_extensions::RepositoryScope,
    launch: SessionLaunch,
    fiber: PathBuf,
) -> Result<Parts, Failure> {
    let (home, workspace) = crate::startup::startup()?;
    parts_inner(
        home,
        workspace,
        overrides,
        recorded,
        recorded_credential.into(),
        recorded_thinking,
        clock,
        host,
        prompt_files::agents_home(std::env::var_os("HOME")),
        reads,
        process,
        seed,
        repository,
        Some(launch),
        Some(fiber),
    )
}

#[allow(
    dead_code,
    clippy::too_many_arguments,
    reason = "the model/inspection/test entry keeps its established composition inputs"
)]
pub(crate) fn parts_in(
    home: PathBuf,
    workspace: PathBuf,
    overrides: Vec<String>,
    recorded: Option<&str>,
    labels: crate::credential::Labels<'_>,
    recorded_thinking: Option<ThinkingLevel>,
    clock: Arc<dyn contract::clock::Clock>,
    host: Option<Arc<extensions::HostScript>>,
    agents_home: Option<PathBuf>,
    reads: Arc<switch::Reads>,
    process: log::diag::Process,
    seed: extensions::StateSeed,
    repository: session_extensions::RepositoryScope,
) -> Result<Parts, Failure> {
    parts_inner(
        home,
        workspace,
        overrides,
        recorded,
        labels,
        recorded_thinking,
        clock,
        host,
        agents_home,
        reads,
        process,
        seed,
        repository,
        None,
        None,
    )
}

/// What a live session composes with beyond [`parts_in`]: the session's
/// id, why it started and the log cursor captured before its processes
/// started. Process activation waits and admits under this identity; a
/// required miss fails the composition before any line is written.
pub(crate) struct SessionLaunch {
    /// The session's id, as `extension_hello` carries it.
    pub id: contract::SessionId,
    /// Client environment pairs saved on `session_started` and used by model tools.
    pub env: Vec<String>,
    /// Why the session started, resent after a restart.
    pub reason: contract::events::ExtensionReason,
    /// The log cursor captured before the first process started.
    pub event_cursor: u64,
}

/// Reads the one startup configuration and constructs its diagnostic writer.
fn load_configuration(
    home: &Path,
    workspace: &Path,
    project: &config::ProjectKey,
    overrides: &[String],
    clock: Arc<dyn contract::clock::Clock>,
    process: log::diag::Process,
) -> Result<(Config, Arc<log::diag::Diag>, Vec<contract::events::Notice>), Failure> {
    // The one monotonic read the `startup.config` timer starts from,
    // taken before configuration is read so the line covers the load
    // and writer construction.
    let started = clock.now();
    let config = Config::load(Sources {
        home: home.to_path_buf(),
        workspace: workspace.to_path_buf(),
        project: project.clone(),
        overrides: overrides.to_vec(),
    })
    .map_err(|e| failed(e.code(), e))?;
    let diag = Arc::new(log::diag::Diag::new(
        home,
        process,
        if config::diagnostics_debug(&config) {
            log::diag::Level::Debug
        } else {
            log::diag::Level::Info
        },
        clock,
    ));
    drop(log::diag::timed(
        &diag,
        Op::StartupConfig,
        None,
        Some(started),
    ));
    let notices = config.notices().to_vec();
    Ok((config, diag, notices))
}

/// Settles one composition step for a live session: a failure after
/// process activation abandons what started, bounded, so no descendant
/// outlives the failed composition. Model, inspection and test paths
/// pass no launch and settle unchanged.
fn settle<T>(
    result: Result<T, Failure>,
    extensions: &extensions::SessionExtensions,
    launch: &Option<SessionLaunch>,
) -> Result<T, Failure> {
    result.inspect_err(|_| {
        if launch.is_some() {
            drop(extensions.finish_processes(&support::cancel::Token::new()));
        }
    })
}

/// Loads the session's extensions: without a launch, the registry-only
/// load model, inspection and test callers use; with one, the session
/// load that starts process extensions under the launch identity. A
/// required process miss abandons what started and fails the composition
/// before any session line is written, as a required MCP server does.
#[allow(
    clippy::too_many_arguments,
    reason = "one extension load: homes, model choice, clock, runner host and launch identity"
)]
fn load_session_extensions(
    home: &Path,
    workspace: &Path,
    project: &config::ProjectKey,
    config: &Config,
    clock: Arc<dyn contract::clock::Clock>,
    locks: Arc<dyn contract::files::PathLock>,
    host: Option<Arc<extensions::HostScript>>,
    seed: extensions::StateSeed,
    set: extensions::RepositorySet,
    launch: &Option<SessionLaunch>,
    diag: &Arc<log::diag::Diag>,
) -> Result<extensions::SessionExtensions, Failure> {
    let Some(launch) = launch else {
        // The sink installs before the first entry script runs, so an
        // entry's own `host.http` still records; at info no writer
        // passes and entry requests stay unobserved.
        return Ok(extensions::SessionExtensions::load_repository(
            home,
            config,
            clock,
            locks,
            host,
            seed,
            set,
            diag.debugging()
                .then(|| Arc::clone(diag) as Arc<dyn contract::diag::DebugLog>),
        ));
    };
    let start = extensions::StartContext {
        session_id: launch.id.clone(),
        reason: launch.reason,
        workspace: workspace.to_path_buf(),
        data_dirs: extensions::DataDirBases {
            home: home.to_path_buf(),
            project: project.clone(),
        },
        drive: None,
        event_cursor: launch.event_cursor,
    };
    let set = extensions::SessionExtensions::load_session_with_diagnostics(
        home,
        config,
        clock,
        locks,
        host,
        seed,
        set,
        start,
        BTreeSet::new(),
        // The sink installs before the first child starts, so a process
        // callback's own `host.http` still records; at info no writer
        // passes and process requests stay unobserved.
        diag.debugging()
            .then(|| Arc::clone(diag) as Arc<dyn contract::diag::DebugLog>),
    );
    if let Some(notice) = set
        .notices()
        .into_iter()
        .find(|notice| notice.code == contract::ErrorCode::ExtensionRequiredFailed)
    {
        drop(set.finish_processes(&support::cancel::Token::new()));
        return Err(Failure {
            code: contract::ErrorCode::ExtensionRequiredFailed,
            message: format!(
                "{}: {}",
                notice.extension.unwrap_or_default(),
                notice.message
            ),
            retry_after_ms: None,
            provider: None,
        });
    }
    Ok(set)
}

fn protected_paths_notice(
    report: Option<contract::shapes::ProtectedPaths>,
) -> Option<contract::events::Notice> {
    let report = report.filter(|report| !report.is_empty())?;
    let mut parts = Vec::new();
    let restored = report.restored_paths();
    if !restored.is_empty() {
        parts.push(format!("restored protected paths: {}", restored.join(", ")));
    }
    // A registration moved to quarantine was not restored: the notice says
    // where it went and how to put it back, in the words a call's own
    // warning line uses.
    parts.extend(report.moved_text());
    if !report.failed.is_empty() {
        let failed: Vec<String> = report
            .failed
            .iter()
            .map(|failure| format!("{}: {}", failure.path, failure.message))
            .collect();
        parts.push(format!(
            "could not restore protected paths: {}",
            failed.join(", ")
        ));
    }
    let code = if report.failed.is_empty() {
        ErrorCode::ProtectedPathsRestored
    } else {
        ErrorCode::ProtectedPathsRestoreFailed
    };
    Some(contract::events::Notice {
        code,
        message: parts.join("; "),
        extension: None,
    })
}

#[allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    reason = "one composition carries shared session inputs with its launch identity and recorded executable"
)]
fn parts_inner(
    home: PathBuf,
    workspace: PathBuf,
    overrides: Vec<String>,
    recorded: Option<&str>,
    labels: crate::credential::Labels<'_>,
    recorded_thinking: Option<ThinkingLevel>,
    clock: Arc<dyn contract::clock::Clock>,
    host: Option<Arc<extensions::HostScript>>,
    agents_home: Option<PathBuf>,
    reads: Arc<switch::Reads>,
    process: log::diag::Process,
    seed: extensions::StateSeed,
    repository: session_extensions::RepositoryScope,
    launch: Option<SessionLaunch>,
    fiber: Option<PathBuf>,
) -> Result<Parts, Failure> {
    let session_env = launch
        .as_ref()
        .map_or_else(Vec::new, |launch| launch.env.clone());
    let (project_path, sessions, project) = ::cli::identified_project_of(&home, &workspace)?;
    let (config, diag, mut startup_notices) = load_configuration(
        &home,
        &workspace,
        &project,
        &overrides,
        Arc::clone(&clock),
        process,
    )?;
    let tightened = config::normalize_startup_tree(&home)
        .map_err(|error| failed(ErrorCode::IoFailed, error))?;
    startup_notices.extend(tightened.into_iter().map(|directory| Notice {
        code: ErrorCode::PermissionsTightened,
        message: format!("Permissions were tightened for {}.", directory.display()),
        extension: None,
    }));
    // The protected-path module owns the home-state check and startup recovery.
    // Use wall time for Git's real child; scripted session clocks may be parked.
    let (protection, recovered_protection) = tools::ProtectedPaths::open_or_defer(
        &home,
        &workspace,
        "git",
        tools::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .map_err(|error| match error {
        tools::ProtectedPathsOpenError::Project(message) => failed(ErrorCode::IoFailed, message),
        tools::ProtectedPathsOpenError::HomeNotDirectory { path } => failed(
            ErrorCode::IoFailed,
            format!(
                "{} is not a directory, so protected-path state cannot be recorded",
                path.display()
            ),
        ),
        tools::ProtectedPathsOpenError::Recovery(source) => failed(
            ErrorCode::IoFailed,
            format!("protected-path recovery failed: {source}"),
        ),
    })?;
    if let Some(notice) = protected_paths_notice(recovered_protection) {
        startup_notices.push(notice);
    }
    // A live session starts pending MCP before extension/provider waits,
    // so the two startups overlap; other callers compose with no pending
    // start, as before. Configuration refusals stay deferred until the
    // pending start is joined, after provider credential discovery keeps
    // its existing startup order. Dropping the pending owner on any early
    // return below joins its start, then stops its servers.
    let (preloaded_mcp, pending_mcp) = match (&launch, fiber) {
        (Some(launch), Some(fiber)) => {
            let (mcp_start, mcp) = match mcp_servers::specs(&config) {
                Ok(mut mcp) => {
                    let start = Ok((
                        std::mem::take(&mut mcp.specs),
                        std::mem::take(&mut mcp.repository),
                    ));
                    (start, mcp)
                }
                Err(failure) => (Err(failure), mcp_servers::Specs::default()),
            };
            let timing = diag.debugging().then(|| diag.timings());
            // The session's sink observes each MCP request at debug; at
            // any other level the servers stay silent.
            let debug = diag
                .debugging()
                .then(|| Arc::clone(&diag) as Arc<dyn contract::diag::DebugLog>);
            let artifacts = log::SessionDir::new(&sessions, &launch.id).artifacts();
            let images = crate::builtin::session_images(fiber, &artifacts, timing.clone());
            let pending = mcp_servers::start_session_tools(
                &home,
                &workspace,
                &artifacts,
                &clock,
                &project,
                mcp_start,
                repository.skipped.clone(),
                images,
                timing,
                debug,
            )?;
            (Some(mcp), Some(pending))
        }
        _ => (None, None),
    };
    // Loading extensions runs under its own timer, from the installed
    // provider packages through the session extensions' load. The budget
    // read above stays outside, and the diagnostics below stay outside:
    // the guard ends before either.
    let extensions_timing = log::diag::timed(&diag, Op::StartupExtensions, None, None);
    // The repository set loads from the scope's workspace, or the launch
    // directory when it names none; skipped content stays out.
    let repository = session_extensions::RepositoryScope {
        workspace: Some(
            repository
                .workspace
                .clone()
                .unwrap_or_else(|| workspace.clone()),
        ),
        skipped: repository.skipped.clone(),
    };
    let set = session_extensions::repository_set(
        &home,
        &project,
        &workspace,
        &repository,
        &clock,
        // A repository copy the load prepares records its binary
        // download on the session sink; at info no writer passes.
        diag.debugging()
            .then(|| Arc::clone(&diag) as Arc<dyn contract::diag::DebugLog>),
    );
    let (providers, notices) =
        Providers::load_repository(&home, &config, &set).map_err(|e| failed(e.code(), e))?;
    let mut model_snapshot = diag
        .debugging()
        .then(|| provider_model_snapshot(&providers));
    if let Some(snapshot) = model_snapshot.as_ref() {
        let dropped = model_drops_from_notices(snapshot, &notices);
        record_model_stage(
            &diag,
            "startup.models_loaded",
            "load",
            snapshot,
            &dropped,
            &notices,
            "unmatched_load",
        );
    }
    startup_notices.extend(notices);
    let locks = Arc::new(tools::PathLocks::new());
    let session_locks: Arc<dyn contract::files::PathLock> = locks.clone();
    let mut extensions = load_session_extensions(
        &home,
        &workspace,
        &project,
        &config,
        Arc::clone(&clock),
        session_locks,
        host,
        seed,
        set,
        &launch,
        &diag,
    )?;
    drop(extensions_timing);
    // A required repository extension that did not load fails the start
    // before any session line is written.
    settle(
        session_extensions::required(&extensions),
        &extensions,
        &launch,
    )?;
    // Declared hooks with no extension to run them and any `blocking`
    // entry fail the start closed, so a guard never fails open. The hooks
    // gate reads the session's filtered repository contribution, so an
    // unapproved entry stays withheld.
    settle(
        session_extensions::missing_hooks(&config, &extensions),
        &extensions,
        &launch,
    )?;
    // The session's diagnostics, installed after load and before any
    // provider work: at debug the installed writer observes eligible
    // provider HTTP and times non-tool hook chains, and the retained sink
    // reaches provider VMs that start late. Any other level stays silent.
    if diag.debugging() {
        extensions = extensions.with_diagnostics(
            diag.timings(),
            Arc::clone(&diag) as Arc<dyn contract::diag::DebugLog>,
        );
    }
    // Routing runs under its own timer, from adding the Lua providers
    // through choosing the model, reading its credential, connecting
    // and choosing the reviewer. Unloading below stays outside: the
    // guard ends before it. A failure after entry still emits the line
    // on drop, with the unchanged error.
    let routing_timing = log::diag::timed(&diag, Op::StartupRouting, None, None);
    // One runner for every startup credential read: the session key, the
    // Lua discovery and refresh gate, and the reviewer lookup all run
    // through the session's reads, so one cancel reaches them all.
    let run = |command: &mut std::process::Command, timeout: std::time::Duration| {
        reads.credential(command, timeout, &*clock)
    };
    let lookup = placeholders::lookup(&home, &providers, clock.as_ref());
    // Lua discovery and catalog admission precede the one shared
    // placeholder fill, so templated manifest URLs survive composition.
    // Grouped: a model whose host setting has no value is left out without a
    // notice, and the model picker counts it instead; only a value that is
    // not a host raises `model_unconfigured` (`docs/errors.md`, "Registry").
    let ((naming, notices), composition) = settle(
        lua_providers::add_lua_with(
            &extensions,
            providers,
            extensions::models_dev::ComposeInputs {
                home: &home,
                config: &config,
                max_age: Some(config::refresh_after(&config)),
                now: clock.wall(),
                lookup: &lookup,
                fill: extensions::models_dev::PlaceholderFill::Grouped,
            },
            &run,
            &mut |stage, providers, stage_notices| {
                match stage {
                    lua_providers::Stage::CatalogApplied => {
                        if config::models_dev_enabled(&config) {
                            let matches = extensions::models_dev::match_counts(&home, providers);
                            diag.debug_event(
                                "models_dev_match",
                                "The models.dev catalog match counts.",
                                &matches,
                            );
                        }
                    }
                    lua_providers::Stage::LuaAdded | lua_providers::Stage::PlaceholdersFilled => {}
                }
                if let Some(previous) = model_snapshot.take() {
                    let current = provider_model_snapshot(providers);
                    let dropped = dropped_models(&previous, &current);
                    let (code, fallback_reason) = match stage {
                        lua_providers::Stage::LuaAdded => {
                            ("startup.models_lua_added", "unmatched_lua_add")
                        }
                        lua_providers::Stage::CatalogApplied => {
                            ("startup.models_catalog_applied", "unmatched_catalog_apply")
                        }
                        lua_providers::Stage::PlaceholdersFilled => (
                            "startup.models_placeholders_filled",
                            "unmatched_placeholder_fill",
                        ),
                    };
                    record_model_stage(
                        &diag,
                        code,
                        stage.name(),
                        &current,
                        &dropped,
                        stage_notices,
                        fallback_reason,
                    );
                    model_snapshot = Some(current);
                }
            },
        ),
        &extensions,
        &launch,
    )?;
    let mut providers = composition.providers;
    let catalog = composition.applied;
    startup_notices.extend(notices);
    startup_notices.extend(catalog.notices.clone());
    let model_deprecations = Arc::new(extensions::models_dev::ModelDeprecations::new(
        catalog.deprecated,
    ));
    #[cfg(not(test))]
    let catalog_fetch = extensions::models_dev::live_fetch();
    #[cfg(test)]
    let catalog_fetch: extensions::models_dev::Fetch =
        Arc::new(|_, _| Err("network disabled in tests".to_owned()));
    let _detached_catalog_refresh =
        start_catalog_refresh(home.clone(), &config, clock.wall(), catalog_fetch);
    scripted::prepare(&mut providers, &config, recorded);
    let owners = (extensions.lua_providers().iter())
        .map(|(extension, lua)| (lua.name().to_owned(), extension.clone()))
        .collect();
    // Every `file` credential source configuration declares, and every path
    // a provider's data declares its `credential()` reads, after the Lua
    // providers are added so theirs are protected too: a relative path
    // joins the workspace the reader reads it from, an absolute one stands,
    // and each resolves as a call's path does (`docs/permissions.md`,
    // "Credentials").
    let credential_files: Vec<PathBuf> = config
        .credentials()
        .credential_files(
            providers.names().filter_map(|name| providers.get(name)),
            &|name| std::env::var(name).ok(),
        )
        .into_iter()
        .map(|file| config::resolve_declared(&workspace.join(file)))
        .collect();
    // The per-run layer first (`--model`, then `-c model=`), then the
    // recorded model, then configuration's `model`
    // (`docs/model-routing.md`, "Choosing the model").
    let model = settle(
        providers.choose(recorded, &config).map_err(|error| {
            // Discovery's failed `credential()` left the asked provider
            // without models: the run fails as the credential does.
            if let Some((data, cause)) = providers.unlisted_for_credential(recorded, &config) {
                return lua_providers::credential_failure(&data, cause);
            }
            let mut failure = failed(error.code(), error);
            let notices = startup_notices
                .iter()
                .filter(|notice| !failure.message.contains(notice.message.as_str()))
                .map(|notice| format!("- {}", notice.message))
                .collect::<Vec<_>>()
                .join("\n");
            if !notices.is_empty() {
                failure.message = format!("{}\nStartup notices:\n{}", failure.message, notices);
            }
            failure
        }),
        &extensions,
        &launch,
    )?;
    if let Some(notice) = model_deprecations.notice_for(&model.reference()) {
        startup_notices.push(notice);
    }
    let model_guesses = Arc::new(extensions::models_dev::ModelGuesses::default());
    startup_notices.extend(model_guesses.notice_for(&model.reference(), model.model));
    let context_window = settle(
        settings::context_window(model.model, &model.reference()),
        &extensions,
        &launch,
    )?;
    let label = settle(labels.label(&config, model.provider), &extensions, &launch)?;
    let lua = providers.lua(&model.provider.name);
    let lua_providers::Access { key, signer, .. } = settle(
        scripted::access(model.provider, || {
            if !config
                .credentials()
                .has_credential(model.provider, &|name| std::env::var(name).ok())
            {
                // Ordinary key acquisition retains its detailed missing-source
                // diagnostic. Function providers never read stored origins.
                if matches!(
                    model.provider.credential_from,
                    config::CredentialFrom::Stored { .. }
                ) {
                    crate::credential::session_credential(
                        &config,
                        model.provider,
                        Some(&label),
                        &run,
                    )?;
                }
                return Err(crate::credential::no_label(
                    &model.provider.name,
                    &label,
                    &config.credentials().labels(model.provider),
                ));
            }
            lua_providers::session_credential(lua, model.provider, &label, || {
                if let Some(asked) = labels.asked {
                    let listed = config.credentials().labels(model.provider);
                    if !listed.iter().any(|label| label == asked) {
                        return Err(crate::credential::no_label(
                            &model.provider.name,
                            asked,
                            &listed,
                        ));
                    }
                }
                crate::credential::session_credential(&config, model.provider, Some(&label), &run)
                    .map(|(_, key)| key)
            })
            .map(|read| lua_providers::Access::new(lua, read))
        }),
        &extensions,
        &launch,
    )?;
    let session_credential = (key.clone(), signer.clone());
    let here = Here {
        workspace: workspace.clone(),
        clock: Arc::clone(&clock),
        cache_diagnostics: config.flag("cache.diagnostics", None).unwrap_or_default(),
        databricks_request_tags: config.databricks_request_tags().cloned(),
    };
    let (provider, observe) = settle(
        connect_observed(
            model,
            key,
            signer,
            lua.map(|lua| (lua, label.as_str())),
            &here,
            &diagnostics(&diag),
        ),
        &extensions,
        &launch,
    )?;
    // The provider crate knows no account, so the session names the
    // credential label on a call that could not connect
    // (`docs/errors.md`, "A failed model call").
    let provider = Arc::new(Labelled {
        inner: provider,
        label: label.clone(),
    }) as Arc<dyn Provider>;
    let observe = observe.map(|observe| {
        let label = label.clone();
        Arc::new(move |request: &contract::provider::ModelRequest, attempt| {
            Box::new(LabelledCall {
                inner: observe(request, attempt),
                label: label.clone(),
            }) as Box<dyn contract::provider::ModelCall>
        }) as Observe
    });
    // The credentials read at startup, seeding `Switching`'s keys: the
    // session's entry first, so a reviewer on its provider reuses them.
    let mut credentials: switch::Credentials = BTreeMap::new();
    credentials.insert(
        model.provider.name.clone(),
        (label.clone(), session_credential),
    );
    let choose = {
        let mut lookup =
            |provider: &config::ProviderData| -> Result<(String, lua_providers::Access), Failure> {
                let access = scripted::access(provider, || {
                    let lua = providers.lua(&provider.name);
                    if let Some((_, read)) = credentials.get(&provider.name) {
                        return Ok(lua_providers::Access::new(lua, read.clone()));
                    }
                    let label = config.credentials().credential_label(provider);
                    let read = lua_providers::session_credential(lua, provider, &label, || {
                        crate::credential::session_credential(&config, provider, None, &run)
                            .map(|(_, key)| key)
                    })?;
                    credentials.insert(provider.name.clone(), (label, read.clone()));
                    Ok(lua_providers::Access::new(lua, read))
                })?;
                // The label the access was read for: the startup map's, else the
                // provider's configured one. A scripted reviewer reads no
                // credential, so its label is only the configured default.
                let label = credentials
                    .get(&provider.name)
                    .map(|(label, _)| label.clone())
                    .unwrap_or_else(|| config.credentials().credential_label(provider));
                Ok((label, access))
            };
        choose_reviewer(&providers, &config, &model, &here, &mut lookup, Some(&diag))
    };
    // A reviewer that failed to resolve or read is not a startup error:
    // the loop gets the failure and every reviewed call escalates it,
    // with no factory (`docs/permissions.md`, "How it runs").
    let (reviewer, reviewer_observe) = match choose {
        Ok((reviewer, observe)) => (Ok(reviewer), observe),
        Err(failure) => (Err(failure), None),
    };
    drop(routing_timing);
    // Every refreshed provider the session does not use is unloaded once
    // its list is written: only the session's and the reviewer's stay
    // loaded, held by `Switching` (`docs/model-routing.md`, "Model
    // discovery"). The switch registry is `providers` holding no Lua handle.
    let loaded: Vec<_> = {
        let mut keep = vec![model.provider.name.as_str()];
        if let Some(name) = reviewer
            .as_ref()
            .ok()
            .and_then(|judge| judge.model.reference.split_once('/').map(|(name, _)| name))
        {
            keep.push(name);
        }
        extensions.retain_lua_providers(&keep);
        (extensions.lua_providers().iter())
            .map(|(_, lua)| (lua.name().to_owned(), Arc::clone(lua)))
            .collect()
    };
    extensions.retain_lua_providers(&[]);
    let extensions = Arc::new(extensions);
    let (
        patch,
        r#loop::ReloadSettings {
            limits,
            reviewer_notes,
            retry,
            compaction,
            idle_exit: idle,
            warm_cap: warm,
            budget,
        },
    ) = reload_inputs(
        &config,
        &home,
        &project,
        &extensions,
        model.model,
        &model.reference(),
        &mut startup_notices,
    );
    let thinking = settle(
        settings::thinking(
            model.thinking,
            recorded_thinking,
            &config,
            model.model,
            &model.reference(),
            &mut startup_notices,
        )
        .map_err(|e| failed(e.code, e.message)),
        &extensions,
        &launch,
    )?;
    let loader = switch::Loader {
        extensions: Arc::clone(&extensions),
        clock: Arc::clone(&clock),
        locks: locks.clone(),
        owners,
        workspace: workspace.clone(),
    };
    let switching = switch::Switching::new(
        providers.clone(),
        naming,
        config.clone(),
        credentials,
        loaded,
        loader,
        reads,
    )
    .deprecations(Arc::clone(&model_deprecations))
    .guesses(model_guesses);
    // The model's provider file loads at its credential read; other
    // provider files wait for their own first use.
    // The session log's path is set by the caller, which mints the session
    // directory after this returns.
    let mut prompt = r#loop::PromptInputs::new(
        home.clone(),
        std::env::var("SHELL").unwrap_or_else(|_| "unknown".into()),
        String::new(),
        clock,
        context_window,
    );
    prompt.time_zone = jiff::tz::TimeZone::system();
    prompt.system = patch.system;
    prompt.append = patch.append;
    prompt.agents_home = agents_home;
    prompt.docs = Some(prompt_files::docs_place(&home, env!("CARGO_PKG_VERSION")));
    prompt.fiber_home_skills = Some(config::skills_dir(&home));
    prompt.addendum = providers.addendum(&model).map(str::to_owned);
    prompt.extensions = patch.extensions;
    prompt.extension_dirs = patch.extension_dirs;
    prompt.extension_sections = patch.extension_sections;
    prompt.skills_disabled = patch.skills_disabled;
    prompt.skills_disabled_now = Some(settings::skills_disabled_reader(
        home.clone(),
        workspace.clone(),
        project.clone(),
        overrides.clone(),
    ));
    prompt.credential = crate::scripted::credential(model.provider, label);
    prompt.deferrals = patch.deferrals;
    prompt.modes = patch.modes;
    prompt.cache_lifetime = patch.cache_lifetime;
    prompt.thinking = thinking;
    // The startup notices are written with the MCP notices, after
    // `fiber_started`.
    let sandbox_settings = settings::sandbox_settings(&config, &home, &credential_files);
    if sandbox_settings.enabled
        && let Err(unavailable) = tools::sandbox_check_available(&sandbox_settings, &workspace)
    {
        // One notice names the unavailable case; deny/write overlap is a
        // bad configuration, every other case a tool error
        // (`docs/sandbox.md`, "How read denies are built").
        startup_notices.push(contract::events::Notice {
            code: unavailable.code(),
            message: format!("sandbox unavailable: {unavailable}"),
            extension: None,
        });
    }
    let sandbox = std::sync::Arc::new(std::sync::Mutex::new(sandbox_settings));
    let mut mcp = match preloaded_mcp {
        Some(mcp) => mcp,
        None => settle(mcp_servers::specs(&config), &extensions, &launch)?,
    };
    mcp.notices.splice(0..0, startup_notices);
    Ok(Parts {
        sources: Sources {
            home: home.clone(),
            workspace: workspace.clone(),
            project: project.clone(),
            overrides,
        },
        sessions,
        home,
        workspace,
        project,
        project_path,
        repository,
        provider,
        observe,
        reviewer_observe,
        diag,
        prompt,
        model: Model::from_resolved(
            model.reference(),
            model.model.cost.clone(),
            model.model.subscription,
        ),
        reviewer,
        reviewer_enabled: config.flag("reviewer.enabled", None).unwrap_or(true),
        limits,
        reviewer_notes,
        budget,
        retry,
        compaction,
        idle,
        warm,
        caps: settings::result_caps(&config),
        shell_read_only: std::sync::Arc::new(std::sync::Mutex::new(settings::shell_read_only(
            &config,
        ))),
        sandbox,
        protection,
        session_env,
        credential_files,
        locks,
        extensions,
        mcp,
        pending_mcp,
        switching,
        // The startup model's `:level` suffix, if any: a resume with
        // `--model <m>:<level>` passes one with its per-run model, else the
        // loop keeps its seeded choice, the recorded one.
        switchable: r#loop::Switchable {
            chosen: model.thinking,
        },
        resolve: crate::delegates::resolver(&providers, &config, &model.reference()),
        web_search: model.model.web_search.clone(),
        seen_files: BTreeMap::new(),
        inherited_tools: None,
    })
}

type ProviderModels = BTreeMap<String, BTreeSet<String>>;

/// The model ids currently retained by each provider, sorted for diagnostics.
fn provider_model_snapshot(providers: &Providers) -> ProviderModels {
    providers
        .names()
        .map(|name| {
            (
                name.to_owned(),
                providers
                    .data(name)
                    .models
                    .into_iter()
                    .map(|model| model.id)
                    .collect(),
            )
        })
        .collect()
}

/// Model ids removed from the prior provider snapshot by one composition stage.
fn dropped_models(before: &ProviderModels, after: &ProviderModels) -> ProviderModels {
    before
        .iter()
        .filter_map(|(provider, models)| {
            let dropped: BTreeSet<_> = models
                .iter()
                .filter(|id| {
                    !after
                        .get(provider)
                        .is_some_and(|current| current.contains(*id))
                })
                .cloned()
                .collect();
            (!dropped.is_empty()).then(|| (provider.clone(), dropped))
        })
        .collect()
}

/// Model ids named by the load notices, the only record of models already
/// removed before the first provider snapshot.
fn model_drops_from_notices(snapshot: &ProviderModels, notices: &[Notice]) -> ProviderModels {
    let mut dropped = ProviderModels::new();
    for notice in notices {
        let mut remaining = notice.message.as_str();
        while let Some((_, after_open)) = remaining.split_once('`') {
            let Some((reference, after_close)) = after_open.split_once('`') else {
                break;
            };
            if let Some((provider, id)) = reference.split_once('/')
                && snapshot.contains_key(provider)
                && !id.is_empty()
            {
                dropped
                    .entry(provider.to_owned())
                    .or_default()
                    .insert(id.to_owned());
            }
            remaining = after_close;
        }
    }
    dropped
}

/// The safe reason word for a stage notice that left a model out.
fn leave_out_cause(notice: &Notice) -> Option<&'static str> {
    if notice.code == ErrorCode::ModelOmitted {
        Some("omitted")
    } else if notice.code == ErrorCode::ExtensionFailed {
        Some("unlisted")
    } else if notice.code == ErrorCode::ModelInvalid {
        Some("invalid")
    } else if notice.code == ErrorCode::ModelUnconfigured {
        Some("unfilled_placeholder")
    } else {
        None
    }
}

/// Writes one model-composition line with the stage's removed ids and safe
/// reason words. A stage-specific word covers a missing notice.
fn record_model_stage(
    diag: &log::diag::Diag,
    code: &'static str,
    stage: &'static str,
    current: &ProviderModels,
    dropped: &ProviderModels,
    notices: &[Notice],
    fallback_reason: &'static str,
) {
    let names: BTreeSet<_> = current.keys().chain(dropped.keys()).cloned().collect();
    let providers: BTreeMap<_, _> = names
        .into_iter()
        .map(|provider| {
            let left_out: Vec<_> = dropped
                .get(&provider)
                .into_iter()
                .flatten()
                .map(|id| {
                    let reference = format!("`{provider}/{id}`");
                    let reason = notices
                        .iter()
                        .filter(|notice| notice.message.contains(&reference))
                        .find_map(leave_out_cause)
                        .unwrap_or(fallback_reason);
                    serde_json::json!({"id": id, "reason": reason})
                })
                .collect();
            (
                provider.clone(),
                serde_json::json!({
                    "count": current.get(&provider).map_or(0, BTreeSet::len),
                    "left_out": left_out,
                }),
            )
        })
        .collect();
    let data = serde_json::json!({"stage": stage, "providers": providers});
    diag.debug_event(code, "A provider model composition stage completed.", &data);
}

fn start_catalog_refresh(
    home: PathBuf,
    config: &Config,
    now: std::time::SystemTime,
    fetch: extensions::models_dev::Fetch,
) -> Option<std::thread::JoinHandle<()>> {
    extensions::models_dev::spawn_if_due(
        home,
        config::models_dev_enabled(config),
        Some(config::refresh_after(config)),
        now,
        fetch,
    )
}

pub(crate) fn reload_inputs(
    config: &Config,
    home: &std::path::Path,
    project: &config::ProjectKey,
    extensions: &extensions::SessionExtensions,
    model: &config::ModelData,
    reference: &str,
    notices: &mut Vec<contract::events::Notice>,
) -> (r#loop::PromptPatch, r#loop::ReloadSettings) {
    (
        r#loop::PromptPatch {
            system: config::system_prompt(home, project),
            append: config::append_prompt(home, project),
            extensions: extensions.prompts(),
            extension_dirs: extensions.dirs(),
            extension_sections: extensions.sections(project),
            skills_disabled: config.union_list("skills.disabled"),
            deferrals: settings::deferrals(config, notices),
            modes: settings::tool_modes(config),
            cache_lifetime: settings::cache_lifetime(config, reference),
        },
        r#loop::ReloadSettings {
            limits: settings::block_limits(config),
            reviewer_notes: config.reviewer_context(),
            retry: settings::retry_policy(config),
            compaction: compaction::compaction_settings(config, reference),
            idle_exit: Some(settings::idle_exit(config)),
            warm_cap: scripted::warm(model, settings::warm(config)),
            budget: config
                .get("budget.usd", None)
                .and_then(|(value, _)| value.as_f64()),
        },
    )
}

/// The reviewer's model: `routing::reviewer`'s lookup, where no source is
/// `no_model` with the loop's message. A missing reviewer is not a startup
/// error: the loop gets it, and every reviewed call escalates it
/// (`docs/permissions.md`, "How it runs").
pub(crate) fn reviewer_model<'a>(
    providers: &'a Providers,
    config: &Config,
    session: &extensions::Model<'_>,
) -> Result<extensions::Model<'a>, Failure> {
    routing::reviewer::model(providers, config, session)?
        .ok_or_else(|| missing_reviewer(config, session))
}

// A successful lookup with no model means either no reference existed, or
// the default resolved to the session model and was deliberately skipped.
fn missing_reviewer(config: &Config, session: &extensions::Model<'_>) -> Failure {
    let message = if routing::reviewer::reference(config, session).is_some() {
        r#loop::SAME_MODEL_MESSAGE
    } else {
        r#loop::NO_MODEL_MESSAGE
    };
    failure(ErrorCode::NoModel, message)
}

/// The session's `Diag` as routing's observed factories take it: the writer
/// and the connector timing, both from the one shared `Diag`.
pub(crate) fn diagnostics(diag: &Arc<log::diag::Diag>) -> routing::Diagnostics {
    routing::Diagnostics {
        log: Arc::clone(diag) as Arc<dyn contract::diag::DebugLog>,
        timings: diag.timings(),
    }
}

/// Who judges step 7's calls: `reviewer.model` when set, else the session
/// provider's own `providers."<name>".reviewer_model`, else the package's
/// `reviewer_model`, else no reviewer at all. A failure to
/// resolve the model or to read its credential is not a startup error: the
/// loop gets it, and every reviewed call escalates it
/// (`docs/permissions.md`, "How it runs"). There is no automatic fallback
/// to the session's own model: only an explicit pick may name it.
/// A provider or package default that resolves to the session's own model
/// yields no reviewer.
/// `credential` reads the startup map first, then the
/// provider's configured label, so a reviewer on the session's own provider
/// reuses the session's key and signer, and a `command` credential runs once
/// per process; a switch passes the access its read returned
/// (`docs/model-routing.md`, "Keys, tokens and OAuth"). The lookup returns
/// the label beside the access, so the reviewer's quota is fetched for the
/// account the lookup read (`docs/tools.md`, "Provider quota").
pub(crate) fn choose_reviewer(
    providers: &Providers,
    config: &Config,
    session: &extensions::Model<'_>,
    here: &Here,
    credential: &mut impl FnMut(
        &config::ProviderData,
    ) -> Result<(String, lua_providers::Access), Failure>,
    diag: Option<&Arc<log::diag::Diag>>,
) -> Result<(r#loop::Reviewer, Option<Observe>), Failure> {
    let diag = diag.map(diagnostics);
    let chosen =
        routing::reviewer::choose(providers, config, session, here, credential, diag.as_ref())?
            .ok_or_else(|| missing_reviewer(config, session))?;
    let model = chosen.model;
    Ok((
        r#loop::Reviewer {
            provider: chosen.provider,
            model: Model::from_resolved(
                model.reference(),
                model.model.cost.clone(),
                model.model.subscription,
            ),
            cache_lifetime: settings::cache_lifetime(config, &model.reference()),
            context_window: chosen.context_window,
            thinking_levels: model.model.thinking_levels.clone(),
        },
        chosen.observe,
    ))
}

/// The session's provider, naming the credential `label` on a model call
/// that could not connect.
///
/// debt: wraps the startup route only; the route `switch.rs` builds after a
/// model or credential switch stays unlabelled, upgrade when a switch needs
/// the label (wrap its provider and observe with `got.label`).
struct Labelled {
    inner: Arc<dyn Provider>,
    label: String,
}

impl Provider for Labelled {
    fn call(
        &self,
        request: &contract::provider::ModelRequest,
    ) -> Box<dyn contract::provider::ModelCall> {
        Box::new(LabelledCall {
            inner: self.inner.call(request),
            label: self.label.clone(),
        })
    }

    fn wire_tools(
        &self,
        tools: &[contract::provider::ToolDefinition],
    ) -> Vec<serde_json::Map<String, serde_json::Value>> {
        self.inner.wire_tools(tools)
    }

    fn cost_lookup(&self) -> Option<Arc<dyn contract::provider::CostLookup>> {
        self.inner.cost_lookup()
    }

    fn defers(&self) -> bool {
        self.inner.defers()
    }

    fn warms(&self, request: &contract::provider::ModelRequest) -> bool {
        self.inner.warms(request)
    }
}

/// One model call of [`Labelled`].
struct LabelledCall {
    inner: Box<dyn contract::provider::ModelCall>,
    label: String,
}

impl contract::provider::ModelCall for LabelledCall {
    #[allow(
        clippy::result_large_err,
        reason = "the seam returns the call's error by value"
    )]
    fn run(
        &self,
        sink: &mut dyn FnMut(contract::provider::Delta),
    ) -> Result<contract::provider::Reply, contract::provider::CallError> {
        self.inner.run(sink).map_err(|error| match error {
            contract::provider::CallError::Failed {
                failure,
                should_retry,
                usage,
            } => contract::provider::CallError::Failed {
                failure: name_account(failure, &self.label),
                should_retry,
                usage,
            },
            cancelled @ contract::provider::CallError::Cancelled { .. } => cancelled,
        })
    }

    fn cancel(&self) {
        self.inner.cancel();
    }
}

/// `failure` with ` (label `<label>`)` before its closing full stop when it
/// is a model call that could not reach its host
/// (`docs/errors.md`, "A failed model call"); any other failure unchanged.
fn name_account(mut failure: Failure, label: &str) -> Failure {
    if failure.code == ErrorCode::ConnectionFailed
        && failure.message.contains(" could not be reached: ")
        && let Some(said) = failure.message.strip_suffix('.')
    {
        failure.message = format!("{said} (label `{label}`).");
    }
    failure
}

#[cfg(test)]
#[path = "parts_tests.rs"]
mod tests;
