//! Fetches and merges the advisory models.dev catalog over generated provider data.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use config::{Config, ModelData};
use contract::ErrorCode;
use contract::events::Notice;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

use crate::Providers;

#[cfg(test)]
#[path = "models_dev_tests.rs"]
mod tests;

/// The public models.dev catalog endpoint.
pub const URL: &str = "https://models.dev/api.json";
/// Environment variable that overrides the models.dev catalog endpoint.
/// Unset uses [`URL`].
pub const URL_ENV: &str = "FIBER_MODELS_DEV_URL";

fn url_from_env(read: impl FnOnce(&str) -> Option<String>, fallback: &str) -> String {
    read(URL_ENV).unwrap_or_else(|| fallback.to_owned())
}
/// A fetch operation that streams the response into a caller-owned writer.
pub type Fetch = Arc<dyn Fn(&str, &mut dyn Write) -> Result<(), String> + Send + Sync>;

/// Advisory mapping from served provider ids to models.dev catalog entries.
#[derive(Debug, Clone, Default)]
pub struct CatalogMeta {
    /// Catalog provider for ordinary table-backed entries.
    pub source: Option<String>,
    /// Fields pinned to generated values, indexed by served model id.
    pub pins: BTreeMap<String, Vec<String>>,
    /// Context window pinned for models absent from the generated list.
    pub context_window: Option<u64>,
    /// Prefix removed from vendor model ids before lookup.
    pub strip_prefix: Option<String>,
    /// Resolve vendor/model ids by their source and model segments.
    pub split_source: bool,
    /// Per-served-id catalog source overrides.
    pub source_aliases: BTreeMap<String, String>,
}

/// Build the production fetch using environment proxy settings and net limits.
pub fn live_fetch() -> Fetch {
    Arc::new(|url, writer| {
        let url = url_from_env(|name| std::env::var(name).ok(), url);
        fetch(
            &crate::prepare::agent(ureq::Proxy::try_from_env(), net::LIMITS),
            &url,
            writer,
        )
        .map_err(|error| error.to_string())
    })
}

/// Fetch response bytes from one URL using the provided HTTP agent.
pub fn fetch(agent: &ureq::Agent, url: &str, writer: &mut dyn Write) -> Result<(), ureq::Error> {
    let mut response = agent.get(url).call()?;
    let mut reader = response.body_mut().as_reader();
    std::io::copy(&mut reader, writer).map_err(ureq::Error::Io)?;
    Ok(())
}

/// Whether the catalog is enabled and missing, unreadable or older than its age bound.
pub fn should_fetch(
    home: &Path,
    enabled: bool,
    max_age: Option<Duration>,
    now: SystemTime,
) -> bool {
    if !enabled {
        return false;
    }
    match config::models_dev_age(home, now) {
        Ok(None) | Err(_) => true,
        Ok(Some(age)) => max_age.is_none_or(|max| age > max),
    }
}

/// Reads one level of a models.dev source, as served at
/// `https://models.dev/api.json`: `{"<source>": {"id": …, "models":
/// {"<id>": row}}}`. At [`Level::Source`] it keeps only the `models`
/// object, read at [`Level::Models`], which keeps the requested ids' rows;
/// the result is the flat `{"<id>": row}` the lookups index. A repeated
/// `models` key keeps the last, as a whole-document parse would.
struct ProviderVisitor<'a>(&'a BTreeSet<String>, Level);

/// Which object of a models.dev source [`ProviderVisitor`] is reading.
#[derive(Clone, Copy)]
enum Level {
    /// The source object, whose model rows sit under `models`.
    Source,
    /// The source's `models` object, keyed by model id.
    Models,
}

struct ModelsSeed<'a>(&'a BTreeSet<String>);

impl<'de> DeserializeSeed<'de> for ModelsSeed<'_> {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(ProviderVisitor(self.0, Level::Models))
    }
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}

impl<'de> Visitor<'de> for ProviderVisitor<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a provider object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut rows = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            match self.1 {
                Level::Source if key == "models" => {
                    // The models level always answers an object; a
                    // repeated `models` key replaces the earlier rows.
                    if let Value::Object(models) = map.next_value_seed(ModelsSeed(self.0))? {
                        rows = models;
                    } else {
                        rows.clear();
                    }
                }
                Level::Models if self.0.contains(&key) => {
                    rows.insert(key, map.next_value::<Value>()?);
                }
                Level::Source | Level::Models => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Value::Object(rows))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(empty_object())
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Value, E> {
        Ok(empty_object())
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Value, E> {
        Ok(empty_object())
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Value, E> {
        Ok(empty_object())
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Value, E> {
        Ok(empty_object())
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Value, E> {
        Ok(empty_object())
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
        Ok(empty_object())
    }
}
// JSON strings reach visit_str, so this visitor needs no visit_string arm.
// JSON null reaches visit_unit through deserialize_any, so this visitor needs no visit_none arm.

fn retained_rows(
    reader: impl Read,
    models: &[ModelData],
    meta: &CatalogMeta,
) -> Result<Value, serde_json::Error> {
    let requested = requested_rows(models, meta);
    project_requested(reader, &requested)
}

fn requested_rows(models: &[ModelData], meta: &CatalogMeta) -> BTreeMap<String, BTreeSet<String>> {
    models.iter().fold(BTreeMap::new(), |mut requested, model| {
        let (source, id) = resolve(&model.id, meta);
        let ids = requested.entry(source).or_default();
        ids.insert(id.to_owned());
        if let Some(alias) = canonical_catalog_id(&id) {
            ids.insert(alias.to_owned());
        }
        requested
    })
}

fn project_requested(
    reader: impl Read,
    requested: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Value, serde_json::Error> {
    struct CatalogSeed<'a>(&'a BTreeMap<String, BTreeSet<String>>);
    impl<'de> DeserializeSeed<'de> for CatalogSeed<'_> {
        type Value = Value;
        fn deserialize<D: serde::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Value, D::Error> {
            deserializer.deserialize_map(CatalogVisitor(self.0))
        }
    }
    struct CatalogVisitor<'a>(&'a BTreeMap<String, BTreeSet<String>>);
    impl<'de> Visitor<'de> for CatalogVisitor<'_> {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut rows = serde_json::Map::new();
            while let Some(source) = map.next_key::<String>()? {
                if let Some(ids) = self.0.get(&source) {
                    let value = map.next_value_seed(ProviderSeed(ids))?;
                    rows.insert(source, value);
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(Value::Object(rows))
        }
    }
    struct ProviderSeed<'a>(&'a BTreeSet<String>);
    impl<'de> DeserializeSeed<'de> for ProviderSeed<'_> {
        type Value = Value;
        fn deserialize<D: serde::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Value, D::Error> {
            deserializer.deserialize_any(ProviderVisitor(self.0, Level::Source))
        }
    }
    let mut deserializer = serde_json::Deserializer::from_reader(reader);
    let catalog = CatalogSeed(requested).deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(catalog)
}

