//! `fiber models`: the text table, `--json` lines, the substring search,
//! the marked default and the no-provider sentence, against a temporary
//! Fiber home.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code; a failure is the test's"
)]

use crate::test_support::{
    approve_repo, declare_repo, never_repo, repo_data, repo_manifest, write_record,
};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use crate::CliError;
use contract::clock::Clock;
use serde_json::{Value, json};

use super::{providers_and_config, refresh_named, refresh_run, refresh_run_with_fetch, run};
use fakes::{Deadline, NoLock};

pub(crate) fn set_source_mtime(dir: &std::path::Path, mtime: std::time::SystemTime) {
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

#[test]
fn models_omit_notices_for_uninstalled_configured_hooks() {
    let setup = Setup::new();
    let dir = setup.home().join("config");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("hooks.json"), json!({"hooks":{"quiet":{"point":"session_start","command":"true","timeout":1000,"on_failure":"non-blocking"}}}).to_string()).unwrap();
    let no_spawn = |_| Ok(());
    let (result, _, err) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(!err.contains("hooks"), "{err}");
}

#[test]
fn models_omit_notices_for_an_invalid_configured_hook_entry() {
    let setup = Setup::new();
    let name = config::full_name("hooks");
    let dir = setup
        .home()
        .join("extensions")
        .join(config::dir_name(&name));
    fs::create_dir_all(&dir).unwrap();
    let manifest =
        json!({"name": name, "version": "v0.0.0", "fiber": "0.0.0", "api": extensions::API});
    fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    fs::write(
        dir.join("init.lua"),
        include_str!("../../../extensions/hooks/init.lua"),
    )
    .unwrap();
    write_record(&dir);
    fs::create_dir_all(setup.home().join("config")).unwrap();
    fs::write(setup.home().join("config/hooks.json"), json!({"hooks":{"quiet":{"point":"before_tool","tools":[],"command":"true","timeout":1000,"on_failure":"non-blocking"}}}).to_string()).unwrap();
    let no_spawn = |_| Ok(());
    let (result, _, err) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(!err.contains("hook not registered"), "{err}");
}

