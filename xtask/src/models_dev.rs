//! `cargo xtask models-dev`: regenerates the `models` lists of the
//! first-party provider files from models.dev, keeping every Fiber-only
//! field in the per-package table (`docs/model-routing.md`, "What a
//! provider extension declares").

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Map, Value};

use crate::models_dev_table::{PACKAGES, Package, ProtocolRule};

/// The models.dev catalog the generator reads when `--from` is absent.
const MODELS_DEV_URL: &str = "https://models.dev/api.json";
/// The checked-in, trimmed models.dev catalog: the drift test's input.
const SNAPSHOT: &str = "xtask/tests/models-dev.json";

/// One file the generator writes: its path from the repository root, its
/// full text, and how many models it lists.
pub(crate) struct Output {
    /// The file's path from the repository root.
    pub(crate) path: &'static str,
    /// The file's full text, pretty JSON plus a trailing newline.
    pub(crate) text: String,
    /// How many models the file lists.
    pub(crate) models: usize,
}

/// Every package's file from a catalog, with one line per left-out model.
pub(crate) type Generated = (Vec<Output>, Vec<String>);

/// Existing per-model fields used when models.dev has no value for them,
/// keyed by provider path and then model id.
type ExistingModels = BTreeMap<String, BTreeMap<String, Map<String, Value>>>;

/// The model keys `generate` reads, kept verbatim.
const MODEL_KEYS: [&str; 8] = [
    "cost",
    "limit",
    "modalities",
    "name",
    "provider",
    "reasoning_options",
    "status",
    "tool_call",
];

/// `value` with only `keys` kept, verbatim.
fn keep_keys(value: &Value, keys: &[&str]) -> Map<String, Value> {
    let mut kept = Map::new();
    for key in keys {
        if let Some(field) = value.get(*key) {
            kept.insert((*key).to_owned(), field.clone());
        }
    }
    kept
}

/// A cost tier with only the fields `generate` reads.
fn trim_tier(tier: &Value) -> Value {
    let mut kept = keep_keys(tier, &["cache_read", "cache_write", "input", "output"]);
    if let Some(detail) = tier.get("tier") {
        kept.insert(
            "tier".to_owned(),
            Value::Object(keep_keys(detail, &["size", "type"])),
        );
    }
    Value::Object(kept)
}

/// A `cost` object with only the fields `generate` reads.
fn trim_cost(cost: &Value) -> Value {
    let mut kept = keep_keys(cost, &["cache_read", "cache_write", "input", "output"]);
    if let Some(tiers) = cost.get("tiers").and_then(Value::as_array) {
        kept.insert(
            "tiers".to_owned(),
            Value::Array(tiers.iter().map(trim_tier).collect()),
        );
    }
    Value::Object(kept)
}

/// A source model with only the fields `generate` reads, kept verbatim.
fn trim_model(model: &Value) -> Value {
    let mut kept = Map::new();
    for key in MODEL_KEYS {
        if let Some(field) = model.get(key) {
            let trimmed = match key {
                "cost" => trim_cost(field),
                "limit" => Value::Object(keep_keys(field, &["context", "output"])),
                "modalities" => Value::Object(keep_keys(field, &["input", "output"])),
                "provider" => Value::Object(keep_keys(field, &["npm"])),
                _ => field.clone(),
            };
            kept.insert(key.to_owned(), trimmed);
        }
    }
    Value::Object(kept)
}

/// Each package's source key and, per model, only the fields `generate`
/// reads.
/// Err when a source key is missing or not an object.
pub(crate) fn trim(catalog: &Value) -> Result<Value, String> {
    let mut trimmed = Map::new();
    for package in &PACKAGES {
        let source = package.source;
        let provider = catalog
            .get(source)
            .and_then(Value::as_object)
            .ok_or_else(|| format!("models.dev has no `{source}` provider"))?;
        let models = match provider.get("models") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(models)) => models.clone(),
            Some(_) => return Err(format!("models.dev has no `{source}` provider")),
        };
        let mut kept = Map::new();
        for (id, model) in &models {
            kept.insert(id.clone(), trim_model(model));
        }
        let mut provider = Map::new();
        provider.insert("models".to_owned(), Value::Object(kept));
        trimmed.insert(source.to_owned(), Value::Object(provider));
    }
    Ok(Value::Object(trimmed))
}

/// Whether a source model calls tools and outputs text, as pi keeps them:
/// `tool_call` must be exactly true, and `modalities.output` must list
/// `"text"`, with an absent `modalities` counting as no text.
fn callable(model: &Value) -> bool {
    model.get("tool_call").and_then(Value::as_bool) == Some(true)
        && model
            .get("modalities")
            .and_then(|modalities| modalities.get("output"))
            .and_then(Value::as_array)
            .is_some_and(|output| output.iter().any(|kind| kind.as_str() == Some("text")))
}

