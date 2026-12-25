//! The installed models' lists: the cached discovery data as the picker
//! lists it, refreshed in the background (`docs/model-routing.md`,
//! "Model discovery"). Tests never touch the real home and never load an
//! extension except through the `load` they pass.

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]
#![allow(clippy::panic, reason = "test helpers; a hang is the test's failure")]

use crate::models::tests::set_source_mtime;
use crate::test_support::write_record;
use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use config::Config;
use contract::ErrorCode;
use contract::clock::Clock;
use contract::events::Notice;
use extensions::{Providers, SessionExtensions};
use fakes::Deadline;
use fakes::NoLock;
use serde_json::{Value, json};

use super::{ModelLists, ModelListsError, model_lists, model_lists_with_fetch, roles_of};

/// Fiber home and a workspace in a temporary directory, removed on drop.
struct Setup {
    root: fakes::TempDir,
}

impl Setup {
    fn new(prefix: &str) -> Self {
        let setup = Self {
            root: fakes::TempDir::new(prefix),
        };
        std::fs::create_dir_all(setup.home()).unwrap();
        std::fs::create_dir_all(setup.workspace()).unwrap();
        setup
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn workspace(&self) -> PathBuf {
        self.root.path().join("workspace")
    }

    /// Installs a data-only extension registering `name` with these model
    /// ids, each on `openai-responses` with `extra` merged into each model.
    /// The manifest declares the data's distinct `base_url`s. A positive
    /// fixture is logged in: the presence gate needs a stored login for
    /// its models to list.
    fn install_data(&self, extension: &str, name: &str, ids: &[&str], extra: &Value) {
        let dir = self.home().join("extensions").join(extension);
        let models: Vec<Value> = ids
            .iter()
            .map(|id| {
                let mut model = json!({
                    "id": id,
                    "protocol": "openai-responses",
                    "base_url": "http://127.0.0.1:1/v1",
                    "context_window": 1000,
                });
                for (key, value) in extra.as_object().cloned().unwrap_or_default() {
                    model[key] = value;
                }
                model
            })
            .collect();
        std::fs::create_dir_all(dir.join("providers")).unwrap();
        let mut urls: Vec<&str> = models
            .iter()
            .filter_map(|m| m.get("base_url").and_then(Value::as_str))
            .collect();
        urls.sort();
        urls.dedup();
        let mut providers = serde_json::Map::new();
        providers.insert(name.to_owned(), json!(urls));
        let mut manifest = json!({
            "name": extension,
            "version": "v1.0.0",
            "fiber": "0.1.0",
            "api": extensions::API,
        });
        manifest["providers"] = Value::Object(providers);
        std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
        write_record(&dir);
        std::fs::write(
            dir.join("providers").join(format!("{name}.json")),
            json!({"name": name, "models": models}).to_string(),
        )
        .unwrap();
        config::store_credential(
            &self.home(),
            name,
            "default",
            &config::Secret::new("test".into()),
        )
        .unwrap();
    }

    /// Installs a Lua extension with this `init.lua`, the way
    /// `fiber extension install <path>` does. `providers` is merged into
    /// its manifest (the base build ignores it). A positive fixture is
    /// logged in: the presence gate needs a stored login for discovery
    /// to run.
    fn install_lua(&self, extension: &str, init: &str, providers: &Value) {
        let source = self.root.path().join("src").join(extension);
        std::fs::create_dir_all(&source).unwrap();
        let mut manifest = json!({
            "name": extension,
            "version": "v1.0.0",
            "fiber": "0.1.0",
            "api": extensions::API,
        });
        manifest["providers"] = providers.clone();
        std::fs::write(source.join("extension.json"), manifest.to_string()).unwrap();
        std::fs::create_dir_all(source.join("providers")).unwrap();
        std::fs::write(source.join("providers/acme.lua"), init).unwrap();
        extensions::plan(
            &self.home(),
            &extensions::Request::Path(source),
            "0.1.0",
            &extensions::Origin::github(),
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap()
        .commit()
        .unwrap();
        config::store_credential(
            &self.home(),
            "acme",
            "default",
            &config::Secret::new("test".into()),
        )
        .unwrap();
    }

    fn write_config(&self, value: &Value) {
        std::fs::write(self.home().join("config.json"), value.to_string()).unwrap();
    }

    fn write_cache(&self, name: &str, ids: &[&str]) {
        let models: Vec<Value> = ids
            .iter()
            .map(|id| {
                json!({
                    "id": id,
                    "protocol": "openai-responses",
                    "base_url": "http://127.0.0.1:1/v1",
                    "context_window": 1000,
                })
            })
            .collect();
        config::write_model_cache(&self.home(), name, &Value::Array(models)).unwrap();
    }
}

/// Loads no extension and records that nothing was loaded.
fn unloaded(called: &Cell<bool>) -> impl Fn(&Config) -> SessionExtensions + '_ {
    |_| {
        called.set(true);
        SessionExtensions::default()
    }
}

/// Loads what is installed in `home`, on `clock`.
fn installed<'a>(
    home: &'a Path,
    clock: &Arc<fakes::clock::FakeClock>,
) -> impl Fn(&Config) -> SessionExtensions + 'a {
    let locks: Arc<dyn contract::files::PathLock> = Arc::new(NoLock);
    let clock: Arc<dyn Clock> = Arc::clone(clock) as Arc<dyn Clock>;
    move |config: &Config| {
        SessionExtensions::load(home, config, Arc::clone(&clock), Arc::clone(&locks), None)
    }
}

/// Sets every source-tree mtime before the fake clock and cached timestamps.
fn age_source(setup: &Setup, extension: &str) {
    let dir = setup.home().join("extensions").join(extension);
    set_source_mtime(&dir, std::time::SystemTime::UNIX_EPOCH);
}

fn age_cache(setup: &Setup, name: &str, ago: Duration) {
    let clock = fakes::clock::FakeClock::new();
    let file = setup
        .home()
        .join("cache/models")
        .join(format!("{name}.json"));
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(clock.wall() - ago)
        .unwrap();
}

fn age_models_dev_cache(setup: &Setup, ago: Duration) {
    let clock = fakes::clock::FakeClock::new();
    let file = config::models_dev_cache_file(&setup.home()).unwrap();
    std::fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(clock.wall() - ago)
        .unwrap();
}

fn add_models_dev_metadata(setup: &Setup, extension: &str, provider: &str) {
    let path = setup
        .home()
        .join("extensions")
        .join(extension)
        .join("providers")
        .join(format!("{provider}.json"));
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["models_dev"] = json!({"source": provider, "pins": {}});
    std::fs::write(path, file.to_string()).unwrap();
}

fn catalog_fetch(
    response: Value,
) -> (
    extensions::models_dev::Fetch,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = Arc::clone(&calls);
    let bytes = serde_json::to_vec(&response).unwrap();
    let fetch: extensions::models_dev::Fetch = Arc::new(move |url, writer| {
        recorded.lock().unwrap().push(url.to_owned());
        std::io::Write::write_all(writer, &bytes).map_err(|error| error.to_string())
    });
    (fetch, calls)
}

/// The listed models and notices: the [`Notice`]s `model_lists` read,
/// without the picker's entries.
struct Listed {
    models: Vec<String>,
    entries: Vec<config::ModelData>,
    notices: Vec<Notice>,
}

