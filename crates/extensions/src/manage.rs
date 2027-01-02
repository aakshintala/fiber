//! `fiber extension install` and `fiber extension update` (`docs/extensions.md`, "Installing"): a
//! [`Plan`] fetches, resolves and checks everything first, and its commit
//! puts everything in place and runs each install step at its final path,
//! or nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use config::{Manifest, ProviderData};
use contract::clock::Clock;

use crate::Error;
use crate::git::{Origin, full_name, split};
use crate::install::{
    Paths, Provenance, Record, Scratch, commit_all, io, remove, remove_entry, slug, stage,
    stage_record, stage_under_short,
};
use crate::installed::{Damaged, Installed, Lock, lock, read};
use crate::prepare::{Observe, prepare};
use crate::release::EXTENSIONS;
use crate::resolve::{Want, meets, newest, newest_within, pick, root_meets, unreleased};

/// What is asked for.
pub enum Request {
    /// The extension in a local directory.
    Path(PathBuf),
    /// A name, or a first-party short name.
    Install(String),
    /// An installed extension, moved to its newest version.
    Update(String),
    /// One installed extension, as the no-name update's member for it:
    /// moved to its newest tag within the major version every extension
    /// that needs it accepts, recording that version as a floor without
    /// becoming a person request (`docs/extensions.md`, "Versions").
    UpdateAll(String),
    /// An installed extension, installed again: from its record's source
    /// and commit, or, when its directory is damaged, the name as given
    /// at its newest version (`docs/extensions.md`, "Installing").
    Reinstall(String),
}

/// An installed version whose repository tag now names different code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedTag {
    /// The extension whose installed files were kept.
    pub name: String,
    /// The commit still installed.
    pub installed: String,
    /// The commit the selected tag now names.
    pub candidate: String,
}

impl std::fmt::Display for MovedTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: tag moved from {} to {}; keeping the installed commit. Remove and install again to accept the new commit.",
            self.name, self.installed, self.candidate
        )
    }
}

/// One extension an install will put in place.
pub struct Item {
    /// Its name.
    pub name: String,
    /// Its version.
    pub version: String,
    /// Where it comes from.
    pub provenance: Provenance,
    /// For an update, what changed since the installed commit.
    pub changes: Option<String>,
    /// Its manifest.
    pub manifest: Manifest,
    /// The providers it registers.
    pub providers: Vec<ProviderData>,
    paths: Paths,
    /// Installed files and the notice, when only request metadata is staged.
    retained: Option<(PathBuf, MovedTag)>,
}

impl Item {
    /// Where it comes from, as shown to the person: a path, or its name.
    pub fn source(&self) -> String {
        match &self.provenance {
            Provenance::Path(path) => path.display().to_string(),
            Provenance::Git { .. } => self.name.clone(),
        }
    }

    /// The staged copy of its files, which is what will be installed.
    pub fn staged(&self) -> &Path {
        self.retained
            .as_ref()
            .map_or(&self.paths.fresh, |(files, _)| files)
    }

    /// Whether the installed code is kept, without preparation or install steps.
    pub fn is_retained(&self) -> bool {
        self.retained.is_some()
    }

    /// What it carries, one line each ([`carries`]).
    pub fn carries(&self) -> Vec<String> {
        carries(self.staged(), &self.manifest)
    }

    /// The check to run after the commit, for a package whose manifest has
    /// a `process` key and whose files the commit puts in place.
    pub fn process_check(&self) -> Option<ProcessCheck> {
        (self.manifest.process.is_some() && !self.is_retained()).then(|| ProcessCheck {
            name: self.name.clone(),
            dir: self.paths.target.clone(),
            declares: !self.providers.is_empty()
                || self.manifest.prompt.is_some()
                || self.manifest.opening.is_some(),
        })
    }
}

/// A package with a `process` key, to look at once it is installed.
pub struct ProcessCheck {
    /// Its name.
    pub name: String,
    dir: PathBuf,
    declares: bool,
}

impl ProcessCheck {
    /// Whether the installed package holds nothing Fiber loads: no
    /// `init.lua`, provider, skill, prompt, theme, TUI script, prompt file
    /// or opening files. Its install step has run by then.
    pub fn does_nothing(&self) -> bool {
        let holds = |sub: &str, wanted: fn(&Path) -> bool| {
            fs::read_dir(self.dir.join(sub))
                .is_ok_and(|entries| entries.flatten().any(|entry| wanted(&entry.path())))
        };
        let skill: fn(&Path) -> bool = |path| path.join("SKILL.md").is_file();
        !self.declares
            && !self.dir.join("init.lua").is_file()
            && !self.dir.join("tui/init.lua").is_file()
            && !holds("skills", skill)
            && !holds("prompts", skill)
            && !holds("themes", |path| {
                path.extension().is_some_and(|ext| ext == "json")
            })
            && !holds("providers", |path| {
                path.extension().is_some_and(|ext| ext == "lua")
            })
    }
}

/// What the package in `dir` carries, one line each, such as `skills: a, b`:
/// the directories `skills`, `prompts`, `themes` and `tui`, its prompt file,
/// the platforms it has binaries for, and a Lua extension's raised memory
/// cap when its manifest sets `memory_mib` above 1. The directories are
/// `docs/extensions.md`, "What a package holds".
pub(crate) fn carries(dir: &Path, manifest: &Manifest) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, label) in [
        ("skills", "skills"),
        ("prompts", "prompt templates"),
        ("themes", "themes"),
        ("tui", "TUI extension"),
    ] {
        let Ok(entries) = fs::read_dir(dir.join(name)) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        if !names.is_empty() {
            lines.push(format!("{label}: {}", names.join(", ")));
        }
    }
    if let Some(prompt) = &manifest.prompt {
        lines.push(format!("system prompt text: {prompt}"));
    }
    if !manifest.binaries.is_empty() {
        let platforms: Vec<&str> = manifest.binaries.keys().map(String::as_str).collect();
        lines.push(format!(
            "binaries for {}, of which only this platform's is downloaded",
            platforms.join(", ")
        ));
    }
    if let Some(n) = manifest.memory_mib
        && n > 1
    {
        lines.push(format!("memory cap: {n} MiB"));
    }
    lines
}

