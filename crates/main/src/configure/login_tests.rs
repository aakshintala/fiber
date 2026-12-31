//! `/login` through the seam: the rows it lists and the keys it stores
//! (`docs/tui.md`, "Logging in").

use crate::test_support::install_extension;
use std::fs;
use std::path::PathBuf;

use serde_json::json;
use tui::{Configure, LoginKind};

use super::super::Seam;

struct Setup {
    root: fakes::TempDir,
}

impl Setup {
    fn new() -> Self {
        let root = fakes::TempDir::new("fiber-configure-login");
        ::support::private_fs::create_private_dir(&root.path().join("home")).unwrap();
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// Installs a provider `name`.
    fn install(&self, name: &str) {
        install_extension(
            &self.home(),
            &format!("extensions/{name}"),
            json!({"name": name, "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
            &[(
                name,
                json!({
                    "name": name,
                    "models": [{"id": "m", "protocol": "openai-responses",
                        "base_url": "http://x/v1", "context_window": 1000}],
                }),
            )],
        );
    }

    /// Installs a provider `name` whose models need the `workspace`
    /// host, with `login` set when the provider signs in by browser.
    fn install_host(&self, name: &str, login_browser: bool) {
        let mut data = json!({
            "name": name,
            "placeholders": {"workspace": {"env": "FIBER_TEST_2909_SEAM_HOST"}, "other": {}},
            "models": [{"id": "m", "protocol": "openai-responses",
                        "base_url": "https://{workspace}/v1", "context_window": 1000}],
        });
        if login_browser {
            data["login"] = json!("browser");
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
}

#[test]
fn login_targets_marks_a_browser_login_provider_as_browser() {
    // Without the browser override the row below reads `Key`: the login
    // view would stage key questions for a provider that signs in by
    // browser, and its `Done` would never reach the host panel.
    let setup = Setup::new();
    setup.install_host("acme", true);
    let rows = Seam::new(setup.home()).login_targets().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "acme");
    assert_eq!(rows[0].kind, LoginKind::Browser);
}

#[test]
fn gaps_names_each_unset_placeholder_with_its_variable() {
    let setup = Setup::new();
    setup.install_host("acme", false);
    let gaps = Seam::new(setup.home()).gaps("acme").unwrap();
    assert_eq!(
        gaps,
        [
            tui::HostGap {
                name: "other".to_owned(),
                env: None,
            },
            tui::HostGap {
                name: "workspace".to_owned(),
                env: Some("FIBER_TEST_2909_SEAM_HOST".to_owned()),
            },
        ]
    );
}

#[test]
fn save_host_writes_the_global_setting_it_validates() {
    let setup = Setup::new();
    setup.install_host("acme", false);
    let seam = Seam::new(setup.home());
    let saved = seam
        .save_host("acme", "workspace", "https://adb-1.example.test/")
        .unwrap();
    assert_eq!(saved.masked, None);
    let text = fs::read_to_string(setup.home().join("config").join("acme.json")).unwrap();
    assert!(text.contains("adb-1.example.test"), "{text}");
    assert!(!text.contains("https://"), "{text}");
}

#[test]
fn login_targets_omit_function_credential_providers() {
    let setup = Setup::new();
    setup.install("acme");
    setup.install("ambient");
    let path = setup
        .home()
        .join("extensions/ambient/providers/ambient.json");
    let mut data: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    data["credential_label"] = json!({"names": "profile", "default": "the active profile"});
    fs::write(path, data.to_string()).unwrap();

    let rows = Seam::new(setup.home()).login_targets().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "acme");
    assert_eq!(rows[0].kind, LoginKind::Key);
}

#[test]
fn login_targets_maps_providers_to_key_and_secrets_to_secret() {
    let setup = Setup::new();
    setup.install("acme");
    setup.declare("acme-secrets", &["acme.api_key"]);
    let rows = Seam::new(setup.home()).login_targets().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "acme");
    assert_eq!(rows[0].kind, LoginKind::Key);
    assert_eq!(rows[1].name, "acme.api_key");
    assert_eq!(rows[1].kind, LoginKind::Secret);
}

#[test]
fn store_key_lands_in_credentials_and_names_the_first_label() {
    let setup = Setup::new();
    setup.install("acme");
    let seam = Seam::new(setup.home());
    let stored = seam
        .store_key(
            "acme",
            Some("work"),
            contract::Secret::new("sk-a".to_owned()),
        )
        .unwrap();
    assert_eq!(stored.path, "credentials/acme/work");
    assert!(!stored.replaced);
    assert_eq!(
        fs::read_to_string(setup.home().join("credentials/acme/work")).unwrap(),
        "sk-a"
    );
    let global: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(setup.home().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(
        global,
        json!({"providers": {"acme": {"credential": "work"}}})
    );
}

#[test]
fn store_key_refusal_is_usage_with_the_cli_message() {
    let setup = Setup::new();
    setup.install("acme");
    let seam = Seam::new(setup.home());
    seam.store_key("acme", None, contract::Secret::new("old".to_owned()))
        .unwrap();
    let error = seam
        .store_key("acme", None, contract::Secret::new("new".to_owned()))
        .err()
        .unwrap();
    assert_eq!(error.code, contract::ErrorCode::Usage);
    assert!(
        error.message.contains(
            "credentials/acme/default is already stored; log in under another label with --as <label>"
        ),
        "{}",
        error.message
    );
    assert!(
        !error.message.contains("fiber --help"),
        "no CLI hint: {}",
        error.message
    );
}

/// Installs a provider `name` with `reviewer_model` as its package default.
fn install_reviewer(setup: &Setup, name: &str, reviewer: &str) {
    install_extension(
        &setup.home(),
        &format!("extensions/{name}"),
        json!({"name": name, "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
        &[(
            name,
            json!({
                "name": name,
                "reviewer_model": reviewer,
                "models": [
                    {"id": "m1", "protocol": "openai-responses",
                     "base_url": "http://x/v1", "context_window": 1000},
                    {"id": "m2", "protocol": "openai-responses",
                     "base_url": "http://x/v1", "context_window": 1000},
                ],
            }),
        )],
    );
}

fn clock() -> std::sync::Arc<dyn contract::clock::Clock> {
    fakes::clock::FakeClock::new()
}

fn global(setup: &Setup) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(setup.home().join("config.json")).unwrap()).unwrap()
}

#[test]
fn reviewer_models_preselects_the_saved_global_pick() {
    let setup = Setup::new();
    install_reviewer(&setup, "acme", "pkg-m");
    fs::write(
        setup.home().join("config.json"),
        r#"{"providers": {"acme": {"reviewer_model": "saved-m"}}}"#,
    )
    .unwrap();
    let choices = Seam::new(setup.home())
        .reviewer_models("acme", None, clock())
        .unwrap();
    assert_eq!(choices.models, ["m1", "m2"]);
    assert_eq!(choices.selected.as_deref(), Some("saved-m"));
    assert!(choices.saved, "a configured reviewer is saved");
}

#[test]
fn reviewer_models_falls_back_to_the_package_default_then_to_none() {
    let setup = Setup::new();
    install_reviewer(&setup, "acme", "pkg-m");
    let choices = Seam::new(setup.home())
        .reviewer_models("acme", None, clock())
        .unwrap();
    assert_eq!(choices.models, ["m1", "m2"]);
    assert_eq!(choices.selected.as_deref(), Some("pkg-m"));
    assert!(
        !choices.saved,
        "a package default is preselected, not saved"
    );
    let setup = Setup::new();
    setup.install("beta");
    let choices = Seam::new(setup.home())
        .reviewer_models("beta", None, clock())
        .unwrap();
    assert_eq!(choices.models, ["m"]);
    assert_eq!(choices.selected, None);
    assert!(
        !choices.saved,
        "no reviewer is configured, so none is saved"
    );
}

#[test]
fn reviewer_models_ignores_the_override_and_project_layers() {
    let setup = Setup::new();
    install_reviewer(&setup, "acme", "pkg-m");
    fs::create_dir_all(setup.home().join("projects/test")).unwrap();
    fs::write(
        setup.home().join("projects/test/config.json"),
        r#"{"reviewer": {"model": "all/x"}, "providers": {"acme": {"reviewer_model": "project-m"}}}"#,
    )
    .unwrap();
    let choices = Seam::new(setup.home())
        .reviewer_models("acme", None, clock())
        .unwrap();
    assert_eq!(choices.selected.as_deref(), Some("pkg-m"));
}

#[test]
fn set_reviewer_saves_the_exact_local_id_per_provider() {
    let setup = Setup::new();
    install_reviewer(&setup, "acme", "pkg-m");
    setup.install("other");
    let seam = Seam::new(setup.home());
    seam.set_reviewer("acme", "org/fast").unwrap();
    seam.set_reviewer("other", "m").unwrap();
    assert_eq!(
        global(&setup),
        json!({"providers": {
            "acme": {"reviewer_model": "org/fast"},
            "other": {"reviewer_model": "m"},
        }}),
        "each provider keeps its own verbatim pick"
    );
}

#[test]
fn set_reviewer_keeps_a_dotted_name_one_segment() {
    let setup = Setup::new();
    setup.install("acme");
    Seam::new(setup.home())
        .set_reviewer("acme.corp", "m")
        .unwrap();
    assert_eq!(
        global(&setup),
        json!({"providers": {"acme.corp": {"reviewer_model": "m"}}}),
    );
}

#[test]
fn set_reviewer_failure_names_the_key_and_keeps_the_credential() {
    let setup = Setup::new();
    setup.install("acme");
    let seam = Seam::new(setup.home());
    seam.store_key("acme", None, contract::Secret::new("sk-a".to_owned()))
        .unwrap();
    let credential_before = fs::read(setup.home().join("credentials/acme/default")).unwrap();
    fs::write(setup.home().join("config.json"), "[]").unwrap();
    let error = seam.set_reviewer("acme", "m").unwrap_err();
    assert_eq!(error.code, contract::ErrorCode::ConfigInvalid);
    assert!(
        error.message.contains("providers.acme.reviewer_model"),
        "{}",
        error.message
    );
    assert_eq!(
        fs::read(setup.home().join("credentials/acme/default")).unwrap(),
        credential_before,
        "the stored credential stays"
    );
    assert_eq!(
        fs::read_to_string(setup.home().join("config.json")).unwrap(),
        "[]"
    );
}

#[test]
fn reviewer_choices_keep_the_stored_credential() {
    let setup = Setup::new();
    install_reviewer(&setup, "acme", "pkg-m");
    let seam = Seam::new(setup.home());
    seam.store_key("acme", None, contract::Secret::new("sk-a".to_owned()))
        .unwrap();
    let choices = seam.reviewer_models("acme", None, clock()).unwrap();
    assert_eq!(choices.models, ["m1", "m2"]);
    seam.set_reviewer("acme", "m2").unwrap();
    assert_eq!(
        fs::read_to_string(setup.home().join("credentials/acme/default")).unwrap(),
        "sk-a"
    );
    assert_eq!(
        global(&setup)["providers"]["acme"]["reviewer_model"],
        json!("m2")
    );
}

#[test]
fn store_key_with_an_empty_key_stores_nothing() {
    let setup = Setup::new();
    setup.install("acme");
    let error = Seam::new(setup.home())
        .store_key("acme", None, contract::Secret::new(String::new()))
        .err()
        .unwrap();
    assert_eq!(error.code, contract::ErrorCode::Usage);
    assert_eq!(error.message, "No key was given; nothing was stored.");
    assert!(!setup.home().join("credentials/acme/default").exists());
    assert!(!setup.home().join("config.json").exists());
}

#[test]
fn login_targets_maps_a_browser_provider_to_browser() {
    let setup = Setup::new();
    setup.install("acme");
    setup.install("codex");
    let path = setup.home().join("extensions/codex/providers/codex.json");
    let mut data: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    data["login"] = serde_json::json!("browser");
    fs::write(path, data.to_string()).unwrap();
    let rows = Seam::new(setup.home()).login_targets().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "acme");
    assert_eq!(rows[0].kind, LoginKind::Key);
    assert_eq!(rows[1].name, "codex");
    assert_eq!(rows[1].kind, LoginKind::Browser);
}

/// A `LoginShow` that records each `show` and nothing else.
struct ShowCode {
    shown: std::sync::mpsc::Sender<(String, String)>,
}

impl tui::LoginShow for ShowCode {
    fn open(&self, _url: &str) {}

    fn show(&self, url: &str, code: &str) {
        drop(self.shown.send((url.to_owned(), code.to_owned())));
    }
}

#[test]
fn the_browser_shows_the_url_and_code_through_the_login_show() {
    let (tx, rx) = std::sync::mpsc::channel();
    let browser = super::ShownBrowser {
        shown: std::sync::Arc::new(ShowCode { shown: tx }),
        method: extensions::LoginMethod::Browser,
        cancel: std::sync::Arc::new(cli::LoginCancel::default()),
    };
    extensions::Browser::show(&browser, "https://auth.example/device", "ABCD-1234");
    assert_eq!(
        rx.try_recv().ok(),
        Some((
            "https://auth.example/device".to_owned(),
            "ABCD-1234".to_owned()
        ))
    );
}

impl Setup {
    /// Writes the global configuration, for the mark tests that point a
    /// label at an environment source.
    fn write_config(&self, value: &serde_json::Value) {
        fs::write(self.home().join("config.json"), value.to_string()).unwrap();
    }

    /// Installs a function provider `name` whose credential reads the
    /// `vars` environment variables in order, drawing on the `paths`
    /// files, for the helper-level mark tests.
    fn install_function(&self, name: &str, vars: &[&str], paths: &[&str]) {
        install_extension(
            &self.home(),
            &format!("extensions/{name}"),
            json!({"name": name, "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
            &[(
                name,
                json!({
                    "name": name,
                    "credential_label": {
                        "names": name,
                        "default": "environment",
                        "credential_env": vars,
                        "credential_paths": paths.iter().map(|path| json!({"path": path})).collect::<Vec<_>>(),
                    },
                    "models": [{"id": "m", "protocol": "openai-responses",
                        "base_url": "http://x/v1", "context_window": 1000}],
                }),
            )],
        );
    }
}

/// One provider's sign-in mark through the helper, loading the installed
/// providers and configuration the way the seam's `targets` does. The
/// environment answers only through `env`, never the real one.
fn marked(setup: &Setup, name: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let providers = cli::providers_in(&setup.home()).unwrap();
    let workspace = std::env::current_dir().unwrap();
    let (_, project) = cli::project_of(&setup.home(), &workspace).unwrap();
    let config = config::Config::load(config::Sources {
        home: setup.home(),
        workspace,
        project,
        overrides: Vec::new(),
    })
    .unwrap();
    let data = providers.get(name).unwrap();
    super::mark(config.credentials(), &providers, data, env)
}

#[test]
fn login_targets_marks_a_stored_credential_with_its_default_label() {
    // The default label is the mark `docs/tui.md`, "Logging in", shows
    // beside a signed-in provider: the label a session would use.
    let setup = Setup::new();
    setup.install("acme");
    Seam::new(setup.home())
        .store_key("acme", None, contract::Secret::new("sk-a".to_owned()))
        .unwrap();
    let rows = Seam::new(setup.home()).login_targets().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "acme");
    assert_eq!(rows[0].kind, LoginKind::Key);
    assert_eq!(rows[0].label, Some("default".to_owned()));
}

#[test]
fn the_mark_names_the_variable_an_environment_key_is_read_from() {
    // `docs/tui.md`, "Logging in": a key read from the environment
    // marks with the variable's name, not the default label. The
    // environment answers through the closure, so no real variable is
    // set or read.
    let setup = Setup::new();
    setup.install("acme");
    setup.write_config(&json!({"providers": {"acme": {"credentials": {
        "default": {"env": "ACME_KEY"},
    }}}}));
    assert_eq!(
        marked(&setup, "acme", &|var| {
            (var == "ACME_KEY").then(|| "sk-a".to_owned())
        }),
        Some("ACME_KEY".to_owned())
    );
    // An empty value proves nothing: the row stays unmarked.
    assert_eq!(
        marked(&setup, "acme", &|var| {
            (var == "ACME_KEY").then(String::new)
        }),
        None
    );
    // An unset variable proves nothing either.
    assert_eq!(marked(&setup, "acme", &|_| None), None);
    // Whitespace still counts, as `has_credential` counts it: the mark
    // follows the bool, never its own reading.
    assert_eq!(
        marked(&setup, "acme", &|var| {
            (var == "ACME_KEY").then(|| " ".to_owned())
        }),
        Some("ACME_KEY".to_owned())
    );
}

#[test]
fn the_mark_shows_the_default_label_when_another_label_proves_the_login() {
    // The default label reads an unset variable while a stored label
    // proves the login. The mark still shows the default label; only
    // the variable-name rule swaps it.
    let setup = Setup::new();
    setup.install("acme");
    Seam::new(setup.home())
        .store_key(
            "acme",
            Some("work"),
            contract::Secret::new("sk-a".to_owned()),
        )
        .unwrap();
    setup.write_config(&json!({"providers": {"acme": {
        "credential": "default",
        "credentials": {"default": {"env": "ACME_KEY"}},
    }}}));
    assert_eq!(
        marked(&setup, "acme", &|_| None),
        Some("default".to_owned())
    );
}

#[test]
fn the_mark_names_a_set_variable_of_a_function_provider() {
    // A function provider's mark names a nonempty variable when one
    // proves the login (`docs/model-routing.md`, "Credentials"): an
    // empty value proves
    // nothing, so the mark falls through, else nothing when no
    // credential proves the login. The doc promises no order between
    // two set variables, so the test never sets both.
    let setup = Setup::new();
    setup.install_function("acme", &["ACME_ONE", "ACME_TWO"], &[]);
    // An empty first variable falls through to the second.
    assert_eq!(
        marked(&setup, "acme", &|var| match var {
            "ACME_ONE" => Some(String::new()),
            "ACME_TWO" => Some("sk-a".to_owned()),
            _ => None,
        }),
        Some("ACME_TWO".to_owned())
    );
    // Nothing set and nothing stored: unsigned.
    assert_eq!(marked(&setup, "acme", &|_| None), None);
}

#[test]
fn the_mark_falls_back_to_the_default_label_on_paths_only_presence() {
    // A function provider proved only by its declared paths marks with
    // its default label: no variable proved the login.
    let setup = Setup::new();
    let key = setup.home().join("acme.key");
    fs::write(&key, "sk-a").unwrap();
    setup.install_function("acme", &["ACME_ONE"], &[key.to_str().unwrap()]);
    assert_eq!(
        marked(&setup, "acme", &|_| None),
        Some("default".to_owned())
    );
}

#[test]
fn login_targets_leaves_unsigned_rows_unmarked() {
    // The seam marks what `has_credential` proves and leaves the rest
    // `None`; secrets stay unmarked. `docs/tui.md`, "Logging in",
    // promises only the Providers/Secrets grouping, so the test checks
    // grouping and marks, never the providers' order.
    let setup = Setup::new();
    setup.install("acme");
    setup.install("beta");
    Seam::new(setup.home())
        .store_key("beta", None, contract::Secret::new("sk-b".to_owned()))
        .unwrap();
    setup.declare("acme-secrets", &["acme.api_key"]);
    let rows = Seam::new(setup.home()).login_targets().unwrap();
    assert_eq!(rows.len(), 3);
    // Secrets group last.
    assert_eq!(rows[2].name.as_str(), "acme.api_key");
    assert_eq!(rows[2].kind, LoginKind::Secret);
    assert_eq!(rows[2].label, None);
    // The two providers come first in some order, with beta marked and
    // acme unmarked.
    let mut first: Vec<(&str, LoginKind, Option<String>)> = rows[..2]
        .iter()
        .map(|row| (row.name.as_str(), row.kind, row.label.clone()))
        .collect();
    first.sort_by(|left, right| left.0.cmp(right.0));
    assert_eq!(
        first,
        [
            ("acme", LoginKind::Key, None),
            ("beta", LoginKind::Key, Some("default".to_owned())),
        ]
    );
}

#[test]
fn login_targets_with_an_unreadable_config_is_an_error() {
    // A configuration that fails to load fails the whole list (`docs/tui.md`,
    // "Logging in", reads the hub's credentials): the seam never falls
    // back to unmarked rows.
    let setup = Setup::new();
    setup.install("acme");
    fs::write(setup.home().join("config.json"), "{not json").unwrap();
    let error = Seam::new(setup.home()).login_targets().unwrap_err();
    assert_eq!(error.code, contract::ErrorCode::ConfigInvalid);
}

#[test]
fn reviewer_models_after_new_key_store_rejects_that_key_even_when_another_label_is_configured() {
    let configured_key = "configured-fixture-key";
    let entered_key = "entered-fixture-key";
    let entered_authorization = fakes::fingerprint(&format!("Bearer {entered_key}"));
    let server = fakes::ProviderServer::start_responding(move |request| {
        if request.header("authorization") == Some(entered_authorization.as_str()) {
            fakes::Response::status(401, "{}")
        } else {
            fakes::Response::status(200, r#"{"data":[{"id":"m1","context_length":1000}]}"#)
        }
    })
    .unwrap();
    let base = server.url();
    let setup = Setup::new();
    crate::test_support::install_extension(
        &setup.home(),
        "extensions/acme",
        json!({"name":"acme","version":"v0.0.0","fiber":"0.0.0","api":1}),
        &[(
            "acme",
            json!({
                "name":"acme",
                "reviewer_model":"m1",
                "models":[{
                    "id":"m1",
                    "protocol":"openai-responses",
                    "base_url":format!("{base}/v1"),
                    "context_window":1000
                }]
            }),
        )],
    );
    let lua = r#"
fiber.provider("acme", {
  models = {
    timeout = 30000,
    run = function(arg)
      local reply = host.http({
        method = "GET",
        url = "@BASE@/v1/models",
        headers = { authorization = "Bearer " .. arg.key },
      })
      if reply.status ~= 200 then
        error("fixture models: unexpected status " .. tostring(reply.status), 0)
      end
      local models = {}
      for _, item in ipairs(json.decode(reply.body).data) do
        models[#models + 1] = {
          id = item.id,
          protocol = "openai-responses",
          base_url = "@BASE@/v1",
          context_window = item.context_length,
        }
      end
      return models
    end,
  },
})
"#
    .replace("@BASE@", &base);
    fs::write(setup.home().join("extensions/acme/providers/acme.lua"), lua).unwrap();

    let seam = Seam::new(setup.home());
    seam.store_key(
        "acme",
        Some("configured"),
        contract::Secret::new(configured_key.to_owned()),
    )
    .unwrap();
    seam.store_key(
        "acme",
        Some("entered"),
        contract::Secret::new(entered_key.to_owned()),
    )
    .unwrap();

    let error = seam
        .reviewer_models("acme", Some("entered"), clock())
        .expect_err("reviewer discovery must check the key just entered");
    assert_eq!(error.code, contract::ErrorCode::AuthenticationFailed);
    assert_eq!(
        error.message,
        "Rejected key for `acme` under label `entered`."
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "the uncached model list is requested");
    assert_eq!(
        requests[0].header("authorization"),
        Some(fakes::fingerprint(&format!("Bearer {entered_key}")).as_str()),
        "discovery sends the newly entered key"
    );
    assert!(
        fs::read(setup.home().join("credentials/acme/entered")).unwrap() == entered_key.as_bytes(),
        "the rejected key remains stored"
    );
}

#[cfg(test)]
mod browser {
    use fakes::MUST_SUCCEED_WITHIN;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::Duration;

    use fakes::Deadline;
    use fakes::clock::FakeClock;
    use fakes::{OauthReply, OauthServer, jwt};
    use serde_json::{Value, json};
    use tui::BrowserLogin;

    use extensions::Browser;

    const WAIT: Duration = Duration::from_secs(10);
    const ACCOUNT: &str = "acct_1";
    const EMAIL: &str = "alice@example.com";

    /// A browser holding a listener it bound at port 0 and never released,
    /// handed to the package through `callback_listener`: choosing and
    /// binding leave no gap for another listener. It records the authorize
    /// URL the way `ShownBrowser` shows it through its show.
    struct HeldBrowser {
        notify: mpsc::Sender<String>,
        listener: Mutex<Option<TcpListener>>,
        port: u16,
        taken: Mutex<Option<mpsc::Sender<()>>>,
    }

    impl HeldBrowser {
        fn recording() -> (Arc<Self>, mpsc::Receiver<String>) {
            let (notify, opened) = mpsc::channel();
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            (
                Arc::new(Self {
                    notify,
                    listener: Mutex::new(Some(listener)),
                    port,
                    taken: Mutex::new(None),
                }),
                opened,
            )
        }

        /// The held callback port: the package's port once installed with it.
        fn port(&self) -> u16 {
            self.port
        }

        /// Reports when the package takes the held listener: waiting on it
        /// proves `listen` bound before a cancel lands.
        fn take_signal(&self) -> mpsc::Receiver<()> {
            let (tx, rx) = mpsc::channel();
            *self.taken.lock().unwrap() = Some(tx);
            rx
        }
    }

    impl Browser for HeldBrowser {
        fn open(&self, url: &str) {
            match self.notify.send(url.to_owned()) {
                Ok(()) | Err(_) => {}
            }
        }

        fn show(&self, _url: &str, _code: &str) {}

        fn attended(&self) -> bool {
            true
        }

        fn callback_listener(&self, port: u16) -> std::io::Result<TcpListener> {
            if let Some(taken) = self.taken.lock().unwrap().take() {
                match taken.send(()) {
                    Ok(()) | Err(_) => {}
                }
            }
            if let Some(listener) = self.listener.lock().unwrap().take() {
                return Ok(listener);
            }
            TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        }
    }

    fn copy_package(dest: &Path, replacements: &[(&str, &str)]) {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../providers/codex");
        copy_tree(&source, dest, replacements);
    }

    fn copy_tree(source: &Path, dest: &Path, replacements: &[(&str, &str)]) {
        fs::create_dir_all(dest).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let target = dest.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target, replacements);
            } else {
                let mut text = fs::read_to_string(entry.path()).unwrap();
                for (from, to) in replacements {
                    text = text.replace(from, to);
                }
                fs::write(target, text).unwrap();
            }
        }
    }

    fn tokens(email: &str) -> (String, String) {
        let access = jwt(&json!({
            "https://api.openai.com/auth": { "chatgpt_account_id": ACCOUNT },
            "exp": 4_102_444_800u64,
        }));
        (access, jwt(&json!({ "email": email })))
    }

    fn exchange(access: &str, id: &str) -> OauthReply {
        OauthReply::raw(
            200,
            &json!({
                "access_token": access,
                "refresh_token": "rt_1",
                "id_token": id,
                "expires_in": 864000,
            })
            .to_string(),
        )
    }

    #[track_caller]
    fn await_opened(opened: &mpsc::Receiver<String>, wait: &Deadline) -> String {
        wait.recv_or_fail(opened, "the package to open the authorize URL")
    }

    #[track_caller]
    fn redirect(port: u16, target: &str) {
        let target = target.to_owned();
        fakes::within(
            "the callback to listen",
            Deadline::after(MUST_SUCCEED_WITHIN),
            move || {
                loop {
                    match TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
                        Ok(mut stream) => {
                            stream.set_read_timeout(Some(WAIT)).unwrap();
                            write!(stream, "GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
                            let mut reply = String::new();
                            stream.read_to_string(&mut reply).unwrap();
                            assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
                            return;
                        }
                        Err(_) => thread::yield_now(),
                    }
                }
            },
        );
    }

    fn state_of(url: &str) -> String {
        url.split_once('?')
            .unwrap()
            .1
            .split('&')
            .find_map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (name == "state").then(|| value.to_owned())
            })
            .unwrap()
    }

    fn port_of(url: &str) -> u16 {
        url.split_once('?')
            .unwrap()
            .1
            .split('&')
            .find_map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (name == "redirect_uri").then(|| value.to_owned())
            })
            .unwrap()
            .trim_start_matches("http%3A%2F%2Flocalhost%3A")
            .split_once('%')
            .unwrap()
            .0
            .parse()
            .unwrap()
    }

    fn install_codex(home: &Path, server: &OauthServer, port: u16) {
        let dest = home.join("extensions").join("codex");
        copy_package(
            &dest,
            &[
                ("https://auth.openai.com", &server.url()),
                ("local PORT = 1455", &format!("local PORT = {port}")),
            ],
        );
        crate::test_support::write_record(&dest);
    }

    #[test]
    fn a_browser_login_through_the_seam_stores_what_fiber_login_stores() {
        let root = fakes::TempDir::new("fiber-configure-login-browser");
        let home = root.path().join("home");
        ::support::private_fs::create_private_dir(&home).unwrap();
        let clock: Arc<dyn contract::clock::Clock> = FakeClock::new();
        let (access, id) = tokens(EMAIL);
        let server = OauthServer::start(vec![exchange(&access, &id)]);
        let (browser, opened) = HeldBrowser::recording();
        install_codex(&home, &server, browser.port());
        // A `SeamLogin` with a test-local browser: `login::browser_login`
        // builds `ShownBrowser` itself, which cannot hold the listener the
        // package binds through. The run below still covers the seam's
        // wiring into `cli::browser_login` and the store.
        let login: Arc<dyn BrowserLogin> = Arc::new(super::super::SeamLogin {
            home: home.clone(),
            name: "codex".to_owned(),
            browser: Arc::clone(&browser) as Arc<dyn Browser>,
            clock: Arc::clone(&clock),
            cancel: Arc::new(cli::LoginCancel::default()),
            method: extensions::LoginMethod::Browser,
        });
        let (done, finished) = mpsc::channel();
        thread::spawn(move || match done.send(login.run()) {
            Ok(()) | Err(_) => {}
        });
        let url = await_opened(&opened, &Deadline::after(MUST_SUCCEED_WITHIN));
        assert_eq!(
            port_of(&url),
            browser.port(),
            "the package was installed with the held port"
        );
        redirect(
            port_of(&url),
            &format!("/auth/callback?code=authcode-1&state={}", state_of(&url)),
        );
        let stored = Deadline::after(WAIT)
            .recv(&finished)
            .unwrap_or_else(|_| panic!("the login did not return within {WAIT:?}"))
            .unwrap();
        assert_eq!(
            stored,
            tui::Stored {
                path: "credentials/codex/alice@example.com".to_owned(),
                replaced: false,
            }
        );
        let bytes = fs::read(home.join("credentials/codex").join(EMAIL)).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({
                "token": access,
                "expires_at": 4_102_444_800u64,
                "refresh_token": "rt_1",
                "account_id": ACCOUNT,
            })
        );
        assert_eq!(
            fs::metadata(home.join("credentials/codex").join(EMAIL))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let global: Value =
            serde_json::from_str(&fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
        assert_eq!(global["providers"]["codex"]["credential"], json!(EMAIL));
    }

    #[test]
    fn cancelling_a_waiting_browser_login_through_the_seam_stores_nothing() {
        let root = fakes::TempDir::new("fiber-configure-login-cancel");
        let home = root.path().join("home");
        ::support::private_fs::create_private_dir(&home).unwrap();
        let clock: Arc<dyn contract::clock::Clock> = FakeClock::new();
        let (access, id) = tokens(EMAIL);
        let server = OauthServer::start(vec![exchange(&access, &id)]);
        let (browser, opened) = HeldBrowser::recording();
        let taken = browser.take_signal();
        install_codex(&home, &server, browser.port());
        // A `SeamLogin` with a test-local browser, as above.
        let login: Arc<dyn BrowserLogin> = Arc::new(super::super::SeamLogin {
            home: home.clone(),
            name: "codex".to_owned(),
            browser: Arc::clone(&browser) as Arc<dyn Browser>,
            clock: Arc::clone(&clock),
            cancel: Arc::new(cli::LoginCancel::default()),
            method: extensions::LoginMethod::Browser,
        });
        let (done, finished) = mpsc::channel();
        let running = Arc::clone(&login);
        thread::spawn(move || match done.send(running.run()) {
            Ok(()) | Err(_) => {}
        });
        let url = await_opened(&opened, &Deadline::after(MUST_SUCCEED_WITHIN));
        let callback_port = port_of(&url);
        assert_eq!(
            callback_port,
            browser.port(),
            "the package was installed with the held port"
        );
        // Taken, so `listen` bound: cancelling now ends the wait instead
        // of racing its start, which would leave the held listener behind.
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv_or_fail(&taken, "the package to take the callback listener");
        login.cancel();
        let result = Deadline::after(WAIT)
            .recv(&finished)
            .unwrap_or_else(|_| panic!("the cancelled login did not return within {WAIT:?}"));
        assert!(result.is_err(), "{result:?}");
        assert!(!home.join("credentials/codex").join(EMAIL).exists());
        let global = fs::read_to_string(home.join("config.json")).unwrap_or_default();
        assert!(!global.contains("credential"), "{global}");
        drop(server);
        fakes::within(
            "the callback port to bind again",
            Deadline::after(MUST_SUCCEED_WITHIN),
            move || {
                loop {
                    if TcpListener::bind((Ipv4Addr::LOCALHOST, callback_port)).is_ok() {
                        return;
                    }
                    thread::yield_now();
                }
            },
        );
    }

    /// A `LoginShow` that records each `open` through the production
    /// `ShownBrowser`.
    struct OpenShow {
        notify: mpsc::Sender<String>,
    }

    impl tui::LoginShow for OpenShow {
        fn open(&self, url: &str) {
            match self.notify.send(url.to_owned()) {
                Ok(()) | Err(_) => {}
            }
        }

        fn show(&self, _url: &str, _code: &str) {}
    }

    #[test]
    fn browser_login_through_the_production_entry_point_opens_the_authorize_url() {
        // Through `Configure::browser_login` (its factory and
        // `ShownBrowser`): the held port stays bound, so the production
        // browser's bind fails, but the authorize URL still reaches the
        // `LoginShow` through `ShownBrowser::open`. Broken factory wiring
        // or URL forwarding fails this test; the held-listener tests above
        // cover the success path through `cli::browser_login`.
        let root = fakes::TempDir::new("fiber-configure-login-factory");
        let home = root.path().join("home");
        ::support::private_fs::create_private_dir(&home).unwrap();
        let clock: Arc<dyn contract::clock::Clock> = FakeClock::new();
        let (access, id) = tokens(EMAIL);
        let server = OauthServer::start(vec![exchange(&access, &id)]);
        // Held, never released: choosing and binding leave no gap. The
        // production browser cannot take it, so the callback fails, but
        // the open proves the factory and the show.
        let held = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        install_codex(&home, &server, port);
        let seam = crate::configure::Seam::new(home.clone());
        let (tx, opened) = mpsc::channel();
        let login: Arc<dyn BrowserLogin> = tui::Configure::browser_login(
            &seam,
            "codex",
            Arc::new(OpenShow { notify: tx }),
            Arc::clone(&clock),
        );
        let (done, finished) = mpsc::channel();
        thread::spawn(move || match done.send(login.run()) {
            Ok(()) | Err(_) => {}
        });
        let url = await_opened(&opened, &Deadline::after(MUST_SUCCEED_WITHIN));
        assert_eq!(
            port_of(&url),
            port,
            "the package was installed with the held port"
        );
        // The callback fails on the held port, naming it and the
        // device-login way out; the held listener outlives the whole run.
        let result = Deadline::after(WAIT)
            .recv(&finished)
            .unwrap_or_else(|_| panic!("the login did not return within {WAIT:?}"));
        let error = result.expect_err("the production bind on the held port fails");
        assert!(
            error.message.contains(&format!("port {port}")),
            "{}",
            error.message
        );
        assert!(error.message.contains("is in use"), "{}", error.message);
        drop(held);
        drop(server);
    }
}
