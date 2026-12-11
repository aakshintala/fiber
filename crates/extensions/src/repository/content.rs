//! The content hash of an item, and `pinned.json`, the index that lets a
//! session hash a file again only when its size or modification time changed
//! (`docs/state.md`, "What each part holds"; `docs/performance.md`).
//!
//! The hash is the lowercase hex SHA-256 over, in order: the kind's name and
//! a NUL; for a hook or a server, its declaration as compact JSON with keys
//! sorted, behind an 8-byte little-endian length; then, for each pinned file
//! sorted by path bytes, the path (relative to the package directory for an
//! extension, to the repository root otherwise, `/`-separated) behind an
//! 8-byte length, one byte that is 1 when any execute bit is set and 0
//! otherwise, and the file's own SHA-256. A file's own hash covers its
//! content only, which is what the index stores. The format is internal.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use contract::events::OfferedKind;
use ring::digest::{Context, SHA256};
use rustix::fs::{FileType, Mode, OFlags, fstat, open, openat};
use serde_json::{Map, Value, json};

use super::declared::{PinnedFile, RepoItem};
use super::kind_name;
use crate::Error;
use crate::install::io as io_error;

/// How much of a file is read at a time.
pub(super) const CHUNK: usize = 64 * 1024;

/// A file's own SHA-256.
pub(crate) type Digest = [u8; 32];

/// What the index records of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    size: u64,
    mtime_ns: u64,
    hash: Digest,
}

/// `pinned.json`: each declared path's size, modification time and hash. An
/// index, not a record: a missing or damaged file costs a re-hash and
/// nothing else.
#[derive(Debug)]
pub struct Index {
    file: Option<PathBuf>,
    entries: BTreeMap<String, Entry>,
    dirty: bool,
}

impl Index {
    /// Reads `pinned.json` in Fiber home. A file that is missing or does not
    /// read is an empty index.
    pub fn load(home: &Path) -> Self {
        let file = home.join("pinned.json");
        let entries = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .map(|value| parse(&value))
            .unwrap_or_default();
        Self {
            file: Some(file),
            entries,
            dirty: false,
        }
    }

    /// An index that is never saved.
    pub(crate) fn scratch() -> Self {
        Self {
            file: None,
            entries: BTreeMap::new(),
            dirty: false,
        }
    }

    /// Writes the index when it changed: to a temporary file in Fiber home,
    /// renamed over `pinned.json`. Two sessions racing leave the last
    /// writer's, and a lost entry costs one re-hash.
    pub fn save(&mut self) -> Result<(), Error> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        let mut map = Map::new();
        for (path, entry) in &self.entries {
            map.insert(
                path.clone(),
                json!({
                    "size": entry.size,
                    "mtime_ns": entry.mtime_ns,
                    "hash": support::hex(&entry.hash),
                }),
            );
        }
        support::private_fs::write_private_file(file, Value::Object(map).to_string().as_bytes())
            .map_err(io_error(file))?;
        self.dirty = false;
        Ok(())
    }
}

fn parse(value: &Value) -> BTreeMap<String, Entry> {
    let mut entries = BTreeMap::new();
    for (path, entry) in value.as_object().into_iter().flatten() {
        let parsed = (|| {
            Some(Entry {
                size: entry.get("size")?.as_u64()?,
                mtime_ns: entry.get("mtime_ns")?.as_u64()?,
                hash: from_hex(entry.get("hash")?.as_str()?)?,
            })
        })();
        if let Some(parsed) = parsed {
            entries.insert(path.clone(), parsed);
        }
    }
    entries
}

/// The content hash of an item: see the module's description.
pub fn hash(index: &mut Index, item: &RepoItem) -> Result<String, Error> {
    hash_and_visit(index, item, true, |_, _, _| Ok(()))
}

