//! The installed models' lists, read the way `fiber models` reads them
//! (`docs/model-routing.md`, "Model discovery"). A [`ModelLists::Cached`]
//! read serves the cached lists and starts no extension;
//! [`ModelLists::Refresh`] loads the Lua providers, refreshes with or
//! without the age check, joins every refresh, and drops the extensions
//! before returning, so no VM stays resident.

use std::path::Path;
use std::sync::Arc;

use config::Config;
use contract::ErrorCode;
use extensions::{Providers, SessionExtensions, Unconfigured};

use contract::events::Notice;

use crate::CliError;

/// How the installed models' lists are read: [`model_lists`] on a thread
/// off the loop, with Fiber home and the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelLists {
    /// Serve the cached lists; start no extension.
    Cached,
    /// Load the Lua providers and refresh their lists, with the age check
    /// when `check_age` is set.
    Refresh {
        /// Whether lists fresher than `model_lists.refresh_after` are kept.
        check_age: bool,
    },
}

/// Why the installed models' lists could not be read: each case maps to
/// its stable code with no wildcard arm.
#[derive(Debug, thiserror::Error)]
pub enum ModelListsError {
    /// Loading the providers or the configuration failed: the error as
    /// the caller built it.
    #[error(transparent)]
    Load(CliError),
    /// A cached list could not be read.
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    /// Filling the providers' placeholders failed.
    #[error(transparent)]
    Placeholders(#[from] extensions::Error),
}

impl ModelListsError {
    /// The stable code a caller switches on.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Load(error) => error.code(),
            Self::Config(error) => error.code(),
            Self::Placeholders(error) => error.code(),
        }
    }
}

/// The installed providers, the configuration for `home` and `workspace`,
/// and the [`Notice`]s loading the providers gave, with every installed
/// model's list read at `read`: the cached lists at once, refreshed with
/// or without the age check for [`ModelLists::Refresh`]. `load` starts the
/// Lua providers; a [`ModelLists::Cached`] read never calls it. `Err`
/// names why nothing could be read; a failed refresh is a notice, and the
/// cached list stays.
pub fn model_lists(
    home: &Path,
    workspace: &Path,
    read: ModelLists,
    load: &dyn Fn(&Config) -> SessionExtensions,
    run: config::Runner<'_>,
    clock: &dyn contract::clock::Clock,
) -> Result<(Providers, Config, Vec<Notice>), ModelListsError> {
    let fetch = default_models_dev_fetch();
    model_lists_with_fetch(home, workspace, read, load, run, clock, &fetch)
}

fn model_lists_with_fetch(
    home: &Path,
    workspace: &Path,
    read: ModelLists,
    load: &dyn Fn(&Config) -> SessionExtensions,
    run: config::Runner<'_>,
    clock: &dyn contract::clock::Clock,
    fetch: &extensions::models_dev::Fetch,
) -> Result<(Providers, Config, Vec<Notice>), ModelListsError> {
    let (mut providers, config, mut notices, fill_notices, _) = lists_with_composition(
        home,
        workspace,
        read,
        load,
        run,
        clock,
        fetch,
        extensions::models_dev::PlaceholderFill::Individual,
    )?;
    notices.extend(fill_notices);
    providers.forget_lua();
    Ok((providers, config, notices))
}

fn default_models_dev_fetch() -> extensions::models_dev::Fetch {
    #[cfg(not(test))]
    {
        extensions::models_dev::live_fetch()
    }
    #[cfg(test)]
    {
        std::sync::Arc::new(|_, _| Err("network disabled in tests".to_owned()))
    }
}

/// [`model_lists`] with the [`Notice`]s of each model the placeholder fill
/// leaves out (`model_unconfigured`) apart, as the fourth value in the
/// fill's order: the third holds every other notice.
pub(crate) fn model_lists_apart(
    home: &Path,
    workspace: &Path,
    read: ModelLists,
    load: &dyn Fn(&Config) -> SessionExtensions,
    run: config::Runner<'_>,
    clock: &dyn contract::clock::Clock,
) -> Result<(Providers, Config, Vec<Notice>, Vec<Notice>), ModelListsError> {
    let (mut providers, config, notices, fill_notices, _) = lists_with_composition(
        home,
        workspace,
        read,
        load,
        run,
        clock,
        &default_models_dev_fetch(),
        extensions::models_dev::PlaceholderFill::Individual,
    )?;
    providers.forget_lua();
    Ok((providers, config, notices, fill_notices))
}

