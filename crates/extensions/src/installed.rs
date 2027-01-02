//! What is installed, and `fiber extension remove` (`docs/extensions.md`, "Installing").

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use contract::clock::Clock;

use crate::Error;
use crate::git::{full_name, short_name};
use crate::install::{Provenance, Record, io, recover, remove, slug};

/// An installed extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Its name.
    pub name: String,
    /// Its version: the tag it was fetched at, or a local path's manifest
    /// version.
    pub version: String,
    /// Where it came from.
    pub provenance: Provenance,
    /// Asked for, rather than pulled in as a dependency.
    pub requested: bool,
    /// The lowest version an update-everything run moved this extension
    /// to, kept as a minimum by later installs and removals. It never
    /// keeps the extension installed: removal still depends only on
    /// requested roots and manifest dependencies.
    pub floor: Option<String>,
    /// The extensions it depends on, each with a minimum version.
    pub depends: BTreeMap<String, String>,
}

/// How many times, ten milliseconds apart, a second operation tries for the
/// lock before it fails. A process another thread just started can hold a
/// copy of the lock's file for a moment after its owner let go.
pub(crate) const LOCK_TRIES: u32 = 50;

/// How many times a session's read of the installed set tries for the lock
/// before it reads without it: two seconds, so a short install ends first.
const SESSION_LOCK_TRIES: u32 = 200;

/// The lock on the `extensions/` directory itself, held exclusively only
/// while directories in it are renamed or deleted, and shared while they are
/// read, for as long as an [`Entries`] lives. It is never held across a fetch, a question or an install step, so
/// a reader sees the set before or after a change, never between. Locking the
/// directory adds no file to it.
pub(crate) fn swap_lock(root: &Path) -> Result<File, Error> {
    let file = File::open(root).map_err(io(root))?;
    #[cfg(test)]
    report_contended(file.try_lock());
    file.lock().map_err(io(root))?;
    Ok(file)
}

#[cfg(test)]
thread_local! {
    /// Run once, by this thread, when the lock on `extensions/` is held
    /// elsewhere and this thread is about to wait for it: how a test knows
    /// the thread got there.
    pub(crate) static ON_CONTENDED: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn report_contended(tried: Result<(), TryLockError>) {
    if matches!(tried, Err(TryLockError::WouldBlock))
        && let Some(report) = ON_CONTENDED.take()
    {
        report();
    }
}

/// The file lock over `extensions/.lock`. A plan keeps one across approval.
pub(crate) struct Lock {
    /// Kept so dropping the lock releases it.
    #[allow(
        dead_code,
        reason = "the file descriptor owns the advisory lock for the guard's lifetime"
    )]
    file: File,
}

/// Takes the one lock over `extensions/` that every install, update, remove
/// and list holds from its first read to its last write. The file is
/// `extensions/.lock`. A second operation waits half a second on `clock`,
/// then fails with [`Error::Busy`]. A commit that stopped halfway is
/// finished before the lock is returned.
pub(crate) fn lock(home: &Path, clock: &dyn Clock) -> Result<Lock, Error> {
    lock_within(home, clock, LOCK_TRIES)
}

fn lock_within(home: &Path, clock: &dyn Clock, tries: u32) -> Result<Lock, Error> {
    let root = config::extensions_dir(home);
    support::private_fs::create_private_dir(&root).map_err(io(&root))?;
    let path = root.join(".lock");
    let file = File::options()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .map_err(io(&path))?;
    for _ in 0..tries {
        match file.try_lock() {
            Ok(()) => {
                recover(&root)?;
                return Ok(Lock { file });
            }
            Err(TryLockError::WouldBlock) => clock.sleep(Duration::from_millis(10)),
            Err(TryLockError::Error(e)) => return Err(io(&path)(e)),
        }
    }
    Err(Error::Busy)
}

/// An `extensions/<dir>/` whose install record is missing or unreadable.
///
/// Any failure of the record's read is damage: a missing file, an I/O
/// error, invalid JSON, or a missing or mistyped key. The record is read
/// before the manifest, so a damaged directory never surfaces a manifest
/// error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damaged {
    /// The manifest's name, or the directory's name when the manifest
    /// does not read.
    pub name: String,
    /// The directory's file name (its slug).
    pub(crate) dir: String,
}

