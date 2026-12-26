//! Provider call dispatch and case verdicts (`docs/testing.md`, "Testing an extension").

#![allow(
    clippy::unwrap_used,
    reason = "the call dispatch assertion fails with its result"
)]

use std::sync::Arc;

use serde_json::{Value, json};

use super::{
    CallOutcome, Verdict, compare_credential, compare_result, failure_verdict, provider_extension,
    run_call, run_call_in,
};

#[test]
fn cost_and_models_dispatch_and_anything_else_names_both() {
    let cost = super::Call {
        provider: "p".to_owned(),
        function: "cost".to_owned(),
        arg: json!({"generation_id": "gen-abc", "base_url": "https://example.test"}),
    };
    assert!(matches!(super::ready(&cost), Ok(super::Ready::Cost(_))));

    let models = super::Call {
        provider: "p".to_owned(),
        function: "models".to_owned(),
        arg: json!({}),
    };
    assert!(matches!(super::ready(&models), Ok(super::Ready::Models(_))));

    let usage = super::Call {
        provider: "p".to_owned(),
        function: "usage".to_owned(),
        arg: json!({}),
    };
    let error = super::ready(&usage).unwrap_err();
    assert!(
        error.contains("cost") && error.contains("models") && error.contains("quota"),
        "{error}"
    );
}

#[test]
fn quota_takes_an_optional_label_and_key() {
    for arg in [
        json!({}),
        json!({"label": "work"}),
        json!({"key": "sk"}),
        json!({"key": null}),
        json!({"label": "work", "key": "sk"}),
    ] {
        let call = super::Call {
            provider: "p".to_owned(),
            function: "quota".to_owned(),
            arg: arg.clone(),
        };
        assert!(
            matches!(super::ready(&call), Ok(super::Ready::Quota { .. })),
            "{arg}: {}",
            super::ready(&call).unwrap_err()
        );
    }
    let labelled = super::Call {
        provider: "p".to_owned(),
        function: "quota".to_owned(),
        arg: json!({"label": "work"}),
    };
    assert_eq!(super::ready(&labelled).unwrap().label(), Some("work"));
    let bare = super::Call {
        provider: "p".to_owned(),
        function: "quota".to_owned(),
        arg: json!({}),
    };
    assert_eq!(super::ready(&bare).unwrap().label(), None);
    for arg in [
        json!({"generation_id": "x"}),
        json!({"label": 7}),
        json!({"key": 7}),
        json!([]),
        json!(null),
    ] {
        let call = super::Call {
            provider: "p".to_owned(),
            function: "quota".to_owned(),
            arg: arg.clone(),
        };
        let error = super::ready(&call).unwrap_err();
        assert!(error.contains("call.arg"), "{arg}: {error}");
    }
}

#[test]
fn models_takes_an_optional_key_and_placeholders() {
    for (arg, key, placeholders) in [
        (json!({}), None, json!({})),
        (json!({"key": "k"}), Some("k"), json!({})),
        (json!({"key": null}), None, json!({})),
        (
            json!({"placeholders": {"workspace": "h"}}),
            None,
            json!({"workspace": "h"}),
        ),
        (
            json!({"key": "k", "placeholders": {"workspace": "h"}}),
            Some("k"),
            json!({"workspace": "h"}),
        ),
    ] {
        let built = super::models_args(&arg).unwrap();
        assert_eq!(built.key.as_ref().map(|key| key.expose()), key, "{arg}");
        assert_eq!(json!(built.placeholders), placeholders, "{arg}");
    }
    for arg in [
        json!({"key": 1}),
        json!({"placeholders": []}),
        json!({"placeholders": {"w": 1}}),
        json!({"generation_id": "gen-abc"}),
        json!([]),
        json!(null),
        json!("x"),
    ] {
        let error = super::models_args(&arg).unwrap_err();
        assert!(error.contains("call.arg"), "{arg}: {error}");
    }
}