/// A catalog projection request for one provider's model rows.
#[derive(Debug, Clone)]
pub(crate) struct ProjectionRequest {
    pub(crate) models: Vec<ModelData>,
    pub(crate) meta: CatalogMeta,
}

/// The streaming catalog rows for each request, read from one catalog pass.
#[derive(Debug, Clone)]
pub(crate) struct PreparedProjection {
    rows: Vec<Value>,
}

impl PreparedProjection {
    pub(crate) fn prepare(
        reader: impl Read,
        requests: &[ProjectionRequest],
    ) -> Result<Self, serde_json::Error> {
        let requested: Vec<_> = requests
            .iter()
            .map(|request| requested_rows(&request.models, &request.meta))
            .collect();
        let mut union = BTreeMap::<String, BTreeSet<String>>::new();
        for keys in &requested {
            for (source, ids) in keys {
                union
                    .entry(source.clone())
                    .or_default()
                    .extend(ids.iter().cloned());
            }
        }
        let union = project_requested(reader, &union)?;
        let rows = requested
            .into_iter()
            .map(|keys| {
                let mut projected = serde_json::Map::new();
                for (source, ids) in keys {
                    let Some(entries) = union.get(&source).and_then(Value::as_object) else {
                        continue;
                    };
                    let retained: serde_json::Map<String, Value> = ids
                        .into_iter()
                        .filter_map(|id| entries.get(&id).map(|value| (id, value.clone())))
                        .collect();
                    projected.insert(source, Value::Object(retained));
                }
                Value::Object(projected)
            })
            .collect();
        Ok(Self { rows })
    }

    pub(crate) fn rows(&self, index: usize) -> Option<&Value> {
        self.rows.get(index)
    }
}

/// The parsed generated rows and models.dev mapping from a provider file.
#[derive(Debug, Clone)]
pub(crate) struct ProviderMetadata {
    pub(crate) generated: Vec<ModelData>,
    pub(crate) meta: Option<CatalogMeta>,
}

impl ProviderMetadata {
    pub(crate) fn catalog_meta(&self) -> CatalogMeta {
        self.meta.clone().unwrap_or_default()
    }
}

/// One provider's prepared projection, retained for the later application pass.
#[derive(Debug, Clone)]
pub(crate) struct PreparedProvider {
    pub(crate) metadata: ProviderMetadata,
    pub(crate) rows: Value,
}

struct CatalogRequest {
    name: String,
    metadata: ProviderMetadata,
    projection_index: usize,
}

/// Whether the loader found a usable catalog projection for the application pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogVersion {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl CatalogVersion {
    fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;

        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
        }
    }

    fn current(home: &Path) -> Option<Self> {
        let path = config::models_dev_cache_file(home).ok()?;
        fs::metadata(path)
            .ok()
            .map(|metadata| Self::from_metadata(&metadata))
    }
}

pub(crate) fn catalog_version(reader: &BufReader<File>) -> Option<CatalogVersion> {
    reader
        .get_ref()
        .metadata()
        .ok()
        .map(|metadata| CatalogVersion::from_metadata(&metadata))
}

#[derive(Debug, Clone)]
pub(crate) enum PreparedApply {
    Unavailable,
    Ready {
        providers: BTreeMap<String, PreparedProvider>,
        version: Option<CatalogVersion>,
    },
}

impl PreparedApply {
    pub(crate) fn invalidate(&mut self) {
        *self = Self::Unavailable;
    }
}

fn valid_catalog(reader: impl Read) -> bool {
    validate_catalog(reader).is_ok()
}

fn validate_catalog(reader: impl Read) -> Result<(), serde_json::Error> {
    struct ObjectOnly;
    impl<'de> serde::de::Visitor<'de> for ObjectOnly {
        type Value = bool;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
            while map
                .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                .is_some()
            {}
            Ok(true)
        }
    }
    let mut deserializer = serde_json::Deserializer::from_reader(reader);
    serde::de::Deserializer::deserialize_map(&mut deserializer, ObjectOnly)?;
    deserializer.end()
}

