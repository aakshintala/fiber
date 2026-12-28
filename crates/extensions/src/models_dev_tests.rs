use std::cell::Cell;

use contract::clock::Clock;
use serde_json::{Value, json};

fn empty_lookup(_: &str) -> Option<String> {
    None
}

fn templated_composition_fixture() -> (
    fakes::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    config::Config,
    crate::Providers,
) {
    use std::fs;

    let root = fakes::TempDir::new("fiber-model-composition");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(home.join("extensions/acme-ext/providers")).unwrap();
    fs::create_dir_all(home.join("config")).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let model = json!({
        "id": "m",
        "protocol": "openai-responses",
        "base_url": "https://{host}.example/v1",
        "context_window": 1000
    });
    let extension = home.join("extensions/acme-ext");
    fs::write(
        extension.join("extension.json"),
        json!({
            "name": "acme-ext",
            "version": "v1.0.0",
            "fiber": "0.1.0",
            "api": crate::API,
            "providers": {"acme": ["https://{host}.example/v1"]}
        })
        .to_string(),
    )
    .unwrap();
    fakes::write_record(&extension);
    fs::write(
        extension.join("providers/acme.json"),
        json!({
            "name": "acme",
            "credential": {"env": "FIBER_TEST_ACME_KEY"},
            "placeholders": {"host": {}},
            "models_dev": {"source": "acme", "pins": {}},
            "models": [model]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(home.join("config/acme-ext.json"), r#"{"host":"api"}"#).unwrap();
    fakes::write_models_dev(
        &home,
        &fakes::models_dev_catalog::nested(
            "acme",
            json!({"m": {"name": "Catalog model", "limit": {"context": 16000}}}),
        ),
    )
    .unwrap();
    let config = config::Config::load(config::Sources {
        home: home.clone(),
        workspace: workspace.clone(),
        project: config::ProjectKey::new("composition-test").unwrap(),
        overrides: vec!["model_lists.models_dev=true".to_owned()],
    })
    .unwrap();
    let (providers, notices) =
        crate::Providers::load_repository(&home, &config, &crate::RepositorySet::default())
            .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    (root, home, workspace, config, providers)
}

fn providers_with_catalog(models: Value, catalog: &[u8]) -> (fakes::TempDir, crate::Providers) {
    use std::fs;

    let home = fakes::TempDir::new("fiber-models-dev-match-count");
    let extension = home.path().join("extensions/fake");
    fs::create_dir_all(extension.join("providers")).unwrap();
    fs::write(
        extension.join("extension.json"),
        json!({
            "name": "fake",
            "version": "v1.0.0",
            "fiber": "0.1.0",
            "api": crate::API,
            "providers": {"fake": ["https://example.test"]}
        })
        .to_string(),
    )
    .unwrap();
    fakes::write_record(&extension);
    fs::write(
        extension.join("providers/fake.json"),
        json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_FAKE_KEY"},
            "models_dev": {"source": "vendor"},
            "models": models
        })
        .to_string(),
    )
    .unwrap();
    fakes::write_models_dev(home.path(), catalog).unwrap();
    let config = config::Config::load(config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("models-dev-match-count").unwrap(),
        overrides: vec!["model_lists.models_dev=true".to_owned()],
    })
    .unwrap();
    let (providers, notices) =
        crate::Providers::load_repository(home.path(), &config, &crate::RepositorySet::default())
            .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    (home, providers)
}

#[test]
fn composition_applies_catalog_before_filling_a_templated_provider() {
    let (_root, home, _workspace, config, providers) = templated_composition_fixture();
    let lookup = empty_lookup;
    let composed = super::compose(
        providers,
        super::ComposeInputs {
            home: &home,
            config: &config,
            max_age: Some(std::time::Duration::from_secs(60)),
            now: std::time::SystemTime::UNIX_EPOCH,
            lookup: &lookup,
            fill: super::PlaceholderFill::Grouped,
        },
        Vec::new(),
        |_, _| Vec::new(),
    )
    .unwrap();
    let data = composed.providers.get("acme").unwrap();
    let [model] = data.models.as_slice() else {
        panic!("the composed provider retains its model: {:?}", data.models);
    };
    assert_eq!(model.id, "m");
    assert_eq!(model.base_url, "https://api.example/v1");
    assert_eq!(model.name.as_deref(), Some("Catalog model"));
    assert_eq!(model.context_window, Some(16000));
    assert!(composed.unconfigured.is_empty());
}

#[test]
fn composition_keeps_a_refreshed_host_url_admitted_by_its_template() {
    let (_root, home, _workspace, config, providers) = templated_composition_fixture();
    let previous = providers.get("acme").unwrap().models.clone();
    let refreshed = serde_json::from_value(json!([{
        "id": "m",
        "protocol": "openai-responses",
        "base_url": "https://api.example/v1",
        "context_window": 1000
    }]))
    .unwrap();
    let lookup = empty_lookup;
    let composed = super::compose(
        providers,
        super::ComposeInputs {
            home: &home,
            config: &config,
            max_age: Some(std::time::Duration::from_secs(60)),
            now: std::time::SystemTime::UNIX_EPOCH,
            lookup: &lookup,
            fill: super::PlaceholderFill::Grouped,
        },
        [super::RefreshedModels {
            provider: "acme".to_owned(),
            models: refreshed,
            previous,
        }],
        |_, _| Vec::new(),
    )
    .unwrap();
    let data = composed.providers.get("acme").unwrap();
    let [model] = data.models.as_slice() else {
        panic!(
            "the refreshed model remains in the composed list: {:?}",
            data.models
        );
    };
    assert_eq!(model.id, "m");
    assert_eq!(model.base_url, "https://api.example/v1");
}

#[test]
fn composition_preserves_a_refreshed_url_only_when_its_id_and_url_match() {
    let (_root, _home, _workspace, config, providers) = templated_composition_fixture();
    let previous = providers.get("acme").unwrap().models.clone();
    let mut refreshed: Vec<config::ModelData> = serde_json::from_value(json!([
        {
            "id": "different",
            "protocol": "openai-responses",
            "base_url": "https://api.example/v1",
            "context_window": 1000
        },
        {
            "id": "m",
            "protocol": "openai-responses",
            "base_url": "https://other.example/v1",
            "context_window": 1000
        }
    ]))
    .unwrap();
    let lookup = empty_lookup;

    super::preserve_template_urls(
        &providers,
        "acme",
        &previous,
        &mut refreshed,
        &config,
        &lookup,
    )
    .unwrap();

    let urls = refreshed
        .iter()
        .map(|model| model.base_url.as_str())
        .collect::<Vec<_>>();
    assert_eq!(urls, ["https://api.example/v1", "https://other.example/v1"]);
}

#[test]
fn composition_reports_placeholder_settings_failure() {
    use std::fs;

    let (_root, home, workspace, _config, providers) = templated_composition_fixture();
    fs::write(home.join("config/acme-ext.json"), "not JSON").unwrap();
    let config = config::Config::load(config::Sources {
        home: home.clone(),
        workspace,
        project: config::ProjectKey::new("composition-test").unwrap(),
        overrides: vec!["model_lists.models_dev=true".to_owned()],
    })
    .unwrap();
    let lookup = empty_lookup;
    let result = super::compose(
        providers,
        super::ComposeInputs {
            home: &home,
            config: &config,
            max_age: Some(std::time::Duration::from_secs(60)),
            now: std::time::SystemTime::UNIX_EPOCH,
            lookup: &lookup,
            fill: super::PlaceholderFill::Grouped,
        },
        Vec::new(),
        |_, _| Vec::new(),
    );
    assert!(result.is_err(), "composition must fail closed");
}

#[test]
fn zero_catalog_matches_report_the_provider_count_and_warning_line() {
    let models = json!([
        {"id":"one", "protocol":"openai-responses", "base_url":"https://example.test", "context_window":1000},
        {"id":"two", "protocol":"openai-responses", "base_url":"https://example.test", "context_window":1000}
    ]);
    let (home, providers) = providers_with_catalog(
        models,
        br#"{"vendor":{"id":"vendor","models":{"other":{"name":"Other"}}}}"#,
    );

    let counts = super::match_counts(home.path(), &providers);
    let [count] = counts.as_slice() else {
        panic!("one provider match count is returned");
    };
    assert_eq!(count.provider, "fake");
    assert_eq!(count.matched, 0);
    assert_eq!(count.total, 2);
    assert!(count.listed);
    assert_eq!(
        count.warning_line().as_deref(),
        Some("models.dev: 0 of 2 fake models matched")
    );
}

#[test]
fn listed_zero_total_match_count_has_no_warning_line() {
    let count = super::MatchCount {
        provider: "fake".to_owned(),
        matched: 0,
        total: 0,
        listed: true,
    };

    assert_eq!(count.warning_line(), None);
}

#[test]
fn match_counts_are_empty_without_a_catalog() {
    let home = fakes::TempDir::new("fiber-models-dev-no-match-count");
    assert!(super::match_counts(home.path(), &crate::Providers::default()).is_empty());
}

#[test]
fn match_warning_is_absent_for_matched_unlisted_and_empty_model_sets() {
    let model = json!({
        "id":"one", "protocol":"openai-responses",
        "base_url":"https://example.test", "context_window":1000
    });
    for (models, catalog, matched, listed, total) in [
        (
            json!([model.clone()]),
            br#"{"vendor":{"models":{"one":{"name":"One"}}}}"#.as_slice(),
            1,
            true,
            1,
        ),
        (
            json!([model]),
            br#"{"other":{"models":{"one":{"name":"One"}}}}"#.as_slice(),
            0,
            false,
            1,
        ),
        (
            json!([]),
            br#"{"vendor":{"models":{}}}"#.as_slice(),
            0,
            false,
            0,
        ),
    ] {
        let (home, providers) = providers_with_catalog(models, catalog);
        let counts = super::match_counts(home.path(), &providers);
        let [count] = counts.as_slice() else {
            panic!("one catalog-backed provider count is returned: {counts:?}");
        };
        assert_eq!(
            (count.matched, count.listed, count.total),
            (matched, listed, total)
        );
        assert_eq!(count.warning_line(), None);
    }
}

#[test]
fn shared_projection_reads_catalog_once_for_multiple_requests() {
    use std::io::{Cursor, Read};

    struct Counted<'a> {
        input: Cursor<&'static [u8]>,
        reads: &'a Cell<usize>,
    }
    impl Read for Counted<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let count = self.input.read(buffer)?;
            self.reads.set(self.reads.get() + count);
            Ok(count)
        }
    }

    let models = |id: &str| -> Vec<config::ModelData> {
        serde_json::from_value(json!([{
            "id": id,
            "protocol": "openai-responses",
            "base_url": "https://example.test"
        }]))
        .unwrap()
    };
    let request = |id: &str| super::ProjectionRequest {
        models: models(id),
        meta: CatalogMeta {
            source: Some("vendor".into()),
            ..Default::default()
        },
    };
    let requests = [request("first"), request("second")];
    let input =
        br#"{"vendor":{"id":"vendor","models":{"first":{"name":"A"},"second":{"name":"B"}}},"ignored":{"models":{"first":{"bad":true}}}}"#;
    let reads = Cell::new(0);
    let prepared = super::PreparedProjection::prepare(
        Counted {
            input: Cursor::new(input),
            reads: &reads,
        },
        &requests,
    )
    .unwrap();
    // `docs/testing.md`, "Work counts"
    assert_eq!(reads.get(), input.len());
    assert_eq!(
        prepared.rows(0),
        Some(&json!({"vendor":{"first":{"name":"A"}}}))
    );
    assert_eq!(
        prepared.rows(1),
        Some(&json!({"vendor":{"second":{"name":"B"}}}))
    );
}