#[test]
fn credential_functions_validate_their_arguments() {
    for (function, arg) in [
        ("credential", json!({})),
        ("credential", json!({"label": "work"})),
        ("login", json!({"method": "browser"})),
        ("login", json!({"method": "device", "label": "work"})),
        (
            "sign",
            json!({"method": "POST", "url": "https://example.test", "headers": {}}),
        ),
        (
            "sign",
            json!({"method": "GET", "url": "https://example.test", "headers": {"x-test": "value"}}),
        ),
    ] {
        let call = super::Call {
            provider: "p".to_owned(),
            function: function.to_owned(),
            arg,
        };
        assert!(super::ready(&call).is_ok(), "{function}: {}", call.arg);
    }
    for (function, arg) in [
        ("credential", json!(null)),
        ("credential", json!({"label": 1})),
        ("credential", json!({"other": true})),
        ("login", json!({})),
        ("login", json!({"method": "other"})),
        ("login", json!({"method": "browser", "other": true})),
        (
            "sign",
            json!({"method": "POST", "url": "https://example.test"}),
        ),
        (
            "sign",
            json!({"method": "POST", "url": "https://example.test", "headers": {"x": 1}}),
        ),
        (
            "sign",
            json!({"method": 1, "url": "https://example.test", "headers": {}}),
        ),
        ("sign", json!({"method": "POST", "url": 1, "headers": {}})),
        (
            "sign",
            json!({"method": "POST", "url": "https://example.test", "headers": {}, "label": "work"}),
        ),
    ] {
        let call = super::Call {
            provider: "p".to_owned(),
            function: function.to_owned(),
            arg,
        };
        assert!(super::ready(&call).is_err(), "{function}: {}", call.arg);
    }
}

#[test]
fn models_arg_accepts_optional_token_and_secret_headers() {
    let arg = super::models_args(&json!({
        "token": "token-secret",
        "headers": {"chatgpt-account-id": "account-secret"},
        "placeholders": {"workspace": "h.example"}
    }))
    .expect("credential values form a models argument");

    assert_eq!(
        arg.token.as_ref().map(config::Secret::expose),
        Some("token-secret")
    );
    let headers = arg.headers.expect("the header table is preserved");
    assert_eq!(
        headers
            .get("chatgpt-account-id")
            .map(config::Secret::expose),
        Some("account-secret")
    );
    assert_eq!(arg.placeholders["workspace"], "h.example");

    for malformed in [
        json!({"token": 7}),
        json!({"headers": []}),
        json!({"headers": {"chatgpt-account-id": 7}}),
    ] {
        assert!(
            super::models_args(&malformed).is_err(),
            "accepted malformed argument {malformed}"
        );
    }

    let absent = super::models_args(&json!({"token": null, "headers": null}))
        .expect("null is an absent optional value");
    assert!(absent.token.is_none());
    assert!(absent.headers.is_none());
}

fn returns(value: Value) -> CallOutcome {
    CallOutcome::Returns(value)
}

fn error(value: Value) -> CallOutcome {
    CallOutcome::Error(value)
}

#[test]
fn an_unknown_call_function_returns_a_malformed_verdict() {
    let case = super::CallCase {
        name: Some("unknown-function".to_owned()),
        steps: vec![super::super::format::CallStep {
            operation: super::CallOperation::Invoke {
                call: super::Call {
                    provider: "p".to_owned(),
                    function: "unknown".to_owned(),
                    arg: json!({}),
                },
                outcome: returns(json!({})),
            },
            clock: Vec::new(),
        }],
        credentials: Default::default(),
        expect_credentials: Default::default(),
        exact_credentials: false,
        attended: false,
        clock: Vec::new(),
        host: super::super::format::Host::default(),
    };

    let verdict = run_call(case, fakes::clock::FakeClock::new());

    assert_eq!(
        verdict,
        Verdict::Malformed(vec![
            "call.function: unsupported `unknown`; supported functions are `cost`, `models`, `quota`, `login`, `credential` and `sign`".to_owned(),
        ])
    );
}

#[test]
fn failure_verdict_distinguishes_pass_from_failure() {
    assert_eq!(failure_verdict(Vec::new()), Verdict::Pass);

    let failures = vec!["returns: values differ".to_owned()];
    assert_eq!(failure_verdict(failures.clone()), Verdict::Fail(failures));
}

