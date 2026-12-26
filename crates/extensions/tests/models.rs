//! `docs/model-routing.md`, "Naming a model" and "Choosing the model", and
//! `docs/extensions.md`, "A fresh install": an installed provider's models
//! are reached as `provider/model`, and a run with no model, no credential or
//! no provider fails with its code.

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]
#![allow(clippy::panic, reason = "test helpers; a hang is the test's failure")]

mod common;
use common::set_source_mtime;

use common::write_record;
use common::{Setup, config, install, lua_named, manifest, pair, provider, write};
use config::{ModelData, Secret, write_model_cache};
use contract::ErrorCode;
use contract::clock::Clock;
use contract::events::OfferedKind;
use extensions::{
    Error, Index, ModelsArg, Providers, RepositorySet, Store, declared_items, hash,
    leave_out_invalid, leave_out_omitted,
};
use fakes::MUST_SUCCEED_WITHIN;
use fakes::{Deadline, NoLock};
use serde_json::json;
use std::time::Duration;

fn nested_catalog_bytes(sources: &[(&str, serde_json::Value)]) -> Vec<u8> {
    let mut catalog = serde_json::Map::new();
    for (source, rows) in sources {
        let bytes = fakes::models_dev_catalog::nested(source, rows.clone());
        let source_catalog: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        catalog.insert(
            (*source).to_owned(),
            source_catalog.get(*source).unwrap().clone(),
        );
    }
    serde_json::Value::Object(catalog).to_string().into_bytes()
}

#[test]
fn vendor_only_models_receive_cautious_defaults_and_a_host_marker() {
    let setup = Setup::new();
    let extension_dir = setup.source(
        "vendor-only",
        &manifest("vendor-only"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models": [],
            "models_dev": {"source": "fake"}
        })],
    );
    let models = vec![
        serde_json::from_value(json!({
            "id": "vendor-only",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1"
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "id": "vendor-reported",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 32_000,
            "max_output_tokens": 4_000,
            "input": ["text", "image"],
            "cost": {"input": 0.1, "output": 0.2}
        }))
        .unwrap(),
    ];

    let enriched = extensions::models_dev::merge_admission(
        &setup.home(),
        &extension_dir,
        "fake",
        models,
        false,
    );
    let model = enriched
        .first()
        .expect("the vendor-listed model is retained");
    assert_eq!(model.input, ["text"]);
    assert!(model.thinking_levels.is_empty());
    assert_eq!(model.context_window, Some(128_000));
    assert_eq!(model.max_output_tokens, Some(8_192));
    assert!(model.cost.is_none());
    assert!(model.thinking_levels.is_empty());
    assert!(model.thinking_default.is_none());
    assert!(model.is_new);

    let reported = &enriched[1];
    assert_eq!(reported.context_window, Some(32_000));
    assert_eq!(reported.max_output_tokens, Some(4_000));
    assert_eq!(reported.input, ["text", "image"]);
    assert_eq!(
        reported.cost,
        Some(contract::provider::Cost {
            input: 0.1,
            output: 0.2,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new(),
        })
    );
    assert!(reported.is_new);
}

#[test]
fn catalog_aware_replacement_returns_admission_notices() {
    let setup = Setup::new();
    let model = serde_json::from_value(json!({
        "id": "m",
        "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:1/v1"
    }))
    .unwrap();
    let notices = Providers::default().set_models_with_catalog(
        &setup.home(),
        false,
        "undeclared",
        vec![model],
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
}

#[test]
fn admission_clears_the_new_marker_for_generated_and_fetched_models() {
    let setup = Setup::new();
    let package = setup.source(
        "known",
        &manifest("known"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "fake"},
            "models": [{
                "id": "table-known",
                "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1",
                "context_window": 4096,
                "max_output_tokens": 128,
                "input": ["text", "image"]
            }]
        })],
    );
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("fake", json!({"catalog-known":{"limit":{"context":8192,"output":256},"modalities":{"input":["text"]}}})),
    )
    .unwrap();
    let models: Vec<ModelData> = ["table-known", "catalog-known"]
        .into_iter()
        .map(|id| {
            serde_json::from_value(json!({
                "id": id,
                "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1"
            }))
            .unwrap()
        })
        .collect();
    let mut models = models;
    models[0].context_window = Some(0);
    models[0].max_output_tokens = Some(0);

    let enriched =
        extensions::models_dev::merge_admission(&setup.home(), &package, "fake", models, true);
    let table = enriched
        .iter()
        .find(|model| model.id == "table-known")
        .unwrap();
    assert!(!table.is_new);
    assert_eq!(table.context_window, Some(4096));
    assert_eq!(table.max_output_tokens, Some(128));
    assert_eq!(table.input, ["text", "image"]);
    let fetched = enriched
        .iter()
        .find(|model| model.id == "catalog-known")
        .unwrap();
    assert!(!fetched.is_new);
    assert_eq!(fetched.context_window, Some(8192));
    assert_eq!(fetched.max_output_tokens, Some(256));
    assert_eq!(fetched.input, ["text"]);
}

#[test]
fn a_later_catalog_replaces_stale_cautious_values() {
    let setup = Setup::new();
    let extension_dir = setup.source(
        "vendor-only",
        &manifest("vendor-only"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models": [],
            "models_dev": {"source": "fake"}
        })],
    );
    let vendor_rows = vec![
        serde_json::from_value(json!({
            "id": "vendor-only",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1"
        }))
        .unwrap(),
    ];
    let cautious = extensions::models_dev::merge_admission(
        &setup.home(),
        &extension_dir,
        "fake",
        vendor_rows.clone(),
        false,
    );
    assert!(cautious[0].is_new);
    assert_eq!(cautious[0].context_window, Some(128_000));
    assert_eq!(cautious[0].max_output_tokens, Some(8_192));
    assert_eq!(cautious[0].input, ["text"]);

    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("fake", json!({"vendor-only":{"limit":{"context":4096},"modalities":{"input":["text","image"]}}})),
    )
    .unwrap();
    let known = extensions::models_dev::merge_admission(
        &setup.home(),
        &extension_dir,
        "fake",
        vendor_rows,
        true,
    );
    assert!(!known[0].is_new);
    assert_eq!(known[0].context_window, Some(4096));
    assert_eq!(known[0].max_output_tokens, None);
    assert_eq!(known[0].input, ["text", "image"]);
    assert!(known[0].thinking_levels.is_empty());
    assert!(known[0].thinking_default.is_none());
    assert!(known[0].cost.is_none());
}

#[test]
fn flat_catalog_misses_while_nested_hits() {
    let setup = Setup::new();
    let extension_dir = setup.source(
        "catalog-shape",
        &manifest("catalog-shape"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models": [],
            "models_dev": {"source": "fake"}
        })],
    );
    let model: ModelData = serde_json::from_value(json!({
        "id": "m", "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1"
    }))
    .unwrap();
    let rows = json!({
        "m": {"limit": {"context": 4096}, "modalities": {"input": ["text", "image"]}}
    });

    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::flat("fake", rows.clone()),
    )
    .unwrap();
    let flat = extensions::models_dev::merge_admission(
        &setup.home(),
        &extension_dir,
        "fake",
        vec![model.clone()],
        true,
    );
    assert_eq!(flat.len(), 1);
    assert!(flat[0].is_new);
    assert_eq!(flat[0].context_window, Some(128_000));
    assert_eq!(flat[0].input, ["text"]);

    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("fake", rows),
    )
    .unwrap();
    let nested = extensions::models_dev::merge_admission(
        &setup.home(),
        &extension_dir,
        "fake",
        vec![model],
        true,
    );
    assert_eq!(nested.len(), 1);
    assert!(!nested[0].is_new);
    assert_eq!(nested[0].context_window, Some(4096));
    assert_eq!(nested[0].input, ["text", "image"]);
}

#[test]
fn a_real_snapshot_row_enriches_a_discovered_model() {
    let setup = Setup::new();
    let extension_dir = setup.source(
        "snapshot-catalog",
        &manifest("snapshot-catalog"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models": [],
            "models_dev": {"source": "openai"}
        })],
    );
    let rows = fakes::models_dev_catalog::snapshot_models("openai");
    let (id, row) = rows
        .as_object()
        .expect("the openai snapshot rows form an object")
        .iter()
        .find(|(_, row)| {
            row.get("tool_call").and_then(serde_json::Value::as_bool) == Some(true)
                && row
                    .get("limit")
                    .and_then(|limit| limit.get("context"))
                    .and_then(serde_json::Value::as_u64)
                    .is_some()
                && row
                    .get("modalities")
                    .and_then(|modalities| modalities.get("output"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|output| output.iter().any(|kind| kind == "text"))
                && row
                    .get("modalities")
                    .and_then(|modalities| modalities.get("input"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|input| input.iter().any(|kind| kind == "text" || kind == "image"))
        })
        .expect("the openai snapshot has an active text model with an input modality");
    let model_id = id.clone();
    let expected_context = row["limit"]["context"]
        .as_u64()
        .expect("the selected snapshot row has a context limit");
    let expected_input: Vec<String> = row["modalities"]["input"]
        .as_array()
        .expect("the selected snapshot row has input modalities")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .filter(|kind| *kind == "text" || *kind == "image")
        .map(str::to_owned)
        .collect();
    let model: ModelData = serde_json::from_value(json!({
        "id": model_id.clone(), "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1"
    }))
    .unwrap();
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("openai", rows),
    )
    .unwrap();

    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &extension_dir,
        "fake",
        vec![model],
        true,
    );

    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, model_id);
    assert!(!admitted[0].is_new);
    assert_eq!(admitted[0].context_window, Some(expected_context));
    assert_eq!(admitted[0].input, expected_input);
}

// debt: ceiling six inline Setup/source/seed fixtures, upgrade trigger flywheel sign-off for a shared helper (RULING-4638-4 "edit only those tests": a helper widens the edited surface beyond the named tests).
#[test]
fn admission_capability_filter_drops_catalog_non_text_models() {
    let setup = Setup::new();
    let package = setup.source(
        "known",
        &manifest("known"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "fake"},
            "models": []
        })],
    );
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("fake", json!({"m":{"modalities":{"output":["image"]},"tool_call":true},"kept":{"modalities":{"output":["text"]},"tool_call":true}})),
    )
    .unwrap();
    let models = ["m", "kept"].map(|id| {
        serde_json::from_value(json!({
            "id": id, "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1"
        }))
        .unwrap()
    });

    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &package,
        "fake",
        models.into(),
        true,
    );

    assert!(admitted.iter().all(|model| model.id != "m"));
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, "kept");
}

#[test]
fn admission_capability_filter_drops_catalog_tool_call_false_models() {
    let setup = Setup::new();
    let package = setup.source(
        "known",
        &manifest("known"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "fake"},
            "models": []
        })],
    );
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("fake", json!({"m":{"modalities":{"output":["text"]},"tool_call":false},"kept":{"modalities":{"output":["text"]},"tool_call":true}})),
    )
    .unwrap();
    let models = ["m", "kept"].map(|id| {
        serde_json::from_value(json!({
            "id": id, "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1"
        }))
        .unwrap()
    });

    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &package,
        "fake",
        models.into(),
        true,
    );

    assert!(admitted.iter().all(|model| model.id != "m"));
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, "kept");
}

#[test]
fn admission_capability_filter_keeps_unknown_models_new() {
    let setup = Setup::new();
    let package = setup.source(
        "known",
        &manifest("known"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "fake"},
            "models": []
        })],
    );
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("fake", json!({})),
    )
    .unwrap();
    let model = serde_json::from_value(json!({
        "id": "unknown", "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1"
    }))
    .unwrap();

    let admitted =
        extensions::models_dev::merge_admission(&setup.home(), &package, "fake", vec![model], true);

    assert_eq!(admitted.len(), 1);
    assert!(admitted[0].is_new);
    assert_eq!(admitted[0].input, ["text"]);
    assert_eq!(admitted[0].context_window, Some(128_000));
}

#[test]
fn unknown_non_chat_models_are_filtered_by_shared_admission() {
    let setup = Setup::new();
    let package = setup.source(
        "unknown-models",
        &manifest("unknown-models"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "fake"},
            "models": [{
                "id": "catalog-free-audio",
                "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1"
            }]
        })],
    );
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested(
            "fake",
            json!({
                "gpt-audio-chat": {
                    "modalities": {"output": ["text"]},
                    "tool_call": true
                },
                "gpt-audio-incomplete": {
                    "modalities": {"output": ["text"]}
                },
                "gpt-audio-snapshot": {
                    "modalities": {"output": ["text"]},
                    "tool_call": true
                }
            }),
        ),
    )
    .unwrap();
    let non_chat = [
        "tts-1",
        "Whisper-1",
        "speech-transcribe",
        "gpt-realtime",
        "gpt-AUDIO-preview",
        "gpt-image-1",
        "omni-moderation-latest",
        "lyria-3",
        "deep-research-pro",
        "nano-banana",
        "text-embedding-3-small",
        "gpt-embed-search",
        "rerank-2",
        "sam-3.1",
    ];
    let models = non_chat
        .into_iter()
        .chain([
            "ordinary-chat",
            "gpt-audio-chat",
            "gpt-audio-incomplete",
            "gpt-audio-snapshot-2024-08-06",
            "catalog-free-audio",
            "sam-3.1-preview",
        ])
        .map(|id| {
            serde_json::from_value(json!({
                "id": id,
                "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1"
            }))
            .unwrap()
        })
        .collect();

    let admitted =
        extensions::models_dev::merge_admission(&setup.home(), &package, "fake", models, true);
    let by_id: std::collections::BTreeMap<_, _> = admitted
        .iter()
        .map(|model| (model.id.as_str(), model))
        .collect();

    for id in non_chat {
        assert!(!by_id.contains_key(id), "{id} remains in the admitted list");
    }
    let ordinary = by_id
        .get("ordinary-chat")
        .expect("unknown chat model remains");
    assert!(ordinary.is_new, "unknown chat models remain marked new");
    let explicit = by_id
        .get("gpt-audio-chat")
        .expect("explicitly capable audio-named model remains");
    assert!(!explicit.is_new);
    let dated = by_id
        .get("gpt-audio-snapshot-2024-08-06")
        .expect("dated snapshot uses its base row's explicit capabilities");
    assert!(!dated.is_new);
    assert!(!by_id.contains_key("gpt-audio-incomplete"));
    let generated = by_id
        .get("catalog-free-audio")
        .expect("generated rows without a catalog match remain listed");
    assert!(!generated.is_new);
    assert!(by_id.contains_key("sam-3.1-preview"));
}

#[test]
fn codex_large_vendor_reply_fits_manifest_cap() {
    let setup = Setup::new();
    let package = setup.root().join("codex-large-listing");
    write(
        &package.join("providers/codex.lua"),
        include_str!("../../../providers/codex/providers/codex.lua"),
    );
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../../../providers/codex/extension.json")).unwrap();
    let cap = usize::try_from(manifest["memory_mib"].as_u64().unwrap_or(1))
        .expect("manifest memory limit fits usize")
        * 1024
        * 1024;
    let models: Vec<_> = (0..13)
        .map(|i| {
            json!({
                "slug": format!("vendor-{i}"), "display_name": format!("Vendor {i}"),
                "visibility": if i < 9 { "list" } else { "hide" }, "description": "x".repeat(70_000)
            })
        })
        .collect();
    let body = json!({"models": models}).to_string();
    assert!(body.len() >= 900_000);
    let host = extensions::HostScript::new(
        vec![extensions::HttpEntry {
            request: json!({"method":"GET", "url":"https://chatgpt.com/backend-api/codex/models?client_version=0.180.0"}),
            reply: Ok((200, body.into_bytes())),
        }],
        Vec::new(),
        Vec::new(),
    );
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "codex-large-listing",
            package,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_memory_cap(std::num::NonZeroUsize::new(cap).unwrap())
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let provider = extensions::LuaProvider::new(extension, "codex");
    let (models, _) = fakes::within(
        "codex.large",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            provider.list_models(&ModelsArg {
                key: None,
                placeholders: Default::default(),
                token: Some(Secret::new("fake-token".to_owned())),
                headers: Some(
                    [(
                        "chatgpt-account-id".to_owned(),
                        Secret::new("fake-account".to_owned()),
                    )]
                    .into_iter()
                    .collect(),
                ),
            })
        },
    )
    .unwrap();
    assert_eq!(models.len(), 9);
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn codex_large_vendor_reply_reports_memory_error() {
    let setup = Setup::new();
    let package = setup.root().join("codex-memory");
    write(
        &package.join("providers/codex.lua"),
        include_str!("../../../providers/codex/providers/codex.lua"),
    );
    let models: Vec<_> = (0..13)
        .map(|i| json!({"slug": format!("vendor-{i}"), "display_name": "Vendor", "visibility": "list", "description": "x".repeat(70_000)}))
        .collect();
    let body = json!({"models": models}).to_string();
    let host = extensions::HostScript::new(
        vec![extensions::HttpEntry {
            request: json!({"method":"GET", "url":"https://chatgpt.com/backend-api/codex/models?client_version=0.180.0"}),
            reply: Ok((200, body.into_bytes())),
        }],
        Vec::new(),
        Vec::new(),
    );
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "codex-memory",
            package,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_memory_cap(std::num::NonZeroUsize::new(1024 * 1024).unwrap())
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let provider = extensions::LuaProvider::new(extension, "codex");
    let error = fakes::within(
        "codex.memory",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            provider.list_models(&ModelsArg {
                key: None,
                placeholders: Default::default(),
                token: Some(Secret::new("fake-token".to_owned())),
                headers: Some(
                    [(
                        "chatgpt-account-id".to_owned(),
                        Secret::new("fake-account".to_owned()),
                    )]
                    .into_iter()
                    .collect(),
                ),
            })
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.to_lowercase().contains("memory"), "{error}");
    assert!(!error.contains("not a JSON object"), "{error}");
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn codex_cached_vendor_only_window_without_catalog() {
    let setup = Setup::new();
    let data: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/codex/providers/codex.json"
    ))
    .unwrap();
    installed(&setup, &[("codex", data)]);
    write_model_cache(
        &setup.home(),
        "codex",
        &json!([{
            "id": "gpt-vendor-only", "protocol": "openai-responses",
            "base_url": "https://chatgpt.com/backend-api/codex"
        }]),
    )
    .unwrap();
    let disabled = config(&setup, &["model_lists.models_dev=false"]);
    let (providers, notices) = Providers::load_enabled(&setup.home(), &disabled).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers
            .resolve("codex/gpt-vendor-only")
            .unwrap()
            .model
            .context_window,
        Some(272_000)
    );
}

#[test]
fn codex_package_window_pins_vendor_only_models_with_or_without_catalog() {
    let setup = Setup::new();
    let package = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers/codex");
    let models: Vec<ModelData> = [
        "gpt-5.6-luna",
        "gpt-6.1-sol",
        "gpt-6.1-terra",
        "gpt-6.2-sol",
    ]
    .into_iter()
    .map(|id| {
        serde_json::from_value(json!({
            "id": id, "protocol": "openai-responses", "base_url": "https://example.test"
        }))
        .unwrap()
    })
    .collect();
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested(
            "openai",
            json!({
                "gpt-5.6-luna": {"limit": {"context": 1050000}}
            }),
        ),
    )
    .unwrap();
    for enabled in [false, true] {
        let admitted = extensions::models_dev::merge_admission(
            &setup.home(),
            &package,
            "codex",
            models.clone(),
            enabled,
        );
        assert_eq!(admitted[0].context_window, Some(272_000));
        for model in &admitted[1..] {
            assert_eq!(model.context_window, Some(500_000), "{}", model.id);
        }
    }
}