fn with_lock(home: &Path, blocking: bool, action: impl FnOnce()) {
    let Ok(path) = config::models_dev_lock_file(home) else {
        return;
    };
    let Some(parent) = path.parent() else { return };
    if support::private_fs::create_private_dir(parent).is_err() {
        return;
    }
    let Ok(file) = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
    else {
        return;
    };
    let locked = if blocking {
        file.lock().is_ok()
    } else {
        file.try_lock().is_ok()
    };
    if locked {
        action();
    }
}

/// Refresh the catalog when due, skipping a lock held by another refresher.
pub fn refresh_if_due(
    home: &Path,
    enabled: bool,
    max_age: Option<Duration>,
    now: SystemTime,
    fetcher: &Fetch,
) {
    if !should_fetch(home, enabled, max_age, now) {
        return;
    }
    with_lock(home, false, || {
        if !should_fetch(home, enabled, max_age, now) {
            return;
        }
        refresh_to_cache(home, fetcher);
    });
}

/// Refresh the catalog for a forced read, skipping when another refresh holds the lock.
pub fn refresh_forced(home: &Path, enabled: bool, now: SystemTime, fetcher: &Fetch) {
    if !enabled {
        return;
    }
    with_lock(home, false, || {
        if should_fetch(home, enabled, None, now) {
            refresh_to_cache(home, fetcher);
        }
    });
}

fn refresh_to_cache(home: &Path, fetcher: &Fetch) {
    let Ok(cache) = config::models_dev_cache_file(home) else {
        return;
    };
    let Some(parent) = cache.parent() else { return };
    if support::private_fs::create_private_dir(parent).is_err() {
        return;
    }
    let result = support::atomic::write_atomic_stream(&cache, 0o600, |file| {
        fetcher(URL, file).map_err(std::io::Error::other)?;
        file.flush()?;
        file.seek(SeekFrom::Start(0))?;
        if valid_catalog(BufReader::new(&mut *file)) {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid models.dev catalog",
            ))
        }
    });
    // The refresh is advisory; the next due refresh retries.
    drop(result);
}

/// Start a detached refresh thread only when the catalog is due.
pub fn spawn_if_due(
    home: PathBuf,
    enabled: bool,
    max_age: Option<Duration>,
    now: SystemTime,
    fetcher: Fetch,
) -> Option<JoinHandle<()>> {
    if should_fetch(&home, enabled, max_age, now) {
        Some(
            #[allow(
                clippy::expect_used,
                reason = "preserve the pre-PR contract: spawn failure aborts exactly as std::thread::spawn did"
            )]
            std::thread::Builder::new()
                .name("models.dev".to_owned())
                .spawn(move || refresh_if_due(&home, enabled, max_age, now, &fetcher))
                .expect("spawn models.dev refresh thread"),
        )
    } else {
        None
    }
}

pub(crate) fn retain_by_name(models: Vec<ModelData>) -> Vec<ModelData> {
    retain_capable_models(models, &[], &CatalogMeta::default(), &Value::Null)
}

/// Merge the cached catalog into rows before provider admission validates them.
pub fn merge_admission(
    home: &Path,
    extension_dir: &Path,
    provider: &str,
    models: Vec<ModelData>,
    enabled: bool,
) -> Vec<ModelData> {
    let Some(metadata) = provider_metadata(extension_dir, provider) else {
        return retain_by_name(cautious(models));
    };
    let meta = metadata.catalog_meta();
    let catalog = load_catalog(home, enabled, &models, &meta);
    merge_admission_prepared(models, Some(&metadata), Some(&catalog))
}

pub(crate) fn provider_metadata(extension_dir: &Path, provider: &str) -> Option<ProviderMetadata> {
    let path = extension_dir
        .join("providers")
        .join(format!("{provider}.json"));
    let bytes = fs::read(path).ok()?;
    let file = serde_json::from_slice::<Value>(&bytes).ok()?;
    let parsed_meta = meta_of(&file);
    Some(ProviderMetadata {
        meta: parsed_meta,
        generated: generated_models(&file),
    })
}

pub(crate) fn provider_metadata_for_admission(
    generated: Vec<ModelData>,
    catalog_available: bool,
    parse: impl FnOnce() -> Option<ProviderMetadata>,
) -> Option<ProviderMetadata> {
    if catalog_available {
        parse()
    } else {
        Some(ProviderMetadata {
            generated,
            meta: None,
        })
    }
}

pub(crate) fn merge_admission_prepared(
    models: Vec<ModelData>,
    metadata: Option<&ProviderMetadata>,
    catalog: Option<&Value>,
) -> Vec<ModelData> {
    let Some(metadata) = metadata else {
        return retain_by_name(cautious(models));
    };
    let meta = metadata.catalog_meta();
    let empty = Value::Object(Default::default());
    let catalog = catalog.unwrap_or(&empty);
    retain_capable_models(
        enrich(models, &metadata.generated, &meta, catalog),
        &metadata.generated,
        &meta,
        catalog,
    )
}

fn retain_capable_models(
    models: Vec<ModelData>,
    generated: &[ModelData],
    meta: &CatalogMeta,
    catalog: &Value,
) -> Vec<ModelData> {
    models
        .into_iter()
        .filter(|model| {
            let (source, id) = resolve(&model.id, meta);
            let Some(entry) = catalog_entry(catalog, &source, &id) else {
                let generated = generated.iter().any(|known| known.id == model.id);
                return generated || !is_non_chat_model(&model.id);
            };
            let output = entry
                .get("modalities")
                .and_then(|modalities| modalities.get("output"))
                .and_then(Value::as_array);
            let calls_tools = entry.get("tool_call").and_then(Value::as_bool);
            let outputs_text =
                output.is_some_and(|output| output.iter().any(|kind| kind == "text"));
            if output.is_some() && !outputs_text || calls_tools == Some(false) {
                return false;
            }
            let complete = output.is_some() && calls_tools.is_some();
            complete || !is_non_chat_model(&model.id)
        })
        .collect()
}

