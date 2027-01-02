//! `fiber update`: one command that moves the Fiber binary and every
//! installed extension to the same release channel (`docs/releasing.md`,
//! "Updating"). The `--channel` flag beats `FIBER_CHANNEL`; an empty or
//! unset variable means stable. `upgrade` runs the same command.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use contract::ErrorCode;
use contract::clock::Clock;

use crate::error::CliError;
use crate::extension::Io;

fn rename_staged_binary(
    rename: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    staged: PathBuf,
    binary: &Path,
) -> Result<(), CliError> {
    rename(&staged, binary).map_err(|source| CliError::UpdateBinaryRename {
        staged,
        binary: binary.to_path_buf(),
        source,
    })
}

/// The release channel `fiber update` installs from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// The default: the newest `v<major>.<minor>.<patch>` release.
    Stable,
    /// The newest nightly pre-release.
    Nightly,
}

/// Why the channel did not resolve: the invalid non-empty value. Clap
/// rejects an invalid `--channel` flag itself, so only `FIBER_CHANNEL`
/// reaches this; the message names the value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{value}` is not `stable` or `nightly`: check `FIBER_CHANNEL`.")]
pub struct ChannelError {
    /// The invalid non-empty value `FIBER_CHANNEL` held.
    value: String,
}

/// The release channel: the flag wins, then `FIBER_CHANNEL`; an empty or
/// unset variable means stable.
pub fn resolve_channel(flag: Option<Channel>, env: Option<&str>) -> Result<Channel, ChannelError> {
    match flag {
        Some(channel) => Ok(channel),
        None => match env {
            None | Some("") | Some("stable") => Ok(Channel::Stable),
            Some("nightly") => Ok(Channel::Nightly),
            Some(value) => Err(ChannelError {
                value: value.to_owned(),
            }),
        },
    }
}

/// The two roots `fiber update` downloads from: release assets hang under
/// `{web}/releases/download`, and the nightly list comes from
/// `{api}/releases`. Tests point both at their fixture server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseBases {
    /// The repository root, such as `https://github.com/aakshintala/fiber`.
    pub web: String,
    /// The API repository root, such as
    /// `https://api.github.com/repos/aakshintala/fiber`.
    pub api: String,
}

impl ReleaseBases {
    /// The production roots.
    pub fn production() -> Self {
        Self {
            web: "https://github.com/aakshintala/fiber".to_owned(),
            api: "https://api.github.com/repos/aakshintala/fiber".to_owned(),
        }
    }
}

/// `fiber update`: move the running binary and every installed extension
/// to the channel's newest release, together.
#[allow(
    clippy::too_many_arguments,
    reason = "one entry point takes its plain values, as the other commands do"
)]
pub fn update(
    home: &Path,
    fiber_version: &str,
    running_commit: Option<&str>,
    target: &str,
    channel: Channel,
    bases: &ReleaseBases,
    clock: &dyn Clock,
    io: Io<'_>,
    origin: &extensions::Origin,
) -> i32 {
    let binary = match std::env::current_exe() {
        Ok(binary) => binary,
        Err(e) => {
            return crate::fail(crate::failed(
                ErrorCode::IoFailed,
                format!("the running binary's path: {e}"),
            ));
        }
    };
    crate::finish_code(run(
        home,
        fiber_version,
        running_commit,
        target,
        channel,
        bases,
        clock,
        io,
        &binary,
        origin,
        &|from, to| fs::rename(from, to),
        &|home| crate::hub_service::hub_restart(home, clock),
    ))
}

/// The target tag as an orderable key plus the bare version staging
/// uses: [`extensions::version_key`] orders a tag by its base, then
/// nightly or stable.
type TargetKey = (extensions::VersionKey, String);
fn target_key(tag: &str) -> Result<TargetKey, extensions::Error> {
    let key = extensions::version_key(tag)?;
    let bare = tag.strip_prefix('v').unwrap_or(tag);
    Ok((key, bare.to_owned()))
}

/// The channel-selected release identity, or the running release identity
/// when the selected tag is older. The same resolved commit drives the binary
/// decision and extension provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedRelease {
    pub(crate) version: String,
    pub(crate) commit: Option<String>,
    /// The running version is above the channel's newest tag, so nothing
    /// says a release is published under it.
    pub(crate) ahead: bool,
}