#[test]
fn codex_recorded_list_filters_non_chat_models() {
    let setup = Setup::new();
    let package = setup.root().join("codex-listing");
    write(
        &package.join("providers/codex.lua"),
        include_str!("../../../providers/codex/providers/codex.lua"),
    );
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/codex/tests/models-listed.json"
    ))
    .unwrap();
    let http = &fixture["host"]["http"][0];
    let host = extensions::HostScript::new(
        vec![extensions::HttpEntry {
            request: http["request"].clone(),
            reply: Ok((
                u16::try_from(http["reply"]["status"].as_u64().unwrap())
                    .expect("fixture HTTP status fits in u16"),
                http["reply"]["body"].as_str().unwrap().as_bytes().to_vec(),
            )),
        }],
        Vec::new(),
        Vec::new(),
    );
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "codex-listing",
            package,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let provider = extensions::LuaProvider::new(extension, "codex");
    let (models, _) = fakes::within(
        "codex.list_models",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            provider.list_models(&ModelsArg {
                key: None,
                placeholders: Default::default(),
                token: Some(Secret::new("codex-fake-token".to_owned())),
                headers: Some(
                    [(
                        "chatgpt-account-id".to_owned(),
                        Secret::new("codex-fake-account".to_owned()),
                    )]
                    .into_iter()
                    .collect(),
                ),
            })
        },
    )
    .unwrap();
    assert_eq!(
        models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["gpt-6-luna", "gpt-vendor-only", "codex-functionless"]
    );
    assert_eq!(models[0].name.as_deref(), Some("GPT-6 Luna from vendor"));
    assert_eq!(models[1].name.as_deref(), Some("GPT Vendor Only"));
    assert!(models.iter().all(|model| {
        model.protocol == config::Protocol::OpenaiResponses
            && model.base_url == "https://chatgpt.com/backend-api/codex"
    }));

    let package_dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers/codex");
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested(
            "openai",
            json!({
                "codex-functionless": {
                    "modalities": {"output": ["text"]},
                    "tool_call": false
                }
            }),
        ),
    )
    .unwrap();
    let admitted =
        extensions::models_dev::merge_admission(&setup.home(), &package_dir, "codex", models, true);
    let by_id: std::collections::BTreeMap<_, _> = admitted
        .iter()
        .map(|model| (model.id.as_str(), model))
        .collect();
    assert!(!by_id["gpt-6-luna"].is_new);
    assert!(by_id["gpt-vendor-only"].is_new);
    assert!(
        by_id["gpt-vendor-only"].subscription,
        "vendor-only model must be covered by the subscription"
    );
    assert_eq!(by_id["gpt-vendor-only"].context_window, Some(272_000));
    assert_eq!(
        by_id["gpt-vendor-only"].compat.get("store"),
        Some(&json!(false))
    );
    assert_eq!(
        by_id["gpt-vendor-only"].compat.get("cache_key_header"),
        Some(&json!("session_id"))
    );
    assert!(
        !by_id.contains_key("codex-functionless"),
        "vendor-visible model disabled for tool calls remains in the admitted list"
    );
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn codex_empty_list_raises_and_keeps_generated_models() {
    const FAKE_ACCESS_TOKEN: &str = "eyJhbGciOiJub25lIn0.eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9hY2NvdW50X2lkIjoiYWNjdF8xIn0sImV4cCI6NDEwMjQ0NDgwMH0.";
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "codex-ext",
        "codex",
        &["https://chatgpt.com/backend-api/codex"],
        &json!({}),
        &json!([{
            "id": "generated-fallback",
            "name": "Generated fallback",
            "protocol": "openai-responses",
            "base_url": "https://chatgpt.com/backend-api/codex",
            "context_window": 272000
        }]),
    );
    let file = config::CredentialFile::new(&setup.home(), "codex", "default").unwrap();
    file.try_lock()
        .unwrap()
        .unwrap()
        .write(&json!({
            "token": "expired-fake-token",
            "expires_at": 1,
            "refresh_token": "fake-refresh"
        }))
        .unwrap();

    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/codex/tests/models-empty-list-raises.json"
    ))
    .unwrap();
    let empty_http = &fixture["host"]["http"][0];
    let host = extensions::HostScript::new(
        vec![
            extensions::HttpEntry {
                request: json!({
                    "method": "POST",
                    "url": "https://auth.openai.com/oauth/token"
                }),
                reply: Ok((
                    200,
                    json!({
                        "access_token": FAKE_ACCESS_TOKEN,
                        "refresh_token": "fake-refreshed-token"
                    })
                    .to_string()
                    .into_bytes(),
                )),
            },
            extensions::HttpEntry {
                request: empty_http["request"].clone(),
                reply: Ok((
                    u16::try_from(empty_http["reply"]["status"].as_u64().unwrap())
                        .expect("fixture HTTP status fits in u16"),
                    empty_http["reply"]["body"]
                        .as_str()
                        .unwrap()
                        .as_bytes()
                        .to_vec(),
                )),
            },
        ],
        Vec::new(),
        Vec::new(),
    );
    let extension_dir = setup.home().join("ext");
    write(
        &extension_dir.join("providers/codex.lua"),
        include_str!("../../../providers/codex/providers/codex.lua"),
    );
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "codex-ext",
            extension_dir,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let lua = extensions::LuaProvider::new(extension, "codex");
    let config = config(&setup, &[]);
    let (notices, fallback_ids) = fakes::within(
        "codex empty model list",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let notices = providers.add_lua(
                "codex-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            let fallback_ids = providers
                .get("codex")
                .unwrap()
                .models
                .iter()
                .map(|model| model.id.clone())
                .collect::<Vec<_>>();
            (notices, fallback_ids)
        },
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("codex-ext"));
    assert_eq!(fallback_ids, ["generated-fallback"]);
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn openai_recorded_list_filters_non_chat_models() {
    let setup = Setup::new();
    let package = setup.root().join("openai-listing");
    let lua_path = package.join("providers/openai.lua");
    write(
        &lua_path,
        include_str!("../../../providers/openai/providers/openai.lua"),
    );
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/openai/tests/models-listed.json"
    ))
    .unwrap();
    let http = &fixture["host"]["http"][0];
    let host = extensions::HostScript::new(
        vec![extensions::HttpEntry {
            request: http["request"].clone(),
            reply: Ok((
                u16::try_from(http["reply"]["status"].as_u64().unwrap())
                    .expect("fixture HTTP status fits in u16"),
                http["reply"]["body"].as_str().unwrap().as_bytes().to_vec(),
            )),
        }],
        Vec::new(),
        Vec::new(),
    );
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "openai-listing",
            package,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let provider = extensions::LuaProvider::new(extension, "openai");
    let (models, _) = fakes::within(
        "openai.list_models",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            provider.list_models(&ModelsArg {
                key: Some(Secret::new("openai-test-key".to_owned())),
                placeholders: Default::default(),
                token: None,
                headers: None,
            })
        },
    )
    .unwrap();
    let package = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers/openai");
    let admitted =
        extensions::models_dev::merge_admission(&setup.home(), &package, "openai", models, false);
    let ids: std::collections::BTreeSet<_> =
        admitted.iter().map(|model| model.id.as_str()).collect();

    for id in ["tts-1", "whisper-1", "gpt-image-1"] {
        assert!(!ids.contains(id), "{id} remains in the OpenAI model list");
    }
    for id in ["gpt-test-a", "gpt-test-b"] {
        assert!(
            ids.contains(id),
            "{id} was removed from the OpenAI model list"
        );
    }
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn muse_non_chat_models_are_filtered_by_shared_admission() {
    let setup = Setup::new();
    let package = setup.root().join("muse-listing");
    let lua_path = package.join("providers/muse.lua");
    write(
        &lua_path,
        include_str!("../../../providers/muse/providers/muse.lua"),
    );
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/muse/tests/models-listed.json"
    ))
    .unwrap();
    let http = &fixture["host"]["http"][0];
    let host = extensions::HostScript::new(
        vec![extensions::HttpEntry {
            request: http["request"].clone(),
            reply: Ok((
                u16::try_from(http["reply"]["status"].as_u64().unwrap())
                    .expect("fixture HTTP status fits in u16"),
                http["reply"]["body"].as_str().unwrap().as_bytes().to_vec(),
            )),
        }],
        Vec::new(),
        Vec::new(),
    );
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "muse-listing",
            package,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let provider = extensions::LuaProvider::new(extension, "muse");
    let (models, _) = fakes::within(
        "muse.list_models",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            provider.list_models(&ModelsArg {
                key: Some(Secret::new("muse-test-key".to_owned())),
                placeholders: Default::default(),
                token: None,
                headers: None,
            })
        },
    )
    .unwrap();
    let package_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers/muse");
    let models =
        extensions::models_dev::merge_admission(&setup.home(), &package_dir, "muse", models, false);
    let ids: std::collections::BTreeSet<_> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids.len(), models.len(), "duplicate model ids: {ids:?}");
    assert_eq!(
        ids,
        [
            "muse-ember-1.0",
            "muse-wonder-1.0",
            "muse-spark-1.1",
            "muse-spark-1.2",
            "muse-spark-1.3",
        ]
        .into_iter()
        .collect()
    );
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn muse_catalog_non_chat_models_are_filtered_by_shared_admission() {
    let setup = Setup::new();
    let package = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers/muse");
    let ids = [
        "muse-ember-1.0",
        "muse-wonder-1.0",
        "muse-spark-1.1",
        "muse-spark-1.2",
        "muse-spark-1.3",
        "muse-voice-transcribe-1.0",
        "muse-image-1.0",
        "sam-3.1",
    ];
    let models = ids.map(|id| {
        serde_json::from_value(json!({
            "id": id,
            "protocol": "openai-responses",
            "base_url": "https://api.meta.ai/v1"
        }))
        .unwrap()
    });
    let rows = json!({
        "muse-ember-1.0": {"limit":{"context":1048576,"output":524288},"modalities":{"output":["text"]},"tool_call":true},
        "muse-wonder-1.0": {"limit":{"context":1048576,"output":131072},"modalities":{"output":["text"]},"tool_call":true},
        "muse-spark-1.1": {"limit":{"context":1048576,"output":131072},"modalities":{"output":["text"]},"tool_call":true},
        "muse-spark-1.2": {"limit":{"context":1048576,"output":131072},"modalities":{"output":["text"]},"tool_call":true},
        "muse-spark-1.3": {"limit":{"context":1048576,"output":131072},"modalities":{"output":["text"]},"tool_call":true},
        "muse-voice-transcribe-1.0": {"modalities":{"output":["audio"]},"tool_call":true},
        "muse-image-1.0": {"modalities":{"output":["image"]},"tool_call":true}
    });
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("meta", rows),
    )
    .unwrap();

    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &package,
        "muse",
        models.into(),
        true,
    );

    // The vendor list is the source of offered models; catalog admission and
    // metadata follow `docs/model-routing.md`, "Which models exist, and what Fiber knows about them".
    assert_eq!(admitted.len(), 5);
    for (index, id) in ids[..5].iter().enumerate() {
        let model = admitted.iter().find(|model| model.id == *id).unwrap();
        assert!(!model.is_new, "{id}");
        assert_eq!(model.context_window, Some(1_048_576), "{id}");
        assert_eq!(
            model.max_output_tokens,
            Some(if index == 0 { 524_288 } else { 131_072 }),
            "{id}"
        );
        assert_eq!(model.input, ["text", "image"], "{id}");
    }
    for id in ["muse-voice-transcribe-1.0", "muse-image-1.0", "sam-3.1"] {
        assert!(admitted.iter().all(|model| model.id != id), "{id}");
    }
}

#[test]
fn admission_capability_filter_keeps_models_with_text_and_tool_call() {
    let setup = Setup::new();
    let package = setup.source(
        "known",
        &manifest("known"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "fake"},
            "models": []
        })],
    );
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested(
            "fake",
            json!({"m":{"modalities":{"output":["text"]},"tool_call":true}}),
        ),
    )
    .unwrap();
    let model = serde_json::from_value(json!({
        "id": "m", "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1"
    }))
    .unwrap();

    let admitted =
        extensions::models_dev::merge_admission(&setup.home(), &package, "fake", vec![model], true);

    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, "m");
    assert!(!admitted[0].is_new);
}

#[test]
fn admission_capability_filter_drops_openai_audio_and_image_models() {
    let setup = Setup::new();
    let package = setup.source(
        "known",
        &manifest("known"),
        &[json!({
            "name": "openai",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "openai"},
            "models": []
        })],
    );
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("openai", json!({"audio":{"modalities":{"output":["audio"]},"tool_call":false},"image":{"modalities":{"output":["image"]},"tool_call":false},"chat":{"modalities":{"output":["text"]},"tool_call":true}})),
    )
    .unwrap();
    let models = ["audio", "image", "chat"].map(|id| {
        serde_json::from_value(json!({
            "id": id, "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1"
        }))
        .unwrap()
    });

    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &package,
        "openai",
        models.into(),
        true,
    );

    assert!(admitted.iter().all(|model| model.id != "audio"));
    assert!(admitted.iter().all(|model| model.id != "image"));
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, "chat");
}

#[test]
fn admission_capability_filter_drops_anthropic_non_tool_rows() {
    let setup = Setup::new();
    let package = setup.source(
        "known",
        &manifest("known"),
        &[json!({
            "name": "anthropic",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "anthropic"},
            "models": []
        })],
    );
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("anthropic", json!({"m":{"modalities":{"output":["text"]},"tool_call":false},"kept":{"modalities":{"output":["text"]},"tool_call":true}})),
    )
    .unwrap();
    let models = ["m", "kept"].map(|id| {
        serde_json::from_value(json!({
            "id": id, "protocol": "anthropic-messages", "base_url": "https://api.anthropic.com/v1"
        }))
        .unwrap()
    });

    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &package,
        "anthropic",
        models.into(),
        true,
    );

    assert!(admitted.iter().all(|model| model.id != "m"));
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, "kept");
}

#[test]
fn admission_retain_listed_hides_vendor_active_catalog_deprecated_models() {
    let setup = Setup::new();
    let package = setup.source(
        "known",
        &manifest("known"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models_dev": {"source": "fake"},
            "models": [{
                "id": "m", "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1", "context_window": 1000
            }]
        })],
    );
    install(&setup.home(), &package, "0.1.0").unwrap();
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested(
            "fake",
            json!({"m":{"status":"deprecated","modalities":{"output":["text"]},"tool_call":true}}),
        ),
    )
    .unwrap();
    let (mut providers, _) = Providers::load_enabled(&setup.home(), &config(&setup, &[])).unwrap();
    assert_eq!(providers.get("fake").unwrap().models.len(), 1);
    let applied = extensions::models_dev::apply(
        &setup.home(),
        true,
        None,
        fakes::clock::FakeClock::new().wall(),
        &mut providers,
    );

    applied.retain_listed(&mut providers);

    assert!(providers.get("fake").unwrap().models.is_empty());
}

#[test]
fn disabled_candidate_loading_preserves_provider_data_without_activating_code() {
    let setup = Setup::new();
    let ordinary = setup.source("ordinary", &manifest("ordinary"), &[]);
    install(&setup.home(), &ordinary, "0.1.0").unwrap();

    let disabled = setup.source(
        "disabled-code",
        &manifest("disabled-code"),
        &[provider("fake", &["m"])],
    );
    write(&disabled.join("init.lua"), "this is not Lua ((");
    install(&setup.home(), &disabled, "0.1.0").unwrap();

    let scripted = setup.source(
        "script-code",
        &manifest("script-code"),
        &[provider("other", &["m"])],
    );
    write(
        &scripted.join("providers/other.lua"),
        "-- a provider script, never run by the check",
    );
    install(&setup.home(), &scripted, "0.1.0").unwrap();

    let configuration = config(
        &setup,
        &[
            "extensions.ordinary.enabled=false",
            "extensions.\"disabled-code\".enabled=false",
        ],
    );
    let (providers, notices) = Providers::load_repository(
        &setup.home(),
        &configuration,
        &extensions::RepositorySet::default(),
    )
    .unwrap();

    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(providers.names().collect::<Vec<_>>(), ["fake", "other"]);
    assert!(providers.extension_source_dir("ordinary").is_none());
    assert!(providers.extension_source_dir("disabled-code").is_some());
    assert!(providers.could_register("fake"));
    assert!(!providers.could_register("other"));
}

#[test]
fn models_dev_merge_uses_catalog_fields_without_changing_the_model_set() {
    let mut models: Vec<ModelData> =
        serde_json::from_value(provider("acme", &["m1", "m2"])["models"].clone()).unwrap();
    models[0].context_window = Some(100);
    let meta = extensions::models_dev::CatalogMeta {
        source: Some("acme".into()),
        ..Default::default()
    };
    // `merge` takes projected rows, not the nested models.dev source shape.
    let catalog = json!({"acme": {"m1": {"name":"Live", "limit":{"context":200,"output":50}, "modalities":{"input":["text","image"]}, "cost":{"input":1.0,"output":2.0}}}});
    let merged = extensions::models_dev::merge(models, &meta, &catalog);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].name.as_deref(), Some("Live"));
    assert_eq!(merged[0].context_window, Some(200));
    assert_eq!(merged[0].max_output_tokens, Some(50));
    assert_eq!(merged[0].input, ["text", "image"]);
    assert_eq!(
        merged[0].cost,
        Some(config::Cost {
            input: 1.0,
            output: 2.0,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new()
        })
    );
    assert_eq!(merged[1].context_window, Some(1000));
}

#[test]
fn models_dev_pins_keep_generated_values_while_unpinned_fields_are_fetched() {
    let models: Vec<ModelData> = serde_json::from_value(json!([{
        "id":"m", "name":"Generated", "protocol":"openai-responses",
        "base_url":"http://127.0.0.1:1/v1", "context_window":100,
        "max_output_tokens":20, "input":["text"], "cost":{"input":0.5,"output":1.5}
    }]))
    .unwrap();
    let meta = extensions::models_dev::CatalogMeta {
        source: Some("acme".into()),
        pins: [(
            "m".to_owned(),
            vec![
                "name".into(),
                "max_output_tokens".into(),
                "input".into(),
                "cost".into(),
            ],
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    // `merge` takes projected rows, not the nested models.dev source shape.
    let catalog = json!({"acme":{"m":{
        "name":"Fetched", "limit":{"context":200,"output":50},
        "modalities":{"input":["text","image"]}, "cost":{"input":1.0,"output":2.0}
    }}});
    let merged = extensions::models_dev::merge(models, &meta, &catalog);
    assert_eq!(merged[0].name.as_deref(), Some("Generated"));
    assert_eq!(merged[0].context_window, Some(200));
    assert_eq!(merged[0].max_output_tokens, Some(20));
    assert_eq!(merged[0].input, ["text"]);
    assert_eq!(
        merged[0].cost,
        Some(config::Cost {
            input: 0.5,
            output: 1.5,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new()
        })
    );
}

#[test]
fn models_dev_provider_metadata_blocks_match_the_committed_provider_files() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/anthropic/providers/anthropic.json"
    ))
    .unwrap();
    let table = extensions::models_dev::meta_of(&table).unwrap();
    assert_eq!(table.source.as_deref(), Some("anthropic"));
    assert!(table.pins.contains_key("claude-fable-5"));

    let openrouter: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/openrouter/providers/openrouter.json"
    ))
    .unwrap();
    let databricks: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/databricks/providers/databricks.json"
    ))
    .unwrap();

    let openrouter = extensions::models_dev::meta_of(&openrouter).unwrap();
    assert!(openrouter.split_source);
    assert!(openrouter.source_aliases.is_empty());
    assert!(openrouter.pins.is_empty());

    let databricks = extensions::models_dev::meta_of(&databricks).unwrap();
    assert_eq!(databricks.source.as_deref(), Some("databricks"));
    assert!(databricks.strip_prefix.is_none());
    assert!(databricks.source_aliases.is_empty());
    assert!(databricks.pins.is_empty());
}

#[test]
fn models_dev_apply_returns_only_fresh_catalog_deprecated_references() {
    let setup = Setup::new();
    let mut data = provider("acme", &["retired", "active", "unknown"]);
    data["models_dev"] = json!({"source":"acme"});
    let source = setup.source("acme", &manifest("acme"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let config = config(&setup, &["model_lists.models_dev=true"]);
    let now = fakes::clock::FakeClock::new().wall();
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested(
            "acme",
            json!({"retired":{"status":"deprecated"},"active":{"status":"active"}}),
        ),
    )
    .unwrap();
    let mut providers = Providers::load_enabled(&setup.home(), &config).unwrap().0;

    let result = extensions::models_dev::apply(
        &setup.home(),
        true,
        Some(Duration::from_secs(60)),
        now,
        &mut providers,
    );

    assert_eq!(
        result.deprecated,
        ["acme/retired"].into_iter().map(str::to_owned).collect()
    );
    assert!(result.notices.is_empty());

    let disabled = extensions::models_dev::apply(&setup.home(), false, None, now, &mut providers);
    assert!(disabled.deprecated.is_empty());

    let file = config::models_dev_cache_file(&setup.home()).unwrap();
    for (age, expected) in [(59, true), (60, true), (61, false)] {
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(now - Duration::from_secs(age))
            .unwrap();
        let applied = extensions::models_dev::apply(
            &setup.home(),
            true,
            Some(Duration::from_secs(60)),
            now,
            &mut providers,
        );
        assert_eq!(
            applied.deprecated.contains("acme/retired"),
            expected,
            "age {age}"
        );
    }

    fakes::write_models_dev(&setup.home(), b"{").unwrap();
    let mut invalid_providers = Providers::load_enabled(&setup.home(), &config).unwrap().0;
    let invalid =
        extensions::models_dev::apply(&setup.home(), true, None, now, &mut invalid_providers);
    assert!(invalid.deprecated.is_empty());

    let file = config::models_dev_cache_file(&setup.home()).unwrap();
    std::fs::remove_file(file).unwrap();
    let mut missing_providers = Providers::load_enabled(&setup.home(), &config).unwrap().0;
    let missing =
        extensions::models_dev::apply(&setup.home(), true, None, now, &mut missing_providers);
    assert!(missing.deprecated.is_empty());
}

#[test]
fn models_dev_catalog_rewritten_after_provider_load_is_projected_for_application() {
    let setup = Setup::new();
    let mut data = provider("acme", &["m"]);
    data["models_dev"] = json!({"source": "acme"});
    data["models"][0]["name"] = json!("Package model");
    data["models"][0]["context_window"] = json!(4096);
    let source = setup.source("acme", &manifest("acme"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let enabled = config(&setup, &["model_lists.models_dev=true"]);
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("acme", json!({"m":{"name":"Initial catalog","limit":{"context":8192},"modalities":{"output":["text"]},"tool_call":true}})),
    )
    .unwrap();
    let (mut providers, notices) = Providers::load_repository(
        &setup.home(),
        &enabled,
        &extensions::RepositorySet::default(),
    )
    .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers.get("acme").unwrap().models[0].name.as_deref(),
        Some("Initial catalog")
    );

    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("acme", json!({"m":{"name":"Latest catalog","limit":{"context":16384},"status":"deprecated","modalities":{"output":["text"]},"tool_call":true}})),
    )
    .unwrap();
    let applied = extensions::models_dev::apply(
        &setup.home(),
        true,
        None,
        fakes::clock::FakeClock::new().wall(),
        &mut providers,
    );

    assert!(applied.notices.is_empty(), "{:?}", applied.notices);
    assert_eq!(
        applied.deprecated,
        ["acme/m"].into_iter().map(str::to_owned).collect()
    );
    let model = &providers.get("acme").unwrap().models[0];
    assert_eq!(model.name.as_deref(), Some("Latest catalog"));
    assert_eq!(model.context_window, Some(16384));
}

#[test]
fn provider_set_changes_invalidate_the_prepared_models_dev_projection() {
    let setup = Setup::new();
    let mut data = provider("acme", &["initial"]);
    data["models_dev"] = json!({"source": "acme"});
    let source = setup.source("acme", &manifest("acme"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("acme", json!({"initial":{"name":"Initial catalog","limit":{"context":8192}},"replacement":{"name":"Replacement catalog","limit":{"context":16384}}})),
    )
    .unwrap();
    let enabled = config(&setup, &["model_lists.models_dev=true"]);
    let (mut providers, notices) = Providers::load_repository(
        &setup.home(),
        &enabled,
        &extensions::RepositorySet::default(),
    )
    .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers.get("acme").unwrap().models[0].name.as_deref(),
        Some("Initial catalog")
    );

    let replacement = serde_json::from_value(json!([{
        "id": "replacement",
        "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:1/v1",
        "context_window": 1000
    }]))
    .unwrap();
    providers.set_models("acme", replacement);
    assert_eq!(providers.get("acme").unwrap().models[0].id, "replacement");
    assert_eq!(
        providers.get("acme").unwrap().models[0].name,
        None,
        "the changed provider set has not received catalog metadata yet"
    );

    let applied = extensions::models_dev::apply(
        &setup.home(),
        true,
        None,
        fakes::clock::FakeClock::new().wall(),
        &mut providers,
    );

    assert!(applied.notices.is_empty(), "{:?}", applied.notices);
    let model = &providers.get("acme").unwrap().models[0];
    assert_eq!(model.id, "replacement");
    assert_eq!(model.name.as_deref(), Some("Replacement catalog"));
    assert_eq!(model.context_window, Some(16384));
}

#[test]
fn applied_retain_listed_drops_only_catalog_deprecated_models() {
    let setup = Setup::new();
    let mut providers = installed(
        &setup,
        &[("acme", provider("acme", &["retired", "active"]))],
    );
    let applied = extensions::models_dev::Applied {
        notices: Vec::new(),
        deprecated: ["acme/retired".to_owned()].into_iter().collect(),
    };

    let notices = applied.retain_listed(&mut providers);

    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers
            .data("acme")
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["active"]
    );
}

#[test]
fn models_dev_deprecation_tracker_notices_once_per_session() {
    let tracker = extensions::models_dev::ModelDeprecations::new([
        "acme/old".to_owned(),
        "acme/older".to_owned(),
    ]);
    assert!(tracker.notice_for("acme/unknown").is_none());
    let first = tracker.notice_for("acme/old").unwrap();
    assert_eq!(first.code, ErrorCode::ModelDeprecated);
    assert!(first.message.contains("acme/old"));
    assert!(tracker.notice_for("acme/old").is_none());
    assert!(tracker.notice_for("acme/older").is_none());
    assert!(
        extensions::models_dev::ModelDeprecations::new(["acme/old".to_owned()])
            .notice_for("acme/old")
            .is_some()
    );
}

#[test]
fn models_dev_fills_vendor_context_before_load_admission() {
    let setup = Setup::new();
    let mut data = provider("acme", &["m"]);
    data["models"][0]["context_window"] = serde_json::Value::Null;
    data["models_dev"] = json!({"source": "acme", "pins": {}});
    let source = setup.source("acme", &manifest("acme"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("acme", json!({"m":{"limit":{"context":200}}})),
    )
    .unwrap();
    let configuration = config(&setup, &[]);

    let (providers, notices) = Providers::load_enabled(&setup.home(), &configuration).unwrap();

    assert!(
        notices
            .iter()
            .all(|notice| notice.code != ErrorCode::ModelInvalid)
    );
    assert_eq!(providers.get("acme").unwrap().models.len(), 1);
    assert_eq!(
        providers.get("acme").unwrap().models[0].context_window,
        Some(200)
    );
}

#[test]
fn models_dev_forced_refresh_skips_a_held_lock() {
    let setup = Setup::new();
    let home = setup.home();
    let path = config::models_dev_lock_file(&home).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let held = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .unwrap();
    held.try_lock().unwrap();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let recorded = std::sync::Arc::clone(&calls);
    let fetch: extensions::models_dev::Fetch = std::sync::Arc::new(move |_, writer| {
        recorded.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::io::Write::write_all(writer, br#"{"acme":{}}"#).map_err(|error| error.to_string())
    });

    fakes::within(
        "forced models.dev refresh skips held lock",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            extensions::models_dev::refresh_forced(
                &home,
                true,
                fakes::clock::FakeClock::new().wall(),
                &fetch,
            );
        },
    );

    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(held);
}

#[test]
fn models_dev_refresh_keeps_cache_and_cleans_temp_for_failed_or_invalid_fetches() {
    for (label, body, fail) in [
        ("partial", b"{\"acme\":".as_slice(), true),
        ("invalid", b"[]".as_slice(), false),
        ("trailing", b"{} trailing".as_slice(), false),
    ] {
        let setup = Setup::new();
        let home = setup.workspace().join(label);
        let original = fakes::models_dev_catalog::nested("old", json!({}));
        fakes::write_models_dev(&home, &original).unwrap();
        let response = body.to_vec();
        let fetch: extensions::models_dev::Fetch = std::sync::Arc::new(move |_, writer| {
            std::io::Write::write_all(writer, &response).map_err(|error| error.to_string())?;
            if fail {
                Err("injected partial response".to_owned())
            } else {
                Ok(())
            }
        });
        extensions::models_dev::refresh_forced(
            &home,
            true,
            fakes::clock::FakeClock::new().wall(),
            &fetch,
        );
        assert_eq!(
            config::read_models_dev(&home).unwrap(),
            Some(original.clone()),
            "{label}"
        );
        let cache = config::models_dev_cache_file(&home).unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(cache.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".models-dev-")
            })
            .collect();
        // `docs/state.md`, "Concurrent access": failed whole-file writes remove the temporary file.
        assert!(leftovers.is_empty(), "{label}: temporary files remain");
    }
}

