//! The providers installed extensions register as data, and the session's
//! model chosen from them (`docs/model-routing.md`, "Naming a model" and
//! "Choosing the model").

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use config::{Config, ModelData, ProviderData, Source};
use contract::ErrorCode;
use contract::events::{ExtensionFailure, Notice};
use contract::shapes::Failure;
use contract::signing;

use crate::git::short_name;
use crate::{API, CredentialPair, Error, LuaProvider, ModelsArg, SessionExtensions};
use contract::ThinkingLevel;

mod declared;
mod naming;
mod placeholders;
mod scripted;
mod suggest;

pub(crate) use declared::{first_undeclared, provider_scripts};
pub use placeholders::{Environment, Unconfigured, UnconfiguredModel};
pub use scripted::START_ONLY;
pub use suggest::{closest_refs, distance, roles_line};

/// One provider-discovery notice, with the rejected model ID when validation
/// left a model out. Other notices have no rejected model ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDiscoveryNotice {
    /// The notice consumers already receive from provider discovery.
    pub notice: Notice,
    /// The model ID rejected by validation, independent of the message text.
    pub rejected_model_id: Option<String>,
    /// The concise validation reason used by counted notices.
    pub rejected_model_reason: Option<String>,
}

impl ProviderDiscoveryNotice {
    fn without_model(notice: Notice) -> Self {
        Self {
            notice,
            rejected_model_id: None,
            rejected_model_reason: None,
        }
    }
}

/// One model a placeholder fill left out: its per-model notice, and, for a
/// placeholder with no value, its group of one.
struct LeftOut {
    /// The per-model `model_unconfigured` notice.
    notice: Notice,
    /// The model as an [`Unconfigured`] of one, when its placeholder has
    /// no value; `None` when the value is not a host.
    missing: Option<Unconfigured>,
}

/// The per-call inputs that vary between ordinary admission and login
/// discovery.
struct LuaAdmission<'a> {
    home: Option<&'a Path>,
    http_status: Option<&'a mut Option<u16>>,
}

struct PreparedModelsArg {
    arg: ModelsArg,
    credential_pair: Option<CredentialPair>,
}

/// The model text "Choosing the model" picks: the per-run layer first
/// (`--model` via `per_run`, then `-c model=`), then the model a resumed
/// session was using, then configuration's default. Only the per-run layer
/// beats the recorded model: a persistent default never does
/// (`docs/model-routing.md`, "Choosing the model").
fn typed_model(resumed: Option<&str>, config: &Config) -> Option<String> {
    let configured = config.get("model", None);
    let per_run = configured
        .as_ref()
        .filter(|(_, source)| *source == Source::Run)
        .and_then(|(value, _)| value.as_str());
    let fallback = configured.as_ref().and_then(|(value, _)| value.as_str());
    per_run.or(resumed).or(fallback).map(str::to_owned)
}

/// Every provider the installed extensions register, by name.
#[derive(Clone, Default)]
pub struct Providers {
    credentials: Option<config::Credentials>,
    by_name: BTreeMap<String, ProviderData>,
    /// Each model left out by [`Providers::fill_placeholders`], by
    /// provider name: its id and its `model_unconfigured` message, in
    /// model order. Never listed: only `resolve` reads it.
    unconfigured: BTreeMap<String, Vec<(String, String)>>,
    /// Whose environment an absent placeholder variable is read from, for
    /// the wording of its notice; set by the session that loads these.
    placeholder_environment: Environment,
    /// Each loaded extension's manifest `providers` map, by extension
    /// name: what its registrations are admitted against.
    declared: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    /// The extension whose data or `models()` supplied each provider's
    /// current models, by provider name.
    extension_of: BTreeMap<String, String>,
    /// Provider names already rejected for a registration clash. A later
    /// admission must not restore the provider or repeat its notice.
    clashed: BTreeSet<String>,
    /// Each `models()` discovery failure since the last
    /// [`Providers::take_discovery_failures`] drain, in registration
    /// order: one entry per failing registration, each mirroring its
    /// per-entry notice.
    discovery_failures: Vec<ExtensionFailure>,
    /// Why discovery's `credential()` call failed, by provider name.
    credential_failures: BTreeMap<String, signing::Error>,
    /// Each provider's models' addendum texts, by provider name then
    /// model id: read with the data that declared them and replaced
    /// together with it.
    addenda: BTreeMap<String, BTreeMap<String, String>>,
    /// Every notice each admission emitted, by provider name, in emission
    /// order. Later admissions match only `model_invalid` and
    /// `model_omitted` against the reported count and suppress at most
    /// that many (`docs/model-routing.md`, "Model discovery").
    reported_notices: BTreeMap<String, Vec<(ErrorCode, String)>>,
    /// One Lua provider per `fiber.provider` registration, by provider
    /// name: what signs its requests and refreshes its token.
    lua: BTreeMap<String, Arc<LuaProvider>>,
    /// The secrets the installed extensions declare, by extension:
    /// two extensions sharing a secret each keep their row here, while
    /// [`Providers::secrets`] still lists the name once
    /// (`docs/configuration.md`, "Secrets").
    secrets_by_extension: BTreeMap<String, BTreeSet<String>>,
    /// The loaded extensions that need code to serve their providers: an
    /// `init.lua` or a `providers/*.lua` script.
    /// Doctor checks only providers whose extension is not in here.
    coded: BTreeSet<String>,
    /// The providers an enabled, healthy, compatible extension declared
    /// with Lua code that could register, by provider name: an `init.lua`
    /// can register any of its extension's declared providers, and a
    /// `providers/<name>.lua` script its own. Recorded during the load
    /// without running code; disabled, damaged or incompatible extensions record nothing.
    code_candidates: BTreeSet<String>,
    /// Each loaded candidate's directory, by extension name: the pinned
    /// copy for a repository entry, the personal install otherwise. What
    /// [`Providers::provider_source_dir`] resolves a login to.
    source_dirs: BTreeMap<String, std::path::PathBuf>,
    /// Catalog rows prepared during loading for the later application pass.
    pub(crate) models_dev: Option<crate::models_dev::PreparedApply>,
}

// `Arc<LuaProvider>` has no `Debug`: the registry prints its names.
impl std::fmt::Debug for Providers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Providers")
            .field("by_name", &self.by_name)
            .field("lua", &self.lua.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// One model of one installed provider, as a session names it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Model<'a> {
    /// Its provider's data.
    pub provider: &'a ProviderData,
    /// The model's data.
    pub model: &'a ModelData,
    /// The thinking level a `:<level>` suffix asked for.
    pub thinking: Option<ThinkingLevel>,
}

impl Model<'_> {
    /// The stored model reference, `provider/model`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.provider.name, self.model.id)
    }
}

/// Drains every entry a provider marked for deliberate omission into one
/// `model_omitted` notice per entry, in model order, leaving kept models
/// unchanged. Runs before [`leave_out_invalid`] at every call site, so a
/// marked entry is never validated: an omission draws no `model_invalid`
/// for whatever its declaration holds. The reason comes verbatim from the
/// mark, without duplicating its terminal punctuation; parsing already
/// rejects an empty one.
pub fn leave_out_omitted(
    provider: &str,
    extension: &str,
    models: &mut Vec<ModelData>,
) -> Vec<Notice> {
    let mut notices = Vec::new();
    let mut kept = Vec::new();
    for model in models.drain(..) {
        match model.omit_reason.as_deref() {
            Some(reason) => {
                let end = if reason.trim_end().ends_with(['.', '!', '?']) {
                    ""
                } else {
                    "."
                };
                notices.push(Notice {
                    code: ErrorCode::ModelOmitted,
                    message: format!(
                        "The model `{provider}/{}` was left out of the model list: {reason}{end}",
                        model.id
                    ),
                    extension: Some(extension.to_owned()),
                });
            }
            None => kept.push(model),
        }
    }
    *models = kept;
    notices
}

/// Removes every model that declares no `context_window`, whose `web_search`
/// its protocol does not read or whose `extra_body` names a field Fiber
/// builds, returning one counted `model_invalid` notice listing each rejected
/// model and reason. A model it keeps is unchanged.
pub fn leave_out_invalid(
    provider: &str,
    extension: &str,
    models: &mut Vec<ModelData>,
) -> Vec<Notice> {
    combine_model_invalid(
        provider,
        leave_out_invalid_detailed(provider, extension, models),
    )
}