/// Whether a deprecated source model is left out of this package.
fn deprecated(package: &Package, model: &Value) -> bool {
    package.drop_deprecated && model.get("status").and_then(Value::as_str) == Some("deprecated")
}

/// The protocol models.dev's `provider.npm` field maps to, as pi maps it.
fn npm_protocol(model: &Value) -> &'static str {
    match model
        .get("provider")
        .and_then(|provider| provider.get("npm"))
        .and_then(Value::as_str)
    {
        Some("@ai-sdk/openai") => "openai-responses",
        Some("@ai-sdk/anthropic") => "anthropic-messages",
        Some("@ai-sdk/google") => "google-generative-ai",
        Some(_) | None => "openai-completions",
    }
}

/// The major version after `gemini-`, if the id names one.
fn gemini_major(id: &str) -> Option<u64> {
    id.strip_prefix("gemini-").and_then(|rest| {
        rest.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u64>()
            .ok()
    })
}

/// Whether a model is left out by the Gemini rule: on
/// `google-generative-ai`, a `gemini-<N>...` id with N below 3 stays out,
/// while an id with no major version, such as `gemini-flash-latest`, stays.
fn pre3_gemini(protocol: &str, id: &str) -> bool {
    protocol == "google-generative-ai" && gemini_major(id).is_some_and(|major| major < 3)
}

/// The model's protocol: the package rule, replaced by its override.
fn protocol_of(package: &Package, model: &Value, id: &str) -> &'static str {
    let ruled = match package.protocol {
        ProtocolRule::Fixed(protocol) => protocol,
        ProtocolRule::ByNpm => npm_protocol(model),
    };
    package
        .protocol_overrides
        .iter()
        .find(|entry| entry.0 == id)
        .map_or(ruled, |entry| entry.1)
}

/// Whether the model's input lists an image.
fn has_image(model: &Value) -> bool {
    model
        .get("modalities")
        .and_then(|modalities| modalities.get("input"))
        .and_then(Value::as_array)
        .is_some_and(|input| input.iter().any(|kind| kind.as_str() == Some("image")))
}

/// One cost rate: the tier's, falling back to the base rate, then to 0.
fn rate(tier: &Value, base: &Map<String, Value>, key: &str) -> Value {
    tier.get(key)
        .or_else(|| base.get(key))
        .cloned()
        .unwrap_or(Value::from(0))
}

/// A context tier as written: the tier's rates over the base ones, with
/// the size as `input_tokens_above`.
fn write_tier(tier: &Value, base: &Map<String, Value>, size: Value) -> Value {
    let mut written = Map::new();
    for key in ["cache_read", "cache_write", "input", "output"] {
        written.insert(key.to_owned(), rate(tier, base, key));
    }
    written.insert("input_tokens_above".to_owned(), size);
    Value::Object(written)
}

/// A model's derived `cost`, copying models.dev's numbers as they are
/// spelled. None when neither `cost.input` nor `cost.output` is present;
/// a missing one of the two is 0, cache prices are written only when
/// listed, and only `context` tiers with a size are kept.
fn derived_cost(model: &Value) -> Option<Value> {
    let cost = model.get("cost")?;
    let input = cost.get("input").cloned();
    let output = cost.get("output").cloned();
    if input.is_none() && output.is_none() {
        return None;
    }
    let mut derived = Map::new();
    for key in ["cache_read", "cache_write"] {
        if let Some(price) = cost.get(key) {
            derived.insert(key.to_owned(), price.clone());
        }
    }
    derived.insert("input".to_owned(), input.unwrap_or(Value::from(0)));
    derived.insert("output".to_owned(), output.unwrap_or(Value::from(0)));
    if let Some(tiers) = cost.get("tiers").and_then(Value::as_array) {
        let mut written = Vec::new();
        for tier in tiers {
            let context = tier.get("tier");
            let is_context = context
                .and_then(|tier| tier.get("type"))
                .and_then(Value::as_str)
                == Some("context");
            if !is_context || context.and_then(|tier| tier.get("size")).is_none() {
                continue;
            }
            let size = context
                .and_then(|tier| tier.get("size"))
                .cloned()
                .unwrap_or(Value::from(0));
            written.push(write_tier(tier, &derived, size));
        }
        if !written.is_empty() {
            derived.insert("tiers".to_owned(), Value::Array(written));
        }
    }
    Some(Value::Object(derived))
}