/// One `{name}/{id}` reference per model of every installed provider,
/// providers sorted by name, models in list order: the walk the picker's
/// entries make.
fn listed((providers, _config, notices): (Providers, Config, Vec<Notice>)) -> Listed {
    let mut models = Vec::new();
    let mut entries = Vec::new();
    for name in providers.names() {
        let Some(data) = providers.get(name) else {
            continue;
        };
        for model in &data.models {
            models.push(format!("{name}/{}", model.id));
            entries.push(model.clone());
        }
    }
    Listed {
        models,
        entries,
        notices,
    }
}

fn references(listed: &Listed) -> Vec<&str> {
    listed.models.iter().map(String::as_str).collect()
}

/// One named wall-clock deadline for every blocking read.
const DEADLINE: Duration = Duration::from_secs(20);

/// `model_lists` with a refresh on its own thread under [`DEADLINE`]:
/// it joins discovery threads (`docs/testing.md`, "Waits and timeouts").
fn bounded(
    setup: &Setup,
    clock: &Arc<fakes::clock::FakeClock>,
    read: ModelLists,
) -> Result<Listed, String> {
    let home = setup.home();
    let workspace = setup.workspace();
    let clock = Arc::clone(clock);
    fakes::within(
        "the model list read",
        Deadline::after(DEADLINE),
        move || {
            let load = installed(home.as_path(), &clock);
            match model_lists(
                &home,
                &workspace,
                read,
                &load,
                &fakes::children::grouped_output,
                &*fakes::clock::FakeClock::new(),
            ) {
                Ok(loaded) => Ok(listed(loaded)),
                Err(error) => Err(error.to_string()),
            }
        },
    )
}

#[test]
fn model_lists_composition_parity() {
    let setup = Setup::new("fiber-model-lists-composition-parity");
    setup.install_data(
        "acme-ext",
        "acme",
        &["m"],
        &json!({"base_url": "https://{host}.example/v1"}),
    );
    add_models_dev_metadata(&setup, "acme-ext", "acme");
    let provider = setup.home().join("extensions/acme-ext/providers/acme.json");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&provider).unwrap()).unwrap();
    data["placeholders"] = json!({"host": {}});
    std::fs::write(&provider, data.to_string()).unwrap();
    setup.write_config(&json!({
        "model_lists": {"models_dev": true}
    }));
    std::fs::create_dir_all(setup.home().join("config")).unwrap();
    std::fs::write(
        setup.home().join("config/acme-ext.json"),
        json!({"host": "api"}).to_string(),
    )
    .unwrap();
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested(
            "acme",
            json!({"m": {"name": "Catalog model", "limit": {"context": 16000}}}),
        ),
    )
    .unwrap();

    let listed = bounded(&setup, &fakes::clock::FakeClock::new(), ModelLists::Cached).unwrap();
    assert_eq!(references(&listed), ["acme/m"]);
    assert_eq!(listed.entries[0].base_url, "https://api.example/v1");
    assert_eq!(listed.entries[0].context_window, Some(16000));
}

#[test]
fn models_dev_deprecated_undated_hides_dated_snapshot() {
    let setup = Setup::new("fiber-models-dev-deprecated");
    setup.install_data(
        "acme-ext",
        "acme",
        &[
            "retired",
            "active",
            "unknown",
            "gpt-4o",
            "gpt-4o-2024-08-06",
            "gpt-4o-2024-08-6",
            "gpt-4o2024-08-06",
            "gpt-4o-2024x08-06",
            "gpt-4o-2024-08x06",
            "gpt-4o-2024-08-0x",
        ],
        &json!({}),
    );
    add_models_dev_metadata(&setup, "acme-ext", "acme");
    setup.write_config(&json!({"model_lists":{"refresh_after":"60s"}}));
    fakes::write_models_dev(
        &setup.home(),
        br#"{"acme":{"models":{"retired":{"status":"deprecated"},"active":{"status":"active"},"gpt-4o":{"status":"deprecated"},"gpt-4o-2024-08-06":{"status":"active"}}}}"#,
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    let home = setup.home();
    let load = installed(&home, &clock);
    let fetch = catalog_fetch(json!({
        "acme": {"models": {
            "retired": {"status": "deprecated"},
            "active": {"status": "active"},
            "gpt-4o": {"status": "deprecated"},
            "gpt-4o-2024-08-06": {"status": "active"}
        }}
    }))
    .0;

    for read in [ModelLists::Cached, ModelLists::Refresh { check_age: false }] {
        let result = model_lists_with_fetch(
            &setup.home(),
            &setup.workspace(),
            read,
            &load,
            &fakes::children::grouped_output,
            &*clock,
            &fetch,
        )
        .unwrap();
        let listed = listed(result);
        assert!(
            !listed
                .models
                .iter()
                .any(|model| { ["acme/retired", "acme/gpt-4o"].contains(&model.as_str()) }),
            "read {read:?} returned {:?}",
            listed.models
        );
        assert!(
            !listed
                .models
                .iter()
                .any(|model| model == "acme/gpt-4o-2024-08-06"),
            "read {read:?} returned the dated snapshot despite an active exact row: {:?}",
            listed.models
        );
        assert!(listed.models.iter().any(|model| model == "acme/active"));
        assert!(listed.models.iter().any(|model| model == "acme/unknown"));
        for id in [
            "gpt-4o-2024-08-6",
            "gpt-4o2024-08-06",
            "gpt-4o-2024x08-06",
            "gpt-4o-2024-08x06",
            "gpt-4o-2024-08-0x",
        ] {
            assert!(
                listed
                    .models
                    .iter()
                    .any(|model| model == &format!("acme/{id}")),
                "read {read:?} omitted non-snapshot id {id}"
            );
        }
    }
}

#[test]
fn models_dev_stale_read_refreshes_only_past_the_age_boundary() {
    for (age, expected_calls, expected_context) in [
        (Duration::from_secs(59), 0, 150),
        (Duration::from_secs(60), 0, 150),
        (Duration::from_secs(61), 1, 200),
    ] {
        let setup = Setup::new("fiber-models-dev-age");
        setup.install_data("acme-ext", "acme", &["m"], &json!({}));
        add_models_dev_metadata(&setup, "acme-ext", "acme");
        setup.write_config(&json!({"model_lists":{"refresh_after":"60s"}}));
        fakes::write_models_dev(
            &setup.home(),
            br#"{"acme":{"models":{"m":{"limit":{"context":150}}}}}"#,
        )
        .unwrap();
        age_models_dev_cache(&setup, age);
        let clock = fakes::clock::FakeClock::new();
        let (fetch, calls) = catalog_fetch(json!({
            "acme": {"models": {"m": {"limit": {"context": 200}}}}
        }));
        let home = setup.home();
        let load = installed(&home, &clock);

        let (providers, _, _) = model_lists_with_fetch(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Refresh { check_age: true },
            &load,
            &fakes::children::grouped_output,
            &*clock,
            &fetch,
        )
        .unwrap();

        assert_eq!(calls.lock().unwrap().len(), expected_calls);
        assert_eq!(
            providers.get("acme").unwrap().models[0].context_window,
            Some(expected_context)
        );
    }
}

#[test]
fn models_dev_cached_never_fetches_and_forced_read_does() {
    let setup = Setup::new("fiber-models-dev-forced");
    setup.install_data("acme-ext", "acme", &["m"], &json!({}));
    add_models_dev_metadata(&setup, "acme-ext", "acme");
    fakes::write_models_dev(
        &setup.home(),
        br#"{"acme":{"models":{"m":{"limit":{"context":150}}}}}"#,
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();
    let home = setup.home();
    let (fetch, calls) = catalog_fetch(json!({
        "acme": {"models": {"m": {"limit": {"context": 200}}}}
    }));
    let load = installed(&home, &clock);

    let (cached, _, _) = model_lists_with_fetch(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &load,
        &fakes::children::grouped_output,
        &*clock,
        &fetch,
    )
    .unwrap();
    assert_eq!(calls.lock().unwrap().len(), 0);
    assert_eq!(
        cached.get("acme").unwrap().models[0].context_window,
        Some(150)
    );

    let (forced, _, _) = model_lists_with_fetch(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Refresh { check_age: false },
        &load,
        &fakes::children::grouped_output,
        &*clock,
        &fetch,
    )
    .unwrap();
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(
        forced.get("acme").unwrap().models[0].context_window,
        Some(200)
    );
}

#[test]
fn models_dev_disabled_stale_read_does_not_fetch_or_replace_generated_values() {
    let setup = Setup::new("fiber-models-dev-disabled");
    setup.install_data("acme-ext", "acme", &["m"], &json!({}));
    add_models_dev_metadata(&setup, "acme-ext", "acme");
    setup.write_config(&json!({"model_lists":{"models_dev":false}}));
    let clock = fakes::clock::FakeClock::new();
    let home = setup.home();
    let (fetch, calls) = catalog_fetch(json!({
        "acme": {"models": {"m": {"limit": {"context": 200}}}}
    }));
    let load = installed(&home, &clock);

    let (providers, _, _) = model_lists_with_fetch(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Refresh { check_age: true },
        &load,
        &fakes::children::grouped_output,
        &*clock,
        &fetch,
    )
    .unwrap();

    assert_eq!(calls.lock().unwrap().len(), 0);
    assert_eq!(
        providers.get("acme").unwrap().models[0].context_window,
        Some(1000)
    );
}

#[test]
fn an_age_checked_refresh_with_a_fresh_cache_loads_no_provider_file() {
    let setup = Setup::new("fiber-fresh-lazy-list");
    let marker = setup.root.path().join("provider-loaded");
    let script = format!(
        "host.fs.write({:?}, 'x')\n{}",
        marker.display().to_string(),
        server_models("http://127.0.0.1:1")
    );
    setup.install_lua("lazy", &script, &json!({"acme":["http://127.0.0.1:1/v1"]}));
    setup.write_cache("acme", &["cached"]);
    age_source(&setup, "lazy");
    let clock = fakes::clock::FakeClock::new();
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: true }).unwrap();
    assert_eq!(references(&catalogue), ["acme/cached"]);
    assert!(catalogue.notices.is_empty());
    assert!(!marker.exists());
}