#[test]
fn models_dev_forced_refresh_fetches_when_cache_is_missing() {
    let setup = Setup::new();
    let home = setup.home();
    let response = fakes::models_dev_catalog::nested("acme", json!({}));
    let expected = response.clone();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let recorded = std::sync::Arc::clone(&calls);
    let fetch: extensions::models_dev::Fetch = std::sync::Arc::new(move |_, writer| {
        recorded.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::io::Write::write_all(writer, &response).map_err(|error| error.to_string())
    });
    extensions::models_dev::refresh_forced(
        &home,
        true,
        fakes::clock::FakeClock::new().wall(),
        &fetch,
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(config::read_models_dev(&home).unwrap(), Some(expected));
}

#[test]
fn models_dev_fetch_reads_a_loopback_http_response() {
    use fakes::{ProviderServer, Response};

    let server = ProviderServer::start([Response::status(200, "{}")]).unwrap();
    let agent = ureq::Agent::new_with_defaults();
    let mut bytes = Vec::new();
    extensions::models_dev::fetch(&agent, &format!("{}/api.json", server.url()), &mut bytes)
        .unwrap();
    assert_eq!(bytes, b"{}");
}

#[test]
fn models_dev_refresh_and_spawn_run_when_due() {
    let setup = Setup::new();
    let home = setup.home();
    let now = fakes::clock::FakeClock::new().wall();
    let response = fakes::models_dev_catalog::nested("acme", json!({}));
    let expected = response.clone();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let recorded = std::sync::Arc::clone(&calls);
    let fetch: extensions::models_dev::Fetch = std::sync::Arc::new(move |_, writer| {
        recorded.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::io::Write::write_all(writer, &response).map_err(|error| error.to_string())
    });
    extensions::models_dev::refresh_if_due(&home, true, None, now, &fetch);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(config::read_models_dev(&home).unwrap(), Some(expected));

    let fresh_home = setup.workspace().join("second-home");
    let response = fakes::models_dev_catalog::nested("acme", json!({}));
    let expected = response.clone();
    let recorded = std::sync::Arc::clone(&calls);
    let fetch: extensions::models_dev::Fetch = std::sync::Arc::new(move |_, writer| {
        assert_eq!(std::thread::current().name(), Some("models.dev"));
        recorded.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::io::Write::write_all(writer, &response).map_err(|error| error.to_string())
    });
    let worker = extensions::models_dev::spawn_if_due(fresh_home.clone(), true, None, now, fetch)
        .expect("missing catalog is due");
    fakes::within(
        "models.dev refresh worker",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || worker.join().unwrap(),
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(
        config::read_models_dev(&fresh_home).unwrap(),
        Some(expected)
    );
}

#[test]
fn models_dev_fetch_decision_respects_switch_and_missing_cache() {
    let setup = Setup::new();
    let now = fakes::clock::FakeClock::new().wall();
    assert!(!extensions::models_dev::should_fetch(
        &setup.home(),
        false,
        Some(Duration::from_secs(60)),
        now
    ));
    assert!(extensions::models_dev::should_fetch(
        &setup.home(),
        true,
        Some(Duration::from_secs(60)),
        now
    ));
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested("fake", json!({})),
    )
    .unwrap();
    assert!(!extensions::models_dev::should_fetch(
        &setup.home(),
        true,
        Some(Duration::from_secs(60)),
        now
    ));
}

#[test]
fn switched_on_lists_presence_without_acquiring_or_losing_identity() {
    let setup = Setup::new();
    let configuration = config(&setup, &[]);
    let (empty, _) = Providers::load(&setup.home()).unwrap();
    assert!(empty.switched_on(&configuration).next().is_none());
    let providers = installed(
        &setup,
        &[("z", provider("z", &["m"])), ("a", provider("a", &["m"]))],
    );
    assert!(providers.switched_on(&configuration).next().is_none());
    config::store_credential(&setup.home(), "z", "work", &Secret::new("key".into())).unwrap();
    let configuration = config(&setup, &["providers.z.credential=default"]);
    assert_eq!(
        providers.switched_on(&configuration).collect::<Vec<_>>(),
        ["z"]
    );
    assert_eq!(providers.names().collect::<Vec<_>>(), ["a", "z"]);
    assert_eq!(providers.get("a").unwrap().models.len(), 1);
    assert_eq!(providers.get("z").unwrap().models.len(), 1);

    let marker = setup.workspace().join("credential-command-ran");
    write(
        &setup.home().join("config.json"),
        &json!({"providers": {"a": {"credentials": {"work": {
            "command": ["sh", "-c", format!("touch '{}'", marker.display())]
        }}}}})
        .to_string(),
    );
    let configuration = config(&setup, &[]);
    assert_eq!(
        providers.switched_on(&configuration).collect::<Vec<_>>(),
        ["a", "z"]
    );
    assert!(!marker.exists(), "listing must not acquire a credential");
    let mut scripted = providers.clone();
    scripted.add_scripted("scripted/replies.json");
    assert_eq!(
        scripted.switched_on(&configuration).collect::<Vec<_>>(),
        ["a", "scripted", "z"]
    );
    scripted.retain_credentialed(&configuration);
    assert!(scripted.resolve("scripted/replies.json").is_ok());
}

#[test]
fn presentation_filter_preserves_inventory_and_unfiltered_resolution() {
    let setup = Setup::new();
    let (empty, _) = Providers::load(&setup.home()).unwrap();
    assert!(!empty.has_installed_providers());
    let source = setup.source("acme", &manifest("acme"), &[provider("acme", &["m"])]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty());
    assert!(providers.has_installed_providers());
    assert_eq!(providers.resolve("acme/m").unwrap().reference(), "acme/m");
    let mut presentation = providers.clone();
    presentation.retain_credentialed(&config(&setup, &[]));
    assert!(presentation.has_installed_providers());
    assert!(presentation.get("acme").unwrap().models.is_empty());
    assert_eq!(providers.resolve("acme/m").unwrap().reference(), "acme/m");
}

#[test]
fn disabled_packages_keep_their_provider_data() {
    fakes::within(
        "Providers::load_enabled",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        || {
            let setup = Setup::new();
            let full = "github.com/aakshintala/fiber/providers/opencode";
            let source = setup.source(
                "opencode",
                &manifest(full),
                &[
                    provider("opencode-go", &["m"]),
                    provider("opencode-zen", &["m"]),
                ],
            );
            install(&setup.home(), &source, "0.1.0").unwrap();
            let other = setup.source("other", &manifest("other"), &[provider("other", &["m"])]);
            install(&setup.home(), &other, "0.1.0").unwrap();
            for name in ["opencode", full] {
                for enabled in [None, Some(true), Some(false)] {
                    let overrides =
                        enabled.map(|enabled| format!("extensions.\"{name}\".enabled={enabled}"));
                    let refs: Vec<&str> = overrides.iter().map(String::as_str).collect();
                    let configuration = config(&setup, &refs);
                    let (providers, notices) =
                        Providers::load_enabled(&setup.home(), &configuration).unwrap();
                    assert!(notices.is_empty(), "{notices:?}");
                    // Only the provider part ignores `enabled`: the data
                    // loads however the package is switched.
                    assert_eq!(
                        providers.names().collect::<Vec<_>>(),
                        ["opencode-go", "opencode-zen", "other"]
                    );
                    assert_eq!(providers.resolve("other/m").unwrap().reference(), "other/m");
                    let (inventory, notices) = Providers::load(&setup.home()).unwrap();
                    assert!(notices.is_empty());
                    assert_eq!(
                        inventory.names().collect::<Vec<_>>(),
                        ["opencode-go", "opencode-zen", "other"]
                    );
                }
            }
            write(
                &setup.home().join("config.json"),
                r#"{"extensions":{"opencode":{"enabled":false}}}"#,
            );
            write(
                &setup.home().join("projects/p/config.json"),
                r#"{"extensions":{"opencode":{"enabled":true}}}"#,
            );
            let configuration = config(&setup, &[]);
            let (providers, _) = Providers::load_enabled(&setup.home(), &configuration).unwrap();
            assert!(providers.resolve("opencode-go/m").is_ok());
            let other_config = config::Config::load(config::Sources {
                home: setup.home(),
                workspace: setup.workspace(),
                project: config::ProjectKey::new("elsewhere").unwrap(),
                overrides: vec![],
            })
            .unwrap();
            let (providers, _) = Providers::load_enabled(&setup.home(), &other_config).unwrap();
            assert_eq!(
                providers.names().collect::<Vec<_>>(),
                ["opencode-go", "opencode-zen", "other"]
            );
        },
    );
}

#[test]
fn disabled_packages_keep_provider_data_secrets_and_cached_models() {
    fakes::within(
        "Providers::load_enabled",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        || {
            let setup = Setup::new();
            let mut m = manifest("acme");
            m["secrets"] = json!(["acme-token"]);
            let source = setup.source("acme", &m, &[provider("p", &["m"])]);
            install(&setup.home(), &source, "0.1.0").unwrap();
            write_model_cache(&setup.home(), "p", &provider("p", &["cached"])["models"]).unwrap();
            let configuration = config(&setup, &["extensions.acme.enabled=false"]);
            let (providers, notices) =
                Providers::load_enabled(&setup.home(), &configuration).unwrap();
            assert!(notices.is_empty());
            assert_eq!(providers.names().collect::<Vec<_>>(), ["p"]);
            assert_eq!(providers.secrets().collect::<Vec<_>>(), ["acme-token"]);
            assert!(providers.resolve("p/cached").is_ok());
            write(
                &setup.home().join("extensions/acme/providers/p.json"),
                "not JSON",
            );
            assert!(Providers::load_enabled(&setup.home(), &configuration).is_err());
            assert!(Providers::load(&setup.home()).is_err());
        },
    );
}

#[test]
fn fresh_cache_is_used_before_loading_or_refreshing_provider_lua() {
    use std::sync::Arc;
    use std::time::Duration;
    let setup = Setup::new();
    let marker = setup.workspace().join("provider-loaded");
    let manifest = declared_manifest("fiber.test/lazy", json!({"p":["http://127.0.0.1:1/v1"]}));
    let source = setup.source("lazy", &manifest, &[provider("p", &["cached"])]);
    write(
        &source.join("providers/p.lua"),
        &format!(
            "host.fs.write({:?}, 'x')\n fiber.provider('p', {{ models={{timeout=100, run=function() return {{}} end}}, credential={{timeout=100, run=function() return {{token='t', expires_at=1893456000}} end}} }})",
            marker.display().to_string(),
        ),
    );
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (mut providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty());
    write_model_cache(&setup.home(), "p", &provider("p", &["cached"])["models"]).unwrap();
    let wall = fakes::clock::FakeClock::new().wall();
    set_cache_mtime(&setup.home(), "p", wall);
    set_source_mtime(
        &setup
            .home()
            .join("extensions")
            .join(config::dir_name("fiber.test/lazy")),
        wall - std::time::Duration::from_secs(1),
    );
    let configuration = config(&setup, &[]);
    let session = extensions::SessionExtensions::load(
        &setup.home(),
        &configuration,
        fakes::clock::FakeClock::new(),
        Arc::new(NoLock),
        None,
    );
    let lua = Arc::clone(&session.lua_providers()[0].1);
    let (tx, rx) = std::sync::mpsc::channel();
    let cache_marker = marker.clone();
    let home = setup.home();
    std::thread::spawn(move || {
        assert!(
            providers
                .add_session(
                    &session,
                    &configuration,
                    &|_, _| unreachable!("no credential source runs"),
                    &|_| None
                )
                .is_empty()
        );
        assert!(
            !cache_marker.exists(),
            "cached models must not inspect callbacks"
        );
        assert!(
            extensions::refresh_lists(
                &[Arc::clone(&lua)],
                &providers,
                &configuration,
                Some(Duration::from_secs(60)),
                &|_, _| unreachable!("no credential source runs"),
                &|_| None
            )
            .is_empty()
        );
        assert!(
            lua.refresh(Some(Duration::from_secs(60)), ModelsArg::default())
                .is_none()
        );
        tx.send(providers.resolve("p/cached").unwrap().reference())
            .unwrap();
        drop(home);
    });
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN).recv_or_fail(&rx, "fresh model cache"),
        "p/cached"
    );
    assert!(!marker.exists());
}

/// Installs the data files under the manifest name `ext`: the data
/// provider keeps its own name, while admission checks the extension's.
fn installed_ext(setup: &Setup, dir: &str, ext: &str, datas: &[serde_json::Value]) -> Providers {
    let source = setup.source(dir, &manifest(ext), datas);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    providers
}

fn installed(setup: &Setup, extensions: &[(&str, serde_json::Value)]) -> Providers {
    for (name, data) in extensions {
        let source = setup.source(name, &manifest(name), std::slice::from_ref(data));
        install(&setup.home(), &source, "0.1.0").unwrap();
    }
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    providers
}

#[test]
fn an_exact_reference_resolves_even_when_its_id_holds_colons() {
    let setup = Setup::new();
    let providers = installed(
        &setup,
        &[(
            "openrouter",
            provider("openrouter", &["anthropic/claude:high", "anthropic/claude"]),
        )],
    );
    let exact = providers
        .resolve("openrouter/anthropic/claude:high")
        .unwrap();
    assert_eq!(exact.reference(), "openrouter/anthropic/claude:high");
    assert_eq!(exact.thinking, None);
    assert_eq!(exact.provider.name, "openrouter");
    assert_eq!(exact.model.id, "anthropic/claude:high");
}

#[test]
fn a_thinking_suffix_is_stripped_when_the_exact_string_matches_nothing() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("openai", provider("openai", &["gpt-5.6"]))]);
    for level in contract::ThinkingLevel::ALL.map(contract::ThinkingLevel::as_str) {
        let model = providers
            .resolve(&format!("openai/gpt-5.6:{level}"))
            .unwrap();
        assert_eq!(model.reference(), "openai/gpt-5.6");
        assert_eq!(model.thinking.map(|l| l.as_str()), Some(level));
    }
    let err = providers.resolve("openai/gpt-5.6:extreme").unwrap_err();
    assert!(matches!(err, Error::UnknownModel { .. }), "{err:?}");
}

#[test]
fn an_unknown_model_message_says_to_run_fiber_models() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("openai", provider("openai", &["gpt-5.6"]))]);
    let err = providers.resolve("openai/nope").unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("openai") && message.contains("nope"),
        "{message}"
    );
    assert!(message.contains("fiber models"), "{message}");
}

#[test]
fn a_bare_id_resolves_when_exactly_one_provider_has_it() {
    let setup = Setup::new();
    let providers = installed(
        &setup,
        &[
            ("openai", provider("openai", &["gpt-5.6"])),
            ("opencode", provider("opencode", &["glm-5"])),
        ],
    );
    let model = providers.resolve("gpt-5.6").unwrap();
    assert_eq!(model.reference(), "openai/gpt-5.6");
    let model = providers.resolve("glm-5:low").unwrap();
    assert_eq!(model.reference(), "opencode/glm-5");
    assert_eq!(model.thinking, Some(contract::ThinkingLevel::Low));
}

#[test]
fn a_bare_id_two_providers_have_is_an_error_listing_both() {
    let setup = Setup::new();
    let providers = installed(
        &setup,
        &[
            ("databricks", provider("databricks", &["claude-opus-5"])),
            ("muse", provider("muse", &["claude-opus-5"])),
        ],
    );
    let err = providers.resolve("claude-opus-5").unwrap_err();
    let Error::Ambiguous { matches, .. } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(matches, &["databricks/claude-opus-5", "muse/claude-opus-5"]);
    let message = err.to_string();
    assert!(message.contains("databricks/claude-opus-5") && message.contains("muse/claude-opus-5"));
    assert_eq!(err.code(), ErrorCode::ModelAmbiguous);
}

#[test]
fn a_provider_that_is_not_installed_is_extension_missing() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("openai", provider("openai", &["gpt-5.6"]))]);
    for typed in ["openrouter/x", "openrouter/x:high"] {
        let err = providers.resolve(typed).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ExtensionMissing, "{typed}: {err:?}");
    }
    let err = providers.resolve("nobody-has-this").unwrap_err();
    assert_eq!(err.code(), ErrorCode::NoModel, "{err:?}");
    assert_eq!(
        err.to_string(),
        "No installed model matches `nobody-has-this`. Run `fiber models` to list them."
    );
    let err = providers.resolve("openai/gpt-4").unwrap_err();
    assert!(matches!(err, Error::UnknownModel { .. }), "{err:?}");
    let (empty, _) = Providers::load(&setup.home().join("nowhere")).unwrap();
    let err = empty.resolve("openai/gpt-5.6").unwrap_err();
    assert_eq!(err.code(), ErrorCode::ExtensionMissing);
}

#[test]
fn the_model_is_chosen_per_run_first_then_recorded_then_configuration() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("openai", provider("openai", &["a", "b", "c"]))]);
    write(
        &setup.home().join("config.json"),
        r#"{"model": "openai/a"}"#,
    );
    let global = config(&setup, &[]);
    let flag = config(&setup, &["model=openai/b"]);
    assert_eq!(
        providers.choose(None, &global).unwrap().reference(),
        "openai/a"
    );
    assert_eq!(
        providers.choose(None, &flag).unwrap().reference(),
        "openai/b"
    );
    assert_eq!(
        providers
            .choose(Some("openai/c"), &flag)
            .unwrap()
            .reference(),
        "openai/b"
    );
    assert_eq!(
        providers
            .choose(Some("openai/c"), &global)
            .unwrap()
            .reference(),
        "openai/c"
    );
}

#[test]
fn a_persistent_default_does_not_beat_the_recorded_model() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("openai", provider("openai", &["a", "b", "c"]))]);
    write(
        &setup.home().join("config.json"),
        r#"{"model": "openai/a"}"#,
    );
    let global = config(&setup, &[]);
    assert_eq!(
        providers
            .choose(Some("openai/c"), &global)
            .unwrap()
            .reference(),
        "openai/c"
    );
}

#[test]
fn nothing_choosing_a_model_is_no_model() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("openai", provider("openai", &["a"]))]);
    let err = providers.choose(None, &config(&setup, &[])).unwrap_err();
    assert!(matches!(err, Error::NoModel), "{err:?}");
    assert_eq!(err.code(), ErrorCode::NoModel);
}

#[test]
fn an_installed_provider_is_reached_with_its_credential() {
    let setup = Setup::new();
    let mut data = provider("acme", &["m1"]);
    data["credential"] = json!({ "command": ["printf", "key-from-command\n"] });
    data["headers"] = json!({ "x-client": "fiber" });
    let providers = installed(&setup, &[("acme", data)]);
    let config = config(&setup, &["model=acme/m1"]);
    let model = providers.choose(None, &config).unwrap();
    assert_eq!(model.provider.headers["x-client"], "fiber");
    assert_eq!(model.model.base_url, "http://127.0.0.1:1/v1");
    let key = config
        .credentials()
        .credential_with(model.provider, "default", &fakes::children::grouped_output)
        .map(|read| read.secret)
        .unwrap();
    assert_eq!(key.expose(), "key-from-command");
}

#[test]
fn a_run_whose_provider_has_no_credential_is_credential_missing() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("acme", provider("acme", &["m1"]))]);
    let config = config(&setup, &["model=acme/m1"]);
    let model = providers.choose(None, &config).unwrap();
    let err = config
        .credentials()
        .credential_with(model.provider, "default", &fakes::children::grouped_output)
        .map(|read| read.secret)
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::CredentialMissing);
}

#[test]
fn an_extension_for_another_api_is_left_out_with_a_notice() {
    let setup = Setup::new();
    installed(&setup, &[("openai", provider("openai", &["a"]))]);
    let mut other = manifest("acme");
    other["api"] = json!(2);
    let dir = setup.home().join("extensions/acme");
    write(&dir.join("extension.json"), &other.to_string());
    write(
        &dir.join("providers/acme.json"),
        &provider("acme", &["m1"]).to_string(),
    );
    write_record(&dir);
    write(
        &setup.home().join("extensions/.acme.1.new/extension.json"),
        "not json",
    );
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionIncompatible);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    assert!(
        notices[0].message.contains("API 2"),
        "{}",
        notices[0].message
    );
    assert!(providers.resolve("acme/m1").is_err());
    assert!(providers.resolve("openai/a").is_ok());
}

#[test]
fn an_extensions_directory_that_cannot_be_listed_is_io_failed() {
    let setup = Setup::new();
    write(&setup.home().join("extensions"), "not a directory");
    let err = Providers::load(&setup.home()).unwrap_err();
    assert_eq!(err.code(), ErrorCode::IoFailed);
}

#[test]
fn the_installed_providers_are_listed_by_name_and_looked_up() {
    let setup = Setup::new();
    let providers = installed(
        &setup,
        &[
            ("zed", provider("zed", &["a"])),
            ("alpha", provider("alpha", &["b"])),
        ],
    );
    assert_eq!(providers.names().collect::<Vec<_>>(), ["alpha", "zed"]);
    assert_eq!(providers.get("zed").unwrap().name, "zed");
    assert!(providers.get("nobody").is_none());
    assert_eq!(Providers::default().names().count(), 0);
}

#[test]
fn a_model_whose_web_search_its_protocol_does_not_read_is_left_out() {
    let setup = Setup::new();
    let data = serde_json::json!({
        "name": "acme",
        "models": [
            {"id": "good", "protocol": "anthropic-messages",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000, "web_search": "web_search_20250305"},
            {"id": "plain", "protocol": "anthropic-messages",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000},
            {"id": "bad", "protocol": "anthropic-messages",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000, "web_search": "web_search_20260209"},
            {"id": "wrong", "protocol": "openai-responses",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000, "web_search": "web_search_20250305"},
            {"id": "hosted", "protocol": "openai-responses",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000, "web_search": "web_search"},
        ]
    });
    let source = setup.source("acme", &manifest("acme"), std::slice::from_ref(&data));
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(providers.resolve("acme/good").is_ok());
    assert!(providers.resolve("acme/plain").is_ok());
    assert!(providers.resolve("acme/hosted").is_ok());
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    assert!(matches!(
        providers.resolve("acme/wrong").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    for expected in [
        "acme/bad",
        "web_search_20260209",
        "acme/wrong",
        "web_search_20250305",
    ] {
        assert!(
            notices[0].message.contains(expected),
            "{}",
            notices[0].message
        );
    }
}

fn reserved_case(protocol: &str, reserved: &[&str]) {
    let setup = Setup::new();
    let mut models = Vec::new();
    for field in reserved {
        models.push(json!({
            "id": format!("bad-{field}"),
            "protocol": protocol,
            "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
            "extra_body": { (*field): 1 }
        }));
    }
    models.push(json!({
        "id": "ok", "protocol": protocol,
        "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
        "extra_body": { "max_tokens": 1 }
    }));
    let data = json!({ "name": "acme", "models": models });
    let source = setup.source("acme", &manifest("acme"), std::slice::from_ref(&data));
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(providers.resolve("acme/ok").is_ok());
    for field in reserved {
        let id = format!("acme/bad-{field}");
        assert!(
            matches!(
                providers.resolve(&id).unwrap_err(),
                Error::UnknownModel { .. }
            ),
            "{id}"
        );
    }
    assert_eq!(notices.len(), 1, "{notices:?}"); // `docs/errors.md`, "Registry"
    assert!(
        notices
            .iter()
            .all(|notice| notice.code == ErrorCode::ModelInvalid),
        "{notices:?}"
    );
    assert!(
        notices
            .iter()
            .all(|notice| notice.extension.as_deref() == Some("acme")),
        "{notices:?}"
    );
    for field in reserved {
        assert!(
            notices
                .iter()
                .any(|notice| notice.message.contains(&format!("acme/bad-{field}"))),
            "{notices:?}"
        );
        assert!(
            notices
                .iter()
                .any(|notice| notice.message.contains(&format!("`{field}`"))),
            "{notices:?}"
        );
    }
}

#[test]
fn anthropic_reserved_extra_body_fields_leave_the_model_out() {
    reserved_case(
        "anthropic-messages",
        &[
            "model",
            "system",
            "messages",
            "tools",
            "tool_choice",
            "stream",
        ],
    );
}

#[test]
fn extra_body_matching_is_exact_and_top_level_only() {
    let setup = Setup::new();
    let data = json!({
        "name": "acme",
        "models": [{
            "id": "ok", "protocol": "google-generative-ai",
            "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
            "extra_body": {
                "Tools": [],
                "generationConfig": { "tools": 1 }
            }
        }]
    });
    let source = setup.source("acme", &manifest("acme"), std::slice::from_ref(&data));
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(providers.resolve("acme/ok").is_ok());
    assert!(notices.is_empty(), "{notices:?}");
}

#[test]
fn a_model_with_two_reserved_fields_and_an_unread_search_gets_one_counted_notice() {
    let setup = Setup::new();
    let data = json!({
        "name": "acme",
        "models": [{
            "id": "bad", "protocol": "anthropic-messages",
            "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
            "web_search": "web_search_20260209",
            "extra_body": { "tools": 1, "system": 1 }
        }]
    });
    let source = setup.source("acme", &manifest("acme"), std::slice::from_ref(&data));
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    assert_eq!(notices.len(), 1, "{notices:?}"); // `docs/errors.md`, "Registry"
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    for expected in ["acme/bad", "web_search_20260209", "`system`", "`tools`"] {
        assert!(
            notices[0].message.contains(expected),
            "{}",
            notices[0].message
        );
    }
}

#[test]
fn a_cached_list_replaces_the_data_files_models() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("acme", provider("acme", &["a"]))]);
    assert!(providers.resolve("acme/a").is_ok());
    write_model_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "b", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}]),
    )
    .unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.resolve("acme/b").is_ok());
    assert!(matches!(
        providers.resolve("acme/a").unwrap_err(),
        Error::UnknownModel { .. }
    ));
}