/// A table layer parsed as an object; Err naming the package when it is
/// not one.
fn layer(package: &Package, text: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(layer)) => Ok(layer),
        _ => Err(format!(
            "{}: a table layer is not a JSON object",
            stem(package)
        )),
    }
}

/// The file stem of the package's path: `opencode-zen` of
/// `providers/opencode/providers/opencode-zen.json`.
fn stem(package: &Package) -> &str {
    let file = package.path.rsplit('/').next().unwrap_or(package.path);
    file.strip_suffix(".json").unwrap_or(file)
}

/// Why a source model is left out, if it is: the filter, the skip list,
/// the Gemini rule or a missing context window, in that order.
fn leave_out_line(
    package: &Package,
    protocol: &str,
    id: &str,
    model: &Value,
    existing: Option<&Map<String, Value>>,
) -> Option<String> {
    if !callable(model) {
        return Some(format!(
            "models-dev: {}/{id} does not call tools with text output in models.dev; left out",
            stem(package)
        ));
    }
    if deprecated(package, model) {
        return Some(format!(
            "models-dev: {}/{id} is deprecated in models.dev; left out",
            stem(package)
        ));
    }
    if package.skip.contains(&id) {
        return Some(format!(
            "models-dev: {}/{id} is skipped by its package table; left out",
            stem(package)
        ));
    }
    if pre3_gemini(protocol, id) {
        return Some(format!(
            "models-dev: {}/{id} is a pre-3 Gemini model; left out",
            stem(package)
        ));
    }
    let context = model
        .get("limit")
        .and_then(|limit| limit.get("context"))
        .and_then(Value::as_u64)
        .filter(|context| *context > 0);
    if context.is_none() && !existing.is_some_and(|fields| fields.contains_key("context_window")) {
        Some(format!(
            "models-dev: {}/{id} has no context window in models.dev; left out",
            stem(package)
        ))
    } else {
        None
    }
}

/// Whether the package is a gateway (`opencode-go`, `opencode-zen`):
/// its models inherit a vendor package's thinking row by exact model id.
fn is_gateway(package: &Package) -> bool {
    package.path.ends_with("opencode-go.json") || package.path.ends_with("opencode-zen.json")
}

/// Whether the package is a direct vendor (`anthropic`, `openai`,
/// `gemini`, `muse`) whose thinking rows a gateway inherits: the
/// subscription-specific `codex` rows carry Codex-backend defaults that do
/// not hold on a gateway route, so they never apply there.
fn is_thinking_vendor(package: &Package) -> bool {
    ["anthropic.json", "gemini.json", "openai.json", "muse.json"]
        .iter()
        .any(|file| package.path.ends_with(file))
}

/// The thinking row for `id`: the package's own row, else a direct-vendor
/// package's row naming the same id exactly, on a gateway package only. A
/// gateway's own row beats the vendor's row for the same id.
fn thinking_row<'a>(
    packages: &'a [Package],
    package: &'a Package,
    id: &str,
) -> Option<(&'a [&'a str], Option<&'a str>)> {
    if let Some(entry) = package.thinking.iter().find(|entry| entry.0 == id) {
        return Some((entry.1, entry.2));
    }
    if !is_gateway(package) {
        return None;
    }
    packages
        .iter()
        .filter(|vendor| is_thinking_vendor(vendor))
        .find_map(|vendor| {
            vendor
                .thinking
                .iter()
                .find(|entry| entry.0 == id)
                .map(|entry| (entry.1, entry.2))
        })
}

/// The thinking levels a model's `reasoning_options` advertise, in
/// vocabulary order, or None when models.dev gives it no list. `effort`
/// values are the levels, with `none` as `off`; a `toggle` beside `effort`
/// adds `off`; anything else advertises no level. An effort value outside
/// the vocabulary is dropped with a line in `notes`.
fn catalog_levels(
    package: &Package,
    id: &str,
    model: &Value,
    notes: &mut Vec<String>,
) -> Option<Vec<&'static str>> {
    let options = model.get("reasoning_options").and_then(Value::as_array)?;
    let has = |kind: &str| {
        options
            .iter()
            .any(|option| option.get("type").and_then(Value::as_str) == Some(kind))
    };
    let mut named = BTreeSet::new();
    let values = options
        .iter()
        .filter(|option| option.get("type").and_then(Value::as_str) == Some("effort"))
        .filter_map(|option| option.get("values").and_then(Value::as_array))
        .flatten();
    for value in values {
        let level = match value.as_str() {
            Some("none") => Some("off"),
            other => other,
        };
        match THINKING_VOCABULARY
            .iter()
            .find(|name| Some(**name) == level)
        {
            Some(name) => {
                named.insert(*name);
            }
            None => notes.push(format!(
                "models-dev: {}/{id} effort value {value} is not a thinking level; dropped",
                stem(package)
            )),
        }
    }
    if has("effort") && has("toggle") {
        named.insert("off");
    }
    Some(
        THINKING_VOCABULARY
            .into_iter()
            .filter(|name| named.contains(name))
            .collect(),
    )
}