const NON_CHAT_MODEL_MARKERS: &[&str] = &[
    "tts",
    "whisper",
    "transcribe",
    "realtime",
    "audio",
    "image",
    "moderation",
    "lyria",
    "deep-research",
    "nano-banana",
    "embedding",
    "embed",
    "rerank",
];

fn is_non_chat_model(id: &str) -> bool {
    if id == "sam-3.1" {
        return true;
    }
    let id = id.to_ascii_lowercase();
    NON_CHAT_MODEL_MARKERS
        .iter()
        .any(|marker| id.contains(marker))
}

fn generated_models(file: &Value) -> Vec<ModelData> {
    file.get("models")
        .cloned()
        .and_then(|models| serde_json::from_value(models).ok())
        .unwrap_or_default()
}

pub(crate) fn open_catalog(home: &Path) -> Option<BufReader<File>> {
    #[cfg(test)]
    // The open-count regression test observes the real catalog-open seam used by both loading and application.
    CATALOG_OPENS.with(|opens| opens.set(opens.get() + 1));
    config::open_models_dev(home).ok().flatten()
}

#[cfg(test)]
thread_local! {
    static CATALOG_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn load_catalog(home: &Path, enabled: bool, models: &[ModelData], meta: &CatalogMeta) -> Value {
    if !enabled {
        return Value::Object(Default::default());
    }
    open_catalog(home)
        .and_then(|file| load_catalog_reader(file, models, meta).ok())
        .unwrap_or_else(|| Value::Object(Default::default()))
}

fn load_catalog_reader(
    reader: impl Read,
    models: &[ModelData],
    meta: &CatalogMeta,
) -> Result<Value, serde_json::Error> {
    retained_rows(BufReader::new(reader), models, meta)
}

fn cautious(models: Vec<ModelData>) -> Vec<ModelData> {
    models.into_iter().map(cautious_model).collect()
}

fn cautious_model(mut model: ModelData) -> ModelData {
    model.is_new = true;
    // Only ever set: a second pass sees the values the first one filled.
    model.guessed.input |= model.input.is_empty();
    model.guessed.context_window |= model.context_window.is_none_or(|value| value == 0);
    model.guessed.max_output_tokens |= model.max_output_tokens.is_none_or(|value| value == 0);
    model.guessed.cost |= model.cost.is_none();
    if model.input.is_empty() {
        model.input = vec!["text".to_owned()];
    }
    if model.context_window.is_none_or(|value| value == 0) {
        model.context_window = Some(128_000);
    }
    if model.max_output_tokens.is_none_or(|value| value == 0) {
        model.max_output_tokens = Some(8_192);
    }
    model
}

fn enrich(
    models: Vec<ModelData>,
    generated: &[ModelData],
    meta: &CatalogMeta,
    catalog: &Value,
) -> Vec<ModelData> {
    // Added first as rows like any other, so each takes the same fields.
    let aliases = unlisted_aliases(&models, generated);
    models
        .into_iter()
        .chain(aliases)
        .map(|mut discovered| {
            let table = generated.iter().find(|known| known.id == discovered.id);
            if table.is_none()
                && let Some(window) = meta.context_window
            {
                discovered.context_window = Some(window);
            }
            let (source, id) = resolve(&discovered.id, meta);
            let fetched = catalog_entry(catalog, &source, &id);
            if table.is_none() && fetched.is_none() {
                return cautious_model(discovered);
            }
            let mut model = if let Some(table) = table {
                let mut model = table.clone();
                model.is_new = false;
                model.guessed = Default::default();
                // A discovered Some, non-empty, or true value wins; unset values keep the package value.
                model.id = discovered.id;
                model.protocol = discovered.protocol;
                model.base_url = discovered.base_url;
                if discovered.wire_model.is_some() {
                    model.wire_model = discovered.wire_model;
                }
                if discovered.name.is_some() {
                    model.name = discovered.name;
                }
                // API compatibility data adds fields without dropping static declarations.
                model.compat.extend(discovered.compat);
                if discovered.deferred_tools {
                    model.deferred_tools = true;
                }
                if !discovered.extra_body.is_empty() {
                    model.extra_body = discovered.extra_body;
                }
                if discovered.context_window.is_some_and(|value| value != 0) {
                    model.context_window = discovered.context_window;
                }
                if discovered.max_output_tokens.is_some_and(|value| value != 0) {
                    model.max_output_tokens = discovered.max_output_tokens;
                }
                if !discovered.input.is_empty() {
                    model.input = discovered.input;
                }
                if discovered.cost.is_some() {
                    model.cost = discovered.cost;
                }
                if discovered.subscription {
                    model.subscription = true;
                }
                if discovered.web_search.is_some() {
                    model.web_search = discovered.web_search;
                }
                if !discovered.thinking_levels.is_empty() {
                    model.thinking_levels = discovered.thinking_levels;
                }
                if discovered.thinking_default.is_some() {
                    model.thinking_default = discovered.thinking_default;
                }
                if discovered.prompt_addendum.is_some() {
                    model.prompt_addendum = discovered.prompt_addendum;
                }
                if discovered.omit_reason.is_some() {
                    model.omit_reason = discovered.omit_reason;
                }
                model
            } else {
                let mut model = discovered;
                model.is_new = false;
                model.guessed = Default::default();
                model
            };
            if fetched.is_some() {
                let mut row_meta = None;
                if table.is_none() && meta.context_window.is_some() {
                    let mut pinned_meta = meta.clone();
                    pinned_meta
                        .pins
                        .entry(model.id.clone())
                        .or_default()
                        .push("context_window".to_owned());
                    row_meta = Some(pinned_meta);
                }
                if let Some(merged) = merge(
                    vec![model.clone()],
                    row_meta.as_ref().unwrap_or(meta),
                    catalog,
                )
                .into_iter()
                .next()
                {
                    model = merged;
                }
            }
            model
        })
        .collect()
}

/// The generated aliases a live list leaves out although it lists one of
/// their dated snapshots (`<alias>-YYYYMMDD`): the vendor still takes them.
fn unlisted_aliases(models: &[ModelData], generated: &[ModelData]) -> Vec<ModelData> {
    let dated = |id: &str, alias: &str| {
        id.strip_prefix(alias)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|date| date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit()))
    };
    generated
        .iter()
        .filter(|alias| !models.iter().any(|model| model.id == alias.id))
        .filter_map(|alias| {
            // The alias is called as its snapshot is, under its own id and name.
            let snapshot = models.iter().find(|model| {
                dated(&model.id, &alias.id) && generated.iter().any(|known| known.id == model.id)
            })?;
            let mut model = snapshot.clone();
            model.id.clone_from(&alias.id);
            model.name.clone_from(&alias.name);
            Some(model)
        })
        .collect()
}