/// The channel-selected release, or the running release when the selected
/// tag is not newer. `fiber update` and `fiber extension update` share this
/// choice so both stage members from the same release.
pub(crate) fn release_version(
    fiber_version: &str,
    running_commit: Option<&str>,
    channel: Channel,
    bases: &ReleaseBases,
    observe: &extensions::Observe<'_>,
) -> Result<(SelectedRelease, bool), CliError> {
    let tag = match channel {
        Channel::Stable => extensions::latest_stable_tag_observed(&bases.web, observe)?,
        Channel::Nightly => Some(extensions::fetch_nightly_tag_observed(&bases.api, observe)?),
    };
    let Some(tag) = tag else {
        return Err(CliError::Extensions(extensions::Error::StableNoRelease));
    };
    let (target, bare) = target_key(&tag)?;
    let running = extensions::version_key(fiber_version)?;
    match target.cmp(&running) {
        std::cmp::Ordering::Less => Ok((
            SelectedRelease {
                version: fiber_version
                    .strip_prefix('v')
                    .unwrap_or(fiber_version)
                    .to_owned(),
                commit: running_commit.map(str::to_owned),
                ahead: true,
            },
            true,
        )),
        ordering @ (std::cmp::Ordering::Equal | std::cmp::Ordering::Greater) => {
            let commit = extensions::fetch_tag_commit_observed(&bases.api, &tag, observe)?;
            let already =
                ordering == std::cmp::Ordering::Equal && running_commit == Some(commit.as_str());
            Ok((
                SelectedRelease {
                    version: bare,
                    commit: Some(commit),
                    ahead: false,
                },
                already,
            ))
        }
    }
}

/// Whether the selected release is the running one and was never published:
/// a final version above the newest stable release, as a candidate's is. A
/// pre-release version is a nightly, which has its own release.
pub(crate) fn unpublished(
    selected: &SelectedRelease,
    channel: Channel,
    bases: &ReleaseBases,
    observe: &extensions::Observe<'_>,
) -> Result<bool, CliError> {
    if !selected.ahead || selected.version.contains('-') {
        return Ok(false);
    }
    // On stable, the tag it is ahead of is the newest stable release. A
    // nightly tag says nothing about stable, so that one is asked for.
    if channel == Channel::Stable {
        return Ok(true);
    }
    let Some(tag) = extensions::latest_stable_tag_observed(&bases.web, observe)? else {
        return Ok(false);
    };
    Ok(target_key(&tag)?.0 < extensions::version_key(&selected.version)?)
}

/// Proves the binary directory takes a write before the commit renames
/// anything: a uniquely named probe file created and removed, naming the
/// directory on failure.
fn check_writable(directory: &Path) -> Result<(), CliError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let probe = directory.join(format!(
        ".fiber-update-writable-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let failed = |source: std::io::Error| CliError::UpdateBinaryDirectory {
        dir: directory.to_path_buf(),
        source,
    };
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(failed)?;
    fs::remove_file(&probe).map_err(failed)?;
    Ok(())
}