/// A `models()` listing response with these ids.
fn listing(ids: &[&str]) -> fakes::Response {
    let data: Vec<_> = ids
        .iter()
        .map(|id| json!({ "id": id, "context_length": 1000 }))
        .collect();
    fakes::Response::status(200, json!({ "data": data }).to_string())
}

/// A Lua provider with a dummy credential and a `models()` reading the
/// fake server at `base`: a non-200 answer fails the discovery, keeping
/// the old cache (`docs/model-routing.md`, "Model discovery").
fn server_models(base: &str) -> String {
    format!(
        r#"
fiber.provider("acme", {{
  credential = {{ timeout = 60000, run = function(who)
    return {{ token = "t", expires_at = 4102444800 }}
  end }},
  models = {{ timeout = 60000, run = function()
    local reply = host.http({{
      url = "{base}/v1/models",
      headers = {{ authorization = "Bearer k" }},
    }})
    if reply.status ~= 200 then
      error("the list moved")
    end
    local list = {{}}
    for _, m in ipairs(json.decode(reply.body).data) do
      list[#list + 1] = {{
        id = m.id,
        protocol = "openai-responses",
        base_url = "{base}/v1",
        context_window = m.context_length,
      }}
    end
    return list
  end }},
}})
"#,
    )
}

#[test]
fn a_cached_read_lists_every_installed_model_sorted_by_provider() {
    let setup = Setup::new("fiber-model-list-sorted");
    setup.install_data("zeta-ext", "zeta", &["z2", "z1"], &json!({}));
    setup.install_data("acme-ext", "acme", &["m1"], &json!({}));
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert!(!called.get(), "a Cached read starts no extension");
    assert_eq!(references(&catalogue), ["acme/m1", "zeta/z2", "zeta/z1"]);
    assert!(catalogue.notices.is_empty(), "{:?}", catalogue.notices);
}

#[test]
fn a_cached_list_replaces_the_data_files_models() {
    let setup = Setup::new("fiber-model-list-cache");
    setup.install_data("acme-ext", "acme", &["m1"], &json!({}));
    setup.write_cache("acme", &["m2"]);
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert_eq!(references(&catalogue), ["acme/m2"]);
}

#[test]
fn logged_out_cached_provider_does_not_report_omitted_models() {
    let setup = Setup::new("fiber-model-list-logged-out-omitted");
    setup.install_data("logged-out-ext", "logged_out", &["gone"], &json!({}));
    assert!(config::delete_credential(&setup.home(), "logged_out", "default").unwrap());
    setup.install_data(
        "credentialed-ext",
        "credentialed",
        &["gone"],
        &json!({"omit_reason": "no callable surface"}),
    );
    config::write_model_cache(
        &setup.home(),
        "logged_out",
        &json!([{
            "id": "gone",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000,
            "omit_reason": "no callable surface",
        }]),
    )
    .unwrap();
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );

    assert!(
        !catalogue.notices.iter().any(|notice| {
            notice.code == ErrorCode::ModelOmitted && notice.message.contains("logged_out/gone")
        }),
        "logged-out cached provider produced an omission notice: {:?}",
        catalogue.notices,
    );
    assert!(
        catalogue.notices.iter().any(|notice| {
            notice.code == ErrorCode::ModelOmitted && notice.message.contains("credentialed/gone")
        }),
        "credentialed provider's omission notice was lost: {:?}",
        catalogue.notices,
    );
}

