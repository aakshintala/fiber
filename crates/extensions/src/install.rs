//! Staging an extension and putting it in place (`docs/extensions.md`,
//! "Installing"): the extension's directory is copied whole into `extensions/<name>/` in Fiber
//! home, renamed into place only once every check has passed, and only
//! then given its manifest's install step, which runs at that final path.
//! A failed step puts every previous version back, so a failed install
//! leaves nothing behind.

use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use config::{Manifest, ProviderData};

use crate::resolve::{at_least, minimum, version_key};
use crate::{API, Error};

/// Where an installed extension came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provenance {
    /// A directory on this machine, as an absolute path.
    Path(PathBuf),
    /// A git repository, at this exact commit.
    Git {
        /// The commit.
        commit: String,
    },
}

/// What `extensions/<name>/.fiber.json` records about an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    /// The extension's full name: its directory name is a slug of it.
    pub(crate) name: String,
    pub(crate) provenance: Provenance,
    pub(crate) version: String,
    /// Asked for, rather than pulled in as a dependency.
    pub(crate) requested: bool,
    /// The lowest version an update-everything run moved this extension
    /// to, kept as a minimum by later installs and removals. Absence
    /// means no floor; it never keeps the extension installed.
    pub(crate) floor: Option<String>,
}

/// The file beside the manifest that holds the [`Record`], so removing the
/// directory removes it too.
pub(crate) const RECORD: &str = ".fiber.json";

impl Record {
    fn to_json(&self) -> serde_json::Value {
        let source = match &self.provenance {
            Provenance::Path(path) => serde_json::json!({ "path": path }),
            Provenance::Git { commit } => serde_json::json!({ "commit": commit }),
        };
        let mut record = serde_json::Map::new();
        record.insert("name".into(), self.name.clone().into());
        record.insert("version".into(), self.version.clone().into());
        record.insert("requested".into(), self.requested.into());
        record.insert("source".into(), source);
        // A missing floor reads as no floor, so writers omit it rather
        // than emitting null.
        if let Some(floor) = &self.floor {
            record.insert("floor".into(), floor.clone().into());
        }
        serde_json::Value::Object(record)
    }

    /// Reads the record in `dir`; every way it can be wrong names the file.
    pub(crate) fn read(dir: &Path) -> Result<Self, Error> {
        let file = dir.join(RECORD);
        let bad = |why: &str| Error::BadRecord {
            path: file.clone(),
            why: why.into(),
        };
        let text = fs::read_to_string(&file).map_err(|e| bad(&e.to_string()))?;
        let json: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| bad(&e.to_string()))?;
        let text = |v: &serde_json::Value, key: &str| {
            v.get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let source = json.get("source").ok_or_else(|| bad("no `source`"))?;
        let provenance = match (text(source, "commit"), text(source, "path")) {
            (Some(commit), None) => Provenance::Git { commit },
            (None, Some(path)) => Provenance::Path(PathBuf::from(path)),
            _ => return Err(bad("`source` is neither a commit nor a path")),
        };
        Ok(Self {
            name: text(&json, "name").ok_or_else(|| bad("no `name`"))?,
            version: text(&json, "version").ok_or_else(|| bad("no `version`"))?,
            requested: json
                .get("requested")
                .and_then(serde_json::Value::as_bool)
                .ok_or_else(|| bad("no `requested`"))?,
            floor: match json.get("floor") {
                None => None,
                Some(serde_json::Value::String(floor)) => {
                    // Only a minimum the resolver can order counts;
                    // anything else is damage.
                    minimum(floor).map_err(|_| bad("bad `floor`"))?;
                    Some(floor.clone())
                }
                Some(_) => return Err(bad("bad `floor`")),
            },
            provenance,
        })
    }
}

/// One process-wide counter behind every temporary name this crate
/// makes, so two calls never return the same string before it wraps.
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// How many temporary names a guard tries before it fails.
const SCRATCH_TRIES: usize = 64;