#[test]
fn shared_projection_rows_match_admission_and_application() {
    let models: Vec<config::ModelData> = serde_json::from_value(json!([{
        "id": "m",
        "protocol": "openai-responses",
        "base_url": "https://example.test"
    }]))
    .unwrap();
    let generated: Vec<config::ModelData> = serde_json::from_value(json!([{
        "id": "m",
        "protocol": "openai-responses",
        "base_url": "https://example.test",
        "name": "Package model",
        "context_window": 4096
    }]))
    .unwrap();
    let metadata = super::ProviderMetadata {
        generated: generated.clone(),
        meta: Some(CatalogMeta {
            source: Some("vendor".to_owned()),
            ..Default::default()
        }),
    };
    let request = super::ProjectionRequest {
        models: models.clone(),
        meta: metadata.meta.clone().unwrap(),
    };
    let prepared = super::PreparedProjection::prepare(
        br#"{"vendor":{"models":{"m":{"name":"Catalog model","limit":{"context":8192,"output":512},"modalities":{"input":["text","image"],"output":["text"]},"cost":{"input":0.1,"output":0.2},"tool_call":true}}}}"#.as_slice(),
        &[request],
    )
    .unwrap();
    let rows = prepared.rows(0).unwrap();
    let admitted = super::merge_admission_prepared(models, Some(&metadata), Some(rows));
    let applied = super::enrich(
        admitted.clone(),
        &metadata.generated,
        metadata.meta.as_ref().unwrap(),
        rows,
    );

    assert_eq!(applied, admitted);
    assert_eq!(admitted[0].name.as_deref(), Some("Catalog model"));
    assert_eq!(admitted[0].context_window, Some(8192));
    assert_eq!(admitted[0].max_output_tokens, Some(512));
    assert_eq!(admitted[0].input, ["text", "image"]);
    assert_eq!(admitted[0].cost.as_ref().unwrap().input, 0.1);
}