/// Everything an install will put in place, fetched and checked, holding the
/// lock over `extensions/`. Dropping it installs nothing and removes what
/// was fetched.
pub struct Plan<'c> {
    release_commit: Option<String>,
    root: String,
    /// Every member a batch plan updates: reachability and resolution
    /// walk from all of them, where a personal plan walks from its root
    /// alone. Empty for a personal plan.
    roots: BTreeSet<String>,
    /// In dependency mode, the unstaged root's name, version and
    /// minimums: what the pinned copy's own manifest needs and is,
    /// seeding reachability and wants without ever staging the root
    /// itself. Absent for a personal plan.
    seed: Option<Seed>,
    items: BTreeMap<String, Item>,
    fresh: BTreeSet<String>,
    damaged: Vec<Damaged>,
    scratch: Scratch,
    _lock: Option<Lock>,
    clock: &'c dyn Clock,
    /// What the commit's binary downloads report on: the sink the
    /// `extension_release` lines are written to. `None` stays silent.
    /// Set with [`Plan::with_diagnostics`]; planning itself downloads
    /// nothing.
    debug: Option<std::sync::Arc<dyn contract::diag::DebugLog>>,
}

impl Plan<'_> {
    /// Carries the commit's binary downloads on `debug`: the sink the
    /// `extension_release` lines are written to. Planning itself
    /// downloads nothing, so this changes no plan.
    pub fn with_diagnostics(
        mut self,
        debug: Option<std::sync::Arc<dyn contract::diag::DebugLog>>,
    ) -> Self {
        self.debug = debug;
        self
    }

    /// The extensions to install, the one asked for and its dependencies.
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.items.values()
    }

    /// Moved tags in the final reachable plan, once per extension.
    pub fn moved_tags(&self) -> impl Iterator<Item = &MovedTag> {
        self.items
            .values()
            .filter_map(|item| item.retained.as_ref().map(|(_, notice)| notice))
    }

    /// Names of final-plan extensions not already installed, in name order.
    pub fn fresh_names(&self) -> impl Iterator<Item = &str> {
        self.fresh.iter().map(String::as_str)
    }

    /// The damaged directories the plan skipped: their dependency
    /// minimums are unknown, so the versions chosen did not count them.
    pub fn damaged(&self) -> &[Damaged] {
        &self.damaged
    }

    /// Puts every extension in place, then runs each install step and
    /// downloads each binary at its final path, or puts nothing in place.
    /// Returns their names, the one asked for
    /// first.
    pub fn commit(mut self) -> Result<Vec<String>, Error> {
        let observe = Observe {
            debug: self.debug.clone(),
            clock: self.clock,
        };
        self.commit_run(move |manifest, target, clock| prepare(target, manifest, clock, &observe))
    }

    /// Puts every extension in place like [`Plan::commit`], but every
    /// member was prepared while staging: each install step runs at its
    /// final path, and no binary is downloaded. The lock stays held: the
    /// caller releases it with [`Plan::unlock`] before the docs swap.
    pub(crate) fn commit_prepared(&mut self) -> Result<Vec<String>, Error> {
        self.commit_run(|manifest, target, clock| {
            crate::prepare::install_step(target, manifest, clock)
        })
    }

    /// Releases the lock over `extensions/`, after the commit and before
    /// the docs swap.
    pub(crate) fn unlock(&mut self) {
        self._lock = None;
    }

    /// Puts every staged extension in place, running `run` for each
    /// manifest at its final path, or puts nothing in place. Returns
    /// their names, the plan's root first.
    fn commit_run(
        &mut self,
        run: impl Fn(&Manifest, &Path, &dyn Clock) -> Result<(), Error>,
    ) -> Result<Vec<String>, Error> {
        let paths: Vec<Paths> = self.items.values().map(|i| i.paths.clone()).collect();
        let manifests: Vec<Option<&Manifest>> = self
            .items
            .values()
            .map(|i| (!i.is_retained()).then_some(&i.manifest))
            .collect();
        let clock = self.clock;
        commit_all(
            &paths,
            |from, to| fs::rename(from, to),
            |i, target| {
                // `commit_all` only calls `run` with an index into `staged`,
                // which this vector parallels.
                let Some(manifest) = manifests.get(i) else {
                    return Err(io(target)(std::io::Error::other(
                        "a commit step without a staged manifest",
                    )));
                };
                match manifest {
                    Some(manifest) => run(manifest, target, clock),
                    None => Ok(()),
                }
            },
        )?;
        let mut names: Vec<String> = self
            .items
            .values()
            .filter(|item| !item.is_retained())
            .map(|item| item.name.clone())
            .collect();
        names.sort_by_key(|n| *n != self.root);
        Ok(names)
    }

    /// Stages one archive-covered member into the batch plan under its
    /// short directory with the release's version and commit, keeping the
    /// installed requested and floor. The item carries no changes: the
    /// archive is the update. The installed set still decides: only
    /// installed names are adopted.
    pub(crate) fn adopt(
        &mut self,
        home: &Path,
        // `layout` already ran every check staging makes on the adopted
        // member, so this stages it without checking again.
        _fiber_version: &str,
        adopted: &Adopted<'_>,
        installed_members: &[Installed],
    ) -> Result<(), Error> {
        let Adopted {
            installed,
            short,
            version,
            commit,
            source,
            record: record_kind,
        } = adopted;
        let (requested, floor) = match record_kind {
            AdoptRecord::Preserve => (installed.requested, installed.floor.clone()),
            AdoptRecord::NamedRoot => (true, None),
            AdoptRecord::UpdateAll => (installed.requested, Some(format!("v{version}"))),
        };
        let record = Record {
            name: installed.name.clone(),
            provenance: Provenance::Git {
                commit: (*commit).into(),
            },
            version: (*version).into(),
            requested,
            floor,
        };
        let (manifest, providers, paths) = stage_under_short(home, source, short, &record)?;
        if manifest.name != installed.name {
            remove(&paths.fresh)?;
            return Err(Error::WrongName {
                asked: installed.name.clone(),
                found: manifest.name,
            });
        }
        // The member stages under its short, which an installed member of
        // another name may already hold, even before that member enters
        // `items`: two staged items must never share a target, so the archive
        // member refuses before the first rename, naming the directory both
        // would take.
        for other in installed_members
            .iter()
            .map(|member| &member.name)
            .chain(self.items.keys())
        {
            if other != &installed.name && slug(other).is_ok_and(|mine| mine == **short) {
                remove(&paths.fresh)?;
                return Err(Error::BadArchive {
                    archive: EXTENSIONS.into(),
                    why: format!("`{short}` would replace `{other}` at `extensions/{short}`"),
                });
            }
        }
        retire(self, &installed.name)?;
        self.items.insert(
            installed.name.clone(),
            Item {
                name: installed.name.clone(),
                version: record.version,
                provenance: record.provenance,
                changes: None,
                manifest,
                providers,
                paths,
                retained: None,
            },
        );
        Ok(())
    }
}

