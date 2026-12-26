//! Staging `fiber update`: the whole release is fetched and checked, every
//! installed extension is staged under one lock hold, and the commit puts
//! them in place with zero downloads inside. Dropping the staged update
//! installs nothing and removes what was staged.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use contract::clock::Clock;

use crate::git::Origin;
use crate::install::{Scratch, io, remove, remove_stale_dirs, unique_name};
use crate::manage::{
    AdoptRecord, Adopted, ArchiveMember, ArchiveUpdate, Plan, plan_extension_update, plan_updates,
};
use crate::prepare::{Observe, prepare_binary};
use crate::release::{
    DOCS, EXTENSIONS, Release, fetch_tag_commit_observed, fetch_verified_observed, layout,
    stage_docs_from, swap_docs_in, unpack_release_archive,
};
use crate::resolve::{candidate_parts, nightly_parts};
use crate::{ConflictContext, ConflictRequirer, ConflictSide, Error};

/// The version a release's own archives are checked against: a nightly
/// or candidate stands in for its base triple, anything else is itself,
/// so either satisfies the same-base stable minimums its own archives
/// state.
pub(crate) fn compat(version: &str) -> String {
    let base = candidate_parts(version)
        .map(|(base, _)| base)
        .or_else(|| nightly_parts(version).ok().map(|(base, _)| base));
    match base {
        Some([major, minor, patch]) => format!("{major}.{minor}.{patch}"),
        None => version.to_owned(),
    }
}

/// Every published binary archive file name
/// (`docs/releasing.md`, "What a release publishes"): the only archives
/// `fiber update` can name.
const PUBLISHED_ARCHIVES: [&str; 3] = [
    "fiber-aarch64-apple-darwin.tar.gz",
    "fiber-x86_64-unknown-linux-musl.tar.gz",
    "fiber-aarch64-unknown-linux-musl.tar.gz",
];

/// The release archive triple for the running binary's build triple: a
/// Linux build takes its architecture's musl archive whatever libc it
/// was built against, and a listed triple stays itself. A platform the
/// release publishes no archive for fails, naming the platform and the
/// published archives.
pub fn release_triple(build: &str) -> Result<&'static str, Error> {
    match build {
        "x86_64-unknown-linux-gnu" => Ok("x86_64-unknown-linux-musl"),
        "aarch64-unknown-linux-gnu" => Ok("aarch64-unknown-linux-musl"),
        "x86_64-unknown-linux-musl" => Ok("x86_64-unknown-linux-musl"),
        "aarch64-unknown-linux-musl" => Ok("aarch64-unknown-linux-musl"),
        "aarch64-apple-darwin" => Ok("aarch64-apple-darwin"),
        unlisted => Err(Error::UnsupportedPlatform {
            triple: unlisted.into(),
            archives: PUBLISHED_ARCHIVES.map(str::to_owned),
        }),
    }
}

/// The release `fiber update` installs from: where its archives live,
/// its API root for resolving the release tag's commit, the version, and
/// the release archive triple selected for the running binary by
/// [`release_triple`].
pub struct Target {
    /// Where releases are published, such as
    /// `https://github.com/aakshintala/fiber/releases`.
    pub base: String,
    /// The repository API root, such as
    /// `https://api.github.com/repos/aakshintala/fiber`.
    pub api: String,
    /// The release's version, such as `0.3.0`.
    pub version: String,
    /// The release archive triple, such as `aarch64-apple-darwin`.
    /// Linux builds use their architecture's musl archive, whatever libc
    /// they were built against.
    pub triple: String,
}

/// The installed binary destinations beside which release binaries stage.
#[derive(Clone, Copy)]
pub struct BinaryDestinations<'a> {
    /// The installed `fiber` path; absent when the update keeps it in place.
    pub fiber: Option<&'a Path>,
    /// The installed `fiber-keeper` path, including on an already-newest run.
    pub keeper: Option<&'a Path>,
}

