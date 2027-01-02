//! `fiber extension install`, `update`, `remove`, `reinstall` and `list`
//! (`docs/extensions.md`, "Installing"): install fetches and checks an
//! extension and its dependencies, shows what they register and asks
//! before going ahead in a terminal; update moves one or every installed
//! extension to its newest tag; remove deletes an extension and what
//! nothing else uses; list names what is installed. `main` parses argv
//! and dispatches here; this crate takes plain values.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract::clock::Clock;
use extensions::{Origin, Provenance, Request, approved_extension, approved_extensions};

use crate::update::{Channel, ReleaseBases};
use crate::{CliError, finish, finish_code, write_line};

pub(crate) mod approve;

/// The extensions installed and the outcome text for the model picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstPartyInstall {
    /// Each extension put in place.
    pub installed: Vec<String>,
    /// The install summary, one line per element.
    pub summary: Vec<String>,
    /// Providers whose selected credential is missing or unreadable.
    pub login: Vec<LoginNeed>,
}

/// A provider needing a key, or whose key could not be checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginNeed {
    /// The provider to pass to `fiber login`.
    pub provider: String,
    /// A credential-read failure; absent when the key is missing.
    pub error: Option<String>,
}

/// The commit a published release requires for its own extension tag.
/// Local builds remain unchecked even when their version matches a release.
pub fn extension_release_commit(running_commit: Option<&str>) -> Option<&str> {
    release_commit(option_env!("FIBER_RELEASE_BUILD"), running_commit)
}

fn release_commit<'a>(marker: Option<&str>, commit: Option<&'a str>) -> Option<&'a str> {
    marker.and(commit).filter(|commit| !commit.is_empty())
}

/// The running version and its established published-release identity.
#[derive(Clone, Copy)]
pub struct ExtensionRelease<'a> {
    /// The running Fiber version.
    pub version: &'a str,
    /// The expected commit, absent for local builds.
    pub commit: Option<&'a str>,
}

/// Installs the first-party package serving a provider, without asking.
/// The plan's binary downloads record on `debug`; `None` stays silent.
pub fn install_first_party(
    home: &Path,
    config: &config::Config,
    provider: &str,
    fiber_version: &str,
    origin: &Origin,
    clock: &dyn Clock,
    debug: Option<Arc<dyn contract::diag::DebugLog>>,
) -> Result<FirstPartyInstall, CliError> {
    install_first_party_with_release_commit(
        home,
        config,
        provider,
        ExtensionRelease {
            version: fiber_version,
            commit: None,
        },
        origin,
        clock,
        debug,
    )
}

/// Installs a provider package with an already established published-release identity.
pub fn install_first_party_with_release_commit(
    home: &Path,
    config: &config::Config,
    provider: &str,
    release: ExtensionRelease<'_>,
    origin: &Origin,
    clock: &dyn Clock,
    debug: Option<Arc<dyn contract::diag::DebugLog>>,
) -> Result<FirstPartyInstall, CliError> {
    let package =
        extensions::serving_package(provider).ok_or_else(|| CliError::NoFirstPartyPackage {
            provider: provider.to_owned(),
        })?;
    let plan = extensions::plan_with_release_commit(
        home,
        &Request::Install(package.to_owned()),
        release.version,
        release.commit,
        origin,
        clock,
    )
    .map_err(CliError::from)
    .map(|plan| plan.with_diagnostics(debug))?;
    let summary = plan
        .damaged()
        .iter()
        .map(extensions::Damaged::skipped)
        .chain(plan.moved_tags().map(ToString::to_string))
        .chain(
            approve::summary_text(&summaries(&plan))
                .lines()
                .map(str::to_owned),
        )
        .collect();
    let (providers, _) = extensions::Providers::load_planned(home, &plan)?;
    let names: std::collections::BTreeSet<_> = plan
        .items()
        .flat_map(|item| item.providers.iter().map(|data| data.name.as_str()))
        .collect();
    let credentials = config.credentials();
    let mut login = Vec::new();
    for name in names {
        let Some(data) = providers.get(name) else {
            continue;
        };
        let label = credentials.credential_label(data);
        let need = match credentials.key_presence(data, &label, &|var| std::env::var(var).ok()) {
            Ok(config::Presence::Present | config::Presence::Unchecked) => None,
            Ok(config::Presence::Absent | config::Presence::Empty) => Some(LoginNeed {
                provider: name.to_owned(),
                error: None,
            }),
            Err(error) => Some(LoginNeed {
                provider: name.to_owned(),
                error: Some(error.to_string()),
            }),
        };
        if let Some(need) = need {
            login.push(need);
        }
    }
    let installed = plan.commit()?;
    Ok(FirstPartyInstall {
        installed,
        summary,
        login,
    })
}

