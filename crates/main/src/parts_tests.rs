use contract::clock::Clock;
use fakes::Deadline;
use serde_json::json;
use std::sync::{Arc, Mutex};

use super::{parts_in, start_catalog_refresh};
use crate::credential::Labels;
use crate::session_extensions::RepositoryScope;
use crate::test_support::install_extension;
use contract::ErrorCode;
use contract::commands::ModelArgs;

#[test]
fn a_failed_model_selection_includes_manifest_notices() {
    let temp = fakes::TempDir::new("fiber-session-failed-model-notice");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let model = json!({
        "name": "acme",
        "models": [{
            "id": "m",
            "protocol": "openai-responses",
            "base_url": "https://model.example/v1",
            "context_window": 1000
        }]
    });
    install_extension(
        &home,
        "extensions/acme-ext",
        json!({
            "name": "acme-ext",
            "version": "v1.0.0",
            "fiber": "0.1.0",
            "api": extensions::API,
            "providers": {"acme": ["https://manifest.example/v1"]}
        }),
        &[("acme", model)],
    );
    std::fs::write(
        home.join("config.json"),
        json!({"model":"acme/m"}).to_string(),
    )
    .unwrap();

    let failure = match parts_in(
        home,
        workspace,
        Vec::new(),
        None,
        Labels::default(),
        None,
        fakes::clock::FakeClock::new(),
        None,
        None,
        Arc::new(crate::switch::Reads::default()),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        RepositoryScope::default(),
    ) {
        Ok(_) => panic!("the unlisted model must fail session startup"),
        Err(failure) => failure,
    };

    assert_eq!(failure.code, ErrorCode::NoModel);
    assert!(
        failure
            .message
            .contains("manifest does not list for `acme`"),
        "failure omitted the manifest notice: {}",
        failure.message
    );
}

#[test]
fn protected_path_notice_distinguishes_empty_and_restored_reports() {
    let empty = contract::shapes::ProtectedPaths {
        restored: Vec::new(),
        failed: Vec::new(),
    };
    assert!(super::protected_paths_notice(Some(empty)).is_none());

    let restored = contract::shapes::ProtectedPaths {
        restored: vec![".fiber".to_owned()],
        failed: Vec::new(),
    };
    let notice = super::protected_paths_notice(Some(restored)).expect("restoration is announced");
    assert_eq!(notice.code, ErrorCode::ProtectedPathsRestored);
    assert_eq!(notice.message, "restored protected paths: .fiber");
}

#[test]
fn protected_path_notice_names_a_failed_restore() {
    let failure = || contract::shapes::ProtectedPathFailure {
        path: ".git/config".to_owned(),
        message: "Permission denied (os error 13)".to_owned(),
    };
    let failed_only = contract::shapes::ProtectedPaths {
        restored: Vec::new(),
        failed: vec![failure()],
    };
    let notice =
        super::protected_paths_notice(Some(failed_only)).expect("a failed restore is announced");
    assert_eq!(notice.code, ErrorCode::ProtectedPathsRestoreFailed);
    assert_eq!(
        notice.message,
        "could not restore protected paths: .git/config: Permission denied (os error 13)"
    );

    let mixed = contract::shapes::ProtectedPaths {
        restored: vec![".fiber".to_owned()],
        failed: vec![failure()],
    };
    let notice = super::protected_paths_notice(Some(mixed)).expect("a mixed report is announced");
    assert_eq!(notice.code, ErrorCode::ProtectedPathsRestoreFailed);
    assert_eq!(
        notice.message,
        "restored protected paths: .fiber; could not restore protected paths: .git/config: Permission denied (os error 13)"
    );
}