impl Drop for Plan<'_> {
    fn drop(&mut self) {
        for item in self.items.values() {
            remove_entry(&item.paths.fresh).unwrap_or(());
        }
    }
}

/// The unstaged root a dependency plan resolves from: its name, its
/// manifest's version, and the minimums it states. Back-edge minima on
/// the root's name are validated against the version with `root_meets`.
struct Seed {
    name: String,
    version: String,
    depends: BTreeMap<String, String>,
}

/// Removes the staging copy a replaced item left behind, before its
/// replacement is staged under its own name. The previous item stays in
/// the plan, so a failure here or in the later stage leaves its cleanup
/// to `Plan::drop`.
fn retire(plan: &mut Plan, name: &str) -> Result<(), Error> {
    if let Some(previous) = plan.items.get(name) {
        remove_entry(&previous.paths.fresh)?;
    }
    Ok(())
}

/// The locked, empty plan over `home`'s extensions, with a fresh scratch
/// directory for fetching, keeping `clock` for its commit.
fn empty<'c>(home: &Path, clock: &'c dyn Clock) -> Result<Plan<'c>, Error> {
    // The scratch comes first: a home that cannot hold it fails before
    // the lock's directory is made.
    let scratch = Scratch::in_fetch_dir(home, "fiber-fetch")?;
    let lock = lock(home, clock)?;
    Ok(Plan {
        release_commit: None,
        root: String::new(),
        roots: BTreeSet::new(),
        seed: None,
        items: BTreeMap::new(),
        fresh: BTreeSet::new(),
        damaged: Vec::new(),
        scratch,
        _lock: Some(lock),
        clock,
        debug: None,
    })
}

/// Fetches and checks what the manifest `root`'s dependencies need, against
/// an empty installed set in the copy-local home `home` (`docs/extensions.md`,
/// "Code a repository ships"): the lowest tags meeting every minimum, committed there
/// before the copy's own install step runs. The root itself is never staged
/// or committed: only its dependencies appear in the plan.
pub(crate) fn plan_depends<'c>(
    home: &Path,
    root: &Manifest,
    fiber_version: &str,
    origin: &Origin,
    clock: &'c dyn Clock,
) -> Result<Plan<'c>, Error> {
    let mut plan = empty(home, clock)?;
    plan.root = root.name.clone();
    plan.seed = Some(Seed {
        name: root.name.clone(),
        version: root.version.clone(),
        depends: root.depends.clone(),
    });
    let mut ctx = Ctx {
        home,
        fiber_version,
        origin,
        installed: &[],
        update_all: false,
        archive: BTreeSet::new(),
        archive_update: None,
        clock,
    };
    ctx.resolve(&mut plan)?;
    // Nothing is installed in the copy-local home, so all of it is fresh.
    plan.fresh = plan.items.keys().cloned().collect();
    Ok(plan)
}

/// Fetches and checks what `request` and its dependencies need. The plan
/// keeps `clock` for its commit, which runs each install step under it.
pub fn plan<'c>(
    home: &Path,
    request: &Request,
    fiber_version: &str,
    origin: &Origin,
    clock: &'c dyn Clock,
) -> Result<Plan<'c>, Error> {
    plan_with_release_commit(home, request, fiber_version, None, origin, clock)
}