/// Catalog overlays and deprecated references from the installed providers.
#[derive(Debug, Default)]
pub struct Applied {
    /// Notices raised while applying the catalog.
    pub notices: Vec<Notice>,
    /// Installed references explicitly marked deprecated by the catalog.
    pub deprecated: BTreeSet<String>,
}

impl Applied {
    /// Removes deprecated models from the installed providers' lists.
    pub fn retain_listed(&self, providers: &mut Providers) -> Vec<Notice> {
        let mut notices = Vec::new();
        for name in providers.names().map(str::to_owned).collect::<Vec<_>>() {
            let mut data = providers.data(&name);
            data.models
                .retain(|model| !self.deprecated.contains(&format!("{name}/{}", model.id)));
            notices.extend(providers.set_models(&name, data.models));
        }
        notices
    }
}

/// How a provider composition reports placeholders that have no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderFill {
    /// One notice per unconfigured model.
    Individual,
    /// One grouped result per provider and setting.
    Grouped,
}

/// Inputs every provider composition shares.
pub struct ComposeInputs<'a> {
    /// Fiber home used to read the models.dev cache and extension files.
    pub home: &'a Path,
    /// The configuration snapshot shared with provider discovery.
    pub config: &'a Config,
    /// The catalog age limit used when deciding deprecation notices.
    pub max_age: Option<Duration>,
    /// The caller's clock at the start of composition.
    pub now: SystemTime,
    /// Reads a placeholder value through the caller's environment snapshot.
    pub lookup: &'a dyn Fn(&str) -> Option<String>,
    /// Whether missing placeholders are reported individually or grouped.
    pub fill: PlaceholderFill,
}

/// A model list joined by a synchronous refresh, with the model list that
/// was installed before the refresh began. The previous list supplies the
/// manifest's URL templates when the provider returned their filled forms.
pub struct RefreshedModels {
    /// The provider whose list was refreshed.
    pub provider: String,
    /// The joined list returned by `models()`.
    pub models: Vec<ModelData>,
    /// That provider's model list before the refresh started.
    pub previous: Vec<ModelData>,
}

/// The inventory and effects of one provider-composition pass.
pub struct Composition {
    /// The installed providers after refresh admission, catalog application,
    /// consumer filtering and placeholder fill.
    pub providers: Providers,
    /// The catalog application, including deprecated references.
    pub applied: Applied,
    /// Notices from admitting successfully joined model-list refreshes.
    pub refresh_notices: Vec<Notice>,
    /// Notices from the caller's filter between catalog application and fill.
    pub before_fill_notices: Vec<Notice>,
    /// Placeholder notices, including unconfigured groups in grouped mode.
    pub placeholder_notices: Vec<Notice>,
    /// Models grouped by provider and missing setting in grouped mode.
    pub unconfigured: Vec<crate::Unconfigured>,
}

/// Composes one installed provider inventory in a fixed order: admit every
/// joined refresh, apply the models.dev catalog, run the caller's
/// between-stage filter, then fill placeholders. `before_fill` keeps
/// consumer-specific credential and deprecated-model filtering in the same
/// position without duplicating the catalog/fill order.
pub fn compose(
    mut providers: Providers,
    inputs: ComposeInputs<'_>,
    refreshed: impl IntoIterator<Item = RefreshedModels>,
    before_fill: impl FnOnce(&mut Providers, &Applied) -> Vec<Notice>,
) -> Result<Composition, crate::Error> {
    let mut refresh_notices = Vec::new();
    for mut update in refreshed {
        preserve_template_urls(
            &providers,
            &update.provider,
            &update.previous,
            &mut update.models,
            inputs.config,
            inputs.lookup,
        )?;
        refresh_notices.extend(providers.set_models_with_catalog(
            inputs.home,
            config::models_dev_enabled(inputs.config),
            &update.provider,
            update.models,
        ));
    }
    let applied = apply(
        inputs.home,
        config::models_dev_enabled(inputs.config),
        inputs.max_age,
        inputs.now,
        &mut providers,
    );
    let before_fill_notices = before_fill(&mut providers, &applied);
    let (placeholder_notices, unconfigured) = match inputs.fill {
        PlaceholderFill::Individual => (
            providers.fill_placeholders(inputs.config, inputs.lookup)?,
            Vec::new(),
        ),
        PlaceholderFill::Grouped => {
            providers.fill_placeholders_grouped(inputs.config, inputs.lookup)?
        }
    };
    Ok(Composition {
        providers,
        applied,
        refresh_notices,
        before_fill_notices,
        placeholder_notices,
        unconfigured,
    })
}