#[test]
fn protected_path_notice_names_each_moved_registration_and_how_to_put_it_back() {
    let admin = ".git/worktrees/new-wt (moved to quarantine ~/repo/.git/fiber-quarantine/1700000000123/worktrees/new-wt; the files in new-wt remain)";
    let pointer = "new-wt/.git (moved to quarantine ~/repo/new-wt/.git.fiber-quarantined-1700000000123; the files in new-wt remain)";
    let sentence = format!(
        "moved registrations to quarantine: {admin}, {pointer}; to put one back, rename each destination back to the path named before it (a relative path is relative to the repository root)"
    );
    let moved = || vec![admin.to_owned(), pointer.to_owned()];

    let mixed = contract::shapes::ProtectedPaths {
        restored: [vec![".fiber".to_owned()], moved()].concat(),
        failed: Vec::new(),
    };
    let notice = super::protected_paths_notice(Some(mixed)).expect("a move is announced");
    assert_eq!(notice.code, ErrorCode::ProtectedPathsRestored);
    assert_eq!(
        notice.message,
        format!("restored protected paths: .fiber; {sentence}")
    );

    let moved_only = contract::shapes::ProtectedPaths {
        restored: moved(),
        failed: Vec::new(),
    };
    let notice = super::protected_paths_notice(Some(moved_only)).expect("a move is announced");
    assert_eq!(notice.code, ErrorCode::ProtectedPathsRestored);
    assert_eq!(notice.message, sentence);

    let failed = contract::shapes::ProtectedPaths {
        restored: moved(),
        failed: vec![contract::shapes::ProtectedPathFailure {
            path: ".git/config".to_owned(),
            message: "denied".to_owned(),
        }],
    };
    let notice = super::protected_paths_notice(Some(failed)).expect("a failure is announced");
    assert_eq!(notice.code, ErrorCode::ProtectedPathsRestoreFailed);
    assert_eq!(
        notice.message,
        format!("{sentence}; could not restore protected paths: .git/config: denied")
    );
}

#[test]
fn session_composition_defers_protected_git_discovery() {
    let temp = fakes::TempDir::new("fiber-session-deferred-protection");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(workspace.join(".git")).unwrap();
    std::fs::write(workspace.join(".git/config"), b"malformed config\n").unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({"model":"openai/test"}).to_string(),
    )
    .unwrap();
    let models = json!([{"id":"test", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}]);
    let data = json!({"name":"openai", "models":models});
    install_extension(
        &home,
        "extensions/openai-ext",
        json!({"name":"openai-ext", "version":"v1.0.0", "fiber":"0.1.0", "api":extensions::API}),
        &[("openai", data)],
    );
    config::store_credential(
        &home,
        "openai",
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();

    let parts = parts_in(
        home.clone(),
        workspace,
        Vec::new(),
        None,
        Labels::default(),
        None,
        fakes::clock::FakeClock::new(),
        None,
        None,
        Arc::new(crate::switch::Reads::default()),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        RepositoryScope::default(),
    )
    .expect("session composition does not resolve protected identity");

    assert_eq!(parts.model.reference, "openai/test");
    assert_eq!(parts.prompt.time_zone, jiff::tz::TimeZone::system());
    assert!(
        !home.join("projects").exists(),
        "protected state waits for a confined call"
    );
}

#[test]
fn a_session_can_start_by_deprecated_id_and_gets_one_named_notice() {
    let temp = fakes::TempDir::new("fiber-session-deprecated-model");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let models = json!([
        {"id":"retired", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000},
        {"id":"other", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}
    ]);
    let mut data = json!({"name":"acme", "models":models});
    data["models_dev"] = json!({"source":"acme"});
    install_extension(
        &home,
        "extensions/acme-ext",
        json!({"name":"acme-ext", "version":"v1.0.0", "fiber":"0.1.0", "api":extensions::API}),
        &[("acme", data)],
    );
    config::store_credential(
        &home,
        "acme",
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({"model":"acme/retired"}).to_string(),
    )
    .unwrap();
    fakes::write_models_dev(
        &home,
        &fakes::models_dev_catalog::nested("acme", json!({"retired":{"status":"deprecated"}})),
    )
    .unwrap();

    let parts = parts_in(
        home,
        workspace,
        Vec::new(),
        None,
        Labels::default(),
        None,
        fakes::clock::FakeClock::new(),
        None,
        None,
        Arc::new(crate::switch::Reads::default()),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        RepositoryScope::default(),
    )
    .unwrap();

    assert_eq!(parts.model.reference, "acme/retired");
    let notices = parts
        .mcp
        .notices
        .iter()
        .filter(|notice| notice.code == ErrorCode::ModelDeprecated)
        .collect::<Vec<_>>();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].message.contains("acme/retired"));
}