// Each field the provider declared survives; the cautious value fills only
// the fields it left missing, and 0 reads as missing for the two limits.
#[test]
fn cautious_model_fills_only_the_fields_the_provider_left_missing() {
    let model = |extra: Value| -> config::ModelData {
        let mut row = json!({
            "id": "m", "protocol": "openai-responses", "base_url": "https://example.test"
        });
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(row).unwrap()
    };

    let window_only = super::cautious_model(model(json!({"context_window": 32000})));
    assert_eq!(window_only.context_window, Some(32_000));
    assert_eq!(window_only.max_output_tokens, Some(8_192));
    assert_eq!(window_only.input, ["text"]);

    let output_only = super::cautious_model(model(json!({"max_output_tokens": 4000})));
    assert_eq!(output_only.context_window, Some(128_000));
    assert_eq!(output_only.max_output_tokens, Some(4_000));

    let input_only = super::cautious_model(model(json!({"input": ["text", "image"]})));
    assert_eq!(input_only.input, ["text", "image"]);
    assert_eq!(input_only.context_window, Some(128_000));

    let zeroed = super::cautious_model(model(
        json!({"context_window": 0, "max_output_tokens": 0, "input": []}),
    ));
    assert_eq!(zeroed.context_window, Some(128_000));
    assert_eq!(zeroed.max_output_tokens, Some(8_192));
    assert_eq!(zeroed.input, ["text"]);
    assert!(zeroed.is_new);

    let guessed = |input, context_window, max_output_tokens, cost| config::Guessed {
        input,
        context_window,
        max_output_tokens,
        cost,
    };
    assert_eq!(window_only.guessed, guessed(true, false, true, true));
    assert_eq!(output_only.guessed, guessed(true, true, false, true));
    assert_eq!(input_only.guessed, guessed(false, true, true, true));
    assert_eq!(zeroed.guessed, guessed(true, true, true, true));
    let priced = super::cautious_model(model(json!({"cost": {"input": 1.0, "output": 2.0}})));
    assert_eq!(priced.guessed, guessed(true, true, true, false));
    // A second pass sees the filled values and keeps the record.
    assert_eq!(
        super::cautious_model(zeroed.clone()).guessed,
        zeroed.guessed
    );
}

// models.dev serves each source's rows under `models`, beside the source's
// own `id`, `name` and `env` (`docs/model-routing.md`, "Model discovery").
// A discovered model with no generated row keeps the thinking levels its
// provider gave it once the catalog knows it, and goes cautious otherwise.
#[test]
fn discovered_model_in_nested_catalog_keeps_its_thinking_levels() {
    let discovered: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "known", "protocol": "openai-responses", "base_url": "https://example.test",
         "thinking_levels": ["low", "high"], "thinking_default": "high"},
        {"id": "name", "protocol": "openai-responses", "base_url": "https://example.test",
         "thinking_levels": ["low", "high"], "thinking_default": "high",
         "context_window": 32000, "max_output_tokens": 4000,
         "input": ["text", "image"], "cost": {"input": 0.1, "output": 0.2}},
        {"id": "absent", "protocol": "openai-responses", "base_url": "https://example.test"},
        {"id": "empty", "protocol": "openai-responses", "base_url": "https://example.test",
         "thinking_levels": []}
    ]))
    .unwrap();
    let metadata = super::ProviderMetadata {
        generated: Vec::new(),
        meta: Some(CatalogMeta {
            source: Some("vendor".to_owned()),
            ..Default::default()
        }),
    };
    let request = super::ProjectionRequest {
        models: discovered.clone(),
        meta: metadata.meta.clone().unwrap(),
    };
    // `name` is a key of the source object, not a model row, so those models
    // are unknown to the catalog.
    let prepared = super::PreparedProjection::prepare(
        br#"{"vendor":{"id":"vendor","name":"Vendor","env":["VENDOR_KEY"],"models":{"known":{"name":"Known model","limit":{"context":200000,"output":64000},"modalities":{"input":["text","image"],"output":["text"]},"tool_call":true}}}}"#.as_slice(),
        &[request],
    )
    .unwrap();

    let admitted = super::merge_admission_prepared(discovered, Some(&metadata), prepared.rows(0));

    let [known, unknown, absent, empty] = admitted.as_slice() else {
        panic!("all models stay listed: {admitted:?}");
    };
    assert_eq!(known.id, "known");
    assert!(!known.is_new);
    assert_eq!(
        known.thinking_levels,
        [contract::ThinkingLevel::Low, contract::ThinkingLevel::High]
    );
    assert_eq!(known.thinking_default, Some(contract::ThinkingLevel::High));
    assert_eq!(known.name.as_deref(), Some("Known model"));
    assert_eq!(known.context_window, Some(200_000));
    assert_eq!(known.input, ["text", "image"]);

    assert_eq!(unknown.id, "name");
    assert!(unknown.is_new);
    assert_eq!(
        unknown.thinking_levels,
        [contract::ThinkingLevel::Low, contract::ThinkingLevel::High]
    );
    assert_eq!(
        unknown.thinking_default,
        Some(contract::ThinkingLevel::High)
    );
    assert_eq!(unknown.context_window, Some(32_000));
    assert_eq!(unknown.max_output_tokens, Some(4_000));
    assert_eq!(unknown.input, ["text", "image"]);
    assert_eq!(
        unknown.cost,
        Some(contract::provider::Cost {
            input: 0.1,
            output: 0.2,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new(),
        })
    );

    assert_eq!(absent.id, "absent");
    assert!(absent.is_new);
    assert!(absent.thinking_levels.is_empty());
    assert!(absent.thinking_default.is_none());
    assert_eq!(absent.context_window, Some(128_000));
    assert_eq!(absent.max_output_tokens, Some(8_192));
    assert_eq!(absent.input, ["text"]);
    assert!(absent.cost.is_none());

    assert_eq!(empty.id, "empty");
    assert!(empty.is_new);
    assert!(empty.thinking_levels.is_empty());
    assert!(empty.thinking_default.is_none());
}

