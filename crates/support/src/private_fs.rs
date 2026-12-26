use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Creates `path` and any missing parents with mode `0700`, leaving
/// existing directory permissions unchanged.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(path)?;
    ensure_owned_by_me(path)?;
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
    let mut directories = vec![
        home.to_path_buf(),
        home.join("run"),
        home.join("logs"),
        home.join("crashes"),
        home.join("hub/devices"),
        home.join("detached"),
        home.join("extensions"),
    ];
    let projects = home.join("projects");
    match fs::read_dir(&projects) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    directories.push(entry.path().join("protected-paths"));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut changed = Vec::new();
    for directory in directories {
        match fs::symlink_metadata(&directory) {
            Ok(_) => {
                ensure_owned_by_me(&directory)?;
                if normalize_private_dir(&directory)? {
                    changed.push(directory);
                }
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