#[test]
fn an_object_role_marks_by_its_model() {
    let setup = Setup::new("fiber-model-list-object-role");
    setup.install_data("acme-ext", "acme", &["m1"], &json!({}));
    setup.write_config(&json!({
        "roles": {"fast": {"model": "fiber:acme/m1"}},
    }));
    let called = Cell::new(false);
    let (_providers, config, _notices) = model_lists(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap();
    assert_eq!(roles_of(&config, "acme/m1"), ["fast"]);
}

#[test]
fn a_role_with_a_foreign_reference_marks_nothing() {
    let setup = Setup::new("fiber-model-list-foreign-role");
    setup.install_data("acme-ext", "acme", &["m1"], &json!({}));
    setup.write_config(&json!({
        "roles": {"a": "other:acme/m1", "b": "acme/m1", "c": "fiber:other/m2"},
    }));
    let called = Cell::new(false);
    let (_providers, config, _notices) = model_lists(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap();
    assert!(roles_of(&config, "acme/m1").is_empty());
}

#[test]
fn roles_of_reads_exact_then_stripped() {
    let setup = Setup::new("fiber-model-list-roles-of");
    setup.write_config(&json!({
        "roles": {"fast": "fiber:acme/m1", "deep": {"model": "fiber:acme/m1:low"}},
    }));
    let config = Config::load(config::Sources {
        home: setup.home(),
        workspace: setup.workspace(),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap();
    assert_eq!(roles_of(&config, "acme/m1"), ["deep", "fast"]);
    assert!(roles_of(&config, "acme/m2").is_empty());
}

#[test]
fn reviewer_model_marks_only_its_exact_plain_reference() {
    let setup = Setup::new("fiber-model-list-reviewer");
    setup.write_config(&json!({"reviewer": {"model": "acme/m1"}}));
    let config = Config::load(config::Sources {
        home: setup.home(),
        workspace: setup.workspace(),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap();

    assert_eq!(roles_of(&config, "acme/m1"), ["reviewer"]);
    assert!(roles_of(&config, "acme/m2").is_empty());

    setup.write_config(&json!({"reviewer": {"model": "acme/m1:high"}}));
    let suffixed = Config::load(config::Sources {
        home: setup.home(),
        workspace: setup.workspace(),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap();
    assert!(roles_of(&suffixed, "acme/m1").is_empty());
}

#[test]
fn a_cached_read_loads_no_extension() {
    let setup = Setup::new("fiber-model-list-no-load");
    setup.install_data("acme-ext", "acme", &["m1"], &json!({}));
    let called = Cell::new(false);
    model_lists(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap();
    assert!(!called.get());
}

#[test]
fn stale_refreshes_with_the_age_check_and_every_without() {
    let setup = Setup::new("fiber-model-list-stale");
    let server =
        fakes::ProviderServer::start_with_fallback([listing(&["m1"])], listing(&["m1", "m2"]))
            .unwrap();
    setup.install_lua(
        "acme-ext",
        &server_models(&server.url()),
        &json!({"acme": [format!("{}/v1", server.url())]}),
    );
    age_source(&setup, "acme-ext");
    let clock = Arc::new(fakes::clock::FakeClock::new());
    // No cached copy: the first read runs `models()` at once.
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: true }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1"]);
    assert_eq!(server.requests().len(), 1);
    // A fresh list is not stale: no refresh runs.
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: true }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1"]);
    assert_eq!(server.requests().len(), 1);
    // An old list refreshes with the age check, and the refreshed list
    // replaces the cached one.
    age_cache(&setup, "acme", Duration::from_secs(25 * 60 * 60));
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: true }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1", "acme/m2"]);
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn every_refreshes_whatever_the_cache_holds() {
    let setup = Setup::new("fiber-model-list-every");
    let server =
        fakes::ProviderServer::start_with_fallback([listing(&["m1"])], listing(&["m1", "m2"]))
            .unwrap();
    setup.install_lua(
        "acme-ext",
        &server_models(&server.url()),
        &json!({"acme": [format!("{}/v1", server.url())]}),
    );
    age_source(&setup, "acme-ext");
    let clock = Arc::new(fakes::clock::FakeClock::new());
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: true }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1"]);
    // The cache is fresh, but `Every` refreshes anyway, and the
    // refreshed list replaces the cached one.
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: false }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1", "acme/m2"]);
}

#[test]
fn a_refreshed_vendor_only_model_keeps_cautious_values() {
    let setup = Setup::new("fiber-model-list-vendor-only");
    let response = fakes::Response::status(200, json!({"data":[{"id":"vendor-only"}]}).to_string());
    let server = fakes::ProviderServer::start_with_fallback([response.clone()], response).unwrap();
    setup.install_lua(
        "acme-ext",
        &server_models(&server.url()),
        &json!({"acme": [format!("{}/v1", server.url())]}),
    );
    let provider_file = setup.home().join("extensions/acme-ext/providers/acme.json");
    std::fs::write(
        &provider_file,
        json!({"name":"acme", "models":[], "models_dev":{"source":"acme"}}).to_string(),
    )
    .unwrap();
    let clock = Arc::new(fakes::clock::FakeClock::new());

    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: false }).unwrap();
    assert_eq!(
        references(&catalogue),
        ["acme/vendor-only"],
        "notices: {:?}",
        catalogue.notices
    );
    let model = catalogue.entries.first().unwrap();
    assert!(model.is_new);
    assert_eq!(model.input, ["text"]);
    assert!(model.thinking_levels.is_empty());
    assert_eq!(model.context_window, Some(128_000));
    assert_eq!(model.max_output_tokens, Some(8_192));
    assert!(model.cost.is_none());
}

#[test]
fn a_failed_refresh_is_a_notice_and_the_cached_list_stays() {
    let setup = Setup::new("fiber-model-list-failed");
    // The script holds one answer: the refresh past it fails.
    let server = fakes::ProviderServer::start([listing(&["m1"])]).unwrap();
    setup.install_lua(
        "acme-ext",
        &server_models(&server.url()),
        &json!({"acme": [format!("{}/v1", server.url())]}),
    );
    let clock = Arc::new(fakes::clock::FakeClock::new());
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: true }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1"]);
    age_cache(&setup, "acme", Duration::from_secs(25 * 60 * 60));
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: true }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1"]);
    let failed = catalogue
        .notices
        .iter()
        .find(|notice| {
            notice
                .message
                .contains("Could not refresh acme's model list")
        })
        .expect("a failed refresh is a notice");
    assert!(
        failed
            .message
            .contains("Could not refresh acme's model list:"),
        "the text is unchanged: {failed:?}"
    );
    assert_eq!(failed.code, ErrorCode::ExtensionFailed);
    // The notice names the extension, not the provider
    // (`docs/model-routing.md`, "Model discovery": an `extension_failed`
    // notice names the extension).
    assert_eq!(failed.extension.as_deref(), Some("acme-ext"));
}

#[test]
fn a_cached_lua_only_provider_lists_without_loading() {
    let setup = Setup::new("fiber-model-list-lua-only");
    let server = fakes::ProviderServer::start([listing(&["m1"])]).unwrap();
    setup.install_lua(
        "acme-ext",
        &server_models(&server.url()),
        &json!({"acme": [format!("{}/v1", server.url())]}),
    );
    let clock = Arc::new(fakes::clock::FakeClock::new());
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: true }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1"]);
    // The list is cached now: a `Cached` read serves it with no extension.
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert!(!called.get());
    assert_eq!(references(&catalogue), ["acme/m1"]);
}

#[test]
fn a_provider_with_a_data_file_is_not_listed_twice() {
    let setup = Setup::new("fiber-model-list-twice");
    setup.install_data("acme-ext", "acme", &["m1"], &json!({}));
    setup.write_cache("acme", &["m2"]);
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert_eq!(references(&catalogue), ["acme/m2"]);
}

#[test]
fn a_held_providers_cached_invalid_model_is_not_reported_twice() {
    let setup = Setup::new("fiber-model-list-cached-invalid");
    setup.install_data(
        "acme-ext",
        "acme",
        &["m1"],
        &json!({"context_window": null}),
    );
    config::write_model_cache(
        &setup.home(),
        "acme",
        &json!([{
            "id": "m1",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 0,
        }]),
    )
    .unwrap();
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert!(catalogue.models.is_empty());
    // The load reports one counted `model_invalid` notice per discovery pass
    // (`docs/model-routing.md`, "Model discovery").
    assert_eq!(catalogue.notices.len(), 1, "{:?}", catalogue.notices);
    assert!(catalogue.notices[0].message.contains("acme/m1"));
    assert!(catalogue.notices[0].message.contains("context_window"));
    assert_eq!(catalogue.notices[0].code, ErrorCode::ModelInvalid);
}