/// Hashes each repository file and optionally consumes it through its held
/// descriptor. Hash-only calls may use a matching no-follow stat to skip the
/// open; consumers receive the descriptor used for hashing.
pub(crate) fn hash_and_visit(
    index: &mut Index,
    item: &RepoItem,
    allow_index_shortcut: bool,
    mut visit: impl FnMut(&PinnedFile, &mut File, &fs::Metadata) -> Result<(), Error>,
) -> Result<String, Error> {
    let root = RepositoryRoot::open(item)?;
    let mut parts = Vec::with_capacity(item.files.len());
    for source in &item.files {
        let key = source.path.to_string_lossy().into_owned();
        if allow_index_shortcut
            && let Ok(metadata) = fs::symlink_metadata(&source.path)
            && metadata.file_type().is_file()
            && let Some(digest) = cached_digest(index, &key, &metadata)
        {
            let exec = metadata.mode() & 0o111 != 0;
            pause_after_repository_hash(&source.path);
            parts.push((source.rel.as_str(), exec, digest));
            continue;
        }
        let (mut file, metadata) = root.open_file(item, source)?;
        let exec = metadata.mode() & 0o111 != 0;
        let digest = if let Some(digest) = cached_digest(index, &key, &metadata) {
            digest
        } else {
            let digest = digest_file(&mut file).map_err(|e| pin_io(&item.name, &source.path, e))?;
            let opened = file
                .metadata()
                .map_err(|e| pin_io(&item.name, &source.path, e))?;
            if let Some(mtime_ns) = mtime_ns(&opened) {
                index.entries.insert(
                    key,
                    Entry {
                        size: opened.len(),
                        mtime_ns,
                        hash: digest,
                    },
                );
                index.dirty = true;
            }
            digest
        };
        pause_after_repository_hash(&source.path);
        visit(source, &mut file, &metadata)?;
        parts.push((source.rel.as_str(), exec, digest));
    }
    Ok(item_hash(item.kind, item.declaration.as_ref(), parts))
}

/// The hash of `files`, each a path under the item's base directory and where
/// to read it. The copy's check calls this on the copy, with a scratch index.
pub(crate) fn hash_paths<'a>(
    index: &mut Index,
    item: &str,
    kind: OfferedKind,
    declaration: Option<&Value>,
    files: impl Iterator<Item = (&'a str, &'a Path)>,
) -> Result<String, Error> {
    let mut parts = Vec::new();
    for (rel, path) in files {
        let (exec, digest) = file_digest(index, item, path)?;
        parts.push((rel, exec, digest));
    }
    Ok(item_hash(kind, declaration, parts))
}

fn item_hash(
    kind: OfferedKind,
    declaration: Option<&Value>,
    mut parts: Vec<(&str, bool, Digest)>,
) -> String {
    parts.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut ctx = Context::new(&SHA256);
    ctx.update(kind_name(kind).as_bytes());
    ctx.update(&[0]);
    if let Some(declaration) = declaration {
        // `serde_json` without `preserve_order` writes keys sorted.
        let text = declaration.to_string();
        ctx.update(&(text.len() as u64).to_le_bytes());
        ctx.update(text.as_bytes());
    }
    for (rel, exec, digest) in parts {
        ctx.update(&(rel.len() as u64).to_le_bytes());
        ctx.update(rel.as_bytes());
        ctx.update(&[u8::from(exec)]);
        ctx.update(&digest);
    }
    support::hex(ctx.finish().as_ref())
}

/// The open repository root held across an item's file walks.
struct RepositoryRoot {
    fd: OwnedFd,
}