/// The generated Databricks thinking module, from the repository root:
/// `cargo xtask models-dev` writes it beside the provider files.
pub(crate) const DATABRICKS_THINKING: &str = "providers/databricks/thinking.lua";

/// The match key of a Databricks service or catalog name, mirroring Lua
/// `model_key` in `providers/databricks/providers/databricks.lua`:
/// lower-cased, each vendor prefix stripped once in order, the part after
/// the last `/`, runs outside `a-z0-9` as one `-`, one trailing `-maas`,
/// `-preview` or `-it` dropped, and one leading and trailing `-` trimmed.
pub(crate) fn databricks_model_key(raw: &str) -> String {
    let mut value = raw.to_ascii_lowercase();
    for prefix in [
        "model-services/system.ai.",
        "system.ai.",
        "databricks-",
        "fw-",
        "meta-",
    ] {
        if let Some(rest) = value.strip_prefix(prefix) {
            value = rest.to_owned();
        }
    }
    for group in [
        ["global.", "us.", "eu.", "apac."].as_slice(),
        ["xai.", "anthropic.", "openai.", "google."].as_slice(),
    ] {
        for prefix in group {
            if let Some(rest) = value.strip_prefix(prefix) {
                value = rest.to_owned();
                break;
            }
        }
    }
    if let Some(tail) = value.rsplit('/').next() {
        value = tail.to_owned();
    }
    let mut squashed = String::with_capacity(value.len());
    let mut gap = false;
    for byte in value.bytes() {
        if byte.is_ascii_lowercase() || byte.is_ascii_digit() {
            squashed.push(byte as char);
            gap = false;
        } else if !gap {
            squashed.push('-');
            gap = true;
        }
    }
    if let Some(cut) = squashed.rfind('-') {
        let stem = &squashed[cut + 1..];
        if !stem.is_empty()
            && stem.bytes().all(|byte| byte.is_ascii_alphabetic())
            && matches!(stem, "maas" | "preview" | "it")
        {
            squashed.truncate(cut);
        }
    }
    let trimmed = squashed.strip_prefix('-').unwrap_or(&squashed);
    trimmed.strip_suffix('-').unwrap_or(trimmed).to_owned()
}

/// One row of the Databricks thinking table: the match key with its
/// vendor levels and default.
struct ThinkingRow<'a> {
    /// The vendor model id the row comes from, naming the source.
    id: &'a str,
    /// The vendor row's levels, in vocabulary order.
    levels: &'a [&'a str],
    /// The vendor row's default, if it names one.
    default: Option<&'a str>,
}

/// Every thinking level name a table may use, in vocabulary order
/// (`xtask/src/models_dev_table.rs:51`).
const THINKING_VOCABULARY: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// The hand-maintained Databricks thinking overlay, from the repository
/// root: compiled in, never read at run time.
const DATABRICKS_THINKING_OVERLAY: &str = "providers/databricks/thinking-overlay.json";

/// One validated overlay row: the file key with its levels and default.
pub(crate) struct OverlayRow {
    /// The file key, naming the row in errors.
    key: String,
    /// The row's levels, in vocabulary order.
    levels: Vec<&'static str>,
    /// The row's default, when it names one.
    default: Option<&'static str>,
}