fn combine_model_invalid(provider: &str, notices: Vec<ProviderDiscoveryNotice>) -> Vec<Notice> {
    let mut combined = Vec::new();
    let mut invalid = Vec::new();
    let mut ids = BTreeSet::new();
    let mut invalid_extension = None;
    let mut first_invalid = None;

    for discovery in notices {
        if discovery.notice.code != ErrorCode::ModelInvalid {
            combined.push(discovery.notice);
            continue;
        }
        first_invalid.get_or_insert(combined.len());
        if let Some(id) = discovery.rejected_model_id.as_ref()
            && ids.insert(id.clone())
        {
            invalid.push((id.clone(), Vec::new()));
        }
        let id = discovery.rejected_model_id.as_deref().unwrap_or("");
        if let Some((_, reasons)) = invalid.iter_mut().find(|(known, _)| known == id) {
            reasons.push(
                discovery
                    .rejected_model_reason
                    .unwrap_or(discovery.notice.message),
            );
        }
        if invalid_extension.is_none() {
            invalid_extension = discovery.notice.extension;
        }
    }

    if !invalid.is_empty() {
        let items = invalid
            .iter()
            .flat_map(|(id, reasons)| {
                reasons
                    .iter()
                    .map(move |reason| format!("`{provider}/{id}` {reason}"))
            })
            .collect::<Vec<_>>()
            .join("; ");
        let noun = if invalid.len() == 1 {
            "model"
        } else {
            "models"
        };
        let notice = Notice {
            code: ErrorCode::ModelInvalid,
            message: format!("{} invalid {noun}: {items}", invalid.len()),
            extension: invalid_extension,
        };
        combined.insert(first_invalid.unwrap_or(combined.len()), notice);
    }
    combined
}

fn leave_out_invalid_detailed(
    provider: &str,
    extension: &str,
    models: &mut Vec<ModelData>,
) -> Vec<ProviderDiscoveryNotice> {
    let mut notices = Vec::new();
    let mut kept = Vec::new();
    for model in models.drain(..) {
        let model_id = model.id.clone();
        // debt: build "The model ..." from `reason` in this `rejection` closure
        // on the next reason wording change or when a fifth rejection rule lands.
        let rejection = |message: String, reason: String| ProviderDiscoveryNotice {
            notice: Notice {
                code: ErrorCode::ModelInvalid,
                message,
                extension: Some(extension.to_owned()),
            },
            rejected_model_id: Some(model_id.clone()),
            rejected_model_reason: Some(reason.clone()),
        };
        let mut invalid = false;
        if let Some(kind) = model.web_search.as_deref()
            && !model.protocol.reads_web_search(kind)
        {
            let reason = format!(
                "names `{kind}` as its `web_search` type, which its protocol does not read."
            );
            notices.push(rejection(
                format!("The model `{provider}/{}` {reason}", model.id),
                reason,
            ));
            invalid = true;
        }
        let reserved: Vec<&str> = model
            .protocol
            .reserved_body_fields()
            .iter()
            .filter(|field| model.extra_body.contains_key(**field))
            .copied()
            .collect();
        if !reserved.is_empty() {
            let fields = reserved
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ");
            let noun = if reserved.len() == 1 {
                "a field"
            } else {
                "fields"
            };
            let reason = format!("names {fields} in its `extra_body`, {noun} Fiber builds itself.");
            notices.push(rejection(
                format!("The model `{provider}/{}` {reason}", model.id),
                reason,
            ));
            invalid = true;
        }
        if let Some(default) = model.thinking_default
            && !model.thinking_levels.contains(&default)
        {
            let reason = format!(
                "names `{default}` as its `thinking_default`, which is not among its `thinking_levels`."
            );
            notices.push(rejection(
                format!("The model `{provider}/{}` {reason}", model.id),
                reason,
            ));
            invalid = true;
        }
        if model.context_window.is_none_or(|window| window == 0) {
            let reason = "declares no `context_window`.".to_owned();
            notices.push(rejection(
                format!("The model `{provider}/{}` {reason}", model.id),
                reason,
            ));
            invalid = true;
        }
        if !invalid {
            kept.push(model);
        }
    }
    *models = kept;
    notices
}

/// Reads every model's `prompt_addendum` file against `dir`, by model id.
/// Callers reject a staged package or leave an installed package out with
/// an `extension_failed` notice when a file cannot be read.
fn read_addenda(
    dir: &Path,
    models: &[ModelData],
) -> Result<BTreeMap<String, String>, config::ConfigError> {
    let mut addenda = BTreeMap::new();
    for model in models {
        if let Some(relative) = model.prompt_addendum.as_deref() {
            let text = config::read_package_text(dir, relative, "prompt_addendum")?;
            addenda.insert(model.id.clone(), text);
        }
    }
    Ok(addenda)
}

/// The notice leaving out a provider that claims the built-in provider's
/// name: `scripted` reaches no network (`docs/model-routing.md`, "The
/// scripted provider"), so no installed package may register it.
fn reserved_scripted(extension: &str) -> Notice {
    Notice {
        code: ErrorCode::ExtensionFailed,
        message: format!(
            "The provider `scripted` is reserved for the built-in scripted provider; \
             `{extension}`'s provider of that name is not loaded."
        ),
        extension: Some(extension.to_owned()),
    }
}

/// A model named by [`Providers::resolve`]: one it lists, or one left
/// out with `model_unconfigured`.
#[derive(Clone)]
enum Found<'a> {
    /// A configured model.
    Model(Model<'a>),
    /// A model [`Providers::fill_placeholders`] left out, with its
    /// reference and its notice's message.
    Unconfigured {
        /// `provider/model`.
        reference: String,
        /// Its `model_unconfigured` message.
        message: &'a str,
    },
}

impl<'a> Found<'a> {
    /// Its stored reference, `provider/model`.
    fn reference(&self) -> String {
        match self {
            Self::Model(model) => model.reference(),
            Self::Unconfigured { reference, .. } => reference.clone(),
        }
    }

    /// The session's model, or the `model_unconfigured` naming it.
    fn into_result(self) -> Result<Model<'a>, Error> {
        match self {
            Self::Model(model) => Ok(model),
            Self::Unconfigured { message, .. } => Err(Error::Unconfigured {
                message: message.to_owned(),
            }),
        }
    }
}

fn is_reported(code: &ErrorCode) -> bool {
    matches!(code, ErrorCode::ModelInvalid | ErrorCode::ModelOmitted)
}

fn provider_disabled(config: &Config, extension: &str, provider: &str) -> bool {
    config
        .list(
            &format!("extensions.\"{extension}\".providers.disabled"),
            None,
        )
        .iter()
        .any(|disabled| disabled == provider)
}

fn provider_clash_notice(provider: &str, owners: &BTreeSet<String>) -> Option<Notice> {
    let named: Vec<String> = owners.iter().map(|owner| format!("`{owner}`")).collect();
    let (last, rest) = named.split_last()?;
    if rest.is_empty() {
        return None;
    }
    Some(Notice {
        code: ErrorCode::ExtensionFailed,
        message: format!(
            "Extensions {} and {last} both register the provider `{provider}`, so neither provides it.",
            rest.join(", ")
        ),
        extension: None,
    })
}

impl Providers {
    /// A typed model reference without any `:<level>` suffix, and the level
    /// the suffix named, if any: the single strip of a `:<level>` suffix both
    /// `resolve` and the `config set` model check use.
    pub fn split_thinking(typed: &str) -> (&str, Option<ThinkingLevel>) {
        typed
            .rsplit_once(':')
            .and_then(|(rest, level)| level.parse::<ThinkingLevel>().ok().map(|l| (rest, Some(l))))
            .unwrap_or((typed, None))
    }

    /// Reads every healthy extension in `extensions/` in Fiber home, in
    /// directory order. A damaged directory is skipped, as
    /// `docs/extensions.md`, "Installing", says: a directory with no
    /// `.fiber.json` record holds no installed extension. One written for
    /// another extension API is left out, with a notice naming it and both
    /// numbers. Each damaged directory leaves one `extension_failed`
    /// notice naming it and the fix, before the healthy entries' notices.
    pub fn load(home: &Path) -> Result<(Self, Vec<Notice>), Error> {
        Self::load_with(
            home,
            |_: &str| true,
            &crate::RepositorySet::default(),
            false,
            None,
        )
    }

    /// Reads the installed providers enabled by the effective configuration.
    /// Only the provider part ignores `enabled`: a disabled package's
    /// provider data still loads, so whether its models show depends on its
    /// credentials, as with any provider. Its init, commands and hooks stay
    /// off, as `enabled = false` says, and an ordinary disabled personal
    /// package contributes nothing.
    pub fn load_enabled(
        home: &Path,
        config: &config::Config,
    ) -> Result<(Self, Vec<Notice>), Error> {
        Self::load_with(
            home,
            |name: &str| crate::is_enabled(config, name),
            &crate::RepositorySet::default(),
            config::models_dev_enabled(config),
            Some(config.credentials().clone()),
        )
    }

    /// Reads the session's providers from the merged personal and
    /// repository entries: an approved repository copy replaces the
    /// personal install of the same name, with one notice naming both,
    /// whether or not it is enabled. Only the provider part ignores
    /// `enabled`: a disabled package's provider data still loads, while
    /// its init, commands and hooks stay off. A damaged personal install
    /// keeps its `extension_failed` notice.
    pub fn load_repository(
        home: &Path,
        config: &config::Config,
        repository: &crate::RepositorySet,
    ) -> Result<(Self, Vec<Notice>), Error> {
        Self::load_with(
            home,
            |name: &str| crate::is_enabled(config, name),
            repository,
            config::models_dev_enabled(config),
            Some(config.credentials().clone()),
        )
    }