struct ScopedInstall {
    workspace: PathBuf,
    project: config::ProjectKey,
}

/// What a command asks on and reports to: whether stdin is a terminal,
/// stdin, and stderr. Shared with `update`, whose terminal question asks
/// through the same seam: `terminal` from `stdin.is_terminal()` at the
/// call site, `input` its lock, `err` standard error. Stays `pub` for the
/// `fiber update` dispatch in `main`, which builds it at the call site.
pub struct Io<'a> {
    /// Whether stdin is a terminal: without one there is no question.
    pub terminal: bool,
    /// Standard input, to read the answer from.
    pub input: &'a mut dyn BufRead,
    /// Standard error, to print the question on.
    pub err: &'a mut dyn Write,
}

/// `fiber extension install <name or path>`: fetches and checks the
/// extension and its dependencies, shows what they register and asks
/// when stdin is a terminal, and prints each name installed.
pub fn extension_install(
    name_or_path: &str,
    project: bool,
    fiber_version: &str,
    clock: &dyn Clock,
) -> i32 {
    extension_install_with_commit(name_or_path, project, fiber_version, None, clock)
}

/// Installs an extension using the running binary's release identity.
pub fn extension_install_with_commit(
    name_or_path: &str,
    project: bool,
    fiber_version: &str,
    running_commit: Option<&str>,
    clock: &dyn Clock,
) -> i32 {
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let ran = config::fiber_home_from_env()
        .map_err(CliError::from)
        .and_then(|home| {
            let scope = if project {
                let workspace = std::env::current_dir().map_err(CliError::ExtensionDirectory)?;
                let (_, project) = crate::project_of(&home, &workspace)?;
                Some(ScopedInstall { workspace, project })
            } else {
                None
            };
            let request = if extensions::is_path(name_or_path) {
                Request::Path(PathBuf::from(name_or_path))
            } else {
                Request::Install(name_or_path.to_owned())
            };
            install_with_release_commit(
                &home,
                request,
                scope.as_ref(),
                ExtensionRelease {
                    version: fiber_version,
                    commit: extension_release_commit(running_commit),
                },
                &Origin::github(),
                clock,
                Io {
                    terminal,
                    input: &mut stdin.lock(),
                    err: &mut io::stderr(),
                },
            )
        });
    finish_code(ran)
}

/// `fiber extension update [<name>]`: a first-party extension is staged from
/// the selected release archive; a third-party name keeps its Git update
/// path. With no name, installed archive members and other installed
/// extensions are planned together when any first-party archive member is
/// installed.
struct ExtensionUpdateContext<'a> {
    fiber_version: &'a str,
    running_commit: Option<&'a str>,
    channel: Channel,
    bases: &'a ReleaseBases,
    origin: &'a Origin,
    clock: &'a dyn Clock,
}

/// The release-base-aware `fiber extension update` entry used by `main` for
/// its hidden fixture URL.
pub fn extension_update_with_bases(
    name: Option<&str>,
    fiber_version: &str,
    running_commit: Option<&str>,
    bases: &ReleaseBases,
    clock: &dyn Clock,
) -> i32 {
    let channel = match crate::update::resolve_channel(
        None,
        std::env::var("FIBER_CHANNEL").ok().as_deref(),
    ) {
        Ok(channel) => channel,
        Err(error) => {
            writeln!(io::stderr(), "fiber: {error}").unwrap_or(());
            return 2;
        }
    };
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let ran = config::fiber_home_from_env()
        .map_err(CliError::from)
        .and_then(|home| {
            update_from_channel(
                &home,
                name,
                ExtensionUpdateContext {
                    fiber_version,
                    running_commit,
                    channel,
                    bases,
                    origin: &Origin::github(),
                    clock,
                },
                Io {
                    terminal,
                    input: &mut stdin.lock(),
                    err: &mut io::stderr(),
                },
            )
        });
    finish_code(ran)
}