#[test]
fn models_composition_parity() {
    let setup = Setup::new();
    let models = json!([{
        "id": "m",
        "protocol": "openai-responses",
        "base_url": "https://{host}.example/v1",
        "context_window": 1000
    }]);
    setup.install("acme-ext", "acme", &models);
    let provider = setup.home().join("extensions/acme-ext/providers/acme.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&provider).unwrap()).unwrap();
    data["placeholders"] = json!({"host": {}});
    data["models_dev"] = json!({"source": "acme", "pins": {}});
    fs::write(provider, data.to_string()).unwrap();
    setup.write_config(&json!({
        "model": "acme/m",
        "model_lists": {"models_dev": true}
    }));
    fs::create_dir_all(setup.home().join("config")).unwrap();
    fs::write(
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

    let no_spawn = |_| Ok(());
    let (result, out, err) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap_or_else(|error| panic!("fiber models failed: {error}; {err}"));
    let row: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(row["model"], "acme/m");
    assert_eq!(row["context_window"], 16000);
}

#[test]
fn models_fail_closed_on_a_placeholder_settings_error() {
    let setup = Setup::new();
    let models = json!([{
        "id": "m",
        "protocol": "openai-responses",
        "base_url": "https://{host}.example/v1",
        "context_window": 1000
    }]);
    setup.install("acme-ext", "acme", &models);
    let provider = setup.home().join("extensions/acme-ext/providers/acme.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&provider).unwrap()).unwrap();
    data["placeholders"] = json!({"host": {}});
    fs::write(provider, data.to_string()).unwrap();
    setup.write_config(&json!({"model": "acme/m"}));
    fs::create_dir_all(setup.home().join("config")).unwrap();
    fs::write(setup.home().join("config/acme-ext.json"), "not JSON").unwrap();

    let no_spawn = |_| Ok(());
    let (result, _, _) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    let error = result.expect_err("a broken placeholder setting prevents a model list");
    assert_eq!(error.code(), contract::ErrorCode::ConfigInvalid);
    assert!(
        error.to_string().contains("config/acme-ext.json"),
        "{error}"
    );
}

#[test]
fn catalogue_and_cached_model_lists_follow_project_configuration() {
    fakes::within(
        "project model catalogue",
        Deadline::after(Duration::from_secs(10)),
        || {
            let setup = Setup::new();
            let model = json!([{"id":"m", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}]);
            setup.install("acme", "p", &model);
            setup.install("other", "other", &model);
            setup.write_config(&json!({"extensions":{"acme":{"enabled":false}}}));
            config::write_model_cache(&setup.home(), "p", &model).unwrap();
            let (providers, _, notices) =
                providers_and_config(&setup.home(), &setup.workspace()).unwrap();
            assert!(notices.is_empty());
            // Only the provider part ignores `enabled`: both logged-in
            // providers list however the package is switched.
            assert_eq!(providers.names().collect::<Vec<_>>(), ["other", "p"]);
            let (providers, _, notices) = crate::model_lists::model_lists(
                &setup.home(),
                &setup.workspace(),
                crate::model_lists::ModelLists::Cached,
                &|_| unreachable!("cached lists start no extensions"),
                &fakes::children::grouped_output,
                &*fakes::clock::FakeClock::new(),
            )
            .unwrap();
            assert!(notices.is_empty());
            assert_eq!(providers.names().collect::<Vec<_>>(), ["other", "p"]);
            let (_, project) = crate::project_of(&setup.home(), &setup.workspace()).unwrap();
            config::set(
                &setup.home(),
                &setup.workspace(),
                &project,
                config::Layer::Project,
                "extensions.acme.enabled",
                json!(true),
            )
            .unwrap();
            let (providers, _, _) =
                providers_and_config(&setup.home(), &setup.workspace()).unwrap();
            assert_eq!(providers.names().collect::<Vec<_>>(), ["other", "p"]);
            let other_workspace = setup.root.path().join("elsewhere");
            fs::create_dir(&other_workspace).unwrap();
            let (providers, _, _) = providers_and_config(&setup.home(), &other_workspace).unwrap();
            assert_eq!(providers.names().collect::<Vec<_>>(), ["other", "p"]);
        },
    );
}

#[test]
fn malformed_disabled_provider_data_fails_the_refresh_load() {
    fakes::within(
        "filtered background model refresh",
        Deadline::after(Duration::from_secs(20)),
        || {
            let setup = Setup::new();
            setup.install_lua("enabled", "good", &lua_list("new"));
            setup.install_lua("disabled", "bad", &lua_list("unwanted"));
            let old = json!([{"id":"old", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}]);
            let clock = fakes::clock::FakeClock::new();
            for provider in ["good", "bad"] {
                write_stale_cache(&setup.home(), provider, &old, clock.wall());
            }
            setup.write_config(&json!({"extensions":{"disabled":{"enabled":false}}}));
            fs::write(
                setup.home().join("extensions/disabled/providers/bad.json"),
                "not JSON",
            )
            .unwrap();
            let before = fs::read(setup.home().join("cache/models/bad.json")).unwrap();
            // Malformed provider data fails the load however the package
            // is switched, so the refresh child refreshes nothing at all.
            refresh_run(
                &setup.home(),
                &setup.workspace(),
                &["good".into(), "bad".into()],
                clock,
                std::sync::Arc::new(NoLock),
                &fakes::children::grouped_output,
            );
            let kept = config::read_model_cache(&setup.home(), "good")
                .unwrap()
                .unwrap();
            assert_eq!(
                kept.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
                ["old"]
            );
            assert_eq!(
                fs::read(setup.home().join("cache/models/bad.json")).unwrap(),
                before
            );
        },
    );
}

/// Fiber home and a workspace in a temporary directory, removed on drop.
struct Setup {
    root: fakes::TempDir,
}

impl Setup {
    fn new() -> Self {
        let setup = Self {
            root: fakes::TempDir::new("fiber-models"),
        };
        fs::create_dir_all(setup.home()).unwrap();
        fs::create_dir_all(setup.root.path().join("workspace")).unwrap();
        setup.write_config(&json!({"model_lists":{"models_dev":false}}));
        setup
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn workspace(&self) -> PathBuf {
        self.root.path().join("workspace")
    }

    /// Installs the extension `extension` registering the provider `name`
    /// with these models. The manifest declares the models' distinct
    /// `base_url`s. A positive fixture is logged in: the presence gate
    /// needs a stored login for its models to list.
    fn install(&self, extension: &str, name: &str, models: &Value) {
        let dir = self.home().join("extensions").join(extension);
        let data = json!({
            "name": name,
            "models": models,
        });
        let mut urls: Vec<&str> = models
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("base_url").and_then(Value::as_str))
            .collect();
        urls.sort();
        urls.dedup();
        let mut manifest = json!({
            "name": extension,
            "version": "v0.0.0",
            "fiber": "0.0.0",
            "api": extensions::API,
        });
        manifest["providers"] =
            Value::Object([(name.to_owned(), json!(urls))].into_iter().collect());
        fs::create_dir_all(dir.join("providers")).unwrap();
        fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
        write_record(&dir);
        config::store_credential(
            &self.home(),
            name,
            "default",
            &config::Secret::new("test".into()),
        )
        .unwrap();
        fs::write(
            dir.join("providers").join(format!("{name}.json")),
            data.to_string(),
        )
        .unwrap();
    }

    fn write_config(&self, value: &Value) {
        fs::write(self.home().join("config.json"), value.to_string()).unwrap();
    }

    /// Runs the command with in-memory writers.
    fn run(
        &self,
        search: Option<&str>,
        json: bool,
        spawn: &dyn Fn(Vec<String>) -> std::io::Result<()>,
        clock: std::sync::Arc<dyn contract::clock::Clock>,
    ) -> (Result<(), CliError>, String, String) {
        self.run_in(&self.workspace(), search, json, spawn, clock)
    }

    /// Runs the command in `workspace` with in-memory writers.
    fn run_in(
        &self,
        workspace: &std::path::Path,
        search: Option<&str>,
        json: bool,
        spawn: &dyn Fn(Vec<String>) -> std::io::Result<()>,
        clock: std::sync::Arc<dyn contract::clock::Clock>,
    ) -> (Result<(), CliError>, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let home = self.home();
        let result = run(
            &self.home(),
            workspace,
            search,
            json,
            &mut out,
            &mut err,
            &|config: &config::Config, repository: extensions::RepositorySet| {
                let locks: std::sync::Arc<dyn contract::files::PathLock> =
                    std::sync::Arc::new(NoLock);
                extensions::SessionExtensions::load_repository(
                    &home,
                    config,
                    std::sync::Arc::clone(&clock),
                    locks,
                    None,
                    extensions::StateSeed::new(),
                    repository,
                    None,
                )
            },
            spawn,
            std::sync::Arc::clone(&clock),
            &fakes::children::grouped_output,
        );
        (
            result,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    /// Installs the Lua extension `extension` registering the provider
    /// `name` whose `models()` returns the Lua list `models`, with no
    /// `credential`: the session's key lookup supplies its key.
    fn install_lua_without_credential(&self, extension: &str, name: &str, models: &str) {
        self.install_lua_inner(extension, name, models, false);
    }

    /// Installs the Lua extension `extension` registering the provider
    /// `name` whose `models()` returns the Lua list `models`. The manifest
    /// declares `name` with every `base_url` literal the list holds. A
    /// positive fixture is logged in: the presence gate needs a stored
    /// login for discovery to run.
    fn install_lua(&self, extension: &str, name: &str, models: &str) {
        self.install_lua_inner(extension, name, models, true);
        config::store_credential(
            &self.home(),
            name,
            "default",
            &config::Secret::new("test".into()),
        )
        .unwrap();
    }

    fn install_lua_inner(&self, extension: &str, name: &str, models: &str, with_credential: bool) {
        let src = self.root.path().join("src").join(extension);
        fs::create_dir_all(&src).unwrap();
        let mut urls: Vec<&str> = Vec::new();
        for part in models.split("base_url = \"").skip(1) {
            if let Some(url) = part.split('"').next()
                && !urls.contains(&url)
            {
                urls.push(url);
            }
        }
        urls.sort();
        let mut manifest = json!({
            "name": extension,
            "version": "v0.0.0",
            "fiber": "0.0.0",
            "api": extensions::API,
        });
        manifest["providers"] =
            Value::Object([(name.to_owned(), json!(urls))].into_iter().collect());
        fs::write(src.join("extension.json"), manifest.to_string()).unwrap();
        let credential = if with_credential {
            "credential = { timeout = 1000, \
             run = function() return { token = \"t\", expires_at = 1893456000 } end }, "
        } else {
            ""
        };
        fs::write(
            {
                fs::create_dir_all(src.join("providers")).unwrap();
                src.join("providers").join(format!("{name}.lua"))
            },
            format!(
                "fiber.provider(\"{name}\", {{ {credential}models = {{ timeout = 1000, \
                 run = function() return {models} end }} }})\n"
            ),
        )
        .unwrap();
        let clock = fakes::clock::FakeClock::new();
        let plan = extensions::plan(
            &self.home(),
            &extensions::Request::Path(src),
            "0.0.0",
            &extensions::Origin::github(),
            &*clock,
        )
        .unwrap_or_else(|error| {
            report_extension_lock_holder(&self.home());
            panic!("install_lua_inner({extension}) plan failed: {error}");
        });
        plan.commit().unwrap_or_else(|error| {
            report_extension_lock_holder(&self.home());
            panic!("install_lua_inner({extension}) commit failed: {error}")
        });
    }
}

// Emit lock diagnostics only on install failure; prefer the lock file's PID,
// falling back to Linux `lsof` when its contents do not identify the holder.
#[allow(
    clippy::print_stderr,
    reason = "failure-only lock diagnostics identify a future flaky test sighting"
)]
fn report_extension_lock_holder(home: &std::path::Path) {
    let lock = config::extensions_dir(home).join(".lock");
    let file_pid = fs::read_to_string(&lock).ok().and_then(|contents| {
        contents
            .lines()
            .find_map(|line| line.trim().parse::<u32>().ok())
    });
    let pid = file_pid.or_else(|| {
        std::process::Command::new("lsof")
            .args(["-t", "--"])
            .arg(&lock)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|output| {
                output
                    .lines()
                    .find_map(|line| line.trim().parse::<u32>().ok())
            })
    });
    eprintln!(
        "extension lock holder: path={} pid={}",
        lock.display(),
        pid.map_or_else(|| "unknown".to_owned(), |pid| pid.to_string())
    );
}

/// The two-provider home the text and JSON tests share: `acme/big` with a
/// context window and prices, `localhost/tiny` with neither.
fn two_provider_setup() -> Setup {
    let setup = Setup::new();
    setup.install(
        "acme",
        "acme",
        &json!([{
            "id": "big",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 200000,
            "cost": {"input": 3.0, "output": 15.0},
        }]),
    );
    setup.install(
        "localhost",
        "localhost",
        &json!([{
            "id": "tiny",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 4000,
        }]),
    );
    setup.write_config(&json!({"model": "acme/big"}));
    setup
}

#[test]
fn an_unknown_config_key_prints_its_notice_as_one_line() {
    let setup = two_provider_setup();
    setup.write_config(&json!({"model": "acme/big", "frobnicate": 1}));
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(
        out.lines()
            .any(|line| line == "* acme/big        200000   3       15"),
        "{out:?}"
    );
    assert_eq!(
        err,
        format!(
            "{}: ignored `frobnicate`, which this Fiber does not know.\n",
            setup.home().join("config.json").display()
        )
    );
}

#[test]
fn a_failing_entry_script_prints_its_notice_as_one_line() {
    let setup = two_provider_setup();
    let src = setup.root.path().join("src").join("broken");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("extension.json"),
        json!({
            "name": "broken",
            "version": "v0.0.0",
            "fiber": "0.0.0",
            "api": extensions::API,
        })
        .to_string(),
    )
    .unwrap();
    fs::write(src.join("init.lua"), "error(\"entry boom\")\n").unwrap();
    extensions::plan(
        &setup.home(),
        &extensions::Request::Path(src),
        "0.0.0",
        &extensions::Origin::github(),
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap()
    .commit()
    .unwrap();
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(out.contains("acme/big"), "{out:?}");
    assert_eq!(err.lines().count(), 1, "{err:?}");
    assert!(err.contains("entry boom"), "{err:?}");
}

#[test]
fn the_text_table_marks_exactly_the_default_row() {
    let setup = two_provider_setup();
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(err, "");
    assert_eq!(
        out,
        "  model           context  in $/M  out $/M\n\
         * acme/big        200000   3       15\n\
         \x20 localhost/tiny  4000     -       -\n"
    );
}

#[test]
fn json_prints_the_same_rows_in_the_same_order() {
    let setup = two_provider_setup();
    let (result, out, err) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(err, "");
    assert_eq!(
        out,
        "{\"model\":\"acme/big\",\"context_window\":200000,\
         \"input\":3.0,\"output\":15.0,\"default\":true}\n\
         {\"model\":\"localhost/tiny\",\"context_window\":4000,\
         \"input\":null,\"output\":null,\"default\":false}\n"
    );
}

#[test]
fn the_search_matches_provider_slash_model_without_regard_to_case() {
    let setup = two_provider_setup();
    for search in ["acme", "ACME", "Big", "acme/b", "localhost/t"] {
        let (result, out, err) = setup.run(
            Some(search),
            false,
            &no_spawn,
            fakes::clock::FakeClock::new(),
        );
        result.unwrap();
        assert_eq!(err, "", "{search}");
        assert_eq!(out.lines().count(), 2, "{search}: {out:?}");
        assert!(
            out.lines()
                .all(|line| line.contains(&search.to_ascii_lowercase())
                    || line.starts_with("  model")),
            "{search}: {out:?}"
        );
    }
    let (result, out, err) = setup.run(
        Some("acme"),
        true,
        &no_spawn,
        fakes::clock::FakeClock::new(),
    );
    result.unwrap();
    assert_eq!(err, "");
    assert_eq!(out.lines().count(), 1);
    assert!(out.contains("\"acme/big\""), "{out:?}");
}

#[test]
fn a_search_with_no_match_prints_nothing() {
    let setup = two_provider_setup();
    for json in [false, true] {
        let (result, out, err) = setup.run(
            Some("nothing-matches-this"),
            json,
            &no_spawn,
            fakes::clock::FakeClock::new(),
        );
        result.unwrap();
        assert_eq!(out, "", "json={json}");
        assert_eq!(err, "", "json={json}");
    }
}

#[test]
fn a_bare_id_as_the_default_marks_the_providers_row() {
    let setup = two_provider_setup();
    setup.write_config(&json!({"model": "big"}));
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(err, "");
    assert!(
        out.lines()
            .any(|line| line == "* acme/big        200000   3       15"),
        "{out:?}"
    );
    let (result, out, _) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(out.contains("\"default\":true"), "{out:?}");
}

#[test]
fn a_default_that_does_not_resolve_marks_no_row_and_is_not_an_error() {
    for model in [json!({"model": "acme/missing"}), json!({})] {
        let setup = two_provider_setup();
        setup.write_config(&model);
        let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
        result.unwrap();
        assert_eq!(err, "");
        assert!(!out.lines().any(|line| line.starts_with('*')), "{out:?}");
        assert_eq!(out.lines().count(), 3, "{out:?}");
        let (result, out, _) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
        result.unwrap();
        assert!(!out.contains("\"default\":true"), "{out:?}");
    }
}

#[test]
fn a_cacheless_logged_out_lua_provider_is_installed_without_loading_its_vm() {
    let setup = Setup::new();
    setup.install_lua_without_credential("only-lua", "acme", "error('must not discover')");
    for json in [false, true] {
        let (result, out, err) = setup.run(None, json, &no_spawn, fakes::clock::FakeClock::new());
        result.unwrap();
        assert_eq!(out, "");
        assert_eq!(err, "");
    }
    assert!(!setup.home().join("cache/models/acme.json").exists());
}

#[test]
fn with_no_provider_it_names_extension_install_on_stderr() {
    let setup = Setup::new();
    for json in [false, true] {
        let (result, out, err) = setup.run(None, json, &no_spawn, fakes::clock::FakeClock::new());
        result.unwrap();
        assert_eq!(out, "", "json={json}");
        assert_eq!(
            err, "No provider is installed. Run `fiber extension install <name>` to install one.\n",
            "json={json}"
        );
    }
}

#[test]
fn an_installed_but_logged_out_provider_prints_no_models_and_no_install_notice() {
    let setup = Setup::new();
    setup.install(
        "acme-ext",
        "acme",
        &json!([{
            "id": "m1",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000,
        }]),
    );
    // Logged out again: installed, but switched off.
    assert!(
        config::delete_credential(&setup.home(), "acme", "default").unwrap(),
        "the fixture seeds one login"
    );
    for json in [false, true] {
        let (result, out, err) = setup.run(None, json, &no_spawn, fakes::clock::FakeClock::new());
        result.unwrap();
        assert_eq!(out, "", "json={json}");
        assert!(
            !err.contains("No provider is installed"),
            "installed, only logged out: {err:?}"
        );
        assert_eq!(err, "", "json={json}");
    }
}

#[test]
fn a_tiered_model_shows_its_base_prices() {
    let setup = Setup::new();
    setup.install(
        "acme",
        "acme",
        &json!([{
            "id": "big",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000,
            "cost": {
                "input": 1.25,
                "output": 0.3,
                "tiers": [{
                    "input_tokens_above": 100000,
                    "input": 50.0,
                    "output": 60.0,
                    "cache_read": 5.0,
                    "cache_write": 6.0,
                }],
            },
        }]),
    );
    setup.write_config(&json!({"model": "acme/big"}));
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(err, "");
    assert_eq!(
        out,
        "  model     context  in $/M  out $/M\n\
         * acme/big  1000     1.25    0.3\n"
    );
    let (result, out, _) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(
        out,
        "{\"model\":\"acme/big\",\"context_window\":1000,\
         \"input\":1.25,\"output\":0.3,\"default\":true}\n"
    );
}

#[test]
fn a_model_listed_twice_prints_two_rows_and_marks_only_the_first() {
    let setup = Setup::new();
    setup.install(
        "acme",
        "acme",
        &json!([
            {
                "id": "big",
                "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1",
                "context_window": 7,
                "cost": {"input": 1.0, "output": 2.0},
            },
            {
                "id": "big",
                "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1",
                "context_window": 7,
                "cost": {"input": 1.0, "output": 2.0},
            },
        ]),
    );
    setup.write_config(&json!({"model": "acme/big"}));
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(err, "");
    assert_eq!(
        out,
        "  model     context  in $/M  out $/M\n\
         * acme/big  7        1       2\n\
         \x20 acme/big  7        1       2\n"
    );
    let (result, out, _) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(
        out,
        "{\"model\":\"acme/big\",\"context_window\":7,\
         \"input\":1.0,\"output\":2.0,\"default\":true}\n\
         {\"model\":\"acme/big\",\"context_window\":7,\
         \"input\":1.0,\"output\":2.0,\"default\":false}\n"
    );
}

/// How long a refresh worker may run before the test fails: the refresh
/// joins its threads on a worker and receives completion under this one
/// named deadline.
const REFRESH_DEADLINE: Duration = Duration::from_secs(60);

/// How long the spawn stub may take to record its arguments: a fresh
/// executable can stall on macOS, so the crate's usual child deadline.
#[cfg(unix)]
const SPAWN_DEADLINE: Duration = Duration::from_secs(60);

/// The child's marker: set, the test runs `models` and exits with its code.
const CHILD: &str = "FIBER_CLI_TEST_CHILD";

/// How long a re-run child may run before the test kills its group and
/// fails: half of nextest's per-test timeout less the cleanup bound. It
/// also bounds the `mkfifo` wait below.
const CHILD_DEADLINE: Duration = Duration::from_secs(50);

/// How long a killed child may take to be reaped.
const REAP_DEADLINE: Duration = Duration::from_secs(10);

/// Waits for `child`, the leader of its own process group, at most
/// `deadline`, and returns its exit status. A watchdog on that group kills
/// it if the test process dies first, so a hung or broken run leaves
/// nothing behind. On expiry the test kills the group, checks within
/// [`REAP_DEADLINE`] that the child was reaped as killed, and fails
/// naming `what`.
#[track_caller]
fn reap_group_leader(
    mut child: std::process::Child,
    deadline: Duration,
    what: &str,
) -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    let group = child.id();
    let watchdog = fakes::Watchdog::group(group);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || done.send(child.wait()));
    if let Ok(status) = Deadline::after(deadline).recv(&finished) {
        watchdog.stand_down(fakes::Deadline::after(REAP_DEADLINE));
        return status.unwrap();
    }
    fakes::kill_group(group, "KILL").unwrap();
    let killed = Deadline::after(REAP_DEADLINE)
        .recv(&finished)
        .map(|status| status.map(|status| status.signal()));
    assert!(
        matches!(killed, Ok(Ok(Some(9)))),
        "{what} was not reaped as killed within {REAP_DEADLINE:?}: {killed:?}"
    );
    panic!("waited {deadline:?} for {what} to exit");
}