impl RepositoryRoot {
    fn open(item: &RepoItem) -> Result<Self, Error> {
        if !item.root.is_absolute() {
            return Err(invalid_path(&item.name, &item.root));
        }
        let mut fd: OwnedFd = open(
            "/",
            OFlags::RDONLY
                .union(OFlags::DIRECTORY)
                .union(OFlags::CLOEXEC),
            Mode::empty(),
        )
        .map_err(|error| pin_errno(&item.name, &item.root, error))?;
        for component in item.root.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    let next: OwnedFd = openat(
                        &fd,
                        name,
                        OFlags::RDONLY
                            .union(OFlags::DIRECTORY)
                            .union(OFlags::NOFOLLOW)
                            .union(OFlags::CLOEXEC),
                        Mode::empty(),
                    )
                    .map_err(|error| pin_errno(&item.name, &item.root, error))?;
                    fd = next;
                }
                Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                    return Err(invalid_path(&item.name, &item.root));
                }
            }
        }
        let stat = fstat(&fd).map_err(|error| pin_errno(&item.name, &item.root, error))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
            return Err(invalid_path(&item.name, &item.root));
        }
        Ok(Self { fd })
    }

    fn open_file(
        &self,
        item: &RepoItem,
        source: &PinnedFile,
    ) -> Result<(File, fs::Metadata), Error> {
        pause_before_repository_open(&source.path);
        let relative = source
            .path
            .strip_prefix(&item.root)
            .map_err(|_| invalid_path(&item.name, &source.path))?;
        let components = relative
            .components()
            .map(|component| match component {
                Component::Normal(name) => Ok(name),
                Component::CurDir
                | Component::ParentDir
                | Component::RootDir
                | Component::Prefix(_) => Err(()),
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|()| invalid_path(&item.name, &source.path))?;
        if components.is_empty() {
            return Err(invalid_path(&item.name, &source.path));
        }
        let mut directory = self
            .fd
            .try_clone()
            .map_err(|error| pin_io(&item.name, &source.path, error))?;
        let component_count = components.len();
        for (index, component) in components.into_iter().enumerate() {
            let final_component = index + 1 == component_count;
            let mut flags = OFlags::RDONLY
                .union(OFlags::NOFOLLOW)
                .union(OFlags::CLOEXEC);
            if final_component {
                flags = flags.union(OFlags::NONBLOCK);
            } else {
                flags = flags.union(OFlags::DIRECTORY);
            }
            let next: OwnedFd = openat(&directory, component, flags, Mode::empty())
                .map_err(|error| pin_errno(&item.name, &source.path, error))?;
            directory = next;
        }
        let stat = fstat(&directory).map_err(|error| pin_errno(&item.name, &source.path, error))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(Error::Pin {
                item: item.name.clone(),
                why: format!("{}: is not a regular file", source.path.display()),
            });
        }
        let file = File::from(directory);
        let metadata = file
            .metadata()
            .map_err(|error| pin_io(&item.name, &source.path, error))?;
        Ok((file, metadata))
    }
}

fn invalid_path(item: &str, path: &Path) -> Error {
    Error::Pin {
        item: item.to_owned(),
        why: format!("{}: invalid repository path", path.display()),
    }
}

fn pin_errno(item: &str, path: &Path, error: rustix::io::Errno) -> Error {
    pin_io(item, path, io::Error::from(error))
}

fn pin_io(item: &str, path: &Path, error: io::Error) -> Error {
    Error::Pin {
        item: item.to_owned(),
        why: format!("{}: {error}", path.display()),
    }
}

/// Whether any execute bit is set, and the file's own hash: from the index
/// when its size and modification time are what was recorded, else read in
/// chunks and recorded.
fn file_digest(index: &mut Index, item: &str, path: &Path) -> Result<(bool, Digest), Error> {
    pause_before_repository_open(path);
    let fail = |e: io::Error| Error::Pin {
        item: item.to_owned(),
        why: format!("{}: {e}", path.display()),
    };
    let meta = fs::metadata(path).map_err(fail)?;
    let exec = meta.mode() & 0o111 != 0;
    let key = path.to_string_lossy().into_owned();
    if let Some(mtime_ns) = mtime_ns(&meta)
        && let Some(entry) = index.entries.get(&key)
        && entry.size == meta.len()
        && entry.mtime_ns == mtime_ns
    {
        return Ok((exec, entry.hash));
    }
    let mut file = File::open(path).map_err(fail)?;
    let digest = digest_file(&mut file).map_err(fail)?;
    // The recorded size and time are the opened file's, so an entry never
    // pairs one version's stat with another's content.
    let opened = file.metadata().map_err(fail)?;
    if let Some(mtime_ns) = mtime_ns(&opened) {
        index.entries.insert(
            key,
            Entry {
                size: opened.len(),
                mtime_ns,
                hash: digest,
            },
        );
        index.dirty = true;
    }
    Ok((exec, digest))
}

// debt: a file changed within the same modification-time tick and byte length
// as when it was hashed is taken as unchanged; fixed when a miss is measured.
fn cached_digest(index: &Index, key: &str, metadata: &fs::Metadata) -> Option<Digest> {
    let mtime_ns = mtime_ns(metadata)?;
    let entry = index.entries.get(key)?;
    (entry.size == metadata.len() && entry.mtime_ns == mtime_ns).then_some(entry.hash)
}