#[test]
fn without_a_cache_the_data_files_models_stand() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("acme", provider("acme", &["a"]))]);
    assert!(providers.resolve("acme/a").is_ok());
    assert!(matches!(
        providers.resolve("acme/b").unwrap_err(),
        Error::UnknownModel { .. }
    ));
}

#[test]
fn a_cache_that_is_not_a_list_leaves_the_data_files_models() {
    let setup = Setup::new();
    installed(&setup, &[("acme", provider("acme", &["a"]))]);
    write_model_cache(&setup.home(), "acme", &json!({})).unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.resolve("acme/a").is_ok());
}

#[test]
fn a_cached_invalid_model_is_left_out_with_a_notice() {
    let setup = Setup::new();
    installed(&setup, &[("acme", provider("acme", &["a"]))]);
    write_model_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "bad", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
                 "extra_body": { "tools": 1 }}]),
    )
    .unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    // The load reports one counted `model_invalid` notice per discovery pass
    // (`docs/model-routing.md`, "Model discovery").
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
}

#[test]
fn a_warm_cache_names_an_invalid_model_once() {
    let setup = Setup::new();
    let mut generated = provider("acme", &["bad"]);
    generated["models"][0]["context_window"] = serde_json::Value::Null;
    let source = setup.source("acme", &manifest("acme-ext"), &[generated]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    write_model_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "bad", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:1/v1", "context_window": null}]),
    )
    .unwrap();
    let (mut providers, load_notices) = Providers::load(&setup.home()).unwrap();
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    let load_invalid: Vec<_> = load_notices
        .iter()
        .filter(|notice| notice.code == ErrorCode::ModelInvalid)
        .collect();
    assert_eq!(load_invalid.len(), 1, "{load_notices:?}");
    assert!(load_invalid[0].message.contains("context_window"));
    // The same cached list feeds admission in `add_lua`: the cache
    // serves, so the Lua body never runs, and the load-emitted
    // identity stays suppressed there.
    let lua = lua_acme(&setup, "ext", "error(\"must not run\")");
    let lua_notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    let lua_invalid: Vec<_> = lua_notices
        .iter()
        .filter(|notice| notice.code == ErrorCode::ModelInvalid)
        .collect();
    assert_eq!(load_invalid.len(), 1, "{load_notices:?}");
    assert!(load_invalid[0].message.contains("context_window"));
    assert!(lua_invalid.is_empty(), "{lua_notices:?}");
}

#[test]
fn a_disabled_process_package_warm_cache_names_an_invalid_model_once() {
    fakes::within(
        "Providers::load_enabled",
        Deadline::after(MUST_SUCCEED_WITHIN),
        || {
            let setup = Setup::new();
            // A disabled process package: its provider data still loads,
            // but no `add_lua` ever follows, so the load's notice is the
            // only one. The load reports one counted `model_invalid` notice
            // per discovery pass (`docs/model-routing.md`, "Model discovery").
            let mut m = manifest("acme");
            m["process"] = json!({"program": "run", "exit_timeout_ms": 0});
            let mut generated = provider("acme", &["bad"]);
            generated["models"][0]["context_window"] = serde_json::Value::Null;
            let source = setup.source("acme", &m, &[generated]);
            install(&setup.home(), &source, "0.1.0").unwrap();
            write_model_cache(
                &setup.home(),
                "acme",
                &json!([{"id": "bad", "protocol": "openai-responses",
                         "base_url": "http://127.0.0.1:1/v1", "context_window": null}]),
            )
            .unwrap();
            let configuration = config(&setup, &["extensions.acme.enabled=false"]);
            let (providers, notices) =
                Providers::load_enabled(&setup.home(), &configuration).unwrap();
            assert!(matches!(
                providers.resolve("acme/bad").unwrap_err(),
                Error::UnknownModel { .. }
            ));
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
            assert!(notices[0].message.contains("context_window"));
        },
    );
}