/// Plans an install with the running published release's expected commit.
/// Only a first-party short name selecting that release's own tag uses it.
pub fn plan_with_release_commit<'c>(
    home: &Path,
    request: &Request,
    fiber_version: &str,
    release_commit: Option<&str>,
    origin: &Origin,
    clock: &'c dyn Clock,
) -> Result<Plan<'c>, Error> {
    let mut plan = empty(home, clock)?;
    let listing = read(home)?;
    plan.damaged = listing.damaged;
    let mut ctx = Ctx {
        home,
        fiber_version,
        origin,
        installed: &listing.installed,
        update_all: matches!(request, Request::UpdateAll(_)),
        archive: BTreeSet::new(),
        archive_update: None,
        clock,
    };
    plan.root = match request {
        Request::Path(path) => ctx.add_path(&mut plan, path, None)?,
        Request::Install(typed) => {
            let name = full_name(typed);
            let tag = if name != typed.as_str() {
                let (repo, _) = split(&name)?;
                let tags = ctx.origin.tags(repo, ctx.clock)?;
                Some(
                    own_release_tag(&tags, fiber_version)
                        .or_else(|| newest(&tags))
                        .ok_or_else(|| Error::NoTag { name: name.clone() })?,
                )
            } else {
                None
            };
            if tag.as_deref() == Some(format!("v{fiber_version}").as_str())
                && name != typed.as_str()
            {
                plan.release_commit = release_commit.map(str::to_owned);
            }
            ctx.add_git(&mut plan, &name, tag, true, None, false)?;
            plan.release_commit = None;
            name
        }
        Request::Update(typed) => {
            let name = full_name(typed);
            if let Some(hit) = plan.damaged.iter().find(|d| is_damaged(d, &name)) {
                return Err(Error::Damaged(hit.clone()));
            }
            let Some(have) = listing.installed.iter().find(|i| i.name == name) else {
                return Err(Error::NotInstalled { name });
            };
            match &have.provenance {
                Provenance::Path(path) => ctx.add_path(&mut plan, path, Some(&name))?,
                Provenance::Git { .. } => {
                    let (repo, _) = split(&name)?;
                    let tags = ctx.origin.tags(repo, ctx.clock)?;
                    let tag = newest(&tags).ok_or_else(|| Error::NoTag { name: name.clone() })?;
                    ctx.add_git(&mut plan, &name, Some(tag), true, None, false)?;
                    name
                }
            }
        }
        Request::UpdateAll(typed) => {
            let name = full_name(typed);
            if let Some(hit) = plan.damaged.iter().find(|d| is_damaged(d, &name)) {
                return Err(Error::Damaged(hit.clone()));
            }
            let Some(have) = listing.installed.iter().find(|i| i.name == name) else {
                return Err(Error::NotInstalled { name });
            };
            match &have.provenance {
                Provenance::Path(path) => ctx.add_path(&mut plan, path, Some(&name))?,
                Provenance::Git { .. } => {
                    ctx.stage_git_member(&mut plan, have)?;
                    name
                }
            }
        }
        Request::Reinstall(typed) => {
            let name = full_name(typed);
            // A damaged directory is taken out of the plan's damaged
            // list, so the reinstall claims its slug and no skip line is
            // printed for it; other damaged directories still get theirs.
            if plan
                .damaged
                .iter()
                .position(|hit| is_damaged(hit, &name))
                .map(|i| plan.damaged.remove(i))
                .is_some()
            {
                ctx.add_git(&mut plan, &name, None, true, None, false)?;
                name
            } else {
                let Some(have) = listing.installed.iter().find(|i| i.name == name) else {
                    return Err(Error::NotInstalled { name });
                };
                match &have.provenance {
                    Provenance::Path(path) => ctx.add_path(&mut plan, path, Some(&name))?,
                    Provenance::Git { commit } => {
                        let version = have.version.clone();
                        let asked = have.requested;
                        let commit = commit.clone();
                        ctx.add_git(&mut plan, &name, Some(version), asked, Some(&commit), false)?;
                        name
                    }
                }
            }
        }
    };
    ctx.resolve(&mut plan)?;
    let installed: BTreeSet<&str> = listing.installed.iter().map(|i| i.name.as_str()).collect();
    plan.fresh = plan
        .items
        .keys()
        .filter(|name| !installed.contains(name.as_str()))
        .cloned()
        .collect();
    Ok(plan)
}

/// Fetches and checks what every installed extension updates to, staging
/// the whole home at once as `fiber update` prepares all members
/// together (`docs/extensions.md`, "Staying current"): one lock hold,
/// archive-covered members adopted before any remaining member is staged,
/// one resolution settling every member, one commit putting them in place.
/// `skip` names the archive members. The callback adopts their installed
/// members after the locked read and before git staging; skipped names are
/// still plan roots and never contact git. Damaged members stay installed,
/// recorded in the plan for the caller to name.
pub(crate) fn plan_updates<'c>(
    home: &Path,
    fiber_version: &str,
    origin: &Origin,
    clock: &'c dyn Clock,
    skip: &BTreeSet<String>,
    adopt: impl FnOnce(&mut Plan<'c>, &[Installed]) -> Result<(), Error>,
) -> Result<Plan<'c>, Error> {
    let mut plan = empty(home, clock)?;
    let listing = read(home)?;
    plan.damaged = listing.damaged.clone();
    let installed = listing.installed;
    let archive: BTreeSet<String> = installed
        .iter()
        .filter(|member| skip.contains(&member.name))
        .map(|member| member.name.clone())
        .collect();
    for name in &archive {
        plan.roots.insert(name.clone());
    }
    adopt(&mut plan, &installed)?;
    let mut ctx = Ctx {
        home,
        fiber_version,
        origin,
        installed: &installed,
        update_all: true,
        archive,
        archive_update: None,
        clock,
    };
    // The installed set is read under the same hold: every remaining
    // member stages from this snapshot, and nothing else changes it meanwhile.
    for member in &installed {
        if plan.damaged.iter().any(|hit| is_damaged(hit, &member.name))
            || ctx.archive.contains(&member.name)
        {
            continue;
        }
        match &member.provenance {
            Provenance::Path(path) => {
                ctx.add_path(&mut plan, path, Some(&member.name))?;
            }
            Provenance::Git { .. } => {
                ctx.stage_git_member(&mut plan, member)?;
            }
        }
        plan.roots.insert(member.name.clone());
    }
    ctx.resolve(&mut plan)?;
    let installed: BTreeSet<&str> = installed.iter().map(|i| i.name.as_str()).collect();
    plan.fresh = plan
        .items
        .keys()
        .filter(|name| !installed.contains(name.as_str()))
        .cloned()
        .collect();
    Ok(plan)
}