#[test]
fn returns_and_error_use_the_case_json_subset_matcher() {
    assert!(compare_result(&returns(json!(0.5)), Ok(json!(0.5))).is_empty());

    let mismatch = compare_result(&returns(json!(0.4)), Ok(json!(0.5))).join("\n");
    assert!(mismatch.contains("returns"), "{mismatch}");

    assert!(
        compare_result(
            &error(json!({"code": "extension_failed"})),
            Err(json!({"code": "extension_failed", "message": "lookup failed"}))
        )
        .is_empty()
    );

    let mismatch = compare_result(
        &error(json!({"code": "io_failed"})),
        Err(json!({"code": "extension_failed", "message": "lookup failed"})),
    )
    .join("\n");
    assert!(mismatch.contains("error.code"), "{mismatch}");
}

#[test]
fn exact_credential_expectations_compare_the_whole_nested_value() {
    let expected = json!({"token": "t", "metadata": {"account_id": "a"}});
    assert!(compare_credential(&expected, &expected, true).is_ok());
    let wrong_value = json!({"token": "wrong", "metadata": {"account_id": "a"}});
    assert!(compare_credential(&expected, &wrong_value, true).is_err());
    assert!(compare_credential(&expected, &wrong_value, false).is_err());

    let extra = json!({"token": "t", "metadata": {"account_id": "a"}, "email": "a@example.test"});
    assert!(compare_credential(&expected, &extra, true).is_err());
    assert!(compare_credential(&expected, &extra, false).is_ok());

    let missing = json!({"metadata": {"account_id": "a"}});
    assert!(compare_credential(&expected, &missing, true).is_err());
    assert!(compare_credential(&expected, &missing, false).is_err());

    let nested_extra =
        json!({"token": "t", "metadata": {"account_id": "a", "email": "a@example.test"}});
    assert!(compare_credential(&expected, &nested_extra, true).is_err());

    let null_field = json!({"token": "t", "email": null});
    let missing_null = json!({"token": "t"});
    assert!(compare_credential(&null_field, &missing_null, true).is_err());
    assert!(compare_credential(&null_field, &missing_null, false).is_ok());
}

#[test]
fn exact_credential_arrays_match_when_every_element_matches() {
    let expected = json!([{"id": 1, "meta": {"account": "a"}}, {"id": 2}]);
    let same = json!([{"id": 1, "meta": {"account": "a"}}, {"id": 2}]);
    assert!(compare_credential(&expected, &same, true).is_ok());
}

#[test]
fn exact_credential_arrays_of_different_length_do_not_match() {
    let expected = json!([{"id": 1}, {"id": 2}]);
    let longer = json!([{"id": 1}, {"id": 2}, {"id": 3}]);
    let shorter = json!([{"id": 1}]);
    for actual in [&longer, &shorter] {
        assert!(
            compare_credential(&expected, actual, true).is_err(),
            "{actual}"
        );
    }
}

#[test]
fn exact_credential_arrays_need_every_element_to_match_in_shape() {
    let expected = json!([{"id": 1}, {"id": 2, "meta": {"account": "a"}}]);

    let differing_value = json!([{"id": 1}, {"id": 3, "meta": {"account": "a"}}]);
    assert!(compare_credential(&expected, &differing_value, true).is_err());
    assert!(compare_credential(&expected, &differing_value, false).is_err());

    let extra_element_field =
        json!([{"id": 1}, {"id": 2, "meta": {"account": "a"}, "email": "a@example.test"}]);
    assert!(compare_credential(&expected, &extra_element_field, true).is_err());
    assert!(compare_credential(&expected, &extra_element_field, false).is_ok());

    let nested_extra_in_element =
        json!([{"id": 1}, {"id": 2, "meta": {"account": "a", "email": "a@example.test"}}]);
    assert!(compare_credential(&expected, &nested_extra_in_element, true).is_err());
    assert!(compare_credential(&expected, &nested_extra_in_element, false).is_ok());
}