#[test]
fn discovered_bare_models_keep_generated_compat_without_replacing_their_own() {
    let discovered: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "haiku-bare", "protocol": "anthropic-messages",
         "base_url": "https://example.test", "compat": {}},
        {"id": "haiku-explicit", "protocol": "anthropic-messages",
         "base_url": "https://example.test", "compat": {"thinking_budget": false}}
    ]))
    .unwrap();
    let generated: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "haiku-bare", "protocol": "anthropic-messages",
         "base_url": "https://example.test", "compat": {"thinking_budget": true}},
        {"id": "haiku-explicit", "protocol": "anthropic-messages",
         "base_url": "https://example.test", "compat": {"thinking_budget": true}}
    ]))
    .unwrap();

    let enriched = super::enrich(
        discovered,
        &generated,
        &CatalogMeta::default(),
        &Value::Null,
    );
    let [bare, explicit] = enriched.as_slice() else {
        panic!("both discovered models stay listed: {enriched:?}");
    };
    assert_eq!(
        bare.compat,
        json!({"thinking_budget": true})
            .as_object()
            .unwrap()
            .clone()
    );
    assert_eq!(
        explicit.compat,
        json!({"thinking_budget": false})
            .as_object()
            .unwrap()
            .clone()
    );
}

#[test]
fn shipped_databricks_metadata_finds_every_vendor_in_the_databricks_source() {
    let file: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/databricks/providers/databricks.json"
    ))
    .unwrap();
    let meta = super::meta_of(&file).unwrap();
    let discovered: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "databricks-gpt-5", "protocol": "openai-responses",
         "base_url": "https://example.test", "thinking_levels": ["low", "high"]},
        {"id": "databricks-gemini-3-flash", "protocol": "openai-completions",
         "base_url": "https://example.test", "thinking_levels": ["low", "high"]},
        {"id": "databricks-claude-sonnet-5", "protocol": "anthropic-messages",
         "base_url": "https://example.test", "thinking_levels": ["low", "high"]}
    ]))
    .unwrap();
    let metadata = super::ProviderMetadata {
        generated: Vec::new(),
        meta: Some(meta.clone()),
    };
    let request = super::ProjectionRequest {
        models: discovered.clone(),
        meta,
    };
    // models.dev's own `databricks` source, keyed by the served ids; the
    // `anthropic` source also lists the Claude model under its bare name.
    let prepared = super::PreparedProjection::prepare(
        br#"{"anthropic":{"models":{"claude-sonnet-5":{"name":"Anthropic row"}}},
             "databricks":{"id":"databricks","models":{
               "databricks-gpt-5":{"name":"GPT-5 on Databricks"},
               "databricks-gemini-3-flash":{"name":"Gemini 3 Flash on Databricks"},
               "databricks-claude-sonnet-5":{"name":"Claude Sonnet 5 on Databricks"}}}}"#
            .as_slice(),
        &[request],
    )
    .unwrap();

    let admitted = super::merge_admission_prepared(discovered, Some(&metadata), prepared.rows(0));

    let names: Vec<_> = admitted.iter().map(|model| model.name.as_deref()).collect();
    assert_eq!(
        names,
        [
            Some("GPT-5 on Databricks"),
            Some("Gemini 3 Flash on Databricks"),
            Some("Claude Sonnet 5 on Databricks"),
        ]
    );
    for model in &admitted {
        assert!(!model.is_new, "{} found no catalog row", model.id);
        assert_eq!(
            model.thinking_levels,
            [contract::ThinkingLevel::Low, contract::ThinkingLevel::High],
            "{} lost its levels",
            model.id
        );
    }
}

#[test]
fn shared_projection_skips_catalog_metadata_parse_without_a_catalog() {
    let generated: Vec<config::ModelData> = serde_json::from_value(json!([{
        "id": "generated",
        "protocol": "openai-responses",
        "base_url": "https://example.test",
        "name": "Package model",
        "context_window": 4096,
    }]))
    .unwrap();
    let parse_calls = Cell::new(0);
    let metadata = super::provider_metadata_for_admission(generated.clone(), false, || {
        parse_calls.set(parse_calls.get() + 1);
        None
    })
    .unwrap();
    // `docs/testing.md`, "Work counts"
    assert_eq!(parse_calls.get(), 0);
    assert!(metadata.meta.is_none());
    assert_eq!(metadata.generated, generated);

    let admitted = super::merge_admission_prepared(generated, Some(&metadata), None);
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].name.as_deref(), Some("Package model"));
    assert_eq!(admitted[0].context_window, Some(4096));

    let parsed_meta = CatalogMeta {
        source: Some("vendor".to_owned()),
        ..Default::default()
    };
    let parsed = super::provider_metadata_for_admission(metadata.generated.clone(), true, || {
        parse_calls.set(parse_calls.get() + 1);
        Some(super::ProviderMetadata {
            generated: metadata.generated.clone(),
            meta: Some(parsed_meta.clone()),
        })
    })
    .unwrap();
    // `docs/testing.md`, "Work counts"
    assert_eq!(parse_calls.get(), 1);
    assert_eq!(parsed.meta.unwrap().source.as_deref(), Some("vendor"));
}

#[test]
fn shared_projection_preserves_duplicate_keys_and_ignores_bad_siblings() {
    let model: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id":"x", "protocol":"openai-responses", "base_url":"https://example.test"}
    ]))
    .unwrap();
    let requests = [super::ProjectionRequest {
        models: model,
        meta: CatalogMeta {
            source: Some("vendor".into()),
            ..Default::default()
        },
    }];
    let result = super::PreparedProjection::prepare(
        br#"{"vendor":{"models":{"x":{"name":"old"}}},"vendor":{"models":{"x":{"name":"last"},"bad":false}},"ignored":["x"]}"#.as_slice(),
        &requests,
    ).unwrap();
    assert_eq!(
        result.rows(0),
        Some(&json!({"vendor":{"x":{"name":"last"}}}))
    );
}