impl fmt::Display for Damaged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = short_name(&self.name);
        write!(
            f,
            "`{shown}` is damaged; run `fiber extension reinstall {shown}`."
        )
    }
}

impl Damaged {
    /// The skip line, without the `fiber: ` prefix: a damaged extension's
    /// dependency minimums are unknown, so the versions chosen did not
    /// count them.
    pub fn skipped(&self) -> String {
        let shown = short_name(&self.name);
        format!(
            "`{shown}` is damaged, so its dependency minimums are unknown and the versions chosen did not count them; run `fiber extension reinstall {shown}`."
        )
    }
}

/// What is installed: the healthy extensions and the damaged directories.
/// A manifest that cannot be read beside a healthy record stays a hard
/// error.
#[derive(Debug, Default)]
pub struct Listing {
    /// The healthy extensions, sorted by name.
    pub installed: Vec<Installed>,
    /// The damaged directories, sorted by name.
    pub damaged: Vec<Damaged>,
}

/// The installed extensions, by name. A directory whose install record is
/// missing or cannot be read is listed as damaged instead of failing the
/// command. A manifest that cannot be read beside a healthy record is an
/// error naming the file. A commit that stopped halfway is finished
/// first, under the same lock every other operation takes.
pub fn list(home: &Path, clock: &dyn Clock) -> Result<Listing, Error> {
    let root = config::extensions_dir(home);
    if !root.try_exists().map_err(io(&root))? {
        return Ok(Listing::default());
    }
    let _lock = lock(home, clock)?;
    read(home)
}

/// One healthy extension with where it lives and what its manifest says:
/// the locked read every loader shares, so no loader reads the manifest
/// twice and every loader skips the same damaged directories.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub(crate) installed: Installed,
    pub(crate) dir: PathBuf,
    pub(crate) manifest: config::Manifest,
}

/// What is installed, with manifests: the healthy extensions in directory
/// order and the damaged directories.
#[derive(Debug, Default)]
pub(crate) struct Entries {
    pub(crate) found: Vec<Entry>,
    pub(crate) damaged: Vec<Damaged>,
    /// The shared lock on the `extensions/` directory. A caller that reads
    /// files under an entry's `dir` keeps this value until it has read them,
    /// so no directory is renamed or deleted between.
    _swap: Option<File>,
}

/// The installed extensions, without taking the lock. The caller holds it
/// and has already finished any commit that stopped halfway.
pub(crate) fn read(home: &Path) -> Result<Listing, Error> {
    let entries = read_entries(home)?;
    let mut installed: Vec<Installed> = entries.found.into_iter().map(|e| e.installed).collect();
    let mut damaged = entries.damaged;
    installed.sort_by(|a, b| a.name.cmp(&b.name));
    damaged.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Listing { installed, damaged })
}

/// The installed extensions with their manifests, without taking the lock.
/// The caller holds it and has already finished any commit that stopped
/// halfway. `found` is in directory file-name order, as `Providers::load`
/// iterates, so collision notices keep their order.
pub(crate) fn read_entries(home: &Path) -> Result<Entries, Error> {
    let root = config::extensions_dir(home);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Entries::default()),
        Err(e) => return Err(io(&root)(e)),
    };
    // Held as long as the entries are. The listing is taken again under it.
    let swap = File::open(&root).map_err(io(&root))?;
    #[cfg(test)]
    report_contended(swap.try_lock_shared());
    swap.lock_shared().map_err(io(&root))?;
    drop(entries);
    let entries = fs::read_dir(&root).map_err(io(&root))?;
    let mut found = Vec::new();
    let mut damaged = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io(&root))?;
        let dir = entry.path();
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        if dir_name.starts_with('.') || !dir.is_dir() {
            continue;
        }
        let record = match Record::read(&dir) {
            Ok(record) => record,
            Err(_) => {
                // The fix names the directory: only a manifest whose name
                // slugs to this directory names the entry, so `reinstall`
                // of the displayed name reaches this directory.
                let name = config::read_manifest(&dir)
                    .ok()
                    .map(|manifest| manifest.name)
                    .filter(|name| slug(name).is_ok_and(|mine| mine == dir_name))
                    .unwrap_or_else(|| dir_name.clone());
                damaged.push(Damaged {
                    name,
                    dir: dir_name,
                });
                continue;
            }
        };
        let manifest = config::read_manifest(&dir)?;
        let installed = Installed {
            name: manifest.name.clone(),
            version: record.version,
            provenance: record.provenance,
            requested: record.requested,
            floor: record.floor,
            depends: manifest.depends.clone(),
        };
        found.push(Entry {
            installed,
            dir,
            manifest,
        });
    }
    found.sort_by(|a, b| a.dir.file_name().cmp(&b.dir.file_name()));
    damaged.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Entries {
        found,
        damaged,
        _swap: Some(swap),
    })
}