/// Resolves the command's source and commits updates only after the shared
/// approval step. Archive members follow the same selected release as
/// `fiber update`; third-party names continue to use Git, as does every name
/// on a version with no published release.
fn update_from_channel(
    home: &Path,
    name: Option<&str>,
    context: ExtensionUpdateContext<'_>,
    io: Io<'_>,
) -> Result<i32, CliError> {
    let ExtensionUpdateContext {
        fiber_version,
        running_commit,
        channel,
        bases,
        origin,
        clock,
    } = context;
    if let Some(name) = name {
        let archive_member = first_party_archive_extension(name)
            && extensions::list(home, clock)?.installed.iter().any(|item| {
                item.name == config::full_name(name)
                    && matches!(&item.provenance, Provenance::Git { .. })
            });
        if !archive_member {
            return update_named_git(home, name, fiber_version, origin, clock, io);
        }
    } else {
        let listing = extensions::list(home, clock)?;
        if !listing.installed.iter().any(|item| {
            first_party_archive_extension(&item.name)
                && matches!(&item.provenance, Provenance::Git { .. })
        }) {
            return update_all(home, fiber_version, origin, clock, io);
        }
    }

    let writer = std::env::current_dir()
        .ok()
        .and_then(|workspace| crate::debug_writer::cli_writer(home, &workspace));
    let observe = extensions::Observe {
        debug: writer,
        clock,
    };
    let (selected, _) =
        crate::update::release_version(fiber_version, running_commit, channel, bases, &observe)?;
    if crate::update::unpublished(&selected, channel, bases, &observe)? {
        return match name {
            Some(name) => update_named_git(home, name, fiber_version, origin, clock, io),
            None => update_all(home, fiber_version, origin, clock, io),
        };
    }
    let Io {
        terminal,
        input,
        err,
    } = io;
    let crate::update::SelectedRelease {
        version, commit, ..
    } = selected;
    let staged = extensions::stage_extensions_update_observed_with_commit(
        home,
        &extensions::Target {
            base: format!("{}/releases", bases.web.trim_end_matches('/')),
            api: bases.api.clone(),
            version,
            // The extension-only stage does not select a Fiber binary archive.
            triple: String::new(),
        },
        origin,
        clock,
        name,
        commit.as_deref(),
        &observe,
    )?;
    for hit in staged.plan().damaged() {
        writeln!(err, "fiber: {}", hit.skipped()).unwrap_or(());
    }
    report_moved_tags(staged.plan(), err);
    let summaries = summaries(staged.plan());
    if !summaries.is_empty() && !approve::install_approved(&summaries, terminal, input, err)? {
        writeln!(err, "fiber: nothing was installed.").unwrap_or(());
        return Ok(1);
    }
    for name in staged.commit()? {
        writeln!(err, "fiber: installed {name}").unwrap_or(());
    }
    Ok(0)
}

fn first_party_archive_extension(typed: &str) -> bool {
    let name = config::full_name(typed);
    config::short_name(&name) != name
        && (name.starts_with("github.com/aakshintala/fiber/extensions/")
            || name.starts_with("github.com/aakshintala/fiber/providers/"))
}

fn update_named_git(
    home: &Path,
    name: &str,
    fiber_version: &str,
    origin: &Origin,
    clock: &dyn Clock,
    io: Io<'_>,
) -> Result<i32, CliError> {
    let Io {
        terminal,
        input,
        err,
    } = io;
    let plan = plan_request(
        home,
        Request::Update(name.to_owned()),
        fiber_version,
        origin,
        clock,
    )?;
    let writer = std::env::current_dir()
        .ok()
        .and_then(|workspace| crate::debug_writer::cli_writer(home, &workspace));
    let plan = plan.with_diagnostics(writer);
    for hit in plan.damaged() {
        writeln!(err, "fiber: {}", hit.skipped()).unwrap_or(());
    }
    report_update(commit_plan(home, None, plan, terminal, input, err), err)
}