/// Re-expresses a discovered URL as its declared template only when the
/// old template fills to that exact URL. This keeps a provider's manifest
/// as the admission boundary without rejecting a refreshed per-account URL.
fn preserve_template_urls(
    providers: &Providers,
    name: &str,
    previous: &[ModelData],
    refreshed: &mut [ModelData],
    config: &Config,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<(), crate::Error> {
    if !previous.iter().any(|model| model.base_url.contains('{')) {
        return Ok(());
    }
    let mut probe = providers.clone();
    probe.set_models(name, previous.to_vec());
    probe.fill_placeholders(config, lookup)?;
    let Some(filled) = probe.get(name).map(|provider| &provider.models) else {
        return Ok(());
    };
    let mappings = previous
        .iter()
        .filter(|model| model.base_url.contains('{'))
        .filter_map(|template| {
            let url = filled
                .iter()
                .find(|model| model.id == template.id)?
                .base_url
                .clone();
            Some((template.id.as_str(), url, template.base_url.as_str()))
        })
        .collect::<Vec<_>>();
    for model in refreshed {
        if let Some((_, _, template)) = mappings
            .iter()
            .find(|(id, url, _)| *id == model.id && *url == model.base_url)
        {
            model.base_url = (*template).to_owned();
        }
    }
    Ok(())
}

/// Tracks deprecated models already noticed in one session.
pub struct ModelDeprecations {
    deprecated: BTreeSet<String>,
    seen: Mutex<bool>,
}

impl ModelDeprecations {
    /// Creates an independent per-session tracker from catalog references.
    pub fn new(references: impl IntoIterator<Item = String>) -> Self {
        Self {
            deprecated: references.into_iter().collect(),
            seen: Mutex::new(false),
        }
    }

    /// Returns the session's first notice for a deprecated model reference.
    pub fn notice_for(&self, reference: &str) -> Option<Notice> {
        if !self.deprecated.contains(reference) {
            return None;
        }
        let mut seen = support::lock(&self.seen);
        if *seen {
            return None;
        }
        *seen = true;
        Some(Notice {
            code: ErrorCode::ModelDeprecated,
            message: format!("The model {reference} is deprecated."),
            extension: None,
        })
    }
}

/// Tracks the new models whose guessed limits one session process has
/// already named (`docs/model-routing.md`, "Which models exist, and what
/// Fiber knows about them").
#[derive(Debug, Default)]
pub struct ModelGuesses {
    named: Mutex<BTreeSet<String>>,
}

impl ModelGuesses {
    /// The notice for `model` under `reference`, once per new model: `None`
    /// for a known model or one already named.
    pub fn notice_for(&self, reference: &str, model: &ModelData) -> Option<Notice> {
        if !model.is_new || !support::lock(&self.named).insert(reference.to_owned()) {
            return None;
        }
        let guessed = model.guessed;
        let mut values = Vec::new();
        if let Some(window) = model.context_window.filter(|_| guessed.context_window) {
            values.push(format!("{window} tokens of context"));
        }
        if let Some(output) = model
            .max_output_tokens
            .filter(|_| guessed.max_output_tokens)
        {
            let unit = if guessed.context_window {
                ""
            } else {
                "tokens "
            };
            values.push(format!("{output} {unit}of output"));
        }
        if guessed.input {
            values.push("text input only".to_owned());
        }
        if guessed.cost {
            values.push("price unknown".to_owned());
        }
        let mut message = format!("Fiber doesn't know {reference} yet");
        if !values.is_empty() {
            message = format!("{message}, so it is guessing: {}", values.join(", "));
        }
        message.push('.');
        if model.thinking_levels.is_empty() {
            message.push_str(" No thinking levels are available.");
        }
        Some(Notice {
            code: ErrorCode::ModelGuessed,
            message,
            extension: None,
        })
    }
}

fn catalog_requests(
    home: &Path,
    providers: &Providers,
) -> (Vec<ProjectionRequest>, Vec<CatalogRequest>) {
    let mut requests = Vec::new();
    let mut pending = Vec::new();
    for name in providers.names().map(str::to_owned) {
        let base = providers
            .provider_source_dir(&name)
            .unwrap_or_else(|| home.join("providers").join(&name));
        let Some(metadata) = provider_metadata(&base, &name) else {
            continue;
        };
        let Some(meta) = metadata.meta.clone() else {
            continue;
        };
        let index = requests.len();
        requests.push(ProjectionRequest {
            models: providers.data(&name).models,
            meta,
        });
        pending.push(CatalogRequest {
            name,
            metadata,
            projection_index: index,
        });
    }
    (requests, pending)
}

fn prepare_current_projection(
    home: &Path,
    providers: &Providers,
) -> Option<(BTreeMap<String, PreparedProvider>, CatalogVersion)> {
    let reader = open_catalog(home)?;
    let version = catalog_version(&reader)?;
    let (requests, pending) = catalog_requests(home, providers);
    if requests.is_empty() {
        return Some((BTreeMap::new(), version));
    }
    let projection = PreparedProjection::prepare(reader, &requests).ok()?;
    let prepared = pending
        .into_iter()
        .map(|request| {
            Some((
                request.name,
                PreparedProvider {
                    metadata: request.metadata,
                    rows: projection.rows(request.projection_index)?.clone(),
                },
            ))
        })
        .collect::<Option<BTreeMap<String, PreparedProvider>>>()?;
    Some((prepared, version))
}

/// The number of a provider's models retained from its requested catalog source.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MatchCount {
    /// The installed provider's name.
    pub provider: String,
    /// Requested models with a catalog row.
    pub matched: usize,
    /// Models the provider requested from the catalog.
    pub total: usize,
    /// Whether the catalog listed a requested source.
    pub listed: bool,
}