/// A first-party member unpacked from a release's extensions archive.
pub(crate) struct ArchiveMember {
    /// Its short archive directory and install directory.
    pub short: String,
    /// Its full extension name.
    pub name: String,
    /// Its checked, unpacked source directory.
    pub source: PathBuf,
}

/// The archive selection and requested scope for an extension update.
#[derive(Clone, Copy)]
pub(crate) struct ArchiveUpdate<'a> {
    /// The checked members unpacked from the release archive.
    pub(crate) members: &'a [ArchiveMember],
    /// The release version used for compatibility and records.
    pub(crate) release_version: &'a str,
    /// The release tag's commit.
    pub(crate) release_commit: &'a str,
    /// The named root to update, or `None` to update all installed members.
    pub(crate) name: Option<&'a str>,
}

/// Stages the archive path for `fiber extension update`: a named root and
/// any dependencies that need an installed archive member, or every
/// installed member for update-all. Other installed members keep their
/// existing path or Git source.
pub(crate) fn plan_extension_update<'c>(
    home: &Path,
    fiber_version: &str,
    origin: &Origin,
    clock: &'c dyn Clock,
    archive: ArchiveUpdate<'_>,
) -> Result<Plan<'c>, Error> {
    let name = archive.name;
    let archive_members = archive.members;
    let mut plan = empty(home, clock)?;
    let listing = read(home)?;
    plan.damaged = listing.damaged.clone();
    let installed = listing.installed;
    let mut ctx = Ctx {
        home,
        fiber_version,
        origin,
        installed: &installed,
        update_all: name.is_none(),
        archive: BTreeSet::new(),
        archive_update: Some(archive),
        clock,
    };

    if let Some(typed) = name {
        let name = full_name(typed);
        if let Some(hit) = plan.damaged.iter().find(|hit| is_damaged(hit, &name)) {
            return Err(Error::Damaged(hit.clone()));
        }
        let Some(have) = installed.iter().find(|member| member.name == name) else {
            return Err(Error::NotInstalled { name });
        };
        let Some(archive_member) = archive_members.iter().find(|member| member.name == name) else {
            return Err(Error::BadArchive {
                archive: EXTENSIONS.into(),
                why: format!("holds no installed member `{name}`"),
            });
        };
        plan.root = name;
        ctx.stage_archive_member(
            &mut plan,
            archive,
            have,
            archive_member,
            AdoptRecord::NamedRoot,
        )?;
    } else {
        for have in &installed {
            if !matches!(&have.provenance, Provenance::Git { .. }) {
                continue;
            }
            let Some(archive_member) = archive_members
                .iter()
                .find(|member| member.name == have.name)
            else {
                continue;
            };
            plan.roots.insert(have.name.clone());
            ctx.stage_archive_member(
                &mut plan,
                archive,
                have,
                archive_member,
                AdoptRecord::UpdateAll,
            )?;
        }
        for have in &installed {
            if ctx.archive.contains(&have.name) {
                continue;
            }
            match &have.provenance {
                Provenance::Path(path) => {
                    ctx.add_path(&mut plan, path, Some(&have.name))?;
                }
                Provenance::Git { .. } => {
                    ctx.stage_git_member(&mut plan, have)?;
                }
            }
            plan.roots.insert(have.name.clone());
        }
    }

    ctx.resolve(&mut plan)?;
    let installed: BTreeSet<&str> = installed
        .iter()
        .map(|member| member.name.as_str())
        .collect();
    plan.fresh = plan
        .items
        .keys()
        .filter(|name| !installed.contains(name.as_str()))
        .cloned()
        .collect();
    Ok(plan)
}

/// How an adopted archive member records the request and version floor.
#[derive(Clone, Copy)]
pub(crate) enum AdoptRecord {
    /// Keep the record, as `fiber update` does.
    Preserve,
    /// A named request is a root and replaces its former minimum.
    NamedRoot,
    /// Update-all records the release as the new minimum.
    UpdateAll,
}

/// One archive-covered member stages into a plan: the installed entry plus
/// the release's version and commit and the member's unpacked archive directory.
pub(crate) struct Adopted<'a> {
    /// The installed member the archive replaces.
    pub installed: &'a Installed,
    /// The member's short directory name in the archive, which is also
    /// its stage target.
    pub short: &'a str,
    /// The release's version.
    pub version: &'a str,
    /// The release tag's commit.
    pub commit: &'a str,
    /// The member's unpacked archive directory.
    pub source: &'a Path,
    /// The request and floor state the plan should record.
    pub record: AdoptRecord,
}

struct Ctx<'a, 'c> {
    home: &'a Path,
    fiber_version: &'a str,
    origin: &'a Origin,
    installed: &'a [Installed],
    /// Whether the plan's roots are no-name update members: their floors
    /// then still constrain resolution.
    update_all: bool,
    /// Whether a staged member is fixed to the release archive rather
    /// than eligible for another git fetch during resolution.
    archive: BTreeSet<String>,
    /// The release archive's installed members and record metadata, if any.
    archive_update: Option<ArchiveUpdate<'a>>,
    clock: &'c dyn Clock,
}

fn own_release_tag(tags: &[String], fiber_version: &str) -> Option<String> {
    let own_tag = format!("v{fiber_version}");
    tags.contains(&own_tag).then_some(own_tag)
}