#[test]
fn exact_credential_same_length_arrays_pass_and_an_array_is_not_a_scalar_or_object() {
    let expected = json!([1, "two", null]);
    let same = json!([1, "two", null]);
    assert!(compare_credential(&expected, &same, true).is_ok());

    let object = json!({"0": 1});
    assert!(compare_credential(&json!([1]), &object, true).is_err());
    assert!(compare_credential(&json!([1]), &json!(1), true).is_err());
}

#[test]
fn an_error_when_a_return_was_expected_names_returns() {
    let error = compare_result(
        &returns(json!(0.5)),
        Err(json!({"code": "extension_failed", "message": "lookup failed"})),
    )
    .join("\n");
    assert!(error.contains("returns"), "{error}");
}

/// The first-party package whose short name is the provider, and a
/// competitor that also registers it under a differing name.
const OPENROUTER: &str = "github.com/aakshintala/fiber/providers/openrouter";
const COMPETITOR: &str = "fiber.test/openrouter-competitor";

fn fixture_home(name: &str) -> (fakes::TempDir, std::path::PathBuf) {
    let root = fakes::TempDir::new(name);
    let home = root.path().join("home");
    std::fs::create_dir_all(home.join("extensions")).unwrap();
    (root, home)
}

/// Writes the package's directory with a manifest and an entry script
/// that registers `provider`, or nothing when `provider` is `None`.
fn install_package(home: &std::path::Path, package: &str, provider: Option<&str>) {
    let dir = home.join("extensions").join(config::dir_name(package));
    std::fs::create_dir_all(&dir).unwrap();
    let mut manifest = json!({"name": package, "version": "0.1.0", "fiber": "0.0.0", "api": 1});
    if let Some(name) = provider {
        manifest["providers"] = json!({name: []});
    }
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    let lua = provider.map_or_else(String::new, |name| {
        format!(
            "fiber.provider({name:?}, {{ cost = {{ timeout = 5000, \
             run = function() return 0.5 end }} }})"
        )
    });
    if let Some(name) = provider {
        std::fs::create_dir_all(dir.join("providers")).unwrap();
        std::fs::write(dir.join("providers").join(format!("{name}.lua")), lua).unwrap();
    }
}

fn installed(package: &str) -> crate::Installed {
    installed_with_depends(package, std::collections::BTreeMap::new())
}

fn installed_with_depends(
    package: &str,
    depends: std::collections::BTreeMap<String, String>,
) -> crate::Installed {
    crate::Installed {
        name: package.to_owned(),
        version: "0.1.0".to_owned(),
        provenance: crate::Provenance::Path(std::path::PathBuf::from("test")),
        requested: true,
        floor: None,
        depends,
    }
}

/// The name of the package `provider_extension` picks, if any.
fn resolved(
    installed: &[crate::Installed],
    provider: &str,
    home: &std::path::Path,
) -> Option<String> {
    let clock: Arc<dyn contract::clock::Clock> =
        support::clock::Manual::with_sleep(support::clock::Sleep::Waits);
    let host = crate::HostScript::new(Vec::new(), Vec::new(), Vec::new());
    provider_extension(installed, provider, home, &clock, &host, true)
        .map(|extension| extension.name().to_owned())
}

#[test]
fn the_package_whose_short_name_is_the_provider_is_chosen() {
    let (_root, home) = fixture_home("fiber-call-same-name");
    install_package(&home, OPENROUTER, Some("openrouter"));
    install_package(&home, COMPETITOR, Some("openrouter"));
    let installed = [installed(OPENROUTER), installed(COMPETITOR)];
    assert_eq!(
        resolved(&installed, "openrouter", &home).as_deref(),
        Some(OPENROUTER)
    );
}