/// The staged update: every installed extension resolved, the release's
/// archives unpacked and checked, the docs fresh beside `docs/`, and any
/// staged binaries beside their installed counterparts. Commit puts the
/// extensions in place and swaps the docs, then the caller renames the
/// staged keeper and `fiber` last. Dropping it installs nothing and removes
/// what was staged.
pub struct StagedUpdate<'c> {
    plan: Plan<'c>,
    _scratch: Scratch,
    home: PathBuf,
    /// The adopted archive members as (short, full name) pairs: a member
    /// the release newly names commits under its short, so the slugged
    /// directory an older install used is stale once the commit succeeds.
    adopted: Vec<(String, String)>,
    docs_fresh: Option<PathBuf>,
    binary: PathBuf,
    keeper: Option<PathBuf>,
    stage_fiber: bool,
    fiber_dir: Option<PathBuf>,
    keeper_dir: Option<PathBuf>,
    staged_binaries: Vec<PathBuf>,
}

fn stage_binary(source: &Path, directory: &Path) -> Result<PathBuf, Error> {
    let staged = directory.join(format!("{}.new", unique_name(".fiber-update")));
    // Scratch can sit on another filesystem, so a rename falls back to a copy.
    if let Err(rename) = fs::rename(source, &staged) {
        if rename.kind() == std::io::ErrorKind::CrossesDevices {
            if let Err(copy) = fs::copy(source, &staged) {
                fs::remove_file(&staged).unwrap_or(());
                return Err(io(&staged)(copy));
            }
        } else {
            return Err(io(&staged)(rename));
        }
    }
    Ok(staged)
}

impl<'c> StagedUpdate<'c> {
    /// The extensions the commit will put in place.
    pub fn plan(&self) -> &Plan<'c> {
        &self.plan
    }

    /// Stages the optional binaries before changing installed state, puts
    /// every staged extension in place with no download inside, swaps the
    /// staged docs in, and returns the optional staged `fiber` and
    /// `fiber-keeper` paths for the caller to rename last. The binaries sit
    /// beside their installed counterparts when paths were given, so those
    /// renames are same-filesystem and atomic.
    pub fn commit(mut self) -> Result<(Option<PathBuf>, Option<PathBuf>), Error> {
        let staged_keeper = self
            .keeper
            .as_ref()
            .map(|keeper| stage_binary(keeper, self.keeper_dir.as_deref().unwrap_or(&self.home)))
            .transpose()?;
        if let Some(staged) = &staged_keeper {
            self.staged_binaries.push(staged.clone());
        }
        let staged_binary = self
            .stage_fiber
            .then(|| {
                stage_binary(
                    &self.binary,
                    self.fiber_dir.as_deref().unwrap_or(&self.home),
                )
            })
            .transpose()?;
        if let Some(staged) = &staged_binary {
            self.staged_binaries.push(staged.clone());
        }
        commit_extensions(&mut self.plan, &self.home, &self.adopted)?;
        if let Some(fresh) = &self.docs_fresh {
            swap_docs_in(&self.home, fresh)?;
        }
        self.staged_binaries.clear();
        Ok((staged_binary, staged_keeper))
    }
}

impl Drop for StagedUpdate<'_> {
    fn drop(&mut self) {
        // The plan's drop removes the members' fresh copies and the
        // scratch guard removes the archives and unpack directories.
        if let Some(fresh) = &self.docs_fresh {
            remove(fresh).unwrap_or(());
        }
        for staged in &self.staged_binaries {
            fs::remove_file(staged).unwrap_or(());
        }
    }
}

/// The staged `fiber extension update`: extension members only, with no
/// Fiber binary or docs archive. Dropping the stage installs nothing and
/// removes the unpacked release and prepared members.
pub struct StagedExtensionsUpdate<'c> {
    plan: Plan<'c>,
    _scratch: Scratch,
    home: PathBuf,
    adopted: Vec<(String, String)>,
}

