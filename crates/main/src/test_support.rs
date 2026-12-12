//! Helpers shared by this crate's unit tests.

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]

use std::path::{Path, PathBuf};

pub(crate) use fakes::write_record;

pub(crate) fn set_source_mtime(dir: &Path, mtime: std::time::SystemTime) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            set_source_mtime(&entry.path(), mtime);
        } else {
            std::fs::File::options()
                .write(true)
                .open(entry.path())
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        }
    }
    std::fs::File::open(dir)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

/// Loads the configuration for `home` and `workspace` under `project`,
/// with `overrides` as `-c key=value` reads them. The one configuration
/// read in this crate's unit tests: every test reaches it through here, so
/// caller-prepared files (credentials, global, repository and project
/// configuration) are read as the caller left them, and `home` and
/// `workspace` may be one directory.
pub(crate) fn load(
    home: &Path,
    workspace: &Path,
    project: &str,
    overrides: impl IntoIterator<Item = impl AsRef<str>>,
) -> config::Config {
    config::Config::load(config::Sources {
        home: home.to_path_buf(),
        workspace: workspace.to_path_buf(),
        project: config::ProjectKey::new(project).unwrap(),
        overrides: overrides
            .into_iter()
            .map(|o| o.as_ref().to_owned())
            .collect(),
    })
    .unwrap()
}

/// An empty Fiber home and workspace in a temporary directory, removed on
/// drop: the shape most tests load their configuration from.
pub(crate) struct Rig {
    /// The temporary directory both paths live under.
    pub(crate) root: fakes::TempDir,
    /// The empty Fiber home, `root/home`.
    pub(crate) home: PathBuf,
    /// The empty workspace, `root/workspace`.
    pub(crate) workspace: PathBuf,
}

impl Rig {
    /// Creates `root/home` and `root/workspace` under `prefix`.
    pub(crate) fn new(prefix: &str) -> Self {
        let root = fakes::TempDir::new(prefix);
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        ::support::private_fs::create_private_dir(&home).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        Self {
            root,
            home,
            workspace,
        }
    }

    /// Writes the global `config.json` in the home.
    pub(crate) fn write_global(&self, value: &serde_json::Value) {
        std::fs::write(self.home.join("config.json"), value.to_string()).unwrap();
    }

    /// Loads the configuration for this rig's home and workspace under
    /// the `test` project. The caller may write files and call again, to
    /// reload.
    pub(crate) fn config(
        &self,
        overrides: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> config::Config {
        load(&self.home, &self.workspace, "test", overrides)
    }
}

/// Loads the configuration for a fresh empty rig under `prefix`, dropped
/// after the read, as the local copies this replaces did.
pub(crate) fn config(
    prefix: &str,
    overrides: impl IntoIterator<Item = impl AsRef<str>>,
) -> config::Config {
    Rig::new(prefix).config(overrides)
}

/// Installs the extension `home/dir` with `manifest` as its
/// `extension.json` and one `providers/<name>.json` per provider: the way
/// `fiber extension install <path>` leaves a data-only extension.
/// `providers/` is created only when `providers` is non-empty, so an
/// extension with no provider keeps its layout. When the manifest has no
/// `providers` key, the matching declaration is derived from the data's
/// provider names and their models' distinct `base_url`s.
pub(crate) fn install_extension(
    home: &Path,
    dir: &str,
    manifest: serde_json::Value,
    providers: &[(&str, serde_json::Value)],
) {
    let mut manifest = manifest;
    if manifest.get("providers").is_none() {
        let mut map = serde_json::Map::new();
        for (name, data) in providers {
            let mut urls = Vec::new();
            for model in data
                .get("models")
                .and_then(|m| m.as_array())
                .into_iter()
                .flatten()
            {
                if let Some(url) = model.get("base_url").and_then(|u| u.as_str())
                    && !urls.contains(&url)
                {
                    urls.push(url);
                }
            }
            map.insert(
                (*name).to_owned(),
                serde_json::Value::Array(urls.into_iter().map(serde_json::Value::from).collect()),
            );
        }
        manifest["providers"] = serde_json::Value::Object(map);
    }
    let dir = home.join(dir);
    if providers.is_empty() {
        std::fs::create_dir_all(&dir).unwrap();
    } else {
        std::fs::create_dir_all(dir.join("providers")).unwrap();
    }
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    write_record(&dir);
    for (name, data) in providers {
        std::fs::write(
            dir.join("providers").join(format!("{name}.json")),
            data.to_string(),
        )
        .unwrap();
    }
}

/// Merges `providers` into the installed `extension.json` at `dir`.
pub(crate) fn declare(dir: &Path, providers: serde_json::Value) {
    let file = dir.join("extension.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    manifest["providers"] = providers;
    std::fs::write(&file, manifest.to_string()).unwrap();
}