/// `fiber extension remove <name>`: in the launch project, never's a
/// declared repository extension for its current content, so it is not
/// offered again until its content changes; anything else removes a
/// personal install. In a terminal it asks before deleting; without a
/// terminal it refuses unless `yes` is true.
pub fn extension_remove(name: &str, yes: bool, clock: &dyn Clock) -> i32 {
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let ran = config::fiber_home_from_env()
        .map_err(CliError::from)
        .and_then(|home| {
            let workspace = std::env::current_dir().map_err(CliError::ExtensionDirectory)?;
            remove_in(
                &home,
                &workspace,
                name,
                yes,
                clock,
                Io {
                    terminal,
                    input: &mut stdin.lock(),
                    err: &mut io::stderr(),
                },
            )
        });
    finish_code(ran)
}

/// `fiber extension reinstall <name>`: removes the extension and installs
/// it again from its recorded source and commit, or from `<name>` as given
/// when it is damaged, asking first in a terminal.
pub fn extension_reinstall(name: &str, fiber_version: &str, clock: &dyn Clock) -> i32 {
    let stdin = io::stdin();
    let terminal = stdin.is_terminal();
    let ran = config::fiber_home_from_env()
        .map_err(CliError::from)
        .and_then(|home| {
            install(
                &home,
                Request::Reinstall(name.to_owned()),
                None,
                fiber_version,
                &Origin::github(),
                clock,
                Io {
                    terminal,
                    input: &mut stdin.lock(),
                    err: &mut io::stderr(),
                },
            )
        });
    finish_code(ran)
}