/// A temporary name: `{prefix}-{pid}-{n}`, with `n` from the
/// process-wide counter. Two calls in one process never return the same
/// string before the counter wraps, which is out of reach for one
/// process; a guard would catch a repeat by `AlreadyExists` anyway.
pub(crate) fn unique_name(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A directory only its holder uses, removed when it is dropped. The
/// directory is created with `mode` (not recursive: a missing parent is
/// `NotFound`, returned at once, not retried); up to 64 names are tried,
/// only on `AlreadyExists`. A taken directory is never entered or
/// removed.
pub(crate) struct Scratch {
    path: PathBuf,
}

impl Scratch {
    pub(crate) fn create(parent: &Path, prefix: &str, mode: u32) -> Result<Scratch, Error> {
        for _ in 0..SCRATCH_TRIES {
            let path = parent.join(unique_name(prefix));
            match DirBuilder::new().mode(mode).create(&path) {
                Ok(()) => return Ok(Scratch { path }),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(&path)(e)),
            }
        }
        Err(io(parent)(io::Error::other(
            "every scratch directory name tried is taken",
        )))
    }

    /// A scratch directory for one fetch, update or release, made in
    /// `config::fetch_scratch_dir(home)`: inside Fiber home, never in the
    /// system temp directory, which a confined shell call may write.
    /// The fetch directory and any missing parent are made `0700` and
    /// checked to be the caller's own; a link at `cache/`, or a fetch
    /// directory that resolves outside `home`, is refused. A failure
    /// making the fetch directory names it; a failure making the scratch
    /// inside it names the scratch. `prefix` is a fixed literal with no `/`.
    pub(crate) fn in_fetch_dir(home: &Path, prefix: &str) -> Result<Scratch, Error> {
        debug_assert!(!prefix.contains('/'), "scratch prefix {prefix:?}");
        let dir = config::fetch_scratch_dir(home);
        let refuse = |why: &str| io(&dir)(io::Error::new(ErrorKind::InvalidInput, why.to_owned()));
        let linked = dir
            .parent()
            .and_then(|cache| fs::symlink_metadata(cache).ok())
            .is_some_and(|meta| meta.file_type().is_symlink());
        if linked {
            return Err(refuse("the cache directory is a link"));
        }
        support::private_fs::create_private_dir(&dir).map_err(io(&dir))?;
        let inside = fs::canonicalize(&dir)
            .and_then(|fetch| Ok(fetch.starts_with(fs::canonicalize(home)?)))
            .map_err(io(&dir))?;
        if !inside {
            return Err(refuse("the fetch directory lies outside Fiber home"));
        }
        Scratch::create(&dir, prefix, 0o700)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        remove(&self.path).unwrap_or(());
    }
}

/// Where a staged copy waits, and where it goes.
#[derive(Clone)]
pub(crate) struct Paths {
    pub(crate) fresh: PathBuf,
    pub(crate) target: PathBuf,
    pub(crate) old: PathBuf,
}

/// Stages only a retained extension's record. Its files never move and its
/// install step never runs; the record shares the normal commit journal.
pub(crate) fn stage_record(home: &Path, target: &Path, record: &Record) -> Result<Paths, Error> {
    let root = config::extensions_dir(home);
    let stem = unique_name(".record");
    let paths = Paths {
        fresh: root.join(format!("{stem}.new")),
        old: root.join(format!("{stem}.old")),
        target: target.join(RECORD),
    };
    let text = record.to_json().to_string();
    support::private_fs::write_private_file(&paths.fresh, text.as_bytes())
        .map_err(io(&paths.fresh))?;
    Ok(paths)
}

/// Every check staging makes on the extension at `source`, without writing
/// anything: its manifest, the Fiber version it needs against
/// `fiber_version`, its API version, its name, and its providers' data.
pub(crate) fn check(
    source: &Path,
    fiber_version: &str,
) -> Result<(Manifest, Vec<ProviderData>), Error> {
    let manifest = config::read_manifest(source)?;
    if !at_least(&manifest.fiber, fiber_version)? {
        return Err(Error::NeedsNewerFiber {
            name: manifest.name,
            needs: manifest.fiber,
            running: fiber_version.into(),
        });
    }
    if manifest.api != API {
        return Err(Error::ApiVersion {
            name: manifest.name,
            api: manifest.api,
        });
    }
    slug(&manifest.name)?;
    if let Some(range) = manifest
        .tui
        .as_ref()
        .and_then(|tui| tui.session_versions.as_ref())
    {
        let valid = version_key(&range.min).is_ok_and(|min| {
            range
                .before
                .as_ref()
                .is_none_or(|before| version_key(before).is_ok_and(|before| before > min))
        });
        if !valid {
            return Err(config::ConfigError::WrongType {
                source_name: format!(
                    "{} ({})",
                    source.join("extension.json").display(),
                    manifest.name
                ),
                key: "tui.session_versions".into(),
                expected: "version tags with min below before".into(),
            }
            .into());
        }
    }
    let providers = config::read_providers(source)?;
    Ok((manifest, providers))
}