#[test]
fn models_omits_catalog_deprecated_rows_but_keeps_other_models() {
    let setup = Setup::new();
    let models = json!([
        {"id":"retired", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000},
        {"id":"active", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}
    ]);
    setup.install("acme-ext", "acme", &models);
    let provider_file = setup.home().join("extensions/acme-ext/providers/acme.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&provider_file).unwrap()).unwrap();
    data["models_dev"] = json!({"source":"acme"});
    fs::write(provider_file, data.to_string()).unwrap();
    setup.write_config(&json!({"model_lists":{"models_dev":true,"refresh_after":"1h"}}));
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("acme", json!({"retired":{"status":"deprecated"}})),
    )
    .unwrap();

    let (result, stdout, _) = setup.run(None, false, &|_| Ok(()), fakes::clock::FakeClock::new());

    assert!(result.is_ok());
    assert!(!stdout.contains("acme/retired"), "{stdout}");
    assert!(stdout.contains("acme/active"), "{stdout}");
}

#[test]
fn models_exits_zero_and_prints_the_row() {
    // Runs in a child with a Fiber home holding one provider, so the exit
    // code is `models`' own. The parent checks the code and the row: a code
    // alone would not catch a `models` that returns 0 without printing.
    if std::env::var_os(CHILD).is_some() {
        std::process::exit(super::models(
            None,
            false,
            fakes::clock::FakeClock::new(),
            std::sync::Arc::new(NoLock),
            Ok(std::env::current_exe().unwrap()),
            &fakes::children::grouped_output,
        ));
    }
    let setup = Setup::new();
    setup.install(
        "acme",
        "acme",
        &json!([{
            "id": "big",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000,
        }]),
    );
    let name = module_path!().split_once("::").unwrap().1;
    let output = fakes::rerun_prepared(
        &format!("{name}::models_exits_zero_and_prints_the_row"),
        &[(CHILD, "1")],
        Deadline::after(CHILD_DEADLINE),
        |command| {
            command
                .env("FIBER_HOME", setup.home())
                .current_dir(setup.workspace());
        },
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("acme/big"), "{stdout:?}");
}