/// The installed extensions with their manifests, for a session's load.
/// Under the same lock every other operation takes, a commit that stopped
/// halfway is finished first. An operation that keeps the lock past
/// [`SESSION_LOCK_TRIES`] is still fetching, asking or running an install
/// step, so the set is read as it stands.
pub(crate) fn locked_entries(home: &Path, clock: &dyn Clock) -> Result<Entries, Error> {
    let root = config::extensions_dir(home);
    if !root.try_exists().map_err(io(&root))? {
        return Ok(Entries::default());
    }
    let _lock = match lock_within(home, clock, SESSION_LOCK_TRIES) {
        Ok(lock) => Some(lock),
        Err(Error::Busy) => None,
        Err(e) => return Err(e),
    };
    read_entries(home)
}

/// Whether the extension `name` loads: `extensions."<name>".enabled`,
/// default true (`docs/configuration.md`, "Keys").
pub fn is_enabled(config: &config::Config, name: &str) -> bool {
    let segments = vec![
        "extensions".to_owned(),
        name.to_owned(),
        "enabled".to_owned(),
    ];
    config
        .get_segments(&segments, None)
        .and_then(|(value, _)| value.as_bool())
        .unwrap_or(true)
}

/// The healthy installed extensions' names beside their directories: every
/// `extensions/<dir>/` whose install record reads, sorted by directory
/// file name. Best-effort and infallible: a missing or unreadable
/// `extensions/`, an unreadable entry, a name starting with `.` (an
/// install in progress) and a directory whose record is missing or
/// unreadable each contribute nothing. Only the record is read; no
/// manifest, Lua or repository code is loaded. The name is the record's,
/// as installed.
pub fn package_names(home: &Path) -> Vec<(String, PathBuf)> {
    let root = config::extensions_dir(home);
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let dir = entry.path();
        let Ok(record) = Record::read(&dir) else {
            continue;
        };
        dirs.push((record.name, dir));
    }
    dirs.sort_by(|a, b| a.1.file_name().cmp(&b.1.file_name()));
    dirs
}

/// What `fiber extension remove` will delete, worked out under the lock. Dropping it
/// deletes nothing.
pub struct Removal {
    /// The extensions that go: the one asked for, then each dependency
    /// nothing left needs.
    pub names: Vec<String>,
    /// Their data directories and settings files that exist, for the
    /// prompt: every path it deletes is named before anything goes.
    pub data: Vec<PathBuf>,
    home: PathBuf,
    data_dirs: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    _lock: Lock,
}

impl Removal {
    /// Deletes the extensions, their data directories and their settings.
    /// The settings go through `config`, which owns their deletion; a
    /// settings path that is a directory fails naming it, instead of
    /// being removed as one.
    pub fn commit(self) -> Result<(), Error> {
        for path in &self.data_dirs {
            present(path)?;
        }
        let swapping = swap_lock(&config::extensions_dir(&self.home))?;
        for dir in &self.dirs {
            remove(dir)?;
        }
        drop(swapping);
        for path in &self.data_dirs {
            // `present` already ran. A path that vanished since then is
            // already gone; any other failure names the path.
            let gone = if path.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            match gone {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(path)(e)),
            }
        }
        for name in &self.names {
            config::remove_extension_settings(&self.home, name)?;
        }
        Ok(())
    }
}

/// Whether `path` is there. [`std::io::ErrorKind::NotFound`] is absence;
/// any other metadata error fails, naming `path`.
fn present(path: &Path) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io(path)(e)),
    }
}