impl MatchCount {
    /// The doctor warning when a listed source matched none of its models.
    pub fn warning_line(&self) -> Option<String> {
        (self.listed && self.total > 0 && self.matched == 0).then(|| {
            format!(
                "models.dev: 0 of {} {} models matched",
                self.total, self.provider
            )
        })
    }
}

fn count_matches(
    provider: &str,
    models: &[ModelData],
    meta: &CatalogMeta,
    rows: &Value,
) -> MatchCount {
    let requested = requested_rows(models, meta);
    let listed = requested.keys().any(|source| rows.get(source).is_some());
    let matched = models
        .iter()
        .filter(|model| {
            let (source, id) = resolve(&model.id, meta);
            catalog_entry(rows, &source, &id).is_some()
        })
        .count();
    MatchCount {
        provider: provider.to_owned(),
        matched,
        total: models.len(),
        listed,
    }
}

fn current_projection(
    home: &Path,
    providers: &Providers,
) -> Option<(BTreeMap<String, PreparedProvider>, CatalogVersion)> {
    match providers.models_dev.as_ref() {
        Some(PreparedApply::Ready {
            providers: prepared,
            version: Some(version),
        }) if CatalogVersion::current(home).as_ref() == Some(version) => {
            Some((prepared.clone(), version.clone()))
        }
        Some(PreparedApply::Ready { .. }) | Some(PreparedApply::Unavailable) | None => {
            prepare_current_projection(home, providers)
        }
    }
}

/// Read the current catalog match counts for providers with catalog metadata.
pub fn match_counts(home: &Path, providers: &Providers) -> Vec<MatchCount> {
    let Some((prepared, _)) = current_projection(home, providers) else {
        return Vec::new();
    };
    prepared
        .iter()
        .filter_map(|(name, provider)| {
            let meta = provider.metadata.meta.as_ref()?;
            let models = providers.data(name).models;
            Some(count_matches(name, &models, meta, &provider.rows))
        })
        .collect()
}

/// Merge cached catalog fields into installed provider rows without adding models.
pub fn apply(
    home: &Path,
    enabled: bool,
    max_age: Option<Duration>,
    now: SystemTime,
    providers: &mut Providers,
) -> Applied {
    if !enabled {
        return Applied::default();
    }
    let prepared = current_projection(home, providers);
    let Some((prepared, version)) = prepared else {
        return Applied::default();
    };
    let fresh = matches!(config::models_dev_age(home, now), Ok(Some(age)) if max_age.is_none_or(|max| age <= max));
    let names: Vec<String> = providers.names().map(str::to_owned).collect();
    let mut applied = Applied::default();
    let mut updates = Vec::new();
    for name in names {
        let Some(provider) = prepared.get(&name) else {
            continue;
        };
        let metadata = &provider.metadata;
        let projected = &provider.rows;
        let mut data = providers.data(&name);
        let Some(meta) = metadata.meta.as_ref() else {
            continue;
        };
        if fresh {
            for model in &data.models {
                let (source, id) = resolve(&model.id, meta);
                if catalog_status(projected, &source, &id) == Some("deprecated") {
                    applied.deprecated.insert(format!("{name}/{}", model.id));
                }
            }
        }
        data.models = retain_capable_models(
            enrich(data.models, &metadata.generated, meta, projected),
            &metadata.generated,
            meta,
            projected,
        );
        updates.push((name, data.models));
    }
    for (name, models) in updates {
        applied.notices.extend(providers.set_models(&name, models));
    }
    providers.models_dev = Some(PreparedApply::Ready {
        providers: prepared,
        version: Some(version),
    });
    applied
}

/// Merge fetched fields into each generated row while retaining pins and Fiber-only fields.
pub fn merge(models: Vec<ModelData>, meta: &CatalogMeta, catalog: &Value) -> Vec<ModelData> {
    models
        .into_iter()
        .map(|mut model| {
            let (source, id) = resolve(&model.id, meta);
            let Some(fetched) = catalog_entry(catalog, &source, &id) else {
                return model;
            };
            let pins = meta.pins.get(&model.id);
            if !pinned(pins, "name")
                && let Some(name) = fetched
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                model.name = Some(name.to_owned());
            }
            let limits = fetched.get("limit");
            if !pinned(pins, "context_window")
                && let Some(n) = limits
                    .and_then(|v| v.get("context"))
                    .and_then(Value::as_u64)
                    .filter(|n| *n > 0)
            {
                model.context_window = Some(n);
            }
            if !pinned(pins, "max_output_tokens")
                && let Some(n) = limits
                    .and_then(|v| v.get("output"))
                    .and_then(Value::as_u64)
                    .filter(|n| *n > 0)
            {
                model.max_output_tokens = Some(n);
            }
            if !pinned(pins, "input")
                && let Some(input) = fetched
                    .get("modalities")
                    .and_then(|v| v.get("input"))
                    .and_then(Value::as_array)
            {
                let mut kinds = Vec::new();
                if input.iter().any(|v| v == "text") {
                    kinds.push("text".to_owned());
                }
                if input.iter().any(|v| v == "image") {
                    kinds.push("image".to_owned());
                }
                if !kinds.is_empty() {
                    model.input = kinds;
                }
            }
            if !pinned(pins, "cost")
                && let Some(cost) = fetched.get("cost").and_then(converted_cost)
            {
                model.cost = Some(cost);
            }
            model
        })
        .collect()
}