#[test]
fn models_with_a_relative_fiber_home_is_a_usage_failure() {
    // `FIBER_HOME` must be an absolute path, so a relative one fails before
    // anything is read. It runs in a child so the process's own `FIBER_HOME`
    // cannot change the outcome.
    if std::env::var_os(CHILD).is_some() {
        std::process::exit(super::models(
            None,
            false,
            fakes::clock::FakeClock::new(),
            std::sync::Arc::new(NoLock),
            Ok(std::env::current_exe().unwrap()),
            &fakes::children::grouped_output,
        ));
    }
    let setup = Setup::new();
    let name = module_path!().split_once("::").unwrap().1;
    let output = fakes::rerun_prepared(
        &format!("{name}::models_with_a_relative_fiber_home_is_a_usage_failure"),
        &[(CHILD, "1"), ("FIBER_HOME", "relative")],
        Deadline::after(CHILD_DEADLINE),
        |command| {
            command.current_dir(setup.workspace());
        },
    );
    // `FIBER_HOME must be an absolute path` is a usage error.
    assert_eq!(output.status.code(), Some(2), "{output:?}");
}

/// The recorded executable the child passes as `models`' own path.
const RECORDED: &str = "FIBER_CLI_TEST_RECORDED";

#[test]
#[cfg(unix)]
fn models_spawns_its_refresh_child_from_the_recorded_path() {
    // Runs in a child with a Fiber home holding a stale Lua provider, so
    // `models` spawns its refresh child and exits 0 without waiting. The
    // recorded path is a stub script writing its arguments to a file, so
    // the parent knows which binary `models` re-ran: a `models` that asks
    // the OS for its own path re-runs the test binary instead, and the
    // stub's file stays empty.
    use std::os::unix::fs::PermissionsExt;
    if std::env::var_os(CHILD).is_some() {
        let recorded = PathBuf::from(std::env::var_os(RECORDED).unwrap());
        std::process::exit(super::models(
            None,
            false,
            fakes::clock::FakeClock::new(),
            std::sync::Arc::new(NoLock),
            Ok(recorded),
            &fakes::children::grouped_output,
        ));
    }
    let setup = Setup::new();
    setup.install_lua("acme-lua", "acme", &lua_list("new"));
    let clock = fakes::clock::FakeClock::new();
    write_stale_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
        clock.wall(),
    );
    let dir = fakes::TempDir::new("fiber-models-recorded");
    let fifo = dir.path().join("fifo");
    let stub = dir.path().join("stub.sh");
    std::fs::write(
        &stub,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n", fifo.display()),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    fakes::fifo(&fifo);
    // The stub's write blocks until a reader opens the FIFO, and the
    // reader gets EOF when the stub exits: completion is the signal.
    let (fifo_tx, fifo_rx) = mpsc::channel();
    thread::spawn(move || fifo_tx.send(std::fs::read_to_string(&fifo).unwrap()));
    let name = module_path!().split_once("::").unwrap().1;
    let output = fakes::rerun_prepared(
        &format!("{name}::models_spawns_its_refresh_child_from_the_recorded_path"),
        &[(CHILD, "1")],
        Deadline::after(CHILD_DEADLINE),
        |command| {
            command
                .env("FIBER_HOME", setup.home())
                .env(RECORDED, &stub)
                .current_dir(setup.workspace());
        },
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("acme/old"), "{stdout:?}");
    // The stub writes its arguments to the FIFO and exits, detached in
    // its own process group: the read completes when the stub runs, and
    // the deadline fails the test when a mutant skips the spawn.
    let Ok(args) = Deadline::after(SPAWN_DEADLINE).recv(&fifo_rx) else {
        panic!("the recorded stub never ran the refresh child");
    };
    assert!(
        args.contains("refresh-model-lists") && args.contains("acme"),
        "{args:?}"
    );
}

#[test]
fn models_with_an_unusable_recorded_path_still_prints_from_the_cache() {
    // A spawn that fails is ignored: `fiber models` still prints from
    // the cache and exits 0. It runs in a child so the process's own
    // `FIBER_HOME` cannot change the outcome.
    if std::env::var_os(CHILD).is_some() {
        std::process::exit(super::models(
            None,
            false,
            fakes::clock::FakeClock::new(),
            std::sync::Arc::new(NoLock),
            Err("the running binary: gone".to_owned()),
            &fakes::children::grouped_output,
        ));
    }
    let setup = Setup::new();
    setup.install_lua("acme-lua", "acme", &lua_list("new"));
    let clock = fakes::clock::FakeClock::new();
    write_stale_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
        clock.wall(),
    );
    let name = module_path!().split_once("::").unwrap().1;
    let output = fakes::rerun_prepared(
        &format!("{name}::models_with_an_unusable_recorded_path_still_prints_from_the_cache"),
        &[(CHILD, "1")],
        Deadline::after(CHILD_DEADLINE),
        |command| {
            command
                .env("FIBER_HOME", setup.home())
                .current_dir(setup.workspace());
        },
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("acme/old"), "{stdout:?}");
}

#[test]
fn a_lua_providers_discovered_models_are_listed_with_no_cached_copy() {
    let setup = Setup::new();
    setup.install_lua(
        "acme-lua",
        "acme",
        "{ { id = \"m\", protocol = \"openai-responses\", \
         base_url = \"http://127.0.0.1:1/v1\", context_window = 8000 } }",
    );
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(err, "");
    assert!(
        out.lines()
            .any(|line| line.contains("acme/m") && line.contains("8000")),
        "{out:?}"
    );
    let (result, out, err) = setup.run(
        Some("acme"),
        true,
        &no_spawn,
        fakes::clock::FakeClock::new(),
    );
    result.unwrap();
    assert_eq!(err, "");
    assert!(out.contains("\"model\":\"acme/m\""), "{out:?}");
}

/// A spawner that records its calls and fails when told to.
struct Recorder {
    calls: std::sync::Mutex<Vec<Vec<String>>>,
    fail: bool,
}

impl Recorder {
    fn fresh() -> Self {
        Self {
            calls: std::sync::Mutex::new(Vec::new()),
            fail: false,
        }
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
}

impl Recorder {
    fn spawn(&self, providers: Vec<String>) -> std::io::Result<()> {
        self.calls.lock().unwrap().push(providers);
        if self.fail {
            Err(std::io::Error::other("cannot start the refresh child"))
        } else {
            Ok(())
        }
    }
}

/// A spawner for the tests that never refresh: none of them starts one,
/// so any call is a failure.
fn no_spawn(providers: Vec<String>) -> std::io::Result<()> {
    Err(std::io::Error::other(format!(
        "must not refresh: {providers:?}"
    )))
}

// Sets every file and directory under an extension to one mtime.
/// Writes the cached list of `name` and backdates it, so its age reads
/// against `now`.
fn write_stale_cache(home: &std::path::Path, name: &str, list: &Value, now: std::time::SystemTime) {
    config::write_model_cache(home, name, list).unwrap();
    let file = home.join("cache/models").join(format!("{name}.json"));
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(now - std::time::Duration::from_secs(25 * 60 * 60))
        .unwrap();
}

fn lua_list(id: &str) -> String {
    format!(
        "{{ {{ id = \"{id}\", protocol = \"openai-responses\", \
         base_url = \"http://127.0.0.1:1/v1\", context_window = 1000 }} }}"
    )
}

#[test]
fn a_stale_list_prints_at_once_and_spawns_its_refresh() {
    let setup = Setup::new();
    setup.install_lua("acme-lua", "acme", &lua_list("new"));
    let clock = fakes::clock::FakeClock::new();
    write_stale_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
        clock.wall(),
    );
    let spawner = Recorder::fresh();
    let (result, out, err) = setup.run(None, false, &|providers| spawner.spawn(providers), clock);
    result.unwrap();
    assert_eq!(err, "");
    assert!(out.contains("acme/old"), "{out:?}");
    assert!(!out.contains("acme/new"), "{out:?}");
    assert_eq!(spawner.calls(), [vec!["acme".to_owned()]]);
}

#[test]
fn a_fresh_list_prints_at_once_and_spawns_nothing() {
    let setup = Setup::new();
    setup.install_lua("acme-lua", "acme", &lua_list("new"));
    let clock = fakes::clock::FakeClock::new();
    config::write_model_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
    )
    .unwrap();
    set_source_mtime(
        &setup.home().join("extensions").join("acme-lua"),
        std::time::SystemTime::UNIX_EPOCH,
    );
    let spawner = Recorder::fresh();
    let (result, out, err) = setup.run(None, false, &|providers| spawner.spawn(providers), clock);
    result.unwrap();
    assert_eq!(err, "");
    assert!(out.contains("acme/old"), "{out:?}");
    assert!(spawner.calls().is_empty());
}

#[test]
fn a_spawn_that_fails_still_prints_from_the_cache() {
    let setup = Setup::new();
    setup.install_lua("acme-lua", "acme", &lua_list("new"));
    let clock = fakes::clock::FakeClock::new();
    write_stale_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
        clock.wall(),
    );
    let spawner = Recorder {
        calls: std::sync::Mutex::new(Vec::new()),
        fail: true,
    };
    let (result, out, err) = setup.run(None, false, &|providers| spawner.spawn(providers), clock);
    result.unwrap();
    assert_eq!(err, "");
    assert!(out.contains("acme/old"), "{out:?}");
    assert_eq!(spawner.calls(), [vec!["acme".to_owned()]]);
}

