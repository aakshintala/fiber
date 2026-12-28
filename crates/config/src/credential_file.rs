//! A stored OAuth credential (`docs/model-routing.md`, "Credentials"): the
//! file `credentials/<provider>/<label>` in Fiber home, mode 0600 in a 0700
//! directory. Writes and refresh re-reads hold the lock, so two sessions never
//! refresh one token twice. Ordinary reads take no lock: atomic replacement
//! exposes the old whole file or the new one (`docs/model-routing.md`, "Keys,
//! tokens and OAuth"; `docs/state.md`, "Concurrent access").

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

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
    /// Whether an older Fiber locked this file beside it, which a client's
    /// hub entry never is under `credentials/`.
    older_locks_beside: bool,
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
        Ok(Self {
            path,
            lock_path,
            older_locks_beside: provider != "hubs",
        })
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
    /// An older Fiber locked `credentials/<provider>/<label>.lock`, creating
    /// it when it first locked. That file is held too, so a session still
    /// running that version is excluded. It is created only for a stored
    /// credential: here when one is stored, otherwise by the first
    /// [`CredentialLock::write`]. A name with no credential gets none.
    pub fn try_lock(&self) -> Result<Option<CredentialLock>, ConfigError> {
        check_directories(&self.path)?;
        check_directories(&self.lock_path)?;
        // `locks/` itself, one level above what that checks for a
        // credential's lock.
        if let Some(locks) = self.lock_path.ancestors().nth(3) {
            plain(locks, true)?;
        }
        // A link, which the open would follow, is never the lock file.
        let mut lock_file = self.lock_path.as_os_str().to_owned();
        lock_file.push(".lock");
        plain(Path::new(&lock_file), false)?;
        let Some(file) = held(&self.lock_path)? else {
            return Ok(None);
        };
        let lock = CredentialLock {
            _lock: file,
            older: OnceLock::new(),
            path: self.path.clone(),
            older_locks_beside: self.older_locks_beside,
        };
        Ok(lock.hold_older(false)?.then_some(lock))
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
    /// The older Fiber's lock, once this holder needs it.
    older: OnceLock<File>,
    path: PathBuf,
    older_locks_beside: bool,
}

impl CredentialLock {
    /// Holds the lock an older Fiber takes, when it is there or a credential
    /// is stored or about to be. `false` when another holder has it.
    fn hold_older(&self, writing: bool) -> Result<bool, ConfigError> {
        if self.older.get().is_some() {
            return Ok(true);
        }
        let mut beside = self.path.as_os_str().to_owned();
        beside.push(".lock");
        let needed = plain(Path::new(&beside), false)?
            || (self.older_locks_beside
                && (writing || std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.is_file())));
        if !needed {
            return Ok(true);
        }
        let Some(file) = held(&self.path)? else {
            return Ok(false);
        };
        self.older.get_or_init(|| file);
        Ok(true)
    }

    /// [`Self::hold_older`], with another holder as an error.
    fn require_older(&self, writing: bool) -> Result<(), ConfigError> {
        if self.hold_older(writing)? {
            return Ok(());
        }
        Err(ConfigError::Io {
            file: self.path.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "another login or logout holds its lock",
            ),
        })
    }

    /// The stored object, or `None` when nothing is stored. A file that is a
    /// symbolic link is refused.
    pub fn read(&self) -> Result<Option<Value>, ConfigError> {
        check_directories(&self.path)?;
        if !plain(&self.path, false)? {
            return Ok(None);
        }
        // Stored since the lock was taken: exclude an older Fiber before
        // the value is used.
        self.require_older(false)?;
        read(&self.path)
    }

    /// Replaces the stored object: a temporary file created mode 0600 and
    /// renamed over the old one, so a reader sees the old file or the new,
    /// never half, and never a wider mode. A failure before the rename leaves
    /// the old file.
    pub fn write(&self, value: &Value) -> Result<(), ConfigError> {
        check_directories(&self.path)?;
        self.require_older(true)?;
        write_atomic(&self.path, value.to_string().as_bytes(), 0o600)
    }
}

#[cfg(test)]
#[path = "credential_file_tests.rs"]
mod tests;
