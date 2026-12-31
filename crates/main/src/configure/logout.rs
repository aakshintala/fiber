//! `/logout` through the delete path `fiber logout` takes
//! (`docs/invocation.md`, "Commands and flags"): the rows list every stored
//! provider label and declared secret. Deleting a selected label clears the
//! matching global selection. No key or secret reaches
//! stdout, stderr, `Debug` or a log.

use std::path::Path;

use config::{Config, Origin};
use contract::shapes::Failure;

use super::{from_config, from_failure};
use tui::{ConfigureError, LogoutRow};

/// Where a non-deletable label's key comes from, described without its
/// secret: the program alone for a command, since its arguments may hold
/// a key.
fn describe(origin: &Origin) -> String {
    match origin {
        Origin::Stored => String::new(),
        Origin::Env(var) => format!("environment variable {var}"),
        Origin::File(file) => format!("file {}", file.display()),
        Origin::Command(program) => format!("command {program}"),
    }
}

/// Reads an environment variable; tests answer for it.
type Env<'a> = &'a dyn Fn(&str) -> Option<std::ffi::OsString>;

/// One provider's rows: one per label it has, stored or configured, the
/// selected label first and the rest sorted. A label whose file vanished
/// between the listing and the check lists nothing.
fn provider_rows(
    config: &Config,
    providers: &extensions::Providers,
    name: &str,
    env: Env<'_>,
) -> Vec<LogoutRow> {
    let Some(data) = providers.get(name) else {
        return Vec::new();
    };
    let stored = data
        .credential_name
        .as_deref()
        .unwrap_or(&data.name)
        .to_owned();
    // The siblings `fiber logout` names in its removal message: the
    // providers reading the same stored directory.
    let siblings: Vec<String> = providers
        .names()
        .filter(|other| *other != name)
        .filter(|other| {
            providers.get(other).is_some_and(|sibling| {
                sibling.credential_name.as_deref().unwrap_or(&sibling.name) == stored
            })
        })
        .map(str::to_owned)
        .collect();
    let selected = config.credentials().credential_label(data);
    let mut labels = config.credentials().credential_origins(data);
    // The selected label first, the rest in label order: origins arrive
    // sorted, so the sort only moves the selected one.
    labels.sort_by(|left, right| {
        (left.0 != selected)
            .cmp(&(right.0 != selected))
            .then(left.0.cmp(&right.0))
    });
    labels
        .into_iter()
        // A variable that is unset or empty is no credential
        // (`docs/invocation.md`), so it lists nothing to log out of.
        .filter(|(_, origin)| {
            !matches!(origin, Ok(Origin::Env(var)) if env(var).is_none_or(|v| v.is_empty()))
        })
        .filter_map(|(label, origin)| match origin {
            Ok(Origin::Stored) => Some(LogoutRow::Provider {
                name: name.to_owned(),
                label: label.clone(),
                default: label == selected,
                deletable: true,
                origin: None,
                siblings: siblings.clone(),
            }),
            Ok(origin) => Some(LogoutRow::Provider {
                name: name.to_owned(),
                label: label.clone(),
                default: label == selected,
                deletable: false,
                origin: Some(describe(&origin)),
                siblings: siblings.clone(),
            }),
            Err(_) => None,
        })
        .collect()
}

/// One declared secret's row: deletable only while a secret is stored.
fn secret_row(home: &Path, name: &str) -> Result<LogoutRow, ConfigureError> {
    let stored = config::read_secret(home, name).map_err(from_config)?;
    Ok(LogoutRow::Secret {
        name: name.to_owned(),
        deletable: stored.is_some(),
    })
}

/// Every stored provider label and declared secret, providers in
/// `login_targets` order then secrets: one discovery, so the listing is
/// a single snapshot. The order mirrors `cli::login::targets`, which owns
/// the menu order: providers first, then the declared secrets no provider
/// owns. Browser and key providers list alike here.
/// The caller loads the configuration through the seam: `fiber login`
/// writes the selected label to the global layer, so the default mark
/// reads it there, with Fiber home standing in for the workspace.
pub(super) fn rows(home: &Path, config: &Config) -> Result<Vec<LogoutRow>, ConfigureError> {
    rows_in(home, config, &|var| std::env::var_os(var))
}