#[test]
fn add_lua_suppresses_only_the_invalid_the_load_reported() {
    let setup = Setup::new();
    // Static data with one invalid model: the load emits its notice and
    // records its identity. A later admission reports only invalid the
    // load did not report (`docs/model-routing.md`, "Model discovery").
    let data = json!({ "name": "acme", "credential": { "env": "FIBER_TEST_UNSET_KEY" }, "models": [
        {"id": "bad", "protocol": "openai-responses",
         "base_url": "http://127.0.0.1:1/v1"},
        {"id": "ok", "protocol": "openai-responses",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000},
    ]});
    let source = setup.source("acme", &manifest("acme"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (mut providers, load_notices) = Providers::load(&setup.home()).unwrap();
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    assert_eq!(load_notices.len(), 1, "{load_notices:?}");
    assert_eq!(load_notices[0].code, ErrorCode::ModelInvalid);
    // `models()` re-reports the load's invalid beside a second; one counted notice names both.
    let lua = lua_acme(
        &setup,
        "ext",
        &[
            "{ { id = \"bad\", protocol = \"openai-responses\", \
             base_url = \"http://127.0.0.1:1/v1\" }, ",
            "{ id = \"bad2\", protocol = \"openai-responses\", \
             base_url = \"http://127.0.0.1:1/v1\", context_window = 1000, extra_body = { tools = 1 } }, ",
            "{ id = \"ok\", protocol = \"openai-responses\", \
             base_url = \"http://127.0.0.1:1/v1\", context_window = 1000 } }",
        ]
        .concat(),
    );
    let lua_notices = providers.add_lua(
        "acme",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(providers.resolve("acme/ok").is_ok());
    assert!(matches!(
        providers.resolve("acme/bad2").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    let lua_invalid: Vec<_> = lua_notices
        .iter()
        .filter(|notice| notice.code == ErrorCode::ModelInvalid)
        .collect();
    assert_eq!(lua_invalid.len(), 1, "{lua_notices:?}");
    assert!(
        lua_invalid[0].message.contains("2 invalid models"),
        "{}",
        lua_invalid[0].message
    );
    for expected in ["acme/bad", "context_window", "acme/bad2", "`tools`"] {
        assert!(
            lua_invalid[0].message.contains(expected),
            "{}",
            lua_invalid[0].message
        );
    }
    assert_ne!(lua_invalid[0].message, load_notices[0].message);
}

#[test]
fn a_disabled_process_package_warm_cache_names_an_omission_once() {
    fakes::within(
        "Providers::load_enabled",
        Deadline::after(MUST_SUCCEED_WITHIN),
        || {
            let setup = Setup::new();
            let mut m = manifest("acme");
            m["process"] = json!({"program": "run", "exit_timeout_ms": 0});
            let source = setup.source("acme", &m, &[provider("acme", &["a"])]);
            install(&setup.home(), &source, "0.1.0").unwrap();
            write_model_cache(
                &setup.home(),
                "acme",
                &json!([{
                    "id": "gone", "protocol": "openai-responses",
                    "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
                    "omit_reason": "no serving endpoint with a matching name"
                }]),
            )
            .unwrap();
            config::store_credential(&setup.home(), "acme", "default", &Secret::new("key".into()))
                .unwrap();
            let configuration = config(&setup, &["extensions.acme.enabled=false"]);
            let (providers, notices) =
                Providers::load_enabled(&setup.home(), &configuration).unwrap();
            assert!(providers.resolve("acme/gone").is_err());
            // The load reports each marked entry (`docs/model-routing.md`, "Model discovery").
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert_eq!(notices[0].code, ErrorCode::ModelOmitted);
            assert_eq!(notices[0].extension.as_deref(), Some("acme"));
            assert_eq!(
                notices[0].message,
                "The model `acme/gone` was left out of the model list: no serving endpoint with a matching name."
            );
        },
    );
}

#[test]
fn credential_controls_static_and_cached_omission_notices_and_later_admission() {
    for cached in [false, true] {
        let setup = Setup::new();
        let marked = json!({"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"no endpoint"});
        let mut data = provider("acme", &[]);
        if !cached {
            data["models"] = json!([marked.clone()]);
        }
        let source = setup.source("acme", &manifest("acme"), &[data]);
        install(&setup.home(), &source, "0.1.0").unwrap();
        if cached {
            write_model_cache(&setup.home(), "acme", &json!([marked.clone()])).unwrap();
        }
        let configuration = config(&setup, &[]);
        let (mut providers, notices) =
            Providers::load_enabled(&setup.home(), &configuration).unwrap();
        assert!(!notices.iter().any(|n| n.code == ErrorCode::ModelOmitted));
        assert!(providers.resolve("acme/gone").is_err());
        config::store_credential(&setup.home(), "acme", "default", &Secret::new("key".into()))
            .unwrap();
        let notices = providers.set_models("acme", vec![serde_json::from_value(marked).unwrap()]);
        assert_eq!(
            notices
                .iter()
                .filter(|n| n.code == ErrorCode::ModelOmitted)
                .count(),
            1
        );
        let (_, notices) = Providers::load_enabled(&setup.home(), &configuration).unwrap();
        assert_eq!(
            notices
                .iter()
                .filter(|n| n.code == ErrorCode::ModelOmitted)
                .count(),
            1
        );
    }
}

#[test]
fn lua_warm_cache_omission_requires_a_credential() {
    let setup = Setup::new();
    let source = setup.source("acme", &manifest("acme-ext"), &[provider("acme", &[])]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let marked = json!({"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"no endpoint"});
    write_model_cache(&setup.home(), "acme", &json!([marked])).unwrap();
    let configuration = config(&setup, &[]);
    let (mut providers, notices) = Providers::load_enabled(&setup.home(), &configuration).unwrap();
    assert!(!notices.iter().any(|n| n.code == ErrorCode::ModelOmitted));
    let lua = lua_acme(&setup, "ext", "error(\"must not run\")");
    config::delete_credential(&setup.home(), "acme", "default").unwrap();
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &configuration,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(!notices.iter().any(|n| n.code == ErrorCode::ModelOmitted));
    assert!(providers.resolve("acme/gone").is_err());
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("key".into())).unwrap();
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &configuration,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(
        notices
            .iter()
            .filter(|n| n.code == ErrorCode::ModelOmitted)
            .count(),
        1
    );
}

#[test]
fn a_warm_cache_names_an_omission_once() {
    let setup = Setup::new();
    let source = setup.source("acme", &manifest("acme-ext"), &[provider("acme", &["ok"])]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let marked = json!({"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"first reason"});
    write_model_cache(&setup.home(), "acme", &json!([marked, {"id":"ok", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}])).unwrap();
    let (mut providers, load_notices) = Providers::load(&setup.home()).unwrap();
    let lua = lua_acme(&setup, "ext", "error(\"must not run\")");
    let lua_notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    let load_omitted: Vec<_> = load_notices
        .iter()
        .filter(|n| n.code == ErrorCode::ModelOmitted)
        .collect();
    let lua_omitted: Vec<_> = lua_notices
        .iter()
        .filter(|n| n.code == ErrorCode::ModelOmitted)
        .collect();
    // The same marked entry is reported once across load and admission (`docs/model-routing.md`, "Model discovery").
    assert_eq!(load_omitted.len(), 1);
    assert_eq!(lua_omitted.len(), 0);
    assert_eq!(load_omitted[0].extension.as_deref(), Some("acme-ext"));
    assert_eq!(
        load_omitted[0].message,
        "The model `acme/gone` was left out of the model list: first reason."
    );
    assert!(providers.resolve("acme/ok").is_ok());
}

#[test]
fn add_lua_suppresses_only_the_omissions_the_load_reported() {
    let setup = Setup::new();
    let mut data = provider("acme", &["ok"]);
    data["models"].as_array_mut().unwrap().push(json!({"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"first reason"}));
    let source = setup.source("acme", &manifest("acme"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (mut providers, load_notices) = Providers::load(&setup.home()).unwrap();
    let lua = lua_acme(
        &setup,
        "ext",
        "{ {id='gone', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000, omit_reason='first reason'}, {id='gone2', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000, omit_reason='second reason'}, {id='ok', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000} }",
    );
    let notices = providers.add_lua(
        "acme",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    let omitted: Vec<_> = notices
        .iter()
        .filter(|n| n.code == ErrorCode::ModelOmitted)
        .collect();
    // A later admission reports only unseen omission identities (`docs/model-routing.md`, "Model discovery").
    assert_eq!(omitted.len(), 1, "{notices:?}");
    assert_eq!(
        omitted[0].message,
        "The model `acme/gone2` was left out of the model list: second reason."
    );
    assert_ne!(omitted[0].message, load_notices[0].message);
    assert!(providers.resolve("acme/ok").is_ok());
}

#[test]
fn add_lua_emits_omissions_beyond_the_load_count() {
    let setup = Setup::new();
    let source = setup.source("acme", &manifest("acme-ext"), &[provider("acme", &["ok"])]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let gone = json!({"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"first reason"});
    write_model_cache(&setup.home(), "acme", &json!([gone, {"id":"ok", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}])).unwrap();
    let (mut providers, load_notices) = Providers::load(&setup.home()).unwrap();
    let cache = config::model_cache_file(&setup.home(), "acme").unwrap();
    std::fs::remove_file(cache).unwrap();
    let lua = lua_acme(
        &setup,
        "ext",
        "{ {id='gone', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000, omit_reason='first reason'}, {id='gone', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000, omit_reason='first reason'}, {id='ok', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000} }",
    );
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    let load_count = load_notices
        .iter()
        .filter(|n| n.code == ErrorCode::ModelOmitted)
        .count();
    let new: Vec<_> = notices
        .iter()
        .filter(|n| n.code == ErrorCode::ModelOmitted)
        .collect();
    // A later admission emits only the excess over the recorded count (`docs/model-routing.md`, "Model discovery").
    assert_eq!(load_count, 1);
    assert_eq!(new.len(), 1, "{notices:?}");
    assert_eq!(
        new[0].message,
        load_notices
            .iter()
            .find(|n| n.code == ErrorCode::ModelOmitted)
            .unwrap()
            .message
    );
    assert!(providers.resolve("acme/ok").is_ok());
}

#[test]
fn set_models_suppresses_the_omissions_the_load_reported() {
    let setup = Setup::new();
    let source = setup.source("acme", &manifest("acme-ext"), &[provider("acme", &["ok"])]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let gone = json!({"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"first reason"});
    write_model_cache(&setup.home(), "acme", &json!([gone, {"id":"ok", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}])).unwrap();
    let (mut providers, load_notices) = Providers::load(&setup.home()).unwrap();
    let models: Vec<ModelData> = serde_json::from_value(json!([{"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"first reason"}, {"id":"ok", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}])).unwrap();
    let notices = providers.set_models("acme", models);
    // A joined refresh does not repeat the load's omission (`docs/model-routing.md`, "Model discovery").
    assert_eq!(
        load_notices
            .iter()
            .filter(|n| n.code == ErrorCode::ModelOmitted)
            .count(),
        1
    );
    assert_eq!(
        notices
            .iter()
            .filter(|n| n.code == ErrorCode::ModelOmitted)
            .count(),
        0,
        "{notices:?}"
    );
    assert!(providers.resolve("acme/ok").is_ok());
}

#[test]
fn refresh_without_cache_reports_an_omission_once() {
    let setup = Setup::new();
    let source = setup.source("acme", &manifest("acme"), &[provider("acme", &["ok"])]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (mut providers, load_notices) = Providers::load(&setup.home()).unwrap();
    let lua = lua_acme(
        &setup,
        "ext",
        "{ {id='gone', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000, omit_reason='first reason'}, {id='ok', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000} }",
    );
    let first = providers.add_lua(
        "acme",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    let models: Vec<ModelData> = serde_json::from_value(json!([{"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"first reason"}, {"id":"ok", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}])).unwrap();
    let second = providers.set_models("acme", models);
    // Re-admission on the same registry converges on one notice (`docs/model-routing.md`, "Model discovery").
    assert!(
        load_notices
            .iter()
            .all(|n| n.code != ErrorCode::ModelOmitted)
    );
    assert_eq!(
        first
            .iter()
            .filter(|n| n.code == ErrorCode::ModelOmitted)
            .count(),
        1
    );
    assert_eq!(
        second
            .iter()
            .filter(|n| n.code == ErrorCode::ModelOmitted)
            .count(),
        0
    );
    assert!(providers.resolve("acme/ok").is_ok());
}

#[test]
fn counted_model_invalid_reports_each_rejected_model_and_reason() {
    let list = json!([
        {"id": "web", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "web_search": "unsupported"},
        {"id": "extra", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "extra_body": {"tools": 1}},
        {"id": "thinking", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "thinking_levels": ["low"], "thinking_default": "high"},
        {"id": "multi", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 0,
         "extra_body": {"tools": 1}},
        {"id": "ok", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}
    ]);
    let mut models: Vec<ModelData> = serde_json::from_value(list).unwrap();
    let notices = leave_out_invalid("acme", "acme", &mut models);

    assert_eq!(
        models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["ok"]
    );
    assert_eq!(notices.len(), 1, "{notices:?}"); // `docs/errors.md`, "Registry"
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    let message = &notices[0].message;
    assert!(message.contains("4 invalid models"), "{message}");
    for expected in [
        "acme/web",
        "names `unsupported` as its `web_search` type, which its protocol does not read.",
        "acme/extra",
        "names `tools` in its `extra_body`, a field Fiber builds itself.",
        "acme/thinking",
        "names `high` as its `thinking_default`, which is not among its `thinking_levels`.",
        "acme/multi",
        "declares no `context_window`.",
    ] {
        assert!(
            message.contains(expected),
            "missing {expected:?}: {message}"
        );
    }
}

#[test]
fn repeated_set_models_suppresses_the_counted_invalid_notice() {
    let mut providers = Providers::default();
    let invalid: Vec<ModelData> = serde_json::from_value(json!([
        {"id": "bad-a", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 0},
        {"id": "bad-b", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 0}
    ]))
    .unwrap();

    let first = providers.set_models("acme", invalid.clone());
    let second = providers.set_models("acme", invalid);

    assert_eq!(first.len(), 1, "{first:?}"); // `docs/errors.md`, "Registry"
    assert_eq!(first[0].code, ErrorCode::ModelInvalid);
    assert!(
        first[0].message.contains("2 invalid models"),
        "{}",
        first[0].message
    );
    assert!(
        first[0].message.contains("acme/bad-a"),
        "{}",
        first[0].message
    );
    assert!(
        first[0].message.contains("acme/bad-b"),
        "{}",
        first[0].message
    );
    assert!(second.is_empty(), "{second:?}");
}

#[test]
fn leave_out_invalid_filters_a_model_list_like_models_returns() {
    let list = json!([
        {"id": "bad", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000, "extra_body": { "tools": 1 }},
        {"id": "ok", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000, "extra_body": { "max_tokens": 1 }}
    ]);
    let mut models: Vec<ModelData> = serde_json::from_value(list).unwrap();
    let notices = leave_out_invalid("acme", "acme", &mut models);
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["ok"]
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    let message = &notices[0].message;
    assert!(message.contains("1 invalid model"), "{message}");
    assert!(
        message.contains("acme/bad") && message.contains("`tools`"),
        "{message}"
    );
}

#[test]
fn leave_out_omitted_drains_a_marked_entry_with_its_reason() {
    let list = json!([
        {"id": "gone", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "omit_reason": "no serving endpoint with a matching name"},
        {"id": "ok", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}
    ]);
    let mut models: Vec<ModelData> = serde_json::from_value(list).unwrap();
    let notices = leave_out_omitted("acme", "acme", &mut models);
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["ok"]
    );
    // One notice per marked entry (`docs/model-routing.md`, "Model discovery").
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ModelOmitted);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    assert_eq!(
        notices[0].message,
        "The model `acme/gone` was left out of the model list: \
         no serving endpoint with a matching name."
    );
}

#[test]
fn leave_out_omitted_keeps_a_reason_terminal_period() {
    // A provider reason that already ends with terminal punctuation draws no
    // second period (`docs/code-quality.md`, "What a reviewer checks").
    let list = json!([
        {"id": "gone", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "omit_reason": "No endpoint."},
        {"id": "ok", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}
    ]);
    let mut models: Vec<ModelData> = serde_json::from_value(list).unwrap();
    let notices = leave_out_omitted("acme", "acme", &mut models);
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["ok"]
    );
    // One notice per marked entry (`docs/model-routing.md`, "Model discovery").
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].message,
        "The model `acme/gone` was left out of the model list: No endpoint."
    );
}

#[test]
fn leave_out_omitted_drains_every_entry_when_all_are_marked() {
    let list = json!([
        {"id": "b", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "omit_reason": "first reason"},
        {"id": "a", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "omit_reason": "second reason"}
    ]);
    let mut models: Vec<ModelData> = serde_json::from_value(list).unwrap();
    let notices = leave_out_omitted("acme", "acme", &mut models);
    assert!(models.is_empty(), "{models:?}");
    // One notice per marked entry (`docs/model-routing.md`, "Model discovery").
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(
        notices
            .iter()
            .all(|notice| notice.code == ErrorCode::ModelOmitted),
        "{notices:?}"
    );
    // No order is promised across entries, so the messages are asserted
    // as a set.
    let mut messages = notices
        .iter()
        .map(|notice| notice.message.as_str())
        .collect::<Vec<_>>();
    messages.sort_unstable();
    assert_eq!(
        messages,
        [
            "The model `acme/a` was left out of the model list: second reason.",
            "The model `acme/b` was left out of the model list: first reason.",
        ]
    );
}

#[test]
fn set_models_marks_an_omission_without_validating_it() {
    let mut providers = Providers::default();
    // No installed extension declares `ghost`, so the orphan branch runs
    // with `ghost` standing in as the extension. The entry is both marked
    // and missing `context_window`: the drain runs before validation, so
    // only the omission notice is drawn, never `model_invalid`.
    let marked: ModelData = serde_json::from_value(json!({
        "id": "gone", "protocol": "anthropic-messages",
        "base_url": "http://127.0.0.1:1/v1",
        "omit_reason": "no serving endpoint with a matching name",
    }))
    .unwrap();
    let notices = providers.set_models("ghost", vec![marked]);
    assert!(providers.resolve("ghost/gone").is_err());
    // One notice per marked entry (`docs/model-routing.md`, "Model discovery").
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ModelOmitted);
    assert_eq!(notices[0].extension.as_deref(), Some("ghost"));
    assert_eq!(
        notices[0].message,
        "The model `ghost/gone` was left out of the model list: \
         no serving endpoint with a matching name."
    );
}

#[test]
fn a_static_marked_model_is_left_out_with_an_omitted_notice() {
    let setup = Setup::new();
    let mut data = provider("acme", &["kept"]);
    data["models"].as_array_mut().unwrap().push(json!({
        "id": "gone", "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
        "omit_reason": "no serving endpoint with a matching name",
    }));
    let source = setup.source("acme", &manifest("acme"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(providers.resolve("acme/kept").is_ok());
    assert!(matches!(
        providers.resolve("acme/gone").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    // One notice per marked entry (`docs/model-routing.md`, "Model discovery").
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ModelOmitted);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    assert_eq!(
        notices[0].message,
        "The model `acme/gone` was left out of the model list: \
         no serving endpoint with a matching name."
    );
}

/// A bare `acme` Lua provider whose login is stored, so the credential
/// gate lets `models()` run: what most `add_lua` tests use.
fn lua_acme(setup: &Setup, dir: &str, models_run: &str) -> std::sync::Arc<extensions::LuaProvider> {
    config::store_credential(
        &setup.home(),
        "acme",
        "default",
        &Secret::new("test".into()),
    )
    .unwrap();
    lua_named(setup, dir, "acme", models_run)
}

/// A Lua provider with no `credential` function and no other credential:
/// the credential gate never lets its `models()` run.
fn lua_bare(
    setup: &Setup,
    dir: &str,
    provider: &str,
    models_run: &str,
) -> std::sync::Arc<extensions::LuaProvider> {
    let ext = setup.home().join(dir);
    write(
        &ext.join("init.lua"),
        &format!(
            "fiber.provider(\"{provider}\", {{ \
             models = {{ timeout = 1000, run = function() return {models_run} end }} }})\n"
        ),
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    extensions::LuaProvider::new(extension, provider)
}

/// A Lua provider with a `credential` function but no `models` function:
/// the refresh gate never starts it, so no lock, thread or call follows.
fn lua_no_models(
    setup: &Setup,
    dir: &str,
    provider: &str,
) -> std::sync::Arc<extensions::LuaProvider> {
    let ext = setup.home().join(dir);
    write(
        &ext.join("init.lua"),
        &format!(
            "fiber.provider(\"{provider}\", {{ \
             credential = {{ timeout = 1000, run = function() \
             return {{ token = \"test-token\", expires_at = 1893456000 }} end }} }})\n"
        ),
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    extensions::LuaProvider::new(extension, provider)
}

fn lua_list(ids: &[&str]) -> String {
    let models: Vec<String> = ids
        .iter()
        .map(|id| {
            format!(
                "{{ id = \"{id}\", protocol = \"openai-responses\", \
                 base_url = \"http://127.0.0.1:1/v1\", context_window = 1000 }}"
            )
        })
        .collect();
    format!("{{ {} }}", models.join(", "))
}

#[test]
fn add_lua_without_a_data_file_creates_the_provider() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(&setup, "ext", &lua_list(&["m"]));
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.resolve("acme/m").is_ok());
    let data = providers.get("acme").unwrap();
    assert_eq!(data.name, "acme");
    assert!(data.credential_from.credential().is_none());
    assert!(data.credential_name.is_none());
    assert!(data.headers.is_empty());
    assert!(data.reviewer_model.is_none());
}

#[test]
fn add_lua_with_a_data_file_replaces_only_models() {
    let setup = Setup::new();
    let mut data = provider("acme", &["old"]);
    data["headers"] = json!({ "x-client": "fiber" });
    data["reviewer_model"] = json!("tiny");
    let mut providers = installed_ext(&setup, "acme", "acme-ext", &[data]);
    let lua = lua_acme(&setup, "ext", &lua_list(&["new"]));
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.resolve("acme/new").is_ok());
    assert!(matches!(
        providers.resolve("acme/old").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    let data = providers.get("acme").unwrap();
    assert_eq!(
        data.headers.get("x-client").map(String::as_str),
        Some("fiber")
    );
    assert_eq!(data.reviewer_model.as_deref(), Some("tiny"));
}

#[test]
fn wire_model_survives_admission() {
    let wire_model = "system.ai.discovered";
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(
        &setup,
        "ext",
        &format!(
            r#"{{ {{ id = "discovered", protocol = "openai-responses",
             base_url = "http://127.0.0.1:1/v1", context_window = 1000,
             wire_model = "{wire_model}" }} }}"#
        ),
    );
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers
            .resolve("acme/discovered")
            .unwrap()
            .model
            .wire_model
            .as_deref(),
        Some(wire_model)
    );

    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    write_model_cache(
        &setup.home(),
        "acme",
        &json!([{
            "id": "cached",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "context_window": 1000,
            "wire_model": wire_model
        }]),
    )
    .unwrap();
    let lua = lua_acme(&setup, "ext", r#"error("must not run")"#);
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers
            .resolve("acme/cached")
            .unwrap()
            .model
            .wire_model
            .as_deref(),
        Some(wire_model)
    );
}

#[test]
fn add_lua_leaves_out_an_invalid_model_with_a_notice() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(
        &setup,
        "ext",
        &[
            "{ { id = \"ok\", protocol = \"openai-responses\", \
             base_url = \"http://127.0.0.1:1/v1\", context_window = 1000 }, ",
            "{ id = \"bad\", protocol = \"openai-responses\", \
             base_url = \"http://127.0.0.1:1/v1\", context_window = 1000, extra_body = { tools = 1 } } }",
        ]
        .concat(),
    );
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(providers.resolve("acme/ok").is_ok());
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
    assert_eq!(notices[0].extension.as_deref(), Some("acme-ext"));
    assert!(notices[0].message.contains("1 invalid model"));
    assert!(notices[0].message.contains("acme/bad"));
    assert!(notices[0].message.contains("`tools`"));
}

#[test]
fn add_lua_detailed_carries_the_rejected_model_id() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(
        &setup,
        "ext",
        &[
            "{ { id = \"ok\", protocol = \"openai-responses\", \
             base_url = \"http://127.0.0.1:1/v1\", context_window = 1000 }, ",
            "{ id = \"bad\", protocol = \"openai-responses\", \
             base_url = \"http://127.0.0.1:1/v1\", context_window = 1000, extra_body = { tools = 1 } } }",
        ]
        .concat(),
    );
    let notices = providers.add_lua_detailed(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(providers.resolve("acme/ok").is_ok());
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    let rejected: Vec<_> = notices
        .iter()
        .filter_map(|discovery| discovery.rejected_model_id.as_deref())
        .collect();
    assert_eq!(rejected, ["bad"]);
    let notice = notices
        .iter()
        .find(|discovery| discovery.rejected_model_id.is_some())
        .unwrap();
    assert_eq!(notice.notice.code, ErrorCode::ModelInvalid);
}

#[test]
fn add_lua_filters_a_cached_list_without_running_lua() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    write_model_cache(
        &setup.home(),
        "acme",
        &json!([
            {"id": "bad", "protocol": "openai-responses",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000, "extra_body": { "tools": 1 }},
            {"id": "ok", "protocol": "openai-responses",
             "base_url": "http://127.0.0.1:1/v1", "context_window": 1000},
        ]),
    )
    .unwrap();
    let lua = lua_acme(&setup, "ext", "error(\"must not run\")");
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(providers.resolve("acme/ok").is_ok());
    assert!(matches!(
        providers.resolve("acme/bad").unwrap_err(),
        Error::UnknownModel { .. }
    ));
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
}

#[test]
fn a_failing_models_leaves_no_models_with_the_errors_code() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(&setup, "ext", "error(\"boom\")");
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(providers.names().count(), 0);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("acme-ext"));
    assert!(
        notices[0].message.contains("boom"),
        "{}",
        notices[0].message
    );
}

#[test]
fn a_failing_models_records_one_discovery_failure_beside_its_notice() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(&setup, "ext", "error(\"boom\")");
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    // The notice path keeps working as it does now.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("acme-ext"));
    // The failure is recorded beside it, with the same code and message.
    let failures = providers.take_discovery_failures();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].provider, "acme");
    assert_eq!(failures[0].extension.as_deref(), Some("acme-ext"));
    assert_eq!(failures[0].error.code, ErrorCode::ExtensionFailed);
    assert_eq!(failures[0].error.message, notices[0].message);
    // The drain reports once: a second call finds nothing left.
    assert!(providers.take_discovery_failures().is_empty());
}

/// A Lua provider whose `credential()` refuses and whose `models()` fails the
/// test if it runs: a stored sign-in the refresh refuses.
fn lua_refused_credential(
    setup: &Setup,
    dir: &str,
    provider: &str,
) -> std::sync::Arc<extensions::LuaProvider> {
    let ext = setup.home().join(dir);
    write(
        &ext.join("providers").join(format!("{provider}.lua")),
        &format!(
            "fiber.provider(\"{provider}\", {{ \
             credential = {{ timeout = 1000, run = function() \
             error(\"sign-in refused\", 0) end }}, \
             models = {{ timeout = 1000, run = function() \
             error(\"models ran\", 0) end }} }})\n"
        ),
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    extensions::LuaProvider::new(extension, provider)
}

#[test]
fn a_refused_model_credential_records_one_discovery_failure_beside_its_notice() {
    let setup = Setup::new();
    config::store_credential(
        &setup.home(),
        "acme",
        "default",
        &Secret::new("stored".into()),
    )
    .unwrap();
    let mut providers = installed_ext(&setup, "acme", "acme-ext", &[provider("acme", &["a"])]);
    let lua = lua_refused_credential(&setup, "ext", "acme");
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    // The refusal reaches the session as one notice naming the extension.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("acme-ext"));
    // The reload reads the record, so the refused lookup is recorded once,
    // with the same code and message as its notice.
    let failures = providers.take_discovery_failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].provider, "acme");
    assert_eq!(failures[0].extension.as_deref(), Some("acme-ext"));
    assert_eq!(failures[0].error.code, ErrorCode::ExtensionFailed);
    assert_eq!(failures[0].error.message, notices[0].message);
    assert!(providers.take_discovery_failures().is_empty());
}

#[test]
fn two_failing_registrations_of_one_provider_record_two_failures() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(&setup, "ext", "error(\"boom\")");
    let first = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(first.len(), 1, "{first:?}");
    // A second extension registering the same provider name whose
    // `models()` also fails records again: no dedupe, one entry per
    // failing registration, each carrying its own extension.
    let again = lua_acme(&setup, "ext2", "error(\"boom\")");
    let second = providers.add_lua(
        "other-ext",
        &again,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(second.len(), 1, "{second:?}");
    let failures = providers.take_discovery_failures();
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0].provider, "acme");
    assert_eq!(failures[0].extension.as_deref(), Some("acme-ext"));
    assert_eq!(failures[1].provider, "acme");
    assert_eq!(failures[1].extension.as_deref(), Some("other-ext"));
}

#[test]
fn disk_cached_models_survive_a_failing_refresh() {
    let setup = Setup::new();
    let cached = json!([{
        "id": "cached", "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:1/v1", "context_window": 1000
    }]);
    write_model_cache(&setup.home(), "acme", &cached).unwrap();
    let lua = lua_acme(&setup, "ext", "error(\"refresh failed\")");

    let handle = lua
        .refresh(None, ModelsArg::default())
        .expect("an unconditional refresh starts");
    let joined = fakes::within(
        "models refresh join",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || handle.join(),
    )
    .expect("the refresh joins before its deadline");
    let error = joined.unwrap_err();
    assert_eq!(error.code(), ErrorCode::ExtensionFailed);
    assert_eq!(lua.models(&ModelsArg::default()).unwrap()[0].id, "cached");
    let persisted = config::read_model_cache(&setup.home(), "acme")
        .unwrap()
        .unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].id, "cached");
}

#[test]
fn a_failing_models_keeps_the_data_files_models() {
    let setup = Setup::new();
    let mut providers = installed_ext(&setup, "acme", "acme-ext", &[provider("acme", &["a"])]);
    let lua = lua_acme(&setup, "ext", "error(\"boom\")");
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(providers.resolve("acme/a").is_ok());
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
}

#[test]
fn providers_debug_names_the_installed_providers() {
    let setup = Setup::new();
    let providers = installed(&setup, &[("openai", provider("openai", &["gpt-5.6"]))]);
    let text = format!("{providers:?}");
    assert!(text.contains("openai"), "{text:?}");
}

#[test]
fn add_lua_keeps_the_provider_for_its_signer_even_when_models_fails() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(&setup, "ext", &lua_list(&["m"]));
    providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(providers.lua("acme").is_some());
    assert!(providers.lua("nobody").is_none());

    let setup2 = Setup::new();
    let mut failing = lua_only(
        &setup2,
        "srclua",
        "broke-ext",
        "broke",
        &["http://127.0.0.1:1/v1"],
    );
    config::store_credential(
        &setup2.home(),
        "broke",
        "default",
        &Secret::new("test".into()),
    )
    .unwrap();
    let bad = lua_named(&setup2, "bad", "broke", "error(\"boom\")");
    assert_eq!(
        failing
            .add_lua(
                "broke-ext",
                &bad,
                &config(&setup2, &[]),
                &fakes::children::grouped_output,
                &|_| None
            )
            .len(),
        1
    );
    assert!(failing.lua("broke").is_some());
}

/// A provider with one model carrying `prompt_addendum`.
fn provider_with_addendum(name: &str, id: &str, addendum: &str) -> serde_json::Value {
    json!({
        "name": name,
        "credential": { "env": "FIBER_TEST_UNSET_KEY" },
        "models": [{"id": id, "protocol": "openai-responses",
                    "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
                    "prompt_addendum": addendum}]
    })
}

/// A Lua `models()` run returning one model with `prompt_addendum`.
fn lua_addendum_run(id: &str, addendum: &str) -> String {
    format!(
        "{{ {{ id = \"{id}\", protocol = \"openai-responses\", \
         base_url = \"http://127.0.0.1:1/v1\", context_window = 1000, prompt_addendum = \"{addendum}\" }} }}"
    )
}

#[test]
fn an_addendum_file_is_read_for_static_data() {
    let setup = Setup::new();
    let mut with = provider_with_addendum("acme", "with", "prompts/with.md");
    with["models"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "without", "protocol": "openai-responses",
                     "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}));
    let source = setup.source("acme", &manifest("acme"), &[with]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    write(
        &setup.home().join("extensions/acme/prompts/with.md"),
        "Answer as a pirate.\n",
    );
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    let model = providers.resolve("acme/with").unwrap();
    assert_eq!(providers.addendum(&model), Some("Answer as a pirate.\n"));
    // A model naming no addendum has none.
    let plain = providers.resolve("acme/without").unwrap();
    assert_eq!(providers.addendum(&plain), None);
}

#[test]
fn a_missing_addendum_leaves_out_the_whole_extension_and_keeps_the_other() {
    let setup = Setup::new();
    let good = provider_with_addendum("a", "m", "prompts/m.md");
    let bad = provider_with_addendum("b", "m", "prompts/gone.md");
    let source = setup.source("acme", &manifest("acme"), &[good, bad]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    write(
        &setup.home().join("extensions/acme/prompts/m.md"),
        "Present.\n",
    );
    let other = setup.source("other", &manifest("other"), &[provider("zed", &["z"])]);
    install(&setup.home(), &other, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    // The bad second file leaves out the good first file's provider too.
    assert!(providers.resolve("a/m").is_err());
    assert!(providers.resolve("b/m").is_err());
    assert!(providers.resolve("zed/z").is_ok());
    assert_eq!(
        providers.addendum(&providers.resolve("zed/z").unwrap()),
        None
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    assert!(
        notices[0].message.contains("prompt_addendum") && notices[0].message.contains("gone.md"),
        "{}",
        notices[0].message
    );
}

#[test]
fn the_later_extension_wins_the_provider_and_its_addendum() {
    let setup = Setup::new();
    for (dir, text) in [("first", "From one.\n"), ("second", "From two.\n")] {
        let data = provider_with_addendum("acme", "m", "prompts/m.md");
        let source = setup.source(dir, &manifest(dir), &[data]);
        install(&setup.home(), &source, "0.1.0").unwrap();
        write(
            &setup.home().join(format!("extensions/{dir}/prompts/m.md")),
            text,
        );
    }
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    let model = providers.resolve("acme/m").unwrap();
    assert_eq!(providers.addendum(&model), Some("From two.\n"));
}

#[test]
fn add_lua_reads_the_addendum_against_the_lua_extensions_directory() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    write(&setup.home().join("ext/prompts/m.md"), "Lua says hi.\n");
    let lua = lua_acme(&setup, "ext", &lua_addendum_run("m", "prompts/m.md"));
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    let model = providers.resolve("acme/m").unwrap();
    assert_eq!(providers.addendum(&model), Some("Lua says hi.\n"));
}

#[test]
fn add_lua_replaces_the_data_files_models_and_addenda_together() {
    let setup = Setup::new();
    let data = provider_with_addendum("acme", "old", "prompts/old.md");
    let source = setup.source("acme", &manifest("acme-ext"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    write(
        &setup.home().join("extensions/acme-ext/prompts/old.md"),
        "Stale.\n",
    );
    let (mut providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers.addendum(&providers.resolve("acme/old").unwrap()),
        Some("Stale.\n")
    );
    write(&setup.home().join("ext/prompts/new.md"), "Fresh.\n");
    let lua = lua_acme(&setup, "ext", &lua_addendum_run("new", "prompts/new.md"));
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.resolve("acme/old").is_err());
    let model = providers.resolve("acme/new").unwrap();
    assert_eq!(providers.addendum(&model), Some("Fresh.\n"));
}

// Count assertions follow `docs/model-routing.md`, "Model discovery".
#[test]
fn add_lua_addenda_failure_reports_no_omission_yet() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(
        &setup,
        "ext",
        "{ {id='gone', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000, omit_reason='first reason'}, {id='broken', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000, prompt_addendum='no-such-addendum.md'}, {id='ok', protocol='openai-responses', base_url='http://127.0.0.1:1/v1', context_window=1000} }",
    );
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(
        notices
            .iter()
            .filter(|n| n.code == ErrorCode::ModelOmitted)
            .count(),
        0
    );

    let models: Vec<ModelData> = serde_json::from_value(json!([
        {"id":"gone", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "omit_reason":"first reason"},
        {"id":"broken", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000, "prompt_addendum":"no-such-addendum.md"},
        {"id":"ok", "protocol":"openai-responses", "base_url":"http://127.0.0.1:1/v1", "context_window":1000}
    ])).unwrap();
    let notices = providers.set_models("acme", models);
    assert_eq!(
        notices
            .iter()
            .filter(|n| n.code == ErrorCode::ModelOmitted)
            .count(),
        1,
        "{notices:?}"
    );
}

#[test]
fn add_lua_with_a_missing_addendum_leaves_no_models_but_keeps_the_provider() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let lua = lua_acme(&setup, "ext", &lua_addendum_run("m", "prompts/gone.md"));
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(providers.names().count(), 0);
    assert!(providers.lua("acme").is_some());
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("acme-ext"));
    assert!(
        notices[0].message.contains("prompt_addendum") && notices[0].message.contains("gone.md"),
        "{}",
        notices[0].message
    );
}

#[test]
fn add_lua_with_a_missing_addendum_keeps_the_data_files_models() {
    let setup = Setup::new();
    let mut providers = installed_ext(&setup, "acme", "acme-ext", &[provider("acme", &["a"])]);
    let lua = lua_acme(&setup, "ext", &lua_addendum_run("m", "prompts/gone.md"));
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(providers.resolve("acme/a").is_ok());
    assert_eq!(
        providers.addendum(&providers.resolve("acme/a").unwrap()),
        None
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("acme-ext"));
}

/// Sets the cached list's mtime, so its age reads against the fake clock.
fn set_cache_mtime(home: &std::path::Path, provider: &str, mtime: std::time::SystemTime) {
    let file = home.join("cache/models").join(format!("{provider}.json"));
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

/// Sets every file and directory under an extension to one mtime.
fn wrote(home: &std::path::Path, provider: &str, ids: &[&str]) {
    let models: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| {
            json!({"id": id, "protocol": "openai-responses", "base_url": "http://127.0.0.1:1/v1", "context_window": 1000})
        })
        .collect();
    write_model_cache(home, provider, &serde_json::Value::Array(models)).unwrap();
}

fn cached_ids(home: &std::path::Path, provider: &str) -> Vec<String> {
    config::read_model_cache(home, provider)
        .unwrap()
        .unwrap()
        .iter()
        .map(|m| m.id.clone())
        .collect()
}

const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

#[test]
fn a_fresh_list_is_not_refreshed_and_lua_never_runs() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "acme", &["old"]);
    set_cache_mtime(&home, "acme", clock.wall());
    let lua = lua_acme(&setup, "ext", "error(\"must not run\")");
    set_source_mtime(
        &home.join("ext"),
        clock.wall() - std::time::Duration::from_secs(1),
    );
    assert!(lua.refresh(Some(DAY), ModelsArg::default()).is_none());
    assert_eq!(cached_ids(&home, "acme"), ["old"]);
}

#[test]
fn source_newer_than_cache_triggers_discovery_and_equal_or_older_does_not() {
    for (offset, cache_is_future, expected) in [
        (-1_i64, false, false),
        (0, false, false),
        (1, false, true),
        (0, true, false),
    ] {
        let setup = Setup::new();
        let home = setup.home();
        let clock = fakes::clock::FakeClock::new();
        wrote(&home, "acme", &["old"]);
        let cache_mtime = if cache_is_future {
            clock.wall() + std::time::Duration::from_secs(1)
        } else {
            clock.wall() - std::time::Duration::from_secs(2)
        };
        set_cache_mtime(&home, "acme", cache_mtime);
        let lua = lua_acme(&setup, "ext", &lua_list(&["new"]));
        let source_mtime = if offset < 0 {
            cache_mtime - std::time::Duration::from_secs(1)
        } else if offset == 0 {
            cache_mtime
        } else {
            cache_mtime + std::time::Duration::from_secs(1)
        };
        set_source_mtime(&home.join("ext"), source_mtime);
        let started = lua.refresh(Some(DAY), ModelsArg::default());
        assert_eq!(started.is_some(), expected, "source offset {offset}");
        if let Some(handle) = started {
            fakes::within(
                "source-newer model refresh",
                Deadline::after(MUST_SUCCEED_WITHIN),
                move || handle.join().unwrap().unwrap(),
            );
            assert_eq!(cached_ids(&home, "acme"), ["new"]);
        } else {
            assert_eq!(cached_ids(&home, "acme"), ["old"]);
        }
    }
}

#[test]
fn refresh_lists_discovers_for_a_young_cache_with_newer_source() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "acme", &["old"]);
    set_cache_mtime(
        &home,
        "acme",
        clock.wall() - std::time::Duration::from_secs(2),
    );
    config::store_credential(&home, "acme", "default", &Secret::new("test".into())).unwrap();
    let lua = lua_named(&setup, "one", "acme", &lua_list(&["new"]));
    set_source_mtime(
        &home.join("one"),
        clock.wall() - std::time::Duration::from_secs(1),
    );
    let providers = Providers::default();
    let config = config(&setup, &[]);
    let started = extensions::refresh_lists(
        &[lua],
        &providers,
        &config,
        Some(DAY),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(started.len(), 1);
    let (name, handle) = started.into_iter().next().unwrap();
    assert_eq!(name, "acme");
    fakes::within(
        "refresh_lists source-newer join",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || handle.join().unwrap().unwrap(),
    );
    assert_eq!(cached_ids(&home, "acme"), ["new"]);
}

#[test]
fn an_unreadable_source_is_stale_after_provider_registration() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "acme", &["old"]);
    set_cache_mtime(&home, "acme", clock.wall());
    let lua = lua_acme(&setup, "ext", &lua_list(&["new"]));
    assert!(lua.registers("models").unwrap());
    std::fs::remove_dir_all(home.join("ext")).unwrap();
    assert!(lua.refresh(Some(DAY), ModelsArg::default()).is_some());
}

#[test]
fn a_provider_with_no_cached_list_is_not_refreshed_at_start() {
    let setup = Setup::new();
    let home = setup.home();
    let lua = lua_acme(&setup, "ext", "error(\"must not run\")");
    assert!(lua.refresh(Some(DAY), ModelsArg::default()).is_none());
    assert!(config::read_model_cache(&home, "acme").unwrap().is_none());
}

#[test]
fn a_list_exactly_as_old_as_the_maximum_is_not_stale() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "acme", &["old"]);
    set_cache_mtime(&home, "acme", clock.wall() - DAY);
    let lua = lua_acme(&setup, "ext", "error(\"must not run\")");
    set_source_mtime(
        &home.join("ext"),
        clock.wall() - DAY - std::time::Duration::from_secs(1),
    );
    assert!(lua.refresh(Some(DAY), ModelsArg::default()).is_none());
    assert_eq!(cached_ids(&home, "acme"), ["old"]);
}

#[test]
fn a_stale_list_refreshes_once_and_the_cache_is_replaced() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "acme", &["old"]);
    set_cache_mtime(
        &home,
        "acme",
        clock.wall() - DAY - std::time::Duration::from_secs(1),
    );
    let lua = lua_acme(&setup, "ext", &lua_list(&["new"]));
    let models = fakes::within(
        "lua.refresh",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            lua.refresh(Some(DAY), ModelsArg::default())
                .unwrap()
                .join()
                .unwrap()
        },
    )
    .unwrap();
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["new"]
    );
    assert_eq!(cached_ids(&home, "acme"), ["new"]);
}

#[test]
fn without_a_maximum_even_a_fresh_list_refreshes() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "acme", &["old"]);
    set_cache_mtime(&home, "acme", clock.wall());
    let lua = lua_acme(&setup, "ext", &lua_list(&["new"]));
    fakes::within(
        "lua.refresh",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            lua.refresh(None, ModelsArg::default())
                .unwrap()
                .join()
                .unwrap()
        },
    )
    .unwrap();
    assert_eq!(cached_ids(&home, "acme"), ["new"]);
}

#[test]
fn two_providers_over_one_stale_list_refresh_it_once() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "acme", &["old"]);
    set_cache_mtime(
        &home,
        "acme",
        clock.wall() - DAY - std::time::Duration::from_secs(1),
    );
    // Two extensions, two VMs, one home: the second sees the first's lock.
    let first = lua_named(&setup, "one", "acme", &lua_list(&["new"]));
    let second = lua_named(&setup, "two", "acme", &lua_list(&["new"]));
    let source_mtime = clock.wall() - std::time::Duration::from_secs(1);
    set_source_mtime(&home.join("one"), source_mtime);
    set_source_mtime(&home.join("two"), source_mtime);
    let a = first.refresh(Some(DAY), ModelsArg::default());
    let b = second.refresh(Some(DAY), ModelsArg::default());
    assert!(a.is_some(), "the first refresh starts");
    assert!(b.is_none(), "the second sees the first's lock");
    fakes::within(
        "refresh.join",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || a.unwrap().join().unwrap(),
    )
    .unwrap();
    assert_eq!(cached_ids(&home, "acme"), ["new"]);
}

