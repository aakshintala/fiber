use std::fs;

use config::{CredentialSource, ProjectKey, ProviderData, Sources};
use fakes::Deadline;
use fakes::clock::FakeClock;
use serde_json::json;

use super::*;

#[test]
fn add_lua_detailed_reuses_suppression_for_combined_and_detailed_notices() {
    let root = fakes::TempDir::new("fiber-provider-suppression-once");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let extension_dir = root.path().join("ext");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&extension_dir).unwrap();
    config::write_model_cache(
        &home,
        "p",
        &json!([
            {
                "id": "bad",
                "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1",
                "context_window": 0
            },
            {
                "id": "omitted",
                "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1",
                "context_window": 1000,
                "omit_reason": "no serving endpoint"
            }
        ]),
    )
    .unwrap();
    let extension = std::sync::Arc::new(crate::LuaExtension::new(
        "ext",
        extension_dir,
        home.clone(),
        FakeClock::new(),
    ));
    let provider = LuaProvider::new(extension, "p");
    let config = Config::load(Sources {
        home,
        workspace,
        project: ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap();
    let mut detailed_providers = Providers::default();
    detailed_providers.declared.insert(
        "ext".to_owned(),
        BTreeMap::from([("p".to_owned(), vec!["http://127.0.0.1:1/v1".to_owned()])]),
    );

    let first_detailed = detailed_providers.add_lua_detailed(
        "ext",
        &provider,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(
        first_detailed
            .iter()
            .map(|discovery| discovery.notice.code.clone())
            .collect::<Vec<_>>(),
        [ErrorCode::ModelOmitted, ErrorCode::ModelInvalid]
    );
    assert_eq!(first_detailed[1].rejected_model_id.as_deref(), Some("bad"));
    let repeated_detailed = detailed_providers.add_lua_detailed(
        "ext",
        &provider,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    // `docs/model-routing.md`, "Model discovery": repeated admissions report only notices not already reported.
    assert!(repeated_detailed.is_empty(), "{repeated_detailed:?}");

    let mut combined_providers = Providers::default();
    combined_providers.declared.insert(
        "ext".to_owned(),
        BTreeMap::from([("p".to_owned(), vec!["http://127.0.0.1:1/v1".to_owned()])]),
    );
    let first_combined = combined_providers.add_lua(
        "ext",
        &provider,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(
        first_combined
            .iter()
            .map(|notice| notice.code.clone())
            .collect::<Vec<_>>(),
        [ErrorCode::ModelOmitted, ErrorCode::ModelInvalid]
    );
    let repeated_combined = combined_providers.add_lua(
        "ext",
        &provider,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    // `docs/model-routing.md`, "Model discovery": repeated admissions report only notices not already reported.
    assert!(repeated_combined.is_empty(), "{repeated_combined:?}");
}

/// A credential source that cannot be read is the error, never an
/// absent key: `models_arg` returns `Error::Config`, so the caller
/// reports the real cause instead of running `models()` keyless.
#[test]
fn models_arg_returns_a_credential_read_failure() {
    let root = fakes::TempDir::new("fiber-models-arg-credential-error");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    // A directory reads as a file nowhere: canonicalisation
    // succeeds, the read fails, and the failure holds on every
    // platform.
    let unreadable = root.path().join("unreadable");
    fs::create_dir_all(&unreadable).unwrap();
    let dir = root.path().join("ext");
    fs::create_dir_all(dir.join("providers")).unwrap();
    fs::write(
        dir.join("providers").join("p.lua"),
        "fiber.provider(\"p\", { models = { timeout = 5000, \
             run = function() return {} end } })",
    )
    .unwrap();
    let extension = Arc::new(crate::LuaExtension::new(
        "ext",
        dir,
        home.clone(),
        FakeClock::new(),
    ));
    let provider = LuaProvider::new(extension, "p");
    let mut by_name = BTreeMap::new();
    by_name.insert(
        "p".to_owned(),
        ProviderData {
            name: "p".to_owned(),
            credential_from: config::CredentialFrom::Stored {
                credential: Some(CredentialSource::File(unreadable)),
                login: None,
            },
            credential_name: None,
            headers: BTreeMap::new(),
            placeholders: BTreeMap::new(),
            models: Vec::new(),
            reviewer_model: None,
        },
    );
    let providers = Providers {
        by_name,
        ..Default::default()
    };
    let config = Config::load(Sources {
        home,
        workspace,
        project: ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap();
    let error = fakes::within(
        "providers.models_arg",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            providers.models_arg(
                "ext",
                &provider,
                &config,
                &fakes::children::grouped_output,
                &|_| None,
            )
        },
    )
    .unwrap_err();
    assert!(
        matches!(error, Error::Config(_)),
        "an unreadable credential file is the error, never an absent key: {error:?}"
    );
    assert_eq!(error.code(), ErrorCode::IoFailed);
}