/// [`model_lists`] with the placeholder fill's two outcomes apart: the
/// fourth value holds the per-model notices for a value that is not a
/// host, and the fifth one group per provider and unset setting for a
/// placeholder with no value, in provider then setting order. The third
/// holds every other notice; a provider with no value is absent from both
/// notice lists.
#[allow(
    clippy::type_complexity,
    reason = "the grouped read: five values the terminal maps to its catalogue in one step"
)]
pub fn model_lists_grouped(
    home: &Path,
    workspace: &Path,
    read: ModelLists,
    load: &dyn Fn(&Config) -> SessionExtensions,
    run: config::Runner<'_>,
    clock: &dyn contract::clock::Clock,
) -> Result<
    (
        Providers,
        Config,
        Vec<Notice>,
        Vec<Notice>,
        Vec<Unconfigured>,
    ),
    ModelListsError,
> {
    let (mut providers, config, notices, not_host, groups) = lists_with_composition(
        home,
        workspace,
        read,
        load,
        run,
        clock,
        &default_models_dev_fetch(),
        extensions::models_dev::PlaceholderFill::Grouped,
    )?;
    providers.forget_lua();
    Ok((providers, config, notices, not_host, groups))
}

type ComposedLists = (
    Providers,
    Config,
    Vec<Notice>,
    Vec<Notice>,
    Vec<Unconfigured>,
);

/// The installed providers and their model list composed in one shared
/// order. `load` starts the Lua providers; a [`ModelLists::Cached`] read
/// never calls it. Only switched-on providers return: credential filtering
/// runs between catalog application and placeholder fill, so no per-model
/// group leaks through for providers without credentials.
#[allow(
    clippy::too_many_arguments,
    reason = "one shared read path: home, workspace, refresh, loader, runner, clock, fetch and fill policy"
)]
fn lists_with_composition(
    home: &Path,
    workspace: &Path,
    read: ModelLists,
    load: &dyn Fn(&Config) -> SessionExtensions,
    run: config::Runner<'_>,
    clock: &dyn contract::clock::Clock,
    fetch: &extensions::models_dev::Fetch,
    fill: extensions::models_dev::PlaceholderFill,
) -> Result<ComposedLists, ModelListsError> {
    let (mut providers, config, mut notices) =
        crate::models::providers_and_config(home, workspace).map_err(ModelListsError::Load)?;
    // Each placeholder value from the hub's captured environment, so the
    // list agrees with the session the hub would start; no hub answers
    // and the process environment serves, as before.
    let lookup = crate::hub_env::placeholder_lookup(home, &providers, clock);
    let refreshed = match read {
        ModelLists::Cached => {
            cached_lists(home, &mut providers, &mut notices)?;
            Vec::new()
        }
        ModelLists::Refresh { check_age } => {
            let max_age = check_age.then(|| config::refresh_after(&config));
            refreshed(
                &config,
                load,
                &mut providers,
                &mut notices,
                max_age,
                run,
                &lookup,
            )
        }
    };
    if let ModelLists::Refresh { check_age } = read {
        let max_age = check_age.then(|| config::refresh_after(&config));
        if check_age {
            extensions::models_dev::refresh_if_due(
                home,
                config::models_dev_enabled(&config),
                max_age,
                clock.wall(),
                fetch,
            );
        } else {
            extensions::models_dev::refresh_forced(
                home,
                config::models_dev_enabled(&config),
                clock.wall(),
                fetch,
            );
        }
    }
    let composition = extensions::models_dev::compose(
        providers,
        extensions::models_dev::ComposeInputs {
            home,
            config: &config,
            max_age: Some(config::refresh_after(&config)),
            now: clock.wall(),
            lookup: &lookup,
            fill,
        },
        refreshed,
        |providers, catalog| {
            let notices = catalog.retain_listed(providers);
            providers.retain_credentialed(&config);
            notices
        },
    )?;
    notices.extend(composition.refresh_notices);
    notices.extend(composition.applied.notices);
    notices.extend(composition.before_fill_notices);
    let providers = composition.providers;
    let fill_notices = composition.placeholder_notices;
    let unconfigured = composition.unconfigured;
    Ok((providers, config, notices, fill_notices, unconfigured))
}