/// Parses overlay `text` from `source`: each row holds `levels` and an
/// optional `default`. Every level is a vocabulary name, a default sits
/// inside its levels, and each key normalizes with `databricks_model_key`.
/// A row may name no levels only when it names no default: an empty row
/// carrying a `default` fails as a default outside its levels.
/// A normalized-key collision keeps the
/// first row when both rows match and fails naming both file keys when
/// they differ; a `gpt-5` or `gpt-5-*` key fails, as those rows keep the
/// openai package's. A syntax error has no key to name, so it reports
/// the file and the parse location instead.
fn parse_thinking_overlay(source: &str, text: &str) -> Result<Vec<OverlayRow>, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("databricks thinking overlay {source}: {error}"))?;
    let Some(rows) = value.as_object() else {
        return Err(format!(
            "databricks thinking overlay {source}: top level must be an object"
        ));
    };
    let mut overlay = Vec::new();
    let mut seen: std::collections::BTreeMap<String, (String, Vec<&str>, Option<&str>)> =
        std::collections::BTreeMap::new();
    for (raw, row) in rows {
        let key = databricks_model_key(raw);
        if key == "gpt-5" || key.starts_with("gpt-5-") {
            return Err(format!(
                "databricks thinking overlay: `{raw}` names a gpt-5.x model, which keeps the openai package's row"
            ));
        }
        let Some(levels) = row.get("levels").and_then(Value::as_array) else {
            return Err(format!(
                "databricks thinking overlay: `{raw}` names no levels array"
            ));
        };
        let mut kept: Vec<&'static str> = Vec::with_capacity(levels.len());
        for level in levels {
            let Some(level) = level.as_str() else {
                return Err(format!(
                    "databricks thinking overlay: `{raw}` names a level that is no string"
                ));
            };
            let Some(canonical) = THINKING_VOCABULARY.iter().find(|name| **name == level) else {
                return Err(format!(
                    "databricks thinking overlay: `{raw}` names unknown level `{level}`"
                ));
            };
            kept.push(canonical);
        }
        let default = match row.get("default") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let Some(default) = value.as_str() else {
                    return Err(format!(
                        "databricks thinking overlay: `{raw}` names a default that is no string"
                    ));
                };
                let Some(canonical) = kept.iter().find(|name| **name == default) else {
                    return Err(format!(
                        "databricks thinking overlay: `{raw}` names default `{default}` outside its levels"
                    ));
                };
                Some(*canonical)
            }
        };
        if let Some((first, first_levels, first_default)) = seen.get(&key) {
            if *first_levels != kept || *first_default != default {
                return Err(format!(
                    "databricks thinking overlay: `{first}` and `{raw}` share a match key with differing thinking rows"
                ));
            }
            continue;
        }
        seen.insert(key, (raw.clone(), kept.clone(), default));
        overlay.push(OverlayRow {
            key: raw.clone(),
            levels: kept,
            default,
        });
    }
    Ok(overlay)
}

/// The `thinking.lua` module for the databricks package from `packages`'
/// thinking rows: one row per match key (`databricks_model_key`) of the
/// four thinking-vendor packages (`is_thinking_vendor`), so a discovered
/// model takes the row of the vendor model it serves. `codex` rows never
/// feed it, as their defaults do not hold on a gateway route. Keys are
/// sorted for stable bytes. A key two ids share with differing rows is
/// an error naming both ids, as silent wrong levels would be worse.
pub(crate) fn databricks_thinking(packages: &[Package]) -> Result<Output, String> {
    let overlay = parse_thinking_overlay(
        DATABRICKS_THINKING_OVERLAY,
        include_str!("../../providers/databricks/thinking-overlay.json"),
    )?;
    merge_databricks_thinking(packages, &overlay)
}

/// `databricks_thinking` over `packages` with `overlay` applied after the
/// vendor-vs-vendor check: the overlay wins on a shared key, with no
/// error. Unit tests call this directly with an explicit overlay, so no
/// vendor-behavior test pins the compiled-in rows.
pub(crate) fn merge_databricks_thinking(
    packages: &[Package],
    overlay: &[OverlayRow],
) -> Result<Output, String> {
    let mut rows: std::collections::BTreeMap<String, ThinkingRow<'_>> =
        std::collections::BTreeMap::new();
    for package in packages
        .iter()
        .filter(|package| is_thinking_vendor(package))
    {
        for (id, levels, default) in package.thinking {
            let key = databricks_model_key(id);
            if let Some(kept) = rows.get(&key) {
                if kept.levels != *levels || kept.default != *default {
                    return Err(format!(
                        "databricks thinking: `{}` and `{id}` share a match key with differing thinking rows",
                        kept.id
                    ));
                }
                continue;
            }
            rows.insert(
                key,
                ThinkingRow {
                    id,
                    levels,
                    default: *default,
                },
            );
        }
    }
    for row in overlay {
        rows.insert(
            databricks_model_key(&row.key),
            ThinkingRow {
                id: row.key.as_str(),
                levels: &row.levels,
                default: row.default,
            },
        );
    }
    let mut text = String::from(
        "-- Never hand-edit: `cargo xtask models-dev` regenerates this module\n\
         -- from the thinking rows of the `anthropic`, `gemini`, `openai`\n\
         -- and `muse` packages (`docs/model-routing.md`, \"What a provider\n\
         -- extension declares\"), overlaid by\n\
         -- `providers/databricks/thinking-overlay.json`, which wins on a\n\
         -- shared key. A discovered `databricks` model takes the row its\n\
         -- bare service name's match key names; a service with no row keeps\n\
         -- no levels.\n\
         return {\n",
    );
    for (key, row) in &rows {
        let mut levels = String::new();
        for level in row.levels {
            if !levels.is_empty() {
                levels.push_str(", ");
            }
            levels.push_str(&format!("\"{level}\""));
        }
        text.push_str(&format!("  [\"{key}\"] = {{ levels = {{ {levels} }}"));
        if let Some(default) = row.default {
            text.push_str(&format!(", default = \"{default}\""));
        }
        text.push_str(" },\n");
    }
    text.push_str("}\n");
    Ok(Output {
        path: DATABRICKS_THINKING,
        text,
        models: rows.len(),
    })
}