    /// Reads every installed provider merged with the repository set,
    /// with no enabled filter: every personal install loads, as
    /// [`Providers::load`] reads, with approved repository entries merged
    /// in. An empty set loads what `load` loads. With `credentials`, a
    /// logged-out provider raises no `model_omitted`; a caller with no
    /// configuration to read them from passes `None`.
    pub fn load_all_repository(
        home: &Path,
        repository: &crate::RepositorySet,
        credentials: Option<config::Credentials>,
    ) -> Result<(Self, Vec<Notice>), Error> {
        Self::load_with(home, |_: &str| true, repository, false, credentials)
    }

    /// Reads the provider table an install will put in place before committing.
    pub fn load_planned(home: &Path, plan: &crate::Plan<'_>) -> Result<(Self, Vec<Notice>), Error> {
        let mut entries = crate::installed::read_entries(home)?;
        let notices = entries
            .damaged
            .iter()
            .map(|hit| Notice {
                code: ErrorCode::ExtensionFailed,
                message: hit.to_string(),
                extension: Some(short_name(&hit.name).to_owned()),
            })
            .collect();
        entries
            .found
            .retain(|entry| !plan.items().any(|item| item.name == entry.installed.name));
        let (installed, _) =
            crate::repository::candidates(entries.found, &crate::RepositorySet::default(), &|_| {
                true
            });
        let mut candidates: Vec<_> = installed
            .into_iter()
            .map(|candidate| (candidate, false))
            .collect();
        for item in plan.items() {
            candidates.push((
                crate::repository::Candidate {
                    name: item.name.clone(),
                    version: item.version.clone(),
                    dir: item.staged().to_path_buf(),
                    manifest: item.manifest.clone(),
                    key: crate::install::slug(&item.name)?,
                },
                true,
            ));
        }
        candidates.sort_by(|(a, _), (b, _)| a.key.cmp(&b.key));
        Self::load_candidates(home, candidates, notices, &|_| true, false, None)
    }

    fn load_with(
        home: &Path,
        enabled: impl Fn(&str) -> bool,
        repository: &crate::RepositorySet,
        models_dev_enabled: bool,
        credentials: Option<config::Credentials>,
    ) -> Result<(Self, Vec<Notice>), Error> {
        let entries = crate::installed::read_entries(home)?;
        let mut notices = Vec::new();
        // A damaged directory contributes no provider, model or secret:
        // one notice naming it and the fix, in the order `read_entries`
        // sorts them.
        for hit in &entries.damaged {
            notices.push(Notice {
                code: ErrorCode::ExtensionFailed,
                message: hit.to_string(),
                extension: Some(short_name(&hit.name).to_owned()),
            });
        }
        // An approved repository copy replaces the personal install of
        // the same name: the merged list carries both in slug order, with
        // one notice per shadowed install, grouped by code with the
        // pass's other notices before it is written (`docs/errors.md`,
        // "Registry").
        // The merged inventory, however each entry is switched: provider
        // data eligibility stays with this loader, never with the
        // candidates' filter, so a disabled package's provider data still
        // loads.
        let (merged, mut shadows) =
            crate::repository::candidates(entries.found, repository, &|_| true);
        notices.append(&mut shadows);
        Self::load_candidates(
            home,
            merged.into_iter().map(|candidate| (candidate, false)),
            notices,
            &enabled,
            models_dev_enabled,
            credentials,
        )
    }

    fn load_candidates(
        home: &Path,
        candidates: impl IntoIterator<Item = (crate::repository::Candidate, bool)>,
        mut notices: Vec<Notice>,
        enabled: &dyn Fn(&str) -> bool,
        models_dev_enabled: bool,
        credentials: Option<config::Credentials>,
    ) -> Result<(Self, Vec<Notice>), Error> {
        struct ProviderInput {
            data: ProviderData,
            metadata: Option<crate::models_dev::ProviderMetadata>,
            cache_error: Option<Error>,
            request_index: Option<usize>,
            prepared: Option<crate::models_dev::PreparedProvider>,
        }
        struct BufferedProvider {
            data: ProviderData,
            addenda: BTreeMap<String, String>,
            prepared: Option<crate::models_dev::PreparedProvider>,
        }
        enum CandidateInput {
            Skipped,
            Incompatible,
            ReadError(Error),
            Undeclared(String),
            Loaded(Vec<ProviderInput>),
        }
        struct CandidateLoad {
            candidate: crate::repository::Candidate,
            staged: bool,
            input: CandidateInput,
        }

        let candidates: Vec<_> = candidates.into_iter().collect();
        let catalog_reader = if models_dev_enabled {
            crate::models_dev::open_catalog(home)
        } else {
            None
        };
        let catalog_version = catalog_reader
            .as_ref()
            .and_then(crate::models_dev::catalog_version);
        let mut requests = Vec::new();
        let mut loaded = Vec::with_capacity(candidates.len());
        for (candidate, staged) in candidates {
            let dir = &candidate.dir;
            let manifest = &candidate.manifest;
            let off = !enabled(&manifest.name);
            let provides = !manifest.providers.is_empty();
            let approved = dir.starts_with(config::pinned_dir(home));
            let input = if off && !provides && !approved {
                CandidateInput::Skipped
            } else if manifest.api != API {
                CandidateInput::Incompatible
            } else {
                match config::read_providers(dir) {
                    Err(error) => CandidateInput::ReadError(Error::Config(error)),
                    Ok(datas) => {
                        let names: Vec<&str> =
                            datas.iter().map(|data| data.name.as_str()).collect();
                        if let Some(unclaimed) =
                            declared::first_undeclared(&manifest.providers, names)
                        {
                            CandidateInput::Undeclared(unclaimed.to_owned())
                        } else {
                            let mut provider_inputs = Vec::with_capacity(datas.len());
                            for mut data in datas {
                                if data.name == scripted::SCRIPTED {
                                    provider_inputs.push(ProviderInput {
                                        data,
                                        metadata: None,
                                        cache_error: None,
                                        request_index: None,
                                        prepared: None,
                                    });
                                    continue;
                                }
                                let generated = data.models.clone();
                                let cache_error = match config::read_model_cache(home, &data.name) {
                                    Ok(Some(cached)) => {
                                        data.models = cached;
                                        None
                                    }
                                    Ok(None) => None,
                                    Err(error) => Some(Error::Config(error)),
                                };
                                let needs_metadata = catalog_reader.is_some()
                                    || data.models.iter().any(|model| {
                                        !generated.iter().any(|known| known.id == model.id)
                                    });
                                let metadata = crate::models_dev::provider_metadata_for_admission(
                                    generated,
                                    needs_metadata,
                                    || crate::models_dev::provider_metadata(dir, &data.name),
                                );
                                let request_index = if catalog_reader.is_some() {
                                    metadata.as_ref().map(|metadata| {
                                        let index = requests.len();
                                        requests.push(crate::models_dev::ProjectionRequest {
                                            models: data.models.clone(),
                                            meta: metadata.catalog_meta(),
                                        });
                                        index
                                    })
                                } else {
                                    None
                                };
                                provider_inputs.push(ProviderInput {
                                    data,
                                    metadata,
                                    cache_error,
                                    request_index,
                                    prepared: None,
                                });
                            }
                            CandidateInput::Loaded(provider_inputs)
                        }
                    }
                }
            };
            loaded.push(CandidateLoad {
                candidate,
                staged,
                input,
            });
        }
        let projection = catalog_reader.and_then(|reader| {
            crate::models_dev::PreparedProjection::prepare(reader, &requests).ok()
        });
        if let Some(projection) = &projection {
            for candidate in &mut loaded {
                if let CandidateInput::Loaded(provider_inputs) = &mut candidate.input {
                    for provider in provider_inputs {
                        provider.prepared = provider.request_index.and_then(|index| {
                            let rows = projection.rows(index)?.clone();
                            let metadata = provider.metadata.take()?;
                            Some(crate::models_dev::PreparedProvider { metadata, rows })
                        });
                    }
                }
            }
        }
        let projection_ready = projection.is_some();
        let mut prepared_for_apply = BTreeMap::new();
        let mut providers = Self {
            credentials,
            ..Self::default()
        };
        for CandidateLoad {
            candidate,
            staged,
            input,
        } in loaded
        {
            let dir = candidate.dir;
            let manifest = candidate.manifest;
            // Only the provider part ignores `enabled`: a disabled
            // package's provider data still loads, while an ordinary
            // disabled personal package stays out whole, as the filter
            // kept it out. An approved copy keeps its activation, with or
            // without provider data.
            let off = !enabled(&manifest.name);
            let provides = !manifest.providers.is_empty();
            let approved = dir.starts_with(config::pinned_dir(home));
            if off && !provides && !approved {
                continue;
            }
            let active = !off || (approved && !provides);
            if matches!(&input, CandidateInput::Incompatible) {
                notices.push(Notice {
                    code: ErrorCode::ExtensionIncompatible,
                    message: Error::ApiVersion {
                        name: manifest.name.clone(),
                        api: manifest.api,
                    }
                    .to_string(),
                    extension: Some(manifest.name),
                });
                continue;
            }
            // Secrets do not depend on the provider files, so they are kept
            // even when those files leave the extension's providers out.
            // The candidate's directory is what a login resolves the
            // extension to: the pinned copy for a repository entry.
            providers
                .source_dirs
                .insert(manifest.name.clone(), dir.clone());
            providers
                .secrets_by_extension
                .entry(manifest.name.clone())
                .or_default()
                .extend(manifest.secrets.iter().cloned());
            // A provider served with code in the loop cannot be checked
            // without running it: an `init.lua` or a
            // `providers/*.lua` script names the extension coded. Only
            // active code counts: a disabled package's entry script never
            // runs, so it supplies no active registration.
            if active
                && (dir.join("init.lua").is_file()
                    || provider_scripts(&dir).is_ok_and(|scripts| !scripts.is_empty()))
            {
                providers.coded.insert(manifest.name.clone());
            }
            let mut datas = match input {
                CandidateInput::Skipped | CandidateInput::Incompatible => continue,
                CandidateInput::ReadError(error) => return Err(error),
                CandidateInput::Undeclared(unclaimed) => {
                    notices.push(Notice {
                        code: ErrorCode::ExtensionFailed,
                        message: Error::UndeclaredProvider {
                            extension: manifest.name.clone(),
                            provider: unclaimed,
                        }
                        .to_string(),
                        extension: Some(manifest.name),
                    });
                    continue;
                }
                CandidateInput::Loaded(datas) => datas,
            };
            providers
                .declared
                .insert(manifest.name.clone(), manifest.providers.clone());
            providers.record_code_candidates(&dir, &manifest, active);
            let mut buffered: Vec<BufferedProvider> = Vec::new();
            let mut failed: Option<Notice> = None;
            // The built-in provider's name is reserved: a package that
            // claims it keeps none of its providers, with one
            // `extension_failed` notice naming the package.
            datas.retain(|provider| {
                if provider.data.name != scripted::SCRIPTED {
                    return true;
                }
                notices.push(reserved_scripted(&manifest.name));
                false
            });
            for ProviderInput {
                mut data,
                metadata,
                prepared,
                cache_error,
                ..
            } in datas
            {
                if let Some(error) = cache_error {
                    return Err(error);
                }
                data.models = crate::models_dev::merge_admission_prepared(
                    std::mem::take(&mut data.models),
                    prepared
                        .as_ref()
                        .map(|prepared| &prepared.metadata)
                        .or(metadata.as_ref()),
                    prepared.as_ref().map(|prepared| &prepared.rows),
                );
                let mut models = std::mem::take(&mut data.models);
                let admitted = providers.admit(&data, &manifest.name, &mut models, None);
                data.models = models;
                providers.record_notices(&data.name, &admitted);
                notices.extend(admitted);
                // One extension's addenda are read into a local buffer
                // against its own directory, and inserted only when every
                // one of its files succeeds: a bad addendum leaves out all
                // of its providers, with one notice, and other extensions
                // load (`docs/system-prompt.md`, "Extension texts").
                match read_addenda(&dir, &data.models) {
                    Ok(addenda) => buffered.push(BufferedProvider {
                        data,
                        addenda,
                        prepared,
                    }),
                    Err(error) => {
                        if staged {
                            return Err(Error::Config(error));
                        }
                        failed = Some(Notice {
                            code: ErrorCode::ExtensionFailed,
                            message: error.to_string(),
                            extension: Some(manifest.name.clone()),
                        });
                        break;
                    }
                }
            }
            if let Some(notice) = failed {
                notices.push(notice);
            } else {
                for BufferedProvider {
                    data,
                    addenda,
                    prepared,
                } in buffered
                {
                    let name = data.name.clone();
                    providers.addenda.insert(name.clone(), addenda);
                    providers
                        .extension_of
                        .insert(name.clone(), manifest.name.clone());
                    providers.by_name.insert(name.clone(), data);
                    prepared_for_apply.remove(&name);
                    if projection_ready
                        && let Some(prepared) = prepared
                        && prepared.metadata.meta.is_some()
                    {
                        prepared_for_apply.insert(name, prepared);
                    }
                }
            }
        }
        providers.models_dev = Some(if projection_ready {
            crate::models_dev::PreparedApply::Ready {
                providers: prepared_for_apply,
                version: catalog_version,
            }
        } else {
            crate::models_dev::PreparedApply::Unavailable
        });
        Ok((providers, notices))
    }