/// Works out what removing `typed` deletes (`docs/state.md`, "What each part
/// holds"; `docs/configuration.md`, "Extension settings").
pub fn removal(home: &Path, typed: &str, clock: &dyn Clock) -> Result<Removal, Error> {
    let lock = lock(home, clock)?;
    let name = full_name(typed);
    let listing = read(home)?;
    // A damaged directory is removed by its directory name, without
    // reading its record, so removal always works.
    let damaged = listing
        .damaged
        .iter()
        .find(|hit| slug(&name).is_ok_and(|mine| mine == hit.dir))
        .cloned();
    let mut left = listing.installed;
    let mut names = Vec::new();
    let mut damaged_dir: Option<String> = None;
    let mut next = match damaged {
        Some(hit) => {
            names.push(hit.name.clone());
            damaged_dir = Some(hit.dir.clone());
            orphan(&left)
        }
        None => {
            // Removal deletes `extensions/<slug>/`. A record that names
            // the extension from a directory left under another layout
            // does not make that directory exist.
            let path = config::extensions_dir(home).join(slug(&name)?);
            match left.iter().position(|i| i.name == name) {
                Some(i) if present(&path)? => Some(i),
                _ => {
                    return Err(Error::NothingToRemove {
                        name,
                        dir: path.display().to_string(),
                    });
                }
            }
        }
    };
    // One orphan cascade over the healthy extensions, whether the one
    // asked for was damaged or healthy.
    while let Some(i) = next {
        let taken = left.remove(i);
        names.push(taken.name);
        next = orphan(&left);
    }
    let layers = layers(home)?;
    let mut dirs = Vec::new();
    let mut data_dirs = Vec::new();
    let mut data = Vec::new();
    // The damaged directory is named by its directory, without reading
    // its record; every orphan cascades from its healthy name. The
    // prompt and the deletion read the same results, so they agree.
    let mut orphan_names = names.iter();
    if let Some(dir) = damaged_dir {
        orphan_names.next();
        dirs.push(config::extensions_dir(home).join(&dir));
        let (gone, found) = existing_data(&layers, &dir)?;
        data.extend(gone.iter().cloned());
        data.extend(found.iter().cloned());
        data_dirs.extend(gone);
    }
    for name in orphan_names {
        let dir = slug(name)?;
        dirs.push(config::extensions_dir(home).join(&dir));
        let (gone, found) = existing_data(&layers, &dir)?;
        data.extend(gone.iter().cloned());
        data.extend(found.iter().cloned());
        data_dirs.extend(gone);
    }
    Ok(Removal {
        names,
        data,
        home: home.to_path_buf(),
        data_dirs,
        dirs,
        _lock: lock,
    })
}

/// The first healthy extension nothing left needs: non-requested and
/// not named in any remaining dependency list. The orphan cascade calls
/// this once per removal, shared by healthy and damaged removals.
fn orphan(left: &[Installed]) -> Option<usize> {
    left.iter()
        .position(|i| !i.requested && !left.iter().any(|other| other.depends.contains_key(&i.name)))
}

/// Fiber home and each project in it: the layers a removal reads data
/// and settings from.
fn layers(home: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut layers = vec![home.to_path_buf()];
    let projects = home.join("projects");
    match fs::read_dir(&projects) {
        Ok(entries) => {
            for entry in entries {
                layers.push(entry.map_err(io(&projects))?.path());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(&projects)(e)),
    }
    Ok(layers)
}

/// What exists for the extension directory `dir`, in layer order: the
/// data directories `commit` deletes itself, and the settings files the
/// prompt lists. The settings paths are listed for the prompt only:
/// `commit` deletes them through `config`.
fn existing_data(layers: &[PathBuf], dir: &str) -> Result<(Vec<PathBuf>, Vec<PathBuf>), Error> {
    let mut gone = Vec::new();
    let mut found = Vec::new();
    for layer in layers {
        let data_dir = config::extension_data_dir(layer, dir);
        if present(&data_dir)? {
            gone.push(data_dir);
        }
        // `dir` is already slugged, and slugging twice changes nothing:
        // this is the file `remove_extension_settings` deletes.
        let settings = config::settings_file(layer, dir);
        if present(&settings)? {
            found.push(settings);
        }
    }
    Ok((gone, found))
}

#[cfg(test)]
#[path = "installed_tests.rs"]
mod installed_tests;