/// One generated model: its derived fields, then the table layers, with a
/// later key replacing an earlier one. A gateway model's thinking levels come
/// from its own row, a direct vendor's row, models.dev's `reasoning_options`,
/// then the checked-in provider file, and are empty when none names any.
/// `None` means a new gateway `-free` model with no row, which stays out.
fn generate_model(
    packages: &[Package],
    package: &Package,
    protocol: &'static str,
    id: &str,
    model: &Value,
    existing: Option<&Map<String, Value>>,
    notes: &mut Vec<String>,
) -> Result<Option<Map<String, Value>>, String> {
    let mut generated = Map::new();
    generated.insert("base_url".to_owned(), Value::from(package.base_url));
    let context = model
        .get("limit")
        .and_then(|limit| limit.get("context"))
        .and_then(Value::as_u64)
        .filter(|context| *context > 0)
        .map(Value::from)
        .or_else(|| {
            existing
                .and_then(|fields| fields.get("context_window"))
                .cloned()
        })
        .unwrap_or(Value::from(0));
    generated.insert("context_window".to_owned(), context);
    if let Some(cost) =
        derived_cost(model).or_else(|| existing.and_then(|fields| fields.get("cost")).cloned())
    {
        generated.insert("cost".to_owned(), cost);
    }
    generated.insert("id".to_owned(), Value::from(id));
    let input: Vec<Value> = if has_image(model) {
        vec![Value::from("text"), Value::from("image")]
    } else {
        vec![Value::from("text")]
    };
    generated.insert("input".to_owned(), Value::Array(input));
    if let Some(output) = model
        .get("limit")
        .and_then(|limit| limit.get("output"))
        .and_then(Value::as_u64)
        .filter(|output| *output > 0)
        .map(Value::from)
        .or_else(|| {
            existing
                .and_then(|fields| fields.get("max_output_tokens"))
                .cloned()
        })
    {
        generated.insert("max_output_tokens".to_owned(), output);
    }
    if let Some(name) = model
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    {
        generated.insert("name".to_owned(), Value::from(name));
    }
    generated.insert("protocol".to_owned(), Value::from(protocol));
    let by_protocol = package
        .by_protocol
        .iter()
        .find(|entry| entry.0 == protocol)
        .map(|entry| entry.1);
    let by_model = package
        .by_model
        .iter()
        .find(|entry| entry.0 == id)
        .map(|entry| entry.1);
    for text in [Some(package.every_model), by_protocol, by_model]
        .into_iter()
        .flatten()
    {
        for (key, value) in layer(package, text)? {
            generated.insert(key, value);
        }
    }
    let kept = existing.and_then(|fields| fields.get("thinking_levels"));
    let row = thinking_row(packages, package, id);
    // Free models are served for OpenCode's own harness (owner, #5103), so
    // a new one waits for a row.
    if row.is_none() && kept.is_none() && is_gateway(package) && id.ends_with("-free") {
        return Ok(None);
    }
    let advertised = if row.is_none() && is_gateway(package) {
        catalog_levels(package, id, model, notes)
    } else {
        None
    };
    if let Some((levels, default)) = row {
        generated.insert("thinking_levels".to_owned(), Value::from(levels));
        if let Some(default) = default {
            generated.insert("thinking_default".to_owned(), Value::from(default));
        }
    } else if let Some(levels) = advertised {
        generated.insert("thinking_levels".to_owned(), Value::from(levels));
    } else if let Some(levels) = kept {
        generated.insert("thinking_levels".to_owned(), levels.clone());
        if let Some(default) = existing.and_then(|fields| fields.get("thinking_default")) {
            generated.insert("thinking_default".to_owned(), default.clone());
        }
    } else if is_gateway(package) {
        generated.insert("thinking_levels".to_owned(), Value::Array(Vec::new()));
    }
    Ok(Some(generated))
}