#[test]
fn the_scripted_provider_is_never_listed() {
    let setup = Setup::new("fiber-model-list-scripted");
    setup.write_cache("scripted", &["m1"]);
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert!(catalogue.models.is_empty(), "{:?}", catalogue.models);
}

#[test]
fn a_skipped_cache_file_is_never_read() {
    let setup = Setup::new("fiber-model-list-skipped-unreadable");
    // `scripted` is reserved: the cached read skips its file without
    // opening it, so an unreadable one still reads Ok.
    std::fs::create_dir_all(setup.home().join("cache/models")).unwrap();
    let skipped = setup.home().join("cache/models/scripted.json");
    std::fs::write(&skipped, "not a list").unwrap();
    std::fs::set_permissions(&skipped, std::fs::Permissions::from_mode(0o000)).unwrap();
    let called = Cell::new(false);
    let result = model_lists(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    );
    std::fs::set_permissions(&skipped, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(result.is_ok(), "a skipped cache file is never read");
    let catalogue = listed(result.unwrap());
    assert!(catalogue.models.is_empty(), "{:?}", catalogue.models);
}

#[test]
fn load_notices_reach_the_lists() {
    let setup = Setup::new("fiber-model-list-notices");
    let dir = setup.home().join("extensions").join("old-ext");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extension.json"),
        json!({
            "name": "old-ext",
            "version": "v1.0.0",
            "fiber": "0.1.0",
            "api": extensions::API + 1,
        })
        .to_string(),
    )
    .unwrap();
    write_record(&dir);
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert!(catalogue.models.is_empty());
    assert!(
        catalogue
            .notices
            .iter()
            .any(|notice| notice.message.contains("extension API")),
        "{:?}",
        catalogue.notices
    );
}