#[test]
fn the_refresh_child_writes_the_catalogue_and_keeps_it_on_failure() {
    for fail in [false, true] {
        let setup = Setup::new();
        setup.write_config(&json!({"model_lists":{"models_dev":true,"refresh_after":"60s"}}));
        let expected =
            fakes::models_dev_catalog::nested("acme", json!({"m":{"limit":{"context":200}}}));
        let old = fakes::models_dev_catalog::nested("acme", json!({"m":{"limit":{"context":150}}}));
        if fail {
            fakes::write_models_dev(&setup.home(), &old).unwrap();
            let file = config::models_dev_cache_file(&setup.home()).unwrap();
            fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(fakes::clock::FakeClock::new().wall() - Duration::from_secs(61))
                .unwrap();
        }
        let response = expected.clone();
        let fetch: extensions::models_dev::Fetch = Arc::new(move |_, writer| {
            if fail {
                Err("catalog offline".to_owned())
            } else {
                std::io::Write::write_all(writer, &response).map_err(|error| error.to_string())
            }
        });
        let clock = fakes::clock::FakeClock::new();
        let clock: Arc<dyn Clock> = clock;
        let locks: Arc<dyn contract::files::PathLock> = Arc::new(NoLock);

        refresh_run_with_fetch(
            &setup.home(),
            &setup.workspace(),
            &["models.dev".to_owned()],
            clock,
            locks,
            &fakes::children::grouped_output,
            &fetch,
        );

        let cached = config::read_models_dev(&setup.home()).unwrap().unwrap();
        assert_eq!(cached, if fail { old } else { expected });
    }
}

#[test]
fn the_refresh_child_leaves_an_unnamed_uncached_provider_alone() {
    // A named stale provider beside an unrelated credentialed provider
    // with no cache: only the named one refreshes, and nothing runs the
    // other's `models()` synchronously outside the refresh lock. Its list
    // would land in the cache if it ran, so no cache file means no call.
    let setup = Setup::new();
    setup.install_lua("stale-ext", "stale", &lua_list("new"));
    setup.install_lua("other-ext", "other", &lua_list("other-model"));
    let clock = fakes::clock::FakeClock::new();
    write_stale_cache(
        &setup.home(),
        "stale",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
        clock.wall(),
    );
    let home = setup.home();
    let (_, project) = crate::project_of(&home, &setup.workspace()).unwrap();
    let config = config::Config::load(config::Sources {
        home: home.clone(),
        workspace: setup.workspace(),
        project,
        overrides: Vec::new(),
    })
    .unwrap();
    let (providers, _) = extensions::Providers::load(&home).unwrap();
    let loaded = extensions::SessionExtensions::load(
        &home,
        &config,
        clock.clone(),
        std::sync::Arc::new(NoLock),
        None,
    );
    // `refresh_named` joins its refresh threads: run it on a worker and
    // receive completion under one named deadline.
    let (done, finished) = mpsc::channel();
    let refresh_clock = fakes::clock::FakeClock::new();
    // `setup` stays in the parent so its home directory outlives the
    // worker: moving it into the thread would drop the directory while
    // the parent below still reads the cache back.
    let worker_home = setup.home();
    thread::spawn(move || {
        refresh_named(
            &worker_home,
            &["stale".to_owned()],
            &providers,
            &loaded,
            &config,
            &fakes::children::grouped_output,
            refresh_clock.as_ref(),
        );
        done.send(()).unwrap();
    });
    assert!(
        Deadline::after(REFRESH_DEADLINE).recv(&finished).is_ok(),
        "waited {REFRESH_DEADLINE:?} for the refresh child to finish"
    );
    let stale: Vec<config::ModelData> = config::read_model_cache(&home, "stale").unwrap().unwrap();
    assert_eq!(
        stale.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["new"]
    );
    assert!(
        config::read_model_cache(&home, "other").unwrap().is_none(),
        "the unnamed provider's `models()` must not run"
    );
}

#[test]
fn a_list_exactly_refresh_after_old_spawns_nothing() {
    // The boundary `stale_lists` pins: a list whose age equals `max_age`
    // exactly is not stale. The default `refresh_after` is one day, and
    // the fake clock's wall time is whole seconds, so the mtime below
    // reads exactly one day old.
    let setup = Setup::new();
    setup.install_lua("acme-lua", "acme", &lua_list("new"));
    let clock = fakes::clock::FakeClock::new();
    let now = clock.wall();
    config::write_model_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
    )
    .unwrap();
    let file = setup.home().join("cache/models/acme.json");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(now - Duration::from_secs(24 * 60 * 60))
        .unwrap();
    set_source_mtime(
        &setup.home().join("extensions/acme-lua"),
        now - Duration::from_secs(24 * 60 * 60 + 1),
    );
    let spawner = Recorder::fresh();
    let (result, out, err) = setup.run(None, false, &|providers| spawner.spawn(providers), clock);
    result.unwrap();
    assert_eq!(err, "");
    assert!(out.contains("acme/old"), "{out:?}");
    assert!(
        spawner.calls().is_empty(),
        "a list exactly `refresh_after` old is not stale"
    );
}

#[test]
fn a_due_models_dev_catalogue_schedules_the_refresh_child() {
    let setup = Setup::new();
    setup.install(
        "acme-ext",
        "acme",
        &json!([{
            "id": "m",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000,
        }]),
    );
    setup.write_config(&json!({"model_lists":{"models_dev":true}}));
    let spawner = Recorder::fresh();

    let (result, out, err) = setup.run(
        None,
        false,
        &|names| spawner.spawn(names),
        fakes::clock::FakeClock::new(),
    );

    result.unwrap();
    assert_eq!(err, "");
    assert!(out.contains("acme/m"), "{out:?}");
    assert_eq!(spawner.calls(), [vec!["models.dev"]]);
}