impl Ctx<'_, '_> {
    fn requested(&self, name: &str, asked: bool) -> bool {
        asked || self.installed.iter().any(|i| i.name == name && i.requested)
    }

    fn stage_archive_member(
        &mut self,
        plan: &mut Plan,
        archive_update: ArchiveUpdate<'_>,
        installed: &Installed,
        member: &ArchiveMember,
        record: AdoptRecord,
    ) -> Result<(), Error> {
        let name = installed.name.clone();
        plan.adopt(
            self.home,
            self.fiber_version,
            &Adopted {
                installed,
                short: &member.short,
                version: archive_update.release_version,
                commit: archive_update.release_commit,
                source: &member.source,
                record,
            },
            self.installed,
        )?;
        self.archive.insert(name);
        Ok(())
    }

    /// Refuses a name whose directory another name already has, in Fiber
    /// home or in this plan. A directory slug a damaged extension holds
    /// fails as [`Error::Damaged`]: reinstall it.
    fn slug_free(&self, plan: &Plan, name: &str) -> Result<(), Error> {
        let mine = slug(name)?;
        if let Some(hit) = plan.damaged.iter().find(|hit| is_damaged(hit, name)) {
            return Err(Error::Damaged(hit.clone()));
        }
        let others = self
            .installed
            .iter()
            .map(|i| &i.name)
            .chain(plan.items.keys());
        for other in others {
            if other != name && slug(other)? == mine {
                return Err(Error::SlugTaken {
                    name: name.into(),
                    other: other.clone(),
                });
            }
        }
        Ok(())
    }

    /// Stages the extension in a local directory. `expect` is the installed
    /// name an update must find there.
    fn add_path(
        &mut self,
        plan: &mut Plan,
        path: &Path,
        expect: Option<&str>,
    ) -> Result<String, Error> {
        let path = fs::canonicalize(path).map_err(io(path))?;
        let manifest = config::read_manifest(&path)?;
        if let Some(expect) = expect
            && manifest.name != expect
        {
            return Err(Error::WrongName {
                asked: expect.into(),
                found: manifest.name,
            });
        }
        self.slug_free(plan, &manifest.name)?;
        // A path keeps its path, and keeps any installed floor with its
        // record: the manifest names the version, not a resolution.
        let floor = self
            .installed
            .iter()
            .find(|i| i.name == manifest.name)
            .and_then(|i| i.floor.clone());
        let record = Record {
            name: manifest.name.clone(),
            provenance: Provenance::Path(path.clone()),
            version: manifest.version.clone(),
            requested: true,
            floor,
        };
        retire(plan, &manifest.name)?;
        let (manifest, providers, paths) = stage(self.home, &path, self.fiber_version, &record)?;
        let name = manifest.name.clone();
        plan.items.insert(
            name.clone(),
            Item {
                name: name.clone(),
                version: record.version,
                provenance: record.provenance,
                changes: None,
                manifest,
                providers,
                paths,
                retained: None,
            },
        );
        Ok(name)
    }

    /// Stages the installed git member the update moves to: every installed
    /// dependent's minimum, the person's own version and the persistent
    /// floor constrain the tag before any fetch; no constraints mean the
    /// newest tag. Shared by an update-all run and the batch plan, which
    /// stages every installed git member this way.
    fn stage_git_member(&mut self, plan: &mut Plan, member: &Installed) -> Result<(), Error> {
        let result = (|| {
            let mut minima = BTreeMap::new();
            for other in self.installed {
                if let Some(min) = other.depends.get(&member.name) {
                    minima.insert(other.name.clone(), min.clone());
                }
            }
            if let Some(floor) = &member.floor {
                minima.insert("your update".into(), floor.clone());
            }
            let (repo, _) = split(&member.name)?;
            let tags = self.origin.tags(repo, self.clock)?;
            // A candidate's own first-party version has no tag until the
            // release, so it is no minimum here, as for an update by name.
            let from_candidate = config::short_name(&member.name) != member.name
                && unreleased(&member.version, self.fiber_version, &tags);
            if member.requested && !from_candidate {
                minima.insert("your install".into(), member.version.clone());
            }
            let tag = newest_within(&member.name, &minima, &tags)?;
            self.add_git(plan, &member.name, Some(tag), false, None, true)
        })();
        result.map_err(|error| {
            if matches!(&error, Error::GitMissing) {
                Error::GitMissingMember {
                    name: member.name.clone(),
                }
            } else {
                error
            }
        })
    }

