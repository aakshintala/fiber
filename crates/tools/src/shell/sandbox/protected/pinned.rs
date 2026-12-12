//! Descriptor-relative file operations for the protected-path snapshot and
//! restore (`docs/sandbox.md`, "Protected paths"). A protected entry's parent
//! is opened once; every name below it is then read, written, listed and
//! removed through that descriptor with no-follow opens, so a name a call
//! swaps for a link while the supervisor works is refused, never followed.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::FileExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, statat};
use rustix::io::Errno;

#[cfg(test)]
#[path = "pinned_tests.rs"]
mod tests;

/// The flags of every directory open: never follows a link, never leaks into
/// a child the supervisor spawns later.
const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// What a name in an open directory holds, without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NameKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symlink.
    Symlink,
    /// Anything else: a FIFO, a socket or a device.
    Other,
}

/// Makes the error a caller formats with `to_string()`.
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Opens the directory that holds `path`'s final component, and returns the
/// descriptor with that component's name. The parent is canonicalized once
/// (an entry's path can run through an alias such as a workspace symlink)
/// and then opened without following a link. With `create`, ancestors that
/// do not exist are made one component at a time below the deepest existing
/// ancestor, each opened without following a link. A parent that is missing
/// without `create` is `NotFound`; a path with no final component is
/// `InvalidInput`.
///
/// debt: an ancestor swapped for a link between the canonicalize and the open
/// is followed; everything below the parent is walked by descriptor. Pin the
/// ancestors as well (a no-follow walk from the root, with the aliases an
/// entry may carry resolved first) once confinement lets a call write an
/// ancestor of a protected entry.
pub(crate) fn open_parent(path: &Path, create: bool) -> io::Result<(OwnedFd, OsString)> {
    let name = path
        .file_name()
        .ok_or_else(|| invalid("the path has no final component"))?
        .to_os_string();
    let parent = path
        .parent()
        .ok_or_else(|| invalid("the path has no parent"))?;
    let mut existing = if parent.as_os_str().is_empty() {
        Path::new(".").to_path_buf()
    } else {
        parent.to_path_buf()
    };
    let mut missing: Vec<OsString> = Vec::new();
    let canonical = loop {
        match std::fs::canonicalize(&existing) {
            Ok(found) => break found,
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                let Some(last) = existing.file_name() else {
                    return Err(error);
                };
                missing.push(last.to_os_string());
                existing.pop();
                if existing.as_os_str().is_empty() {
                    existing.push(".");
                }
            }
            Err(error) => return Err(error),
        }
    };
    let mut dir = rustix::fs::open(&canonical, DIR_FLAGS, Mode::empty())?;
    for component in missing.iter().rev() {
        match rustix::fs::mkdirat(
            &dir,
            component,
            Mode::RWXU.union(Mode::RWXG).union(Mode::RWXO),
        ) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        let next = open_dir_at(dir.as_fd(), component, None)?;
        dir = next;
    }
    Ok((dir, name))
}