/// A models.dev `cost` as Fiber's `Cost`, or None when it lists neither
/// `input` nor `output`. A missing one of the two is 0, cache prices are kept
/// only when listed, and only `context` tiers with a size are kept, each price
/// falling back to the base one, then to 0 (`docs/model-routing.md`, "Cost").
/// Twin of `xtask/src/models_dev.rs::derived_cost`.
fn converted_cost(cost: &Value) -> Option<config::Cost> {
    let input = cost.get("input");
    let output = cost.get("output");
    if input.is_none() && output.is_none() {
        return None;
    }
    let zero = Value::from(0);
    let mut base = serde_json::Map::new();
    for key in ["cache_read", "cache_write"] {
        if let Some(price) = cost.get(key) {
            base.insert(key.to_owned(), price.clone());
        }
    }
    base.insert("input".to_owned(), input.unwrap_or(&zero).clone());
    base.insert("output".to_owned(), output.unwrap_or(&zero).clone());
    let tiers: Vec<Value> = cost
        .get("tiers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tier| {
            let context = tier.get("tier")?;
            if context.get("type").and_then(Value::as_str) != Some("context") {
                return None;
            }
            let mut written = serde_json::Map::new();
            for key in ["cache_read", "cache_write", "input", "output"] {
                let price = tier.get(key).or_else(|| base.get(key)).unwrap_or(&zero);
                written.insert(key.to_owned(), price.clone());
            }
            written.insert(
                "input_tokens_above".to_owned(),
                context.get("size")?.clone(),
            );
            Some(Value::Object(written))
        })
        .collect();
    base.insert("tiers".to_owned(), Value::Array(tiers));
    serde_json::from_value(Value::Object(base)).ok()
}

fn pinned(pins: Option<&Vec<String>>, field: &str) -> bool {
    pins.is_some_and(|p| p.iter().any(|v| v == field))
}

fn resolve(id: &str, meta: &CatalogMeta) -> (String, String) {
    let (source, id) = if let Some(source) = meta.source.as_ref() {
        (source.clone(), id.to_owned())
    } else if let Some(source) = meta.source_aliases.get(id)
        && let Some(prefix) = meta.strip_prefix.as_deref()
    {
        (
            source.clone(),
            id.strip_prefix(prefix).unwrap_or(id).to_owned(),
        )
    } else if let Some(source) = meta.source_aliases.get(id) {
        if meta.split_source {
            (
                source.clone(),
                id.split_once('/').map_or(id, |(_, tail)| tail).to_owned(),
            )
        } else {
            (source.clone(), id.to_owned())
        }
    } else if meta.split_source
        && let Some((source, tail)) = id.split_once('/')
    {
        (source.to_owned(), tail.to_owned())
    } else {
        let bare = meta
            .strip_prefix
            .as_deref()
            .and_then(|prefix| id.strip_prefix(prefix))
            .unwrap_or(id);
        (String::new(), bare.to_owned())
    };
    (source, id)
}

// Prefer a source's exact discovered ID; models.dev's undated row is the fallback.
fn catalog_entry<'a>(catalog: &'a Value, source: &str, id: &str) -> Option<&'a Value> {
    let models = catalog.get(source)?;
    models
        .get(id)
        .or_else(|| canonical_catalog_id(id).and_then(|alias| models.get(alias)))
}

fn canonical_catalog_id(id: &str) -> Option<&str> {
    let suffix_start = id.len().checked_sub(11)?;
    let base = id.get(..suffix_start)?;
    let suffix = id.get(suffix_start..)?;
    let bytes = suffix.as_bytes();
    (bytes.first() == Some(&b'-')
        && bytes.get(5) == Some(&b'-')
        && bytes.get(8) == Some(&b'-')
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 0 | 5 | 8) || byte.is_ascii_digit()))
    .then_some(base)
}

// A deprecated undated row applies to dated snapshots, even when a snapshot has its own row.
fn catalog_status<'a>(catalog: &'a Value, source: &str, id: &str) -> Option<&'a str> {
    let entry = catalog_entry(catalog, source, id)?;
    let status = status_of(entry);
    if status == Some("deprecated") {
        return status;
    }
    if catalog.get(source)?.get(id).is_some() {
        return canonical_catalog_id(id)
            .and_then(|base| catalog.get(source).and_then(|models| models.get(base)))
            .and_then(status_of)
            .filter(|status| *status == "deprecated")
            .or(status);
    }
    status
}

fn status_of(entry: &Value) -> Option<&str> {
    entry.get("status").and_then(Value::as_str)
}

/// Parse provider metadata tolerantly; malformed or absent metadata has no overlay.
pub fn meta_of(file: &Value) -> Option<CatalogMeta> {
    let value = file.get("models_dev")?.as_object()?;
    let strings = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default()
    };
    let pins = value
        .get("pins")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| {
                    v.as_array().map(|a| {
                        (
                            k.clone(),
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect(),
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(CatalogMeta {
        source: value
            .get("source")
            .and_then(Value::as_str)
            .map(str::to_owned),
        pins,
        context_window: value.get("context_window").and_then(Value::as_u64),
        strip_prefix: value
            .get("strip_prefix")
            .and_then(Value::as_str)
            .map(str::to_owned),
        split_source: value
            .get("split_source")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        source_aliases: strings("source_aliases"),
    })
}