#[test]
fn shared_projection_handles_empty_requests_and_invalid_catalog() {
    let no_requests =
        super::PreparedProjection::prepare(br#"{"vendor":{"x":1}}"#.as_slice(), &[]).unwrap();
    assert_eq!(no_requests.rows(0), None);
    assert!(super::PreparedProjection::prepare(b"[]".as_slice(), &[]).is_err());
}

#[test]
fn provider_load_and_apply_open_the_catalog_once() {
    let home = fakes::TempDir::new("fiber-models-dev-open-count");
    fakes::write_models_dev(home.path(), b"{}").unwrap();
    let config = config::Config::load(config::Sources {
        home: home.path().to_path_buf(),
        workspace: home.path().to_path_buf(),
        project: config::ProjectKey::new("models-dev-open-count").unwrap(),
        overrides: vec!["model_lists.models_dev=true".to_owned()],
    })
    .unwrap();
    super::CATALOG_OPENS.with(|opens| opens.set(0));

    let (mut providers, notices) =
        crate::Providers::load_repository(home.path(), &config, &crate::RepositorySet::default())
            .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    // `docs/testing.md`, "Work counts"
    super::CATALOG_OPENS.with(|opens| assert_eq!(opens.get(), 1));

    let applied = super::apply(
        home.path(),
        true,
        None,
        fakes::clock::FakeClock::new().wall(),
        &mut providers,
    );
    assert!(applied.notices.is_empty(), "{:?}", applied.notices);
    assert!(super::match_counts(home.path(), &providers).is_empty());
    // `docs/testing.md`, "Work counts"
    super::CATALOG_OPENS.with(|opens| assert_eq!(opens.get(), 1));
}

use super::{CatalogMeta, retained_rows, url_from_env, valid_catalog};

#[test]
fn models_dev_url_override_defaults_to_the_public_catalog() {
    assert_eq!(
        url_from_env(
            |name| {
                assert_eq!(name, super::URL_ENV);
                None
            },
            super::URL
        ),
        "https://models.dev/api.json"
    );
}

#[test]
fn models_dev_url_override_uses_the_configured_catalog() {
    assert_eq!(
        url_from_env(
            |name| {
                assert_eq!(name, super::URL_ENV);
                Some("http://127.0.0.1:1234/api.json".to_owned())
            },
            super::URL,
        ),
        "http://127.0.0.1:1234/api.json"
    );
}

// This pins parity with the whole-document serde_json parse: `docs/model-routing.md`,
// "Model discovery" promises the last value wins for repeated catalog keys.
#[test]
fn streaming_projection_keeps_duplicate_keys_last_wins_and_mistyped_siblings() {
    let models: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "x", "protocol": "openai-responses", "base_url": "https://example.test"}
    ]))
    .unwrap();
    let meta = CatalogMeta {
        source: Some("provider".into()),
        ..Default::default()
    };
    let input = br#"{"provider":{"models":{"x":{"status":"active"}}},"provider":{"models":{"x":{"status":"stale"}},"models":{"x":{"name":5,"status":"deprecated"}}},"other":{"large":"ignored"}}"#;
    let result = retained_rows(&input[..], &models, &meta).unwrap();
    assert_eq!(
        result,
        json!({"provider":{"x":{"name":5,"status":"deprecated"}}})
    );
}

#[test]
fn streaming_catalog_parsers_reject_trailing_bytes() {
    let models: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "x", "protocol": "openai-responses", "base_url": "https://example.test"}
    ]))
    .unwrap();
    let meta = CatalogMeta {
        source: Some("provider".into()),
        ..Default::default()
    };
    assert!(retained_rows(&b"{} trailing"[..], &models, &meta).is_err());
    assert!(!valid_catalog(&b"{} trailing"[..]));
    assert!(!valid_catalog(&b"[]"[..]));
    assert!(valid_catalog(&b"{}"[..]));
}

#[test]
fn streaming_visitors_report_expected_object_shapes_and_ignore_non_map_providers() {
    let models: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "x", "protocol": "openai-responses", "base_url": "https://example.test"}
    ]))
    .unwrap();
    let meta = CatalogMeta {
        source: Some("provider".into()),
        ..Default::default()
    };
    for value in [
        "[]",
        "true",
        "1",
        "18446744073709551615",
        "1.5",
        "\"text\"",
        "null",
    ] {
        for input in [
            format!("{{\"provider\":{value}}}"),
            format!("{{\"provider\":{{\"models\":{value}}}}}"),
        ] {
            assert_eq!(
                retained_rows(input.as_bytes(), &models, &meta).unwrap(),
                json!({"provider":{}}),
                "{input}"
            );
        }
    }
}

#[test]
fn provider_visitor_retains_negative_integer_as_an_empty_object() {
    let models: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "x", "protocol": "openai-responses", "base_url": "https://example.test"}
    ]))
    .unwrap();
    let meta = CatalogMeta {
        source: Some("provider".into()),
        ..Default::default()
    };
    let retained = retained_rows(br#"{"provider":-1}"#.as_slice(), &models, &meta).unwrap();
    assert_eq!(retained, json!({"provider": {}}));
}

#[test]
fn retained_rows_keeps_only_resolved_catalog_entries() {
    let catalog = json!({
        "provider": {
            "id": "provider",
            "name": "Provider",
            "env": ["PROVIDER_API_KEY"],
            "served": {"status": "source-level key, not a model"},
            "models": {
                "served": {"status": "active"},
                "fallback": {"status": "deprecated"},
                "irrelevant": {"status": "active"}
            }
        },
        "other": {
            "models": {
                "unserved": {"status": "active"}
            }
        }
    });
    let models: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "served", "protocol": "openai-responses", "base_url": "https://example.test"},
        {"id": "fallback", "protocol": "openai-responses", "base_url": "https://example.test"}
    ]))
    .unwrap();
    let meta = CatalogMeta {
        source: Some("provider".into()),
        pins: Default::default(),
        context_window: None,
        strip_prefix: None,
        split_source: false,
        source_aliases: Default::default(),
    };

    let bytes = serde_json::to_vec(&catalog).unwrap();
    assert_eq!(
        retained_rows(&bytes[..], &models, &meta).unwrap(),
        json!({
            "provider": {
                "served": {"status": "active"},
                "fallback": {"status": "deprecated"}
            }
        })
    );
}

#[test]
fn large_catalogue_read_count_is_buffered() {
    use std::io::Read;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountReads<R> {
        inner: R,
        reads: Arc<AtomicUsize>,
    }
    impl<R: Read> Read for CountReads<R> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.inner.read(buffer)
        }
    }

    let root = fakes::TempDir::new("fiber-models-dev-read-count");
    let home = root.path().join("home");
    let padding = "x".repeat(4 * 1024 * 1024);
    let catalog = format!(
        r#"{{"fake":{{"models":{{"m":{{"modalities":{{"output":["text"]}}}}}}}},"other":{{"padding":"{padding}"}}}}"#
    );
    fakes::write_models_dev(&home, catalog.as_bytes()).unwrap();
    let path = config::models_dev_cache_file(&home).unwrap();
    let file = std::fs::File::open(path).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let reader = CountReads {
        inner: file,
        reads: Arc::clone(&reads),
    };
    let models: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "m", "protocol": "openai-responses", "base_url": "https://example.test"}
    ]))
    .unwrap();
    let meta = CatalogMeta {
        source: Some("fake".into()),
        ..Default::default()
    };

    let projected = super::load_catalog_reader(reader, &models, &meta).unwrap();
    let count = reads.load(Ordering::Relaxed);
    let bound = catalog.len() / 8_192 + 2;
    assert_eq!(projected["fake"]["m"]["modalities"]["output"][0], "text");
    assert!(count <= bound, "read calls {count} exceeded bound {bound}");
}

