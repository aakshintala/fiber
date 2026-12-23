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
    ::support::private_fs::create_private_dir(&home).unwrap();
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
    ::support::private_fs::create_private_dir(&home).unwrap();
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
            recommended: Vec::new(),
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

#[test]
fn models_arg_carries_credential_token_and_headers_as_secrets() {
    let root = fakes::TempDir::new("fiber-models-arg-token-headers");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let extension_dir = root.path().join("ext");
    ::support::private_fs::create_private_dir(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(extension_dir.join("providers")).unwrap();
    fs::write(
        extension_dir.join("providers/p.lua"),
        "fiber.provider(\"p\", { credential = { timeout = 1000, \
             run = function() return { token = 'models-token', expires_at = 4102444800, \
             headers = { ['x-account'] = 'models-account' } } end } })",
    )
    .unwrap();
    let extension = Arc::new(crate::LuaExtension::new(
        "ext",
        extension_dir,
        home.clone(),
        FakeClock::new(),
    ));
    let provider = LuaProvider::new(extension, "p");
    let providers = Providers {
        by_name: BTreeMap::from([(
            "p".to_owned(),
            ProviderData {
                recommended: Vec::new(),
                name: "p".to_owned(),
                credential_from: config::CredentialFrom::Stored {
                    credential: None,
                    login: None,
                },
                credential_name: None,
                headers: BTreeMap::new(),
                placeholders: BTreeMap::new(),
                models: Vec::new(),
                reviewer_model: None,
            },
        )]),
        ..Default::default()
    };
    let config = Config::load(Sources {
        home,
        workspace,
        project: ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    })
    .unwrap();
    let arg = fakes::within(
        "providers.models_arg credential fields",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            providers
                .models_arg(
                    "ext",
                    &provider,
                    &config,
                    &fakes::children::grouped_output,
                    &|_| None,
                )
                .unwrap()
                .unwrap()
        },
    );
    assert_eq!(arg.key, None);
    assert_eq!(
        arg.token.as_ref().map(config::Secret::expose),
        Some("models-token")
    );
    assert_eq!(
        arg.headers
            .as_ref()
            .and_then(|headers| headers.get("x-account"))
            .map(config::Secret::expose),
        Some("models-account")
    );
    assert_eq!(
        arg.to_value(),
        json!({
            "token": "models-token",
            "headers": {"x-account": "models-account"},
            "placeholders": {}
        })
    );
    let debug = format!("{arg:?}");
    assert!(!debug.contains("models-token"), "{debug}");
    assert!(!debug.contains("models-account"), "{debug}");
}