    /// Fetches `name` at `tag`, or at its newest tag, and stages it.
    /// With `pin`, no tag is listed: the recorded version is fetched at
    /// the recorded commit, with no change list. With `update_all`, this
    /// staging is the no-name update's member for `name`: its tag is
    /// recorded as the floor and its diff is shown, without making it a
    /// person request.
    fn add_git(
        &mut self,
        plan: &mut Plan,
        name: &str,
        tag: Option<String>,
        asked: bool,
        pin: Option<&str>,
        update_all: bool,
    ) -> Result<(), Error> {
        let (repo, dir) = split(name)?;
        self.slug_free(plan, name)?;
        let tag = match tag {
            Some(tag) => tag,
            None => {
                let tags = self.origin.tags(repo, self.clock)?;
                newest(&tags).ok_or_else(|| Error::NoTag { name: name.into() })?
            }
        };
        // Match an unmoved operation's request/floor metadata even when
        // the installed code must be kept.
        let held = self
            .installed
            .iter()
            .find(|i| i.name == name)
            .and_then(|i| i.floor.as_deref());
        let floor = if update_all {
            Some(tag.clone())
        } else if asked && pin.is_none() {
            None
        } else {
            held.map(str::to_owned)
        };
        let clone = plan.scratch.path().join(slug(name)?);
        remove(&clone)?;
        let (commit, changes) = match pin {
            Some(commit) => (
                self.origin.clone_at(repo, commit, &clone, self.clock)?,
                None,
            ),
            None => {
                let old = self
                    .installed
                    .iter()
                    .find(|i| i.name == name)
                    .and_then(|i| match &i.provenance {
                        Provenance::Git { commit } => Some(commit.as_str()),
                        Provenance::Path(_) => None,
                    });
                let history = (asked || update_all) && old.is_some();
                let commit = self.origin.clone(repo, &tag, history, &clone, self.clock)?;
                if let Some(expected) = &plan.release_commit
                    && expected != &commit
                {
                    return Err(Error::ReleaseCommitMismatch {
                        tag: tag.clone(),
                        expected: expected.clone(),
                        actual: commit,
                    });
                }
                // Release identity wins over moved-tag retention. Compare
                // before history: the old commit need not exist in this clone.
                if let Some(have) = self.installed.iter().find(|have| have.name == name)
                    && have.version.trim_start_matches('v') == tag.trim_start_matches('v')
                    && let Provenance::Git { commit: installed } = &have.provenance
                    && installed != &commit
                {
                    retire(plan, name)?;
                    let files = config::extensions_dir(self.home).join(slug(name)?);
                    let record = Record {
                        name: name.into(),
                        version: have.version.clone(),
                        provenance: have.provenance.clone(),
                        requested: self.requested(name, asked),
                        floor,
                    };
                    let manifest = config::read_manifest(&files)?;
                    let providers = config::read_providers(&files)?;
                    let paths = stage_record(self.home, &files, &record)?;
                    plan.items.insert(
                        name.into(),
                        Item {
                            name: name.into(),
                            version: record.version,
                            provenance: record.provenance,
                            changes: None,
                            manifest,
                            providers,
                            paths,
                            retained: Some((
                                files,
                                MovedTag {
                                    name: name.into(),
                                    installed: installed.clone(),
                                    candidate: commit,
                                },
                            )),
                        },
                    );
                    remove(&clone)?;
                    return Ok(());
                }
                let changes = old
                    .filter(|_| history)
                    .map(|old| self.origin.changes(&clone, old, dir, self.clock))
                    .transpose()?;
                (commit, changes)
            }
        };
        remove(&clone.join(".git"))?;
        let record = Record {
            name: name.into(),
            provenance: Provenance::Git { commit },
            // Bare, as an update records a release's version.
            version: tag.strip_prefix('v').unwrap_or(&tag).to_owned(),
            requested: self.requested(name, asked),
            floor,
        };
        retire(plan, name)?;
        let (manifest, providers, paths) =
            stage(self.home, &clone.join(dir), self.fiber_version, &record)?;
        if manifest.name != name {
            remove(&paths.fresh)?;
            return Err(Error::WrongName {
                asked: name.into(),
                found: manifest.name,
            });
        }
        plan.items.insert(
            name.into(),
            Item {
                name: name.into(),
                version: record.version,
                provenance: record.provenance,
                changes,
                manifest,
                providers,
                paths,
                retained: None,
            },
        );
        Ok(())
    }