#[test]
fn large_cached_catalogue_admission_finishes_before_start_deadline() {
    use std::sync::mpsc;
    use std::time::Duration;

    let root = fakes::TempDir::new("fiber-models-dev-large-admission");
    let home = root.path().join("home");
    let extension_dir = root.path().join("extension");
    std::fs::create_dir_all(extension_dir.join("providers")).unwrap();
    std::fs::write(
        extension_dir.join("providers/fake.json"),
        r#"{"models_dev":{"source":"fake"},"models":[]}"#,
    )
    .unwrap();

    let padding = "x".repeat(4 * 1024 * 1024);
    let catalog = format!(
        r#"{{"fake":{{"models":{{"m":{{"modalities":{{"output":["text"]}},"tool_call":true}}}}}},"other":{{"padding":"{padding}"}}}}"#
    );
    fakes::write_models_dev(&home, catalog.as_bytes()).unwrap();
    let model = serde_json::from_value(json!({
        "id": "m", "protocol": "openai-responses", "base_url": "https://example.test"
    }))
    .unwrap();

    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let admitted = super::merge_admission(&home, &extension_dir, "fake", vec![model], true);
        let _sent = done.send(admitted);
    });
    let admitted = fakes::Deadline::after(Duration::from_secs(30))
        .recv(&result)
        .expect("provider admission to finish within START_DEADLINE");
    assert_eq!(
        admitted.len(),
        1,
        "the cached catalogue model remains admitted"
    );
    assert_eq!(admitted[0].id, "m");
}

// models.dev spells a cost's tiers its own way; the run-time merge converts
// them as `cargo xtask models-dev` does (`docs/model-routing.md`, "Cost").
fn merged_cost(existing: Option<Value>, cost: Value) -> Option<config::Cost> {
    let mut model = json!({
        "id": "m", "protocol": "openai-responses", "base_url": "https://example.test"
    });
    if let Some(existing) = existing {
        model["cost"] = existing;
    }
    let meta = CatalogMeta {
        source: Some("vendor".to_owned()),
        ..Default::default()
    };
    let catalog = json!({"vendor": {"m": {"cost": cost}}});
    let merged = super::merge(
        vec![serde_json::from_value(model).unwrap()],
        &meta,
        &catalog,
    );
    merged[0].cost.clone()
}

#[test]
fn merge_converts_a_models_dev_context_tier() {
    let cost = merged_cost(
        None,
        json!({"input": 0.1, "output": 0.5, "cache_read": 0.01, "cache_write": 0.125,
            "tiers": [{"input": 0.5, "output": 2.5, "cache_read": 0.05, "cache_write": 0.625,
                "tier": {"type": "context", "size": 100000}}]}),
    )
    .expect("a tiered models.dev cost is kept");

    assert_eq!(cost.input, 0.1);
    assert_eq!(cost.cache_write, Some(0.125));
    assert_eq!(
        cost.tiers,
        [config::Tier {
            input_tokens_above: 100_000,
            input: 0.5,
            output: 2.5,
            cache_read: 0.05,
            cache_write: 0.625,
        }]
    );
}

#[test]
fn merge_fills_a_tier_price_from_the_base_then_zero() {
    let with_base = merged_cost(
        None,
        json!({"input": 2, "output": 12, "cache_read": 0.2, "cache_write": 2.5, "input_audio": 2,
            "tiers": [{"input": 4, "output": 18, "cache_read": 0.4,
                "tier": {"type": "context", "size": 200000}}],
            "context_over_200k": {"input": 4, "output": 18}}),
    )
    .expect("the base cache_write fills the tier");
    assert_eq!(with_base.tiers[0].cache_write, 2.5);

    let without = merged_cost(
        None,
        json!({"input": 2, "output": 12, "cache_read": 0.2, "input_audio": 2,
            "tiers": [{"input": 4, "output": 18, "cache_read": 0.4,
                "tier": {"type": "context", "size": 200000}}],
            "context_over_200k": {"input": 4, "output": 18}}),
    )
    .expect("a tier with no cache_write anywhere is kept");
    assert_eq!(without.cache_write, None);
    assert_eq!(
        without.tiers,
        [config::Tier {
            input_tokens_above: 200_000,
            input: 4.0,
            output: 18.0,
            cache_read: 0.4,
            cache_write: 0.0,
        }]
    );
}

#[test]
fn merge_keeps_an_existing_cost_when_the_catalog_has_no_price() {
    let cost = merged_cost(
        Some(json!({"input": 3, "output": 15})),
        json!({"cache_read": 0.3}),
    )
    .expect("the provider's price stays");

    assert_eq!((cost.input, cost.output), (3.0, 15.0));
}

#[test]
fn merge_takes_a_catalog_price_that_lists_only_input_or_only_output() {
    for (fetched, expected) in [
        (json!({"input": 2}), (2.0, 0.0)),
        (json!({"output": 8}), (0.0, 8.0)),
    ] {
        let cost = merged_cost(Some(json!({"input": 3, "output": 15})), fetched)
            .expect("a catalog price is kept");
        assert_eq!((cost.input, cost.output), expected);
    }
}

#[test]
fn dated_openai_models_resolve_to_their_bare_catalog_rows() {
    let models: Vec<config::ModelData> = serde_json::from_value(json!([
        {"id": "gpt-4o-mini-2024-07-18", "protocol": "openai-responses", "base_url": "https://example.test"},
        {"id": "gpt-4.1-2025-04-14", "protocol": "openai-responses", "base_url": "https://example.test"}
    ]))
    .unwrap();
    let package: Value = serde_json::from_str(include_str!(
        "../../../providers/openai/providers/openai.json"
    ))
    .unwrap();
    let metadata = super::ProviderMetadata {
        generated: Vec::new(),
        meta: Some(super::meta_of(&package).unwrap()),
    };
    let request = super::ProjectionRequest {
        models: models.clone(),
        meta: metadata.meta.clone().unwrap(),
    };
    let prepared = super::PreparedProjection::prepare(
        include_str!("../../../xtask/tests/models-dev.json").as_bytes(),
        &[request],
    )
    .unwrap();

    let admitted = super::merge_admission_prepared(models, Some(&metadata), prepared.rows(0));
    let [mini, gpt_41] = admitted.as_slice() else {
        panic!("both dated OpenAI models remain admitted: {admitted:?}");
    };

    assert_eq!(mini.id, "gpt-4o-mini-2024-07-18");
    assert_eq!(mini.context_window, Some(128_000));
    assert_eq!(mini.max_output_tokens, Some(16_384));
    assert_eq!(mini.name.as_deref(), Some("GPT-4o mini"));
    assert_eq!(
        mini.cost.as_ref().map(|cost| (cost.input, cost.output)),
        Some((0.15, 0.6))
    );
    assert!(!mini.is_new);

    assert_eq!(gpt_41.id, "gpt-4.1-2025-04-14");
    assert_eq!(gpt_41.context_window, Some(1_047_576));
    assert_eq!(gpt_41.max_output_tokens, Some(32_768));
    assert_eq!(gpt_41.name.as_deref(), Some("GPT-4.1"));
    assert_eq!(
        gpt_41.cost.as_ref().map(|cost| (cost.input, cost.output)),
        Some((2.0, 8.0))
    );
    assert!(!gpt_41.is_new);
}