#[test]
fn selecting_a_declared_provider_needs_its_file_and_runs_no_lua() {
    let (_root, home) = fixture_home("fiber-call-lazy-provider");
    install_package(&home, "different-package", Some("p"));
    let dir = home
        .join("extensions")
        .join(config::dir_name("different-package"));
    std::fs::write(
        dir.join("providers/p.lua"),
        "error('must not run during lookup')",
    )
    .unwrap();
    let installed = [installed("different-package")];
    let clock: Arc<dyn contract::clock::Clock> =
        support::clock::Manual::with_sleep(support::clock::Sleep::Waits);
    let host = crate::HostScript::new(Vec::new(), Vec::new(), Vec::new());
    let selected = provider_extension(&installed, "p", &home, &clock, &host, true).unwrap();
    assert_eq!(selected.name(), "different-package");
    assert!(!selected.is_running());
    std::fs::remove_file(dir.join("providers/p.lua")).unwrap();
    assert!(provider_extension(&installed, "p", &home, &clock, &host, true).is_none());
}

#[test]
fn the_registering_package_is_chosen_when_no_short_name_matches() {
    let (_root, home) = fixture_home("fiber-call-registered");
    install_package(&home, "quiet", None);
    install_package(&home, "casefixture", Some("acme"));
    // The decoy sorts first: `!=` would pick it over the registrar.
    let installed = [installed("quiet"), installed("casefixture")];
    assert_eq!(
        resolved(&installed, "acme", &home).as_deref(),
        Some("casefixture")
    );
}

#[test]
fn a_package_that_registers_nothing_is_not_chosen() {
    let (_root, home) = fixture_home("fiber-call-quiet-decoy");
    install_package(&home, OPENROUTER, Some("openrouter"));
    install_package(&home, "quiet", None);
    let installed = [installed(OPENROUTER), installed("quiet")];
    assert_eq!(
        resolved(&installed, "openrouter", &home).as_deref(),
        Some(OPENROUTER)
    );
}

/// One fiber home holding both process packages the `run_call`
/// selection tests share: installing twice would race the shared
/// process, so every test passes the same directory.
static PROCESS_HOME: std::sync::OnceLock<crate::test_support::Home> = std::sync::OnceLock::new();

/// The peer script a sessionless provider runs: it records the hello,
/// registers `provider` with a `models` function answering `[]`, then
/// answers every request with the empty model list.
fn process_peer_plan(provider: &str, hello: &std::path::Path) -> Value {
    json!([
        {"read": {"as": "hello"}},
        {"write_file": {"path": hello, "value": {"$ref": "hello"}}},
        {"send": {"id": "c-reg", "command": "call", "args": {"call": "fiber.provider", "args": [provider, {"models": {"timeout": 60000, "run": true}}]}}},
        {"read_until": {"path": "payload.command_id", "equals": "c-reg"}},
        {"send": {"id": "ready", "command": "ready"}},
        {"read": {"expect": {"kind": "command_accepted", "payload": {"command_id": "ready"}}}},
        {"loop": [
            {"read": {"as": "incoming"}},
            {"if": {"path": "incoming.kind", "equals": "extension_request", "then": [
                {"send": {"id": "p1", "command": "reply", "args": {"request_id": {"$ref": "incoming.payload.request_id"}, "result": []}}}
            ]}}
        ]}
    ])
}

/// Installs `fiber.test/<short>` as a process package registering
/// `provider`, recording its hello at `hello`.
fn install_process_package(
    home: &std::path::Path,
    short: &str,
    provider: &str,
    hello: &std::path::Path,
) {
    let src = fakes::TempDir::new("fiber-call-process-src");
    let plan = process_peer_plan(provider, hello);
    let (program, args) = fakes::ProcessFixture::command("peer", Some(&plan));
    let manifest = json!({
        "name": format!("fiber.test/{short}"),
        "version": "v1.2.3",
        "fiber": "0.1.0",
        "api": 1,
        "providers": {provider: []},
        "process": {"program": program, "args": args, "exit_timeout_ms": 0},
    });
    std::fs::create_dir_all(src.path()).unwrap();
    std::fs::write(src.path().join("extension.json"), manifest.to_string()).unwrap();
    crate::plan(
        home,
        &crate::Request::Path(src.path().to_path_buf()),
        "0.1.0",
        &crate::Origin::github(),
        &*fakes::clock::FakeClock::new(),
    )
    .unwrap()
    .commit()
    .unwrap();
}