#[test]
fn login_discovery_http_status_is_call_scoped() {
    let root = fakes::TempDir::new("fiber-login-discovery-http-status");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let extension_dir = root.path().join("ext");
    ::support::private_fs::create_private_dir(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(extension_dir.join("providers")).unwrap();
    config::store_credential(
        &home,
        "p",
        "default",
        &config::Secret::new("test-key".into()),
    )
    .unwrap();
    let server = fakes::ProviderServer::start([
        fakes::Response::status(401, "{}"),
        fakes::Response::status(500, "{}"),
        fakes::Response::status(401, "{}"),
        fakes::Response::drop_connection(),
        fakes::Response::status(401, "{}"),
    ])
    .unwrap();
    let url = format!("{}/models", server.url());
    fs::write(
        extension_dir.join("providers/p.lua"),
        format!(
            "local calls = 0\n\
             fiber.provider(\"p\", {{ models = {{ timeout = 5000, run = function()\n\
             calls = calls + 1\n\
             if calls == 3 then\n\
             host.http({{ url = \"{url}\", method = \"GET\" }})\n\
             host.http({{ url = \"{url}\", method = \"GET\" }})\n\
             error(\"callback failed after transport error\")\n\
             end\n\
             if calls == 4 then error(\"callback failed without HTTP\") end\n\
             local reply = host.http({{ url = \"{url}\", method = \"GET\" }})\n\
             if calls == 5 then return {{}} end\n\
             error(\"models callback failed \" .. tostring(reply.status))\n\
             end }} }})"
        ),
    )
    .unwrap();
    let extension = Arc::new(crate::LuaExtension::new(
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
    let mut providers = Providers::default();
    providers.declared.insert(
        "ext".to_owned(),
        BTreeMap::from([("p".to_owned(), vec![server.url()])]),
    );
    let no_env = |_name: &str| None;
    let cases = [
        (Some(401), 1),
        (Some(500), 1),
        (None, 1),
        (None, 1),
        (None, 0),
    ];
    let (observed, request_count) = fakes::within(
        "providers.login_discovery_http_status",
        Deadline::after(fakes::WHOLE_SUBSYSTEM_WITHIN),
        move || {
            let run = &fakes::children::grouped_output;
            let observed = cases
                .iter()
                .map(|_| providers.add_lua_for_login("ext", &provider, &config, run, &no_env))
                .collect::<Vec<_>>();
            (observed, server.requests().len())
        },
    );

    for ((notices, status), (expected_status, expected_notices)) in observed.into_iter().zip(cases)
    {
        assert_eq!(status, expected_status);
        assert_eq!(notices.len(), expected_notices, "{notices:?}");
        if expected_status == Some(500) {
            assert_ne!(notices[0].notice.code, ErrorCode::AuthenticationFailed);
        }
    }
    assert_eq!(request_count, 5);
}

fn clash_fixture(
    overrides: &[&str],
) -> (
    fakes::TempDir,
    Config,
    Arc<LuaProvider>,
    Arc<LuaProvider>,
    Providers,
) {
    let root = fakes::TempDir::new("fiber-provider-name-clash");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    config::write_model_cache(
        &home,
        "dup",
        &json!([{
            "id": "m",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000
        }]),
    )
    .unwrap();
    let config = Config::load(Sources {
        home: home.clone(),
        workspace,
        project: ProjectKey::new("p").unwrap(),
        overrides: overrides.iter().map(|value| (*value).to_owned()).collect(),
    })
    .unwrap();
    let provider = |short: &str| {
        let dir = root.path().join(short);
        fs::create_dir_all(&dir).unwrap();
        let extension = Arc::new(crate::LuaExtension::new(
            format!("fiber.test/{short}"),
            dir,
            home.clone(),
            FakeClock::new(),
        ));
        LuaProvider::new(extension, "dup")
    };
    let mut providers = Providers::default();
    for extension in ["fiber.test/a", "fiber.test/b"] {
        providers.declared.insert(
            extension.to_owned(),
            BTreeMap::from([("dup".to_owned(), vec!["http://127.0.0.1:1/v1".to_owned()])]),
        );
    }
    providers.code_candidates.insert("dup".to_owned());
    let a = provider("a");
    let b = provider("b");
    (root, config, a, b, providers)
}

#[test]
fn providers_added_by_different_extensions_clash_and_clear_the_first() {
    let (_root, config, a, b, mut providers) = clash_fixture(&[]);
    let first = providers.add_lua(
        "fiber.test/a",
        &a,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(first.is_empty(), "{first:?}");
    assert_eq!(providers.names().collect::<Vec<_>>(), ["dup"]);

    let notices = providers.add_lua(
        "fiber.test/b",
        &b,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    // `docs/extensions.md`, "What writing a provider looks like": a clash notice names both extensions.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension, None);
    assert_eq!(
        notices[0].message,
        "Extensions `fiber.test/a` and `fiber.test/b` both register the provider `dup`, so neither provides it."
    );
    assert!(providers.get("dup").is_none());
    assert!(providers.lua("dup").is_none());
    assert!(!providers.extension_of.contains_key("dup"));
    assert!(!providers.addenda.contains_key("dup"));
    assert!(!providers.unconfigured.contains_key("dup"));
    assert!(!providers.code_candidates.contains("dup"));
    assert!(!providers.could_register("dup"));
    assert!(providers.names().next().is_none());

    let repeated = providers.add_lua(
        "fiber.test/a",
        &a,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(repeated.is_empty(), "{repeated:?}");
    assert!(providers.names().next().is_none());
    let c_dir = _root.path().join("c");
    fs::create_dir_all(&c_dir).unwrap();
    let c_extension = Arc::new(crate::LuaExtension::new(
        "fiber.test/c",
        c_dir,
        _root.path().join("home"),
        FakeClock::new(),
    ));
    let c = LuaProvider::new(c_extension, "dup");
    providers.declared.insert(
        "fiber.test/c".to_owned(),
        BTreeMap::from([("dup".to_owned(), vec!["http://127.0.0.1:1/v1".to_owned()])]),
    );
    let third = providers.add_lua(
        "fiber.test/c",
        &c,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(third.is_empty(), "{third:?}");
    assert!(providers.names().next().is_none());
}

#[test]
fn providers_disabled_for_one_extension_are_not_admitted() {
    let override_value = r#"extensions."fiber.test/a".providers.disabled=["dup"]"#;
    let (_root, config, a, _, mut providers) = clash_fixture(&[override_value]);
    let notices = providers.add_lua(
        "fiber.test/a",
        &a,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.names().next().is_none());
    assert!(providers.get("dup").is_none());
    assert!(providers.lua("dup").is_none());
    assert!(!providers.coded.contains("fiber.test/a"));
}
