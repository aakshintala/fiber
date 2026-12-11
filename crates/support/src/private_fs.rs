//! Private filesystem operations for Fiber-home state.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

fn not_implemented() -> io::Error {
    io::Error::other("private filesystem operation is not implemented")
}

/// Creates `path` and any missing parents with mode `0700`.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let _ = path;
    Err(not_implemented())
}

/// Clears group and other permission bits from `path` without widening it.
pub fn normalize_private_dir(path: &Path) -> io::Result<bool> {
    let _ = path;
    Err(not_implemented())
}

/// Refuses a directory not owned by the running user.
pub fn ensure_owned_by_me(path: &Path) -> io::Result<()> {
    let _ = path;
    Err(not_implemented())
}

/// Creates a new file at `path` with mode `0600`.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    let _ = path;
    Err(not_implemented())
}

/// Atomically writes `bytes` to `path` with mode `0600`.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let _ = (path, bytes);
    Err(not_implemented())
}

/// Atomically writes an executable file at `path` with mode `0700`.
pub fn write_private_exec(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let _ = (path, bytes);
    Err(not_implemented())
}

/// Copies bytes from `from` to `to` with a private mode based on executability.
pub fn copy_private(from: &Path, to: &Path) -> io::Result<()> {
    let _ = (from, to);
    Err(not_implemented())
}

/// Tightens the existing Fiber-home directories and returns those changed.
pub fn normalize_startup_tree(home: &Path) -> io::Result<Vec<PathBuf>> {
    let _ = home;
    Err(not_implemented())
}

#[cfg(test)]
#[path = "private_fs_tests.rs"]
mod tests;