    /// Settles versions at a fixpoint. A round prunes what is no longer
    /// reachable, replaces one superseded manifest, or fetches one missing
    /// package. A conflict or a failed fetch is reported only when a round
    /// changes nothing and that package is still reachable.
    fn resolve(&mut self, plan: &mut Plan) -> Result<(), Error> {
        let mut seen = BTreeSet::new();
        'round: loop {
            self.prune(plan)?;
            let state: Vec<(String, String)> = plan
                .items
                .iter()
                .map(|(n, i)| (n.clone(), i.version.clone()))
                .collect();
            if !seen.insert(state) {
                return Err(Error::Unresolved);
            }
            let wants = self.wants(plan);
            let names: Vec<String> = reachable(plan)
                .into_iter()
                .filter(|name| name != &plan.root)
                .collect();
            let mut deferred: BTreeMap<String, Error> = BTreeMap::new();
            for dep in &names {
                let Some(have) = self.chosen(plan, dep).map(str::to_owned) else {
                    continue;
                };
                let w = wants.get(dep).cloned().unwrap_or_default();
                match meets(dep, &have, &w) {
                    Ok(true) => {}
                    Ok(false) => {
                        if self.archive.contains(dep) {
                            return match root_meets(dep, &have, &w) {
                                Ok(()) => Err(Error::Unresolved),
                                Err(error) => Err(error),
                            };
                        }
                        match self.stage_dep(plan, dep, &w) {
                            Ok(()) => continue 'round,
                            Err(e) => {
                                deferred.insert(dep.clone(), e);
                            }
                        }
                    }
                    Err(e) => {
                        deferred.insert(dep.clone(), e);
                    }
                }
            }
            for dep in &names {
                if self.chosen(plan, dep).is_some() {
                    continue;
                }
                let w = wants.get(dep).cloned().unwrap_or_default();
                match self.stage_dep(plan, dep, &w) {
                    Ok(()) => continue 'round,
                    Err(e) => {
                        deferred.insert(dep.clone(), e);
                    }
                }
            }
            if let Some(err) = deferred.into_values().next() {
                return Err(err);
            }
            // A personal plan replaces its root's minimum with the new
            // version, or with the installed one when the update leaves
            // the root as it is; a dependency plan validates back-edge minima on
            // the root's name against the unstaged root manifest's
            // version, and the root stays unstaged.
            if let Some(w) = wants.get(&plan.root) {
                if let Some(seed) = &plan.seed {
                    root_meets(&plan.root, &seed.version, w)?;
                } else {
                    let have = self.chosen(plan, &plan.root).unwrap_or_default();
                    root_meets(&plan.root, have, w)?;
                }
            }
            return Ok(());
        }
    }

    /// The version staged for `dep`, or the installed one when this plan
    /// leaves it alone.
    fn chosen<'a>(&'a self, plan: &'a Plan, dep: &str) -> Option<&'a str> {
        plan.items
            .get(dep)
            .map(|item| item.version.as_str())
            .or_else(|| {
                self.installed
                    .iter()
                    .find(|installed| installed.name == dep)
                    .map(|installed| installed.version.as_str())
            })
    }

    /// Drops staged packages nothing reachable depends on any more, and the
    /// directories fetched for them.
    fn prune(&self, plan: &mut Plan) -> Result<(), Error> {
        let reach = reachable(plan);
        let dropped: Vec<String> = plan
            .items
            .keys()
            .filter(|name| !reach.contains(*name))
            .cloned()
            .collect();
        for name in dropped {
            if let Some(item) = plan.items.remove(&name) {
                remove_entry(&item.paths.fresh)?;
            }
        }
        Ok(())
    }

    /// Stages the lowest tag of `dep` that meets `wants`. A slug a
    /// damaged directory holds fails before any fetch: reinstall it.
    fn stage_dep(
        &mut self,
        plan: &mut Plan,
        dep: &str,
        wants: &BTreeMap<String, Want>,
    ) -> Result<(), Error> {
        if let Some(hit) = plan.damaged.iter().find(|hit| is_damaged(hit, dep)) {
            return Err(Error::Damaged(hit.clone()));
        }
        if let Some(installed) = self.installed.iter().find(|member| member.name == dep)
            && let Some(archive_update) = self.archive_update
        {
            match &installed.provenance {
                Provenance::Path(path) => {
                    self.add_path(plan, path, Some(dep))?;
                    return Ok(());
                }
                Provenance::Git { .. } => {
                    if let Some(member) = archive_update
                        .members
                        .iter()
                        .find(|member| member.name == dep)
                    {
                        self.stage_archive_member(
                            plan,
                            archive_update,
                            installed,
                            member,
                            AdoptRecord::Preserve,
                        )?;
                        return Ok(());
                    }
                }
            }
        }
        let (repo, _) = split(dep)?;
        let tag = pick(dep, wants, &self.origin.tags(repo, self.clock)?)?;
        self.add_git(plan, dep, Some(tag), false, None, false)
    }

    /// Each reachable extension's dependencies and, for an installed one the
    /// plan leaves alone, the dependencies it has: name to requirer to
    /// minimum. A version a person installed or updated by name stays a
    /// minimum for that extension, under `your install`, until its record
    /// is gone (`docs/extensions.md`, "Versions"). The plan's root is left
    /// out: this install or update replaces that minimum with the new version.
    fn wants(&self, plan: &Plan) -> BTreeMap<String, BTreeMap<String, Want>> {
        let mut wants: BTreeMap<String, BTreeMap<String, Want>> = BTreeMap::new();
        let mut add = |name: &str, depends: &BTreeMap<String, String>| {
            for (dep, min) in depends {
                wants
                    .entry(dep.clone())
                    .or_default()
                    .insert(name.to_owned(), min.clone());
            }
        };
        for item in plan.items.values() {
            add(&item.name, &item.manifest.depends);
        }
        for have in self.installed {
            if !plan.items.contains_key(&have.name) {
                add(&have.name, &have.depends);
            }
        }
        for have in self.installed {
            if have.requested && have.name != plan.root {
                wants
                    .entry(have.name.clone())
                    .or_default()
                    .insert("your install".into(), have.version.clone());
            }
        }
        // A floor an update-everything run left keeps its version as a
        // minimum, even for the plan's root: replacing the root's person
        // minimum never drops its floor. Only a person replacing the root
        // by name starts its minima over.
        for have in self.installed {
            if have.name == plan.root && !self.update_all {
                continue;
            }
            if let Some(floor) = &have.floor {
                wants
                    .entry(have.name.clone())
                    .or_default()
                    .insert("your update".into(), floor.clone());
            }
        }
        // The unstaged root's own dependencies, under its name: the seed
        // a dependency plan resolves from, absent for a personal plan.
        if let Some(seed) = &plan.seed {
            for (dep, min) in &seed.depends {
                wants
                    .entry(dep.clone())
                    .or_default()
                    .insert(seed.name.clone(), min.clone());
            }
        }
        wants
    }
}

/// Whether `name` is the damaged directory `hit`: its directory's slug.
fn is_damaged(hit: &Damaged, name: &str) -> bool {
    slug(name).is_ok_and(|mine| mine == hit.dir)
}

/// The names reachable from the request through the staged manifests,
/// including dependencies not fetched yet. In dependency mode the unstaged
/// root's own dependencies seed the walk, so a back-edge onto the root
/// ends there instead of staging it.
fn reachable(plan: &Plan) -> BTreeSet<String> {
    let mut reach = BTreeSet::from([plan.root.clone()]);
    reach.extend(plan.roots.iter().cloned());
    let mut queue: Vec<String> = reach.iter().cloned().collect();
    while let Some(name) = queue.pop() {
        let staged = plan.items.get(&name).map(|item| &item.manifest.depends);
        let seeded = plan
            .seed
            .as_ref()
            .filter(|seed| seed.name == name)
            .map(|seed| &seed.depends);
        if let Some(depends) = staged.or(seeded) {
            for dep in depends.keys() {
                if reach.insert(dep.clone()) {
                    queue.push(dep.clone());
                }
            }
        }
    }
    reach
}

#[cfg(test)]
#[path = "manage_tests.rs"]
mod tests;