/// Checks the extension at `source` and copies it, with its record, to a
/// fresh directory beside where it will live; nothing installed changes.
/// Each call stages under its own name, so two calls never share a
/// directory. The providers returned are read from the copy, which keeps
/// symbolic links as links, so a link that leaves the extension is
/// refused there.
pub(crate) fn stage(
    home: &Path,
    source: &Path,
    fiber_version: &str,
    record: &Record,
) -> Result<(Manifest, Vec<ProviderData>, Paths), Error> {
    let (manifest, _) = check(source, fiber_version)?;
    let slug = slug(&manifest.name)?;
    let (providers, paths) = place(home, source, &slug, record)?;
    Ok((manifest, providers, paths))
}

/// Stages the release member at `source` under the layout-checked `short`,
/// with `record`: `layout` already ran every check staging makes on this
/// member, so this reads its manifest and copies it without checking
/// again. The providers returned are read from the copy, as in [`stage`].
pub(crate) fn stage_under_short(
    home: &Path,
    source: &Path,
    short: &str,
    record: &Record,
) -> Result<(Manifest, Vec<ProviderData>, Paths), Error> {
    let manifest = config::read_manifest(source)?;
    let (providers, paths) = place(home, source, short, record)?;
    Ok((manifest, providers, paths))
}

/// Copies `source`, with its `record`, to a fresh directory beside where
/// it will live under `dir`; nothing installed changes. Each call stages
/// under its own name, so two calls never share a directory. The
/// providers returned are read from the copy, which keeps symbolic links
/// as links, so a link that leaves the extension is refused there.
fn place(
    home: &Path,
    source: &Path,
    dir: &str,
    record: &Record,
) -> Result<(Vec<ProviderData>, Paths), Error> {
    let root = config::extensions_dir(home);
    support::private_fs::create_private_dir(&root).map_err(io(&root))?;
    overlap(source, &root)?;
    let stem = unique_name(&format!(".{dir}"));
    let paths = Paths {
        target: root.join(dir),
        fresh: root.join(format!("{stem}.new")),
        old: root.join(format!("{stem}.old")),
    };
    remove(&paths.fresh)?;
    remove(&paths.old)?;
    let copied = copy(source, &paths.fresh)
        .and_then(|()| write_record(&paths.fresh, record))
        .and_then(|()| config::read_providers(&paths.fresh).map_err(Error::from));
    match copied {
        Ok(providers) => Ok((providers, paths)),
        Err(e) => {
            remove(&paths.fresh)?;
            Err(e)
        }
    }
}

/// Removes every `extensions/<dir>/` that is not a committed member's own
/// directory but whose manifest names a committed member: a member the
/// release newly names commits under its short, so the slugged directory
/// an older install used is stale (`docs/releasing.md`, "Updating"). A
/// directory whose manifest cannot be read is left alone. Each directory
/// is removed on its own, so a failure removes nothing else. A removal
/// failure is returned, so a successful install or update never leaves
/// the duplicate behind.
pub(crate) fn remove_stale_dirs(home: &Path, members: &[(String, String)]) -> Result<(), Error> {
    if members.is_empty() {
        return Ok(());
    }
    let root = config::extensions_dir(home);
    let Ok(entries) = fs::read_dir(&root) else {
        return Ok(());
    };
    let dirs: Vec<(String, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let dir = entry.path();
            dir.is_dir().then_some((name, dir))
        })
        .collect();
    for (short, name) in members {
        for (dir_name, dir) in &dirs {
            if dir_name == short {
                continue;
            }
            let names = config::read_manifest(dir)
                .map(|manifest| manifest.name)
                .ok();
            if names.as_deref() == Some(name.as_str()) {
                remove(dir)?;
            }
        }
    }
    Ok(())
}

/// One directory a commit moves. `had_old` is whether `target` existed
/// before the commit, so a later process can tell a new install from a
/// replacement after the backup is gone.
#[derive(Clone)]
struct Step {
    target: PathBuf,
    old: PathBuf,
    fresh: PathBuf,
    had_old: bool,
}