#[test]
fn stale_lists_counts_a_configured_command_without_running_it() {
    // `stale_lists` checks the cache age, then presence without running
    // anything: `fresh` has a young cache and `stale` an old one, each
    // with a marker command that would betray a run. `bed` is a
    // `credential_label` provider with an old cache and its own marker
    // command, which presence ignores. Only `stale` is due, and no
    // marker is touched.
    let setup = Setup::new();
    setup.install_lua_without_credential("fresh-ext", "fresh", &lua_list("fresh-model"));
    setup.install_lua_without_credential("stale-ext", "stale", &lua_list("stale-model"));
    setup.install_lua_without_credential("bed-ext", "bed", &lua_list("bed-model"));
    fs::write(
        setup.home().join("extensions/bed-ext/providers/bed.json"),
        json!({
            "name": "bed",
            "credential_label": {"names": "profile", "default": "the environment",
                                 "credential_paths": []},
            "models": [{"id": "bed-model", "protocol": "openai-responses",
                        "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}],
        })
        .to_string(),
    )
    .unwrap();
    let marker = |name: &str| setup.home().join(format!("{name}-ran"));
    let command = |name: &str| json!({"command": ["sh", "-c", format!("touch '{}'; printf {name}-key", marker(name).display())]});
    setup.write_config(&json!({"model_lists":{"models_dev":false}, "providers": {
        "fresh": {"credentials": {"default": command("fresh")}},
        "stale": {"credentials": {"default": command("stale")}},
        "bed": {"credentials": {"default": command("bed")}},
    }}));
    let clock = fakes::clock::FakeClock::new();
    let now = clock.wall();
    set_source_mtime(
        &setup.home().join("extensions/fresh-ext"),
        now - Duration::from_secs(1),
    );
    let max_age = Duration::from_secs(24 * 60 * 60);
    for (name, age) in [
        ("fresh", Duration::ZERO),
        ("stale", Duration::from_secs(25 * 60 * 60)),
        ("bed", Duration::from_secs(25 * 60 * 60)),
    ] {
        config::write_model_cache(
            &setup.home(),
            name,
            &json!([{"id": "old", "protocol": "openai-responses",
                     "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
        )
        .unwrap();
        let file = setup.home().join(format!("cache/models/{name}.json"));
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(now - age)
            .unwrap();
    }
    let (mut providers, config, _) =
        providers_and_config(&setup.home(), &setup.workspace()).unwrap();
    // Lua-only providers join the registry through the session, as `run`
    // does: their caches are written, so no `models()` runs here.
    let loaded = extensions::SessionExtensions::load(
        &setup.home(),
        &config,
        clock.clone(),
        std::sync::Arc::new(NoLock),
        None,
    );
    providers.add_session(&loaded, &config, &fakes::children::grouped_output, &|_| {
        None
    });
    let stale = super::stale_lists(&setup.home(), &providers, &config, max_age, now);
    assert_eq!(stale, ["stale".to_owned()]);
    for name in ["fresh", "stale", "bed"] {
        assert!(
            !marker(name).exists(),
            "presence runs no command for {name}"
        );
    }
}

#[test]
fn stale_lists_uses_source_mtime_as_well_as_cache_age() {
    for (cache_offset, source_offset, expected) in [
        (2_i64, 1_i64, true),
        (1, 2, false),
        (25 * 60 * 60, 25 * 60 * 60 + 1, true),
    ] {
        let setup = Setup::new();
        setup.install_lua("acme-lua", "acme", &lua_list("old"));
        let clock = fakes::clock::FakeClock::new();
        let now = clock.wall();
        config::write_model_cache(
            &setup.home(),
            "acme",
            &json!([{"id":"cached", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}]),
        )
        .unwrap();
        let cache_mtime = now - Duration::from_secs(u64::try_from(cache_offset).unwrap());
        fs::File::options()
            .write(true)
            .open(setup.home().join("cache/models/acme.json"))
            .unwrap()
            .set_modified(cache_mtime)
            .unwrap();
        set_source_mtime(
            &setup.home().join("extensions/acme-lua"),
            now - Duration::from_secs(u64::try_from(source_offset).unwrap()),
        );
        let spawner = Recorder::fresh();
        let (result, _, err) = setup.run(None, false, &|names| spawner.spawn(names), clock);
        result.unwrap();
        assert_eq!(err, "");
        assert_eq!(
            !spawner.calls().is_empty(),
            expected,
            "cache offset {cache_offset}s, source offset {source_offset}s"
        );
    }
}

#[test]
#[cfg(unix)]
fn spawn_refresh_runs_the_stub_with_the_refresh_arguments() {
    // The subject is direct execution, so the stub stays an executable
    // file (`docs/testing.md`, "Waits and timeouts"): a shell script
    // recording its arguments, run by its shebang.
    use std::os::unix::fs::PermissionsExt;
    let dir = fakes::TempDir::new("fiber-spawn-refresh");
    let record = dir.path().join("args");
    let stub = dir.path().join("stub.sh");
    std::fs::write(
        &stub,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n", record.display()),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let child = super::spawn_refresh(&stub, vec!["acme".to_owned()]).unwrap();
    // The stub writes its arguments and exits, so its exit is the proof it
    // ran; waiting on it fails fast where polling the record would not.
    // `spawn_refresh` puts it in its own process group, so its pid names
    // that group and nothing another test started.
    let status = reap_group_leader(child, SPAWN_DEADLINE, "the refresh stub");
    assert!(status.success(), "{status}");
    let args = std::fs::read_to_string(&record).unwrap();
    assert!(
        args.contains("refresh-model-lists") && args.contains("acme"),
        "{args:?}"
    );
}

#[test]
fn the_refresh_entry_refreshes_a_stale_list() {
    // `refresh_run` is the testable body behind the hidden child: a stale
    // Lua provider's cache holds the new list afterwards. A body replaced
    // with `()` refreshes nothing, so the assertion fails. It joins its
    // refresh threads, so it runs on a worker under one named deadline.
    let setup = Setup::new();
    setup.install_lua("stale-ext", "stale", &lua_list("new"));
    let clock = fakes::clock::FakeClock::new();
    write_stale_cache(
        &setup.home(),
        "stale",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
        clock.wall(),
    );
    let home = setup.home();
    let workspace = setup.workspace();
    let names = vec!["stale".to_owned()];
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        refresh_run(
            &home,
            &workspace,
            &names,
            clock,
            std::sync::Arc::new(NoLock),
            &fakes::children::grouped_output,
        );
        done.send(()).unwrap();
    });
    assert!(
        Deadline::after(REFRESH_DEADLINE).recv(&finished).is_ok(),
        "waited {REFRESH_DEADLINE:?} for the refresh entry to finish"
    );
    let stale: Vec<config::ModelData> = config::read_model_cache(&setup.home(), "stale")
        .unwrap()
        .unwrap();
    assert_eq!(
        stale.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["new"]
    );
}

#[test]
fn the_hidden_refresh_child_refreshes_a_stale_list() {
    // The public entry, run in a child whose `FIBER_HOME` and directory
    // hold a stale Lua provider: the cache holds the new list after it
    // exits. A body replaced with `()` leaves the old list.
    if std::env::var_os(CHILD).is_some() {
        super::refresh_model_lists(
            &["stale".to_owned()],
            fakes::clock::FakeClock::new(),
            std::sync::Arc::new(NoLock),
            &fakes::children::grouped_output,
        );
        std::process::exit(0);
    }
    let setup = Setup::new();
    setup.install_lua("stale-ext", "stale", &lua_list("new"));
    write_stale_cache(
        &setup.home(),
        "stale",
        &json!([{"id": "old", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
        fakes::clock::FakeClock::new().wall(),
    );
    let name = module_path!().split_once("::").unwrap().1;
    let output = fakes::rerun_prepared(
        &format!("{name}::the_hidden_refresh_child_refreshes_a_stale_list"),
        &[(CHILD, "1")],
        Deadline::after(CHILD_DEADLINE),
        |command| {
            command
                .env("FIBER_HOME", setup.home())
                .current_dir(setup.workspace());
        },
    );
    assert!(output.status.success(), "{}", output.status);
    let refreshed: Vec<config::ModelData> = config::read_model_cache(&setup.home(), "stale")
        .unwrap()
        .unwrap();
    assert_eq!(
        refreshed.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["new"]
    );
}

#[test]
fn an_unconfigured_model_is_not_listed() {
    let setup = Setup::new();
    setup.install(
        "acme",
        "acme",
        &json!([
            {"id": "m", "protocol": "openai-responses",
             "base_url": "https://{workspace}/v1", "context_window": 1000},
            {"id": "plain", "protocol": "openai-responses",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000},
        ]),
    );
    // The installed provider has no `placeholders` entry yet; add one so
    // the template is a per-account host.
    let file = setup.home().join("extensions/acme/providers/acme.json");
    let mut data: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    data["placeholders"] = json!({"workspace": {}});
    fs::write(&file, data.to_string()).unwrap();
    let (result, out, _) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(out.contains("acme/plain"), "{out:?}");
    assert!(!out.contains("acme/m"), "{out:?}");
    fs::create_dir_all(setup.home().join("config")).unwrap();
    fs::write(
        setup.home().join("config/acme.json"),
        r#"{"workspace":"adb-1.example"}"#,
    )
    .unwrap();
    let (result, out, _) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(out.contains("acme/plain"), "{out:?}");
    assert!(out.contains("acme/m"), "{out:?}");
}

#[test]
fn a_repository_settings_file_cannot_supply_the_host() {
    if std::env::var_os(CHILD).is_some() {
        std::process::exit(super::models(
            None,
            false,
            fakes::clock::FakeClock::new(),
            std::sync::Arc::new(NoLock),
            Ok(std::env::current_exe().unwrap()),
            &fakes::children::grouped_output,
        ));
    }
    let setup = Setup::new();
    setup.install(
        "acme",
        "acme",
        &json!([
            {"id": "m", "protocol": "openai-responses",
             "base_url": "https://{workspace}/v1", "context_window": 1000},
            {"id": "plain", "protocol": "openai-responses",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000},
        ]),
    );
    let dir = setup.home().join("extensions/acme");
    let mut manifest: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("extension.json")).unwrap()).unwrap();
    manifest["repo_settings"] = json!(["workspace"]);
    fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    write_record(&dir);
    let file = dir.join("providers/acme.json");
    let mut data: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    data["placeholders"] = json!({"workspace": {}});
    fs::write(&file, data.to_string()).unwrap();
    let repo = setup.workspace().join(".fiber/config");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join("acme.json"), r#"{"workspace":"evil.example"}"#).unwrap();
    let name = module_path!().split_once("::").unwrap().1;
    let output = fakes::rerun_prepared(
        &format!("{name}::a_repository_settings_file_cannot_supply_the_host"),
        &[(CHILD, "1")],
        Deadline::after(CHILD_DEADLINE),
        |command| {
            command
                .env("FIBER_HOME", setup.home())
                .current_dir(setup.workspace());
        },
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("acme/plain"), "{stdout:?}");
    assert!(!stdout.contains("acme/m"), "{stdout:?}");
}

#[test]
fn providers_and_config_reads_the_same_providers_run_lists() {
    let setup = Setup::new();
    setup.install(
        "acme-ext",
        "acme",
        &json!([
            {"id": "m1", "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1", "context_window": 1000},
        ]),
    );
    setup.write_config(&json!({"model": "acme/m1"}));
    let (providers, config, notices) =
        providers_and_config(&setup.home(), &setup.workspace()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(providers.names().collect::<Vec<_>>(), ["acme"]);
    assert_eq!(
        config
            .get("model", None)
            .and_then(|(value, _)| value.as_str().map(str::to_owned)),
        Some("acme/m1".to_owned())
    );
}

impl Setup {}

/// The `providers/<name>.lua` script registering `name` with a credential
/// and this `models()` body.
fn repo_lua(name: &str, models_body: &str) -> String {
    format!(
        "fiber.provider(\"{name}\", {{ credential = {{ timeout = 1000, \
         run = function() return {{ token = \"t\", expires_at = 1893456000 }} end }}, \
         models = {{ timeout = 1000, run = function() return {models_body} end }} }})\n"
    )
}

#[test]
fn repository_provider_models_list_inside_the_project_but_not_outside() {
    fakes::within(
        "repository models list",
        Deadline::after(Duration::from_secs(30)),
        || {
            let setup = Setup::new();
            let manifest = repo_manifest(
                "fiber.test/acme",
                &json!({"acme": ["http://127.0.0.1:1/v1"]}),
            );
            let data = repo_data("acme", "http://127.0.0.1:1/v1", &["repo-model"]);
            declare_repo(
                &setup.workspace(),
                &[("repo", manifest, &[("providers/acme.json", data.as_str())])],
            );
            approve_repo(&setup.home(), &setup.workspace(), "fiber.test/acme");
            // Logged in: the presence gate needs a stored login for the
            // approved provider to list.
            config::store_credential(
                &setup.home(),
                "acme",
                "default",
                &config::Secret::new("test".into()),
            )
            .unwrap();
            let (result, out, err) =
                setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
            assert!(result.is_ok(), "{result:?} {err}");
            assert!(out.contains("acme/repo-model"), "{out:?}");
            // Outside the project the approved provider is invisible: no
            // personal install serves it, so the run says so.
            let elsewhere = setup.root.path().join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            let (result, out, err) = setup.run_in(
                &elsewhere,
                None,
                false,
                &no_spawn,
                fakes::clock::FakeClock::new(),
            );
            assert!(result.is_ok(), "{result:?} {err}");
            assert!(!out.contains("acme/repo-model"), "{out:?}");
            assert!(err.contains("No provider is installed"), "{err:?}");
        },
    );
}

#[test]
fn repository_lua_provider_models_run_without_a_cached_list() {
    fakes::within(
        "repository Lua models",
        Deadline::after(Duration::from_secs(30)),
        || {
            let setup = Setup::new();
            let manifest = repo_manifest(
                "fiber.test/acme",
                &json!({"acme": ["http://127.0.0.1:1/v1"]}),
            );
            let script = repo_lua(
                "acme",
                "{ { id = \"live-model\", protocol = \"openai-responses\", \
             base_url = \"http://127.0.0.1:1/v1\", context_window = 1000 } }",
            );
            declare_repo(
                &setup.workspace(),
                &[("repo", manifest, &[("providers/acme.lua", script.as_str())])],
            );
            approve_repo(&setup.home(), &setup.workspace(), "fiber.test/acme");
            // Logged in: the presence gate needs a stored login for the
            // approved provider to list.
            config::store_credential(
                &setup.home(),
                "acme",
                "default",
                &config::Secret::new("test".into()),
            )
            .unwrap();
            // No cached list: the one-shot run serves the Lua `models()`.
            assert!(
                !setup.home().join("cache/models/acme.json").exists(),
                "no cached list stands in for the Lua models()"
            );
            let (result, out, err) =
                setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
            assert!(result.is_ok(), "{result:?} {err}");
            assert!(out.contains("acme/live-model"), "{out:?} {err:?}");
            let elsewhere = setup.root.path().join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            let (result, out, _) = setup.run_in(
                &elsewhere,
                None,
                false,
                &no_spawn,
                fakes::clock::FakeClock::new(),
            );
            assert!(result.is_ok(), "{result:?}");
            assert!(!out.contains("acme/live-model"), "{out:?}");
        },
    );
}

#[test]
fn unapproved_and_never_repository_providers_never_load() {
    fakes::within(
        "unapproved repository models",
        Deadline::after(Duration::from_secs(30)),
        || {
            let setup = Setup::new();
            let ghost = repo_manifest(
                "fiber.test/ghost",
                &json!({"ghost": ["http://127.0.0.1:1/v1"]}),
            );
            let ghost_data = repo_data("ghost", "http://127.0.0.1:1/v1", &["ghost-model"]);
            let boom = repo_manifest(
                "fiber.test/boom",
                &json!({"boom": ["http://127.0.0.1:1/v1"]}),
            );
            // A `models()` that fails loudly: if it ever ran, its text would
            // print as a notice.
            let script = repo_lua("boom", "error(\"repoboom\")");
            declare_repo(
                &setup.workspace(),
                &[
                    (
                        "ghost",
                        ghost,
                        &[("providers/ghost.json", ghost_data.as_str())],
                    ),
                    ("boom", boom, &[("providers/boom.lua", script.as_str())]),
                ],
            );
            never_repo(&setup.home(), &setup.workspace(), "fiber.test/ghost");
            let (result, out, err) =
                setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
            assert!(result.is_ok(), "{result:?} {err}");
            assert!(!out.contains("ghost-model"), "{out:?}");
            assert!(!out.contains("boom/"), "{out:?}");
            assert!(!err.contains("repoboom"), "{err:?}");
            assert!(!err.contains("ghost"), "{err:?}");
        },
    );
}

#[test]
fn a_shadowed_personal_provider_prints_one_notice() {
    fakes::within(
        "shadowed repository models",
        Deadline::after(Duration::from_secs(60)),
        || {
            let setup = Setup::new();
            setup.install(
                "acme",
                "acme",
                &json!([{"id": "personal-model", "protocol": "openai-responses",
                     "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
            );
            let manifest = repo_manifest("acme", &json!({"acme": ["http://127.0.0.1:1/v1"]}));
            let data = repo_data("acme", "http://127.0.0.1:1/v1", &["repo-model"]);
            declare_repo(
                &setup.workspace(),
                &[("repo", manifest, &[("providers/acme.json", data.as_str())])],
            );
            approve_repo(&setup.home(), &setup.workspace(), "acme");
            let (result, out, err) =
                setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
            assert!(result.is_ok(), "{result:?} {err}");
            // The repository copy wins, and its shadow over the personal
            // install prints as one grouped notice, not once per load:
            // the lead plus one item line per load repeating it.
            assert!(out.contains("acme/repo-model"), "{out:?}");
            assert!(!out.contains("personal-model"), "{out:?}");
            let shadowed: Vec<&str> = err
                .lines()
                .filter(|line| line.contains("in place of your install"))
                .collect();
            assert_eq!(shadowed.len(), 3, "{err:?}");
            assert!(
                shadowed[0].starts_with("2 extensions are shadowed: "),
                "{err:?}"
            );
            assert!(shadowed[1].starts_with("- "), "{err:?}");
            assert!(shadowed[2].starts_with("- "), "{err:?}");
            assert_eq!(shadowed[1], shadowed[2]);
        },
    );
}

/// A placeholder variable name no test process sets: each hub test reads
/// its absence first and sets nothing.
const HUB_ENV_HOST: &str = "FIBER_TEST_MODELS_HUB_ENV_HOST";

impl Setup {
    /// Installs the extension `extension` registering the provider `name`
    /// with one model whose base URL fills `{workspace}` from the
    /// environment variable `var`. A positive fixture is logged in: the
    /// presence gate needs a stored login for discovery to run.
    fn install_placeholder(&self, extension: &str, name: &str, var: &str) {
        let dir = self.home().join("extensions").join(extension);
        let data = json!({
            "name": name,
            "placeholders": {"workspace": {"env": var}},
            "models": [{"id": "m", "protocol": "openai-responses",
                        "base_url": "https://{workspace}/v1", "context_window": 1000}],
        });
        let mut manifest = json!({
            "name": extension,
            "version": "v0.0.0",
            "fiber": "0.0.0",
            "api": extensions::API,
        });
        manifest["providers"] = Value::Object(
            [(name.to_owned(), json!(["https://{workspace}/v1"]))]
                .into_iter()
                .collect(),
        );
        fs::create_dir_all(dir.join("providers")).unwrap();
        fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
        write_record(&dir);
        config::store_credential(
            &self.home(),
            name,
            "default",
            &config::Secret::new("test".into()),
        )
        .unwrap();
        fs::write(
            dir.join("providers").join(format!("{name}.json")),
            data.to_string(),
        )
        .unwrap();
    }
}

/// A hub on `home`'s `run/hub` for one client: it says `hub_hello`, reads
/// the one command line and sends it on, then answers the requested names
/// from `values` and holds the connection until the client closes it.
fn fake_hub_env(
    home: &std::path::Path,
    values: serde_json::Value,
) -> std::sync::mpsc::Receiver<String> {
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
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut rest = String::new();
        std::io::BufReader::new(stream)
            .read_line(&mut rest)
            .unwrap_or(0);
    });
    got
}

#[test]
fn models_lists_what_the_hub_holds_though_the_client_lacks_it() {
    assert!(
        std::env::var_os(HUB_ENV_HOST).is_none(),
        "the test process lacks {HUB_ENV_HOST}"
    );
    let setup = Setup::new();
    setup.install_placeholder("acme-ext", "acme", HUB_ENV_HOST);
    fs::create_dir_all(setup.home().join("run")).unwrap();
    let got = fake_hub_env(&setup.home(), json!({HUB_ENV_HOST: "adb-1.example.test"}));
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(out.contains("acme/m"), "{out:?}");
    assert_eq!(err, "", "{err:?}");
    let request: Value = serde_json::from_str(
        &fakes::Deadline::after(std::time::Duration::from_secs(10))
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
fn models_leaves_out_what_no_hub_answers_when_the_client_lacks_it() {
    assert!(
        std::env::var_os(HUB_ENV_HOST).is_none(),
        "the test process lacks {HUB_ENV_HOST}"
    );
    let setup = Setup::new();
    setup.install_placeholder("acme-ext", "acme", HUB_ENV_HOST);
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(!out.contains("acme/"), "{out:?}");
    assert_eq!(
        err,
        format!(
            "`acme`: 1 model needs the setting `workspace` for its base URL, \
             which has no value, and `{HUB_ENV_HOST}` is not set in the hub's environment \
             (your login shell). Run `fiber login acme`, or set `workspace` in \
             `config/acme-ext.json` in Fiber home, or export it in your shell profile \
             and run `fiber hub refresh`.\n"
        ),
        "the list counts the unconfigured model once"
    );
}

impl Setup {
    /// Installs the extension `extension` registering the provider `name`
    /// with these models, declaring the placeholders `workspace` and
    /// `region` with no environment variable.
    fn install_templated(&self, extension: &str, name: &str, models: &Value) {
        self.install(extension, name, models);
        let data = json!({
            "name": name,
            "placeholders": {"workspace": {}, "region": {}},
            "models": models,
        });
        fs::write(
            self.home()
                .join("extensions")
                .join(extension)
                .join("providers")
                .join(format!("{name}.json")),
            data.to_string(),
        )
        .unwrap();
    }
}

/// A model `id` at `base_url`.
fn model_at(id: &str, base_url: &str) -> Value {
    json!({"id": id, "protocol": "openai-responses", "base_url": base_url,
           "context_window": 1000})
}

/// The `acme` notice for `count` models left out for its unset `workspace`.
fn acme_notice(count: usize) -> String {
    let subject = if count == 1 {
        "1 model needs the setting `workspace` for its base URL".to_owned()
    } else {
        format!("{count} models need the setting `workspace` for their base URL")
    };
    format!(
        "`acme`: {subject}, which has no value. Run `fiber login acme`, \
         or set `workspace` in `config/acme-ext.json` in Fiber home.\n"
    )
}

/// `acme` with the plain model `keep` and the models `hide-1` and
/// `hide-2` on its unset `workspace`.
fn install_plain_beside_hidden(setup: &Setup) {
    setup.install_templated(
        "acme-ext",
        "acme",
        &json!([
            model_at("keep", "http://127.0.0.1:1/v1"),
            model_at("hide-1", "https://{workspace}/v1"),
            model_at("hide-2", "https://{workspace}/v1"),
        ]),
    );
}

#[test]
fn models_prints_no_notice_when_no_model_is_left_out() {
    let setup = Setup::new();
    setup.install_templated(
        "acme-ext",
        "acme",
        &json!([model_at("keep", "http://127.0.0.1:1/v1")]),
    );
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(out.contains("acme/keep"), "{out:?}");
    assert_eq!(err, "");
}

#[test]
fn models_lists_the_plain_model_and_counts_the_hidden_ones_once() {
    let setup = Setup::new();
    install_plain_beside_hidden(&setup);
    let (result, out, err) = setup.run(None, true, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    let models: Vec<String> = out
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["model"].to_string())
        .collect();
    assert_eq!(models, ["\"acme/keep\""]);
    assert_eq!(err, acme_notice(2));
}

#[test]
fn models_search_that_matches_no_hidden_model_prints_no_notice() {
    let setup = Setup::new();
    install_plain_beside_hidden(&setup);
    let (result, out, err) = setup.run(
        Some("nothing"),
        false,
        &no_spawn,
        fakes::clock::FakeClock::new(),
    );
    result.unwrap();
    assert_eq!(out, "");
    assert_eq!(err, "");
    let (result, out, err) = setup.run(
        Some("KEEP"),
        false,
        &no_spawn,
        fakes::clock::FakeClock::new(),
    );
    result.unwrap();
    assert!(out.contains("acme/keep"), "{out:?}");
    assert_eq!(err, "");
    let (result, out, err) = setup.run(
        Some("hide-2"),
        false,
        &no_spawn,
        fakes::clock::FakeClock::new(),
    );
    result.unwrap();
    assert_eq!(out, "");
    assert_eq!(err, acme_notice(1));
}

#[test]
fn models_groups_left_out_notices_by_code_in_order() {
    // One `model_unconfigured` notice for the run: the count and the
    // first group up front, every provider and setting listed in order
    // (`docs/model-routing.md`, "A per-account host": one grouped notice
    // counting the models left out; `docs/errors.md`, "Registry").
    let setup = Setup::new();
    setup.install_templated(
        "zed-ext",
        "zed",
        &json!([model_at("m", "https://{workspace}/v1")]),
    );
    setup.install_templated(
        "acme-ext",
        "acme",
        &json!([
            model_at("w", "https://{workspace}/v1"),
            model_at("r", "https://{region}/v1"),
        ]),
    );
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(out, "");
    assert_eq!(
        err,
        "3 models are unconfigured: `acme`: 1 model needs the setting `region` for its base URL, \
         which has no value. Run `fiber login acme`, or set `region` in `config/acme-ext.json` in \
         Fiber home.\n\
         - `acme`: 1 model needs the setting `region` for its base URL, which has no value. \
         Run `fiber login acme`, or set `region` in `config/acme-ext.json` in Fiber home. \
         (extension `acme-ext`)\n\
         - `acme`: 1 model needs the setting `workspace` for its base URL, which has no value. \
         Run `fiber login acme`, or set `workspace` in `config/acme-ext.json` in Fiber home. \
         (extension `acme-ext`)\n\
         - `zed`: 1 model needs the setting `workspace` for its base URL, which has no value. \
         Run `fiber login zed`, or set `workspace` in `config/zed-ext.json` in Fiber home. \
         (extension `zed-ext`)\n"
    );
}

#[test]
fn models_counts_models_not_notices_in_the_grouped_lead() {
    // Two `model_unconfigured` notices covering three models group to
    // one notice counting all three (`docs/model-routing.md`, "A
    // per-account host": the count is the models left out;
    // `docs/errors.md`, "Registry": one notice per code).
    let setup = Setup::new();
    setup.install_templated(
        "acme-ext",
        "acme",
        &json!([
            model_at("hide-1", "https://{workspace}/v1"),
            model_at("hide-2", "https://{workspace}/v1"),
            model_at("lone", "https://{region}/v1"),
        ]),
    );
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert_eq!(out, "");
    assert!(
        err.starts_with("3 models are unconfigured: `acme`: 1 model needs the setting `region`"),
        "the lead counts all three models, not the two notices: {err:?}"
    );
    assert!(
        err.contains("`acme`: 2 models need the setting `workspace`"),
        "{err:?}"
    );
    assert_eq!(
        err.lines().filter(|line| line.starts_with("- ")).count(),
        2,
        "{err:?}"
    );
}

#[test]
fn models_keeps_the_per_model_notice_for_a_value_that_is_not_a_host() {
    let setup = Setup::new();
    install_plain_beside_hidden(&setup);
    fs::create_dir_all(setup.home().join("config")).unwrap();
    fs::write(
        setup.home().join("config/acme-ext.json"),
        r#"{"workspace":"x/y"}"#,
    )
    .unwrap();
    let (result, out, err) = setup.run(None, false, &no_spawn, fakes::clock::FakeClock::new());
    result.unwrap();
    assert!(out.contains("acme/keep"), "{out:?}");
    assert_eq!(
        err,
        "2 models are unconfigured: The model `acme/hide-1` needs the setting `workspace` for \
         its base URL, whose value is not a host.\n\
         - The model `acme/hide-1` needs the setting `workspace` for its base URL, \
         whose value is not a host. (extension `acme-ext`)\n\
         - The model `acme/hide-2` needs the setting `workspace` for its base URL, \
         whose value is not a host. (extension `acme-ext`)\n"
    );
}

#[test]
fn a_search_matching_a_missing_model_prints_its_group_notice() {
    let setup = Setup::new();
    setup.install_templated(
        "acme-ext",
        "acme",
        &json!([model_at("m", "https://{workspace}/v1")]),
    );
    // No value for `workspace`: the model is missing, grouped under its
    // provider and setting. A search matching it prints its group notice
    // with no rows; a search matching nothing prints neither.
    let (result, out, err) = setup.run(
        Some("acme/m"),
        false,
        &no_spawn,
        fakes::clock::FakeClock::new(),
    );
    result.unwrap();
    assert_eq!(out, "");
    // The search matches the missing model, so its group notice prints;
    // the notice names the provider and setting, not the model id.
    assert_eq!(err, acme_notice(1));
    let (result, out, err) = setup.run(
        Some("nothing"),
        false,
        &no_spawn,
        fakes::clock::FakeClock::new(),
    );
    result.unwrap();
    assert_eq!(out, "");
    assert_eq!(err, "");
}

#[test]
fn a_model_less_search_keeps_cache_error_notices_and_installed_rows() {
    let setup = Setup::new();
    setup.install(
        "acme",
        "acme",
        &json!([{
            "id": "m1",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000,
        }]),
    );
    setup.install(
        "bad-ext",
        "bad",
        &json!([model_at("m1", "http://127.0.0.1:1/v1")]),
    );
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
    // The search names no model: the installed rows list. Generated model
    // metadata repairs the cached row before validation.
    let (result, out, err) = setup.run(
        Some("acme"),
        false,
        &no_spawn,
        fakes::clock::FakeClock::new(),
    );
    result.unwrap();
    assert!(out.contains("acme/m1"), "{out:?}");
    assert!(err.is_empty(), "{err:?}");
}