/// The run `update` calls: resolves the channel's tag, stages that
/// release (or the running one when already newest), asks once over the
/// combined member summaries, commits extensions and docs, renames the
/// staged keeper before `fiber`, and restarts the hub with sessions kept.
/// An already-newest run still updates extensions and installs or replaces
/// `fiber-keeper` whenever the release archive carries it; it stages docs only
/// when `docs/` is missing. A running version with no published release
/// updates only the extensions, through git.
#[allow(
    clippy::too_many_arguments,
    reason = "the run takes what main parsed plus the seams tests replace"
)]
fn run(
    home: &Path,
    fiber_version: &str,
    running_commit: Option<&str>,
    triple: &str,
    channel: Channel,
    bases: &ReleaseBases,
    clock: &dyn Clock,
    io: Io<'_>,
    binary: &Path,
    origin: &extensions::Origin,
    rename_binary: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
    restart: &dyn Fn(&Path) -> Result<bool, CliError>,
) -> Result<i32, CliError> {
    // The platform check runs before any download, even the channel tag
    // fetch, so an unlisted run fails without a single request.
    let triple = extensions::release_triple(triple)?;
    // The channel tag, release archives and member binaries record on
    // the one-shot writer at debug; building it is best-effort and
    // never fails the update. Without one the observed calls stay
    // silent, as before.
    let writer = std::env::current_dir()
        .ok()
        .and_then(|workspace| crate::debug_writer::cli_writer(home, &workspace));
    let observe = extensions::Observe {
        debug: writer,
        clock,
    };
    let (selected, already) =
        release_version(fiber_version, running_commit, channel, bases, &observe)?;
    // A version with no published release has no archive to take, and an
    // older one is never installed: only the extensions update.
    if unpublished(&selected, channel, bases, &observe)? {
        let Io {
            terminal,
            input,
            err,
        } = io;
        let extensions_only = Io {
            terminal,
            input,
            err: &mut *err,
        };
        let code =
            crate::extension::update_all(home, fiber_version, origin, clock, extensions_only)?;
        if code == 0 {
            writeln!(
                err,
                "fiber: {} is not published, so only extensions were updated.",
                selected.version
            )
            .unwrap_or(());
        }
        return Ok(code);
    }
    let SelectedRelease {
        version, commit, ..
    } = selected;
    let base = format!("{}/releases", bases.web.trim_end_matches('/'));
    // An already-newest run whose docs are present stages no docs: with
    // the binary replacement skipped, the docs stage only when missing.
    // The docs stage with the rest and swap after checks and approval,
    // so a failure up to that point changes nothing.
    let stage_docs = !already || fs::symlink_metadata(config::docs_dir(home)).is_err();
    let keeper = binary.with_file_name("fiber-keeper");
    let staged = match extensions::stage_update_observed_with_commit(
        home,
        &extensions::Target {
            base,
            api: bases.api.clone(),
            version,
            triple: triple.to_owned(),
        },
        origin,
        clock,
        stage_docs,
        extensions::BinaryDestinations {
            fiber: (!already).then_some(binary),
            keeper: Some(&keeper),
        },
        commit.as_deref(),
        &observe,
    ) {
        Ok(staged) => staged,
        Err(
            error @ extensions::Error::MajorConflict {
                context: extensions::ConflictContext::BundledUpdate,
                ..
            },
        ) => {
            writeln!(
                io.err,
                "fiber: {error} Reinstall Fiber with `install.sh` to get a matching core and bundled-extension release."
            )
            .unwrap_or(());
            return Ok(1);
        }
        Err(error) => return Err(error.into()),
    };
    // The plan's damaged directories are named before approval, so a
    // declined or failed update still names them.
    for hit in staged.plan().damaged() {
        writeln!(io.err, "fiber: {}", hit.skipped()).unwrap_or(());
    }
    crate::extension::report_moved_tags(staged.plan(), io.err);
    let names: Vec<String> = staged
        .plan()
        .items()
        .filter(|item| !item.is_retained())
        .map(|item| item.name.clone())
        .collect();
    let summaries = crate::extension::summaries(staged.plan());
    if !crate::extension::approve::install_approved(&summaries, io.terminal, io.input, io.err)? {
        writeln!(io.err, "fiber: nothing was installed.").unwrap_or(());
        return Ok(1);
    }
    if !already {
        let directory = binary.parent().unwrap_or(Path::new("/"));
        check_writable(directory)?;
    }
    let (staged_binary, staged_keeper) = staged.commit()?;
    for name in &names {
        writeln!(io.err, "fiber: updated {name}").unwrap_or(());
    }
    if stage_docs {
        writeln!(io.err, "fiber: updated docs").unwrap_or(());
    }
    if let Some(staged_keeper) = staged_keeper {
        rename_staged_binary(rename_binary, staged_keeper, &keeper)?;
    }
    if let Some(staged_binary) = staged_binary.filter(|_| !already) {
        rename_staged_binary(rename_binary, staged_binary, binary)?;
    }
    match restart(home) {
        Ok(true) => {}
        Ok(false) => crate::hub_service::stop_running_hub(home, clock),
        Err(restart) => {
            writeln!(
                io.err,
                "fiber: warning: the hub was not restarted: {restart}"
            )
            .unwrap_or(());
        }
    }
    Ok(0)
}

#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;