/// `fiber extension list`: one line per installed extension: name,
/// version and commit; then one line per approved repository extension
/// of the launch project: name, version, `repository`, the project,
/// the declared path and the approved content hash.
pub fn extension_list(clock: &dyn Clock) -> i32 {
    let ran = config::fiber_home_from_env()
        .map_err(CliError::from)
        .and_then(|home| {
            let workspace = std::env::current_dir().map_err(CliError::ExtensionDirectory)?;
            list_in(
                &home,
                &workspace,
                clock,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        });
    finish(ran)
}

fn install(
    home: &Path,
    request: Request,
    scope: Option<&ScopedInstall>,
    fiber_version: &str,
    origin: &Origin,
    clock: &dyn Clock,
    io: Io<'_>,
) -> Result<i32, CliError> {
    install_with_release_commit(
        home,
        request,
        scope,
        ExtensionRelease {
            version: fiber_version,
            commit: None,
        },
        origin,
        clock,
        io,
    )
}

fn install_with_release_commit(
    home: &Path,
    request: Request,
    scope: Option<&ScopedInstall>,
    release: ExtensionRelease<'_>,
    origin: &Origin,
    clock: &dyn Clock,
    io: Io<'_>,
) -> Result<i32, CliError> {
    let Io {
        terminal,
        input,
        err,
    } = io;
    let plan = extensions::plan_with_release_commit(
        home,
        &request,
        release.version,
        release.commit,
        origin,
        clock,
    )?;
    // The plan's binary downloads record on the one-shot writer at
    // debug; building it is best-effort and never fails the install.
    let writer = std::env::current_dir()
        .ok()
        .and_then(|workspace| crate::debug_writer::cli_writer(home, &workspace));
    let plan = plan.with_diagnostics(writer);
    // The plan's damaged directories are named before approval, so a
    // declined or failed install still names them.
    for hit in plan.damaged() {
        writeln!(err, "fiber: {}", hit.skipped()).unwrap_or(());
    }
    // Only a plain install names what stays off: a scoped one turns the
    // extension off elsewhere on purpose.
    let plain = scope.is_none() && matches!(request, Request::Install(_) | Request::Path(_));
    let planned: Vec<String> = plan.items().map(|item| item.name.clone()).collect();
    let code = report_install(commit_plan(home, scope, plan, terminal, input, err), err)?;
    if plain && code == 0 {
        report_still_off(home, planned, clock, err);
    }
    Ok(code)
}

/// One line for each of `planned`, and of the installed extensions they
/// depend on, whose global `enabled` key is `false`, naming the command
/// that turns it on by default.
fn report_still_off(home: &Path, planned: Vec<String>, clock: &dyn Clock, err: &mut dyn Write) {
    // The install has already happened, so neither a listing nor a
    // configuration that does not read may fail it.
    let installed = extensions::list(home, clock).map_or_else(|_| Vec::new(), |l| l.installed);
    // A dependency the plan left as installed is not among its items.
    let mut names: std::collections::BTreeSet<String> = planned.iter().cloned().collect();
    let mut unread = planned;
    while let Some(name) = unread.pop() {
        for ext in installed.iter().filter(|ext| ext.name == name) {
            for dep in ext.depends.keys() {
                if names.insert(dep.clone()) {
                    unread.push(dep.clone());
                }
            }
        }
    }
    for name in &names {
        let short = config::short_name(name);
        let key = format!("extensions.\"{short}\".enabled");
        if let Ok(Some(serde_json::Value::Bool(false))) = config::get_global(home, &key) {
            // Single quotes keep the shell from eating the key's own.
            let quoted = key.replace('\'', "'\\''");
            writeln!(
                err,
                "fiber: {short} is still off except in projects that turn it on; `fiber config set '{quoted}' true` turns it on by default, and a project that sets the key itself keeps its own value."
            )
            .unwrap_or(());
        }
    }
}

pub(crate) fn update_all(
    home: &Path,
    fiber_version: &str,
    origin: &Origin,
    clock: &dyn Clock,
    io: Io<'_>,
) -> Result<i32, CliError> {
    let Io {
        terminal,
        input,
        err,
    } = io;
    let listing = extensions::list(home, clock)?;
    // The member binaries record on the one-shot writer at debug;
    // building it is best-effort and never fails the update.
    let writer = std::env::current_dir()
        .ok()
        .and_then(|workspace| crate::debug_writer::cli_writer(home, &workspace));
    // Each damaged directory is named once here; the per-extension
    // installs below stay silent about them.
    for hit in &listing.damaged {
        writeln!(err, "fiber: {}", hit.skipped()).unwrap_or(());
    }
    let mut reported = std::collections::BTreeSet::new();
    for ext in &listing.installed {
        let plan = plan_request(
            home,
            Request::UpdateAll(ext.name.clone()),
            fiber_version,
            origin,
            clock,
        )
        .map(|plan| plan.with_diagnostics(writer.clone()))?;
        let code = report_update(
            commit_plan_reporting(home, None, plan, terminal, input, err, &mut reported),
            err,
        )?;
        if code != 0 {
            return Ok(code);
        }
    }
    Ok(0)
}

fn remove(
    home: &Path,
    typed: &str,
    yes: bool,
    clock: &dyn Clock,
    io: Io<'_>,
) -> Result<i32, CliError> {
    let Io {
        terminal,
        input,
        err,
    } = io;
    let removal = extensions::removal(home, typed, clock)?;
    let approved =
        approve::remove_approved(&removal.names, &removal.data, yes, terminal, input, err)?;
    if !approved {
        writeln!(err, "fiber: nothing was removed.").unwrap_or(());
        return Ok(1);
    }
    let names = removal.names.clone();
    removal.commit()?;
    for name in names {
        writeln!(err, "fiber: removed {name}").unwrap_or(());
    }
    Ok(0)
}

/// Whether the workspace's repository declares an extension: the project
/// key costs a `git` call, so it is computed only then (ruling 17). A
/// declaration that does not read still counts as declaring, so the
/// repository path reports the failure as today.
fn declares_extensions(home: &Path, workspace: &Path) -> bool {
    match config::declared(workspace, home) {
        Ok(declared) => !declared.extensions.is_empty(),
        Err(_) => true,
    }
}

/// The launch project's key, or `None` when the workspace declares no
/// extension and the repository path is skipped.
fn repository_project(
    home: &Path,
    workspace: &Path,
) -> Result<Option<config::ProjectKey>, CliError> {
    if !declares_extensions(home, workspace) {
        return Ok(None);
    }
    crate::project_of(home, workspace).map(|(_, project)| Some(project))
}

/// `fiber extension list` in `workspace`: the personal lines, then one
/// row per declared extension this project approved, at its current
/// content: name, version, `repository`, the project, the declared
/// path and the content hash. A declaration that does not read names
/// itself once and leaves the personal lines alone.
fn list_in(
    home: &Path,
    workspace: &Path,
    clock: &dyn Clock,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), CliError> {
    let Some(project) = repository_project(home, workspace)? else {
        return list(home, clock, out);
    };
    let approved = match approved_extensions(home, &project, workspace, clock) {
        Ok(approved) => approved,
        Err(e) => {
            writeln!(err, "fiber: {e}").unwrap_or(());
            Vec::new()
        }
    };
    list(home, clock, out)?;
    for entry in &approved {
        // A closed stdout leaves nobody to tell.
        write_line(
            out,
            &format!(
                "{} {} repository {} {} {}",
                entry.name,
                entry.version,
                worktree::project(workspace).display(),
                entry.path,
                entry.hash
            ),
        )
        .unwrap_or(());
    }
    Ok(())
}

/// `fiber extension remove <name>` in `workspace`: a declared extension
/// whose current content this project approved is recorded never for
/// that content, so it is not offered again until its content changes;
/// the pinned copy, a personal install of the same name and its data
/// stay. Anything else falls through to the personal removal. In a
/// terminal it asks before deleting; without a terminal it refuses unless
/// `yes` is true.
fn remove_in(
    home: &Path,
    workspace: &Path,
    typed: &str,
    yes: bool,
    clock: &dyn Clock,
    io: Io<'_>,
) -> Result<i32, CliError> {
    let Io {
        terminal,
        input,
        err,
    } = io;
    let project = repository_project(home, workspace)?;
    let found = match &project {
        Some(project) => match approved_extension(home, project, workspace, typed, clock) {
            Ok(found) => found,
            Err(e) => {
                writeln!(err, "fiber: {e}").unwrap_or(());
                None
            }
        },
        None => None,
    };
    let (Some(project), Some((item, digest))) = (project, found) else {
        return remove(
            home,
            typed,
            yes,
            clock,
            Io {
                terminal,
                input,
                err,
            },
        );
    };
    if !approve::remove_approved(
        std::slice::from_ref(&item.name),
        &[],
        yes,
        terminal,
        input,
        err,
    )? {
        writeln!(err, "fiber: nothing was removed.").unwrap_or(());
        return Ok(1);
    }
    extensions::Store::never_in(home, &project, &item, &digest)?;
    writeln!(
        err,
        "fiber: removed {} from this project; it is not offered again until its content changes",
        item.name
    )
    .unwrap_or(());
    Ok(0)
}

fn list(home: &Path, clock: &dyn Clock, out: &mut dyn Write) -> Result<(), CliError> {
    let listing = extensions::list(home, clock)?;
    for hit in &listing.damaged {
        write_line(out, &format!("{hit}")).unwrap_or(());
    }
    for i in &listing.installed {
        let commit = match &i.provenance {
            Provenance::Git { commit } => commit.as_str(),
            Provenance::Path(_) => "local",
        };
        // A closed stdout leaves nobody to tell.
        write_line(out, &format!("{} {} {commit}", i.name, i.version)).unwrap_or(());
    }
    Ok(())
}

fn report_install(
    result: Result<Option<Vec<String>>, CliError>,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    match result {
        Ok(Some(names)) => {
            for name in names {
                writeln!(err, "fiber: installed {name}").unwrap_or(());
            }
            Ok(0)
        }
        Ok(None) => {
            writeln!(err, "fiber: nothing was installed.").unwrap_or(());
            Ok(1)
        }
        Err(e) => Err(e),
    }
}

fn report_update(
    result: Result<Option<Vec<String>>, CliError>,
    err: &mut dyn Write,
) -> Result<i32, CliError> {
    match result {
        Ok(Some(names)) => {
            for name in names {
                writeln!(err, "fiber: installed {name}").unwrap_or(());
            }
            Ok(0)
        }
        Ok(None) => {
            writeln!(err, "fiber: nothing was installed.").unwrap_or(());
            Ok(1)
        }
        Err(error) => Err(error),
    }
}

fn plan_request<'c>(
    home: &Path,
    request: Request,
    fiber_version: &str,
    origin: &Origin,
    clock: &'c dyn Clock,
) -> Result<extensions::Plan<'c>, CliError> {
    extensions::plan(home, &request, fiber_version, origin, clock).map_err(CliError::from)
}