/// [`rows`] with the environment given.
fn rows_in(home: &Path, config: &Config, env: Env<'_>) -> Result<Vec<LogoutRow>, ConfigureError> {
    let providers = ::cli::providers_in(home).map_err(|e| from_failure(Failure::from(e)))?;
    let mut rows = Vec::new();
    for name in providers.names() {
        rows.extend(provider_rows(config, &providers, name, env));
    }
    for name in providers
        .secrets()
        .filter(|name| providers.get(name).is_none())
    {
        rows.push(secret_row(home, name)?);
    }
    Ok(rows)
}

/// Deletes the stored credential `name` holds under `label` (`None` for a
/// secret), clearing a matching global selection.
/// Answers the file under Fiber home, such as `credentials/acme/work`. A
/// label that vanished between the listing and the delete is the
/// no-stored-label message, as `fiber logout` says it.
pub(super) fn delete(
    home: &Path,
    name: &str,
    label: Option<String>,
    config: &Config,
) -> Result<(String, bool), ConfigureError> {
    match label {
        Some(label) => {
            let providers =
                ::cli::providers_in(home).map_err(|e| from_failure(Failure::from(e)))?;
            let Some(data) = providers.get(name) else {
                return Err(from_failure(Failure::from(
                    ::cli::CliError::ProviderNotInstalled {
                        name: name.to_owned(),
                        installed: providers.names().map(str::to_owned).collect(),
                    },
                )));
            };
            let stored = data
                .credential_name
                .as_deref()
                .unwrap_or(&data.name)
                .to_owned();
            let (deleted, cleared) = ::cli::logout_label(home, name, &stored, &label)
                .map_err(|e| from_failure(Failure::from(e)))?;
            if deleted {
                let selected_elsewhere = config
                    .get_segments(
                        &["providers".into(), name.into(), "credential".into()],
                        None,
                    )
                    .is_some_and(|(_, source)| {
                        matches!(source, config::Source::Project(_) | config::Source::Run)
                    });
                let note = cleared
                    && !selected_elsewhere
                    && !config::credential_labels(home, &stored)
                        .map_err(from_config)?
                        .is_empty();
                Ok((format!("credentials/{stored}/{label}"), note))
            } else {
                Err(from_failure(Failure::from(
                    ::cli::CliError::NoStoredLabel {
                        name: name.to_owned(),
                        label,
                    },
                )))
            }
        }
        None => {
            if config::delete_secret(home, name).map_err(from_config)? {
                Ok((format!("credentials/{name}"), false))
            } else {
                Err(from_failure(Failure::from(
                    ::cli::CliError::NoStoredCredential {
                        name: name.to_owned(),
                    },
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! `/logout` through the seam: the rows it lists and the credentials
    //! it deletes (`docs/invocation.md`, "Commands and flags").

    use std::fs;
    use std::path::PathBuf;

    use serde_json::{Value, json};
    use tui::Configure;

    use super::super::Seam;
    use crate::test_support::install_extension;

    struct Setup {
        root: fakes::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            let root = fakes::TempDir::new("fiber-configure-logout");
            ::support::private_fs::create_private_dir(&root.path().join("home")).unwrap();
            Self { root }
        }

        fn home(&self) -> PathBuf {
            self.root.path().join("home")
        }

        /// Installs a provider `name`; `credential_name` is the stored
        /// credential it reads.
        fn install(&self, name: &str, credential_name: Option<&str>) {
            let mut data = json!({
                "name": name,
                "models": [{"id": "m", "protocol": "openai-responses",
                    "base_url": "http://x/v1", "context_window": 1000}],
            });
            if let Some(stored) = credential_name {
                data["credential_name"] = json!(stored);
            }
            install_extension(
                &self.home(),
                &format!("extensions/{name}"),
                json!({"name": name, "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
                &[(name, data)],
            );
        }

        /// Installs the extension `extension` with no provider, declaring
        /// `secrets`.
        fn declare(&self, extension: &str, secrets: &[&str]) {
            install_extension(
                &self.home(),
                &format!("extensions/{extension}"),
                json!({"name": extension, "version": "v0.0.0", "fiber": "0.0.0", "api": 1,
                    "secrets": secrets}),
                &[],
            );
        }

        fn write_config(&self, value: &Value) {
            fs::write(self.home().join("config.json"), value.to_string()).unwrap();
        }

        fn global(&self) -> Value {
            serde_json::from_str(&fs::read_to_string(self.home().join("config.json")).unwrap())
                .unwrap()
        }

        fn seam(&self) -> Seam {
            Seam::new(self.home())
        }
    }

    /// Stores `key` for `name` under `label` through the seam, as
    /// `fiber login` would, naming the first label the default.
    fn store(seam: &Seam, name: &str, label: &str, key: &str) {
        seam.store_key(name, Some(label), contract::Secret::new(key.to_owned()))
            .unwrap();
    }

    #[test]
    fn stored_labels_list_with_the_selected_label_marked_first() {
        let setup = Setup::new();
        setup.install("acme", None);
        setup.declare("acme-secrets", &["acme.api_key"]);
        let seam = setup.seam();
        store(&seam, "acme", "work", "sk-work");
        store(&seam, "acme", "home", "sk-home");
        config::store_secret(
            &setup.home(),
            "acme.api_key",
            &contract::Secret::new("sk-secret".to_owned()),
        )
        .unwrap();
        let rows = seam.logout_rows().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| match row {
                    tui::LogoutRow::Provider {
                        name,
                        label,
                        default,
                        deletable,
                        origin,
                        siblings,
                    } => (
                        name.as_str(),
                        Some(label.as_str()),
                        *default,
                        *deletable,
                        origin.clone(),
                        siblings.clone(),
                    ),
                    tui::LogoutRow::Secret { name, deletable } =>
                        (name.as_str(), None, false, *deletable, None, Vec::new(),),
                })
                .collect::<Vec<_>>(),
            [
                ("acme", Some("work"), true, true, None, vec![]),
                ("acme", Some("home"), false, true, None, vec![]),
                ("acme.api_key", None, false, true, None, vec![]),
            ]
        );
    }

    #[test]
    fn deleting_selected_label_with_another_stored_explains_selection() {
        let setup = Setup::new();
        setup.install("acme", None);
        let seam = setup.seam();
        store(&seam, "acme", "work", "a");
        store(&seam, "acme", "home", "b");
        let (path, note) = seam
            .delete_stored_with_selection(&setup.home(), "acme", Some("work".to_owned()))
            .unwrap();
        assert_eq!(path, "credentials/acme/work");
        assert!(note);
        assert_eq!(setup.global(), json!({}));
    }

    #[test]
    fn deleting_global_selection_keeps_project_selection_without_a_note() {
        let setup = Setup::new();
        setup.install("acme", None);
        let seam = setup.seam();
        store(&seam, "acme", "work", "a");
        store(&seam, "acme", "home", "b");
        let workspace = setup.root.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let project = seam.project_key(&workspace).unwrap();
        let file = config::project_config_file(&setup.home(), &project);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let project_config = json!({"providers": {"acme": {"credential": "home"}}});
        fs::write(&file, project_config.to_string()).unwrap();
        let (path, note) = seam
            .delete_stored_with_selection(&workspace, "acme", Some("work".to_owned()))
            .unwrap();
        assert_eq!(path, "credentials/acme/work");
        assert!(!note);
        assert_eq!(setup.global(), json!({}));
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap(),
            project_config
        );
    }

    #[test]
    fn delete_removes_the_file_and_selected_pointer() {
        let setup = Setup::new();
        setup.install("acme", None);
        let seam = setup.seam();
        store(&seam, "acme", "default", "sk-a");
        let removed = seam
            .delete_stored("acme", Some("default".to_owned()))
            .unwrap();
        assert_eq!(removed, "credentials/acme/default");
        assert!(
            !setup.home().join("credentials/acme/default").exists(),
            "the file is gone"
        );
        assert_eq!(setup.global(), json!({}));
        assert!(seam.logout_rows().unwrap().is_empty());
    }

    #[test]
    fn secret_delete_removes_the_file() {
        let setup = Setup::new();
        setup.declare("acme-secrets", &["acme.api_key"]);
        config::store_secret(
            &setup.home(),
            "acme.api_key",
            &contract::Secret::new("sk-secret".to_owned()),
        )
        .unwrap();
        let seam = setup.seam();
        let removed = seam.delete_stored("acme.api_key", None).unwrap();
        assert_eq!(removed, "credentials/acme.api_key");
        assert!(
            !setup.home().join("credentials/acme.api_key").exists(),
            "the file is gone"
        );
        // With nothing stored the secret lists a dim row, deleted by
        // nothing.
        assert_eq!(
            seam.logout_rows().unwrap(),
            [tui::LogoutRow::Secret {
                name: "acme.api_key".to_owned(),
                deletable: false,
            }]
        );
    }

    #[test]
    fn a_name_that_is_both_provider_and_secret_lists_no_secret_row() {
        let setup = Setup::new();
        setup.install("acme", None);
        setup.declare("acme-secrets", &["acme"]);
        let seam = setup.seam();
        store(&seam, "acme", "default", "sk-a");
        // The name always logs in to the provider: one provider row,
        // no secret row for the declared name.
        let rows = seam.logout_rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(matches!(rows[0], tui::LogoutRow::Provider { .. }));
        assert_eq!(rows[0].name(), "acme");
    }

    #[test]
    fn configured_sources_list_dim_rows_with_their_origin() {
        for (source, origin) in [
            (json!({"env": "ACME_KEY"}), "environment variable ACME_KEY"),
            (json!({"file": "/etc/acme.key"}), "file /etc/acme.key"),
            (
                json!({"command": ["pass", "show", "sk-live-secret-arg"]}),
                "command pass",
            ),
        ] {
            let setup = Setup::new();
            setup.install("acme", None);
            setup.write_config(&json!({"providers": {"acme": {
                "credential": "work",
                "credentials": {"work": source},
            }}}));
            let seam = setup.seam();
            let config = seam.load(&setup.home()).unwrap();
            let rows = super::rows_in(&setup.home(), &config, &|var| {
                (var == "ACME_KEY").then(|| "sk".into())
            })
            .unwrap();
            assert_eq!(
                rows.iter()
                    .map(|row| match row {
                        tui::LogoutRow::Provider { origin, .. } =>
                            (row.name(), row.label(), row.deletable(), origin.as_deref(),),
                        tui::LogoutRow::Secret { .. } =>
                            (row.name(), row.label(), row.deletable(), None),
                    })
                    .collect::<Vec<_>>(),
                [("acme", Some("work"), false, Some(origin))],
                "{source:?}"
            );
            // The selected label is marked, though nothing can delete it.
            assert!(
                matches!(rows[..], [tui::LogoutRow::Provider { default: true, .. }]),
                "{rows:?}"
            );
            // A command's arguments may hold a key: only its program shows.
            assert!(
                rows.iter().all(|row| match row {
                    tui::LogoutRow::Provider { origin, .. } => origin
                        .as_deref()
                        .is_none_or(|text| !text.contains("sk-live-secret-arg")),
                    tui::LogoutRow::Secret { .. } => true,
                }),
                "{rows:?}"
            );
        }
    }

    #[test]
    fn an_unset_or_empty_environment_variable_lists_no_row() {
        let setup = Setup::new();
        setup.install("acme", None);
        setup.write_config(&json!({"providers": {"acme": {"credentials": {
            "work": {"env": "ACME_KEY"},
        }}}}));
        let seam = setup.seam();
        let config = seam.load(&setup.home()).unwrap();
        for value in [None, Some("")] {
            let rows = super::rows_in(&setup.home(), &config, &|_| value.map(Into::into)).unwrap();
            assert!(rows.is_empty(), "{value:?}: {rows:?}");
        }
    }

    #[test]
    fn a_delete_while_the_lock_is_held_is_the_holds_its_lock_error() {
        let setup = Setup::new();
        setup.install("acme", None);
        let seam = setup.seam();
        store(&seam, "acme", "default", "sk-a");
        let file = config::CredentialFile::new(&setup.home(), "acme", "default").unwrap();
        let _held = file.try_lock().unwrap().expect("the lock is free");
        let error = seam
            .delete_stored("acme", Some("default".to_owned()))
            .err()
            .unwrap();
        assert_eq!(error.code, contract::ErrorCode::IoFailed);
        assert!(
            error
                .message
                .contains("another login or logout holds its lock"),
            "{}",
            error.message
        );
        // The failed delete removed nothing.
        assert!(
            setup.home().join("credentials/acme/default").exists(),
            "the file stays"
        );
    }

    #[test]
    fn deleted_between_list_and_delete_is_the_no_stored_label_error() {
        let setup = Setup::new();
        setup.install("acme", None);
        let seam = setup.seam();
        store(&seam, "acme", "default", "sk-a");
        assert_eq!(seam.logout_rows().unwrap().len(), 1);
        fs::remove_file(setup.home().join("credentials/acme/default")).unwrap();
        let error = seam
            .delete_stored("acme", Some("default".to_owned()))
            .err()
            .unwrap();
        assert_eq!(error.code, contract::ErrorCode::CredentialMissing);
        assert_eq!(error.message, "no stored credential default for acme");
    }

    #[test]
    fn deleting_an_unknown_provider_names_the_installed_ones() {
        let setup = Setup::new();
        setup.install("acme", None);
        let error = setup
            .seam()
            .delete_stored("nope", Some("default".to_owned()))
            .err()
            .unwrap();
        assert_eq!(error.code, contract::ErrorCode::Usage);
        assert!(error.message.contains("nope"), "{}", error.message);
        assert!(error.message.contains("acme"), "{}", error.message);
    }

    #[test]
    fn a_link_at_the_stored_path_lists_no_row_for_the_label() {
        let setup = Setup::new();
        setup.install("acme", None);
        setup.write_config(&json!({"providers": {"acme": {"credentials": {
            "work": {"env": "ACME_KEY"},
        }}}}));
        // A link the listing refuses: neither a stored row to delete
        // nor a read the delete could take.
        let dir = setup.home().join("credentials/acme");
        fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink("/etc/acme.key", dir.join("work")).unwrap();
        assert!(setup.seam().logout_rows().unwrap().is_empty());
    }

    #[test]
    fn siblings_sharing_the_stored_name_are_listed_on_the_row() {
        let setup = Setup::new();
        setup.install("acme", None);
        setup.install("beta", Some("acme"));
        let seam = setup.seam();
        store(&seam, "acme", "default", "sk-a");
        let rows = seam.logout_rows().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| (row.name(), row.siblings().to_owned()))
                .collect::<Vec<_>>(),
            [
                ("acme", vec!["beta".to_owned()]),
                ("beta", vec!["acme".to_owned()]),
            ]
        );
    }

    #[test]
    fn deleting_a_stored_label_covered_by_a_source_leaves_the_dim_row() {
        let setup = Setup::new();
        setup.install("acme", None);
        let key_file = setup.home().join("acme.key");
        fs::write(&key_file, "sk-file").unwrap();
        setup.write_config(&json!({"providers": {"acme": {"credentials": {
            "work": {"file": key_file.to_str().unwrap()},
        }}}}));
        let seam = setup.seam();
        config::store_credential(
            &setup.home(),
            "acme",
            "work",
            &contract::Secret::new("sk-stored".to_owned()),
        )
        .unwrap();
        let before = seam.logout_rows().unwrap();
        assert!(
            before
                .iter()
                .any(|row| row.label() == Some("work") && row.deletable()),
            "{before:?}"
        );
        assert_eq!(
            seam.delete_stored("acme", Some("work".to_owned())).unwrap(),
            "credentials/acme/work"
        );
        // The stored row is gone; the configured source's dim row
        // remains, and later sessions read the source.
        let after = seam.logout_rows().unwrap();
        assert_eq!(after.len(), 1);
        assert!(!after[0].deletable());
        assert_eq!(
            match &after[0] {
                tui::LogoutRow::Provider { origin, .. } => origin.as_deref(),
                tui::LogoutRow::Secret { .. } => None,
            },
            Some(format!("file {}", key_file.display()).as_str())
        );
        let config = setup.seam().load(&setup.home()).unwrap();
        let providers = ::cli::providers_in(&setup.home()).unwrap();
        let data = providers.get("acme").unwrap();
        let read = config
            .credentials()
            .credential_with(data, "work", &|_, _| {
                unreachable!("a file source runs no command")
            })
            .unwrap();
        assert_eq!(read.secret.expose(), "sk-file");
    }
}