impl<'c> StagedExtensionsUpdate<'c> {
    /// The extensions the commit will put in place.
    pub fn plan(&self) -> &Plan<'c> {
        &self.plan
    }

    /// Puts the prepared extensions in place and returns their names.
    pub fn commit(mut self) -> Result<Vec<String>, Error> {
        commit_extensions(&mut self.plan, &self.home, &self.adopted)
    }
}

fn stage_archive_members(
    scratch: &Scratch,
    release: &Release,
    fiber_version: &str,
    observe: &Observe<'_>,
) -> Result<Vec<ArchiveMember>, Error> {
    let archive = fetch_verified_observed(release, EXTENSIONS, observe)?;
    let directory = scratch.path().join("extensions");
    support::private_fs::create_private_dir(&directory).map_err(io(&directory))?;
    unpack_release_archive(&archive, &directory, EXTENSIONS)?;
    Ok(layout(&directory, fiber_version)?
        .into_iter()
        .map(|(short, name)| ArchiveMember {
            source: directory.join(&short),
            short,
            name,
        })
        .collect())
}

fn prepare_extensions(plan: &Plan<'_>, observe: &Observe<'_>) -> Result<(), Error> {
    for item in plan.items() {
        prepare_binary(item.staged(), &item.manifest, observe)?;
    }
    Ok(())
}

/// Whether a typed requirer is part of Fiber's update or its own release archive.
fn first_party_requirer(requirer: &ConflictRequirer, members: &[ArchiveMember]) -> bool {
    match requirer {
        ConflictRequirer::ThisRequest
        | ConflictRequirer::YourInstall
        | ConflictRequirer::YourUpdate => true,
        ConflictRequirer::Extension(name) => members.iter().any(|member| member.name == *name),
    }
}

/// Whether the conflicting dependency and both typed requirers belong to
/// Fiber's update or its bundled release archive.
fn is_bundled_update_conflict(
    name: &str,
    a: &ConflictSide,
    b: &ConflictSide,
    members: &[ArchiveMember],
) -> bool {
    members.iter().any(|member| member.name == name)
        && first_party_requirer(&a.requirer, members)
        && first_party_requirer(&b.requirer, members)
}

/// Marks only a conflict among this update and the members of its own
/// release archive. `your install` and `your update` are floors on the
/// conflicting archive member itself; any named party must also be in the
/// archive, so a third-party extension never receives the reinstall advice.
fn mark_bundled_update_conflict(error: Error, members: &[ArchiveMember]) -> Error {
    let Error::MajorConflict {
        name,
        a,
        b,
        context,
    } = error
    else {
        return error;
    };
    let context = if is_bundled_update_conflict(&name, a.as_ref(), b.as_ref(), members) {
        ConflictContext::BundledUpdate
    } else {
        context
    };
    Error::MajorConflict {
        name,
        a,
        b,
        context,
    }
}

fn commit_extensions(
    plan: &mut Plan<'_>,
    home: &Path,
    adopted: &[(String, String)],
) -> Result<Vec<String>, Error> {
    let names = plan.commit_prepared()?;
    // A newly named member commits under its short, so the slugged
    // directory an older install used is stale. A stale directory that
    // cannot be removed fails the commit, so success leaves one directory.
    remove_stale_dirs(home, adopted)?;
    plan.unlock();
    Ok(names)
}

/// Fetches and checks the release's binary, docs and first-party
/// extensions archives, resolves the release tag's commit, stages what
/// every installed extension moves to under one lock hold, replaces the
/// archive-covered members from the release, and prepares every staged
/// member, so the commit downloads nothing. A removed first-party
/// extension stays removed: only installed names are adopted from the
/// archives, keeping their requested and floor. The observed entry
/// carries the release and member-binary downloads' lines;
/// [`stage_update`] stays silent.
pub fn stage_update<'c>(
    home: &Path,
    release: &Target,
    origin: &Origin,
    clock: &'c dyn Clock,
    stage_docs: bool,
    installed_binary: Option<&Path>,
) -> Result<StagedUpdate<'c>, Error> {
    stage_update_observed(
        home,
        release,
        origin,
        clock,
        stage_docs,
        BinaryDestinations {
            fiber: installed_binary,
            keeper: None,
        },
        &Observe {
            debug: None,
            clock: &support::clock::System,
        },
    )
}