    /// Records the declared providers Lua code could register: every
    /// declared provider when an `init.lua` is present — the
    /// conservative criterion, an uncertain registration is never a
    /// definite absence — else only the providers with their own
    /// `providers/<name>.lua` script. Runs during the load, without running code. A disabled
    /// package's entry script never runs, so its providers stay eligible
    /// only through their own scripts.
    fn record_code_candidates(&mut self, dir: &Path, manifest: &config::Manifest, active: bool) {
        let init = active && dir.join("init.lua").is_file();
        let scripts = provider_scripts(dir).unwrap_or_default();
        if !init && scripts.is_empty() {
            return;
        }
        if let Some(declared) = self.declared.get(&manifest.name) {
            for provider in declared.keys() {
                if init || scripts.iter().any(|script| script == provider) {
                    self.code_candidates.insert(provider.clone());
                }
            }
        }
    }

    /// Leaves out the models `extension` may not serve: first the
    /// deliberately omitted ones, then the invalid ones, then the ones
    /// whose `base_url` the manifest's entry for `provider` does not list.
    /// A missing entry admits no model. Every extension-supplied model
    /// list passes through here before entering the registry; only the
    /// built-in scripted provider's model does not.
    fn admit(
        &self,
        data: &ProviderData,
        extension: &str,
        models: &mut Vec<ModelData>,
        catalog: Option<(&Path, PathBuf, bool)>,
    ) -> Vec<Notice> {
        combine_model_invalid(
            &data.name,
            self.admit_detailed(data, extension, models, catalog, None),
        )
    }

    fn admit_detailed(
        &self,
        data: &ProviderData,
        extension: &str,
        models: &mut Vec<ModelData>,
        catalog: Option<(&Path, PathBuf, bool)>,
        metadata: Option<&crate::models_dev::ProviderMetadata>,
    ) -> Vec<ProviderDiscoveryNotice> {
        let provider = data.name.as_str();
        if let Some((home, extension_dir, enabled)) = catalog {
            *models = crate::models_dev::merge_admission(
                home,
                &extension_dir,
                provider,
                std::mem::take(models),
                enabled,
            );
        } else if let Some(metadata) = metadata {
            // Login's temporary registry has no home for catalog admission.
            // Its callbacks omit fields such as `context_window`, so restore
            // package metadata before validating the returned models.
            *models = crate::models_dev::merge_admission_prepared(
                std::mem::take(models),
                Some(metadata),
                None,
            );
        } else {
            // Cached rows have no package overlay; filter them without changing their fields.
            *models = crate::models_dev::retain_by_name(std::mem::take(models));
        }
        let mut notices: Vec<_> = leave_out_omitted(provider, extension, models)
            .into_iter()
            .map(ProviderDiscoveryNotice::without_model)
            .collect();
        if provider != scripted::SCRIPTED
            && self.credentials.as_ref().is_some_and(|credentials| {
                !credentials.has_credential(data, &|var| std::env::var(var).ok())
            })
        {
            notices.clear();
        }
        notices.extend(leave_out_invalid_detailed(provider, extension, models));
        let empty = Vec::new();
        let listed = self
            .declared
            .get(extension)
            .and_then(|entries| entries.get(provider))
            .unwrap_or(&empty);
        notices.extend(
            declared::leave_out_unlisted(provider, extension, listed, models)
                .into_iter()
                .map(ProviderDiscoveryNotice::without_model),
        );
        notices
    }

    /// Drops every provider the session refused for an undeclared Lua
    /// registration, along with its addenda and declarations, then adds
    /// each Lua provider's models. The one call every path that runs Lua
    /// makes after `load`, so no caller can forget the drop. It gives no
    /// notice of its own: the rejection's notice is the session's.
    pub fn add_session(
        &mut self,
        extensions: &SessionExtensions,
        config: &Config,
        run: config::Runner<'_>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<Notice> {
        for name in extensions.rejected() {
            let dropped: Vec<String> = self
                .extension_of
                .iter()
                .filter(|(_, owner)| **owner == name)
                .map(|(provider, _)| provider.clone())
                .collect();
            for provider in dropped {
                self.by_name.remove(&provider);
                self.extension_of.remove(&provider);
                self.addenda.remove(&provider);
                self.unconfigured.remove(&provider);
            }
            self.declared.remove(&name);
        }
        let mut by_name: BTreeMap<String, Vec<(String, Arc<LuaProvider>)>> = BTreeMap::new();
        for (extension, provider) in extensions.lua_providers() {
            let name = provider.name().to_owned();
            if !provider_disabled(config, extension, &name) {
                by_name
                    .entry(name)
                    .or_default()
                    .push((extension.to_owned(), Arc::clone(provider)));
            }
        }
        let mut notices = Vec::new();
        for (name, providers) in by_name {
            if self.clashed.contains(&name) {
                continue;
            }
            let owners: BTreeSet<String> = providers
                .iter()
                .map(|(extension, _)| extension.clone())
                .collect();
            if owners.len() > 1 {
                self.clear_clashed(&name);
                if let Some(notice) = provider_clash_notice(&name, &owners) {
                    notices.push(notice);
                }
                continue;
            }
            if let Some((extension, provider)) = providers.into_iter().next() {
                notices.extend(
                    self.add_lua_inner(
                        &extension,
                        &provider,
                        config,
                        run,
                        env,
                        LuaAdmission {
                            home: Some(extensions.home()),
                            http_status: None,
                        },
                    )
                    .into_iter()
                    .map(|discovery| discovery.notice),
                );
            }
        }
        notices
    }