/// Nanoseconds since the epoch; none before it, or past what a `u64` holds,
/// so such a time is never trusted.
fn mtime_ns(meta: &fs::Metadata) -> Option<u64> {
    let since = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since.as_nanos()).ok()
}

/// A file's SHA-256, read in chunks.
pub(crate) fn digest_file(file: &mut impl Read) -> io::Result<Digest> {
    let mut ctx = Context::new(&SHA256);
    let mut buf = vec![0_u8; CHUNK];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            ctx.update(chunk);
        }
    }
    <Digest>::try_from(ctx.finish().as_ref())
        .map_err(|_| io::Error::other("a digest of the wrong length"))
}

fn from_hex(text: &str) -> Option<Digest> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut out = [0_u8; 32];
    for (slot, pair) in out.iter_mut().zip(text.as_bytes().chunks(2)) {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
pub(crate) type PauseChannels = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

#[cfg(test)]
type PauseRegistry = std::sync::Mutex<Vec<ArmedPause>>;

#[cfg(test)]
struct ArmedPause {
    path: PathBuf,
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
impl ArmedPause {
    fn set(pauses: &'static PauseRegistry, path: &Path, pause: Option<PauseChannels>) {
        let mut pauses = pauses.lock().unwrap();
        pauses.retain(|armed| armed.path != path);
        if let Some((entered, release)) = pause {
            pauses.push(Self {
                path: path.to_owned(),
                entered,
                release,
            });
        }
    }

    fn fire(pauses: &'static PauseRegistry, path: &Path) {
        let pause = {
            let mut pauses = pauses.lock().unwrap();
            pauses
                .iter()
                .position(|armed| armed.path == path)
                .map(|at| pauses.remove(at))
        };
        if let Some(pause) = pause {
            pause.entered.send(()).unwrap_or(());
            pause.release.recv().unwrap_or(());
        }
    }
}

#[cfg(test)]
static REPOSITORY_OPEN_PAUSES: PauseRegistry = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
static REPOSITORY_HASH_PAUSES: PauseRegistry = std::sync::Mutex::new(Vec::new());

/// Pauses before opening one repository file; the path keeps tests isolated.
#[cfg(test)]
pub(crate) fn set_repository_open_pause(path: &Path, pause: Option<PauseChannels>) {
    ArmedPause::set(&REPOSITORY_OPEN_PAUSES, path, pause);
}

#[cfg(test)]
fn pause_before_repository_open(path: &Path) {
    ArmedPause::fire(&REPOSITORY_OPEN_PAUSES, path);
}

#[cfg(not(test))]
fn pause_before_repository_open(_path: &Path) {}

/// Pauses after hashing one open descriptor, before its bytes are consumed.
#[cfg(test)]
pub(crate) fn set_repository_hash_pause(path: &Path, pause: Option<PauseChannels>) {
    ArmedPause::set(&REPOSITORY_HASH_PAUSES, path, pause);
}

#[cfg(test)]
fn pause_after_repository_hash(path: &Path) {
    ArmedPause::fire(&REPOSITORY_HASH_PAUSES, path);
}

#[cfg(not(test))]
fn pause_after_repository_hash(_path: &Path) {}

#[cfg(test)]
pub(crate) fn run_while_repository_paused<T: Send>(
    path: &Path,
    arm_pause: fn(&Path, Option<PauseChannels>),
    operation: impl FnOnce() -> T + Send,
    swap: impl FnOnce(),
) -> T {
    std::thread::scope(|scope| {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        arm_pause(path, Some((entered_tx, release_rx)));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let _sent = done_tx.send(operation());
        });
        let wait = fakes::MUST_SUCCEED_WITHIN;
        fakes::Deadline::after(wait)
            .recv(&entered_rx)
            .unwrap_or_else(|_| panic!("waited {wait:?} for the repository file open"));
        swap();
        release_tx.send(()).unwrap();
        fakes::Deadline::after(wait)
            .recv(&done_rx)
            .unwrap_or_else(|_| panic!("waited {wait:?} for the repository operation"))
    })
}
