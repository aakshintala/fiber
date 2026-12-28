//! A stored OAuth credential (`docs/model-routing.md`, "Credentials"): the
//! file `credentials/<provider>/<label>` in Fiber home, mode 0600 in a 0700
//! directory. Writes and refresh re-reads hold the lock, so two sessions never
//! refresh one token twice. Ordinary reads take no lock: atomic replacement
//! exposes the old whole file or the new one (`docs/model-routing.md`, "Keys,
//! tokens and OAuth"; `docs/state.md`, "Concurrent access").

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::ConfigError;
use crate::home::{one_file_name, plain, read};
use crate::write::atomic::open_lock;
use crate::write::write_atomic;

/// The lock file's mode: it holds nothing, but it is created beside a secret.
const LOCK_MODE: u32 = 0o600;

/// One stored OAuth credential. Two handles on one path exclude each other,
/// in this process or another.
#[derive(Debug, Clone)]
pub struct CredentialFile {
    path: PathBuf,
    lock_path: PathBuf,
}

impl CredentialFile {
    /// `credentials/<provider>/<label>` in `home`. A name that is not one
    /// file name, a label ending in `.lock` or `.tmp` (the suffixes the lock
    /// and temporary files use, so `default.lock` would be `default`'s lock),
    /// and a `credentials/` or provider directory that is a
    /// symbolic link, which a tool call or a repository could plant to
    /// redirect secrets, are refused.
    pub fn new(home: &Path, provider: &str, label: &str) -> Result<Self, ConfigError> {
        let path = credential_path(home, provider, label)?;
        let lock_path = if provider == "hubs" {
            home.join("locks").join("hub-list").join(label)
        } else {
            path.clone()
        };
        Ok(Self { path, lock_path })
    }

    /// Reads a whole file without locking or creating directories. Symbolic
    /// links are refused; an absent file returns `None`.
    pub fn read_unlocked(&self) -> Result<Option<Value>, ConfigError> {
        check_directories(&self.path)?;
        if !plain(&self.path, false)? {
            return Ok(None);
        }
        read(&self.path)
    }

    /// Takes the lock or reports that another login or logout holds it.
    pub fn lock_for_logout(&self) -> Result<CredentialLock, ConfigError> {
        self.try_lock()?.ok_or_else(|| ConfigError::Io {
            file: self.path.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "another login or logout holds its lock",
            ),
        })
    }

    /// Takes the lock without waiting. `None` when another holder has it.
    /// Checks the lock file and both the credential and lock directories for
    /// symbolic links;
    /// the lock's parent is created mode 0700 when absent. Hub-list locks
    /// persist under `locks/hub-list/`, separate from device tokens.
    pub fn try_lock(&self) -> Result<Option<CredentialLock>, ConfigError> {
        check_directories(&self.path)?;
        check_directories(&self.lock_path)?;
        let lock_file = lock_name(&self.lock_path);
        loop {
            // A link, which the open would follow, is never the lock file.
            plain(&lock_file, false)?;
            let file = open_lock(&self.lock_path, LOCK_MODE)?;
            #[cfg(test)]
            if let Some(hook) = AFTER_OPEN.take() {
                hook();
            }
            match file.try_lock() {
                // A holder may have discarded the file between the open
                // and the lock: a lock on an unlinked file excludes nobody.
                Ok(()) if !names(&lock_file, &file)? => {}
                Ok(()) => {
                    return Ok(Some(CredentialLock {
                        _lock: file,
                        path: self.path.clone(),
                        lock_path: self.lock_path.clone(),
                    }));
                }
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(source)) => {
                    return Err(ConfigError::Io {
                        file: self.lock_path.clone(),
                        source,
                    });
                }
            }
        }
    }
}

/// What a test runs once, between opening the lock file and locking it.
#[cfg(test)]
type Hook = Box<dyn FnOnce()>;

#[cfg(test)]
thread_local! {
    static AFTER_OPEN: std::cell::Cell<Option<Hook>> = const { std::cell::Cell::new(None) };
}

/// The lock file beside `path`.
fn lock_name(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    name.into()
}

/// Whether `path` still names the open `file`.
fn names(path: &Path, file: &File) -> Result<bool, ConfigError> {
    let io = |source| ConfigError::Io {
        file: path.to_path_buf(),
        source,
    };
    let held = file.metadata().map_err(io)?;
    match std::fs::symlink_metadata(path) {
        Ok(now) => Ok((now.dev(), now.ino()) == (held.dev(), held.ino())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io(error)),
    }
}

/// `credentials/<provider>/<label>` in `home`, after the checks
/// [`CredentialFile::new`] documents.
pub(crate) fn credential_path(
    home: &Path,
    provider: &str,
    label: &str,
) -> Result<PathBuf, ConfigError> {
    for name in [provider, label] {
        if !one_file_name(name) {
            return Err(ConfigError::SecretName { name: name.into() });
        }
    }
    if is_lock_or_tmp(label) {
        return Err(ConfigError::SecretName { name: label.into() });
    }
    let path = home.join("credentials").join(provider).join(label);
    check_directories(&path)?;
    Ok(path)
}

/// Whether a file name is one the lock or a temporary file uses.
pub(crate) fn is_lock_or_tmp(name: &str) -> bool {
    name.ends_with(".lock") || name.ends_with(".tmp")
}

/// The provider's directory, then `credentials/`, each a real directory or
/// absent.
fn check_directories(file: &Path) -> Result<(), ConfigError> {
    for dir in file.ancestors().skip(1).take(2) {
        plain(dir, true)?;
    }
    Ok(())
}

/// The held lock on a stored credential; dropping it releases the lock.
#[derive(Debug)]
pub struct CredentialLock {
    _lock: File,
    path: PathBuf,
    lock_path: PathBuf,
}

impl CredentialLock {
    /// Removes the lock file, then releases the lock: for a label left with
    /// nothing stored. Nobody else holds it while this does, and a process
    /// that opened it before the removal locks a new one instead
    /// ([`CredentialFile::try_lock`]).
    pub fn discard(self) -> Result<(), ConfigError> {
        let file = lock_name(&self.lock_path);
        match std::fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(source) => Err(ConfigError::Io { file, source }),
        }
    }

    /// The stored object, or `None` when nothing is stored. A file that is a
    /// symbolic link is refused.
    pub fn read(&self) -> Result<Option<Value>, ConfigError> {
        check_directories(&self.path)?;
        if !plain(&self.path, false)? {
            return Ok(None);
        }
        read(&self.path)
    }

    /// Replaces the stored object: a temporary file created mode 0600 and
    /// renamed over the old one, so a reader sees the old file or the new,
    /// never half, and never a wider mode. A failure before the rename leaves
    /// the old file.
    pub fn write(&self, value: &Value) -> Result<(), ConfigError> {
        check_directories(&self.path)?;
        write_atomic(&self.path, value.to_string().as_bytes(), 0o600)
    }
}

#[cfg(test)]
#[path = "credential_file_tests.rs"]
mod tests;