/// Whether `id` names a catalog model left out specifically for deprecation.
fn reference_was_deprecated(package: &Package, id: &str, models: &Map<String, Value>) -> bool {
    package.drop_deprecated
        && models
            .get(id)
            .is_some_and(|model| deprecated(package, model))
}

/// Record a table reference omitted because its source model is deprecated.
fn note_deprecated_reference(
    package: &Package,
    id: &str,
    category: &str,
    models: &Map<String, Value>,
    left_out: &mut Vec<String>,
) -> bool {
    if !reference_was_deprecated(package, id, models) {
        return false;
    }
    left_out.push(format!(
        "models-dev: {}/{id} {category} entry skipped because the model is deprecated",
        stem(package)
    ));
    true
}

/// Every package's file from `catalog` (full or trimmed), plus one line
/// per left-out model. Models are sorted by id, keys are sorted, and
/// numbers keep models.dev's spelling.
pub(crate) fn generate(catalog: &Value, packages: &[Package]) -> Result<Generated, String> {
    generate_with_existing(catalog, packages, &BTreeMap::new())
}

/// `generate` with the checked-in provider fields supplied by the caller.
/// Unit tests pass an explicit map; `run` reads it before writing outputs.
fn generate_with_existing(
    catalog: &Value,
    packages: &[Package],
    existing_models: &ExistingModels,
) -> Result<Generated, String> {
    let mut outputs = Vec::new();
    let mut left_out = Vec::new();
    for package in packages {
        let source = package.source;
        let provider = catalog
            .get(source)
            .and_then(Value::as_object)
            .ok_or_else(|| format!("models.dev has no `{source}` provider"))?;
        let models = match provider.get("models") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(models)) => models.clone(),
            Some(_) => return Err(format!("models.dev has no `{source}` provider")),
        };
        let mut ids: Vec<&String> = models.keys().collect();
        ids.sort();
        let mut generated: Vec<(String, Map<String, Value>)> = Vec::new();
        for id in ids {
            let model = models.get(id).unwrap_or(&Value::Null);
            let protocol = protocol_of(package, model, id);
            let existing = existing_models
                .get(package.path)
                .and_then(|models| models.get(id));
            if !package.only.is_empty() && !package.only.contains(&id.as_str()) {
                continue;
            }
            if let Some(line) = leave_out_line(package, protocol, id, model, existing) {
                left_out.push(line);
                continue;
            }
            let Some(generated_model) = generate_model(
                packages,
                package,
                protocol,
                id,
                model,
                existing,
                &mut left_out,
            )?
            else {
                left_out.push(format!(
                    "models-dev: {}/{id} is a free model with no thinking row; left out",
                    stem(package)
                ));
                continue;
            };
            generated.push((id.clone(), generated_model));
        }
        for id in package.only.iter().copied() {
            if !generated.iter().any(|model| model.0 == id)
                && !note_deprecated_reference(package, id, "only", &models, &mut left_out)
            {
                return Err(format!(
                    "{}: only entry for `{id}` matches no generated model",
                    stem(package)
                ));
            }
        }
        for (id, table) in package
            .protocol_overrides
            .iter()
            .map(|entry| (entry.0, "protocol_overrides"))
            .chain(package.by_model.iter().map(|entry| (entry.0, "by_model")))
            .chain(package.thinking.iter().map(|entry| (entry.0, "thinking")))
        {
            if !generated.iter().any(|model| model.0 == id)
                && !note_deprecated_reference(package, id, table, &models, &mut left_out)
            {
                return Err(format!(
                    "{}: table entry for `{id}` matches no generated model",
                    stem(package)
                ));
            }
        }
        let provider_layer = layer(package, package.provider)?;
        if let Some(reviewer) = provider_layer.get("reviewer_model").and_then(Value::as_str)
            && !generated.iter().any(|model| model.0 == reviewer)
        {
            return Err(format!(
                "{}: reviewer_model `{reviewer}` is not a generated model",
                stem(package)
            ));
        }
        for recommended in provider_layer
            .get("recommended")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !generated.iter().any(|model| model.0 == recommended) {
                return Err(format!(
                    "{}: recommended `{recommended}` is not a generated model",
                    stem(package)
                ));
            }
        }
        let mut pins = BTreeMap::<String, Vec<String>>::new();
        for (id, model) in &generated {
            let protocol = protocol_of(package, models.get(id).unwrap_or(&Value::Null), id);
            let mut fields = BTreeSet::new();
            for text in [
                Some(package.every_model),
                package
                    .by_protocol
                    .iter()
                    .find(|entry| entry.0 == protocol)
                    .map(|entry| entry.1),
                package
                    .by_model
                    .iter()
                    .find(|entry| entry.0 == id)
                    .map(|entry| entry.1),
            ]
            .into_iter()
            .flatten()
            {
                fields.extend(layer(package, text)?.keys().cloned());
            }
            fields.retain(|field| model.contains_key(field));
            if !fields.is_empty() {
                pins.insert(id.clone(), fields.into_iter().collect());
            }
        }
        let mut file = provider_layer;
        let mut catalog_metadata = serde_json::Map::new();
        catalog_metadata.insert("source".to_owned(), serde_json::json!(package.source));
        catalog_metadata.insert("pins".to_owned(), serde_json::json!(pins));
        if let Some(window) = layer(package, package.every_model)?.get("context_window") {
            catalog_metadata.insert("context_window".to_owned(), window.clone());
        }
        file.insert("models_dev".to_owned(), Value::Object(catalog_metadata));
        file.insert(
            "models".to_owned(),
            Value::Array(
                generated
                    .iter()
                    .map(|(_, model)| Value::Object(model.clone()))
                    .collect(),
            ),
        );
        let text = serde_json::to_string_pretty(&Value::Object(file))
            .map_err(|error| format!("{}: {error}", package.path))?;
        outputs.push(Output {
            path: package.path,
            text: text + "\n",
            models: generated.len(),
        });
    }
    Ok((outputs, left_out))
}