/// The shared home, installing both process packages once: provider
/// `proc` lives in `fiber.test/proc`, and provider `p` under the
/// different short name `fiber.test/other`.
fn process_home() -> &'static crate::test_support::Home {
    PROCESS_HOME.get_or_init(|| {
        let home = crate::test_support::Home::new();
        let root = home.home();
        install_process_package(&root, "proc", "proc", &root.join("proc-hello.json"));
        install_process_package(&root, "other", "p", &root.join("other-hello.json"));
        home
    })
}

/// A `models` case for `provider`, expecting the empty list the peer
/// answers.
fn process_models_case(provider: &str) -> super::super::format::CallCase {
    super::super::format::CallCase {
        name: Some(format!("process-{provider}")),
        steps: vec![super::super::format::CallStep {
            operation: super::CallOperation::Invoke {
                call: super::Call {
                    provider: provider.to_owned(),
                    function: "models".to_owned(),
                    arg: json!({}),
                },
                outcome: super::CallOutcome::Returns(json!([])),
            },
            clock: Vec::new(),
        }],
        credentials: serde_json::Map::new(),
        expect_credentials: serde_json::Map::new(),
        exact_credentials: false,
        attended: false,
        clock: Vec::new(),
        host: super::super::format::Host::default(),
    }
}

/// A process package whose short name is the provider runs through the
/// shared sessionless constructor, not as Lua: the models call passes,
/// and the hello carries reason `call` with no session id, the CLI
/// working directory, real data directories and empty state.
#[test]
fn a_process_package_matching_the_provider_short_name_runs_without_a_session() {
    let home = process_home().home();
    let verdict = run_call_in(
        process_models_case("proc"),
        "proc".to_owned(),
        fakes::clock::FakeClock::new(),
        home.clone(),
    );
    assert_eq!(verdict, Verdict::Pass);
    let hello: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join("proc-hello.json")).expect("the peer records its hello"),
    )
    .expect("the hello is JSON");
    assert_eq!(hello["payload"]["reason"], json!("call"));
    assert!(
        hello.get("session_id").is_none(),
        "the call line carries no session id: {hello}"
    );
    assert!(
        hello["payload"].get("session_id").is_none(),
        "the call hello omits the session id: {hello}"
    );
    let cwd = std::env::current_dir().expect("a working directory");
    assert_eq!(
        hello["payload"]["workspace"],
        json!(cwd.to_str().expect("a UTF-8 directory")),
        "the hello workspace is the CLI working directory"
    );
    let slug = config::dir_name("fiber.test/proc");
    assert_eq!(
        hello["payload"]["data_dirs"]["machine"],
        json!(
            config::extension_data_dir(&home, &slug)
                .to_str()
                .expect("a UTF-8 data dir")
        ),
        "the hello carries the real machine data dir"
    );
    // The project directory is keyed by the CLI working directory, not
    // the machine directory: identical paths would prove nothing is
    // keyed (`docs/extensions.md`, "Process extensions").
    let project = config::ProjectKey::for_project(&cwd.canonicalize().unwrap_or(cwd.clone()));
    let project_dir = config::project_data_dir(&home, &project, &slug);
    assert_eq!(
        hello["payload"]["data_dirs"]["project"],
        json!(project_dir.to_str().expect("a UTF-8 data dir")),
        "the hello carries the real project data dir"
    );
    assert_ne!(
        hello["payload"]["data_dirs"]["project"], hello["payload"]["data_dirs"]["machine"],
        "the project data dir is keyed by the CLI working directory"
    );
    assert_eq!(hello["payload"]["state"], json!({}));
}

/// A process package registers a provider under a different name than
/// its own short name: the manifest skips the `providers/<name>.lua`
/// existence check, so the provider still routes to the process host
/// rather than falling through to Lua.
#[test]
fn a_process_package_registers_a_provider_under_a_different_name() {
    let verdict = run_call_in(
        process_models_case("p"),
        "p".to_owned(),
        fakes::clock::FakeClock::new(),
        process_home().home(),
    );
    assert_eq!(verdict, Verdict::Pass);
}