pub(crate) fn report_moved_tags(plan: &extensions::Plan<'_>, err: &mut dyn Write) {
    for notice in plan.moved_tags() {
        writeln!(err, "fiber: {notice}").unwrap_or(());
    }
}

pub(crate) fn summaries(plan: &extensions::Plan<'_>) -> Vec<approve::InstallSummary> {
    plan.items()
        .filter(|item| !item.is_retained())
        .map(|item| approve::InstallSummary {
            name: item.name.clone(),
            source: item.source(),
            version: item.version.clone(),
            changes: item.changes.clone(),
            replaces: item.manifest.replaces.clone(),
            providers: item
                .manifest
                .providers
                .iter()
                .map(|(name, urls)| {
                    let mut urls = urls.clone();
                    urls.sort();
                    urls.dedup();
                    (name.clone(), urls)
                })
                .collect(),
            install_step: item.manifest.install.as_ref().map(|step| step.join(" ")),
            carries: item.carries(),
            staged: item.staged().to_path_buf(),
        })
        .collect()
}

fn commit_plan(
    home: &Path,
    scope: Option<&ScopedInstall>,
    plan: extensions::Plan<'_>,
    terminal: bool,
    input: &mut dyn BufRead,
    err: &mut dyn Write,
) -> Result<Option<Vec<String>>, CliError> {
    commit_plan_reporting(
        home,
        scope,
        plan,
        terminal,
        input,
        err,
        &mut std::collections::BTreeSet::new(),
    )
}