/// Adds every cached-only provider's list: each cached name no provider
/// holds, except `scripted`, which no installed package may register.
/// A name whose file no longer reads as a list is no copy at all; one
/// that cannot be read fails the read. A name no installed extension
/// declares is not listed.
fn cached_lists(
    home: &Path,
    providers: &mut Providers,
    notices: &mut Vec<Notice>,
) -> Result<(), ModelListsError> {
    for name in config::cached_model_lists(home)? {
        if name == "scripted" || providers.get(&name).is_some() {
            continue;
        }
        let models = config::read_model_cache(home, &name)?.unwrap_or_default();
        if let Some(admitted) = providers.add_cached(&name, models) {
            notices.extend(admitted);
        }
    }
    Ok(())
}

/// Loads the Lua providers and joins every due refresh before composition.
/// A successful joined list is returned for the shared compositor to admit
/// and fill; a failed refresh keeps the previous list and gives one notice.
fn refreshed(
    config: &Config,
    load: &dyn Fn(&Config) -> SessionExtensions,
    providers: &mut Providers,
    notices: &mut Vec<Notice>,
    max_age: Option<std::time::Duration>,
    run: config::Runner<'_>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Vec<extensions::models_dev::RefreshedModels> {
    let previous: std::collections::BTreeMap<String, Vec<config::ModelData>> = providers
        .names()
        .map(|name| {
            (
                name.to_owned(),
                providers
                    .get(name)
                    .map(|data| data.models.clone())
                    .unwrap_or_default(),
            )
        })
        .collect();
    let loaded = load(config);
    notices.extend(providers.add_session(&loaded, config, run, lookup));
    // A `StartedRefresh` names the provider; the notice names the
    // extension that registered it (`docs/model-routing.md`, "Model
    // discovery": an `extension_failed` notice names the extension).
    let extension_of: std::collections::BTreeMap<&str, &str> = loaded
        .lua_providers()
        .iter()
        .map(|(extension, provider)| (provider.name(), extension.as_str()))
        .collect();
    let wanted: Vec<Arc<extensions::LuaProvider>> = loaded
        .lua_providers()
        .iter()
        .map(|(_, provider)| Arc::clone(provider))
        .collect();
    let mut updates = Vec::new();
    for (name, handle) in
        extensions::refresh_lists(&wanted, providers, config, max_age, run, lookup)
    {
        let extension = extension_of
            .get(name.as_str())
            .copied()
            .unwrap_or(name.as_str())
            .to_owned();
        match handle.join() {
            Ok(Ok(models)) => updates.push(extensions::models_dev::RefreshedModels {
                provider: name.clone(),
                models,
                previous: previous.get(&name).cloned().unwrap_or_default(),
            }),
            Ok(Err(error)) => {
                notices.push(Notice {
                    code: ErrorCode::ExtensionFailed,
                    extension: Some(extension.clone()),
                    message: format!("Could not refresh {name}'s model list: {error}"),
                });
            }
            Err(_) => {
                notices.push(Notice {
                    code: ErrorCode::ExtensionFailed,
                    extension: Some(extension.clone()),
                    message: format!(
                        "Could not refresh {name}'s model list: the refresh did not answer."
                    ),
                });
            }
        }
    }
    updates
}

/// The role names marking `reference`: a role marks its model when its
/// value, a string or an object's `model`, is `fiber:<reference>` exactly,
/// or names it before a `:<level>` suffix. `reviewer.model` uses the plain
/// reference, with or without a thinking suffix. Role names sorted.
pub fn roles_of(config: &Config, reference: &str) -> Vec<String> {
    let wanted = format!("fiber:{reference}");
    let merged = config.merged(None);
    let mut marked = Vec::new();
    let reviewer_model = merged
        .get("reviewer")
        .and_then(|reviewer| reviewer.get("model"))
        .and_then(|model| model.as_str());
    if reviewer_model.is_some_and(|model| Providers::split_thinking(model).0 == reference) {
        marked.push("reviewer".to_owned());
    }
    let Some(roles) = merged.get("roles").and_then(|roles| roles.as_object()) else {
        return marked;
    };
    let mut names: Vec<&String> = roles.keys().collect();
    names.sort();
    for name in names {
        let model = match roles.get(name) {
            Some(serde_json::Value::String(text)) => Some(text.as_str()),
            Some(serde_json::Value::Object(object)) => {
                object.get("model").and_then(|model| model.as_str())
            }
            _ => None,
        };
        let Some(model) = model else {
            continue;
        };
        if model == wanted {
            marked.push(name.clone());
            continue;
        }
        let (rest, level) = Providers::split_thinking(model);
        if level.is_some() && rest == wanted {
            marked.push(name.clone());
        }
    }
    marked.sort();
    marked.dedup();
    marked
}

#[cfg(test)]
#[path = "model_lists_tests.rs"]
mod tests;