/// As [`stage_update`], writing the downloads' lines on `observe`.
pub fn stage_update_observed<'c>(
    home: &Path,
    release: &Target,
    origin: &Origin,
    clock: &'c dyn Clock,
    stage_docs: bool,
    binaries: BinaryDestinations<'_>,
    observe: &Observe<'_>,
) -> Result<StagedUpdate<'c>, Error> {
    stage_update_observed_with_commit(
        home, release, origin, clock, stage_docs, binaries, None, observe,
    )
}

/// As [`stage_update_observed`], using the already-resolved release commit
/// when supplied. A missing commit keeps the standalone staging fallback.
#[allow(
    clippy::too_many_arguments,
    reason = "the optional release commit keeps standalone staging compatible"
)]
pub fn stage_update_observed_with_commit<'c>(
    home: &Path,
    release: &Target,
    origin: &Origin,
    clock: &'c dyn Clock,
    stage_docs: bool,
    binaries: BinaryDestinations<'_>,
    release_commit: Option<&str>,
    observe: &Observe<'_>,
) -> Result<StagedUpdate<'c>, Error> {
    // Both entries map the same way: a Linux build stages its
    // architecture's musl archive, and an unlisted platform fails before
    // any download.
    let archive_triple = release_triple(&release.triple)?;
    let scratch = Scratch::in_fetch_dir(home, "fiber-update")?;
    let archives = Release {
        base: release.base.clone(),
        version: release.version.clone(),
        // Fetching needs only the base and version; the tag's commit is
        // resolved below.
        commit: String::new(),
    };
    let binary_file = format!("fiber-{archive_triple}.tar.gz");
    let binary_archive = fetch_verified_observed(&archives, &binary_file, observe)?;
    let binary_dir = scratch.path().join("binary");
    support::private_fs::create_private_dir(&binary_dir).map_err(io(&binary_dir))?;
    unpack_release_archive(&binary_archive, &binary_dir, &binary_file)?;
    let binary = binary_dir.join("fiber");
    if !binary.is_file() {
        return Err(Error::BadArchive {
            archive: binary_file.clone(),
            why: "holds no `fiber` binary".into(),
        });
    }
    let keeper = fs::read_dir(&binary_dir)
        .map_err(io(&binary_dir))?
        .map(|entry| entry.map_err(io(&binary_dir)))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|entry| entry.file_name() == "fiber-keeper");
    let keeper = match keeper {
        None => None,
        Some(entry)
            if entry
                .file_type()
                .map_err(|error| io(&entry.path())(error))?
                .is_file() =>
        {
            Some(entry.path())
        }
        Some(_) => {
            return Err(Error::BadArchive {
                archive: binary_file.clone(),
                why: "`fiber-keeper` is not a plain file".into(),
            });
        }
    };
    let members = stage_archive_members(&scratch, &archives, &compat(&release.version), observe)?;
    let tag = format!("v{}", release.version);
    let skip: BTreeSet<String> = members.iter().map(|member| member.name.clone()).collect();
    let mut adopted = Vec::new();
    let plan = match plan_updates(
        home,
        &compat(&release.version),
        origin,
        clock,
        &skip,
        |plan, installed| {
            let archive_installed: Vec<_> = members
                .iter()
                .filter_map(|archive_member| {
                    installed
                        .iter()
                        .find(|member| member.name == archive_member.name)
                        .map(|member| (archive_member, member))
                })
                .collect();
            if archive_installed.is_empty() {
                return Ok(());
            }
            let commit = match release_commit {
                Some(commit) => commit.to_owned(),
                None => fetch_tag_commit_observed(&release.api, &tag, observe)?,
            };
            for (archive_member, installed_member) in archive_installed {
                plan.adopt(
                    home,
                    &compat(&release.version),
                    &Adopted {
                        installed: installed_member,
                        short: &archive_member.short,
                        version: &release.version,
                        commit: &commit,
                        source: &archive_member.source,
                        record: AdoptRecord::Preserve,
                    },
                    installed,
                )?;
                adopted.push((archive_member.short.clone(), archive_member.name.clone()));
            }
            Ok(())
        },
    ) {
        Ok(plan) => plan,
        Err(error) => return Err(mark_bundled_update_conflict(error, &members)),
    };
    // The docs stage with the rest and swap after checks and approval:
    // an already-newest run whose docs are present fetches no docs
    // archive and stages none.
    let docs_fresh = stage_docs
        .then(|| {
            let archive = fetch_verified_observed(&archives, DOCS, observe)?;
            stage_docs_from(home, &archive, scratch.path())
        })
        .transpose()?;
    // Only the member binaries pre-stage, before the person's approval:
    // each member's install step runs once after approval, at the commit.
    prepare_extensions(&plan, observe)?;
    Ok(StagedUpdate {
        plan,
        _scratch: scratch,
        home: home.into(),
        adopted,
        docs_fresh,
        binary,
        keeper,
        stage_fiber: binaries.fiber.is_some() || binaries.keeper.is_none(),
        fiber_dir: binaries.fiber.and_then(Path::parent).map(Path::to_path_buf),
        keeper_dir: binaries
            .keeper
            .and_then(Path::parent)
            .map(Path::to_path_buf),
        staged_binaries: Vec::new(),
    })
}

