//! A provider's discovered model list, cached at `cache/models/<name>.json`
//! in Fiber home (`docs/configuration.md`, "A provider's data", and
//! `docs/state.md`, "What each part holds"). The cache is always safe to delete, so a copy
//! that is missing or no longer reads as a model list is no copy at all.

use std::fs::{self, File};
use std::io::{BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::error::ConfigError;
use crate::extension::ModelData;
use crate::home::one_file_name;
use crate::write::write_atomic;

/// The cached model list of `provider`; `None` when there is none, or the
/// file does not hold a model list.
pub fn read_model_cache(
    home: &Path,
    provider: &str,
) -> Result<Option<Vec<ModelData>>, ConfigError> {
    let file = cache_file(home, provider)?;
    match fs::read(&file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::Io { file, source }),
    }
}

/// Replaces the cached model list of `provider` whole, by rename, so two
/// sessions writing at once leave one whole file.
pub fn write_model_cache(home: &Path, provider: &str, models: &Value) -> Result<(), ConfigError> {
    write_atomic(
        &cache_file(home, provider)?,
        models.to_string().as_bytes(),
        0o600,
    )
}

/// How old the cached model list of `provider` is, from its file's mtime;
/// `None` when no cached copy exists. A file newer than `now` is fresh:
/// its age is zero (`docs/model-routing.md`, "Model discovery").
pub fn model_cache_age(
    home: &Path,
    provider: &str,
    now: SystemTime,
) -> Result<Option<Duration>, ConfigError> {
    let file = cache_file(home, provider)?;
    let mtime = match fs::metadata(&file) {
        Ok(metadata) => metadata.modified().map_err(|source| ConfigError::Io {
            file: file.clone(),
            source,
        })?,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                file: file.clone(),
                source,
            });
        }
    };
    Ok(Some(now.duration_since(mtime).unwrap_or(Duration::ZERO)))
}

/// The providers with a cached model list: every `.json` stem in
/// `cache/models/`, sorted. A missing directory holds none. The lock
/// file a refresh holds while it runs, and anything else, is skipped:
/// only a finished write names a list.
pub fn cached_model_lists(home: &Path) -> Result<Vec<String>, ConfigError> {
    let dir = home.join("cache/models");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(ConfigError::Io { file: dir, source });
        }
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| ConfigError::Io {
            file: dir.clone(),
            source,
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // Only a finished write names a list: the lock file a refresh
        // holds, anything else, and a directory that happens to end in
        // `.json`, are skipped.
        let file = entry.file_type().map_err(|source| ConfigError::Io {
            file: dir.clone(),
            source,
        })?;
        if !file.is_file() {
            continue;
        }
        if let Some(stem) = name.strip_suffix(".json")
            && one_file_name(stem)
        {
            names.push(stem.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The lock file a refresh of `provider` holds while it runs, beside the
/// cached list it replaces. The cache stays safe to delete, lock file
/// included: a crash leaves the file, and the lock it held dies with the
/// process (`docs/model-routing.md`, "Model discovery").
pub fn model_cache_lock_file(home: &Path, provider: &str) -> Result<PathBuf, ConfigError> {
    cache_file(home, provider).map(|path| path.with_extension("lock"))
}

/// The file that holds the cached model list of `provider`.
pub fn model_cache_file(home: &Path, provider: &str) -> Result<PathBuf, ConfigError> {
    cache_file(home, provider)
}

/// The live models.dev catalog cache, separate from provider model lists.
pub fn models_dev_cache_file(home: &Path) -> Result<PathBuf, ConfigError> {
    Ok(home.join("cache/models.dev/api.json"))
}

/// The lock held while replacing the models.dev catalog cache.
pub fn models_dev_lock_file(home: &Path) -> Result<PathBuf, ConfigError> {
    Ok(home.join("cache/models.dev/api.lock"))
}

/// Age of the catalog cache, or `None` when it is missing.
pub fn models_dev_age(home: &Path, now: SystemTime) -> Result<Option<Duration>, ConfigError> {
    let file = models_dev_cache_file(home)?;
    let metadata = match fs::metadata(&file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(ConfigError::Io { file, source }),
    };
    let modified = metadata.modified().map_err(|source| ConfigError::Io {
        file: file.clone(),
        source,
    })?;
    Ok(Some(now.duration_since(modified).unwrap_or(Duration::ZERO)))
}

/// Read the catalog bytes; a missing or unreadable copy is no copy.
pub fn read_models_dev(home: &Path) -> Result<Option<Vec<u8>>, ConfigError> {
    let file = models_dev_cache_file(home)?;
    match fs::read(file) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(_) => Ok(None),
    }
}

/// Open the catalog for streaming reads; a non-file or unreadable copy is absent.
pub fn open_models_dev(home: &Path) -> Result<Option<BufReader<File>>, ConfigError> {
    let path = models_dev_cache_file(home)?;
    match File::open(&path) {
        Ok(file) if file.metadata().is_ok_and(|metadata| metadata.is_file()) => {
            Ok(Some(BufReader::new(file)))
        }
        _ => Ok(None),
    }
}

/// Atomically replace the raw catalog bytes.
pub fn write_models_dev(home: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    write_atomic(&models_dev_cache_file(home)?, bytes, 0o600)
}

fn cache_file(home: &Path, provider: &str) -> Result<PathBuf, ConfigError> {
    if !one_file_name(provider) {
        return Err(ConfigError::WrongType {
            source_name: "a provider's name".into(),
            key: provider.into(),
            expected: "one file name in cache/models/".into(),
        });
    }
    Ok(home.join("cache/models").join(format!("{provider}.json")))
}
