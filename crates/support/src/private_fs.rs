use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Creates `path` and any missing parents with mode `0700`, tightens the
/// target if it already exists, and refuses a target owned by another user.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(path)?;
    ensure_owned_by_me(path)?;
    normalize_private_dir(path)?;
    Ok(())
}

/// Clears group and other permission bits from `path` without widening it.
pub fn normalize_private_dir(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", path.display()),
        ));
    }
    let current = metadata.permissions().mode();
    let private = current & !0o077;
    if current == private {
        return Ok(false);
    }
    fs::set_permissions(path, fs::Permissions::from_mode(private))?;
    Ok(true)
}

/// Refuses a directory not owned by the running user.
pub fn ensure_owned_by_me(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", path.display()),
        ));
    }
    if metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not owned by the running user", path.display()),
        ));
    }
    Ok(())
}

/// Creates a new file at `path` with mode `0600`.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Atomically writes `bytes` to `path` with mode `0600`.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    crate::atomic::write_atomic(path, bytes, 0o600)
}

/// Atomically writes an executable file at `path` with mode `0700`.
pub fn write_private_exec(path: &Path, bytes: &[u8]) -> io::Result<()> {
    crate::atomic::write_atomic(path, bytes, 0o700)
}

/// Copies bytes from `from` to `to` with a private mode based on executability.
pub fn copy_private(from: &Path, to: &Path) -> io::Result<()> {
    let source = fs::metadata(from)?;
    let bytes = fs::read(from)?;
    if source.permissions().mode() & 0o111 != 0 {
        write_private_exec(to, &bytes)
    } else {
        write_private_file(to, &bytes)
    }
}

/// Tightens the existing Fiber-home directories and returns those changed.
pub fn normalize_startup_tree(home: &Path) -> io::Result<Vec<PathBuf>> {
    let directories = [
        home.to_path_buf(),
        home.join("run"),
        home.join("logs"),
        home.join("crashes"),
        home.join("hub/devices"),
    ];
    let mut changed = Vec::new();
    for directory in directories {
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() => {
                ensure_owned_by_me(&directory)?;
                if normalize_private_dir(&directory)? {
                    changed.push(directory);
                }
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is not a directory", directory.display()),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(changed)
}

#[cfg(test)]
#[path = "private_fs_tests.rs"]
mod tests;