/// Opens the directory `name` in `dir`. A link or a non-directory is refused
/// (`ELOOP`, `ENOTDIR`), never followed. `repair` is the recorded mode on the
/// restore path: a directory the owner cannot open for reading (its mode was
/// cleared) gets that mode back and is opened again, so a restore does not
/// give up on a directory it can fix. Elsewhere, and without `/proc`, the
/// refusal is the error.
pub(crate) fn open_dir_at(
    dir: BorrowedFd<'_>,
    name: &OsStr,
    repair: Option<u32>,
) -> io::Result<OwnedFd> {
    let error = match rustix::fs::openat(dir, name, DIR_FLAGS, Mode::empty()) {
        Ok(fd) => return Ok(fd),
        Err(error) => error,
    };
    #[cfg(target_os = "linux")]
    if error == Errno::ACCESS
        && let Some(mode) = repair
        && let Ok(fd) = repair_dir(dir, name, mode)
    {
        return Ok(fd);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = repair;
    Err(error.into())
}

/// Gives the directory `name` its recorded mode through the inode a
/// no-follow `O_PATH` open names (`/proc/self/fd/<n>`), which never follows
/// the name again, then opens it for reading.
#[cfg(target_os = "linux")]
fn repair_dir(dir: BorrowedFd<'_>, name: &OsStr, mode: u32) -> io::Result<OwnedFd> {
    use std::os::fd::AsRawFd as _;

    let anchor = rustix::fs::openat(
        dir,
        name,
        OFlags::PATH
            .union(OFlags::DIRECTORY)
            .union(OFlags::NOFOLLOW)
            .union(OFlags::CLOEXEC),
        Mode::empty(),
    )?;
    let inode = format!("/proc/self/fd/{}", anchor.as_raw_fd());
    std::fs::set_permissions(inode, std::fs::Permissions::from_mode(mode & 0o7777))?;
    Ok(rustix::fs::openat(dir, name, DIR_FLAGS, Mode::empty())?)
}

/// Opens the regular file `name` in `dir` for reading, never following a
/// link and never blocking on a FIFO. Anything but a regular file is
/// `InvalidData`.
pub(crate) fn open_file_at(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<File> {
    let fd = rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY
            .union(OFlags::NOFOLLOW)
            .union(OFlags::NONBLOCK)
            .union(OFlags::CLOEXEC),
        Mode::empty(),
    )?;
    let file = File::from(fd);
    if !file.metadata()?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// What `name` holds in `dir`, without following a link. An absent name is
/// `NotFound`.
pub(crate) fn kind_at(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<NameKind> {
    let kind = FileType::from_raw_mode(statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode);
    Ok(if kind == FileType::RegularFile {
        NameKind::File
    } else if kind == FileType::Directory {
        NameKind::Dir
    } else if kind == FileType::Symlink {
        NameKind::Symlink
    } else {
        NameKind::Other
    })
}

/// The raw names in `dir`, without `.` and `..`, read from the start each
/// time. The listing reads a copy of the descriptor, never reopens `.`: a
/// directory its owner can read but not search still lists.
pub(crate) fn list(dir: BorrowedFd<'_>) -> io::Result<Vec<OsString>> {
    let mut reader = Dir::new(dir.try_clone_to_owned()?)?;
    reader.rewind();
    let mut names = Vec::new();
    for entry in reader {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(OsStr::from_bytes(name).to_os_string());
        }
    }
    Ok(names)
}

/// The target of the symlink `name`, as the raw bytes the link holds.
pub(crate) fn read_link_at(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<OsString> {
    let target = rustix::fs::readlinkat(dir, name, Vec::new())?;
    Ok(OsString::from_vec(target.into_bytes()))
}

/// Makes the directory `name` in `dir`, for its owner alone until a mode is
/// applied.
pub(crate) fn make_dir_at(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<()> {
    Ok(rustix::fs::mkdirat(dir, name, Mode::RWXU)?)
}

/// Makes the symlink `name` in `dir` pointing at `target`.
pub(crate) fn make_symlink_at(dir: BorrowedFd<'_>, name: &OsStr, target: &OsStr) -> io::Result<()> {
    Ok(rustix::fs::symlinkat(target, dir, name)?)
}

/// Removes whatever `name` holds in `dir`: a file or link is unlinked, a
/// directory is emptied through its own descriptor and removed. A link inside
/// a tree is unlinked, never entered. An absent name is already removed.
pub(crate) fn remove_at(dir: BorrowedFd<'_>, name: &OsStr) -> io::Result<()> {
    match kind_at(dir, name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(NameKind::Dir) => {
            let inner = open_dir_at(dir, name, None)?;
            for child in list(inner.as_fd())? {
                remove_at(inner.as_fd(), &child)?;
            }
            Ok(rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?)
        }
        Ok(NameKind::File | NameKind::Symlink | NameKind::Other) => {
            Ok(rustix::fs::unlinkat(dir, name, AtFlags::empty())?)
        }
    }
}

/// The counter that keeps one process's temporary names apart.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Replaces `name` in `dir` with a new regular file holding `bytes` and the
/// permission bits `mode & 0o7777` (the umask never applies). The file is
/// built under a temporary name and renamed over `name` in one `renameat`,
/// which replaces a file or a link without following it and leaves no moment
/// when `name` is absent. A directory holding `name` cannot be renamed over,
/// so it is cleared first. A name or directory planted after that makes the
/// replacement fail, never write through it, and leaves no temporary file
/// behind.
///
/// The supervisor keeps the descriptor of the file it built, so a process
/// that can write `dir` cannot put its own object at `name` or change the
/// bytes unseen: after the rename the name is checked to hold that inode and
/// the inode to hold `bytes` and the mode, and anything else is put right
/// through the descriptor. On Linux the file starts unnamed, so a swapped
/// temporary name is recovered by clearing `name` and linking a fresh unnamed
/// file to it, which nothing can swap; a platform without unnamed files fails
/// the replacement on a swap instead.
///
/// debt: without unnamed files (not Linux, `/proc` missing, or a filesystem
/// that cannot hold one) a swapped temporary name is installed and then
/// refused, not recovered. Upgrade when a protected-path restore is reported
/// failing on a filesystem without O_TMPFILE.
pub(crate) fn replace_file_at(
    dir: BorrowedFd<'_>,
    name: &OsStr,
    bytes: &[u8],
    mode: u32,
) -> io::Result<()> {
    let temp = OsString::from(format!(
        ".fiber-restore-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let (file, unnamed) = match open_unnamed(dir) {
        Some(file) => (file, true),
        None => (open_named(dir, &temp)?, false),
    };
    let placed = (|| {
        fill(&file, bytes, mode)?;
        if unnamed {
            link_unnamed(dir, &file, &temp)?;
        }
        if kind_at(dir, name).is_ok_and(|kind| kind == NameKind::Dir) {
            remove_at(dir, name)?;
        }
        gap::reach(Site::RestoreReplace, Path::new(name));
        rustix::fs::renameat(dir, &temp, dir, name)?;
        settle(dir, name, &file, bytes, mode, unnamed)
    })();
    if placed.is_err() {
        // The temporary name is ours: a failed replacement leaves none.
        rustix::fs::unlinkat(dir, &temp, AtFlags::empty()).unwrap_or_default();
    }
    placed
}

/// A file with no name, in the filesystem of `dir`. `None` where the platform
/// or the filesystem has none, or `/proc` (which links it) is not mounted.
#[cfg(target_os = "linux")]
fn open_unnamed(dir: BorrowedFd<'_>) -> Option<File> {
    std::fs::metadata("/proc/self/fd").ok()?;
    rustix::fs::openat(
        dir,
        ".",
        OFlags::TMPFILE.union(OFlags::RDWR).union(OFlags::CLOEXEC),
        Mode::RUSR.union(Mode::WUSR),
    )
    .ok()
    .map(File::from)
}

// Mutants run on Linux, where this stub is not compiled; the macOS test job
// runs it (`docs/testing/mutants.md`).
#[cfg(not(target_os = "linux"))]
#[cfg_attr(false, mutants::skip)]
fn open_unnamed(_dir: BorrowedFd<'_>) -> Option<File> {
    None
}

/// A new file under the temporary name `temp`, for its owner alone.
fn open_named(dir: BorrowedFd<'_>, temp: &OsStr) -> io::Result<File> {
    let fd = rustix::fs::openat(
        dir,
        temp,
        OFlags::RDWR
            .union(OFlags::CREATE)
            .union(OFlags::EXCL)
            .union(OFlags::NOFOLLOW)
            .union(OFlags::CLOEXEC),
        Mode::RUSR.union(Mode::WUSR),
    )?;
    Ok(File::from(fd))
}

/// Links the unnamed `file` into `dir` as `name`, which must not exist.
fn link_unnamed(dir: BorrowedFd<'_>, file: &File, name: &OsStr) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;

    let source = format!("/proc/self/fd/{}", file.as_raw_fd());
    Ok(rustix::fs::linkat(
        rustix::fs::CWD,
        source,
        dir,
        name,
        AtFlags::SYMLINK_FOLLOW,
    )?)
}

/// After the rename: makes `name` hold `file`, and `file` hold `bytes` and
/// `mode`, whatever a process that could write `dir` did meanwhile.
fn settle(
    dir: BorrowedFd<'_>,
    name: &OsStr,
    file: &File,
    bytes: &[u8],
    mode: u32,
    unnamed: bool,
) -> io::Result<()> {
    let built = rustix::fs::fstat(file)?;
    let ours = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|found| (built.st_dev, built.st_ino) == (found.st_dev, found.st_ino));
    if !ours {
        if !unnamed {
            return Err(io::Error::other(
                "the temporary file was swapped before it was put in place",
            ));
        }
        // A file is linkable once, so the file built here cannot be linked
        // again: build another and link it straight to the cleared name.
        remove_at(dir, name)?;
        let fresh = open_unnamed(dir).ok_or_else(|| io::Error::other("no unnamed file"))?;
        fill(&fresh, bytes, mode)?;
        return link_unnamed(dir, &fresh, name);
    }
    let mut held = vec![0; bytes.len()];
    let intact = file.metadata()?.len() == bytes.len() as u64
        && file.read_exact_at(&mut held, 0).is_ok()
        && held == bytes;
    if !intact {
        file.write_all_at(bytes, 0)?;
        file.set_len(bytes.len() as u64)?;
    }
    file.set_permissions(std::fs::Permissions::from_mode(mode & 0o7777))
}

/// Writes `bytes` to `file` and gives it its mode.
fn fill(file: &File, bytes: &[u8], mode: u32) -> io::Result<()> {
    file.write_all_at(bytes, 0)?;
    file.set_permissions(std::fs::Permissions::from_mode(mode & 0o7777))
}

/// Applies `mode & 0o7777` to the open file or directory.
pub(crate) fn set_mode(fd: BorrowedFd<'_>, mode: u32) -> io::Result<()> {
    File::from(fd.try_clone_to_owned()?)
        .set_permissions(std::fs::Permissions::from_mode(mode & 0o7777))
}

/// The permission bits of the open file or directory.
pub(crate) fn mode_of(fd: BorrowedFd<'_>) -> io::Result<u32> {
    let file = File::from(fd.try_clone_to_owned()?);
    Ok(file.metadata()?.permissions().mode() & 0o7777)
}

/// A place in the snapshot or restore where a test can pause the supervisor
/// to swap a path, as a call racing the supervisor would.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Site {
    /// A restore found a regular file and is about to read it to compare.
    RestoreCompare,
    /// A restore cleared a name and is about to write the recorded file.
    RestoreReplace,
    /// A restore of a directory is about to reapply its mode.
    RestoreMode,
    /// A restore compared a symlink's target and is about to replace it.
    RestoreSymlink,
    /// A snapshot is about to list a directory.
    SnapshotList,
    /// A snapshot is about to read a file.
    SnapshotRead,
}

/// The pause points. Production calls [`gap::reach`] where a race could
/// land; it compiles to nothing outside tests. A test arms a closure for one
/// [`Site`] and the closure runs once, on the calling thread, at that point.
/// Each race sits between two statements inside one function, so no seam
/// outside the function reaches it.
pub(crate) mod gap {
    use std::path::Path;

    use super::Site;

    /// A pause point in production code: nothing happens.
    #[cfg(not(test))]
    pub(crate) fn reach(_site: Site, _path: &Path) {}

    #[cfg(test)]
    type Hook = Box<dyn FnOnce(&Path)>;

    #[cfg(test)]
    thread_local! {
        static HOOKS: std::cell::RefCell<std::collections::HashMap<Site, Hook>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }

    /// Runs and clears this thread's hook for `site`, if one is armed.
    #[cfg(test)]
    pub(crate) fn reach(site: Site, path: &Path) {
        let hook = HOOKS.with(|hooks| hooks.borrow_mut().remove(&site));
        if let Some(hook) = hook {
            hook(path);
        }
    }

    /// Arms `hook` for `site` on this thread. It fires once; dropping the
    /// returned guard disarms it if it has not.
    #[cfg(test)]
    pub(crate) fn arm(site: Site, hook: impl FnOnce(&Path) + 'static) -> Armed {
        HOOKS.with(|hooks| hooks.borrow_mut().insert(site, Box::new(hook)));
        Armed(site)
    }

    /// Disarms its site on drop.
    #[cfg(test)]
    #[must_use = "the hook is disarmed when this is dropped"]
    pub(crate) struct Armed(Site);

    #[cfg(test)]
    impl Drop for Armed {
        fn drop(&mut self) {
            HOOKS.with(|hooks| hooks.borrow_mut().remove(&self.0));
        }
    }
}