/// Reads the fallback fields from every existing provider file. Missing
/// files are expected in an empty output root; malformed files are fatal so
/// generation never silently discards values it could not read.
fn read_existing_models(root: &Path, packages: &[Package]) -> Result<ExistingModels, String> {
    let mut existing = ExistingModels::new();
    for package in packages {
        let path = root.join(package.path);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        let file: Value =
            serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
        let models = file
            .get("models")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{}: models is not an array", path.display()))?;
        let mut by_id = BTreeMap::new();
        for model in models {
            let id = model
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{}: model has no string id", path.display()))?;
            by_id.insert(
                id.to_owned(),
                keep_keys(
                    model,
                    &[
                        "thinking_levels",
                        "thinking_default",
                        "cost",
                        "context_window",
                        "max_output_tokens",
                    ],
                ),
            );
        }
        existing.insert(package.path.to_owned(), by_id);
    }
    Ok(existing)
}

/// `curl -fsSL --max-time 120 <url>` writing the body to stdout.
pub(crate) fn curl(url: &str) -> Command {
    let mut command = Command::new("curl");
    command.args(["-fsSL", "--max-time", "120", url]);
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command
}

/// Runs `curl(url)`; Err names curl's exit status and stderr.
pub(crate) fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let output = curl(url)
        .output()
        .map_err(|error| format!("curl {url}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "curl {url}: {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

/// `cargo xtask models-dev [--from FILE]`: reads `FILE`, or fetches
/// `MODELS_DEV_URL`, then trims and generates. Only when trim, generate
/// and the Databricks thinking table all succeed does it write `SNAPSHOT`
/// and every `Output` under `root` (creating parent directories).
/// Prints `<path>: <n> models` per file to stdout and each left-out line
/// to stderr.
pub(crate) fn run(root: &Path, from: Option<&Path>) -> Result<(), String> {
    let (source, bytes) = match from {
        Some(path) => (
            path.display().to_string(),
            std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?,
        ),
        None => (MODELS_DEV_URL.to_owned(), fetch(MODELS_DEV_URL)?),
    };
    let catalog: Value =
        serde_json::from_slice(&bytes).map_err(|error| format!("{source}: {error}"))?;
    let trimmed = trim(&catalog)?;
    let existing = read_existing_models(root, &PACKAGES)?;
    let (outputs, left_out) = if existing.is_empty() {
        generate(&trimmed, &PACKAGES)?
    } else {
        generate_with_existing(&trimmed, &PACKAGES, &existing)?
    };
    let thinking = databricks_thinking(&PACKAGES)?;
    let snapshot =
        serde_json::to_string_pretty(&trimmed).map_err(|error| format!("{source}: {error}"))?;
    let mut writes = vec![(root.join(SNAPSHOT), snapshot + "\n")];
    for output in &outputs {
        writes.push((root.join(output.path), output.text.clone()));
    }
    writes.push((root.join(thinking.path), thinking.text.clone()));
    for (path, text) in &writes {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{}: {error}", path.display()))?;
        }
        std::fs::write(path, text).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    for output in &outputs {
        println!("{}: {} models", output.path, output.models);
    }
    println!("{}: {} rows", thinking.path, thinking.models);
    for line in &left_out {
        eprintln!("{line}");
    }
    Ok(())
}

#[cfg(test)]
#[path = "models_dev_tests.rs"]
mod tests;