#[test]
fn a_lock_held_elsewhere_is_not_started_again() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "acme", &["old"]);
    set_cache_mtime(
        &home,
        "acme",
        clock.wall() - DAY - std::time::Duration::from_secs(1),
    );
    let path = config::model_cache_lock_file(&home, "acme").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let held = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .unwrap();
    held.try_lock().unwrap();
    let lua = lua_acme(&setup, "ext", "error(\"must not run\")");
    assert!(lua.refresh(Some(DAY), ModelsArg::default()).is_none());
    assert!(lua.refresh(None, ModelsArg::default()).is_none());
    drop(held);
    assert_eq!(cached_ids(&home, "acme"), ["old"]);
}

/// Writes the cached list of `provider` and backdates it past `DAY`, so it
/// is stale against the fake clock.
fn stale(home: &std::path::Path, provider: &str, ids: &[&str]) {
    wrote(home, provider, ids);
    let wall = fakes::clock::FakeClock::new().wall();
    set_cache_mtime(
        home,
        provider,
        wall - DAY - std::time::Duration::from_secs(1),
    );
}

#[test]
fn refresh_lists_starts_only_the_stale_provider_with_a_credential() {
    let setup = Setup::new();
    let home = setup.home();
    let clock = fakes::clock::FakeClock::new();
    wrote(&home, "fresh", &["old-fresh"]);
    set_cache_mtime(&home, "fresh", clock.wall());
    stale(&home, "stale", &["old-stale"]);
    stale(&home, "nocred", &["old-nocred"]);
    for name in ["fresh", "stale"] {
        config::store_credential(&setup.home(), name, "default", &Secret::new("test".into()))
            .unwrap();
    }
    let fresh = lua_named(&setup, "one", "fresh", &lua_list(&["new-fresh"]));
    set_source_mtime(
        &home.join("one"),
        clock.wall() - std::time::Duration::from_secs(1),
    );
    let stale = lua_named(&setup, "two", "stale", &lua_list(&["new-stale"]));
    let nocred = lua_bare(&setup, "three", "nocred", "error(\"must not run\")");
    let lua = [
        ("one".to_owned(), fresh),
        ("two".to_owned(), stale),
        ("three".to_owned(), nocred),
    ];
    let config = config(&setup, &[]);
    let providers = Providers::default();
    let lua: Vec<std::sync::Arc<extensions::LuaProvider>> = lua
        .iter()
        .map(|(_, provider)| std::sync::Arc::clone(provider))
        .collect();
    let started = extensions::refresh_lists(
        &lua,
        &providers,
        &config,
        Some(DAY),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert_eq!(started.len(), 1);
    let names: Vec<&str> = started.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["stale"]);
    for (_, handle) in started {
        fakes::within(
            "handle.join",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || handle.join().unwrap(),
        )
        .unwrap();
    }
    // Only the stale provider with a credential ran: the fresh list and
    // the credential-less one are untouched.
    assert_eq!(cached_ids(&home, "fresh"), ["old-fresh"]);
    assert_eq!(cached_ids(&home, "stale"), ["new-stale"]);
    assert_eq!(cached_ids(&home, "nocred"), ["old-nocred"]);
}

#[test]
fn refresh_skips_a_provider_that_did_not_register_models() {
    let setup = Setup::new();
    let home = setup.home();
    stale(&home, "nomodels", &["old"]);
    let lua = lua_no_models(&setup, "ext", "nomodels");
    // A credential is there, and the list is stale, yet nothing starts:
    // no lock, no thread, no `models()` call.
    assert!(lua.refresh(None, ModelsArg::default()).is_none());
    assert!(lua.refresh(Some(DAY), ModelsArg::default()).is_none());
    let config = config(&setup, &[]);
    let started = extensions::refresh_lists(
        &[lua],
        &Providers::default(),
        &config,
        None,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(started.is_empty());
    assert_eq!(cached_ids(&home, "nomodels"), ["old"]);
}

#[test]
fn add_lua_without_a_cache_or_a_credential_runs_no_models() {
    let setup = Setup::new();
    let home = setup.home();
    let mut providers = installed_ext(&setup, "acme", "acme-ext", &[provider("acme", &["a"])]);
    // No cached copy, and the data file's credential names an unset
    // variable: `models()` would fail the test if it ran.
    let lua = lua_bare(&setup, "ext", "acme", "error(\"must not run\")");
    let config = config(&setup, &[]);
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.resolve("acme/a").is_ok());
    assert!(
        config::read_model_cache(&home, "acme").unwrap().is_none(),
        "no discovery ran, so no copy was written"
    );
}

#[test]
fn leave_out_invalid_drops_a_model_whose_default_is_not_among_its_levels() {
    let list = json!([
        {"id": "bad", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "thinking_levels": ["low"], "thinking_default": "high"},
        {"id": "ok", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 1000,
         "thinking_levels": ["low", "high"], "thinking_default": "high"}
    ]);
    let mut models: Vec<ModelData> = serde_json::from_value(list).unwrap();
    let notices = leave_out_invalid("acme", "acme", &mut models);
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["ok"]
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    for expected in ["acme/bad", "thinking_default"] {
        assert!(
            notices[0].message.contains(expected),
            "{}",
            notices[0].message
        );
    }
}

#[test]
fn leave_out_invalid_drops_a_model_that_declares_no_context_window() {
    let list = json!([
        {"id": "bare", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1"},
        {"id": "zero", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 0},
        {"id": "ok", "protocol": "anthropic-messages",
         "base_url": "http://127.0.0.1:1/v1", "context_window": 200000}
    ]);
    let mut models: Vec<ModelData> = serde_json::from_value(list).unwrap();
    let notices = leave_out_invalid("acme", "acme", &mut models);
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["ok"]
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ModelInvalid);
    assert_eq!(notices[0].extension.as_deref(), Some("acme"));
    for expected in ["acme/bare", "acme/zero", "context_window"] {
        assert!(
            notices[0].message.contains(expected),
            "{}",
            notices[0].message
        );
    }
}

#[test]
fn add_lua_for_a_provider_with_only_cost_keeps_its_data_models_and_its_handle() {
    let setup = Setup::new();
    let home = setup.home();
    let mut data = provider("acme", &["a"]);
    data["credential"] = json!({ "command": ["printf", "key-from-command\n"] });
    let mut providers = installed_ext(&setup, "acme", "acme-ext", &[data]);
    let ext = home.join("ext");
    write(
        &{
            std::fs::create_dir_all((ext.join("providers/acme.lua")).parent().unwrap()).unwrap();
            ext.join("providers/acme.lua")
        },
        "fiber.provider(\"acme\", { cost = { timeout = 1000, run = function() return 0 end } })\n",
    );
    let lua = extensions::LuaProvider::new(
        std::sync::Arc::new(extensions::LuaExtension::new(
            "acme-ext",
            ext,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )),
        "acme",
    );
    let config = config(&setup, &[]);
    // A credential is there and no cache is: only the missing `models`
    // keeps `add_lua` from calling it.
    assert!(lua.has_credential(&config, providers.get("acme").unwrap()));
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.resolve("acme/a").is_ok());
    assert!(
        config::read_model_cache(&home, "acme").unwrap().is_none(),
        "no discovery ran, so no copy was written"
    );
    assert!(std::sync::Arc::ptr_eq(providers.lua("acme").unwrap(), &lua));
}

#[test]
fn forget_lua_drops_every_handle_and_keeps_the_models() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    write(&setup.home().join("ext/prompts/m.md"), "Lua says hi.\n");
    let lua = lua_acme(&setup, "ext", &lua_addendum_run("m", "prompts/m.md"));
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    let weak = std::sync::Arc::downgrade(&lua);
    drop(lua);
    providers.forget_lua();
    assert!(providers.lua("acme").is_none());
    assert!(
        weak.upgrade().is_none(),
        "the registry held the last handle"
    );
    assert_eq!(providers.names().collect::<Vec<_>>(), ["acme"]);
    assert_eq!(providers.get("acme").unwrap().name, "acme");
    let model = providers.resolve("acme/m").unwrap();
    assert_eq!(providers.addendum(&model), Some("Lua says hi.\n"));
}

/// One cached model with `id`, on `openai-responses`.
fn cached(id: &str) -> config::ModelData {
    serde_json::from_value(json!({
        "id": id,
        "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:1/v1",
        "context_window": 1000,
    }))
    .unwrap()
}

#[test]
fn cached_non_chat_models_are_filtered_by_shared_admission() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let image: ModelData = serde_json::from_value(json!({
        "id": "gpt-image-1",
        "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:1/v1",
        "context_window": 32_000
    }))
    .unwrap();
    let chat: ModelData = serde_json::from_value(json!({
        "id": "ordinary-chat",
        "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:1/v1",
        "context_window": 48_000,
        "max_output_tokens": 4_096,
        "input": ["text", "image"]
    }))
    .unwrap();

    providers.add_cached("acme", vec![image, chat]).unwrap();

    let admitted = &providers.get("acme").unwrap().models;
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, "ordinary-chat");
    assert_eq!(admitted[0].context_window, Some(48_000));
    assert_eq!(admitted[0].max_output_tokens, Some(4_096));
    assert_eq!(admitted[0].input, ["text", "image"]);
}

#[test]
fn add_cached_inserts_an_unheld_provider_with_its_models() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    assert!(providers.add_cached("acme", vec![cached("m1")]).is_some());
    assert_eq!(providers.names().collect::<Vec<_>>(), ["acme"]);
    assert_eq!(
        providers
            .get("acme")
            .unwrap()
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["m1"]
    );
    assert!(providers.resolve("acme/m1").is_ok());
}

#[test]
fn add_cached_leaves_a_held_provider_alone() {
    let setup = Setup::new();
    let mut providers = installed(&setup, &[("openai", provider("openai", &["gpt-5.6"]))]);
    assert!(
        providers
            .add_cached("openai", vec![cached("other")])
            .is_none()
    );
    assert_eq!(
        providers
            .get("openai")
            .unwrap()
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["gpt-5.6"]
    );
}

#[test]
fn add_cached_refuses_scripted() {
    let mut providers = Providers::default();
    assert!(
        providers
            .add_cached("scripted", vec![cached("m1")])
            .is_none()
    );
    assert!(providers.get("scripted").is_none());
}

#[test]
fn set_models_replaces_a_held_providers_models() {
    let setup = Setup::new();
    let mut providers = installed(&setup, &[("openai", provider("openai", &["gpt-5.6"]))]);
    let notices = providers.set_models("openai", vec![cached("gpt-7")]);
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers
            .get("openai")
            .unwrap()
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["gpt-7"]
    );
}

#[test]
fn set_models_inserts_an_unheld_provider_and_refuses_scripted() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let notices = providers.set_models("acme", vec![cached("m1")]);
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.resolve("acme/m1").is_ok());
    assert!(
        providers
            .set_models("scripted", vec![cached("m1")])
            .is_empty()
    );
    assert!(providers.get("scripted").is_none());
}

fn declared_manifest(name: &str, providers: serde_json::Value) -> serde_json::Value {
    let mut m = manifest(name);
    if let Some(into) = m.as_object_mut() {
        into.insert("providers".to_owned(), providers);
    }
    m
}

/// A registry whose only extension is the Lua-only `ext` declaring
/// `provider` with `urls`: what `add_lua` tests admit against.
fn lua_only(setup: &Setup, src: &str, ext: &str, provider: &str, urls: &[&str]) -> Providers {
    let mut map = serde_json::Map::new();
    map.insert(provider.to_owned(), serde_json::json!(urls));
    let manifest = declared_manifest(ext, serde_json::Value::Object(map));
    let source = setup.source(src, &manifest, &[]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    providers
}

fn model_at(id: &str, base: &str) -> serde_json::Value {
    serde_json::json!({"id": id, "protocol": "openai-responses",
        "base_url": base, "context_window": 1000})
}

fn data_with(name: &str, models: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({"name": name,
        "credential": { "env": "FIBER_TEST_UNSET_KEY" }, "models": models})
}

#[test]
fn an_extension_whose_data_names_an_undeclared_provider_loads_none_of_its_providers() {
    let setup = Setup::new();
    let a_manifest = declared_manifest(
        "a-ext",
        serde_json::json!({"a1": ["http://127.0.0.1:1/v1"]}),
    );
    let source = setup.source(
        "a",
        &a_manifest,
        &[
            data_with("a1", vec![model_at("m", "http://127.0.0.1:1/v1")]),
            data_with("a2", vec![model_at("m", "http://127.0.0.1:1/v1")]),
        ],
    );
    install(&setup.home(), &source, "0.1.0").unwrap();
    let b_source = setup.source(
        "b",
        &declared_manifest("b-ext", serde_json::json!({"b": ["http://127.0.0.1:1/v1"]})),
        &[data_with("b", vec![model_at("m", "http://127.0.0.1:1/v1")])],
    );
    install(&setup.home(), &b_source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert_eq!(providers.names().collect::<Vec<_>>(), ["b"]);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("a-ext"));
    assert!(notices[0].message.contains("a2"), "{}", notices[0].message);
}

#[test]
fn a_model_whose_base_url_its_entry_does_not_list_is_left_out_with_extension_failed() {
    let setup = Setup::new();
    let source = setup.source(
        "a",
        &declared_manifest(
            "acme-ext",
            serde_json::json!({"acme": ["http://127.0.0.1:1/v1"]}),
        ),
        &[data_with(
            "acme",
            vec![
                model_at("m1", "http://127.0.0.1:1/v1"),
                model_at("m2", "http://127.0.0.1:1/v1/"),
            ],
        )],
    );
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(providers.resolve("acme/m1").is_ok());
    assert!(providers.resolve("acme/m2").is_err());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("acme-ext"));
    assert!(
        notices[0].message.contains("acme/m2"),
        "{}",
        notices[0].message
    );
}

#[test]
fn a_listed_pattern_admits_its_template_and_the_filled_url_is_not_compared() {
    let setup = Setup::new();
    let source = setup.source(
        "a",
        &declared_manifest(
            "tmpl-ext",
            serde_json::json!({"acme": ["https://{workspace}/v1"]}),
        ),
        &[data_with(
            "acme",
            vec![model_at("m", "https://{workspace}/v1")],
        )],
    );
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(providers.resolve("acme/m").is_ok());
    assert!(notices.is_empty(), "{notices:?}");

    let setup2 = Setup::new();
    let source2 = setup2.source(
        "a",
        &declared_manifest(
            "filled-ext",
            serde_json::json!({"acme": ["https://adb.example/v1"]}),
        ),
        &[data_with(
            "acme",
            vec![model_at("m", "https://{workspace}/v1")],
        )],
    );
    install(&setup2.home(), &source2, "0.1.0").unwrap();
    let (providers2, notices2) = Providers::load(&setup2.home()).unwrap();
    assert!(providers2.resolve("acme/m").is_err());
    assert_eq!(notices2.len(), 1);
}

#[test]
fn an_empty_entry_admits_no_model() {
    let setup = Setup::new();
    let source = setup.source(
        "a",
        &declared_manifest("e-ext", serde_json::json!({"acme": []})),
        &[data_with(
            "acme",
            vec![model_at("m", "http://127.0.0.1:1/v1")],
        )],
    );
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(providers.resolve("acme/m").is_err());
    assert_eq!(notices.len(), 1);
}

#[test]
fn a_cached_list_that_replaces_the_data_is_checked_too() {
    let setup = Setup::new();
    let source = setup.source(
        "a",
        &declared_manifest(
            "acme-ext",
            serde_json::json!({"acme": ["http://127.0.0.1:1/v1"]}),
        ),
        &[data_with(
            "acme",
            vec![model_at("a", "http://127.0.0.1:1/v1")],
        )],
    );
    install(&setup.home(), &source, "0.1.0").unwrap();
    write_model_cache(
        &setup.home(),
        "acme",
        &json!([{"id": "b", "protocol": "openai-responses",
                 "base_url": "http://127.0.0.1:2/v1", "context_window": 1000}]),
    )
    .unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(providers.resolve("acme/b").is_err());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
}

#[test]
fn add_lua_leaves_out_a_models_result_at_an_unlisted_url() {
    let setup = Setup::new();
    let source = setup.source(
        "a",
        &declared_manifest(
            "acme-ext",
            serde_json::json!({"acme": ["http://127.0.0.1:1/v1"]}),
        ),
        &[],
    );
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (mut providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    config::store_credential(
        &setup.home(),
        "acme",
        "default",
        &Secret::new("test".into()),
    )
    .unwrap();
    let lua = lua_named(
        &setup,
        "ext",
        "acme",
        "{ { id = \"listed\", protocol = \"openai-responses\", \
           base_url = \"http://127.0.0.1:1/v1\", context_window = 1000 }, \
           { id = \"rogue\", protocol = \"openai-responses\", \
           base_url = \"http://127.0.0.1:2/v1\", context_window = 1000 } }",
    );
    let notices = providers.add_lua(
        "acme-ext",
        &lua,
        &config(&setup, &[]),
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(providers.resolve("acme/listed").is_ok());
    assert!(providers.resolve("acme/rogue").is_err());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("acme-ext"));
}

#[test]
fn add_cached_admits_only_listed_urls_and_adds_nothing_no_extension_declares() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    assert!(providers.add_cached("ghost", vec![cached("m")]).is_none());
    assert!(providers.get("ghost").is_none());
    let notices = providers
        .add_cached(
            "acme",
            vec![
                serde_json::from_value(json!({"id": "m1", "protocol": "openai-responses",
                    "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}))
                .unwrap(),
                serde_json::from_value(json!({"id": "m2", "protocol": "openai-responses",
                    "base_url": "http://127.0.0.1:2/v1", "context_window": 1000}))
                .unwrap(),
            ],
        )
        .unwrap();
    assert!(providers.resolve("acme/m1").is_ok());
    assert!(providers.resolve("acme/m2").is_err());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(providers.extension_of("acme"), Some("acme-ext"));
}

#[test]
fn set_models_leaves_out_unlisted_urls_and_records_the_owner() {
    let setup = Setup::new();
    let mut providers = lua_only(
        &setup,
        "srclua",
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
    );
    let notices = providers.set_models(
        "acme",
        vec![
            serde_json::from_value(json!({"id": "m1", "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:1/v1", "context_window": 1000}))
            .unwrap(),
            serde_json::from_value(json!({"id": "m2", "protocol": "openai-responses",
                "base_url": "http://127.0.0.1:2/v1", "context_window": 1000}))
            .unwrap(),
        ],
    );
    assert!(providers.resolve("acme/m1").is_ok());
    assert!(providers.resolve("acme/m2").is_err());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(providers.extension_of("acme"), Some("acme-ext"));
    // No installed extension declares `ghost`: every model is left out,
    // with `ghost` standing in as the extension, and no owner is recorded.
    let notices = providers.set_models("ghost", vec![cached("m")]);
    assert!(providers.resolve("ghost/m").is_err());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(notices[0].extension.as_deref(), Some("ghost"));
    assert_eq!(providers.extension_of("ghost"), None);
}

#[test]
fn a_cached_lua_only_template_fills_from_its_extensions_setting() {
    let setup = Setup::new();
    let mut map = serde_json::Map::new();
    map.insert(
        "acme".to_owned(),
        serde_json::json!(["https://{workspace}/v1"]),
    );
    let manifest = declared_manifest("acme-ext", serde_json::Value::Object(map));
    let source = setup.source("srclua", &manifest, &[]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (mut providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    let template: config::ModelData = serde_json::from_value(json!({
        "id": "m", "protocol": "openai-responses",
        "base_url": "https://{workspace}/v1", "context_window": 1000,
    }))
    .unwrap();
    let notices = providers.add_cached("acme", vec![template]).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    let config = config(
        &setup,
        &["extensions.\"acme-ext\".settings.workspace=adb.example"],
    );
    let notices = providers.fill_placeholders(&config, &|_| None).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    let found = providers.resolve("acme/m").unwrap();
    assert_eq!(found.model.base_url, "https://adb.example/v1");
}

#[test]
fn add_session_drops_the_data_of_an_extension_rejected_for_its_lua() {
    use extensions::SessionExtensions;
    use std::sync::Arc;
    let setup = Setup::new();
    let mut cmap = serde_json::Map::new();
    cmap.insert("c".to_owned(), serde_json::json!(["http://127.0.0.1:1/v1"]));
    let c_manifest = declared_manifest("c-ext", serde_json::Value::Object(cmap));
    let c_source = setup.source(
        "c",
        &c_manifest,
        &[data_with("c", vec![model_at("m", "http://127.0.0.1:1/v1")])],
    );
    install(&setup.home(), &c_source, "0.1.0").unwrap();
    let mut dmap = serde_json::Map::new();
    dmap.insert("d".to_owned(), serde_json::json!(["http://127.0.0.1:1/v1"]));
    let d_manifest = declared_manifest("d-ext", serde_json::Value::Object(dmap));
    let d_source = setup.source(
        "d",
        &d_manifest,
        &[data_with("d", vec![model_at("m", "http://127.0.0.1:1/v1")])],
    );
    install(&setup.home(), &d_source, "0.1.0").unwrap();
    // The rejected extension's script registers the undeclared `rogue`
    // beside its hooks; its data was admitted, since loading runs no Lua.
    let c_dir = setup
        .home()
        .join("extensions")
        .join(config::dir_name("c-ext"));
    std::fs::write(
        {
            std::fs::create_dir_all((c_dir.join("providers/rogue.lua")).parent().unwrap()).unwrap();
            c_dir.join("providers/rogue.lua")
        },
        "fiber.provider(\"rogue\", { credential = { timeout = 1000, \
         run = function() return { token = \"t\", expires_at = 1893456000 } end } })\n",
    )
    .unwrap();
    let (mut providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.get("c").is_some());
    let config = config(&setup, &[]);
    let clock = fakes::clock::FakeClock::new();
    let locks: Arc<dyn contract::files::PathLock> = Arc::new(NoLock);
    let extensions = SessionExtensions::load(&setup.home(), &config, clock, locks, None);
    assert_eq!(extensions.rejected(), ["c-ext"]);
    let notices = providers.add_session(
        &extensions,
        &config,
        &fakes::children::grouped_output,
        &|_| None,
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(providers.get("c").is_none());
    assert!(providers.resolve("d/m").is_ok());
}

/// Installs extension `ext` with provider `provider`: the data file holds
/// `models` and `placeholders`, and the manifest declares `templates` for
/// the provider, which discovered models must match byte for byte.
fn installed_placeholders(
    setup: &Setup,
    ext: &str,
    provider: &str,
    templates: &[&str],
    placeholders: &serde_json::Value,
    models: &serde_json::Value,
) -> Providers {
    let mut declared = manifest(ext);
    let mut entries = serde_json::Map::new();
    entries.insert(provider.to_owned(), json!(templates));
    declared
        .as_object_mut()
        .unwrap()
        .insert("providers".to_owned(), serde_json::Value::Object(entries));
    let data = json!({
        "name": provider,
        "credential": { "env": "FIBER_TEST_UNSET_KEY" },
        "models": models,
        "placeholders": placeholders,
    });
    let source = setup.source("src", &declared, &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let (providers, notices) = Providers::load(&setup.home()).unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    providers
}

/// A `models()` returning one discovered model whose id joins `left` and
/// `right` around `@`, at `base_url`: what `models()` receives is read as
/// `arg`.
fn lua_join(left: &str, right: &str, base_url: &str) -> String {
    format!(
        "{{ {{ id = {left} .. \"@\" .. {right}, protocol = \"openai-responses\", \
         base_url = \"{base_url}\", context_window = 1000 }} }}"
    )
}

/// A Lua provider with no `credential` function whose `models()` is
/// `models_run`, which reads its argument as `arg`.
fn lua_bare_arg(
    setup: &Setup,
    dir: &str,
    provider: &str,
    models_run: &str,
) -> std::sync::Arc<extensions::LuaProvider> {
    let ext = setup.home().join(dir);
    write(
        &ext.join("providers").join(format!("{provider}.lua")),
        &format!(
            "fiber.provider(\"{provider}\", {{ \
             models = {{ timeout = 1000, run = function(arg) return {models_run} end }} }})\n"
        ),
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    extensions::LuaProvider::new(extension, provider)
}

/// A Lua provider with a `credential` function whose `models()` is
/// `models_run`, which reads its argument as `arg`.
fn lua_named_arg(
    setup: &Setup,
    dir: &str,
    provider: &str,
    models_run: &str,
) -> std::sync::Arc<extensions::LuaProvider> {
    let ext = setup.home().join(dir);
    write(
        &ext.join("providers").join(format!("{provider}.lua")),
        &format!(
            "fiber.provider(\"{provider}\", {{ \
             credential = {{ timeout = 1000, run = function() \
             return {{ token = \"test-token\", expires_at = 1893456000 }} end }}, \
             models = {{ timeout = 1000, run = function(arg) return {models_run} end }} }})\n"
        ),
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    extensions::LuaProvider::new(extension, provider)
}

/// No environment variable: every lookup is empty.
fn env_empty(_name: &str) -> Option<String> {
    None
}

/// The workspace variable serves a host with a scheme and slash to strip.
fn env_workspace(name: &str) -> Option<String> {
    (name == "FIBER_TEST_WORKSPACE").then(|| "https://e.example/".to_owned())
}

#[test]
fn models_receives_the_session_key_beside_the_workspace_host() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://{workspace}/v1"],
        &json!({"workspace": {"env": "FIBER_TEST_WORKSPACE"}}),
        &json!([]),
    );
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("k1".into())).unwrap();
    let config = config(
        &setup,
        &["extensions.\"acme-ext\".settings.workspace=h.example"],
    );
    let lua = lua_bare_arg(
        &setup,
        "ext",
        "acme",
        &lua_join(
            "arg.key",
            "arg.placeholders.workspace",
            "https://{workspace}/v1",
        ),
    );
    let home = setup.home();
    let (notices, cached) = fakes::within(
        "providers.add_lua",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            let cached = cached_ids(&home, "acme");
            (notices, cached)
        },
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(cached, ["k1@h.example"]);
}

#[test]
fn the_workspace_host_falls_back_to_the_environment() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://{workspace}/v1"],
        &json!({"workspace": {"env": "FIBER_TEST_WORKSPACE"}}),
        &json!([]),
    );
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("k1".into())).unwrap();
    let config = config(&setup, &[]);
    let lua = lua_bare_arg(
        &setup,
        "ext",
        "acme",
        &lua_join(
            "arg.key",
            "arg.placeholders.workspace",
            "https://{workspace}/v1",
        ),
    );
    let home = setup.home();
    let (notices, cached) = fakes::within(
        "providers.add_lua",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_workspace,
            );
            let cached = cached_ids(&home, "acme");
            (notices, cached)
        },
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(cached, ["k1@e.example"]);
}

#[test]
fn models_refused_refresh_with_client_keeps_cache_and_opens_nothing() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct AttendedBrowser(Arc<AtomicUsize>);

    impl extensions::Browser for AttendedBrowser {
        fn open(&self, _url: &str) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }

        fn show(&self, _url: &str, _code: &str) {}

        fn attended(&self) -> bool {
            true
        }
    }

    let setup = Setup::new();
    let marker = setup.root().join("credential-source");
    write(&marker, "present");
    let mut package_manifest = manifest("acme-ext");
    package_manifest["providers"] =
        json!({"acme": ["https://vendor.example/v1", "http://127.0.0.1:1/v1"]});
    let data = json!({
        "name": "acme",
        "credential_label": {
            "names": "test account",
            "default": "default",
            "credential_paths": [{"path": marker.display().to_string()}]
        },
        "models": [{
            "id": "cached-model",
            "protocol": "openai-responses",
            "base_url": "https://vendor.example/v1",
            "context_window": 1000
        }]
    });
    let source = setup.source("credentialed", &package_manifest, &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    stale(&setup.home(), "acme", &["cached-model"]);
    let (mut providers, load_notices) = Providers::load(&setup.home()).unwrap();
    assert!(load_notices.is_empty(), "{load_notices:?}");

    let ext = setup.home().join("ext");
    write(
        &ext.join("providers/acme.lua"),
        r#"fiber.provider("acme", {
          credential = { timeout = 1000, run = function()
            local result = host.oauth.refresh(function(stored)
              if stored == nil then
                host.oauth.open("https://login.example")
                return { token = "login-token", expires_at = 4102444800 }
              end
              return stored
            end)
            return { token = result.token, expires_at = result.expires_at }
          end },
          models = { timeout = 1000, run = function()
            return {{ id = "unexpected-model", protocol = "openai-responses",
                      base_url = "https://vendor.example/v1", context_window = 1000 }}
          end },
        })"#,
    );
    let opens = Arc::new(AtomicUsize::new(0));
    let extension = Arc::new(
        extensions::LuaExtension::new(
            "acme-ext",
            ext,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_browser(Arc::new(AttendedBrowser(Arc::clone(&opens)))),
    );
    let lua = extensions::LuaProvider::new(extension, "acme");
    let config = config(&setup, &[]);
    let admitted = providers.add_lua(
        "acme-ext",
        &lua,
        &config,
        &fakes::children::grouped_output,
        &env_empty,
    );
    assert!(admitted.is_empty(), "{admitted:?}");

    let started = extensions::refresh_lists(
        &[Arc::clone(&lua)],
        &providers,
        &config,
        None,
        &fakes::children::grouped_output,
        &env_empty,
    );
    assert_eq!(started.len(), 1, "the stale list gets one refresh attempt");
    let (name, handle) = started.into_iter().next().unwrap();
    assert_eq!(name, "acme");
    let error = fakes::within(
        "models refused credential refresh",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || handle.join().unwrap().unwrap_err(),
    );
    assert_eq!(error.code(), ErrorCode::ExtensionFailed);
    assert_eq!(opens.load(Ordering::SeqCst), 0, "refresh never opens login");
    assert_eq!(cached_ids(&setup.home(), "acme"), ["cached-model"]);

    let file = config::CredentialFile::new(&setup.home(), "acme", "default").unwrap();
    file.try_lock()
        .unwrap()
        .unwrap()
        .write(&serde_json::Value::Null)
        .unwrap();
    let started = extensions::refresh_lists(
        &[Arc::clone(&lua)],
        &providers,
        &config,
        None,
        &fakes::children::grouped_output,
        &env_empty,
    );
    assert_eq!(started.len(), 1, "the stale list gets one refresh attempt");
    let (name, handle) = started.into_iter().next().unwrap();
    assert_eq!(name, "acme");
    let error = fakes::within(
        "models refused null credential refresh",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || handle.join().unwrap().unwrap_err(),
    );
    assert_eq!(error.code(), ErrorCode::ExtensionFailed);
    assert_eq!(opens.load(Ordering::SeqCst), 0, "refresh never opens login");
    assert_eq!(cached_ids(&setup.home(), "acme"), ["cached-model"]);
}