#[test]
fn the_picker_catalogue_omits_deprecated_models() {
    let temp = fakes::TempDir::new("fiber-picker-deprecated-model");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let models = json!([
        {"id":"retired", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000},
        {"id":"active", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}
    ]);
    let mut data = json!({"name":"acme", "models":models});
    data["models_dev"] = json!({"source":"acme"});
    install_extension(
        &home,
        "extensions/acme-ext",
        json!({"name":"acme-ext", "version":"v1.0.0", "fiber":"0.1.0", "api":extensions::API}),
        &[("acme", data)],
    );
    config::store_credential(
        &home,
        "acme",
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();
    fakes::write_models_dev(
        &home,
        &fakes::models_dev_catalog::nested("acme", json!({"retired":{"status":"deprecated"}})),
    )
    .unwrap();
    let clock = fakes::clock::FakeClock::new();

    let catalogue = crate::model_list::read(
        &home,
        &workspace,
        tui::Refresh::Cached,
        clock.wall(),
        &|_| extensions::SessionExtensions::default(),
        &fakes::children::grouped_output,
        clock.as_ref(),
    )
    .unwrap();

    assert!(
        catalogue
            .models
            .iter()
            .all(|model| model.reference != "acme/retired"),
        "deprecated model reached the picker: {:?}",
        catalogue.models
    );
    assert!(
        catalogue
            .models
            .iter()
            .any(|model| model.reference == "acme/active")
    );
}

#[test]
fn the_first_switch_to_a_deprecated_id_gets_one_session_notice() {
    let temp = fakes::TempDir::new("fiber-switch-deprecated-model");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let models = json!([
        {"id":"retired", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000},
        {"id":"later", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000},
        {"id":"current", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}
    ]);
    let mut data = json!({"name":"acme", "models":models});
    data["models_dev"] = json!({"source":"acme"});
    install_extension(
        &home,
        "extensions/acme-ext",
        json!({"name":"acme-ext", "version":"v1.0.0", "fiber":"0.1.0", "api":extensions::API}),
        &[("acme", data)],
    );
    config::store_credential(
        &home,
        "acme",
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({"model":"acme/current"}).to_string(),
    )
    .unwrap();
    fakes::write_models_dev(
        &home,
        &fakes::models_dev_catalog::nested(
            "acme",
            json!({"retired":{"status":"deprecated"},"later":{"status":"deprecated"}}),
        ),
    )
    .unwrap();

    let parts = parts_in(
        home,
        workspace,
        Vec::new(),
        None,
        Labels::default(),
        None,
        fakes::clock::FakeClock::new(),
        None,
        None,
        Arc::new(crate::switch::Reads::default()),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        RepositoryScope::default(),
    )
    .unwrap();
    assert!(
        parts
            .mcp
            .notices
            .iter()
            .all(|notice| notice.code != ErrorCode::ModelDeprecated)
    );

    let switching = Arc::new(parts.switching);
    let door = crate::switch::Door {
        declare: Arc::new(|_, _| {}),
        hosted_stands: false,
        backend: None,
    };
    let first = crate::switch::prepare(
        &switching,
        &door,
        &ModelArgs {
            model: "acme/retired".into(),
            thinking: None,
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(first.model.reference, "acme/retired");
    let notice = first
        .notices
        .first()
        .expect("first deprecated switch is noticed");
    assert_eq!(notice.code, ErrorCode::ModelDeprecated);
    assert!(notice.message.contains("acme/retired"));

    let second = crate::switch::prepare(
        &switching,
        &door,
        &ModelArgs {
            model: "acme/later".into(),
            thinking: None,
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(second.model.reference, "acme/later");
    assert!(
        second
            .notices
            .iter()
            .all(|notice| notice.code != ErrorCode::ModelDeprecated),
        "one notice per session"
    );
}

#[test]
fn session_start_spawns_a_due_catalog_fetch() {
    let temp = fakes::TempDir::new("fiber-session-models-dev");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let (_, project) = cli::project_of(&home, &workspace).unwrap();
    let config = config::Config::load(config::Sources {
        home: home.clone(),
        workspace,
        project,
        overrides: Vec::new(),
    })
    .unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&calls);
    let bytes = fakes::models_dev_catalog::nested("acme", json!({"m": {"name": "live"}}));
    let expected = bytes.clone();
    let fetch: extensions::models_dev::Fetch = Arc::new(move |url, writer| {
        recorded.lock().unwrap().push(url.to_owned());
        std::io::Write::write_all(writer, &bytes).map_err(|error| error.to_string())
    });

    let handle = start_catalog_refresh(
        home.clone(),
        &config,
        fakes::clock::FakeClock::new().wall(),
        fetch,
    )
    .expect("a missing catalog is due at session start");
    fakes::within(
        "session-start catalog refresh",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || handle.join().expect("refresh thread exits"),
    );

    assert_eq!(*calls.lock().unwrap(), [extensions::models_dev::URL]);
    assert_eq!(config::read_models_dev(&home).unwrap(), Some(expected));
}

/// A provider whose base URLs carry a per-account placeholder still
/// starts a session once a models.dev catalog is cached: the catalog
/// merge re-admits each model against the manifest's templated URLs, so
/// it runs before the placeholders fill.
#[test]
fn session_start_composition_parity() {
    let temp = fakes::TempDir::new("fiber-session-placeholder-catalog");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let models = json!([
        {"id":"m", "protocol":"openai-responses", "base_url":"https://{workspace}/v1", "context_window":1000}
    ]);
    let mut data = json!({"name":"acme", "models":models});
    data["placeholders"] = json!({"workspace": {}});
    data["models_dev"] = json!({"source":"acme"});
    install_extension(
        &home,
        "extensions/acme-ext",
        json!({"name":"acme-ext", "version":"v1.0.0", "fiber":"0.1.0", "api":extensions::API}),
        &[("acme", data)],
    );
    std::fs::create_dir_all(home.join("config")).unwrap();
    std::fs::write(
        home.join("config/acme-ext.json"),
        json!({"workspace":"acme.example.com"}).to_string(),
    )
    .unwrap();
    config::store_credential(
        &home,
        "acme",
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({"model":"acme/m"}).to_string(),
    )
    .unwrap();
    fakes::write_models_dev(
        &home,
        &fakes::models_dev_catalog::nested("acme", json!({"m":{"name":"Acme M"}})),
    )
    .unwrap();

    let parts = parts_in(
        home,
        workspace,
        Vec::new(),
        None,
        Labels::default(),
        None,
        fakes::clock::FakeClock::new(),
        None,
        None,
        Arc::new(crate::switch::Reads::default()),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        RepositoryScope::default(),
    )
    .unwrap_or_else(|failure| panic!("the session starts: {}", failure.message));

    assert_eq!(parts.model.reference, "acme/m");
    assert!(parts.resolve.catalogue.contains("fiber:acme/m"));
}

/// A request with nothing in it: these tests need a call, not its content.
fn empty_request() -> contract::provider::ModelRequest {
    contract::provider::ModelRequest {
        system_prompt: String::new(),
        tools: Vec::new(),
        thinking: None,
        tool_choice: "auto".to_owned(),
        cache_lifetime: contract::events::CacheLifetime::OneHour,
        cache_key: "s_test".to_owned(),
        conversation: Vec::new().into(),
        previous_end: None,
        sent_tools: None,
        max_output_tokens: None,
        media: Default::default(),
    }
}

/// A session on `acme/m`, whose host refuses every connection, with a key
/// stored under `work` and `home`, started under `label`; its first model
/// call's failure message.
fn refused_call_message(label: &str) -> String {
    let temp = fakes::TempDir::new("fiber-session-refused-label");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let models = json!([{
        "id": "m",
        "protocol": "openai-responses",
        "base_url": format!("{}/v1", fakes::refused::url()),
        "context_window": 1000
    }]);
    install_extension(
        &home,
        "extensions/acme-ext",
        json!({"name":"acme-ext", "version":"v1.0.0", "fiber":"0.1.0", "api":extensions::API}),
        &[("acme", json!({"name":"acme", "models":models}))],
    );
    for account in ["work", "home"] {
        config::store_credential(&home, "acme", account, &config::Secret::new("test".into()))
            .unwrap();
    }
    std::fs::write(
        home.join("config.json"),
        json!({"model":"acme/m"}).to_string(),
    )
    .unwrap();
    let parts = parts_in(
        home,
        workspace,
        Vec::new(),
        None,
        Labels::new(Some(label), None),
        None,
        fakes::clock::FakeClock::new(),
        None,
        None,
        Arc::new(crate::switch::Reads::default()),
        log::diag::Process::Session,
        extensions::StateSeed::new(),
        RepositoryScope::default(),
    )
    .unwrap_or_else(|failure| panic!("the session starts: {}", failure.message));
    let request = empty_request();
    match parts.provider.call(&request).run(&mut |_| {}) {
        Err(contract::provider::CallError::Failed { failure, .. }) => {
            assert_eq!(failure.code, ErrorCode::ConnectionFailed);
            failure.message
        }
        other => panic!("the refused host must fail the call: {other:?}"),
    }
}

#[test]
fn an_unreachable_host_failure_names_the_account_the_session_runs_under() {
    // `docs/errors.md`, "A failed model call": host, cause and label in one message.
    let work = refused_call_message("work");
    assert!(work.contains("(label `work`)"), "{work}");
    assert!(!work.contains("`home`"), "{work}");
    assert!(work.contains("127.0.0.1"), "names the host: {work}");
    assert!(
        work.contains("Connection refused"),
        "names the cause: {work}"
    );
    assert!(work.ends_with("(label `work`)."), "{work}");
    let home = refused_call_message("home");
    assert!(home.contains("(label `home`)"), "{home}");
    assert!(!home.contains("`work`"), "{home}");
}

#[test]
fn only_a_failure_to_reach_the_host_gets_the_account_label() {
    let failure = |code, message: &str| contract::shapes::Failure {
        code,
        message: message.to_owned(),
        retry_after_ms: None,
        provider: None,
    };
    let other = failure(
        ErrorCode::Timeout,
        "acme could not be reached: 127.0.0.1: slow.",
    );
    assert_eq!(super::name_account(other.clone(), "work"), other);
    let other = failure(ErrorCode::ConnectionFailed, "the hub dropped.");
    assert_eq!(super::name_account(other.clone(), "work"), other);
}

/// A provider whose every answer differs from the trait's default.
struct Distinct {
    defers: bool,
    warms: bool,
}

struct FixedCost;

impl contract::provider::CostLookup for FixedCost {
    fn cost(&self, _generation_id: &contract::GenerationId) -> Option<f64> {
        Some(0.25)
    }
}

impl contract::provider::Provider for Distinct {
    fn call(
        &self,
        _request: &contract::provider::ModelRequest,
    ) -> Box<dyn contract::provider::ModelCall> {
        unreachable!("the forwarding test never calls the model")
    }

    fn wire_tools(
        &self,
        tools: &[contract::provider::ToolDefinition],
    ) -> Vec<serde_json::Map<String, serde_json::Value>> {
        tools
            .iter()
            .map(|tool| {
                let mut wire = serde_json::Map::new();
                wire.insert("name".to_owned(), json!(tool.name));
                wire
            })
            .collect()
    }

    fn cost_lookup(&self) -> Option<Arc<dyn contract::provider::CostLookup>> {
        Some(Arc::new(FixedCost))
    }

    fn defers(&self) -> bool {
        self.defers
    }

    fn warms(&self, _request: &contract::provider::ModelRequest) -> bool {
        self.warms
    }
}

#[test]
fn the_labelled_provider_forwards_what_the_inner_provider_answers() {
    use contract::provider::Provider;
    let labelled = |defers, warms| super::Labelled {
        inner: Arc::new(Distinct { defers, warms }),
        label: "work".to_owned(),
    };
    let request = empty_request();
    // Each flag in both states, so a constant answer fails one of them.
    let on = labelled(true, true);
    assert!(on.defers());
    assert!(on.warms(&request));
    let off = labelled(false, false);
    assert!(!off.defers());
    assert!(!off.warms(&request));
    let cost = on.cost_lookup().expect("the inner lookup is forwarded");
    assert_eq!(
        cost.cost(&contract::GenerationId("g".to_owned())),
        Some(0.25)
    );
    let tool = contract::provider::ToolDefinition {
        name: "read".to_owned(),
        description: String::new(),
        input_schema: json!({}),
        deferred: false,
        hosted: None,
    };
    let wire = on.wire_tools(&[tool]);
    assert_eq!(wire.len(), 1);
    assert_eq!(wire[0]["name"], json!("read"));
}

#[test]
fn a_model_the_catalog_names_is_not_noticed() {
    let temp = fakes::TempDir::new("fiber-named-by-catalog");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    install_extension(
        &home,
        "extensions/acme-ext",
        json!({"name":"acme-ext", "version":"v1.0.0", "fiber":"0.1.0", "api":extensions::API,
               "providers":{"acme":["http://127.0.0.1:1/v1"]}}),
        &[(
            "acme",
            json!({"name":"acme", "models":[], "models_dev":{"source":"acme"}}),
        )],
    );
    config::write_model_cache(
        &home,
        "acme",
        &json!([{"id":"nova", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1"}]),
    )
    .unwrap();
    config::store_credential(
        &home,
        "acme",
        "default",
        &config::Secret::new("test".into()),
    )
    .unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({"model":"acme/nova"}).to_string(),
    )
    .unwrap();
    let guessed = || {
        parts_in(
            home.clone(),
            workspace.clone(),
            Vec::new(),
            None,
            Labels::default(),
            None,
            fakes::clock::FakeClock::new(),
            None,
            None,
            Arc::new(crate::switch::Reads::default()),
            log::diag::Process::Session,
            extensions::StateSeed::new(),
            RepositoryScope::default(),
        )
        .unwrap()
        .mcp
        .notices
        .iter()
        .filter(|notice| notice.code == ErrorCode::ModelGuessed)
        .count()
    };
    let catalog = |rows| {
        fakes::write_models_dev(&home, &fakes::models_dev_catalog::nested("acme", rows)).unwrap();
    };

    catalog(json!({}));
    assert_eq!(guessed(), 1);
    catalog(json!({"nova":{"limit":{"context":4096,"output":256}}}));
    assert_eq!(guessed(), 0);
}