/// Installs a dependency package holding one `trim` module.
fn install_dep(home: &std::path::Path, dep: &str) {
    let dir = home.join("extensions").join(config::dir_name(dep));
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = json!({"name": dep, "version": "0.1.0", "fiber": "0.0.0", "api": 1});
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    std::fs::write(
        dir.join("trim.lua"),
        "return { trim = function(s) return s end }",
    )
    .unwrap();
}

/// Points the package's provider file at a qualified require of `require`.
fn point_provider_at(home: &std::path::Path, package: &str, provider: &str, require: &str) {
    let dir = home.join("extensions").join(config::dir_name(package));
    std::fs::write(
        dir.join("providers").join(format!("{provider}.lua")),
        format!(
            "local dep = require({require:?})\n\
             fiber.provider({provider:?}, {{ cost = {{ timeout = 5000, \
             run = function() return dep.trim(0.5) end }} }})"
        ),
    )
    .unwrap();
}

fn selected(
    installed: &[crate::Installed],
    provider: &str,
    home: &std::path::Path,
) -> std::sync::Arc<crate::LuaExtension> {
    let clock: Arc<dyn contract::clock::Clock> =
        support::clock::Manual::with_sleep(support::clock::Sleep::Waits);
    let host = crate::HostScript::new(Vec::new(), Vec::new(), Vec::new());
    super::provider_extension(installed, provider, home, &clock, &host, true).unwrap()
}

#[test]
fn provider_call_uses_package_memory_cap() {
    let (_root, home) = fixture_home("fiber-call-memory");
    install_package(&home, "casepkg", Some("p"));
    let dir = home.join("extensions").join(config::dir_name("casepkg"));
    std::fs::write(dir.join("extension.json"), json!({"name":"casepkg", "version":"0.1.0", "fiber":"0.0.0", "api":1, "memory_mib":8, "providers":{"p":[]}}).to_string()).unwrap();
    std::fs::write(dir.join("providers/p.lua"), "fiber.provider('p', { models = { timeout = 5000, run = function() local x = string.rep('x', 1500000); return {} end } })").unwrap();
    let extension = selected(&[installed("casepkg")], "p", &home);
    let provider = crate::LuaProvider::new(extension, "p");
    assert!(
        provider
            .list_models(&crate::ModelsArg {
                key: None,
                token: None,
                headers: None,
                placeholders: Default::default()
            })
            .is_ok()
    );
}

#[test]
fn a_declared_dependency_loads_in_the_case_path() {
    let (_root, home) = fixture_home("fiber-call-dep-loads");
    install_package(&home, "casepkg", Some("p"));
    install_dep(&home, "dep");
    point_provider_at(&home, "casepkg", "p", "dep:trim");
    let installed = [installed_with_depends(
        "casepkg",
        [("dep".to_owned(), "1.0".to_owned())].into_iter().collect(),
    )];
    let extension = selected(&installed, "p", &home);
    assert_eq!(extension.provider_functions("p").unwrap(), ["cost"]);
}

#[test]
fn a_non_dependency_is_refused_in_the_case_path() {
    let (_root, home) = fixture_home("fiber-call-dep-refused");
    install_package(&home, "casepkg", Some("p"));
    install_dep(&home, "dep");
    point_provider_at(&home, "casepkg", "p", "other:trim");
    let installed = [installed_with_depends(
        "casepkg",
        [("dep".to_owned(), "1.0".to_owned())].into_iter().collect(),
    )];
    let extension = selected(&installed, "p", &home);
    let err = extension.provider_functions("p").unwrap_err();
    assert!(
        err.to_string()
            .contains("`dependency 'other' not installed`"),
        "{err}"
    );
}

#[test]
fn a_package_registering_a_different_provider_is_not_chosen() {
    let (_root, home) = fixture_home("fiber-call-other-provider-decoy");
    install_package(&home, OPENROUTER, Some("openrouter"));
    install_package(&home, "third", Some("something-else"));
    let installed = [installed(OPENROUTER), installed("third")];
    assert_eq!(
        resolved(&installed, "openrouter", &home).as_deref(),
        Some(OPENROUTER)
    );
}
