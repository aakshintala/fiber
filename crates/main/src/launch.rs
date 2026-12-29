//! Builds the terminal's launch description: the launch directory, its
//! project key, whether it is inside a git repository, and the terminal's
//! own settings (`docs/tui.md`, "Home"). Pure: the identity path, which
//! took the process, is computed once in `main` and passed in, so no test
//! runs a child process.

use std::path::{Path, PathBuf};

use config::Config;
use config::path::{display, parse};

/// The person's `keys` (`docs/configuration.md`, "Keys"): the merged
/// `keys` object as written, empty when no file sets it.
fn user_keys(config: &Config) -> serde_json::Map<String, serde_json::Value> {
    config
        .get("keys", None)
        .and_then(|(value, _)| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// Builds the terminal's launch description from the launch directory,
/// its identity path, the loaded configuration, the theme `tui.theme`
/// names, and Fiber home, under which the viewer writes its copies.
/// `model` and `overrides` are bare `fiber`'s top-level flags: normalized
/// into the per-run layer, so `--model` reads as a `-c model=` before
/// every `-c` (`docs/configuration.md`, "Layers").
pub(crate) fn launch(
    workspace: PathBuf,
    identity: &Path,
    config: &Config,
    theme: tui::ThemeSetting,
    home: &Path,
    model: Option<String>,
    overrides: Vec<String>,
) -> tui::Launch {
    // The project key names the identity path: git's shared directory
    // inside a repository, else the launch directory itself.
    let project = log::project_key(identity);
    // Inside a repository the identity is git's shared directory, never
    // the launch directory itself.
    let canonical = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.clone());
    let git = canonical.as_path() != identity;
    // `tui.hover` (`docs/configuration.md`, "Keys"): the default, on,
    // comes from the config schema.
    let hover = config.flag("tui.hover", None).unwrap_or_default();
    // `tui.reduced_motion`, defaulting to off (`docs/configuration.md`).
    // Unlike the `on` helper's keys, an absent key means stillness is
    // not asked for.
    let reduced_motion = config.flag("tui.reduced_motion", None).unwrap_or_default();
    // `model` and `thinking`, unset for the chips' defaults
    // (`docs/configuration.md`). The run's flags name the chip's model:
    // the layer's last `model=`, so a later `-c model=` wins over
    // `--model`, as the session's own resolution reads them. The layer
    // holds canonical keys (`canonical_layer`), so the chip compares one
    // plain string; the value reads as `-c` documents it: JSON, or a bare
    // string when it does not parse as JSON.
    let layer = canonical_layer(crate::per_run(model, overrides));
    let reviewer_enabled = layer
        .iter()
        .rev()
        .find_map(|override_text| {
            let (key, value) = override_text.split_once('=')?;
            (key == "reviewer.enabled")
                .then(|| serde_json::from_str::<bool>(value).ok())
                .flatten()
        })
        .or_else(|| config.flag("reviewer.enabled", None))
        .unwrap_or(true);
    let model = layer
        .iter()
        .rev()
        .filter_map(|override_text| {
            let (key, value) = override_text.split_once('=')?;
            (key == "model").then(|| override_value(value))
        })
        .next()
        .or_else(|| config.text("model", None));
    // A `:<level>` suffix on the reference outranks every configured level
    // (`docs/model-routing.md`, "Thinking"): the chips name it apart.
    let (model, suffix) = match model {
        Some(typed) => {
            let (reference, level) = extensions::Providers::split_thinking(&typed);
            match level {
                Some(level) if !names_a_model(home, config, &typed) => {
                    (Some(reference.to_owned()), Some(level.as_str().to_owned()))
                }
                Some(_) | None => (Some(typed), None),
            }
        }
        None => (None, None),
    };
    // `config` holds no per-run layer, so the run's thinking keys are read
    // here: the model's own over the top-level one, as `Config::load`'s
    // run layer ranks them, and either over every file.
    let run_value = |wanted: &[&str]| {
        layer.iter().rev().find_map(|override_text| {
            let (key, value) = override_text.split_once('=')?;
            (parse(key)? == wanted).then(|| override_value(value))
        })
    };
    let thinking = suffix
        .or_else(|| {
            model
                .as_deref()
                .and_then(|model| run_value(&["models", model, "thinking"]))
        })
        .or_else(|| run_value(&["thinking"]))
        .or_else(|| config.text("thinking", model.as_deref()));
    // `scoped_models`, empty for every installed model
    // (`docs/configuration.md`, "Keys").
    let scoped_models = config.list("scoped_models", None);
    tui::Launch {
        location: tui::LaunchLocation::Local {
            workspace,
            project,
            git,
        },
        open_at: tui::OpenAt::Home,
        hover,
        reduced_motion,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        commit: option_env!("FIBER_COMMIT").map(str::to_owned),
        // The changelog travels with the binary: the notes match what
        // runs, with no network call (`docs/releasing.md`, "The
        // changelog").
        release_notes: include_str!("../../../CHANGELOG.md"),
        model,
        overrides: layer,
        reviewer_enabled,
        thinking,
        models: None,
        scoped_models,
        // `tui.logo_glyph`, defaulting to ⌇ (`docs/configuration.md`).
        logo_glyph: config
            .text("tui.logo_glyph", None)
            .unwrap_or_else(|| "⌇".to_owned()),
        rail_share: share(config, "tui.rail.width", tui::DEFAULT_RAIL_SHARE),
        rail_hidden: !on(config, "tui.rail.shown"),
        panel_share: share(config, "tui.panel.width", tui::DEFAULT_PANEL_SHARE),
        // `tui.panel.cards`, defaulting to the built-in list.
        panel_cards: config
            .get("tui.panel.cards", None)
            .and_then(|(value, _)| serde_json::from_value(value).ok())
            .unwrap_or_else(|| {
                ["session", "changed_files", "delegates", "jobs", "quota"]
                    .map(str::to_owned)
                    .to_vec()
            }),
        keys: tui::KeysSetup {
            user: user_keys(config),
        },
        theme,
        attention: tui::Attention {
            notification: on(config, "tui.attention.notification"),
            bell: on(config, "tui.attention.bell"),
            title: on(config, "tui.attention.title"),
        },
        // The viewer's copies live under Fiber home's cache, which is
        // always safe to delete (`docs/state.md`, `docs/tui.md`,
        // "Images").
        images: config::images_cache_dir(home),
        // `tui.inline_images`, defaulting to on in the config schema
        // (`docs/configuration.md`, "Keys").
        inline_images: on(config, "tui.inline_images"),
        // The converter's executable path: `terminal` fills it from the
        // running binary once it holds it (`docs/tui.md`, "Images").
        fiber: None,
        // `terminal` supplies the report writer once it holds Fiber home.
        feedback: None,
        // `main` gives the report reader once it holds Fiber home.
        doctor: None,
        // `main` gives the seam once it holds Fiber home.
        configure: None,
        doctor_blocker: None,
        extensions: None,
    }
}

/// The per-run layer in canonical spelling: each `-c` key through
/// `config`'s dotted-path parser, so `"model"` rides as `model` and the
/// terminal compares plain strings. A key the parser refuses rides
/// untouched, as does each value: `-c` documents JSON, or the bare
/// string when it does not parse as JSON, and the hub reads it the same
/// way. The chip resolution reads this same layer, so one parse names a
/// key everywhere.
fn canonical_layer(layer: Vec<String>) -> Vec<String> {
    layer
        .into_iter()
        .map(|override_text| match override_text.split_once('=') {
            Some((key, value)) => parse(key)
                .map(|segments| format!("{}={value}", display(&segments)))
                .unwrap_or(override_text),
            None => override_text,
        })
        .collect()
}

/// A `-c` value as `Config::load` reads it (`crates/config/src/lib.rs`):
/// JSON, or the bare string when it does not parse as JSON, so
/// `model="fake/m"` names the chip `fake/m` without its quotes.
fn override_value(value: &str) -> String {
    serde_json::from_str(value).unwrap_or_else(|_| value.to_owned())
}

/// Whether `typed`, whole, names an installed model: an exact reference
/// outranks its reading as a `:<level>` suffix (`docs/model-routing.md`,
/// "Naming a model"). Providers that fail to load name nothing.
fn names_a_model(home: &Path, config: &Config, typed: &str) -> bool {
    extensions::Providers::load_enabled(home, config).is_ok_and(|(providers, _)| {
        providers
            .resolve(typed)
            .is_ok_and(|model| model.thinking.is_none())
    })
}

/// The boolean at `key` (`docs/configuration.md`, "Keys"). Every key
/// read here defaults to true in the config schema, so the fallback is
/// unreachable.
fn on(config: &Config, key: &str) -> bool {
    config.flag(key, None).unwrap_or_default()
}

/// A share of the screen's width, in percent, from `key`; `default` when
/// it is absent. Loading has refused a share outside the key's range. The
/// terminal keeps the columns between their floor and ceiling.
fn share(config: &Config, key: &str, default: f64) -> f64 {
    config
        .get(key, None)
        .and_then(|(value, _)| value.as_f64())
        .unwrap_or(default)
}

/// A terminal on a listed hub: the location names the hub and holds no
/// launch workspace, project or git row to empty, and no value from the
/// client's file reaches the chips: `model` stands only when the run's
/// own layer names it, while `thinking` and `scoped_models` are always
/// cleared. Every other field rides untouched.
pub(crate) fn remote(launch: tui::Launch, hub: &str) -> tui::Launch {
    let flag_model = launch
        .overrides
        .iter()
        .rev()
        .filter_map(|entry| entry.split_once('='))
        .find(|(key, _)| *key == "model");
    let flag_names_model = flag_model.is_some();
    // Only the flag's own suffix is the run's level: the client's files
    // say nothing about the hub's.
    let suffix = flag_model.and_then(|(_, value)| {
        let typed = override_value(value);
        // The launch kept a model whose own id ends in a level word whole.
        if launch.model.as_deref() == Some(typed.as_str()) {
            return None;
        }
        extensions::Providers::split_thinking(&typed)
            .1
            .map(|level| level.as_str().to_owned())
    });
    tui::Launch {
        location: tui::LaunchLocation::Remote {
            hub: hub.to_owned(),
        },
        model: flag_names_model.then_some(()).and(launch.model),
        thinking: suffix,
        scoped_models: Vec::new(),
        ..launch
    }
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