#[test]
fn models_receives_token_and_headers_at_the_fake_vendor() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://vendor.example/v1"],
        &json!({}),
        &json!([]),
    );
    config::store_credential(
        &setup.home(),
        "acme",
        "default",
        &Secret::new("stored".into()),
    )
    .unwrap();
    let host = extensions::HostScript::new(
        vec![extensions::HttpEntry {
            request: json!({
                "url": "https://vendor.example/v1/models",
                "headers": {
                    "authorization": "Bearer vendor-test-token",
                    "chatgpt-account-id": "vendor-test-account"
                }
            }),
            reply: Ok((
                200,
                br#"[{"id":"vendor-model","protocol":"openai-responses","base_url":"https://vendor.example/v1","context_window":1000}]"#.to_vec(),
            )),
        }],
        Vec::new(),
        Vec::new(),
    );
    let ext = setup.home().join("ext");
    write(
        &ext.join("providers/acme.lua"),
        r#"fiber.provider("acme", {
          credential = { timeout = 1000, run = function()
            return { token = "vendor-test-token", expires_at = 4102444800,
                     headers = { ["chatgpt-account-id"] = "vendor-test-account" } }
          end },
          models = { timeout = 1000, run = function(arg)
            local reply = host.http({
              url = "https://vendor.example/v1/models",
              headers = {
                authorization = "Bearer " .. arg.token,
                ["chatgpt-account-id"] = arg.headers["chatgpt-account-id"],
              },
            })
            return json.decode(reply.body)
          end },
        })"#,
    );
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "acme-ext",
            ext,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let lua = extensions::LuaProvider::new(extension, "acme");
    let config = config(&setup, &[]);
    let (notices, cached) = fakes::within(
        "providers.add_lua credentialed models",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            let cached = config::read_model_cache(&setup.home(), "acme")
                .unwrap()
                .map(|models| models.into_iter().map(|model| model.id).collect::<Vec<_>>());
            (notices, cached)
        },
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(cached, Some(vec!["vendor-model".to_owned()]));
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn models_refresh_lists_returns_before_expired_credential_refresh_completes() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
        &json!({}),
        &json!([]),
    );
    stale(&setup.home(), "acme", &["cached-model"]);
    let file = config::CredentialFile::new(&setup.home(), "acme", "default").unwrap();
    file.try_lock()
        .unwrap()
        .unwrap()
        .write(&json!({"token":"expired-token","expires_at":1,"refresh_token":"fake-refresh"}))
        .unwrap();
    let endpoint =
        fakes::ProviderServer::start([fakes::Response::status(200, "refreshed")]).unwrap();
    endpoint.hold();
    let refresh_url = format!("{}/refresh", endpoint.url());
    let extension_dir = setup.home().join("ext");
    write(
        &extension_dir.join("providers/acme.lua"),
        &format!(
            "fiber.provider(\"acme\", {{\n\
             credential = {{ timeout = 30000, run = function()\n\
             local fresh = host.oauth.refresh(function(stored)\n\
             assert(stored.token == \"expired-token\")\n\
             host.http({{ url = \"{refresh_url}\", method = \"POST\" }})\n\
             return {{ token = \"fresh-token\", expires_at = 4102444800 }}\n\
             end)\n\
             return fresh\n\
             end }},\n\
             models = {{ timeout = 5000, run = function() return {{{{ id = \"fresh-model\",\n\
             protocol = \"openai-responses\", base_url = \"http://127.0.0.1:1/v1\",\n\
             context_window = 1000 }}}} end }},\n\
             }})"
        ),
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        extension_dir,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    let lua = extensions::LuaProvider::new(extension, "acme");
    let config = config(&setup, &[]);
    let (returned_tx, returned_rx) = std::sync::mpsc::channel();
    let refresh = std::thread::spawn(move || {
        let started = extensions::refresh_lists(
            &[lua],
            &providers,
            &config,
            None,
            &fakes::children::grouped_output,
            &env_empty,
        );
        returned_tx.send(started).unwrap();
    });

    assert!(endpoint.await_requests(1, Deadline::after(MUST_SUCCEED_WITHIN)));
    let returned_while_blocked = Deadline::after(MUST_SUCCEED_WITHIN).recv(&returned_rx).ok();
    let completed_while_blocked = returned_while_blocked.is_some();
    endpoint.release();
    let returned = returned_while_blocked
        .or_else(|| Deadline::after(MUST_SUCCEED_WITHIN).recv(&returned_rx).ok());
    fakes::within(
        "refresh_lists caller join",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || refresh.join().unwrap(),
    );

    assert!(
        completed_while_blocked,
        "refresh_lists returns while the expired-token refresh endpoint is blocked"
    );
    let started = returned.expect("refresh_lists eventually returns after endpoint release");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].0, "acme");
    for (_, handle) in started {
        fakes::within(
            "expired credential model refresh join",
            Deadline::after(MUST_SUCCEED_WITHIN),
            move || handle.join().unwrap(),
        )
        .unwrap();
    }
    assert_eq!(endpoint.requests()[0].path, "/refresh");
    assert_eq!(cached_ids(&setup.home(), "acme"), ["fresh-model"]);
}

#[test]
fn models_refreshes_expired_credential_once_and_sends_new_token() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://vendor.example/v1"],
        &json!({}),
        &json!([]),
    );
    let file = config::CredentialFile::new(&setup.home(), "acme", "default").unwrap();
    file.try_lock()
        .unwrap()
        .unwrap()
        .write(&json!({"token":"old-token","expires_at":1,"refresh_token":"fake-refresh"}))
        .unwrap();
    let host = extensions::HostScript::new(
        vec![extensions::HttpEntry {
            request: json!({
                "url": "https://vendor.example/v1/models",
                "headers": {
                    "authorization": "Bearer refreshed-token",
                    "chatgpt-account-id": "refreshed-account"
                }
            }),
            reply: Ok((
                200,
                br#"[{"id":"refreshed-model","protocol":"openai-responses","base_url":"https://vendor.example/v1","context_window":1000}]"#.to_vec(),
            )),
        }],
        Vec::new(),
        Vec::new(),
    );
    let ext = setup.home().join("ext");
    write(
        &ext.join("providers/acme.lua"),
        r#"local credential_calls = 0
fiber.provider("acme", {
  credential = { timeout = 1000, run = function()
    credential_calls = credential_calls + 1
    local fresh = host.oauth.refresh(function(stored)
      assert(stored.token == "old-token")
      return { token = "refreshed-token", expires_at = 4102444800,
               headers = { ["chatgpt-account-id"] = "refreshed-account" } }
    end)
    return fresh
  end },
  models = { timeout = 1000, run = function(arg)
    assert(credential_calls == 1)
    local reply = host.http({
      url = "https://vendor.example/v1/models",
      headers = {
        authorization = "Bearer " .. arg.token,
        ["chatgpt-account-id"] = arg.headers["chatgpt-account-id"],
      },
    })
    return json.decode(reply.body)
  end },
})"#,
    );
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "acme-ext",
            ext,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let lua = extensions::LuaProvider::new(extension, "acme");
    let config = config(&setup, &[]);
    let (notices, cached) = fakes::within(
        "providers.add_lua with expired credential",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            let cached = cached_ids(&setup.home(), "acme");
            (notices, cached)
        },
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(cached, ["refreshed-model"]);
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn a_failed_credential_keeps_the_cached_list_with_one_extension_failed() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
        &json!({}),
        &json!([]),
    );
    stale(&setup.home(), "acme", &["old"]);
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("k1".into())).unwrap();
    let ext = setup.home().join("ext");
    write(
        &ext.join("providers/acme.lua"),
        r#"fiber.provider("acme", {
  credential = { timeout = 1000, run = function() error("login required") end },
  models = { timeout = 1000, run = function() error("models ran") end },
})"#,
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    let lua = extensions::LuaProvider::new(extension, "acme");
    let config = config(&setup, &[]);
    let mut failures = fakes::within(
        "refresh with a failing credential",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            extensions::refresh_lists(
                &[lua],
                &providers,
                &config,
                None,
                &fakes::children::grouped_output,
                &env_empty,
            )
            .into_iter()
            .filter_map(|(_, handle)| handle.join().unwrap().err())
            .collect::<Vec<_>>()
        },
    );
    assert_eq!(failures.len(), 1, "{failures:?}");
    let failure = failures.remove(0);
    assert_eq!(failure.code(), ErrorCode::ExtensionFailed);
    assert_eq!(
        failure.to_string(),
        "`acme-ext`: model discovery could not refresh the stored credential"
    );
    assert_eq!(cached_ids(&setup.home(), "acme"), ["old"]);
}

#[test]
fn a_failed_credential_with_no_list_is_named_as_why_the_model_is_missing() {
    let setup = Setup::new();
    let mut providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
        &json!({}),
        &json!([]),
    );
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("k1".into())).unwrap();
    let ext = setup.home().join("ext");
    write(
        &ext.join("providers/acme.lua"),
        r#"fiber.provider("acme", {
  credential = { timeout = 1000, run = function() error("login required") end },
  models = { timeout = 1000, run = function() error("models ran") end },
})"#,
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    let lua = extensions::LuaProvider::new(extension, "acme");
    let config = config(&setup, &[]);
    let (notices, asked, other) = fakes::within(
        "add_lua with a failing credential",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            let asked = providers.unlisted_for_credential(Some("acme/m"), &config);
            let other = providers.unlisted_for_credential(Some("other/m"), &config);
            (
                notices,
                asked.map(|(data, _)| data.name),
                other.map(|(data, _)| data.name),
            )
        },
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert_eq!(asked.as_deref(), Some("acme"));
    assert_eq!(other, None);
}

#[test]
fn a_token_discovery_fetched_starts_no_refresh_on_its_first_request_read() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["http://127.0.0.1:1/v1"],
        &json!({}),
        &json!([]),
    );
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("k1".into())).unwrap();
    let clock = fakes::clock::FakeClock::new();
    // Due for an early refresh, and not expired.
    let expires = clock
        .wall()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 120;
    let ext = setup.home().join("ext");
    write(
        &ext.join("providers/acme.lua"),
        &format!(
            "local calls = 0\n\
             fiber.provider(\"acme\", {{\n\
             credential = {{ timeout = 1000, run = function()\n\
             calls = calls + 1\n\
             return {{ token = \"token-\" .. calls, expires_at = {expires} }}\n\
             end }},\n\
             models = {{ timeout = 1000, run = function() return {{{{ id = \"m\",\n\
             protocol = \"openai-responses\", base_url = \"http://127.0.0.1:1/v1\",\n\
             context_window = 1000 }}}} end }},\n\
             }})"
        ),
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        clock,
    ));
    let lua = extensions::LuaProvider::new(extension, "acme");
    let config = config(&setup, &[]);
    let tokens = fakes::within(
        "discovery then three token reads",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            assert!(notices.is_empty(), "{notices:?}");
            let pair = pair("acme", "default");
            (0..3)
                .map(|_| {
                    let token = lua.token(&pair).unwrap().expose().to_owned();
                    assert!(lua.await_idle(&pair, MUST_SUCCEED_WITHIN));
                    token
                })
                .collect::<Vec<_>>()
        },
    );
    // The second read is the first that may refresh early.
    assert_eq!(tokens, ["token-1", "token-1", "token-2"]);
}

#[test]
fn models_receives_no_key_for_a_provider_that_registers_credential() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://h.example/v1"],
        &json!({}),
        &json!([]),
    );
    // A stored key must not reach `models()`: the provider registers
    // `credential()`, so its argument carries no key.
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("k1".into())).unwrap();
    let lua = lua_named_arg(
        &setup,
        "ext",
        "acme",
        &lua_join("tostring(arg.key)", "\"static\"", "https://h.example/v1"),
    );
    let config = config(&setup, &[]);
    let home = setup.home();
    let (notices, cached) = fakes::within(
        "providers.add_lua",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            let cached = cached_ids(&home, "acme");
            (notices, cached)
        },
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(cached, ["nil@static"]);
}

#[test]
fn models_without_credential_callback_gets_no_token_or_headers() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://h.example/v1"],
        &json!({}),
        &json!([]),
    );
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("key".into())).unwrap();
    let lua = lua_bare_arg(
        &setup,
        "ext",
        "acme",
        "{{ id = tostring(arg.token) .. '_' .. tostring(arg.headers), \
          protocol = 'openai-responses', base_url = 'https://h.example/v1', \
          context_window = 1000 }}",
    );
    let config = config(&setup, &[]);
    let home = setup.home();
    let (notices, cached) = fakes::within(
        "provider without credential callback",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            let cached = config::read_model_cache(&home, "acme")
                .unwrap()
                .map(|models| models.into_iter().map(|model| model.id).collect::<Vec<_>>());
            (notices, cached)
        },
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(cached, Some(vec!["nil_nil".to_owned()]));
}

#[test]
fn models_is_not_called_while_the_workspace_has_no_value() {
    let setup = Setup::new();
    let models = json!([{ "id": "m", "protocol": "openai-responses",
        "base_url": "https://{workspace}/v1", "context_window": 1000 }]);
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://{workspace}/v1"],
        &json!({"workspace": {"env": "FIBER_TEST_WORKSPACE"}}),
        &models,
    );
    let lua = lua_bare(&setup, "ext", "acme", "error(\"must not run\")");
    let home = setup.home();
    let (mut providers, notices, config) = fakes::within(
        "providers.add_lua",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let config = config(&setup, &[]);
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            (providers, notices, config)
        },
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(
        config::read_model_cache(&home, "acme").unwrap().is_none(),
        "no discovery ran, so no copy was written"
    );
    let notices = providers.fill_placeholders(&config, &env_empty).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ModelUnconfigured);
    assert!(providers.resolve("acme/m").is_err());
}

#[test]
fn models_is_not_called_while_the_workspace_is_not_a_host() {
    let setup = Setup::new();
    let models = json!([{ "id": "m", "protocol": "openai-responses",
        "base_url": "https://{workspace}/v1", "context_window": 1000 }]);
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://{workspace}/v1"],
        &json!({"workspace": {"env": "FIBER_TEST_WORKSPACE"}}),
        &models,
    );
    let lua = lua_bare(&setup, "ext", "acme", "error(\"must not run\")");
    let home = setup.home();
    let (mut providers, notices, config) = fakes::within(
        "providers.add_lua",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            let config = config(&setup, &["extensions.\"acme-ext\".settings.workspace=a/b"]);
            let notices = providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            );
            (providers, notices, config)
        },
    );
    assert!(notices.is_empty(), "{notices:?}");
    assert!(
        config::read_model_cache(&home, "acme").unwrap().is_none(),
        "no discovery ran, so no copy was written"
    );
    let notices = providers.fill_placeholders(&config, &env_empty).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ModelUnconfigured);
    assert!(
        !notices[0].message.contains("a/b"),
        "the notice never repeats the value: {}",
        notices[0].message
    );
    assert!(providers.resolve("acme/m").is_err());
}

#[test]
fn refresh_lists_passes_the_key_and_host_to_the_thread() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://{workspace}/v1"],
        &json!({"workspace": {"env": "FIBER_TEST_WORKSPACE"}}),
        &json!([]),
    );
    stale(&setup.home(), "acme", &["old"]);
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("k1".into())).unwrap();
    let config = config(
        &setup,
        &["extensions.\"acme-ext\".settings.workspace=h.example"],
    );
    let lua = lua_bare_arg(
        &setup,
        "ext",
        "acme",
        &lua_join(
            "arg.key",
            "arg.placeholders.workspace",
            "https://{workspace}/v1",
        ),
    );
    let started = fakes::within(
        "refresh_lists",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            extensions::refresh_lists(
                &[lua],
                &providers,
                &config,
                Some(DAY),
                &fakes::children::grouped_output,
                &env_empty,
            )
        },
    );
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].0, "acme");
    for (_, handle) in started {
        fakes::within(
            "handle.join",
            Deadline::after(fakes::MUST_SUCCEED_WITHIN),
            move || handle.join().unwrap(),
        )
        .unwrap();
    }
    assert_eq!(cached_ids(&setup.home(), "acme"), ["k1@h.example"]);
}

#[test]
fn refresh_lists_starts_nothing_while_the_workspace_has_no_value() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://{workspace}/v1"],
        &json!({"workspace": {"env": "FIBER_TEST_WORKSPACE"}}),
        &json!([]),
    );
    stale(&setup.home(), "acme", &["old"]);
    config::store_credential(&setup.home(), "acme", "default", &Secret::new("k1".into())).unwrap();
    let config = config(&setup, &[]);
    let lua = lua_bare_arg(
        &setup,
        "ext",
        "acme",
        &lua_join(
            "arg.key",
            "arg.placeholders.workspace",
            "https://{workspace}/v1",
        ),
    );
    let started = fakes::within(
        "refresh_lists",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            extensions::refresh_lists(
                &[lua],
                &providers,
                &config,
                Some(DAY),
                &fakes::children::grouped_output,
                &env_empty,
            )
        },
    );
    assert!(started.is_empty());
    assert_eq!(cached_ids(&setup.home(), "acme"), ["old"]);
}

#[test]
fn models_arg_debug_never_prints_the_key() {
    let arg = ModelsArg {
        key: Some(Secret::new("k1".into())),
        placeholders: [("workspace".to_owned(), "h.example".to_owned())]
            .into_iter()
            .collect(),
        token: None,
        headers: None,
    };
    let printed = format!("{arg:?}");
    assert!(!printed.contains("k1"), "{printed}");
}