fn commit_plan_reporting(
    home: &Path,
    scope: Option<&ScopedInstall>,
    plan: extensions::Plan<'_>,
    terminal: bool,
    input: &mut dyn BufRead,
    err: &mut dyn Write,
    reported: &mut std::collections::BTreeSet<String>,
) -> Result<Option<Vec<String>>, CliError> {
    for notice in plan.moved_tags() {
        if reported.insert(notice.name.clone()) {
            writeln!(err, "fiber: {notice}").unwrap_or(());
        }
    }
    let summaries = summaries(&plan);
    // An empty plan has nothing to approve.
    if !summaries.is_empty() && !approve::install_approved(&summaries, terminal, input, err)? {
        return Ok(None);
    }
    if let Some(scope) = scope {
        for name in plan.items().map(|item| item.name.as_str()) {
            config::set(
                home,
                &scope.workspace,
                &scope.project,
                config::Layer::Project,
                &format!("extensions.\"{}\".enabled", config::short_name(name)),
                serde_json::Value::Bool(true),
            )?;
        }
        for name in plan.fresh_names() {
            config::set(
                home,
                &scope.workspace,
                &scope.project,
                config::Layer::Global,
                &format!("extensions.\"{}\".enabled", config::short_name(name)),
                serde_json::Value::Bool(false),
            )?;
        }
    }
    let checks: Vec<_> = plan
        .items()
        .filter_map(extensions::Item::process_check)
        .collect();
    let names = plan.commit()?;
    for check in checks.iter().filter(|check| check.does_nothing()) {
        writeln!(
            err,
            "fiber: {} will do nothing: Fiber does not run its `process` key, and it holds nothing else to load.",
            check.name
        )
        .unwrap_or(());
    }
    Ok(Some(names))
}

#[cfg(test)]
#[path = "extension_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "extension_repo_tests.rs"]
mod repo_tests;