#[test]
fn a_dated_model_prefers_its_exact_catalog_row_to_the_bare_alias() {
    let models: Vec<config::ModelData> = serde_json::from_value(json!([{
        "id": "gpt-4.1-2025-04-14",
        "protocol": "openai-responses",
        "base_url": "https://example.test"
    }]))
    .unwrap();
    let meta = super::CatalogMeta {
        source: Some("openai".to_owned()),
        ..Default::default()
    };
    let catalog = json!({"openai": {
        "gpt-4.1-2025-04-14": {"name": "Exact row", "limit": {"context": 900000}},
        "gpt-4.1": {"name": "Bare alias", "limit": {"context": 1047576}}
    }});

    let merged = super::merge(models, &meta, &catalog);
    let [model] = merged.as_slice() else {
        panic!("the dated model remains listed");
    };
    assert_eq!(model.name.as_deref(), Some("Exact row"));
    assert_eq!(model.context_window, Some(900_000));
}

#[test]
fn catalog_status_preserves_own_deprecation_and_inherits_deprecated_base_for_dated_rows() {
    let catalog = json!({
        "openai": {
            "own-deprecated": {"status": "deprecated"},
            "gpt-4.1-2025-04-14": {"status": "active"},
            "gpt-4.1": {"status": "deprecated"}
        }
    });

    assert_eq!(
        super::catalog_status(&catalog, "openai", "own-deprecated"),
        Some("deprecated")
    );
    assert_eq!(
        super::catalog_status(&catalog, "openai", "gpt-4.1-2025-04-14"),
        Some("deprecated"),
        "the deprecated undated row applies despite an active exact snapshot"
    );
}

#[test]
fn a_malformed_date_separator_does_not_resolve_to_the_bare_catalog_alias() {
    let meta = super::CatalogMeta {
        source: Some("openai".to_owned()),
        ..Default::default()
    };
    let catalog = json!({"openai": {
        "gpt-4.1": {"name": "Bare alias", "limit": {"context": 1047576}}
    }});

    for id in [
        "gpt-4.1x2025-04-14",
        "gpt-4.1-2025x04-14",
        "gpt-4.1-2025-04x14",
    ] {
        let models: Vec<config::ModelData> = serde_json::from_value(json!([{
            "id": id,
            "protocol": "openai-responses",
            "base_url": "https://example.test"
        }]))
        .unwrap();
        let merged = super::merge(models, &meta, &catalog);
        let [model] = merged.as_slice() else {
            panic!("the malformed dated model remains listed: {id}");
        };

        assert_eq!(model.id, id);
        assert_eq!(
            model.name, None,
            "malformed suffix resolved via alias: {id}"
        );
        assert_eq!(
            model.context_window, None,
            "malformed suffix resolved via alias: {id}"
        );
    }
}

#[test]
fn a_forced_catalog_refresh_creates_private_cache_state() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;

    let home = fakes::TempDir::new("fiber-models-dev-private-cache");
    let fetcher: super::Fetch =
        Arc::new(|_, writer| writer.write_all(b"{}").map_err(|error| error.to_string()));

    super::refresh_forced(
        home.path(),
        true,
        std::time::SystemTime::UNIX_EPOCH,
        &fetcher,
    );

    let directory = home.path().join("cache/models.dev");
    let cache = config::models_dev_cache_file(home.path()).unwrap();
    let lock = config::models_dev_lock_file(home.path()).unwrap();
    for (path, expected) in [(&directory, 0o700), (&cache, 0o600), (&lock, 0o600)] {
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            expected,
            "{} has private mode {expected:o}",
            path.display()
        );
    }
}

#[test]
fn enrich_keeps_package_fields_discovery_leaves_unset() {
    let discovered: Vec<config::ModelData> = serde_json::from_value(json!([{
        "id": "claude-haiku-4-5",
        "protocol": "anthropic-messages",
        "base_url": "https://api.anthropic.com/v1"
    }]))
    .unwrap();
    let generated: Vec<config::ModelData> = serde_json::from_value(json!([{
        "id": "claude-haiku-4-5",
        "protocol": "anthropic-messages",
        "base_url": "https://api.anthropic.com/v1",
        "web_search": "web_search_20250305",
        "deferred_tools": true,
        "compat": {"thinking_budget": true},
        "context_window": 200000
    }]))
    .unwrap();

    let enriched = super::enrich(
        discovered,
        &generated,
        &CatalogMeta::default(),
        &Value::Null,
    );
    let [model] = enriched.as_slice() else {
        panic!("the discovered model remains listed: {enriched:?}");
    };

    assert!(!model.is_new);
    assert_eq!(model.web_search.as_deref(), Some("web_search_20250305"));
    assert!(model.deferred_tools);
    assert_eq!(
        model.compat,
        json!({"thinking_budget": true})
            .as_object()
            .unwrap()
            .clone()
    );
    assert_eq!(model.context_window, Some(200_000));
}

