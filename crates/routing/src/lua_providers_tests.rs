//! `add_lua` fills per-account host placeholders
//! (`docs/model-routing.md`, "A per-account host").

#![allow(clippy::unwrap_used, reason = "test code; a failure is the test's")]

use crate::test_support::{Rig, install_extension, load};
use fakes::MUST_SUCCEED_WITHIN;
use std::sync::Arc;
use std::sync::mpsc;

use config::Config;
use contract::ErrorCode;
use contract::events::Notice;
use contract::signing::SignRequest;
use extensions::Providers;
use serde_json::json;

use super::{Stage, add_lua, add_lua_with, session_credential};
use fakes::Deadline;

fn setup_home(name: &str) -> (fakes::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let rig = Rig::new(name);
    (rig.root, rig.home, rig.workspace)
}

fn install_acme(home: &std::path::Path) {
    install_acme_with_placeholders(home, json!({"workspace": {}}));
}

fn install_acme_with_placeholders(home: &std::path::Path, placeholders: serde_json::Value) {
    install_extension(
        home,
        "extensions/acme",
        json!({"name": "acme", "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
        &[(
            "acme",
            json!({
                "name": "acme",
                "placeholders": placeholders,
                "models": [{"id": "m", "protocol": "openai-responses",
                            "base_url": "https://{workspace}/v1", "context_window": 1000}],
            }),
        )],
    );
}

fn load_config(home: &std::path::Path, workspace: &std::path::Path, overrides: &[&str]) -> Config {
    load(home, workspace, "p", overrides)
}

#[test]
fn an_unconfigured_model_is_left_out_and_a_setting_fills_it() {
    let (_root, home, workspace) = setup_home("fiber-lua-placeholders");
    install_acme(&home);
    let config = load_config(&home, &workspace, &[]);
    let (mut providers, _) = Providers::load(&home).unwrap();
    let extensions = extensions::SessionExtensions::load(
        &home,
        &config,
        fakes::clock::FakeClock::new(),
        Arc::new(fakes::NoLock),
        None,
    );
    let (naming, _) = add_lua(
        &extensions,
        &mut providers,
        &config,
        &fakes::children::grouped_output,
        &|name| std::env::var(name).ok(),
    )
    .unwrap();
    assert!(
        naming.contains(&("acme".to_owned(), "m".to_owned())),
        "the naming list keeps the unconfigured model: {naming:?}"
    );
    assert_eq!(
        providers.resolve("acme/m").unwrap_err().code(),
        ErrorCode::ModelUnconfigured
    );

    let config = load_config(
        &home,
        &workspace,
        &["extensions.\"acme\".settings.workspace=adb-1.example"],
    );
    let (mut providers, _) = Providers::load(&home).unwrap();
    let extensions = extensions::SessionExtensions::load(
        &home,
        &config,
        fakes::clock::FakeClock::new(),
        Arc::new(fakes::NoLock),
        None,
    );
    let _ = add_lua(
        &extensions,
        &mut providers,
        &config,
        &fakes::children::grouped_output,
        &|name| std::env::var(name).ok(),
    )
    .unwrap();
    assert_eq!(
        providers.resolve("acme/m").unwrap().model.base_url,
        "https://adb-1.example/v1"
    );
}

#[test]
fn add_lua_with_reports_each_stages_own_notices_without_duplicating_catalog_notices() {
    let (_root, home, workspace) = setup_home("fiber-lua-stage-reports");
    install_acme(&home);
    let config = load_config(&home, &workspace, &[]);
    let (mut providers, _) = Providers::load(&home).unwrap();
    let extensions = extensions::SessionExtensions::load(
        &home,
        &config,
        fakes::clock::FakeClock::new(),
        Arc::new(fakes::NoLock),
        None,
    );
    let catalog_notice = Notice {
        code: ErrorCode::ModelInvalid,
        message: "The catalog rejected `acme/m`.".to_owned(),
        extension: Some("acme".to_owned()),
    };
    let mut catalog_notices = Vec::new();
    let mut stages = Vec::new();
    let (naming, returned_notices) = add_lua_with(
        &extensions,
        &mut providers,
        &config,
        &fakes::children::grouped_output,
        &|name| std::env::var(name).ok(),
        |_| {
            catalog_notices = vec![catalog_notice.clone()];
            catalog_notices.clone()
        },
        &mut |stage, providers, notices| {
            stages.push((stage, providers.data("acme").models.len(), notices.to_vec()));
        },
    )
    .unwrap();

    assert!(naming.contains(&("acme".to_owned(), "m".to_owned())));
    assert_eq!(
        stages
            .iter()
            .map(|(stage, _, _)| stage.name())
            .collect::<Vec<_>>(),
        ["lua_add", "catalog_apply", "placeholder_fill"]
    );
    assert_eq!(
        stages
            .iter()
            .map(|(stage, _, _)| *stage)
            .collect::<Vec<_>>(),
        [
            Stage::LuaAdded,
            Stage::CatalogApplied,
            Stage::PlaceholdersFilled
        ]
    );
    assert_eq!(
        stages
            .iter()
            .map(|(_, count, _)| *count)
            .collect::<Vec<_>>(),
        [1, 1, 0]
    );
    assert!(stages[0].2.is_empty());
    assert_eq!(
        stages[1].2.as_slice(),
        std::slice::from_ref(&catalog_notice)
    );
    assert_eq!(stages[2].2.len(), 1);
    assert!(stages[2].2[0].message.contains("acme/m"));
    assert!(stages[2].2[0].message.contains("workspace"));

    assert!(!returned_notices.contains(&catalog_notice));
    assert_eq!(returned_notices, stages[2].2);
    let mut startup_notices = returned_notices;
    startup_notices.extend(catalog_notices);
    assert_eq!(
        startup_notices
            .iter()
            .filter(|notice| notice == &&catalog_notice)
            .count(),
        1
    );
}

#[test]
fn a_settings_file_that_cannot_be_read_fails_with_config_invalid() {
    let (_root, home, workspace) = setup_home("fiber-lua-placeholders-bad");
    install_acme(&home);
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::write(home.join("config/acme.json"), "not json").unwrap();
    let config = load_config(&home, &workspace, &[]);
    let (mut providers, _) = Providers::load(&home).unwrap();
    let extensions = extensions::SessionExtensions::load(
        &home,
        &config,
        fakes::clock::FakeClock::new(),
        Arc::new(fakes::NoLock),
        None,
    );
    let err = add_lua(
        &extensions,
        &mut providers,
        &config,
        &fakes::children::grouped_output,
        &|name| std::env::var(name).ok(),
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
}

/// Installs an `acme` extension whose provider script is `lua` and loads
/// it into a session: the providers, and the extensions that must outlive
/// them.
fn acme_with_lua(
    name: &str,
    lua: &str,
) -> (fakes::TempDir, Providers, extensions::SessionExtensions) {
    let (root, home, workspace) = setup_home(name);
    let src = home.join("src").join("acme");
    install_extension(
        &home,
        "src/acme",
        json!({"name": "acme", "version": "v0.0.0", "fiber": "0.0.0", "api": 1}),
        &[(
            "acme",
            json!({
                "name": "acme",
                "credential_name": "shared",
                "models": [{"id": "m", "protocol": "openai-responses",
                            "base_url": "https://x.example/v1"}],
            }),
        )],
    );
    std::fs::create_dir_all(src.join("providers")).unwrap();
    std::fs::write(src.join("providers/acme.lua"), lua).unwrap();
    extensions::plan(
        &home,
        &extensions::Request::Path(src),
        "0.1.0",
        &extensions::Origin::github(),
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap()
    .commit()
    .unwrap();
    let config = load_config(&home, &workspace, &[]);
    let (mut providers, _) = Providers::load(&home).unwrap();
    let extensions = extensions::SessionExtensions::load(
        &home,
        &config,
        fakes::clock::FakeClock::new(),
        Arc::new(fakes::NoLock),
        None,
    );
    let _ = add_lua(
        &extensions,
        &mut providers,
        &config,
        &fakes::children::grouped_output,
        &|name| std::env::var(name).ok(),
    )
    .unwrap();
    (root, providers, extensions)
}

#[test]
fn the_session_label_and_shared_credential_name_reach_credential() {
    let (_root, providers, _extensions) = acme_with_lua(
        "fiber-lua-credential-pair",
        "fiber.provider(\"acme\", { credential = { timeout = 60000, run = function(who)\
          return { token = who.credential .. \"/\" .. who.label, expires_at = 4102444800 } end } })\n",
    );
    let data = providers.data("acme");
    // The lookup blocks on Lua, so it runs on its own thread under a
    // deadline instead of hanging the test.
    let (done, looked_up) = mpsc::channel();
    std::thread::spawn(move || {
        drop(done.send(session_credential(
            providers.lua("acme"),
            &data,
            "work",
            || panic!("no key is read when credential() is registered"),
        )))
    });
    let (key, signer) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&looked_up)
        .expect("the lookup ended in time")
        .unwrap();
    assert!(key.is_none(), "no key file is needed past credential()");
    let signer = signer.unwrap();
    let headers = signer
        .sign(&SignRequest {
            method: "POST",
            url: "https://x.example/v1",
            headers: &[],
            body: b"{}",
        })
        .unwrap();
    assert_eq!(
        headers,
        [("authorization".to_owned(), "Bearer shared/work".to_owned())]
    );
}

#[test]
fn a_lua_provider_without_credential_reads_the_key_file() {
    // The script registers `models` only, so the key file is the
    // credential and nothing signs requests.
    let (_root, providers, _extensions) = acme_with_lua(
        "fiber-lua-no-credential",
        "fiber.provider(\"acme\", { models = { timeout = 1000, run = function() return {} end } })\n",
    );
    let data = providers.data("acme");
    let (key, signer) = session_credential(providers.lua("acme"), &data, "work", || {
        Ok(config::Secret::new("file-key".to_owned()))
    })
    .unwrap();
    assert_eq!(key.unwrap().expose(), "file-key");
    assert!(signer.is_none());
}