/// Puts every staged copy in place, then runs each item's step at its
/// target, or puts nothing in place. `run` receives each staged item's
/// index and target path, after every swap has succeeded and before the
/// journal is marked committed. A swap failure and a step failure both roll
/// every swapped copy back: each target is removed and its previous version
/// moved back, so the install stays all or none. The journal
/// `extensions/.commit` is written first. A restore that fails leaves that
/// journal; the next install, update, remove or list finishes it
/// (`recover`).
pub(crate) fn commit_all(
    staged: &[Paths],
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
    run: impl Fn(usize, &Path) -> Result<(), Error>,
) -> Result<(), Error> {
    let Some(dir) = staged
        .first()
        .and_then(|p| p.fresh.parent())
        .map(Path::to_path_buf)
    else {
        return Ok(());
    };
    let mut steps = Vec::new();
    for p in staged {
        let had_old = match fs::symlink_metadata(&p.target) {
            Ok(_) => true,
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(io(&p.target)(e)),
        };
        steps.push(Step {
            target: p.target.clone(),
            old: p.old.clone(),
            fresh: p.fresh.clone(),
            had_old,
        });
    }
    write_journal(&dir, false, &steps)?;
    let mut done = Vec::new();
    let swapping = crate::installed::swap_lock(&dir)?;
    for (p, step) in staged.iter().zip(&steps) {
        // The step that fails is rolled back too: its own put-back may
        // have failed.
        done.push(step.clone());
        if let Err(e) = swap(&p.fresh, &p.target, &p.old, &rename) {
            return rollback(&dir, staged, &done, &rename, e);
        }
    }
    drop(swapping);
    // Every swap is done, so each step runs at the final path its files
    // keep. A step that fails puts every swapped copy back, including the
    // ones whose steps already ran.
    for (i, p) in staged.iter().enumerate() {
        if let Err(e) = run(i, &p.target) {
            let _swapping = crate::installed::swap_lock(&dir)?;
            return rollback(&dir, staged, &steps, &rename, e);
        }
    }
    if let Err(e) = write_journal(&dir, true, &steps) {
        let _swapping = crate::installed::swap_lock(&dir)?;
        return rollback(&dir, staged, &steps, &rename, e);
    }
    // The committed journal is written, so the install has happened. A
    // cleanup failure after it no longer fails the command: the next
    // operation's lock finishes that cleanup, and a committed journal
    // only ever deletes the `old` and `fresh` copies.
    let _cleanup = recover(&dir);
    Ok(())
}

/// Finishes `dir/.commit` if a commit stopped halfway. An uncommitted
/// journal is rolled back; a committed one drops the backups.
pub(crate) fn recover(dir: &Path) -> Result<(), Error> {
    let Some((committed, steps)) = read_journal(dir)? else {
        return Ok(());
    };
    if committed {
        for step in &steps {
            remove_entry(&step.old)?;
            remove_entry(&step.fresh)?;
        }
    } else {
        let _swapping = crate::installed::swap_lock(dir)?;
        for step in &steps {
            abort_step(step, &|from, to| fs::rename(from, to))?;
        }
    }
    remove_journal(dir)
}

/// Puts every swapped copy back after a failed swap or a failed step.
/// `done` holds the steps that reached their target, including the one
/// that failed. A step's own error is returned unchanged; only a restore
/// that fails becomes [`Error::Rollback`], leaving the journal for the
/// next operation.
fn rollback(
    dir: &Path,
    staged: &[Paths],
    done: &[Step],
    rename: &impl Fn(&Path, &Path) -> io::Result<()>,
    error: Error,
) -> Result<(), Error> {
    let mut stuck = Vec::new();
    for step in done {
        if abort_step(step, rename).is_err() {
            stuck.push(step.target.clone());
        }
    }
    for p in staged {
        remove_entry(&p.fresh).unwrap_or(());
    }
    if stuck.is_empty() {
        remove_journal(dir)?;
        return Err(error);
    }
    Err(Error::Rollback {
        why: error.to_string(),
        stuck,
    })
}

fn abort_step(step: &Step, rename: &impl Fn(&Path, &Path) -> io::Result<()>) -> Result<(), Error> {
    if exists(&step.old)? {
        if exists(&step.target)? {
            remove_entry(&step.target)?;
        }
        rename(&step.old, &step.target).map_err(io(&step.old))?;
    } else if !step.had_old && exists(&step.target)? {
        // A new install has no backup. Whatever landed at `target` goes.
        remove_entry(&step.target)?;
    }
    if exists(&step.fresh)? {
        remove_entry(&step.fresh)?;
    }
    Ok(())
}

fn exists(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(path)(e)),
    }
}

fn write_journal(dir: &Path, committed: bool, steps: &[Step]) -> Result<(), Error> {
    let path = dir.join(".commit");
    let tmp = dir.join(".commit.new");
    let body: Vec<serde_json::Value> = steps
        .iter()
        .map(|step| {
            serde_json::json!({
                "target": step.target.display().to_string(),
                "old": step.old.display().to_string(),
                "fresh": step.fresh.display().to_string(),
                "had_old": step.had_old,
            })
        })
        .collect();
    let text = serde_json::json!({ "committed": committed, "steps": body }).to_string();
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io(&tmp))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(io(&tmp))?;
    file.write_all(text.as_bytes()).map_err(io(&tmp))?;
    file.sync_all().map_err(io(&tmp))?;
    fs::rename(&tmp, &path).map_err(io(&path))
}