#[test]
fn models_failure_notice_and_debug_redact_token_and_headers() {
    let token = "model-token-secret";
    let header = "model-header-secret";
    let arg = ModelsArg {
        key: None,
        placeholders: Default::default(),
        token: Some(Secret::new(token.into())),
        headers: Some(
            [("x-model-secret".to_owned(), Secret::new(header.into()))]
                .into_iter()
                .collect(),
        ),
    };
    let debug = format!("{arg:?}");
    assert!(!debug.contains(token), "{debug}");
    assert!(!debug.contains(header), "{debug}");

    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://h.example/v1"],
        &json!({}),
        &json!([]),
    );
    config::store_credential(
        &setup.home(),
        "acme",
        "default",
        &Secret::new("stored".into()),
    )
    .unwrap();
    let ext = setup.home().join("ext");
    write(
        &ext.join("providers/acme.lua"),
        r#"fiber.provider("acme", {
  credential = { timeout = 1000, run = function()
    return { token = "model-token-secret", expires_at = 4102444800,
             headers = { ["x-model-secret"] = "model-header-secret" } }
  end },
  models = { timeout = 1000, run = function(arg)
    error("saw " .. arg.token .. " " .. arg.headers["x-model-secret"])
  end },
})"#,
    );
    let extension = std::sync::Arc::new(extensions::LuaExtension::new(
        "acme-ext",
        ext,
        setup.home(),
        fakes::clock::FakeClock::new(),
    ));
    let lua = extensions::LuaProvider::new(extension, "acme");
    let config = config(&setup, &[]);
    let notices = fakes::within(
        "credentialed models failure",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            )
        },
    );
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert!(!notices[0].message.contains(token), "{:?}", notices[0]);
    assert!(!notices[0].message.contains(header), "{:?}", notices[0]);
}

#[test]
fn a_models_failure_redacts_the_key() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://h.example/v1"],
        &json!({}),
        &json!([]),
    );
    config::store_credential(
        &setup.home(),
        "acme",
        "default",
        &Secret::new("dapi-secret".into()),
    )
    .unwrap();
    let lua = lua_bare_arg(&setup, "ext", "acme", "error(\"saw \" .. arg.key)");
    let arg = ModelsArg {
        key: Some(Secret::new("dapi-secret".into())),
        placeholders: std::collections::BTreeMap::new(),
        token: None,
        headers: None,
    };
    let err = fakes::within(
        "lua.list_models",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || lua.list_models(&arg),
    )
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("[redacted]"), "{text}");
    assert!(!text.contains("dapi-secret"), "{text}");
    let lua = lua_bare_arg(&setup, "ext", "acme", "error(\"saw \" .. arg.key)");
    let config = config(&setup, &[]);
    let notices = fakes::within(
        "providers.add_lua",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            )
        },
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert!(
        notices[0].message.contains("[redacted]"),
        "{}",
        notices[0].message
    );
    assert!(
        !notices[0].message.contains("dapi-secret"),
        "{}",
        notices[0].message
    );
}

#[test]
fn a_models_non_list_return_redacts_the_key() {
    let setup = Setup::new();
    let providers = installed_placeholders(
        &setup,
        "acme-ext",
        "acme",
        &["https://h.example/v1"],
        &json!({}),
        &json!([]),
    );
    config::store_credential(
        &setup.home(),
        "acme",
        "default",
        &Secret::new("dapi-secret".into()),
    )
    .unwrap();
    let lua = lua_bare_arg(&setup, "ext", "acme", "arg.key");
    let arg = ModelsArg {
        key: Some(Secret::new("dapi-secret".into())),
        placeholders: std::collections::BTreeMap::new(),
        token: None,
        headers: None,
    };
    let err = fakes::within(
        "lua.list_models",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || lua.list_models(&arg),
    )
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("[redacted]"), "{text}");
    assert!(!text.contains("dapi-secret"), "{text}");
    let lua = lua_bare_arg(&setup, "ext", "acme", "arg.key");
    let config = config(&setup, &[]);
    let notices = fakes::within(
        "providers.add_lua",
        Deadline::after(fakes::MUST_SUCCEED_WITHIN),
        move || {
            let mut providers = providers;
            providers.add_lua(
                "acme-ext",
                &lua,
                &config,
                &fakes::children::grouped_output,
                &env_empty,
            )
        },
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].code, ErrorCode::ExtensionFailed);
    assert!(
        notices[0].message.contains("[redacted]"),
        "{}",
        notices[0].message
    );
    assert!(
        !notices[0].message.contains("dapi-secret"),
        "{}",
        notices[0].message
    );
}

#[test]
fn vendor_row_is_cautious_when_declared_provider_data_is_missing() {
    let setup = Setup::new();
    let mut package_manifest = manifest("vendor-only");
    package_manifest["providers"] = json!({"fake": ["http://127.0.0.1:1/v1"]});
    let extension_dir = setup.source("vendor-only", &package_manifest, &[]);
    assert!(!extension_dir.join("providers/fake.json").exists());

    let vendor_rows: Vec<ModelData> = serde_json::from_value(json!([
        {
            "id": "vendor-only",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1"
        },
        {
            "id": "empty-thinking",
            "protocol": "openai-responses",
            "base_url": "http://127.0.0.1:1/v1",
            "thinking_levels": []
        }
    ]))
    .unwrap();
    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &extension_dir,
        "fake",
        vendor_rows,
        false,
    );

    assert_eq!(admitted.len(), 2, "the vendor-listed rows are retained");
    for model in &admitted {
        assert!(model.is_new);
        assert_eq!(model.input, ["text"]);
        assert!(model.thinking_levels.is_empty());
        assert!(model.thinking_default.is_none());
        assert_eq!(model.context_window, Some(128_000));
        assert_eq!(model.max_output_tokens, Some(8_192));
        assert!(model.cost.is_none());
    }
}

#[test]
fn vendor_row_keeps_declared_thinking_when_catalog_data_is_missing() {
    let setup = Setup::new();
    let extension_dir = setup.source(
        "declared-thinking",
        &manifest("declared-thinking"),
        &[json!({
            "name": "fake",
            "credential": {"env": "FIBER_TEST_UNSET_KEY"},
            "models": [],
            "models_dev": {"source": "fake"}
        })],
    );
    let vendor_row: ModelData = serde_json::from_value(json!({
        "id": "vendor-only",
        "protocol": "openai-responses",
        "base_url": "http://127.0.0.1:1/v1",
        "thinking_levels": ["low", "high"],
        "thinking_default": "high",
        "context_window": 32_000,
        "max_output_tokens": 4_000,
        "input": ["text", "image"],
        "cost": {"input": 0.1, "output": 0.2}
    }))
    .unwrap();

    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &extension_dir,
        "fake",
        vec![vendor_row],
        false,
    );

    assert_eq!(admitted.len(), 1);
    let model = &admitted[0];
    assert!(model.is_new);
    assert_eq!(
        model.thinking_levels,
        [contract::ThinkingLevel::Low, contract::ThinkingLevel::High]
    );
    assert_eq!(model.thinking_default, Some(contract::ThinkingLevel::High));
    assert_eq!(model.input, ["text", "image"]);
    assert_eq!(model.context_window, Some(32_000));
    assert_eq!(model.max_output_tokens, Some(4_000));
    assert_eq!(
        model.cost,
        Some(contract::provider::Cost {
            input: 0.1,
            output: 0.2,
            cache_read: None,
            cache_write: None,
            tiers: Vec::new(),
        })
    );
}

#[test]
fn disabled_catalog_load_rejects_malformed_provider_models_before_admission() {
    let setup = Setup::new();
    let data = provider("broken", &["m"]);
    let source = setup.source("broken", &manifest("broken"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let mut malformed = provider("broken", &["m"]);
    malformed["models"][0]["protocol"] = json!("not-a-protocol");
    let installed = config::installed_dir(&setup.home(), "broken").unwrap();
    write(
        &installed.join("providers/broken.json"),
        &malformed.to_string(),
    );
    for setting in [
        "model_lists.models_dev=false",
        "model_lists.models_dev=true",
    ] {
        let configuration = config(&setup, &[setting]);
        let loaded = Providers::load_enabled(&setup.home(), &configuration);

        assert!(
            matches!(loaded, Err(extensions::Error::Config(_))),
            "{setting}: {loaded:?}"
        );
    }
}

#[test]
fn disabled_unpinned_malformed_provider_is_skipped_but_pinned_copy_fails() {
    let setup = Setup::new();
    let mut ext_manifest = manifest("disabled-malformed");
    ext_manifest["providers"] = json!({});
    let source = setup.source("disabled-malformed", &ext_manifest, &[]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let installed = config::installed_dir(&setup.home(), "disabled-malformed").unwrap();
    write(&installed.join("providers/acme.json"), "not JSON");
    let configuration = config(&setup, &["extensions.disabled-malformed.enabled=false"]);

    let (_, unpinned_notices) = Providers::load_enabled(&setup.home(), &configuration).unwrap();
    assert!(
        unpinned_notices
            .iter()
            .all(|notice| notice.code != ErrorCode::ExtensionFailed),
        "disabled unpinned extensions with no declared providers are skipped: {unpinned_notices:?}"
    );

    common::declare(&setup, &manifest("disabled-malformed"));
    write(
        &setup.workspace().join("pkg/providers/acme.json"),
        "not JSON",
    );
    let clock = fakes::clock::FakeClock::new();
    let item = declared_items(&setup.workspace(), &*clock)
        .unwrap()
        .into_iter()
        .find(|item| item.kind == OfferedKind::Extension)
        .unwrap();
    let digest = hash(&mut Index::load(&setup.home()), &item).unwrap();
    Store::new(&setup.home(), &common::project(), clock.clone())
        .approve(&item, &digest)
        .unwrap();
    let pinned = RepositorySet::load_pinned(
        &setup.home(),
        &common::project(),
        &setup.workspace(),
        clock,
        None,
    );

    let pinned_load = Providers::load_repository(&setup.home(), &configuration, &pinned);
    assert!(
        matches!(pinned_load, Err(Error::Config(_))),
        "the approved pinned copy reads the malformed provider file: {pinned_load:?}"
    );
}

#[test]
fn shared_projection_preserves_admission_and_application() {
    use std::collections::{BTreeMap, BTreeSet};

    let setup = Setup::new();
    let mut alpha = provider("alpha", &["generated"]);
    alpha["models_dev"] = json!({
        "source": "alpha-catalog",
        "pins": {"generated": ["name", "context_window"]}
    });
    alpha["models"][0]["name"] = json!("Generated package");
    alpha["models"][0]["context_window"] = json!(4096);
    alpha["models"][0]["max_output_tokens"] = json!(256);
    alpha["models"][0]["input"] = json!(["text"]);

    let mut beta = provider("beta", &["beta-static"]);
    beta["models_dev"] = json!({"source": "beta-catalog"});
    beta["models"][0]["name"] = json!("Beta package");
    beta["models"][0]["context_window"] = json!(2048);

    let source = setup.source("multi", &manifest("multi"), &[alpha, beta]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let cached_rows = |ids: &[&str]| {
        ids.iter()
            .map(|id| {
                json!({
                    "id": id,
                    "protocol": "openai-responses",
                    "base_url": "http://127.0.0.1:1/v1"
                })
            })
            .collect::<Vec<_>>()
    };
    let cached_models = |ids: &[&str]| serde_json::from_value(json!(cached_rows(ids))).unwrap();
    write_model_cache(
        &setup.home(),
        "alpha",
        &json!(cached_rows(&["generated", "catalog", "blocked"])),
    )
    .unwrap();
    write_model_cache(
        &setup.home(),
        "beta",
        &json!(cached_rows(&["beta-static", "beta-dynamic"])),
    )
    .unwrap();
    fakes::write_models_dev(
        &setup.home(),
        &nested_catalog_bytes(&[("alpha-catalog", json!({"generated":{"name":"Fetched generated","limit":{"context":8192,"output":512},"modalities":{"input":["text","image"],"output":["text"]},"status":"active"},"catalog":{"name":"Catalog from first pass","limit":{"context":16384,"output":128},"modalities":{"input":["text"],"output":["text"]},"status":"active","tool_call":true},"blocked":{"modalities":{"output":["image"]},"tool_call":true}})), ("beta-catalog", json!({"beta-static":{"modalities":{"output":["text"]},"tool_call":true},"beta-dynamic":{"name":"Beta from first pass","limit":{"context":8192,"output":512},"modalities":{"input":["text"],"output":["text"]},"tool_call":true}}))]),
    )
    .unwrap();

    let enabled = config(&setup, &["model_lists.models_dev=true"]);
    let (mut providers, notices) = Providers::load_repository(
        &setup.home(),
        &enabled,
        &extensions::RepositorySet::default(),
    )
    .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers.names().collect::<BTreeSet<_>>(),
        ["alpha", "beta"].into_iter().collect()
    );
    let rows = |registry: &Providers, name: &str| {
        registry
            .get(name)
            .unwrap()
            .models
            .iter()
            .map(|model| {
                (
                    model.id.clone(),
                    (
                        model.name.clone(),
                        model.context_window,
                        model.max_output_tokens,
                        model.input.clone(),
                        model.is_new,
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(
        rows(&providers, "alpha"),
        BTreeMap::from([
            (
                "generated".to_owned(),
                (
                    Some("Generated package".to_owned()),
                    Some(4096),
                    Some(512),
                    vec!["text".to_owned(), "image".to_owned()],
                    false,
                ),
            ),
            (
                "catalog".to_owned(),
                (
                    Some("Catalog from first pass".to_owned()),
                    Some(16384),
                    Some(128),
                    vec!["text".to_owned()],
                    false,
                ),
            ),
        ])
    );
    assert_eq!(
        rows(&providers, "beta"),
        BTreeMap::from([
            (
                "beta-static".to_owned(),
                (
                    Some("Beta package".to_owned()),
                    Some(2048),
                    None,
                    Vec::new(),
                    false,
                ),
            ),
            (
                "beta-dynamic".to_owned(),
                (
                    Some("Beta from first pass".to_owned()),
                    Some(8192),
                    Some(512),
                    vec!["text".to_owned()],
                    false,
                ),
            ),
        ])
    );

    let initial_apply = extensions::models_dev::apply(
        &setup.home(),
        true,
        None,
        fakes::clock::FakeClock::new().wall(),
        &mut providers,
    );
    assert!(
        initial_apply.notices.is_empty(),
        "{:?}",
        initial_apply.notices
    );
    assert!(
        initial_apply.deprecated.is_empty(),
        "{:?}",
        initial_apply.deprecated
    );
    assert_eq!(
        rows(&providers, "alpha")["catalog"].0.as_deref(),
        Some("Catalog from first pass")
    );
    assert_eq!(
        rows(&providers, "beta")["beta-dynamic"].0.as_deref(),
        Some("Beta from first pass")
    );

    fakes::write_models_dev(
        &setup.home(),
        &nested_catalog_bytes(&[("alpha-catalog", json!({"generated":{"name":"Changed generated","limit":{"context":99999,"output":999},"modalities":{"input":["image"],"output":["text"]},"status":"deprecated"},"catalog":{"name":"Changed after load","limit":{"context":99999,"output":999},"modalities":{"input":["image"],"output":["text"]},"status":"deprecated","tool_call":true},"blocked":{"modalities":{"output":["text"]},"tool_call":true}})), ("beta-catalog", json!({"beta-static":{"name":"Changed beta","limit":{"context":99999},"modalities":{"input":["image"],"output":["text"]},"tool_call":true},"beta-dynamic":{"name":"Changed beta dynamic","limit":{"context":99999,"output":999},"modalities":{"input":["image"],"output":["text"]},"status":"deprecated","tool_call":true}}))]),
    )
    .unwrap();
    providers.set_models_with_catalog(
        &setup.home(),
        true,
        "alpha",
        cached_models(&["generated", "catalog", "blocked"]),
    );
    providers.set_models_with_catalog(
        &setup.home(),
        true,
        "beta",
        cached_models(&["beta-static", "beta-dynamic"]),
    );
    let applied = extensions::models_dev::apply(
        &setup.home(),
        true,
        None,
        fakes::clock::FakeClock::new().wall(),
        &mut providers,
    );
    assert!(applied.notices.is_empty(), "{:?}", applied.notices);
    assert_eq!(
        applied.deprecated,
        ["alpha/generated", "alpha/catalog", "beta/beta-dynamic"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    assert_eq!(
        rows(&providers, "alpha"),
        BTreeMap::from([
            (
                "generated".to_owned(),
                (
                    Some("Generated package".to_owned()),
                    Some(4096),
                    Some(999),
                    vec!["image".to_owned()],
                    false,
                ),
            ),
            (
                "catalog".to_owned(),
                (
                    Some("Changed after load".to_owned()),
                    Some(99999),
                    Some(999),
                    vec!["image".to_owned()],
                    false,
                ),
            ),
        ])
    );
    assert_eq!(
        rows(&providers, "beta"),
        BTreeMap::from([
            (
                "beta-static".to_owned(),
                (
                    Some("Changed beta".to_owned()),
                    Some(99999),
                    None,
                    vec!["image".to_owned()],
                    false,
                ),
            ),
            (
                "beta-dynamic".to_owned(),
                (
                    Some("Changed beta dynamic".to_owned()),
                    Some(99999),
                    Some(999),
                    vec!["image".to_owned()],
                    false,
                ),
            ),
        ])
    );

    let disabled = config(&setup, &["model_lists.models_dev=false"]);
    let (mut generated, notices) = Providers::load_repository(
        &setup.home(),
        &disabled,
        &extensions::RepositorySet::default(),
    )
    .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        generated.names().collect::<BTreeSet<_>>(),
        ["alpha", "beta"].into_iter().collect()
    );
    assert_eq!(
        rows(&generated, "alpha"),
        BTreeMap::from([
            (
                "generated".to_owned(),
                (
                    Some("Generated package".to_owned()),
                    Some(4096),
                    Some(256),
                    vec!["text".to_owned()],
                    false,
                ),
            ),
            (
                "catalog".to_owned(),
                (
                    None,
                    Some(128_000),
                    Some(8_192),
                    vec!["text".to_owned()],
                    true
                ),
            ),
            (
                "blocked".to_owned(),
                (
                    None,
                    Some(128_000),
                    Some(8_192),
                    vec!["text".to_owned()],
                    true
                ),
            ),
        ])
    );
    let disabled_apply = extensions::models_dev::apply(
        &setup.home(),
        false,
        None,
        fakes::clock::FakeClock::new().wall(),
        &mut generated,
    );
    assert!(disabled_apply.notices.is_empty());
    assert!(disabled_apply.deprecated.is_empty());
}

#[test]
fn models_dev_catalog_created_after_provider_load_is_projected_for_application() {
    let setup = Setup::new();
    let mut data = provider("acme", &["m"]);
    data["models_dev"] = json!({"source": "acme"});
    data["models"][0]["name"] = json!("Package model");
    data["models"][0]["context_window"] = json!(4096);
    let source = setup.source("acme", &manifest("acme"), &[data]);
    install(&setup.home(), &source, "0.1.0").unwrap();
    let enabled = config(&setup, &["model_lists.models_dev=true"]);
    let (mut providers, notices) = Providers::load_repository(
        &setup.home(),
        &enabled,
        &extensions::RepositorySet::default(),
    )
    .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        providers.get("acme").unwrap().models[0].name.as_deref(),
        Some("Package model")
    );

    let models = providers.get("acme").unwrap().models.clone();
    providers.set_models("acme", models);
    fakes::write_models_dev(
        &setup.home(),
        &fakes::models_dev_catalog::nested(
            "acme",
            json!({"m":{"name":"Latest catalog","limit":{"context":8192}}}),
        ),
    )
    .unwrap();
    let applied = extensions::models_dev::apply(
        &setup.home(),
        true,
        None,
        fakes::clock::FakeClock::new().wall(),
        &mut providers,
    );

    assert!(applied.notices.is_empty(), "{:?}", applied.notices);
    let model = &providers.get("acme").unwrap().models[0];
    assert_eq!(model.name.as_deref(), Some("Latest catalog"));
    assert_eq!(model.context_window, Some(8192));
    assert!(!model.is_new);
}

#[test]
fn anthropic_and_bedrock_adaptive_rows_opt_into_summarized_thinking() {
    for (provider, source) in [
        (
            "anthropic",
            include_str!("../../../providers/anthropic/providers/anthropic.json"),
        ),
        (
            "bedrock",
            include_str!("../../../providers/bedrock/providers/bedrock.json"),
        ),
    ] {
        let data: serde_json::Value = serde_json::from_str(source).unwrap();
        let models = data["models"].as_array().unwrap();
        let mut adaptive = 0;
        let mut budget = 0;
        for model in models
            .iter()
            .filter(|model| model["protocol"] == "anthropic-messages")
        {
            let compat = model.get("compat").and_then(serde_json::Value::as_object);
            let display = compat.and_then(|flags| flags.get("thinking_display"));
            if compat
                .and_then(|flags| flags.get("thinking_budget"))
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                budget += 1;
                assert!(display.is_none(), "{provider}/{}", model["id"]);
            } else {
                adaptive += 1;
                assert_eq!(
                    display.and_then(serde_json::Value::as_bool),
                    Some(true),
                    "{provider}/{}",
                    model["id"]
                );
            }
        }
        assert!(adaptive > 0, "{provider} has adaptive Claude rows");
        assert!(budget > 0, "{provider} has budget-form Claude rows");
    }
}

#[test]
fn anthropic_api_models_opt_into_thinking_display() {
    let setup = Setup::new();
    let package = setup.root().join("anthropic-listing");
    let lua_path = package.join("providers/anthropic.lua");
    write(
        &lua_path,
        include_str!("../../../providers/anthropic/providers/anthropic.lua"),
    );
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/anthropic/tests/models-pages-follow-after-id.json"
    ))
    .unwrap();
    let entries = fixture["host"]["http"]
        .as_array()
        .unwrap()
        .iter()
        .map(|http| extensions::HttpEntry {
            request: http["request"].clone(),
            reply: Ok((
                u16::try_from(http["reply"]["status"].as_u64().unwrap())
                    .expect("fixture HTTP status fits in u16"),
                http["reply"]["body"].as_str().unwrap().as_bytes().to_vec(),
            )),
        })
        .collect();
    let host = extensions::HostScript::new(entries, Vec::new(), Vec::new());
    let extension = std::sync::Arc::new(
        extensions::LuaExtension::new(
            "anthropic-listing",
            package,
            setup.home(),
            fakes::clock::FakeClock::new(),
        )
        .with_host_script(std::sync::Arc::clone(&host)),
    );
    let provider = extensions::LuaProvider::new(extension, "anthropic");
    let (models, _) = fakes::within(
        "anthropic.list_models",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || {
            provider.list_models(&ModelsArg {
                key: Some(Secret::new("anthropic-test-key".to_owned())),
                placeholders: Default::default(),
                token: None,
                headers: None,
            })
        },
    )
    .unwrap();
    let source_package =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers/anthropic");
    let models = extensions::models_dev::merge_admission(
        &setup.home(),
        &source_package,
        "anthropic",
        models,
        false,
    );

    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../providers/anthropic/providers/anthropic.json"
    ))
    .unwrap();
    for id in [
        "claude-test-active",
        "claude-test-no-lifecycle",
        "claude-test-deprecated",
    ] {
        assert!(
            table["models"]
                .as_array()
                .unwrap()
                .iter()
                .all(|model| model["id"] != id),
            "{id} must exercise a model without a static row"
        );
        let model = models.iter().find(|model| model.id == id).unwrap();
        assert_eq!(
            model
                .compat
                .get("thinking_display")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "{id}"
        );
    }
    assert_eq!(models.len(), 3);
    assert!(host.unmet().is_empty(), "{:?}", host.unmet());
}

#[test]
fn anthropic_discovery_keeps_static_thinking_budget_compatibility() {
    let setup = Setup::new();
    let package =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../providers/anthropic");
    let discovered: ModelData = serde_json::from_value(json!({
        "id": "claude-haiku-4-5",
        "protocol": "anthropic-messages",
        "base_url": "https://api.anthropic.com/v1",
        "compat": {"thinking_display": true}
    }))
    .unwrap();

    let admitted = extensions::models_dev::merge_admission(
        &setup.home(),
        &package,
        "anthropic",
        vec![discovered],
        false,
    );
    let model = admitted.first().unwrap();
    assert_eq!(
        model
            .compat
            .get("thinking_budget")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        model
            .compat
            .get("thinking_display")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
}