    /// Each `models()` discovery failure `add_lua` recorded since the
    /// last drain, one entry per failing registration with no dedupe,
    /// each mirroring its per-entry notice. The drain runs once per
    /// rebuild, so a second call cannot double-report.
    pub fn take_discovery_failures(&mut self) -> Vec<ExtensionFailure> {
        std::mem::take(&mut self.discovery_failures)
    }

    /// The installed providers' names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.by_name.keys().map(String::as_str)
    }

    /// Installed names switched on by credential presence, sorted, plus
    /// the built-in scripted provider. Listing checks presence only: it
    /// never acquires credentials, runs commands or starts Lua. Use
    /// [`Self::names`] for installed identity and session resolution.
    pub fn switched_on<'a>(
        &'a self,
        config: &'a config::Config,
    ) -> impl Iterator<Item = &'a str> + 'a {
        self.by_name.iter().filter_map(move |(name, data)| {
            (name == scripted::SCRIPTED
                || config
                    .credentials()
                    .has_credential(data, &|var| std::env::var(var).ok()))
            .then_some(name.as_str())
        })
    }

    /// Every installed extension's declared secret names, by extension
    /// then name: two extensions sharing a secret each keep their row,
    /// while [`Providers::secrets`] still lists the name once.
    /// Incompatible and damaged packages contribute none, and a
    /// provider-admission failure keeps the extension's secrets, which
    /// do not depend on its providers.
    pub fn declared_secrets(&self) -> impl Iterator<Item = (&str, &str)> {
        self.secrets_by_extension
            .iter()
            .flat_map(|(extension, secrets)| {
                secrets
                    .iter()
                    .map(|secret| (extension.as_str(), secret.as_str()))
            })
    }

    /// Whether the provider can be checked without running extension
    /// code. A provider in data is checkable when its extension serves
    /// it with no `init.lua` or `providers/*.lua`
    /// script. A provider absent from data is uncertain, never checked:
    /// it could register when an enabled, healthy, compatible extension
    /// declared it with Lua code that could register it. A disabled,
    /// damaged or incompatible extension's providers are absent, and a
    /// Lua-registered provider needs its code, so neither registers.
    pub fn could_register(&self, provider: &str) -> bool {
        if let Some(owner) = self.extension_of.get(provider) {
            return !self.coded.contains(owner);
        }
        self.code_candidates.contains(provider)
    }

    /// The secrets the installed extensions declare, sorted, each once.
    pub fn secrets(&self) -> impl Iterator<Item = &str> {
        self.secrets_by_extension
            .values()
            .flatten()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .into_iter()
    }

    /// Adds the models `provider`'s `models()` returns: with no data file
    /// one is created with every other field default, with one only its
    /// models are replaced. Either list passes through
    /// [`leave_out_invalid`]. With no cached copy `models()` runs
    /// synchronously, but only for a provider with a credential: with none
    /// it never runs, and the provider serves its data file's models, if
    /// any. A `models()` that fails leaves no models, or
    /// the data file's, and one notice with the error's own code. A model
    /// whose addendum file is missing or outside the package leaves no
    /// models from it, with one `extension_failed` notice naming the
    /// extension. The provider is kept either way, for its signer, token
    /// and cost lookup. A provider that did not register `models` only
    /// has its handle kept: no `models()` call and no notice. Omissions
    /// and invalid declarations already reported on this registry are
    /// suppressed on later admissions (`docs/model-routing.md`, "Model
    /// discovery"). A provider named `scripted` is left out whole, handle
    /// and all, with one `extension_failed` notice naming `scripted` as
    /// reserved: the name belongs to the built-in provider.
    pub fn add_lua(
        &mut self,
        extension: &str,
        provider: &Arc<LuaProvider>,
        config: &Config,
        run: config::Runner<'_>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<Notice> {
        combine_model_invalid(
            provider.name(),
            self.add_lua_detailed(extension, provider, config, run, env),
        )
    }

    /// Adds provider models as [`Providers::add_lua`], returning each notice
    /// with a typed rejected model ID when validation left one out.
    pub fn add_lua_detailed(
        &mut self,
        extension: &str,
        provider: &Arc<LuaProvider>,
        config: &Config,
        run: config::Runner<'_>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<ProviderDiscoveryNotice> {
        self.add_lua_inner(
            extension,
            provider,
            config,
            run,
            env,
            LuaAdmission {
                home: None,
                http_status: None,
            },
        )
    }

    /// Adds a provider for key-login discovery, retaining the status of a
    /// failed `models()` callback's last `host.http` response. Other callers
    /// keep the existing [`Providers::add_lua_detailed`] result.
    #[doc(hidden)]
    pub fn add_lua_for_login(
        &mut self,
        extension: &str,
        provider: &Arc<LuaProvider>,
        config: &Config,
        run: config::Runner<'_>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> (Vec<ProviderDiscoveryNotice>, Option<u16>) {
        let mut status = None;
        let notices = self.add_lua_inner(
            extension,
            provider,
            config,
            run,
            env,
            LuaAdmission {
                home: None,
                http_status: Some(&mut status),
            },
        );
        (notices, status)
    }

    fn add_lua_inner(
        &mut self,
        extension: &str,
        provider: &Arc<LuaProvider>,
        config: &Config,
        run: config::Runner<'_>,
        env: &dyn Fn(&str) -> Option<String>,
        admission: LuaAdmission<'_>,
    ) -> Vec<ProviderDiscoveryNotice> {
        let name = provider.name().to_owned();
        if provider_disabled(config, extension, &name) || self.clashed.contains(&name) {
            return Vec::new();
        }
        if name == scripted::SCRIPTED {
            // An undeclared `scripted` fails as undeclared; a declared one
            // keeps the reserved-name notice.
            let undeclared = self
                .declared
                .get(extension)
                .is_none_or(|entries| !entries.contains_key(&name));
            if undeclared {
                let error = Error::UndeclaredProvider {
                    extension: extension.to_owned(),
                    provider: name.clone(),
                };
                return vec![ProviderDiscoveryNotice::without_model(Notice {
                    code: ErrorCode::ExtensionFailed,
                    message: error.to_string(),
                    extension: Some(extension.to_owned()),
                })];
            }
            return vec![ProviderDiscoveryNotice::without_model(reserved_scripted(
                extension,
            ))];
        }
        if let Some(owner) = self.extension_of.get(&name)
            && owner != extension
        {
            let owners = BTreeSet::from([owner.clone(), extension.to_owned()]);
            self.clear_clashed(&name);
            return provider_clash_notice(&name, &owners)
                .into_iter()
                .map(ProviderDiscoveryNotice::without_model)
                .collect();
        }
        self.lua.insert(name.clone(), Arc::clone(provider));
        // Registering through Lua is code in the loop: the provider
        // cannot be checked without running it.
        self.coded.insert(extension.to_owned());
        // A provider that registers no `models`, such as one with only
        // `cost()`, keeps its data file's models. With a cached copy the
        // cache serves and `models()` never runs, so the argument stays
        // empty.
        let arg = if provider.has_model_cache() {
            ModelsArg::default()
        } else {
            // Presence comes before any registration lookup: asking what
            // the provider registered can start its VM.
            if !provider.has_credential(config, &self.data(&name)) {
                return Vec::new();
            }
            if matches!(provider.registers("models"), Ok(false)) {
                return Vec::new();
            }
            match self.models_arg(extension, provider, config, run, env) {
                Ok(Some(arg)) => arg,
                // A declared placeholder has no host: `models()` is not
                // called, and the provider serves its data file's
                // models, which `fill_placeholders` leaves out with
                // `model_unconfigured` (`docs/model-routing.md`, "A
                // per-account host").
                Ok(None) => return Vec::new(),
                Err(error) => {
                    let code = error.code();
                    let message = error.to_string();
                    if let Error::ModelCredential { cause, .. } = error {
                        self.credential_failures.insert(name.clone(), cause);
                    }
                    // The programmatic record mirrors the notice below, as
                    // a failing `models()` does: the reload reads it from
                    // here, so the result and the notice agree.
                    self.discovery_failures.push(ExtensionFailure {
                        provider: name.clone(),
                        extension: Some(extension.to_owned()),
                        error: Failure {
                            code: code.clone(),
                            message: message.clone(),
                            retry_after_ms: None,
                            provider: None,
                        },
                    });
                    return vec![ProviderDiscoveryNotice::without_model(Notice {
                        code,
                        message,
                        extension: Some(extension.to_owned()),
                    })];
                }
            }
        };
        let mut models = match if let Some(status) = admission.http_status {
            let (models, captured_status) = provider.models_with_http_status(&arg);
            *status = captured_status;
            models
        } else {
            provider.models(&arg)
        } {
            Ok(models) => models,
            Err(e) => {
                // The programmatic record mirrors the notice below: the
                // notice path keeps working as it does now.
                self.discovery_failures.push(ExtensionFailure {
                    provider: name.clone(),
                    extension: Some(extension.to_owned()),
                    error: Failure {
                        code: e.code(),
                        message: e.to_string(),
                        retry_after_ms: None,
                        provider: None,
                    },
                });
                return vec![ProviderDiscoveryNotice::without_model(Notice {
                    code: e.code(),
                    message: e.to_string(),
                    extension: Some(extension.to_owned()),
                })];
            }
        };
        let catalog = admission.home.and_then(|home| {
            self.extension_source_dir(extension)
                .map(|dir| (home, dir, config::models_dev_enabled(config)))
        });
        let metadata = if admission.home.is_none() {
            crate::models_dev::provider_metadata(provider.dir(), &name)
        } else {
            None
        };
        let admitted = self.admit_detailed(
            &self.data(&name),
            extension,
            &mut models,
            catalog,
            metadata.as_ref(),
        );
        let combined = combine_model_invalid(&name, admitted.clone());
        let has_invalid = combined
            .iter()
            .any(|notice| notice.code == ErrorCode::ModelInvalid);
        let combined_notices = self.filter_recorded(&name, combined);
        let suppress_invalid = has_invalid
            && !combined_notices
                .iter()
                .any(|notice| notice.code == ErrorCode::ModelInvalid);
        let mut pending = combined_notices
            .iter()
            .filter(|notice| notice.code != ErrorCode::ModelInvalid)
            .cloned()
            .collect::<Vec<_>>();
        let notices = admitted
            .into_iter()
            .filter(|discovery| {
                if discovery.notice.code == ErrorCode::ModelInvalid {
                    return !suppress_invalid;
                }
                if let Some(position) = pending
                    .iter()
                    .position(|notice| notice == &discovery.notice)
                {
                    pending.swap_remove(position);
                    true
                } else {
                    false
                }
            })
            .collect::<Vec<_>>();
        // The addenda resolve against the Lua extension's package
        // directory, replacing the data file's with the final models.
        let addenda = match read_addenda(provider.dir(), &models) {
            Ok(addenda) => addenda,
            Err(error) => {
                return vec![ProviderDiscoveryNotice::without_model(Notice {
                    code: ErrorCode::ExtensionFailed,
                    message: error.to_string(),
                    extension: Some(extension.to_owned()),
                })];
            }
        };
        self.record_notices(&name, &combined_notices);
        match self.by_name.get_mut(&name) {
            Some(data) => {
                data.models = models;
                self.addenda.insert(name.clone(), addenda);
                self.extension_of.insert(name, extension.to_owned());
            }
            None => {
                self.addenda.insert(name.clone(), addenda);
                self.extension_of.insert(name.clone(), extension.to_owned());
                self.by_name.insert(
                    name.clone(),
                    ProviderData {
                        recommended: Vec::new(),
                        name,
                        models,
                        credential_from: config::CredentialFrom::Stored {
                            credential: None,
                            login: None,
                        },
                        credential_name: None,
                        headers: BTreeMap::new(),
                        placeholders: BTreeMap::new(),
                        reviewer_model: None,
                    },
                );
            }
        }
        self.invalidate_models_dev();
        notices
    }

    fn clear_clashed(&mut self, name: &str) {
        self.clashed.insert(name.to_owned());
        self.by_name.remove(name);
        self.extension_of.remove(name);
        self.addenda.remove(name);
        self.unconfigured.remove(name);
        self.credential_failures.remove(name);
        self.lua.remove(name);
        self.code_candidates.remove(name);
    }

    /// The argument `provider`'s no-cache `models()` receives: the session's
    /// key and token/header credentials, beside the host each declared
    /// placeholder holds (`docs/model-routing.md`, "Model discovery").
    /// Credential acquisition stays synchronous because this path runs only
    /// when the list is first needed. A declared placeholder with no host
    /// returns `None`, so `models()` is not called; a credential or settings
    /// file that cannot be read returns `Error::Config`, never an absent key.
    fn models_arg(
        &self,
        extension: &str,
        provider: &Arc<LuaProvider>,
        config: &Config,
        run: config::Runner<'_>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<ModelsArg>, Error> {
        let Some(mut prepared) = self.prepare_models_arg(extension, provider, config, run, env)?
        else {
            return Ok(None);
        };
        if let Some(pair) = &prepared.credential_pair {
            let (token, headers) = provider.model_credentials(pair)?;
            prepared.arg.token = Some(token);
            prepared.arg.headers = Some(headers);
        }
        Ok(Some(prepared.arg))
    }

    fn prepare_models_arg(
        &self,
        extension: &str,
        provider: &Arc<LuaProvider>,
        config: &Config,
        run: config::Runner<'_>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<PreparedModelsArg>, Error> {
        let data = self.data(provider.name());
        let credential = provider.registers("credential").unwrap_or(false);
        let (key, credential_pair) = if credential {
            let label = config.credentials().credential_label(&data);
            (None, Some(CredentialPair::for_provider(&data, label)))
        } else {
            let read = config.credentials().credential_with(
                &data,
                &config.credentials().credential_label(&data),
                run,
            )?;
            (Some(read.secret), None)
        };
        let declared = data.placeholders;
        let lookup = |name: &str| placeholders::value(config, extension, &declared, name, env);
        let Some(hosts) = placeholders::hosts(&declared, &lookup)? else {
            return Ok(None);
        };
        Ok(Some(PreparedModelsArg {
            arg: ModelsArg {
                key,
                placeholders: hosts,
                token: None,
                headers: None,
            },
            credential_pair,
        }))
    }

    /// Sets whose environment the notices of an absent placeholder variable
    /// name, as [`Providers::fill_placeholders`] fills them. A session the
    /// hub starts reads the hub's; one `fiber ask` starts in process reads
    /// its caller's (`docs/model-routing.md`, "A per-account host").
    pub fn set_placeholder_environment(&mut self, environment: Environment) {
        self.placeholder_environment = environment;
    }

    /// Fills every `{name}` in every model's `base_url` from the provider's
    /// extension's setting `name`, never the repository's file, else the
    /// environment variable `placeholders.<name>.env` names, read through
    /// `env` (`docs/model-routing.md`, "A per-account host"). A value fills
    /// only when it is a host; a model with a placeholder that has no value
    /// or a value that is not a host is removed, with one `model_unconfigured`
    /// notice. Runs once, after `load` and every `add_lua`, before a model is
    /// chosen or listed; the model cache keeps the template. An extension
    /// settings file that cannot be read is `Error::Config`.
    pub fn fill_placeholders(
        &mut self,
        config: &Config,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Vec<Notice>, Error> {
        Ok(self
            .fill_each(config, env)?
            .into_iter()
            .map(|left| left.notice)
            .collect())
    }

    /// As [`Providers::fill_placeholders`], removing and recording the same
    /// models, but grouping those whose placeholder has no value: one
    /// [`Unconfigured`] per provider and setting, ordered by provider then
    /// setting, for `fiber models` to print once each. The notices are the
    /// per-model ones for a value that is not a host, in provider and model
    /// order.
    pub fn fill_placeholders_grouped(
        &mut self,
        config: &Config,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(Vec<Notice>, Vec<Unconfigured>), Error> {
        let mut notices = Vec::new();
        let mut groups: BTreeMap<(String, String), Unconfigured> = BTreeMap::new();
        for left in self.fill_each(config, env)? {
            match left.missing {
                Some(one) => match groups.entry((one.provider.clone(), one.setting.clone())) {
                    Entry::Occupied(mut group) => group.get_mut().models.extend(one.models),
                    Entry::Vacant(group) => {
                        group.insert(one);
                    }
                },
                None => notices.push(left.notice),
            }
        }
        Ok((notices, groups.into_values().collect()))
    }

    /// The pass behind both fills: fills every model it can, removes the
    /// rest, records each removed model's id and message for `resolve`,
    /// and returns what it left out, in provider and model order.
    fn fill_each(
        &mut self,
        config: &Config,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Vec<LeftOut>, Error> {
        let mut out = Vec::new();
        let names: Vec<String> = self.by_name.keys().cloned().collect();
        for provider_name in names {
            let extension = self
                .extension_of
                .get(&provider_name)
                .cloned()
                .unwrap_or_else(|| provider_name.clone());
            let placeholders = self
                .by_name
                .get(&provider_name)
                .map(|data| data.placeholders.clone())
                .unwrap_or_default();
            let mut left_out = Vec::new();
            let environment = self.placeholder_environment;
            if let Some(data) = self.by_name.get_mut(&provider_name) {
                let login = !matches!(data.credential_from, config::CredentialFrom::Function(_));
                let mut kept = Vec::new();
                for mut model in data.models.drain(..) {
                    let template = model.base_url.clone();
                    let lookup = |name: &str| {
                        placeholders::value(config, &extension, &placeholders, name, env)
                    };
                    match placeholders::fill(&template, &lookup)? {
                        placeholders::Filled::Url(url) => {
                            model.base_url = url;
                            kept.push(model);
                        }
                        placeholders::Filled::Missing(name) => {
                            let variable = placeholders
                                .get(&name)
                                .and_then(|placeholder| placeholder.env.as_deref());
                            let notice = placeholders::unconfigured(
                                &provider_name,
                                &model.id,
                                &extension,
                                &name,
                                variable,
                                login,
                                environment,
                            );
                            left_out.push((model.id.clone(), notice.message.clone()));
                            out.push(LeftOut {
                                notice,
                                missing: Some(Unconfigured {
                                    provider: provider_name.clone(),
                                    extension: extension.clone(),
                                    setting: name.clone(),
                                    variable: variable.map(str::to_owned),
                                    login,
                                    models: vec![UnconfiguredModel {
                                        id: model.id.clone(),
                                        name: model.name.clone(),
                                    }],
                                }),
                            });
                        }
                        placeholders::Filled::NotHost { name, source } => {
                            let notice = placeholders::not_a_host(
                                &provider_name,
                                &model.id,
                                &extension,
                                &name,
                                &source,
                            );
                            left_out.push((model.id.clone(), notice.message.clone()));
                            out.push(LeftOut {
                                notice,
                                missing: None,
                            });
                        }
                    }
                }
                data.models = kept;
            }
            if !left_out.is_empty() {
                self.unconfigured.insert(provider_name, left_out);
            }
        }
        Ok(out)
    }

    /// Each declared placeholder of provider `name` with no present
    /// value: its name with its declared environment variable, in
    /// declaration order. A gap exists exactly when
    /// [`placeholders::value`] returns nothing — no setting string and
    /// no environment-variable string — regardless of validity, so a
    /// present-but-invalid value is no gap. Read through the same lookup
    /// [`Providers::fill_placeholders`] uses.
    pub fn unset_placeholders(
        &self,
        config: &Config,
        env: &dyn Fn(&str) -> Option<String>,
        name: &str,
    ) -> Result<Vec<(String, Option<String>)>, Error> {
        let data = self.data(name);
        let extension = self.extension_of(name).unwrap_or(name);
        let mut gaps = Vec::new();
        for (key, declared) in &data.placeholders {
            if placeholders::value(config, extension, &data.placeholders, key, env)?.is_none() {
                gaps.push((key.clone(), declared.env.clone()));
            }
        }
        Ok(gaps)
    }

    /// `value` stripped as [`placeholders::host`] strips it: at most one
    /// leading `https://` and one trailing `/`, then a host with an
    /// optional port. The prompt answers are validated only through here,
    /// never by widening `placeholders::host`, so the prompt and the model
    /// list can never disagree.
    pub fn validate_host(value: &str) -> Option<&str> {
        placeholders::host(value)
    }

    /// The extension that registered `name`, if a Lua extension did.
    pub fn extension_of(&self, name: &str) -> Option<&str> {
        self.extension_of.get(name).map(String::as_str)
    }

    /// The directory of the loaded candidate that registered `provider`:
    /// the pinned copy for a repository entry, the personal install
    /// otherwise. `None` when the provider's extension never loaded as a
    /// candidate, so the caller falls back to the home layout.
    pub fn provider_source_dir(&self, provider: &str) -> Option<std::path::PathBuf> {
        self.extension_of(provider)
            .and_then(|extension| self.source_dirs.get(extension))
            .cloned()
    }

    /// The loaded candidate's directory for the full extension name:
    /// the pinned copy for a repository entry, the personal install
    /// otherwise. `None` when the extension never loaded as a candidate,
    /// so the caller falls back to the home layout. Only directories the
    /// load already admitted, never a repository's working files.
    pub fn extension_source_dir(&self, extension: &str) -> Option<std::path::PathBuf> {
        self.source_dirs.get(extension).cloned()
    }

    /// The installed data of `name`: the data file's, else one naming only
    /// the provider, as [`LuaProvider::has_credential`] reads it.
    pub fn data(&self, name: &str) -> ProviderData {
        self.by_name.get(name).cloned().unwrap_or(ProviderData {
            recommended: Vec::new(),
            name: name.to_owned(),
            models: Vec::new(),
            credential_from: config::CredentialFrom::Stored {
                credential: None,
                login: None,
            },
            credential_name: None,
            headers: BTreeMap::new(),
            placeholders: BTreeMap::new(),
            reviewer_model: None,
        })
    }

    /// Adds the cached model list of `name`, with the installed data file's
    /// other fields: only when no provider is held under `name`, and never
    /// for `scripted`, which no installed package may register. The
    /// extension checked against is the first in name order whose manifest
    /// declares `name`. Whether it inserted, with the admission notices:
    /// `None` leaves the registry as it was: `scripted`, already held, or
    /// no installed extension declares `name`.
    pub fn add_cached(&mut self, name: &str, models: Vec<ModelData>) -> Option<Vec<Notice>> {
        if name == scripted::SCRIPTED || self.by_name.contains_key(name) {
            return None;
        }
        let owner = self
            .declared
            .iter()
            .find(|(_, entries)| entries.contains_key(name))
            .map(|(extension, _)| extension.clone())?;
        let mut models = models;
        let admitted = self.admit(&self.data(name), &owner, &mut models, None);
        let notices = self.suppress_recorded(name, admitted);
        let mut data = self.data(name);
        data.models = models;
        self.by_name.insert(name.to_owned(), data);
        self.extension_of.insert(name.to_owned(), owner);
        self.invalidate_models_dev();
        Some(notices)
    }

    /// Drops identical invalid or omitted notices already reported for this
    /// provider. A repeated admission reports no new notices unless it has
    /// excess entries.
    fn filter_recorded(&self, name: &str, notices: Vec<Notice>) -> Vec<Notice> {
        self.filter_recorded_detailed(
            name,
            notices
                .into_iter()
                .map(ProviderDiscoveryNotice::without_model)
                .collect(),
        )
        .into_iter()
        .map(|discovery| discovery.notice)
        .collect()
    }

    fn filter_recorded_detailed(
        &self,
        name: &str,
        notices: Vec<ProviderDiscoveryNotice>,
    ) -> Vec<ProviderDiscoveryNotice> {
        let mut pending = self.reported_notices.get(name).cloned().unwrap_or_default();
        notices
            .into_iter()
            .filter(|discovery| {
                let notice = &discovery.notice;
                if !is_reported(&notice.code) {
                    return true;
                }
                let identity = (notice.code.clone(), notice.message.clone());
                if let Some(position) = pending.iter().position(|entry| entry == &identity) {
                    pending.swap_remove(position);
                    false
                } else {
                    true
                }
            })
            .collect()
    }

    fn suppress_recorded(&mut self, name: &str, notices: Vec<Notice>) -> Vec<Notice> {
        let notices = self.filter_recorded(name, notices);
        self.record_notices(name, &notices);
        notices
    }

    fn record_notices(&mut self, name: &str, notices: &[Notice]) {
        let recorded = self.reported_notices.entry(name.to_owned()).or_default();
        recorded.extend(
            notices
                .iter()
                .map(|notice| (notice.code.clone(), notice.message.clone())),
        );
    }

    fn invalidate_models_dev(&mut self) {
        if let Some(prepared) = &mut self.models_dev {
            prepared.invalidate();
        }
    }

    /// Replaces a provider's models after enriching a refreshed list from
    /// its installed package table and the cached models.dev catalog.
    pub fn set_models_with_catalog(
        &mut self,
        home: &Path,
        enabled: bool,
        name: &str,
        models: Vec<ModelData>,
    ) -> Vec<Notice> {
        let owner = self
            .declared
            .iter()
            .find(|(_, entries)| entries.contains_key(name))
            .map(|(extension, _)| extension.clone());
        let Some(owner) = owner else {
            return self.set_models(name, models);
        };
        let dir = self
            .extension_source_dir(&owner)
            .unwrap_or_else(|| config::extensions_dir(home).join(&owner));
        let models = crate::models_dev::merge_admission(home, &dir, name, models, enabled);
        self.set_models(name, models)
    }

    /// Replaces the models held under `name` with a background refresh's
    /// joined list, inserting with default other fields when none is held:
    /// the refresh already wrote the cache file. Never for `scripted`,
    /// which no installed package may register. The extension checked
    /// against is the first in name order whose manifest declares `name`;
    /// with none, every model is left out, `name` standing in as the
    /// extension in the notice, and no owner is recorded. Repeated
    /// invalid or omitted notices are suppressed on this registry.
    pub fn set_models(&mut self, name: &str, models: Vec<ModelData>) -> Vec<Notice> {
        if name == scripted::SCRIPTED {
            return Vec::new();
        }
        let owner = self
            .declared
            .iter()
            .find(|(_, entries)| entries.contains_key(name))
            .map(|(extension, _)| extension.clone());
        let mut models = models;
        let Some(owner) = owner else {
            let mut notices = leave_out_omitted(name, name, &mut models);
            notices.extend(leave_out_invalid(name, name, &mut models));
            notices.extend(declared::leave_out_unlisted(name, name, &[], &mut models));
            return self.suppress_recorded(name, notices);
        };
        let admitted = self.admit(&self.data(name), &owner, &mut models, None);
        let notices = self.suppress_recorded(name, admitted);
        match self.by_name.get_mut(name) {
            Some(data) => data.models = models,
            None => {
                let mut data = self.data(name);
                data.models = models;
                self.by_name.insert(name.to_owned(), data);
            }
        }
        self.extension_of.insert(name.to_owned(), owner);
        self.invalidate_models_dev();
        notices
    }

    /// The Lua provider `name`, for its signer and token, if an extension
    /// registered one.
    pub fn lua(&self, name: &str) -> Option<&Arc<LuaProvider>> {
        self.lua.get(name)
    }

    /// Whether `provider` has a cached model list whose extension source is
    /// newer. A provider without a cache or a loaded Lua provider is not stale.
    pub fn source_is_newer(&self, provider: &str) -> bool {
        self.lua
            .get(provider)
            .is_some_and(|provider| provider.source_is_newer())
    }

    /// Drops every Lua provider handle and keeps the models, placeholders
    /// and addenda they supplied: a registry that names every installed
    /// model and holds no extension's VM.
    pub fn forget_lua(&mut self) {
        self.lua.clear();
    }

    /// Whether the installed inventory declares a provider, including a
    /// Lua-only provider whose VM has not started. Presentation filtering
    /// never removes this identity.
    pub fn has_installed_providers(&self) -> bool {
        !self.by_name.is_empty()
            || self
                .declared
                .values()
                .any(|providers| !providers.is_empty())
    }

    /// Keeps every installed provider named while showing only
    /// switched-on ones: a provider without a credential keeps its name,
    /// declaration and source inventory, but its models, addendum,
    /// unconfigured entries and Lua handle leave, so `fiber models` and
    /// the pickers show no models for it without claiming none are
    /// installed (`docs/model-routing.md`, "Model discovery"). Reads only the
    /// installed data, checking the process environment; never a runner,
    /// a VM or a full load. Runs before the placeholder fill, so
    /// providers without a credential never reach it: no per-model group
    /// leaks through for them. `scripted` has no credential to check and
    /// always stays. Use only on disposable presentation catalogues, never
    /// on a session's resolver inventory.
    pub fn retain_credentialed(&mut self, config: &config::Config) {
        let on: BTreeSet<_> = self.switched_on(config).collect();
        let off: Vec<_> = self
            .names()
            .filter(|name| !on.contains(name))
            .map(str::to_owned)
            .collect();
        for name in off {
            if let Some(data) = self.by_name.get_mut(&name) {
                data.models.clear();
            }
            self.addenda.remove(&name);
            self.unconfigured.remove(&name);
            self.lua.remove(&name);
        }
    }

    /// The text of the chosen model's addendum file; `None` when the model
    /// names none.
    pub fn addendum(&self, model: &Model<'_>) -> Option<&str> {
        self.addenda
            .get(model.provider.name.as_str())?
            .get(model.model.id.as_str())
            .map(String::as_str)
    }

    /// The provider installed under `name`.
    pub fn get(&self, name: &str) -> Option<&ProviderData> {
        self.by_name.get(name)
    }

    /// The session's model, in the order "Choosing the model" gives: the
    /// per-run layer first (`--model` via `per_run`, then `-c model=`),
    /// then the model a resumed session was using, then configuration's
    /// default.
    pub fn choose<'a>(
        &'a self,
        resumed: Option<&str>,
        config: &Config,
    ) -> Result<Model<'a>, Error> {
        let typed = typed_model(resumed, config).ok_or(Error::NoModel)?;
        self.resolve_named(&self.naming(), config, &typed)
    }

    /// The provider the session's model names, and why, when that provider
    /// has no models because discovery's `credential()` call failed. The
    /// session then fails with that credential failure, not as if the
    /// provider were not installed (`docs/errors.md`, "Before a session
    /// exists").
    pub fn unlisted_for_credential(
        &self,
        resumed: Option<&str>,
        config: &Config,
    ) -> Option<(ProviderData, signing::Error)> {
        let typed = typed_model(resumed, config)?;
        let (name, _) = typed.split_once('/')?;
        let cause = self.credential_failures.get(name)?;
        let data = self.data(name);
        data.models.is_empty().then(|| (data, cause.clone()))
    }

    /// A model as a person types it: the exact `provider/model`, then the
    /// same with a `:<thinking level>` suffix taken off, then a bare id that
    /// exactly one installed provider has. The configured and unconfigured
    /// models are matched together: naming one left out with
    /// `model_unconfigured` is that error, not `no_model`, and a bare id
    /// two providers share is `model_ambiguous` whatever mix they are.
    pub fn resolve(&self, typed: &str) -> Result<Model<'_>, Error> {
        let (rest, thinking) = Self::split_thinking(typed);
        let mut tries = vec![(typed, None)];
        if thinking.is_some() {
            tries.push((rest, thinking));
        }
        for (text, thinking) in &tries {
            if let Some(found) = self.exact(text, *thinking) {
                return found.into_result();
            }
        }
        for (text, thinking) in &tries {
            let matches: Vec<Found<'_>> =
                self.by_name
                    .values()
                    .filter(|provider| provider.name != scripted::SCRIPTED)
                    .flat_map(|provider| {
                        let configured = provider
                            .models
                            .iter()
                            .filter(|model| model.id == *text)
                            .map(move |model| {
                                Found::Model(Model {
                                    provider,
                                    model,
                                    thinking: *thinking,
                                })
                            });
                        let unconfigured =
                            self.unconfigured
                                .get(provider.name.as_str())
                                .map(|left_out| {
                                    left_out.iter().filter(|(id, _)| id == text).map(
                                        |(id, message)| Found::Unconfigured {
                                            reference: format!("{}/{id}", provider.name),
                                            message,
                                        },
                                    )
                                })
                                .into_iter()
                                .flatten();
                        configured.chain(unconfigured)
                    })
                    .collect();
            match matches.as_slice() {
                [] => {}
                [one] => return one.clone().into_result(),
                [..] => {
                    return Err(Error::Ambiguous {
                        id: (*text).into(),
                        matches: matches.iter().map(Found::reference).collect(),
                    });
                }
            }
        }
        let text = rest;
        Err(match text.split_once('/') {
            Some((provider, model)) if self.by_name.contains_key(provider) => Error::UnknownModel {
                provider: provider.into(),
                model: model.into(),
            },
            Some((provider, _)) => Error::ProviderMissing {
                provider: provider.into(),
            },
            None => Error::ModelMissing { id: text.into() },
        })
    }

    /// The exact `provider/model` in `text`: its configured model first,
    /// then its model left out with `model_unconfigured`.
    fn exact(&self, text: &str, thinking: Option<ThinkingLevel>) -> Option<Found<'_>> {
        let (name, id) = text.split_once('/')?;
        let provider = self.by_name.get(name)?;
        if let Some(model) = provider.models.iter().find(|m| m.id == id) {
            return Some(Found::Model(Model {
                provider,
                model,
                thinking,
            }));
        }
        let message = self
            .unconfigured
            .get(name)?
            .iter()
            .find(|(left, _)| left == id)?
            .1
            .as_str();
        Some(Found::Unconfigured {
            reference: format!("{name}/{id}"),
            message,
        })
    }
}