#[test]
fn package_request_fields_survive_discovery() {
    let discovered: Vec<config::ModelData> = serde_json::from_value(json!([
        {
            "id": "package-fields",
            "protocol": "anthropic-messages",
            "base_url": "https://api.anthropic.com/v1"
        },
        {
            "id": "openrouter/model",
            "protocol": "openai-completions",
            "base_url": "https://openrouter.ai/api/v1",
            "compat": {"cache_key_field": "session_id", "reasoning_object": true},
            "context_window": 32768
        },
        {
            "id": "explicit-search",
            "protocol": "openai-responses",
            "base_url": "https://api.openai.com/v1",
            "web_search": "discovery-search"
        },
        {
            "id": "callback-subscription",
            "protocol": "openai-responses",
            "base_url": "https://api.openai.com/v1",
            "subscription": true
        }
    ]))
    .unwrap();
    let generated: Vec<config::ModelData> = serde_json::from_value(json!([
        {
            "id": "package-fields",
            "wire_model": "package-wire-model",
            "protocol": "anthropic-messages",
            "base_url": "https://api.anthropic.com/v1",
            "compat": {"thinking_budget": true},
            "deferred_tools": true,
            "extra_body": {"store": false},
            "context_window": 200000,
            "web_search": "web_search_20250305",
            "thinking_levels": ["low", "high"],
            "thinking_default": "high"
        },
        {
            "id": "openrouter/model",
            "protocol": "openai-completions",
            "base_url": "https://openrouter.ai/api/v1",
            "compat": {"cache_key_field": "session_id"},
            "context_window": 16384,
            "web_search": "openrouter:web_search"
        },
        {
            "id": "explicit-search",
            "protocol": "openai-responses",
            "base_url": "https://api.openai.com/v1",
            "web_search": "package-search"
        },
        {
            "id": "callback-subscription",
            "protocol": "openai-responses",
            "base_url": "https://api.openai.com/v1"
        }
    ]))
    .unwrap();
    let metadata = super::ProviderMetadata {
        generated: generated.clone(),
        meta: Some(CatalogMeta::default()),
    };

    let admitted = super::merge_admission_prepared(discovered, Some(&metadata), None);
    let [package, openrouter, explicit, subscription] = admitted.as_slice() else {
        panic!("all discovered models remain listed: {admitted:?}");
    };

    assert_eq!(package.protocol, config::Protocol::AnthropicMessages);
    assert_eq!(package.base_url, "https://api.anthropic.com/v1");
    assert_eq!(package.wire_model.as_deref(), Some("package-wire-model"));
    assert_eq!(package.web_search.as_deref(), Some("web_search_20250305"));
    assert!(package.deferred_tools);
    assert_eq!(
        package.compat,
        json!({"thinking_budget": true})
            .as_object()
            .unwrap()
            .clone()
    );
    assert_eq!(
        package.extra_body,
        json!({"store": false}).as_object().unwrap().clone()
    );
    assert_eq!(
        package.thinking_levels,
        [contract::ThinkingLevel::Low, contract::ThinkingLevel::High]
    );
    assert_eq!(
        package.thinking_default,
        Some(contract::ThinkingLevel::High)
    );

    assert_eq!(openrouter.context_window, Some(32768));
    assert_eq!(
        openrouter.web_search.as_deref(),
        Some("openrouter:web_search")
    );
    assert_eq!(
        openrouter.compat,
        json!({"cache_key_field": "session_id", "reasoning_object": true})
            .as_object()
            .unwrap()
            .clone()
    );

    assert_eq!(explicit.web_search.as_deref(), Some("discovery-search"));
    assert!(subscription.subscription);
}

#[test]
fn package_web_search_survives_discovery_for_package_rows() {
    let packages = [
        (
            "anthropic",
            include_str!("../../../providers/anthropic/providers/anthropic.json"),
        ),
        (
            "openai",
            include_str!("../../../providers/openai/providers/openai.json"),
        ),
        (
            "gemini",
            include_str!("../../../providers/gemini/providers/gemini.json"),
        ),
        (
            "muse",
            include_str!("../../../providers/muse/providers/muse.json"),
        ),
    ];
    let rows = packages
        .into_iter()
        .map(|(provider, raw)| {
            let package: Value = serde_json::from_str(raw).unwrap();
            let model = package["models"]
                .as_array()
                .unwrap()
                .iter()
                .find(|model| model["web_search"].as_str().is_some())
                .unwrap_or_else(|| panic!("{provider} has no package web_search model"))
                .clone();
            assert!(
                model["web_search"].as_str().is_some(),
                "{provider} package row lacks hosted search: {model}"
            );
            (provider, model)
        })
        .collect::<Vec<_>>();

    let generated: Vec<config::ModelData> = rows
        .iter()
        .map(|(_, row)| serde_json::from_value(row.clone()).unwrap())
        .collect();
    let discovered: Vec<config::ModelData> = rows
        .iter()
        .map(|(_, row)| {
            serde_json::from_value(json!({
                "id": row["id"],
                "protocol": row["protocol"],
                "base_url": row["base_url"]
            }))
            .unwrap()
        })
        .collect();
    let metadata = super::ProviderMetadata {
        generated,
        meta: Some(CatalogMeta::default()),
    };

    let admitted = super::merge_admission_prepared(discovered, Some(&metadata), None);

    for (provider, row) in rows {
        let id = row["id"].as_str().unwrap();
        let model = admitted
            .iter()
            .find(|model| model.id == id)
            .unwrap_or_else(|| panic!("{provider}/{id} was not admitted"));
        assert_eq!(
            model.web_search.as_deref(),
            row["web_search"].as_str(),
            "{provider}/{id} lost its package web_search"
        );
    }
}

#[test]
fn a_live_list_of_dated_snapshots_keeps_the_generated_alias() {
    let row = |id: &str| json!({"id": id, "protocol": "anthropic-messages", "base_url": "https://api.anthropic.com/v1"});
    let listed = |id: &str| -> config::ModelData { serde_json::from_value(row(id)).unwrap() };
    let metadata = super::ProviderMetadata {
        generated: vec![
            listed("claude-haiku-4-5"),
            listed("claude-haiku-4-5-20251001"),
            listed("claude-gone-1"),
        ],
        meta: Some(CatalogMeta::default()),
    };

    let admitted = super::merge_admission_prepared(
        vec![listed("claude-haiku-4-5-20251001")],
        Some(&metadata),
        None,
    );

    let ids: Vec<&str> = admitted.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["claude-haiku-4-5-20251001", "claude-haiku-4-5"]);
}

#[test]
fn a_new_model_is_named_once_with_only_the_guessed_values() {
    let model = |extra: Value| -> config::ModelData {
        let mut row = json!({
            "id": "nova", "protocol": "openai-responses", "base_url": "https://example.test"
        });
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(row).unwrap()
    };
    let new = |extra: Value| super::cautious_model(model(extra));
    let guesses = super::ModelGuesses::default();
    let message = |reference: &str, model: &config::ModelData| {
        guesses
            .notice_for(reference, model)
            .map(|notice| (notice.code, notice.message))
    };

    assert_eq!(message("acme/known", &model(json!({}))), None);
    assert_eq!(
        message("acme/nova-9", &new(json!({}))),
        Some((
            contract::ErrorCode::ModelGuessed,
            "Fiber doesn't know acme/nova-9 yet, so it is guessing: 128000 tokens of context, \
             8192 of output, text input only, price unknown. No thinking levels are available."
                .to_owned()
        ))
    );
    assert_eq!(message("acme/nova-9", &new(json!({}))), None);
    let declared = new(json!({"context_window": 32000, "thinking_levels": ["low"]}));
    assert_eq!(
        message("acme/second", &declared).unwrap().1,
        "Fiber doesn't know acme/second yet, so it is guessing: 8192 tokens of output, \
         text input only, price unknown."
    );
    // A new session starts with its own tracker.
    assert!(
        super::ModelGuesses::default()
            .notice_for("acme/nova-9", &new(json!({})))
            .is_some()
    );
}
