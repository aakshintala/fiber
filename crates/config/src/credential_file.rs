//! A stored OAuth credential (`docs/model-routing.md`, "Credentials"): the
//! file `credentials/<provider>/<label>` in Fiber home, mode 0600 in a 0700
//! directory. Writes and refresh re-reads hold the lock, so two sessions never
//! refresh one token twice. Ordinary reads take no lock: atomic replacement
//! exposes the old whole file or the new one (`docs/model-routing.md`, "Keys,
//! tokens and OAuth"; `docs/state.md`, "Concurrent access").

use std::fs::{File, TryLockError};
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
            home.join("locks")
                .join("credentials")
                .join(provider)
                .join(label)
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
    /// Checks both the credential and lock directories for symbolic links;
    /// the lock's parent is created mode 0700 when absent. Locks persist
    /// under `locks/`, outside `credentials/`, and are never unlinked.
    ///
    /// An older Fiber locked `credentials/<provider>/<label>.lock`. Where
    /// that file is already there it is held too, so a session still running
    /// that version is excluded; it is never created.
    pub fn try_lock(&self) -> Result<Option<CredentialLock>, ConfigError> {
        check_directories(&self.path)?;
        check_directories(&self.lock_path)?;
        // `locks/` itself, one level above what that checks for a
        // credential's lock.
        if let Some(locks) = self.lock_path.ancestors().nth(3) {
            plain(locks, true)?;
        }
        let Some(file) = held(&self.lock_path)? else {
            return Ok(None);
        };
        let mut beside = self.path.as_os_str().to_owned();
        beside.push(".lock");
        let older = if plain(Path::new(&beside), false)? {
            let Some(older) = held(&self.path)? else {
                return Ok(None);
            };
            Some(older)
        } else {
            None
        };
        Ok(Some(CredentialLock {
            _lock: file,
            _older: older,
            path: self.path.clone(),
        }))
    }
}

/// `file.lock`, opened and locked without waiting; `None` when another
/// holder has it.
fn held(file: &Path) -> Result<Option<File>, ConfigError> {
    let lock = open_lock(file, LOCK_MODE)?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(source)) => Err(ConfigError::Io {
            file: file.to_path_buf(),
            source,
        }),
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
    _older: Option<File>,
    path: PathBuf,
}

impl CredentialLock {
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