#[test]
fn a_load_failure_names_what_todays_read_named() {
    let setup = Setup::new("fiber-model-list-load-error");
    std::fs::write(setup.home().join("config.json"), "not json").unwrap();
    let called = Cell::new(false);
    let error = model_lists(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .expect_err("an unreadable configuration reads no list");
    assert!(matches!(error, ModelListsError::Load(_)), "{error:?}");
    assert!(error.to_string().contains("is not valid JSON"), "{error}",);
    assert!(!error.to_string().contains("not json"), "{error}");
    assert_eq!(error.code(), contract::ErrorCode::ConfigInvalid);
}

#[test]
fn an_unreadable_cached_list_fails_the_read() {
    let setup = Setup::new("fiber-model-list-cache-error");
    // A file where the cached lists live: no directory reads as one.
    std::fs::create_dir_all(setup.home().join("cache")).unwrap();
    std::fs::write(setup.home().join("cache/models"), "not a directory").unwrap();
    let called = Cell::new(false);
    let error = model_lists(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .expect_err("an unreadable cached list reads no list");
    assert!(matches!(error, ModelListsError::Config(_)), "{error:?}");
    assert!(error.to_string().contains("cache/models"), "{error}",);
    assert_eq!(error.code(), contract::ErrorCode::IoFailed);
}

#[test]
fn model_lists_fail_closed_on_a_placeholder_settings_error() {
    let setup = Setup::new("fiber-model-list-placeholder-error");
    setup.install_data(
        "acme-ext",
        "acme",
        &["m"],
        &json!({"base_url": "https://{host}.example/v1"}),
    );
    let provider = setup.home().join("extensions/acme-ext/providers/acme.json");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&provider).unwrap()).unwrap();
    data["placeholders"] = json!({"host": {}});
    std::fs::write(provider, data.to_string()).unwrap();
    setup.write_config(&json!({}));
    std::fs::create_dir_all(setup.home().join("config")).unwrap();
    std::fs::write(setup.home().join("config/acme-ext.json"), "not JSON").unwrap();
    let called = Cell::new(false);

    let error = model_lists(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .expect_err("a broken placeholder setting prevents a model list");
    assert!(
        matches!(error, ModelListsError::Placeholders(_)),
        "{error:?}"
    );
    assert_eq!(error.code(), ErrorCode::ConfigInvalid);
    assert!(
        error.to_string().contains("config/acme-ext.json"),
        "{error}"
    );
    assert!(!called.get(), "a cached read does not load extensions");
}

#[test]
fn a_placeholder_failure_keeps_its_code_and_text() {
    let error = ModelListsError::Placeholders(extensions::Error::BadVersion {
        text: "1.x".to_owned(),
    });
    assert!(!matches!(error, ModelListsError::Load(_)), "{error:?}");
    assert!(!matches!(error, ModelListsError::Config(_)), "{error:?}");
    assert_eq!(error.to_string(), "`1.x` is not a version such as `0.3.0`.",);
    assert_eq!(error.code(), contract::ErrorCode::ConfigInvalid);
}

#[test]
fn a_cached_read_leaves_out_a_cached_model_at_an_unlisted_url() {
    let setup = Setup::new("fiber-model-list-unlisted-cache");
    setup.install_lua(
        "acme-ext",
        &server_models("http://127.0.0.1:1"),
        &json!({"acme": ["http://127.0.0.1:1/v1"]}),
    );
    config::write_model_cache(
        &setup.home(),
        "acme",
        &json!([
            {"id": "m1", "protocol": "openai-responses",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000},
            {"id": "m2", "protocol": "openai-responses",
             "base_url": "http://127.0.0.1:2/v1", "context_window": 1000},
        ]),
    )
    .unwrap();
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert_eq!(references(&catalogue), ["acme/m1"]);
    assert_eq!(catalogue.notices.len(), 1);
    assert!(
        catalogue.notices[0].message.contains("acme/m2"),
        "{:?}",
        catalogue.notices
    );
}

#[test]
fn a_cached_list_no_installed_extension_declares_is_not_listed() {
    let setup = Setup::new("fiber-model-list-ghost-cache");
    config::write_model_cache(
        &setup.home(),
        "ghost",
        &json!([{"id": "m1", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
    )
    .unwrap();
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert!(catalogue.models.is_empty(), "{:?}", catalogue.models);
    assert!(catalogue.notices.is_empty(), "{:?}", catalogue.notices);
}

#[test]
fn a_refreshed_list_leaves_out_a_model_at_an_unlisted_url() {
    let setup = Setup::new("fiber-model-list-unlisted-refresh");
    let base = "http://127.0.0.1:1";
    let init = format!(
        r#"
fiber.provider("acme", {{
  credential = {{ timeout = 60000, run = function(who)
    return {{ token = "t", expires_at = 4102444800 }}
  end }},
  models = {{ timeout = 60000, run = function()
    return {{
      {{ id = "m1", protocol = "openai-responses", base_url = "{base}/v1", context_window = 1000 }},
      {{ id = "m2", protocol = "openai-responses", base_url = "http://127.0.0.1:2/v1", context_window = 1000 }},
    }}
  end }},
}})
"#,
    );
    setup.install_lua("acme-ext", &init, &json!({"acme": [format!("{base}/v1")]}));
    let clock = Arc::new(fakes::clock::FakeClock::new());
    let catalogue = bounded(&setup, &clock, ModelLists::Refresh { check_age: false }).unwrap();
    assert_eq!(references(&catalogue), ["acme/m1"]);
    assert!(
        catalogue
            .notices
            .iter()
            .any(|notice| notice.message.contains("acme/m2")),
        "{:?}",
        catalogue.notices
    );
}

/// A placeholder variable name no test process sets: each hub test reads
/// its absence first and sets nothing.
const HUB_ENV_HOST: &str = "FIBER_TEST_MODEL_LISTS_HUB_ENV_HOST";

/// Installs the extension `extension` registering the provider `name`
/// with one model whose base URL fills `{setting}`, declared with no
/// environment fallback, and writes `value` for it to the extension's
/// global configuration file. A positive fixture is logged in: the
/// presence gate needs a stored login for discovery to run.
fn install_placeholder_setting(
    setup: &Setup,
    extension: &str,
    name: &str,
    setting: &str,
    value: &str,
) {
    let dir = setup.home().join("extensions").join(extension);
    let data = json!({
        "name": name,
        "placeholders": {setting: {}},
        "models": [{"id": "m", "protocol": "openai-responses",
                    "base_url": format!("https://{{{setting}}}/v1"),
                    "context_window": 1000}],
    });
    let mut manifest = json!({
        "name": extension, "version": "v0.0.0", "fiber": "0.0.0", "api": extensions::API,
    });
    manifest["providers"] = Value::Object(
        [(
            name.to_owned(),
            json!([format!("https://{{{setting}}}/v1")]),
        )]
        .into_iter()
        .collect(),
    );
    std::fs::create_dir_all(dir.join("providers")).unwrap();
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    write_record(&dir);
    config::store_credential(
        &setup.home(),
        name,
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();
    std::fs::write(
        dir.join("providers").join(format!("{name}.json")),
        data.to_string(),
    )
    .unwrap();
    let file = setup
        .home()
        .join("config")
        .join(format!("{extension}.json"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, json!({setting: value}).to_string()).unwrap();
}

/// Installs the extension `extension` registering the provider `name`
/// with one model whose base URL fills `{workspace}` from the
/// environment variable `var`. A positive fixture is logged in: the
/// presence gate needs a stored login for discovery to run.
fn install_placeholder(setup: &Setup, extension: &str, name: &str, var: &str) {
    let dir = setup.home().join("extensions").join(extension);
    let data = json!({
        "name": name,
        "placeholders": {"workspace": {"env": var}},
        "models": [{"id": "m", "protocol": "openai-responses",
                    "base_url": "https://{workspace}/v1", "context_window": 1000}],
    });
    let mut manifest = json!({
        "name": extension, "version": "v0.0.0", "fiber": "0.0.0", "api": extensions::API,
    });
    manifest["providers"] = Value::Object(
        [(name.to_owned(), json!(["https://{workspace}/v1"]))]
            .into_iter()
            .collect(),
    );
    std::fs::create_dir_all(dir.join("providers")).unwrap();
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    write_record(&dir);
    config::store_credential(
        &setup.home(),
        name,
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();
    std::fs::write(
        dir.join("providers").join(format!("{name}.json")),
        data.to_string(),
    )
    .unwrap();
}

/// A hub on `home`'s `run/hub` for one client: it says `hub_hello`, reads
/// the one command line and sends it on, then answers the requested names
/// from `values` and holds the connection until the client closes it.
fn fake_hub_env(home: &Path, values: Value) -> std::sync::mpsc::Receiver<String> {
    use std::io::{BufRead, Write};
    let listener = std::os::unix::net::UnixListener::bind(home.join("run/hub")).unwrap();
    let (sent, got) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .write_all(
                format!(
                    "{}\n",
                    json!({"kind": "hub_hello", "ts": 1,
                        "schema_version": contract::SCHEMA_VERSION, "payload": {}})
                )
                .as_bytes(),
            )
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&stream)
            .read_line(&mut line)
            .unwrap();
        sent.send(line).unwrap_or(());
        stream
            .write_all(
                format!(
                    "{}\n",
                    json!({"kind": "command_accepted", "ts": 1,
                        "schema_version": contract::SCHEMA_VERSION,
                        "payload": {"command_id": "c_env",
                            "result": {"values": values}}})
                )
                .as_bytes(),
            )
            .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut rest = String::new();
        std::io::BufReader::new(stream)
            .read_line(&mut rest)
            .unwrap_or(0);
    });
    got
}

#[test]
fn a_cached_list_keeps_what_the_hub_holds_though_the_client_lacks_it() {
    assert!(
        std::env::var_os(HUB_ENV_HOST).is_none(),
        "the test process lacks {HUB_ENV_HOST}"
    );
    let setup = Setup::new("fiber-model-list-hub-env");
    install_placeholder(&setup, "acme-ext", "acme", HUB_ENV_HOST);
    std::fs::create_dir_all(setup.home().join("run")).unwrap();
    let got = fake_hub_env(&setup.home(), json!({HUB_ENV_HOST: "adb-1.example.test"}));
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert_eq!(references(&catalogue), ["acme/m"]);
    assert!(catalogue.notices.is_empty(), "{:?}", catalogue.notices);
    let request: Value = serde_json::from_str(
        &fakes::Deadline::after(Duration::from_secs(10))
            .recv(&got)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        request,
        json!({"id": "c_env", "command": "placeholder_env",
            "args": {"names": [HUB_ENV_HOST]}}),
    );
}

#[test]
fn a_cached_list_leaves_out_what_no_hub_answers_when_the_client_lacks_it() {
    assert!(
        std::env::var_os(HUB_ENV_HOST).is_none(),
        "the test process lacks {HUB_ENV_HOST}"
    );
    let setup = Setup::new("fiber-model-list-no-hub");
    install_placeholder(&setup, "acme-ext", "acme", HUB_ENV_HOST);
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert!(catalogue.models.is_empty(), "{:?}", catalogue.models);
    let unconfigured = catalogue
        .notices
        .iter()
        .find(|notice| {
            notice.message.contains(HUB_ENV_HOST) && notice.message.contains("hub's environment")
        })
        .expect("the list names the unconfigured model");
    assert_eq!(unconfigured.code, ErrorCode::ModelUnconfigured);
}

#[test]
fn model_lists_apart_returns_the_placeholder_notices_beside_the_others() {
    assert!(
        std::env::var_os(HUB_ENV_HOST).is_none(),
        "the test process lacks {HUB_ENV_HOST}"
    );
    let setup = Setup::new("fiber-model-list-apart");
    install_placeholder(&setup, "acme-ext", "acme", HUB_ENV_HOST);
    setup.install_data("bad-ext", "bad", &["m1"], &json!({"context_window": null}));
    config::write_model_cache(
        &setup.home(),
        "bad",
        &json!([{
            "id": "m1",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 0,
        }]),
    )
    .unwrap();
    let called = Cell::new(false);
    let read = || {
        super::model_lists_apart(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap()
    };
    let (_providers, _config, others, unconfigured) = read();
    assert_eq!(others.len(), 1, "{others:?}");
    assert!(others[0].message.contains("bad/m1"), "{others:?}");
    assert!(others[0].message.contains("context_window"), "{others:?}");
    assert_eq!(others[0].code, ErrorCode::ModelInvalid);
    assert_eq!(others[0].extension.as_deref(), Some("bad-ext"));
    assert_eq!(unconfigured.len(), 1, "{unconfigured:?}");
    assert!(
        unconfigured[0].message.contains("acme/m"),
        "{unconfigured:?}"
    );
    assert!(
        unconfigured[0].message.contains(HUB_ENV_HOST),
        "{unconfigured:?}"
    );
    assert_eq!(unconfigured[0].code, ErrorCode::ModelUnconfigured);
    assert_eq!(unconfigured[0].extension.as_deref(), Some("acme-ext"));
    // `model_lists` returns both, the others first.
    let (_providers, _config, notices) = model_lists(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap();
    assert_eq!(notices, [others, unconfigured].concat());
}

#[test]
fn model_lists_grouped_separates_missing_groups_from_not_a_host_notices() {
    assert!(
        std::env::var_os(HUB_ENV_HOST).is_none(),
        "the test process lacks {HUB_ENV_HOST}"
    );
    let setup = Setup::new("fiber-model-list-grouped");
    // Provider `acme` with a placeholder with no value: Missing.
    install_placeholder(&setup, "acme-ext", "acme", HUB_ENV_HOST);
    // Provider `bad` with a setting value that is not a host: NotHost.
    install_placeholder_setting(&setup, "bad-ext", "bad", "host", "x/y");
    let called = Cell::new(false);
    let grouped = || {
        super::model_lists_grouped(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap()
    };
    let (providers, _config, others, not_host, groups) = grouped();
    // The Missing model is absent from both notice lists and present as
    // one group.
    assert!(
        others
            .iter()
            .all(|notice| !notice.message.contains("acme/m")),
        "{others:?}"
    );
    assert!(
        not_host
            .iter()
            .all(|notice| !notice.message.contains("acme/m")),
        "{not_host:?}"
    );
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].provider(), "acme");
    assert_eq!(groups[0].setting(), "workspace");
    let ids: Vec<&str> = groups[0]
        .models()
        .iter()
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(ids, ["m"]);
    // The value that is not a host stays a per-model notice.
    assert_eq!(not_host.len(), 1, "{not_host:?}");
    assert!(not_host[0].message.contains("bad/m"), "{not_host:?}");
    assert!(
        not_host[0].message.contains("is not a host"),
        "{not_host:?}"
    );
    assert_eq!(not_host[0].code, ErrorCode::ModelUnconfigured);
    // Grouped and apart reads agree on the listed models and differ only
    // in the Missing representation.
    let mut grouped_models = Vec::new();
    for name in providers.names() {
        let Some(data) = providers.get(name) else {
            continue;
        };
        for model in &data.models {
            grouped_models.push(format!("{name}/{}", model.id));
        }
    }
    let (apart, _, _, apart_unconfigured) = super::model_lists_apart(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let mut apart_models = Vec::new();
    for name in apart.names() {
        let Some(data) = apart.get(name) else {
            continue;
        };
        for model in &data.models {
            apart_models.push(format!("{name}/{}", model.id));
        }
    }
    assert_eq!(grouped_models, apart_models);
    assert!(apart_models.is_empty(), "{apart_models:?}");
    assert_eq!(apart_unconfigured.len(), 2, "{apart_unconfigured:?}");
    assert!(
        apart_unconfigured
            .iter()
            .any(|notice| notice.message.contains("acme/m")),
        "{apart_unconfigured:?}"
    );
    assert!(
        apart_unconfigured
            .iter()
            .any(|notice| notice.message.contains("bad/m")),
        "{apart_unconfigured:?}"
    );
}

/// Re-runs one environment-backed display case in a child. Its environment
/// is injected before startup, never mutated while Rust threads are running.
fn with_environment(function: &str, vars: &[(&str, &str)], check: impl FnOnce(&Path)) {
    const CHILD: &str = "FIBER_TEST_MODEL_LIST_ENV_CASE";
    let case = serde_json::to_string(vars).unwrap();
    if let Ok(selected) = std::env::var(CHILD) {
        if selected == case {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            check(&home);
        }
        return;
    }
    let root = fakes::TempDir::new("fiber-model-list-env");
    let name = format!("{}::{function}", module_path!().split_once("::").unwrap().1);
    let output = fakes::rerun_prepared(
        &name,
        &[(CHILD, &case)],
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        |command| {
            for key in [
                "AWS_BEARER_TOKEN_BEDROCK",
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_SESSION_TOKEN",
                "AWS_REGION",
                "AWS_SHARED_CREDENTIALS_FILE",
                "AWS_CONFIG_FILE",
                "CLOUDSDK_CONFIG",
                "GOOGLE_CLOUD_PROJECT",
                "FIBER_TEST_SHARED_LOGIN",
            ] {
                command.env_remove(key);
            }
            command.env("HOME", root.path()).envs(vars.iter().copied());
        },
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Installs embedded first-party provider data as extension
/// `extension`, declaring `provider` with these base-URL literals.
/// Nothing is stored: presence comes from the process environment the
/// test sets.
fn install_first_party(setup: &Setup, extension: &str, data: &str, provider: &str, urls: &[&str]) {
    let dir = setup.home().join("extensions").join(extension);
    let mut manifest = json!({
        "name": extension, "version": "v1.0.0", "fiber": "0.1.0", "api": extensions::API,
    });
    manifest["providers"] =
        Value::Object([(provider.to_owned(), json!(urls))].into_iter().collect());
    std::fs::create_dir_all(dir.join("providers")).unwrap();
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    write_record(&dir);
    std::fs::write(dir.join("providers").join(format!("{provider}.json")), data).unwrap();
}

const BEDROCK_URL: &str = "https://bedrock-runtime.{region}.amazonaws.com";
const VERTEX_URL: &str =
    "https://aiplatform.googleapis.com/v1/projects/{project}/locations/global/publishers/google";

fn install_bedrock(setup: &Setup) {
    install_first_party(
        setup,
        "bed-ext",
        &std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../providers/bedrock/providers/bedrock.json"),
        )
        .unwrap(),
        "bedrock",
        &[BEDROCK_URL],
    );
}

fn install_vertex(setup: &Setup) {
    install_first_party(
        setup,
        "vertex-ext",
        &std::fs::read_to_string(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../providers/vertex/providers/vertex.json"),
        )
        .unwrap(),
        "vertex",
        &[VERTEX_URL],
    );
}

/// A `Cached` read of `home` that starts no extension.
fn cached_list(setup: &Setup) -> Listed {
    let called = Cell::new(false);
    let catalogue = listed(
        model_lists(
            &setup.home(),
            &setup.workspace(),
            ModelLists::Cached,
            &unloaded(&called),
            &fakes::children::grouped_output,
            &*fakes::clock::FakeClock::new(),
        )
        .unwrap(),
    );
    assert!(!called.get(), "a Cached read starts no extension");
    catalogue
}

#[test]
fn bedrock_lists_with_either_declared_environment_variable() {
    for vars in [
        vec![
            ("AWS_BEARER_TOKEN_BEDROCK", "k"),
            ("AWS_REGION", "us-east-1"),
        ],
        vec![("AWS_ACCESS_KEY_ID", "id"), ("AWS_REGION", "us-east-1")],
    ] {
        let setup = Setup::new("fiber-model-list-bedrock-on");
        install_bedrock(&setup);
        with_environment(
            "bedrock_lists_with_either_declared_environment_variable",
            &vars,
            |_| {
                let catalogue = cached_list(&setup);
                assert!(
                    references(&catalogue).contains(&"bedrock/amazon.nova-2-lite-v1:0"),
                    "{:?}",
                    catalogue.models
                );
                assert!(catalogue.notices.is_empty(), "{:?}", catalogue.notices);
            },
        );
    }
}

#[test]
fn bedrock_stays_off_without_a_declared_credential_source() {
    for vars in [
        // The secret alone is not a declared presence source.
        vec![("AWS_SECRET_ACCESS_KEY", "s"), ("AWS_REGION", "us-east-1")],
        // A session token alone names no credential.
        vec![("AWS_SESSION_TOKEN", "t"), ("AWS_REGION", "us-east-1")],
        // Region settings alone are not a credential.
        vec![("AWS_REGION", "us-east-1")],
    ] {
        let setup = Setup::new("fiber-model-list-bedrock-off");
        install_bedrock(&setup);
        with_environment(
            "bedrock_stays_off_without_a_declared_credential_source",
            &vars,
            |_| {
                let catalogue = cached_list(&setup);
                assert!(
                    catalogue.models.is_empty(),
                    "{vars:?}: {:?}",
                    catalogue.models
                );
                assert!(catalogue.notices.is_empty(), "{:?}", catalogue.notices);
            },
        );
    }
}

#[test]
fn vertex_project_settings_leave_it_off() {
    let setup = Setup::new("fiber-model-list-vertex-off");
    install_vertex(&setup);
    with_environment(
        "vertex_project_settings_leave_it_off",
        &[("GOOGLE_CLOUD_PROJECT", "example-project")],
        |_| {
            let catalogue = cached_list(&setup);
            assert!(catalogue.models.is_empty(), "{:?}", catalogue.models);
            assert!(catalogue.notices.is_empty(), "{:?}", catalogue.notices);
        },
    );
}

#[test]
fn bedrock_empty_declared_file_switches_it_on() {
    let setup = Setup::new("fiber-model-list-bedrock-file");
    install_bedrock(&setup);
    with_environment(
        "bedrock_empty_declared_file_switches_it_on",
        &[("AWS_REGION", "us-east-1")],
        |home| {
            assert!(cached_list(&setup).models.is_empty());
            // An empty file counts: presence is not validity.
            let credentials = home.join(".aws/credentials");
            std::fs::create_dir_all(credentials.parent().unwrap()).unwrap();
            std::fs::write(&credentials, "").unwrap();
            let catalogue = cached_list(&setup);
            assert!(
                references(&catalogue).contains(&"bedrock/amazon.nova-2-lite-v1:0"),
                "{:?}",
                catalogue.models
            );
            std::fs::remove_file(&credentials).unwrap();
            assert!(cached_list(&setup).models.is_empty());
        },
    );
}

#[test]
fn a_lookup_with_no_search_lists_only_credentialed_providers() {
    let setup = Setup::new("fiber-model-list-retain");
    setup.install_data("acme-ext", "acme", &["m1"], &json!({}));
    setup.install_data("bare-ext", "bare", &["b1"], &json!({}));
    config::delete_credential(&setup.home(), "bare", "default").unwrap();
    setup.install_data("bad-ext", "bad", &["m1"], &json!({"context_window": null}));
    config::write_model_cache(
        &setup.home(),
        "bad",
        &json!([{
            "id": "m1",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 0,
        }]),
    )
    .unwrap();
    let catalogue = cached_list(&setup);
    assert_eq!(references(&catalogue), ["acme/m1"]);
    assert_eq!(catalogue.notices.len(), 1, "{:?}", catalogue.notices);
    assert!(catalogue.notices[0].message.contains("bad/m1"));
    assert_eq!(catalogue.notices[0].code, ErrorCode::ModelInvalid);
}

#[test]
fn configured_overlapping_logins_switch_both_providers_on() {
    let setup = Setup::new("fiber-model-list-shared-login");
    setup.install_data("one-ext", "one", &["m1"], &json!({}));
    setup.install_data("two-ext", "two", &["m2"], &json!({}));
    // Both providers read one configured login: it switches both on.
    for name in ["one", "two"] {
        config::delete_credential(&setup.home(), name, "default").unwrap();
    }
    setup.write_config(&json!({"providers": {
        "one": {"credentials": {"default": {"env": "FIBER_TEST_SHARED_LOGIN"}}},
        "two": {"credentials": {"default": {"env": "FIBER_TEST_SHARED_LOGIN"}}},
    }}));
    for vars in [vec![], vec![("FIBER_TEST_SHARED_LOGIN", "k")]] {
        with_environment(
            "configured_overlapping_logins_switch_both_providers_on",
            &vars,
            |_| {
                let catalogue = cached_list(&setup);
                let expected = if vars.is_empty() {
                    vec![]
                } else {
                    vec!["one/m1", "two/m2"]
                };
                assert_eq!(references(&catalogue), expected);
            },
        );
    }
}

#[test]
fn a_data_model_at_an_unlisted_url_is_left_out_with_a_notice() {
    let setup = Setup::new("fiber-model-list-unlisted-data");
    setup.install_data("acme-ext", "acme", &["m1"], &json!({}));
    // A second model at a URL the manifest never declares: the
    // base-URL-literal declaration behind loaded data leaves it out.
    let file = setup.home().join("extensions/acme-ext/providers/acme.json");
    let mut data: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    data["models"].as_array_mut().unwrap().push(json!({
        "id": "m2", "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:9/v1", "context_window": 1000,
    }));
    std::fs::write(&file, data.to_string()).unwrap();
    let catalogue = cached_list(&setup);
    assert_eq!(references(&catalogue), ["acme/m1"]);
    assert_eq!(catalogue.notices.len(), 1, "{:?}", catalogue.notices);
    assert!(
        catalogue.notices[0].message.contains("acme/m2"),
        "{:?}",
        catalogue.notices
    );
}

#[test]
fn a_logged_out_unconfigured_provider_leaks_no_group() {
    assert!(
        std::env::var_os(HUB_ENV_HOST).is_none(),
        "the test process lacks {HUB_ENV_HOST}"
    );
    let setup = Setup::new("fiber-model-list-logged-out-unconfigured");
    install_placeholder(&setup, "acme-ext", "acme", HUB_ENV_HOST);
    // Logged out again: the last label's deletion leaves the directory
    // and lock behind, but no login.
    assert!(
        config::delete_credential(&setup.home(), "acme", "default").unwrap(),
        "the fixture seeds one login"
    );
    let called = Cell::new(false);
    // No value for `workspace` either: the presence gate clears the
    // provider's models before the fill, so no per-model group leaks
    // through.
    let (providers, _config, others, not_host, groups) = super::model_lists_grouped(
        &setup.home(),
        &setup.workspace(),
        ModelLists::Cached,
        &unloaded(&called),
        &fakes::children::grouped_output,
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap();
    // The provider stays named, but its models are gone before the fill,
    // so no per-model group leaks through.
    let kept: Vec<&str> = providers.names().collect();
    assert_eq!(kept, ["acme"]);
    let data = providers.get("acme").expect("the install names acme");
    assert!(data.models.is_empty());
    assert!(others.is_empty(), "{others:?}");
    assert!(not_host.is_empty(), "{not_host:?}");
    assert!(groups.is_empty(), "{groups:?}");
}