/// One started background refresh: the provider's name and its thread.
/// Joining is the caller's choice: a session never does, a one-shot child
/// does (`docs/model-routing.md`, "Model discovery").
pub type StartedRefresh = (String, JoinHandle<Result<Vec<ModelData>, crate::Error>>);

/// Refreshes one provider, or all providers that have a credential, with
/// or without the age check: every provider in `lua` that registered
/// `models` and has a credential, whose cached list `max_age` lets through
/// (age or newer extension source; `None` runs whatever the cache holds). One entry per provider started,
/// in `lua` order. A refresh
/// writes only the cache file and the provider's in-memory list, never this
/// `Providers`: a running session's tool definitions never change, and
/// nothing here schedules a later refresh (`docs/model-routing.md`, "Model
/// discovery").
pub fn refresh_lists(
    lua: &[Arc<LuaProvider>],
    providers: &Providers,
    config: &Config,
    max_age: Option<Duration>,
    run: config::Runner<'_>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<StartedRefresh> {
    let mut started = Vec::new();
    for provider in lua {
        if provider.fresh(max_age) {
            continue;
        }
        if !provider.has_credential(config, &providers.data(provider.name())) {
            continue;
        }
        // A declared placeholder with no host starts nothing: the same
        // read would fail `fill_placeholders`, which every caller
        // already reports (`docs/model-routing.md`, "A per-account
        // host").
        let extension = providers
            .extension_of(provider.name())
            .unwrap_or(provider.name());
        let prepared = match providers.prepare_models_arg(extension, provider, config, run, env) {
            Ok(Some(prepared)) => prepared,
            Ok(None) | Err(_) => continue,
        };
        if let Some(handle) =
            provider.refresh_with_model_credentials(max_age, prepared.arg, prepared.credential_pair)
        {
            started.push((provider.name().to_owned(), handle));
        }
    }
    started
}

#[cfg(test)]
mod models_arg_tests;