/// Stages installed extensions from the selected release's extensions
/// archive. A named root and only dependencies that need archived members
/// are staged; without a name, every installed extension is updated. This
/// path never fetches or replaces Fiber's binary or docs.
pub fn stage_extensions_update_observed<'c>(
    home: &Path,
    release: &Target,
    origin: &Origin,
    clock: &'c dyn Clock,
    name: Option<&str>,
    observe: &Observe<'_>,
) -> Result<StagedExtensionsUpdate<'c>, Error> {
    stage_extensions_update_observed_with_commit(home, release, origin, clock, name, None, observe)
}

/// As [`stage_extensions_update_observed`], using the already-resolved
/// release commit when supplied. A missing commit keeps the standalone
/// staging fallback.
pub fn stage_extensions_update_observed_with_commit<'c>(
    home: &Path,
    release: &Target,
    origin: &Origin,
    clock: &'c dyn Clock,
    name: Option<&str>,
    release_commit: Option<&str>,
    observe: &Observe<'_>,
) -> Result<StagedExtensionsUpdate<'c>, Error> {
    let scratch = Scratch::in_fetch_dir(home, "fiber-update")?;
    let archives = Release {
        base: release.base.clone(),
        version: release.version.clone(),
        commit: String::new(),
    };
    let compatible = compat(&release.version);
    let members = stage_archive_members(&scratch, &archives, &compatible, observe)?;
    let tag = format!("v{}", release.version);
    let commit = match release_commit {
        Some(commit) => commit.to_owned(),
        None => fetch_tag_commit_observed(&release.api, &tag, observe)?,
    };
    let plan = plan_extension_update(
        home,
        &compatible,
        origin,
        clock,
        ArchiveUpdate {
            members: &members,
            release_version: &release.version,
            release_commit: &commit,
            name,
        },
    )?;
    prepare_extensions(&plan, observe)?;
    let adopted = plan
        .items()
        .filter_map(|item| {
            members
                .iter()
                .find(|member| member.name == item.name)
                .map(|member| (member.short.clone(), member.name.clone()))
        })
        .collect();
    Ok(StagedExtensionsUpdate {
        plan,
        _scratch: scratch,
        home: home.into(),
        adopted,
    })
}

#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;