fn read_journal(dir: &Path) -> Result<Option<(bool, Vec<Step>)>, Error> {
    let path = dir.join(".commit");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(&path)(e)),
    };
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| io(&path)(io::Error::other(e)))?;
    let bad = |why: &str| io(&path)(io::Error::other(why));
    let committed = value
        .get("committed")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| bad("no `committed`"))?;
    let raw = value
        .get("steps")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| bad("no `steps`"))?;
    let mut steps = Vec::new();
    for step in raw {
        let field = |key: &str| {
            step.get(key)
                .and_then(serde_json::Value::as_str)
                .map(PathBuf::from)
                .ok_or_else(|| bad("a step is missing a path"))
        };
        steps.push(Step {
            target: field("target")?,
            old: field("old")?,
            fresh: field("fresh")?,
            had_old: step
                .get("had_old")
                .and_then(serde_json::Value::as_bool)
                .ok_or_else(|| bad("no `had_old`"))?,
        });
    }
    Ok(Some((committed, steps)))
}

fn remove_journal(dir: &Path) -> Result<(), Error> {
    let path = dir.join(".commit");
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(&path)(e)),
    }
}

/// Writes the record as a new file: a link a package carries under that name
/// is replaced, never written through.
fn write_record(dir: &Path, record: &Record) -> Result<(), Error> {
    let file = dir.join(RECORD);
    if fs::symlink_metadata(&file).is_ok() {
        fs::remove_file(&file).map_err(io(&file))?;
    }
    let mut out = support::private_fs::create_private_file(&file).map_err(io(&file))?;
    out.write_all(record.to_json().to_string().as_bytes())
        .map_err(io(&file))
}

/// Moves `fresh` to `target`. An installed copy is moved to `old` first and
/// moved back if `fresh` cannot take its place, so a failure leaves the
/// installed copy as it was.
fn swap(
    fresh: &Path,
    target: &Path,
    old: &Path,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), Error> {
    let replacing = exists(target)?;
    if replacing {
        rename(target, old).map_err(io(target))?;
    }
    if let Err(e) = rename(fresh, target) {
        if replacing {
            rename(old, target).map_err(io(old))?;
        }
        return Err(io(target)(e));
    }
    Ok(())
}

/// Refuses a source that holds `extensions/` or lies inside it: the copy
/// would read what it writes, or replace what it reads.
fn overlap(source: &Path, root: &Path) -> Result<(), Error> {
    let source = fs::canonicalize(source).map_err(io(source))?;
    let root = fs::canonicalize(root).map_err(io(root))?;
    if root.starts_with(&source) || source.starts_with(&root) {
        return Err(Error::Overlaps { path: source });
    }
    Ok(())
}

/// `extensions/<name>/`'s directory name ([`config::dir_name`]): the short
/// name of a first-party extension, else every `/` becomes `-`, as for a
/// project key (`docs/state.md`, "What each part holds").
pub(crate) fn slug(name: &str) -> Result<String, Error> {
    let slug = config::dir_name(name);
    if slug.is_empty() || slug.starts_with('.') || slug.contains('\0') {
        return Err(Error::BadName { name: name.into() });
    }
    Ok(slug)
}

/// Copies a directory tree, keeping symbolic links as links.
pub(crate) fn copy(from: &Path, to: &Path) -> Result<(), Error> {
    support::private_fs::create_private_dir(to).map_err(io(to))?;
    for entry in fs::read_dir(from).map_err(io(from))? {
        let entry = entry.map_err(io(from))?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(io(&src))?;
        if kind.is_dir() {
            copy(&src, &dst)?;
        } else if kind.is_symlink() {
            symlink(fs::read_link(&src).map_err(io(&src))?, &dst).map_err(io(&dst))?;
        } else {
            support::private_fs::copy_private(&src, &dst).map_err(io(&dst))?;
        }
    }
    Ok(())
}

pub(crate) fn remove(dir: &Path) -> Result<(), Error> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(io(dir)(e)),
        Ok(()) | Err(_) => Ok(()),
    }
}

/// Removes either a directory swap or a record-only swap's file.
pub(crate) fn remove_entry(dir: &Path) -> Result<(), Error> {
    let result = match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(dir),
        Ok(_) => fs::remove_file(dir),
        Err(error) => Err(error),
    };
    match result {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(io(dir)(e)),
        Ok(()) | Err(_) => Ok(()),
    }
}

pub(crate) fn io(path: &Path) -> impl Fn(io::Error) -> Error {
    let path: PathBuf = path.to_path_buf();
    move |source| Error::Io {
        path: path.clone(),
        source,
    }
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
