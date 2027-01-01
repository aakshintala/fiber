//! Unit tests for the models.dev generator: one small inline catalog
//! per rule.

use fakes::MUST_SUCCEED_WITHIN;

use serde_json::json;

use fakes::{Deadline, TempDir};

use super::*;

/// A source model that passes every filter, with `extra` merged over the
/// defaults.
fn tool_model(extra: Value) -> Value {
    let mut model = json!({
        "tool_call": true,
        "limit": {"context": 1000, "output": 100},
        "modalities": {"input": ["text"], "output": ["text"]},
        "cost": {"input": 1, "output": 2},
    });
    for (key, value) in extra.as_object().unwrap() {
        model[key.as_str()] = value.clone();
    }
    model
}

/// A catalog holding each source's models.
fn catalogs(sources: &[(&str, &[(&str, Value)])]) -> Value {
    let mut catalog = Map::new();
    for (source, models) in sources {
        let mut map = Map::new();
        for (id, model) in *models {
            map.insert((*id).to_owned(), model.clone());
        }
        let mut provider = Map::new();
        provider.insert("models".to_owned(), Value::Object(map));
        catalog.insert((*source).to_owned(), Value::Object(provider));
    }
    Value::Object(catalog)
}

/// A catalog holding `models` under `source`.
fn catalog(source: &str, models: &[(&str, Value)]) -> Value {
    catalogs(&[(source, models)])
}

/// A package on a fixed protocol, writing `providers/t/providers/t.json`.
fn fixed_package(source: &'static str, protocol: &'static str) -> Package {
    Package {
        path: "providers/t/providers/t.json",
        source,
        provider: r#"{"name":"t"}"#,
        protocol: ProtocolRule::Fixed(protocol),
        base_url: "https://t/v1",
        drop_deprecated: false,
        skip: &[],
        only: &[],
        protocol_overrides: &[],
        every_model: r#"{}"#,
        by_protocol: &[],
        by_model: &[],
        thinking: &[],
    }
}

/// A package mapping protocols from models.dev's `provider.npm`.
fn npm_package(source: &'static str) -> Package {
    Package {
        protocol: ProtocolRule::ByNpm,
        ..fixed_package(source, "openai-completions")
    }
}

/// The generated models of `output`, in file order.
fn generated(output: &Output) -> Vec<Value> {
    let file: Value = serde_json::from_str(&output.text).unwrap();
    file["models"].as_array().unwrap().clone()
}

/// The generated model `id` in `output`, if it lists one.
fn generated_model(output: &Output, id: &str) -> Option<Value> {
    generated(output)
        .into_iter()
        .find(|model| model["id"] == id)
}

/// Generates one package's file from one source's models.
fn generate_one(package: &Package, models: &[(&str, Value)]) -> (Output, Vec<String>) {
    let (mut outputs, left_out) = generate(
        &catalog(package.source, models),
        std::slice::from_ref(package),
    )
    .unwrap();
    assert_eq!(outputs.len(), 1);
    (outputs.pop().unwrap(), left_out)
}

/// The error generating one package's file gives.
fn generate_err(package: &Package, input: &Value) -> String {
    match generate(input, std::slice::from_ref(package)) {
        Err(error) => error,
        Ok(_) => panic!("generate unexpectedly succeeded"),
    }
}

#[test]
fn read_existing_models_rejects_other_read_errors() {
    let package = fixed_package("s", "openai-responses");
    let root = TempDir::new("xtask-models-dev-read-error");
    let path = root.path().join(package.path);
    std::fs::create_dir_all(&path).expect("create directory at provider path");

    let error = read_existing_models(root.path(), std::slice::from_ref(&package))
        .expect_err("a provider path that is a directory is not a missing file");
    assert!(
        error.contains(&path.display().to_string()),
        "error did not name provider path {path:?}: {error}"
    );
}

#[test]
fn package_wide_window_is_written_only_when_declared() {
    let mut package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(&package, &[("m", tool_model(json!({})))]);
    let file: Value = serde_json::from_str(&output.text).unwrap();
    assert!(file["models_dev"].get("context_window").is_none());
    package.every_model = r#"{"context_window":272000}"#;
    let (output, _) = generate_one(&package, &[("m", tool_model(json!({})))]);
    let file: Value = serde_json::from_str(&output.text).unwrap();
    assert_eq!(file["models_dev"]["context_window"], 272000);
}

#[test]
fn tool_call_false_and_absent_are_dropped() {
    let package = fixed_package("s", "openai-responses");
    let mut missing = tool_model(json!({"tool_call": false}));
    missing.as_object_mut().unwrap().remove("tool_call");
    let (output, left_out) = generate_one(
        &package,
        &[
            ("off", tool_model(json!({"tool_call": false}))),
            ("missing", missing),
            ("on", tool_model(json!({}))),
        ],
    );
    assert_eq!(output.models, 1);
    assert!(generated_model(&output, "on").is_some());
    assert_eq!(left_out.len(), 2);
}

#[test]
fn tool_call_as_a_non_bool_is_dropped() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[("odd", tool_model(json!({"tool_call": "yes"})))],
    );
    assert_eq!(output.models, 0);
}

/// A source model with no `modalities` key at all.
fn bare_modalities() -> Value {
    let mut model = tool_model(json!({}));
    model.as_object_mut().unwrap().remove("modalities");
    model
}

#[test]
fn output_without_text_is_dropped() {
    let package = fixed_package("s", "openai-responses");
    let (output, left_out) = generate_one(
        &package,
        &[
            (
                "images",
                tool_model(json!({"modalities": {"input": ["text"], "output": ["image"]}})),
            ),
            (
                "absent",
                tool_model(json!({"modalities": {"input": ["text"]}})),
            ),
            ("none", bare_modalities()),
            (
                "voice",
                tool_model(json!({"modalities": {"input": ["text"], "output": ["text", "audio"]}})),
            ),
        ],
    );
    assert!(generated_model(&output, "voice").is_some());
    assert_eq!(output.models, 1);
    assert_eq!(left_out.len(), 3);
}

#[test]
fn only_keeps_exactly_its_ids_silently() {
    let mut package = fixed_package("s", "openai-responses");
    package.only = &["b"];
    let (output, left_out) = generate_one(
        &package,
        &[
            ("a", tool_model(json!({}))),
            ("b", tool_model(json!({}))),
            ("c", tool_model(json!({}))),
        ],
    );
    assert!(generated_model(&output, "b").is_some());
    assert_eq!(output.models, 1);
    assert!(left_out.is_empty(), "{left_out:?}");
}

#[test]
fn empty_only_keeps_every_passing_model() {
    let package = fixed_package("s", "openai-responses");
    let (output, left_out) = generate_one(
        &package,
        &[("a", tool_model(json!({}))), ("b", tool_model(json!({})))],
    );
    assert!(generated_model(&output, "a").is_some());
    assert!(generated_model(&output, "b").is_some());
    assert_eq!(output.models, 2);
    assert!(left_out.is_empty(), "{left_out:?}");
}

#[test]
fn an_only_id_absent_from_the_catalog_is_an_error() {
    let mut package = fixed_package("s", "openai-responses");
    package.only = &["ghost"];
    let input = catalog(package.source, &[("m", tool_model(json!({})))]);
    assert_eq!(
        generate_err(&package, &input),
        "t: only entry for `ghost` matches no generated model"
    );
}

#[test]
fn an_only_id_filtered_out_is_an_error() {
    let mut package = fixed_package("s", "openai-responses");
    package.only = &["off"];
    let input = catalog(
        package.source,
        &[("off", tool_model(json!({"tool_call": false})))],
    );
    assert_eq!(
        generate_err(&package, &input),
        "t: only entry for `off` matches no generated model"
    );
}

/// `package` with its identity kept but its reviewer, subset and stale
/// entries cleared, so one fixture model generates cleanly.
fn probe_package(package: &Package) -> Package {
    Package {
        path: package.path,
        source: package.source,
        provider: r#"{"name":"t"}"#,
        protocol: match package.protocol {
            ProtocolRule::Fixed(protocol) => ProtocolRule::Fixed(protocol),
            ProtocolRule::ByNpm => ProtocolRule::ByNpm,
        },
        base_url: package.base_url,
        drop_deprecated: package.drop_deprecated,
        skip: package.skip,
        only: &[],
        protocol_overrides: &[],
        every_model: package.every_model,
        by_protocol: package.by_protocol,
        by_model: &[],
        thinking: &[],
    }
}

#[test]
fn deprecated_is_dropped_in_every_package() {
    for package in &PACKAGES {
        assert!(
            package.drop_deprecated,
            "{} leaves out deprecated models",
            package.path
        );
        let probe = probe_package(package);
        let (output, left_out) = generate_one(
            &probe,
            &[("old", tool_model(json!({"status": "deprecated"})))],
        );
        // `docs/model-routing.md`, "Which models exist, and what Fiber knows
        // about them": a deprecated model is left out, so the fixture lists
        // no model.
        assert_eq!(output.models, 0, "{}", package.path);
        assert_eq!(
            left_out,
            [format!(
                "models-dev: {}/old is deprecated in models.dev; left out",
                stem(package)
            )],
            "{}",
            package.path
        );
        // `docs/model-routing.md`, "What a provider extension declares": the
        // generator keeps each source's models that call tools and output
        // text, so a passing fixture lists one model.
        for status in [json!({"status": "stable"}), json!({"status": null})] {
            let (output, _) = generate_one(&probe, &[("old", tool_model(status))]);
            assert_eq!(output.models, 1, "{}", package.path);
        }
        let (output, _) = generate_one(&probe, &[("old", tool_model(json!({})))]);
        assert_eq!(output.models, 1, "{}", package.path);
    }
}

#[test]
fn the_skip_list_drops_only_its_ids() {
    let mut package = fixed_package("s", "openai-responses");
    package.skip = &["gpt-5.6"];
    let (output, _) = generate_one(
        &package,
        &[
            ("gpt-5.6", tool_model(json!({}))),
            ("gpt-5.6-sol", tool_model(json!({}))),
        ],
    );
    assert!(generated_model(&output, "gpt-5.6-sol").is_some());
    assert_eq!(output.models, 1);
}

#[test]
fn pre_3_gemini_is_dropped_on_google_generative_ai_only() {
    let google = fixed_package("s", "google-generative-ai");
    let (output, _) = generate_one(
        &google,
        &[
            ("gemini-2.5-pro", tool_model(json!({}))),
            (
                "gemini-2.5-computer-use-preview-10-2025",
                tool_model(json!({})),
            ),
            ("gemini-3-flash-preview", tool_model(json!({}))),
            ("gemini-3.1-pro", tool_model(json!({}))),
            ("gemini-flash-latest", tool_model(json!({}))),
            ("gemma-4-31b-it", tool_model(json!({}))),
        ],
    );
    assert_eq!(output.models, 4);
    for id in [
        "gemini-3-flash-preview",
        "gemini-3.1-pro",
        "gemini-flash-latest",
        "gemma-4-31b-it",
    ] {
        assert!(generated_model(&output, id).is_some(), "{id}");
    }
    let npm = npm_package("s");
    let (output, _) = generate_one(&npm, &[("gemini-2.5-flash", tool_model(json!({})))]);
    let model = generated_model(&output, "gemini-2.5-flash").unwrap();
    assert_eq!(model["protocol"], "openai-completions");
}

#[test]
fn npm_maps_each_arm() {
    let package = npm_package("s");
    let npm = |npm: Value| tool_model(json!({"provider": {"npm": npm}}));
    let (output, _) = generate_one(
        &package,
        &[
            ("a", npm(json!("@ai-sdk/openai"))),
            ("b", npm(json!("@ai-sdk/anthropic"))),
            ("c", npm(json!("@ai-sdk/google"))),
            ("d", npm(json!("@ai-sdk/mistral"))),
            ("e", npm(json!(null))),
            ("f", tool_model(json!({"no_provider": true}))),
        ],
    );
    for (id, protocol) in [
        ("a", "openai-responses"),
        ("b", "anthropic-messages"),
        ("c", "google-generative-ai"),
        ("d", "openai-completions"),
        ("e", "openai-completions"),
        ("f", "openai-completions"),
    ] {
        assert_eq!(generated_model(&output, id).unwrap()["protocol"], protocol);
    }
}

#[test]
fn a_protocol_override_applies_on_its_package_only() {
    let mut over = npm_package("s");
    over.protocol_overrides = &[("minimax-m2.7", "openai-completions")];
    let anthropic = tool_model(json!({"provider": {"npm": "@ai-sdk/anthropic"}}));
    let (output, _) = generate_one(&over, &[("minimax-m2.7", anthropic.clone())]);
    assert_eq!(
        generated_model(&output, "minimax-m2.7").unwrap()["protocol"],
        "openai-completions"
    );
    let plain = npm_package("s");
    let (output, _) = generate_one(&plain, &[("minimax-m2.7", anthropic)]);
    assert_eq!(
        generated_model(&output, "minimax-m2.7").unwrap()["protocol"],
        "anthropic-messages"
    );
}

/// A gateway package writing `providers/opencode/providers/opencode-go.json`:
/// its path is what marks it as a gateway, so its models inherit a vendor
/// package's thinking row by exact model id.
fn gateway_package(source: &'static str) -> Package {
    Package {
        path: "providers/opencode/providers/opencode-go.json",
        ..fixed_package(source, "openai-responses")
    }
}

/// A direct-vendor package: its path is what marks its thinking rows as
/// inheritable by gateways. A `codex` path never is.
fn vendor_package(source: &'static str, path: &'static str) -> Package {
    Package {
        path,
        ..fixed_package(source, "openai-responses")
    }
}

/// A source model advertising these `reasoning_options`.
fn reasoning_model(options: Value) -> Value {
    tool_model(json!({"reasoning_options": options}))
}

/// A source model advertising these effort values.
fn effort_model(values: &[&str]) -> Value {
    reasoning_model(json!([{"type": "effort", "values": values}]))
}

/// The generated output for `file` in `outputs`, such as the gateway's.
fn output_for<'a>(outputs: &'a [Output], file: &str) -> &'a Output {
    outputs
        .iter()
        .find(|output| output.path.ends_with(file))
        .unwrap()
}

#[test]
fn opencode_go_and_codex_force_tool_choice_only_for_probed_models() {
    let snapshot: Value = serde_json::from_str(include_str!("../tests/models-dev.json")).unwrap();
    let (outputs, _) = generate(&snapshot, &PACKAGES).unwrap();
    let expected = [
        ("providers/codex/providers/codex.json", "gpt-6-luna"),
        (
            "providers/opencode/providers/opencode-go.json",
            "deepseek-v4.1-flash",
        ),
        (
            "providers/opencode/providers/opencode-go.json",
            "glm-5.3-flash",
        ),
    ]
    .into_iter()
    .map(|(path, id)| (path.to_owned(), id.to_owned()))
    .collect::<std::collections::BTreeSet<_>>();
    let mut declared = std::collections::BTreeSet::new();
    let mut cutting = std::collections::BTreeSet::new();

    for output in &outputs {
        let file: Value = serde_json::from_str(&output.text).unwrap();
        // Row order and count: `docs/model-routing.md`, "Recommended models".
        match output.path {
            "providers/codex/providers/codex.json" => assert_eq!(
                file["recommended"],
                json!(["gpt-6-luna", "gpt-6-sol", "gpt-6-astra", "gpt-6.3-astra"])
            ),
            "providers/opencode/providers/opencode-go.json" => assert_eq!(
                file["recommended"],
                json!([
                    "gpt-6-luna",
                    "claude-haiku-5-5",
                    "deepseek-v4-pro",
                    "glm-5.4"
                ])
            ),
            _ => {}
        }

        for model in file["models"].as_array().unwrap() {
            let id = model["id"].as_str().unwrap();
            let route = (output.path.to_owned(), id.to_owned());
            let measured = id == "deepseek-v4.1-flash"
                && matches!(
                    output.path,
                    "providers/opencode/providers/opencode-go.json"
                        | "providers/opencode/providers/opencode-zen.json"
                );
            assert_eq!(
                model.get("reviewer_history_cutting"),
                measured.then_some(&json!(true)),
                "{route:?}"
            );
            if measured {
                cutting.insert(route.clone());
            }
            if expected.contains(&route) {
                assert_eq!(model["compat"]["tool_choice"], "forced", "{route:?}");
                declared.insert(route);
            } else {
                assert!(
                    model["compat"].get("tool_choice").is_none(),
                    "{route:?} declares compat.tool_choice"
                );
            }
        }
    }

    assert_eq!(declared, expected);
    assert_eq!(cutting.len(), 2);
}

#[test]
fn a_gateway_model_with_no_row_at_all_is_listed_with_no_level() {
    let gateway = gateway_package("g");
    let input = catalog("g", &[("m", tool_model(json!({})))]);
    let (outputs, left_out) = generate(&input, std::slice::from_ref(&gateway)).unwrap();
    assert!(left_out.is_empty(), "{left_out:?}");
    let model = generated_model(&outputs[0], "m").unwrap();
    assert_eq!(model["thinking_levels"], json!([]));
    assert!(model.get("thinking_default").is_none());
    // A non-gateway package with the same content still declares none.
    let plain = fixed_package("g", "openai-responses");
    let (output, _) = generate_one(&plain, &[("m", tool_model(json!({})))]);
    assert!(
        generated_model(&output, "m")
            .unwrap()
            .get("thinking_levels")
            .is_none()
    );
}

#[test]
fn a_gateway_model_inherits_the_vendor_row_for_its_exact_id() {
    let mut vendor = vendor_package("v", "providers/openai/providers/openai.json");
    vendor.thinking = &[("m", &["low", "high"], Some("low"))];
    let gateway = gateway_package("g");
    let model = effort_model(&["max"]);
    let input = catalogs(&[("v", &[("m", model.clone())]), ("g", &[("m", model)])]);
    let (outputs, _) = generate(&input, &[vendor, gateway]).unwrap();
    let model = generated_model(output_for(&outputs, "opencode-go.json"), "m").unwrap();
    assert_eq!(model["thinking_levels"], json!(["low", "high"]));
    assert_eq!(model["thinking_default"], "low");
}

#[test]
fn inheritance_matches_the_whole_id_only() {
    let mut vendor = vendor_package("v", "providers/openai/providers/openai.json");
    vendor.thinking = &[("m", &["low"], None)];
    let gateway = gateway_package("g");
    let model = tool_model(json!({}));
    let input = catalogs(&[
        ("v", &[("m", model.clone())]),
        ("g", &[("m", model.clone()), ("m-extra", model)]),
    ]);
    let (outputs, _) = generate(&input, &[vendor, gateway]).unwrap();
    let gateway = output_for(&outputs, "opencode-go.json");
    let levels = |id| generated_model(gateway, id).unwrap()["thinking_levels"].clone();
    assert_eq!(levels("m"), json!(["low"]));
    assert_eq!(levels("m-extra"), json!([]));
}

#[test]
fn a_gateway_own_row_beats_the_vendor_row() {
    let mut vendor = vendor_package("v", "providers/openai/providers/openai.json");
    vendor.thinking = &[("m", &["low"], Some("low"))];
    let mut gateway = gateway_package("g");
    gateway.thinking = &[("m", &["high"], None)];
    let model = effort_model(&["max"]);
    let input = catalogs(&[("v", &[("m", model.clone())]), ("g", &[("m", model)])]);
    let (outputs, _) = generate(&input, &[vendor, gateway]).unwrap();
    let model = generated_model(output_for(&outputs, "opencode-go.json"), "m").unwrap();
    assert_eq!(model["thinking_levels"], json!(["high"]));
    assert!(model.get("thinking_default").is_none());
}

#[test]
fn codex_rows_never_reach_a_gateway() {
    let mut codex = vendor_package("c", "providers/codex/providers/codex.json");
    codex.thinking = &[("m", &["low"], Some("low"))];
    let mut openai = vendor_package("v", "providers/openai/providers/openai.json");
    openai.thinking = &[("m", &["low", "high"], None)];
    let gateway = gateway_package("g");
    let model = tool_model(json!({}));
    let input = catalogs(&[
        ("c", &[("m", model.clone())]),
        ("v", &[("m", model.clone())]),
        ("g", &[("m", model)]),
    ]);
    let (outputs, _) = generate(&input, &[codex, openai, gateway]).unwrap();
    let model = generated_model(output_for(&outputs, "opencode-go.json"), "m").unwrap();
    assert_eq!(model["thinking_levels"], json!(["low", "high"]));
    assert!(model.get("thinking_default").is_none());
}

#[test]
fn context_absent_and_zero_are_left_out_with_a_line() {
    let package = fixed_package("s", "openai-responses");
    let (output, left_out) = generate_one(
        &package,
        &[
            ("absent", tool_model(json!({"limit": {"output": 10}}))),
            (
                "zero",
                tool_model(json!({"limit": {"context": 0, "output": 10}})),
            ),
            (
                "one",
                tool_model(json!({"limit": {"context": 1, "output": 10}})),
            ),
        ],
    );
    assert!(generated_model(&output, "one").is_some());
    assert_eq!(output.models, 1);
    assert_eq!(
        left_out,
        [
            "models-dev: t/absent has no context window in models.dev; left out",
            "models-dev: t/zero has no context window in models.dev; left out",
        ]
    );
}

#[test]
fn output_absent_and_zero_give_no_max_output_tokens() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[
            ("absent", tool_model(json!({"limit": {"context": 5}}))),
            (
                "zero",
                tool_model(json!({"limit": {"context": 5, "output": 0}})),
            ),
            (
                "capped",
                tool_model(json!({"limit": {"context": 5, "output": 7}})),
            ),
        ],
    );
    assert!(generated_model(&output, "absent").unwrap()["max_output_tokens"].is_null());
    assert!(generated_model(&output, "zero").unwrap()["max_output_tokens"].is_null());
    assert_eq!(
        generated_model(&output, "capped").unwrap()["max_output_tokens"],
        7
    );
}

#[test]
fn input_lists_image_only_when_listed() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[
            (
                "seeing",
                tool_model(json!({"modalities": {"input": ["text", "image"], "output": ["text"]}})),
            ),
            ("plain", tool_model(json!({}))),
        ],
    );
    assert_eq!(
        generated_model(&output, "seeing").unwrap()["input"],
        json!(["text", "image"])
    );
    assert_eq!(
        generated_model(&output, "plain").unwrap()["input"],
        json!(["text"])
    );
}

#[test]
fn cost_absent_and_empty_give_none() {
    let package = fixed_package("s", "openai-responses");
    let bare = json!({
        "tool_call": true,
        "limit": {"context": 1000, "output": 100},
        "modalities": {"input": ["text"], "output": ["text"]},
    });
    let mut empty = bare.clone();
    empty["cost"] = json!({});
    let (output, _) = generate_one(&package, &[("absent", bare), ("empty", empty)]);
    for id in ["absent", "empty"] {
        assert!(
            generated_model(&output, id).unwrap()["cost"].is_null(),
            "{id}"
        );
    }
}

#[test]
fn cost_with_only_input_gives_output_zero() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[("half", tool_model(json!({"cost": {"input": 2}})))],
    );
    assert_eq!(
        generated_model(&output, "half").unwrap()["cost"],
        json!({"input": 2, "output": 0})
    );
}

#[test]
fn cache_prices_are_written_only_when_listed() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[(
            "cached",
            tool_model(json!({"cost": {"input": 1, "output": 2, "cache_read": 0.1}})),
        )],
    );
    assert_eq!(
        generated_model(&output, "cached").unwrap()["cost"],
        json!({"input": 1, "output": 2, "cache_read": 0.1})
    );
}

#[test]
fn only_context_tiers_with_a_size_are_kept() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[(
            "tiered",
            tool_model(json!({"cost": {
                "input": 4, "output": 15,
                "tiers": [
                    {"input": 1, "tier": {"type": "input", "size": 5}},
                    {"input": 2, "tier": {"type": "context"}},
                    {"input": 3, "tier": {"type": "context", "size": 10}},
                ],
            }})),
        )],
    );
    assert_eq!(
        generated_model(&output, "tiered").unwrap()["cost"],
        json!({
            "input": 4, "output": 15,
            "tiers": [
                {"input": 3, "output": 15, "cache_read": 0, "cache_write": 0,
                 "input_tokens_above": 10},
            ],
        })
    );
}

#[test]
fn a_missing_tier_rate_falls_back_to_base_then_zero() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[
            (
                "fallback",
                tool_model(json!({"cost": {
                    "input": 4, "output": 15, "cache_read": 0.2,
                    "tiers": [{"tier": {"type": "context", "size": 1}}],
                }})),
            ),
            (
                "skipped",
                tool_model(json!({"cost": {
                    "input": 4, "output": 15,
                    "tiers": [{"input": 1, "tier": {"type": "input", "size": 1}}],
                }})),
            ),
        ],
    );
    assert_eq!(
        generated_model(&output, "fallback").unwrap()["cost"]["tiers"],
        json!([{
            "input": 4, "output": 15, "cache_read": 0.2, "cache_write": 0,
            "input_tokens_above": 1,
        }])
    );
    assert!(
        generated_model(&output, "skipped").unwrap()["cost"]
            .get("tiers")
            .is_none()
    );
}

#[test]
fn thinking_entries_name_snapshot_models_and_known_levels() {
    let snapshot = include_str!("../tests/models-dev.json");
    let snapshot: Value = serde_json::from_str(snapshot).unwrap();
    const VOCABULARY: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    let mut listed = 0;
    for package in &PACKAGES {
        let models = &snapshot[package.source]["models"];
        for (id, levels, default) in package.thinking {
            listed += 1;
            assert!(
                models.get(*id).is_some(),
                "{id} is not a models.dev model under `{}`",
                package.source
            );
            if levels.is_empty() {
                // An explicitly empty row means the model takes no level,
                // so it names no default either.
                assert!(default.is_none(), "{id} lists no level but names a default");
                continue;
            }
            for level in *levels {
                assert!(
                    VOCABULARY.contains(level),
                    "{id} lists `{level}`, outside the thinking vocabulary"
                );
            }
            if let Some(default) = default {
                assert!(
                    levels.contains(default),
                    "{id} defaults to `{default}`, outside its listed levels"
                );
            }
        }
    }
    assert!(listed > 0, "no package lists a thinking entry");
}

/// A model a sibling or gateway gives thinking levels but whose direct
/// vendor's published docs list none for it: its id, then the evidence, with
/// the vendor-doc URLs checked.
const VENDOR_THINKING_EXCEPTIONS: &[(&str, &str)] = &[
    (
        "muse-spark-1.2",
        "Meta's docs give no per-model level list for it (checked 2026-12-15: \
         https://dev.meta.ai/docs/reasoning, https://dev.meta.ai/docs/muse-spark); #6201",
    ),
    (
        "muse-spark-1.2-contributor",
        "Meta's docs give no per-model level list for it (checked 2026-12-15: \
         https://dev.meta.ai/docs/reasoning, https://dev.meta.ai/docs/muse-spark); #6201",
    ),
];

/// Zen's `gpt-5` models carry their own thinking rows, and OpenAI keeps no
/// row for an id models.dev no longer lists there.
#[test]
fn zen_gpt_5_thinking_survives_without_openai_rows() {
    let snapshot: Value = serde_json::from_str(include_str!("../tests/models-dev.json")).unwrap();
    let (outputs, _) = generate(&snapshot, &PACKAGES).unwrap();
    let models_of = |path: &str| {
        let output = outputs.iter().find(|output| output.path == path).unwrap();
        generated(output)
    };

    let zen = models_of("providers/opencode/providers/opencode-zen.json");
    for id in ["gpt-5", "gpt-5-nano"] {
        let model = zen.iter().find(|model| model["id"] == id).unwrap();
        let mut levels: Vec<&str> = model["thinking_levels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|level| level.as_str().unwrap())
            .collect();
        levels.sort_unstable();
        assert_eq!(levels, ["high", "low", "medium", "minimal"], "{id}");
    }

    let openai = PACKAGES
        .iter()
        .find(|package| package.path == "providers/openai/providers/openai.json")
        .unwrap();
    for id in [
        "gpt-5",
        "gpt-5-mini",
        "gpt-5-nano",
        "gpt-5-pro",
        "o3",
        "o3-pro",
    ] {
        assert!(openai.thinking.iter().all(|row| row.0 != id), "{id}");
        assert!(openai.by_model.iter().all(|row| row.0 != id), "{id}");
    }
}

#[test]
fn vendor_thinking_rows_cover_sibling_and_gateway_models() {
    let snapshot: Value = serde_json::from_str(include_str!("../tests/models-dev.json")).unwrap();
    let (outputs, _) = generate(&snapshot, &PACKAGES).unwrap();
    let generated_by_package = outputs
        .iter()
        .map(|output| (output.path, generated(output)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let model_for = |models: &[Value], id: &str| {
        models
            .iter()
            .find(|model| model["id"] == id)
            .cloned()
            .unwrap()
    };

    let anthropic_models = generated_by_package
        .get("providers/anthropic/providers/anthropic.json")
        .unwrap();
    let fable = model_for(anthropic_models, "claude-fable-5-2");
    assert_eq!(
        fable["thinking_levels"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert!(fable.get("thinking_default").is_none());
    assert_eq!(fable["deferred_tools"], true);
    for id in ["claude-opus-5-6", "claude-sonnet-5-6"] {
        let model = model_for(anthropic_models, id);
        assert_eq!(model["deferred_tools"], true, "{id}");
    }

    let openai_models = generated_by_package
        .get("providers/openai/providers/openai.json")
        .unwrap();
    for id in [
        "gpt-6.2-astra",
        "gpt-6.2-astra-healthcare",
        "gpt-6.2-sol",
        "gpt-6.2-sol-healthcare",
        "gpt-6.3-astra",
    ] {
        let model = model_for(openai_models, id);
        assert_eq!(
            model["thinking_levels"],
            json!(["low", "medium", "high", "xhigh", "max"]),
            "{id}"
        );
        let default = if id == "gpt-6.3-astra" {
            "medium"
        } else {
            "low"
        };
        assert_eq!(model["thinking_default"], default, "{id}");
    }

    let databricks = databricks_thinking(&PACKAGES).unwrap();
    assert!(
        databricks.text.contains(
            "  [\"claude-fable-5-2\"] = { levels = { \"low\", \"medium\", \"high\", \"xhigh\", \"max\" } },\n"
        ),
        "{}",
        databricks.text
    );
    for (id, key) in [
        ("gpt-6.2-astra", "gpt-6-2-astra"),
        ("gpt-6.2-astra-healthcare", "gpt-6-2-astra-healthcare"),
        ("gpt-6.2-sol", "gpt-6-2-sol"),
        ("gpt-6.2-sol-healthcare", "gpt-6-2-sol-healthcare"),
        ("gpt-6.3-astra", "gpt-6-3-astra"),
    ] {
        let expected = format!(
            "  [\"{key}\"] = {{ levels = {{ \"low\", \"medium\", \"high\", \"xhigh\", \"max\" }} }},\n"
        );
        assert!(
            databricks.text.contains(&expected),
            "{id} normalized to {key}: {}",
            databricks.text
        );
    }

    // Each vendor documents levels for these models on its own API, so
    // each has a direct row with the documented default.
    let levels = |names: &[&str]| json!(names);
    for (path, id, expected, default) in [
        (
            "providers/openai/providers/openai.json",
            "gpt-6.1-terra",
            levels(&["off", "low", "medium", "high", "xhigh", "max"]),
            "medium",
        ),
        (
            "providers/gemini/providers/gemini.json",
            "gemini-4-carbon",
            levels(&["low", "medium", "high"]),
            "medium",
        ),
        (
            "providers/gemini/providers/gemini.json",
            "gemini-4-hydrogen",
            levels(&["low", "medium", "high", "xhigh"]),
            "high",
        ),
    ] {
        let model = model_for(generated_by_package.get(path).unwrap(), id);
        let mut actual: Vec<_> = model["thinking_levels"]
            .as_array()
            .unwrap()
            .iter()
            .collect();
        let mut expected: Vec<_> = expected.as_array().unwrap().iter().collect();
        actual.sort_by_key(|level| level.as_str());
        expected.sort_by_key(|level| level.as_str());
        assert_eq!(actual, expected, "{id}");
        assert_eq!(model["thinking_default"], default, "{id}");
    }

    let mut missing = Vec::new();
    for vendor in PACKAGES
        .iter()
        .filter(|package| is_thinking_vendor(package))
    {
        let vendor_models = generated_by_package.get(vendor.path).unwrap();
        for sibling in PACKAGES.iter().filter(|package| {
            is_gateway(package) || (!is_thinking_vendor(package) && package.source == vendor.source)
        }) {
            let sibling_models = generated_by_package.get(sibling.path).unwrap();
            for model in sibling_models.iter().filter(|model| {
                model["thinking_levels"]
                    .as_array()
                    .is_some_and(|levels| !levels.is_empty())
            }) {
                let id = model["id"].as_str().unwrap();
                // A gateway's levels without a row of its own are the
                // catalog's or the vendor's, and ask no row of the vendor.
                if is_gateway(sibling) && !sibling.thinking.iter().any(|row| row.0 == id) {
                    continue;
                }
                if VENDOR_THINKING_EXCEPTIONS
                    .iter()
                    .any(|(excepted, _)| *excepted == id)
                {
                    continue;
                }
                let Some(vendor_model) = vendor_models.iter().find(|model| model["id"] == id)
                else {
                    continue;
                };
                let vendor_has_levels = vendor_model["thinking_levels"]
                    .as_array()
                    .is_some_and(|levels| !levels.is_empty());
                if !vendor_has_levels {
                    missing.push(format!(
                        "{} is missing thinking levels for `{id}`, provided by {}",
                        vendor.path, sibling.path
                    ));
                }
            }
        }
    }
    assert!(
        missing.is_empty(),
        "direct-vendor thinking rows are missing:\n{}",
        missing.join("\n")
    );
}

/// `off` is offered on Claude Opus 5 and Claude Haiku 5.5, which can turn
/// thinking off. The drift test only compares the tables with files generated
/// from them, so these are literals.
#[test]
fn opus_5_and_haiku_5_5_offer_off_on_every_anthropic_route() {
    let snapshot: Value = serde_json::from_str(include_str!("../tests/models-dev.json")).unwrap();
    let (outputs, _) = generate(&snapshot, &PACKAGES).unwrap();
    let levels = json!(["off", "low", "medium", "high", "xhigh", "max"]);
    for (file, ids) in [
        ("anthropic.json", &["claude-opus-5", "claude-haiku-5-5"][..]),
        (
            "opencode-zen.json",
            &["claude-opus-5", "claude-haiku-5-5"][..],
        ),
        ("opencode-go.json", &["claude-haiku-5-5"][..]),
        (
            "bedrock.json",
            &[
                "au.anthropic.claude-opus-5",
                "eu.anthropic.claude-opus-5",
                "global.anthropic.claude-opus-5",
                "in.anthropic.claude-opus-5",
                "us.anthropic.claude-opus-5",
                "au.anthropic.claude-haiku-5-5",
                "eu.anthropic.claude-haiku-5-5",
                "global.anthropic.claude-haiku-5-5",
                "jp.anthropic.claude-haiku-5-5",
                "us.anthropic.claude-haiku-5-5",
            ][..],
        ),
    ] {
        for id in ids {
            let model = generated_model(output_for(&outputs, file), id).unwrap();
            assert_eq!(model["thinking_levels"], levels, "{file} {id}");
        }
    }
}

/// The levels corrected against vendor documentation, as literals: the
/// drift test only compares the tables with files generated from them.
#[test]
fn corrected_thinking_levels_reach_the_generated_models() {
    let snapshot: Value = serde_json::from_str(include_str!("../tests/models-dev.json")).unwrap();
    let (outputs, _) = generate(&snapshot, &PACKAGES).unwrap();
    for (file, id, levels) in [
        (
            "gemini/providers/gemini.json",
            "gemini-flash-latest",
            json!(["low", "medium", "high"]),
        ),
        (
            "opencode/providers/opencode-go.json",
            "mimo-v2.6-pro",
            json!(["low", "medium", "high", "max"]),
        ),
        (
            "opencode/providers/opencode-go.json",
            "step-5",
            json!(["low", "medium", "high", "xhigh", "max"]),
        ),
        (
            "opencode/providers/opencode-zen.json",
            "mistral-large-4",
            json!(["low", "medium", "high"]),
        ),
        (
            "opencode/providers/opencode-zen.json",
            "deepseek-v4.1-flash-ultra-fast",
            json!(["off", "low", "high", "max"]),
        ),
    ] {
        let output = output_for(&outputs, file);
        let model = generated_model(output, id).unwrap();
        assert_eq!(model["thinking_levels"], levels, "{file} {id}");
    }

    let databricks = databricks_thinking(&PACKAGES).unwrap();
    for row in [
        r#"  ["claude-opus-4-6"] = { levels = { "off", "minimal", "low", "medium", "high", "max" } },"#,
        r#"  ["kimi-k3-1-pro"] = { levels = { "off", "low", "medium", "high", "max" }, default = "max" },"#,
    ] {
        assert!(
            databricks.text.lines().any(|line| line == row),
            "{row}\n{}",
            databricks.text
        );
    }
}

#[test]
fn the_thinking_layer_merges_levels_and_its_default() {
    let mut package = fixed_package("s", "openai-responses");
    package.thinking = &[("m", &["low", "high"], Some("low")), ("n", &["high"], None)];
    let (output, _) = generate_one(
        &package,
        &[("m", tool_model(json!({}))), ("n", tool_model(json!({})))],
    );
    let model = generated_model(&output, "m").unwrap();
    assert_eq!(model["thinking_levels"], json!(["low", "high"]));
    assert_eq!(model["thinking_default"], "low");
    let model = generated_model(&output, "n").unwrap();
    assert_eq!(model["thinking_levels"], json!(["high"]));
    assert!(model.get("thinking_default").is_none());
}

#[test]
fn a_model_without_a_thinking_entry_declares_none() {
    let mut package = fixed_package("s", "openai-responses");
    package.thinking = &[("m", &["low"], None)];
    let (output, _) = generate_one(
        &package,
        &[
            ("m", tool_model(json!({}))),
            ("plain", tool_model(json!({}))),
        ],
    );
    let plain = generated_model(&output, "plain").unwrap();
    assert!(plain.get("thinking_levels").is_none());
    assert!(plain.get("thinking_default").is_none());
}

#[test]
fn an_explicitly_empty_row_writes_empty_levels_with_no_default() {
    let mut package = fixed_package("s", "openai-responses");
    package.thinking = &[("m", &[], None)];
    let (output, _) = generate_one(&package, &[("m", tool_model(json!({})))]);
    let model = generated_model(&output, "m").unwrap();
    assert_eq!(model["thinking_levels"], json!([]));
    assert!(model.get("thinking_default").is_none());
}

#[test]
fn a_legacy_claude_compat_layer_keeps_the_gateway_header() {
    // A gateway Claude model inheriting a legacy budget-tier row takes
    // adaptive thinking off via `compat.thinking_budget`; table layers
    // replace by key rather than deep-merging, so its model-specific
    // layer repeats the gateway `cache_key_header` or auth breaks.
    let mut gateway = Package {
        protocol: ProtocolRule::Fixed("anthropic-messages"),
        ..gateway_package("g")
    };
    gateway.by_protocol = &[(
        "anthropic-messages",
        r#"{"compat":{"cache_key_header":"x-opencode-session"}}"#,
    )];
    gateway.by_model = &[(
        "m",
        r#"{"compat":{"cache_key_header":"x-opencode-session","thinking_budget":true}}"#,
    )];
    gateway.thinking = &[("m", &["off", "minimal", "low", "medium", "high"], None)];
    let (output, _) = generate_one(&gateway, &[("m", tool_model(json!({})))]);
    let model = generated_model(&output, "m").unwrap();
    assert_eq!(
        model["compat"],
        json!({"cache_key_header": "x-opencode-session", "thinking_budget": true})
    );
}

#[test]
fn the_thinking_layer_replaces_a_by_model_one() {
    let mut package = fixed_package("s", "openai-responses");
    package.by_model = &[("m", r#"{"thinking_levels":["low"]}"#)];
    package.thinking = &[("m", &["low", "high"], None)];
    let (output, _) = generate_one(&package, &[("m", tool_model(json!({})))]);
    assert_eq!(
        generated_model(&output, "m").unwrap()["thinking_levels"],
        json!(["low", "high"])
    );
}

#[test]
fn later_table_layers_replace_earlier_keys() {
    let mut package = fixed_package("s", "p");
    package.every_model = r#"{"keep":1,"mid":1,"top":0}"#;
    package.by_protocol = &[("p", r#"{"mid":2,"high":2}"#)];
    package.by_model = &[("m", r#"{"high":3}"#)];
    let (output, _) = generate_one(&package, &[("m", tool_model(json!({})))]);
    let model = generated_model(&output, "m").unwrap();
    assert_eq!(model["keep"], 1);
    assert_eq!(model["mid"], 2);
    assert_eq!(model["high"], 3);
    assert_eq!(model["top"], 0);
}

#[test]
fn a_by_protocol_entry_no_model_uses_is_allowed() {
    let mut package = fixed_package("s", "p");
    package.by_protocol = &[("q", r#"{"never":true}"#)];
    let (output, _) = generate_one(&package, &[("m", tool_model(json!({})))]);
    assert_eq!(output.models, 1);
}

#[test]
fn deprecated_table_references_are_skipped_but_absent_ids_fail() {
    let deprecated = tool_model(json!({"status": "deprecated"}));

    let mut package = fixed_package("s", "openai-responses");
    package.drop_deprecated = true;
    package.by_model = &[("old", r#"{"x":1}"#)];
    let (outputs, notes) = generate(
        &catalog(package.source, &[("old", deprecated.clone())]),
        std::slice::from_ref(&package),
    )
    .unwrap();
    assert_eq!(outputs[0].models, 0);
    assert!(
        notes
            .iter()
            .any(|line| line.contains("t/old is deprecated in models.dev; left out"))
    );
    assert!(notes.iter().any(|line| {
        line == "models-dev: t/old by_model entry skipped because the model is deprecated"
    }));

    // Deprecation is a source-catalog property, even when another leave-out
    // rule takes precedence for the model's ordinary notice.
    let non_callable = tool_model(json!({"status": "deprecated", "tool_call": false}));
    let (outputs, notes) = generate(
        &catalog(package.source, &[("old", non_callable)]),
        std::slice::from_ref(&package),
    )
    .unwrap();
    assert_eq!(outputs[0].models, 0);
    assert!(notes.iter().any(|line| {
        line == "models-dev: t/old does not call tools with text output in models.dev; left out"
    }));
    assert!(notes.iter().any(|line| {
        line == "models-dev: t/old by_model entry skipped because the model is deprecated"
    }));

    package.only = &["old"];
    let (outputs, notes) = generate(
        &catalog(package.source, &[("old", deprecated.clone())]),
        std::slice::from_ref(&package),
    )
    .unwrap();
    assert_eq!(outputs[0].models, 0);
    assert!(notes.iter().any(|line| {
        line == "models-dev: t/old only entry skipped because the model is deprecated"
    }));

    // `only` may select a different model while a table still refers to the
    // deprecated source model.
    package.only = &["current"];
    package.by_model = &[("old", r#"{"x":1}"#)];
    let (outputs, notes) = generate(
        &catalog(
            package.source,
            &[
                ("old", deprecated.clone()),
                ("current", tool_model(json!({}))),
            ],
        ),
        std::slice::from_ref(&package),
    )
    .unwrap();
    assert_eq!(outputs[0].models, 1);
    assert!(notes.iter().any(|line| {
        line == "models-dev: t/old by_model entry skipped because the model is deprecated"
    }));

    package.only = &[];
    package.by_model = &[("old", r#"{"x":1}"#)];
    let input = catalog(package.source, &[("m", tool_model(json!({})))]);
    assert_eq!(
        generate_err(&package, &input),
        "t: table entry for `old` matches no generated model"
    );
}

#[test]
fn the_checked_in_snapshot_skips_a_deprecated_table_reference() {
    let snapshot: Value = serde_json::from_str(include_str!("../tests/models-dev.json")).unwrap();
    let mut package = fixed_package("anthropic", "anthropic-messages");
    package.drop_deprecated = true;
    package.by_model = &[("claude-haiku-4-5", r#"{"x":1}"#)];
    let id = "claude-haiku-4-5";

    let mut deprecated_snapshot = snapshot.clone();
    deprecated_snapshot[package.source]["models"][id]["status"] = json!("deprecated");
    let (outputs, notes) = generate(&deprecated_snapshot, std::slice::from_ref(&package)).unwrap();
    assert!(generated_model(&outputs[0], id).is_none());
    assert!(notes.iter().any(|line| {
        line == "models-dev: t/claude-haiku-4-5 by_model entry skipped because the model is deprecated"
    }));

    let mut missing_snapshot = snapshot;
    missing_snapshot[package.source]["models"]
        .as_object_mut()
        .unwrap()
        .remove(id);
    assert_eq!(
        generate_err(&package, &missing_snapshot),
        "t: table entry for `claude-haiku-4-5` matches no generated model"
    );
}

#[test]
fn a_deprecated_reviewer_model_is_an_error() {
    let mut package = fixed_package("s", "openai-responses");
    package.drop_deprecated = true;
    package.provider = r#"{"name":"t","reviewer_model":"old"}"#;
    let input = catalog(
        package.source,
        &[("old", tool_model(json!({"status":"deprecated"})))],
    );
    assert_eq!(
        generate_err(&package, &input),
        "t: reviewer_model `old` is not a generated model"
    );
}

#[test]
fn a_stale_table_entry_is_an_error_naming_both() {
    let mut package = fixed_package("s", "p");
    package.by_model = &[("ghost", r#"{"x":1}"#)];
    let input = catalog(package.source, &[("m", tool_model(json!({})))]);
    assert_eq!(
        generate_err(&package, &input),
        "t: table entry for `ghost` matches no generated model"
    );
    let other_package = fixed_package("elsewhere", "p");
    let other_catalog = catalogs(&[
        ("s", &[("m", tool_model(json!({})))]),
        ("elsewhere", &[("ghost", tool_model(json!({})))]),
    ]);
    let error = match generate(&other_catalog, &[package, other_package]) {
        Err(error) => error,
        Ok(_) => panic!("cross-package table entry unexpectedly matched"),
    };
    assert_eq!(
        error,
        "t: table entry for `ghost` matches no generated model"
    );
    let mut package = fixed_package("s", "p");
    package.protocol_overrides = &[("ghost", "openai-responses")];
    let input = catalog(package.source, &[("m", tool_model(json!({})))]);
    assert_eq!(
        generate_err(&package, &input),
        "t: table entry for `ghost` matches no generated model"
    );
    let mut package = fixed_package("s", "p");
    package.thinking = &[("ghost", &["low"], None)];
    let input = catalog(package.source, &[("m", tool_model(json!({})))]);
    assert_eq!(
        generate_err(&package, &input),
        "t: table entry for `ghost` matches no generated model"
    );
}

#[test]
fn a_reviewer_model_outside_the_list_is_an_error() {
    let mut package = fixed_package("s", "p");
    package.provider = r#"{"name":"t","reviewer_model":"ghost"}"#;
    let input = catalog(package.source, &[("m", tool_model(json!({})))]);
    assert_eq!(
        generate_err(&package, &input),
        "t: reviewer_model `ghost` is not a generated model"
    );
}

#[test]
fn a_reviewer_model_inside_the_list_passes() {
    let mut package = fixed_package("s", "p");
    package.provider = r#"{"name":"t","reviewer_model":"m"}"#;
    let input = catalog(package.source, &[("m", tool_model(json!({})))]);
    let (outputs, _) = generate(&input, std::slice::from_ref(&package)).unwrap();
    assert_eq!(outputs.len(), 1);
}

#[test]
fn a_recommended_model_outside_the_list_is_an_error() {
    let mut package = fixed_package("s", "p");
    package.provider = r#"{"name":"t","recommended":["m","ghost"]}"#;
    let input = catalog(package.source, &[("m", tool_model(json!({})))]);
    assert_eq!(
        generate_err(&package, &input),
        "t: recommended `ghost` is not a generated model"
    );
}

#[test]
fn a_deprecated_recommended_model_is_an_error() {
    let mut package = fixed_package("s", "p");
    package.drop_deprecated = true;
    package.provider = r#"{"name":"t","recommended":["m","old"]}"#;
    let input = catalog(
        package.source,
        &[
            ("m", tool_model(json!({}))),
            ("old", tool_model(json!({"status":"deprecated"}))),
        ],
    );
    assert_eq!(
        generate_err(&package, &input),
        "t: recommended `old` is not a generated model"
    );
}

#[test]
fn recommended_models_inside_the_list_are_written_in_the_table_order() {
    // Row order and count: `docs/model-routing.md`, "Recommended models".
    let mut package = fixed_package("s", "p");
    package.provider = r#"{"name":"t","recommended":["b","a"]}"#;
    let (output, _) = generate_one(
        &package,
        &[
            ("a", tool_model(json!({}))),
            ("b", tool_model(json!({}))),
            ("c", tool_model(json!({}))),
        ],
    );
    let file: Value = serde_json::from_str(&output.text).unwrap();
    assert_eq!(file["recommended"], json!(["b", "a"]));
}

#[test]
fn every_package_recommends_two_to_four_distinct_generated_models() {
    // Row order and count: `docs/model-routing.md`, "Recommended models".
    let snapshot: Value = serde_json::from_str(include_str!("../tests/models-dev.json")).unwrap();
    let (outputs, _) = generate(&snapshot, &PACKAGES).unwrap();
    assert_eq!(outputs.len(), PACKAGES.len());
    for output in &outputs {
        let file: Value = serde_json::from_str(&output.text).unwrap();
        let recommended: Vec<&str> = file["recommended"]
            .as_array()
            .unwrap_or_else(|| panic!("{} lists no `recommended`", output.path))
            .iter()
            .map(|id| id.as_str().unwrap())
            .collect();
        assert!(
            (2..=4).contains(&recommended.len()),
            "{} recommends {} models, not 2-4",
            output.path,
            recommended.len()
        );
        let distinct: std::collections::BTreeSet<_> = recommended.iter().collect();
        assert_eq!(distinct.len(), recommended.len(), "{}", output.path);
    }
}

#[test]
fn a_missing_source_key_is_an_error() {
    let package = fixed_package("s", "p");
    let input = json!({});
    assert_eq!(
        generate_err(&package, &input),
        "models.dev has no `s` provider"
    );
    assert_eq!(
        trim(&input).unwrap_err(),
        "models.dev has no `anthropic` provider"
    );
}

#[test]
fn models_come_out_sorted_by_id() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[("b", tool_model(json!({}))), ("a", tool_model(json!({})))],
    );
    let ids: Vec<String> = generated(&output)
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn two_runs_give_byte_identical_output() {
    let package = fixed_package("s", "openai-responses");
    let catalog = catalog(
        package.source,
        &[("b", tool_model(json!({}))), ("a", tool_model(json!({})))],
    );
    let first = generate(&catalog, std::slice::from_ref(&package))
        .unwrap()
        .0;
    let second = generate(&catalog, std::slice::from_ref(&package))
        .unwrap()
        .0;
    assert_eq!(first[0].text, second[0].text);
}

#[test]
fn numbers_keep_their_spelling() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[(
            "m",
            tool_model(json!({"cost": {"input": 5, "output": 0.075}})),
        )],
    );
    assert!(output.text.contains("\"input\": 5"), "{}", output.text);
    assert!(output.text.contains("\"output\": 0.075"), "{}", output.text);
}

#[test]
fn trim_keeps_every_model_and_only_the_fields_read() {
    let mut sources = Map::new();
    for package in &PACKAGES {
        let mut models = Map::new();
        models.insert(
            "m".to_owned(),
            json!({
                "tool_call": false,
                "status": "deprecated",
                "limit": {"context": 1, "output": 2, "input": 3},
                "cost": {
                    "input": 1, "output": 2, "cache_read": 0.1, "cache_write": 0.2,
                    "context_over_200k": {"input": 2},
                    "tiers": [{"input": 2, "tier": {"type": "context", "size": 4}, "extra": true}],
                },
                "modalities": {"input": ["text"], "output": ["text"], "extra": true},
                "provider": {"npm": "@ai-sdk/openai", "extra": true},
                "name": "Acme Model",
                "reasoning_options": [],
            }),
        );
        let mut provider = Map::new();
        provider.insert("models".to_owned(), Value::Object(models));
        provider.insert("extra".to_owned(), Value::from(true));
        sources.insert(package.source.to_owned(), Value::Object(provider));
    }
    sources.insert("groq".to_owned(), json!({"models": {}}));
    let catalog = Value::Object(sources);
    let trimmed = trim(&catalog).unwrap();
    assert!(trimmed.get("groq").is_none());
    for package in &PACKAGES {
        let model = &trimmed[package.source]["models"]["m"];
        assert_eq!(model["tool_call"], false);
        assert_eq!(model["status"], "deprecated");
        assert_eq!(model["name"], "Acme Model");
        assert_eq!(model["reasoning_options"], json!([]));
        assert!(model["limit"].get("input").is_none());
        assert!(model["cost"].get("context_over_200k").is_none());
        assert!(model["cost"]["tiers"][0].get("extra").is_none());
        assert_eq!(model["provider"], json!({"npm": "@ai-sdk/openai"}));
    }
    let twice = trim(&trimmed).unwrap();
    assert_eq!(trimmed, twice);
}

#[test]
fn a_non_empty_string_name_is_written_verbatim() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[("m", tool_model(json!({"name": "Acme Model"})))],
    );
    let model = generated_model(&output, "m").unwrap();
    assert_eq!(model["name"], "Acme Model");
    let keys: Vec<&str> = model
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
}

#[test]
fn a_missing_non_string_or_empty_name_is_left_out() {
    let package = fixed_package("s", "openai-responses");
    let (output, _) = generate_one(
        &package,
        &[
            ("missing", tool_model(json!({}))),
            ("number", tool_model(json!({"name": 7}))),
            ("null", tool_model(json!({"name": null}))),
            ("empty", tool_model(json!({"name": ""}))),
        ],
    );
    assert_eq!(output.models, 4);
    for id in ["missing", "number", "null", "empty"] {
        assert!(
            generated_model(&output, id).unwrap().get("name").is_none(),
            "{id} names no name"
        );
    }
}

#[test]
fn trim_keeps_only_the_modality_keys_read() {
    let mut sources = Map::new();
    for package in &PACKAGES {
        let mut models = Map::new();
        models.insert(
            "m".to_owned(),
            json!({
                "modalities": {"input": ["text"], "output": ["text"], "audio_only": true},
            }),
        );
        let mut provider = Map::new();
        provider.insert("models".to_owned(), Value::Object(models));
        sources.insert(package.source.to_owned(), Value::Object(provider));
    }
    let trimmed = trim(&Value::Object(sources)).unwrap();
    for package in &PACKAGES {
        assert_eq!(
            trimmed[package.source]["models"]["m"]["modalities"],
            json!({"input": ["text"], "output": ["text"]}),
        );
    }
}

/// Production `curl`'s argv for `url`: asserting every flag keeps `fetch`
/// honest, so adding, dropping or reordering one fails both cases below.
fn assert_curl_argv(url: &str) {
    let command = curl(url);
    let argv: Vec<String> = [command.get_program()]
        .into_iter()
        .chain(command.get_args())
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(argv, ["curl", "-fsSL", "--max-time", "120", url]);
}

/// `fetch` on a thread, received under `MUST_SUCCEED_WITHIN`.
fn fetched(url: &str) -> Result<Vec<u8>, String> {
    let url = url.to_owned();
    fakes::within(
        "models-dev fetch",
        Deadline::after(MUST_SUCCEED_WITHIN),
        move || fetch(&url),
    )
}

/// A `file://` URL for `dir` joining `name`, which no test writes.
fn missing_url(dir: &TempDir, name: &str) -> String {
    format!("file://{}", dir.path().join(name).display())
}

#[test]
fn fetch_reads_a_file_url() {
    assert_curl_argv("https://models.dev/api.json");
    let dir = TempDir::new("xtask-models-dev-fetch-read");
    dir.write("catalog.json", "{\"anthropic\":{\"models\":{}}}");
    let file = dir.path().join("catalog.json");
    let url = format!("file://{}", file.display());
    assert_eq!(fetched(&url).unwrap(), std::fs::read(&file).unwrap());
    // The other half of the contract, so this case also fails when the
    // exit-status check flips: a missing file is an error, not bytes.
    let missing = missing_url(&dir, "missing.json");
    assert!(fetched(&missing).is_err(), "{missing}");
}

#[test]
fn fetch_names_a_failed_curl() {
    assert_curl_argv("https://models.dev/api.json");
    let dir = TempDir::new("xtask-models-dev-fetch-fail");
    let missing = missing_url(&dir, "missing.json");
    let error = fetched(&missing).unwrap_err();
    assert!(error.contains("exit status"), "{error}");
    assert!(error.contains(&missing), "{error}");
    // And reading a file still works, so this case also fails when the
    // argv above changes to flags that cannot read one.
    dir.write("catalog.json", "{}");
    let file = dir.path().join("catalog.json");
    let url = format!("file://{}", file.display());
    assert_eq!(fetched(&url).unwrap(), std::fs::read(&file).unwrap());
}

#[test]
fn zen_keeps_its_google_generative_ai_models() {
    let google = || tool_model(json!({"provider": {"npm": "@ai-sdk/google"}}));
    let openai = || tool_model(json!({"provider": {"npm": "@ai-sdk/openai"}}));
    let anthropic = || tool_model(json!({"provider": {"npm": "@ai-sdk/anthropic"}}));
    // Focused fixtures: the vendor rows the gateways inherit, and each
    // gateway's own rows for the asserted models. The drift test in
    // xtask/tests/models_dev.rs already checks the real tables for stale
    // entries across packages.
    let mut gemini = vendor_package("v-gemini", "providers/gemini/providers/gemini.json");
    gemini.thinking = &[("gemini-3.8-flash", &["low", "medium", "high"], None)];
    let mut vendor = vendor_package("v-openai", "providers/openai/providers/openai.json");
    vendor.thinking = &[
        ("gpt-6-luna", &["low"], None),
        ("gpt-6.1-sol", &["low"], None),
    ];
    let mut zen = gateway_package("z");
    zen.path = "providers/opencode/providers/opencode-zen.json";
    zen.protocol = ProtocolRule::ByNpm;
    zen.thinking = &[
        ("muse-spark-1.3", &["low"], None),
        ("minimax-m2.7", &[], None),
    ];
    let mut go = gateway_package("g");
    go.protocol = ProtocolRule::ByNpm;
    go.thinking = &[
        ("muse-spark-1.3-contributor", &["low"], None),
        ("minimax-m2.7", &["low"], None),
    ];
    let input = catalogs(&[
        ("v-gemini", &[("gemini-3.8-flash", google())]),
        (
            "v-openai",
            &[("gpt-6-luna", openai()), ("gpt-6.1-sol", openai())],
        ),
        (
            "z",
            &[
                ("gemini-3.8-flash", google()),
                ("gpt-6-luna", openai()),
                ("muse-spark-1.3", openai()),
                ("gpt-6.1-sol", openai()),
                ("minimax-m2.7", anthropic()),
            ],
        ),
        (
            "g",
            &[
                ("gemini-3.8-flash", google()),
                ("muse-spark-1.3-contributor", openai()),
                ("minimax-m2.7", anthropic()),
            ],
        ),
    ]);
    let (outputs, left_out) = generate(&input, &[gemini, vendor, zen, go]).unwrap();
    let output = output_for(&outputs, "opencode-zen.json");
    let gemini = generated_model(output, "gemini-3.8-flash").unwrap();
    assert_eq!(gemini["protocol"], "google-generative-ai");
    assert_eq!(gemini["thinking_levels"], json!(["low", "medium", "high"]));
    for id in ["gpt-6-luna", "muse-spark-1.3", "gpt-6.1-sol"] {
        assert!(generated_model(output, id).is_some(), "{id}");
    }
    assert!(
        !left_out
            .iter()
            .any(|line| line.contains("gemini-3.8-flash")),
        "{left_out:?}"
    );
    let output = output_for(&outputs, "opencode-go.json");
    assert!(generated_model(output, "gemini-3.8-flash").is_some());
    for id in ["muse-spark-1.3-contributor", "minimax-m2.7"] {
        assert!(generated_model(output, id).is_some(), "{id}");
    }
}

#[test]
fn openai_search_marks_match_the_october_probe() {
    // The October 16, 2026 hosted-search probe
    // (research/web-tools/hosted-search.md) accepted `web_search` on
    // `gpt-4o` and refused it on `gpt-4`, so the generated OpenAI file
    // marks the former and leaves the latter unmarked.
    let package = PACKAGES
        .iter()
        .find(|package| package.path == "providers/openai/providers/openai.json")
        .unwrap();
    let mut ids: Vec<&str> = package.by_model.iter().map(|(id, _)| *id).collect();
    for (id, _, _) in package.thinking {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    for id in ["gpt-4o", "gpt-4"] {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let models: Vec<(&str, Value)> = ids.iter().map(|id| (*id, tool_model(json!({})))).collect();
    let (output, _) = generate_one(package, &models);
    assert_eq!(
        generated_model(&output, "gpt-4o").unwrap()["web_search"],
        "web_search"
    );
    assert!(
        generated_model(&output, "gpt-4")
            .unwrap()
            .get("web_search")
            .is_none()
    );
}

#[test]
fn opencode_go_marks_store_false_where_the_protocol_accepts_it() {
    // The generated opencode-go file, compiled in: every openai-responses
    // and openai-completions model carries compat.store false, since
    // those protocols read it, while anthropic-messages and
    // google-generative-ai models carry no store key their protocol
    // never reads.
    let file: Value = serde_json::from_str(include_str!(
        "../../providers/opencode/providers/opencode-go.json"
    ))
    .unwrap();
    let models = file["models"].as_array().unwrap();
    assert!(!models.is_empty());
    for model in models {
        let protocol = model["protocol"].as_str().unwrap();
        match protocol {
            "openai-responses" | "openai-completions" => assert_eq!(
                model["compat"]["store"],
                Value::Bool(false),
                "{} on {protocol} carries no store:false",
                model["id"]
            ),
            _ => assert!(
                model["compat"].get("store").is_none(),
                "{} on {protocol} carries a store flag its protocol never reads",
                model["id"]
            ),
        }
    }
}

#[test]
fn databricks_keys_mirror_the_lua_match_key() {
    // Each arm of Lua `model_key`, pinned against the same services the
    // extension's `models-model-key-strips-prefixes` case covers, plus the
    // `/` tail, the three droppable suffixes and case-folding.
    for (raw, key) in [
        ("model-services/system.ai.alpha-one", "alpha-one"),
        ("model-services/system.ai.system.ai.beta-two", "beta-two"),
        (
            "model-services/system.ai.databricks-gamma-three",
            "gamma-three",
        ),
        ("model-services/system.ai.fw-delta-four", "delta-four"),
        ("model-services/system.ai.meta-epsilon-five", "epsilon-five"),
        ("model-services/system.ai.us.zeta-six", "zeta-six"),
        ("model-services/system.ai.anthropic.eta-seven", "eta-seven"),
        ("model-services/system.ai.theta/acme-eight", "acme-eight"),
        ("model-services/system.ai.iota__nine", "iota-nine"),
        ("model-services/system.ai.kappa-ten-preview", "kappa-ten"),
        ("model-services/system.ai.kappa-ten-maas", "kappa-ten"),
        ("model-services/system.ai.kappa-ten-it", "kappa-ten"),
        ("model-services/system.ai.nu-thirteen-", "nu-thirteen"),
        ("model-services/system.ai.GPT-6-Sol", "gpt-6-sol"),
        ("claude-opus-5-20251101", "claude-opus-5-20251101"),
        ("muse-spark-1.3", "muse-spark-1-3"),
        ("eu.openai.gpt-6-sol", "gpt-6-sol"),
    ] {
        assert_eq!(databricks_model_key(raw), key, "{raw}");
    }
}

#[test]
fn databricks_keys_keep_lookalike_suffixes() {
    // The stem drops only `maas`, `preview` and `it`: a trailing number,
    // an unknown word and a bare `-` stay, and a dropped stem still trims
    // the `-` it leaves behind.
    for (raw, key) in [
        (
            "model-services/system.ai.claude-opus-5-20251101",
            "claude-opus-5-20251101",
        ),
        (
            "model-services/system.ai.model-preview-x",
            "model-preview-x",
        ),
        ("model-services/system.ai.model-", "model"),
        ("-maas", ""),
    ] {
        assert_eq!(databricks_model_key(raw), key, "{raw}");
    }
}

#[test]
fn databricks_thinking_keeps_vendor_rows_and_their_defaults() {
    let mut vendor = vendor_package("v", "providers/openai/providers/openai.json");
    vendor.thinking = &[
        (
            "gpt-6-sol",
            &["off", "low", "medium", "high", "xhigh", "max"],
            None,
        ),
        ("synth", &["low", "medium"], Some("medium")),
    ];
    let output = merge_databricks_thinking(std::slice::from_ref(&vendor), &[]).unwrap();
    assert_eq!(output.path, DATABRICKS_THINKING);
    assert_eq!(output.models, 2);
    assert!(
        output.text.contains(
            "  [\"synth\"] = { levels = { \"low\", \"medium\" }, default = \"medium\" },\n"
        ),
        "{}",
        output.text
    );
}

#[test]
fn databricks_thinking_inherits_known_vendor_ids() {
    // The real tables: the Claude and GPT rows the extension case reads,
    // with the `openai` row for the id `codex` also lists. The overlay
    // adds `gpt-6-sol`'s default and overrides `claude-haiku-5-5`'s row.
    let output = databricks_thinking(&PACKAGES).unwrap();
    assert!(
        output.text.contains(
            "  [\"claude-opus-5\"] = { levels = { \"off\", \"low\", \"medium\", \"high\", \"xhigh\", \"max\" } },\n"
        ),
        "{}",
        output.text
    );
    assert!(
        output.text.contains(
            "  [\"gpt-6-sol\"] = { levels = { \"off\", \"low\", \"medium\", \"high\", \"xhigh\", \"max\" }, default = \"medium\" },\n"
        ),
        "{}",
        output.text
    );
    assert!(
        output.text.contains(
            "  [\"claude-haiku-5-5\"] = { levels = { \"off\", \"low\", \"medium\", \"high\" }, default = \"medium\" },\n"
        ),
        "{}",
        output.text
    );
}

#[test]
fn databricks_thinking_ignores_codex_rows() {
    // `codex` carries ChatGPT-backend defaults that do not hold on a
    // gateway route: its `medium` default for `gpt-6-sol` never reaches
    // the table, while the `openai` row for the same id does.
    let mut codex = vendor_package("c", "providers/codex/providers/codex.json");
    codex.thinking = &[("gpt-6-sol", &["low"], Some("low"))];
    let alone = merge_databricks_thinking(std::slice::from_ref(&codex), &[]).unwrap();
    assert_eq!(alone.models, 0);
    assert!(!alone.text.contains("gpt-6-sol"), "{}", alone.text);
    let mut openai = vendor_package("v", "providers/openai/providers/openai.json");
    openai.thinking = &[("gpt-6-sol", &["low", "high"], None)];
    let input = [codex, openai];
    let output = merge_databricks_thinking(&input, &[]).unwrap();
    assert_eq!(output.models, 1);
    assert!(
        output
            .text
            .contains("  [\"gpt-6-sol\"] = { levels = { \"low\", \"high\" } },\n"),
        "{}",
        output.text
    );
}

#[test]
fn databricks_thinking_rejects_a_shared_key_with_differing_rows() {
    // `M` and `m` share the match key `m`: differing rows name both ids,
    // while identical rows keep the first without an error.
    let mut anthropic = vendor_package("a", "providers/anthropic/providers/anthropic.json");
    anthropic.thinking = &[("m", &["low"], None)];
    let mut openai = vendor_package("v", "providers/openai/providers/openai.json");
    openai.thinking = &[("M", &["high"], None)];
    let input = [anthropic, openai];
    match databricks_thinking(&input) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking: `m` and `M` share a match key with differing thinking rows"
        ),
        Ok(_) => panic!("databricks_thinking unexpectedly succeeded"),
    };
    let mut anthropic = vendor_package("a", "providers/anthropic/providers/anthropic.json");
    anthropic.thinking = &[("m", &["low"], None)];
    let mut openai = vendor_package("v", "providers/openai/providers/openai.json");
    openai.thinking = &[("M", &["low"], None)];
    let input = [anthropic, openai];
    let output = merge_databricks_thinking(&input, &[]).unwrap();
    assert_eq!(output.models, 1);
    assert!(
        output
            .text
            .contains("  [\"m\"] = { levels = { \"low\" } },\n"),
        "{}",
        output.text
    );
}

#[test]
fn databricks_thinking_overlay_wins_on_a_shared_key() {
    // A vendor row for an overlay-covered key loses: the overlay's
    // `gpt-oss-120b` row replaces the vendor's differing one, with no
    // shared-key error.
    let mut vendor = vendor_package("v", "providers/openai/providers/openai.json");
    vendor.thinking = &[("gpt-oss-120b", &["low"], Some("low"))];
    let output = databricks_thinking(std::slice::from_ref(&vendor)).unwrap();
    assert!(
        output.text.contains(
            "  [\"gpt-oss-120b\"] = { levels = { \"low\", \"medium\", \"high\" }, default = \"medium\" },\n"
        ),
        "{}",
        output.text
    );
    assert!(
        !output
            .text
            .contains("\"gpt-oss-120b\"] = { levels = { \"low\" }"),
        "{}",
        output.text
    );
}

#[test]
fn databricks_thinking_overlay_adds_an_uncovered_key() {
    // No vendor package names `gpt-oss-20b`, yet the overlay adds it with
    // its default.
    let output = databricks_thinking(&[]).unwrap();
    assert!(
        output.text.contains(
            "  [\"gpt-oss-20b\"] = { levels = { \"low\", \"medium\", \"high\" }, default = \"medium\" },\n"
        ),
        "{}",
        output.text
    );
}

#[test]
fn thinking_overlay_rejects_an_unknown_level() {
    match parse_thinking_overlay("overlay.json", r#"{"m": {"levels": ["low", "ultra"]}}"#) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay: `m` names unknown level `ultra`"
        ),
        Ok(_) => panic!("overlay with an unknown level unexpectedly succeeded"),
    };
}

#[test]
fn thinking_overlay_rejects_a_default_outside_its_levels() {
    match parse_thinking_overlay(
        "overlay.json",
        r#"{"m": {"levels": ["low", "high"], "default": "max"}}"#,
    ) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay: `m` names default `max` outside its levels"
        ),
        Ok(_) => panic!("overlay with a default outside its levels unexpectedly succeeded"),
    };
    // A default inside its levels parses, and a null default reads as none.
    let overlay = parse_thinking_overlay(
        "overlay.json",
        r#"{"m": {"levels": ["low"], "default": null}}"#,
    )
    .unwrap();
    assert_eq!(overlay.len(), 1);
    assert_eq!(overlay[0].key, "m");
    assert!(overlay[0].default.is_none());
}

#[test]
fn thinking_overlay_accepts_empty_levels() {
    // An overlay row may be explicitly empty: the model takes no levels,
    // and the empty row still wins its match key over a vendor row.
    let overlay = parse_thinking_overlay("overlay.json", r#"{"m": {"levels": []}}"#).unwrap();
    assert_eq!(overlay.len(), 1);
    assert_eq!(overlay[0].key, "m");
    assert!(overlay[0].levels.is_empty());
    assert!(overlay[0].default.is_none());
    let mut vendor = vendor_package("v", "providers/openai/providers/openai.json");
    vendor.thinking = &[("m", &["low"], None)];
    let output = merge_databricks_thinking(std::slice::from_ref(&vendor), &overlay).unwrap();
    assert_eq!(output.models, 1);
    assert!(
        output.text.contains("  [\"m\"] = { levels = {  } },\n"),
        "{}",
        output.text
    );
}

#[test]
fn thinking_overlay_rejects_an_empty_row_with_a_default() {
    // An explicitly empty row carrying a `default` fails: the default
    // sits outside its (empty) levels.
    match parse_thinking_overlay("overlay.json", r#"{"m": {"levels": [], "default": "low"}}"#) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay: `m` names default `low` outside its levels"
        ),
        Ok(_) => panic!("overlay with an empty row carrying a default unexpectedly succeeded"),
    };
}

#[test]
fn thinking_overlay_rejects_a_non_object_row() {
    // A top level that is no object, a row with no levels array, a level
    // that is no string and a default that is no string each fail.
    match parse_thinking_overlay("overlay.json", r#"[]"#) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay overlay.json: top level must be an object"
        ),
        Ok(_) => panic!("overlay with a non-object top level unexpectedly succeeded"),
    };
    match parse_thinking_overlay("overlay.json", r#"{"m": {"default": "low"}}"#) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay: `m` names no levels array"
        ),
        Ok(_) => panic!("overlay with no levels array unexpectedly succeeded"),
    };
    match parse_thinking_overlay("overlay.json", r#"{"m": {"levels": ["low", 7]}}"#) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay: `m` names a level that is no string"
        ),
        Ok(_) => panic!("overlay with a non-string level unexpectedly succeeded"),
    };
    match parse_thinking_overlay(
        "overlay.json",
        r#"{"m": {"levels": ["low"], "default": 7}}"#,
    ) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay: `m` names a default that is no string"
        ),
        Ok(_) => panic!("overlay with a non-string default unexpectedly succeeded"),
    };
}

#[test]
fn thinking_overlay_rejects_a_normalized_key_collision() {
    // `M` and `m` share the match key `m`: differing rows name both file
    // keys, while identical rows keep the first with no error.
    match parse_thinking_overlay(
        "overlay.json",
        r#"{"m": {"levels": ["low"]}, "M": {"levels": ["high"]}}"#,
    ) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay: `M` and `m` share a match key with differing thinking rows"
        ),
        Ok(_) => panic!("overlay with a normalized-key collision unexpectedly succeeded"),
    };
    match parse_thinking_overlay(
        "overlay.json",
        r#"{"m": {"levels": ["low"], "default": "low"}, "M": {"levels": ["low"]}}"#,
    ) {
        Err(error) => assert_eq!(
            error,
            "databricks thinking overlay: `M` and `m` share a match key with differing thinking rows"
        ),
        Ok(_) => panic!("overlay with a default-only collision unexpectedly succeeded"),
    };
    let overlay = parse_thinking_overlay(
        "overlay.json",
        r#"{"m": {"levels": ["low"]}, "M": {"levels": ["low"]}}"#,
    )
    .unwrap();
    assert_eq!(overlay.len(), 1);
    assert_eq!(overlay[0].key, "M");
}

#[test]
fn thinking_overlay_rejects_a_gpt_5_row() {
    // The gpt-5.x family stays out by name, on the bare key and on a
    // suffixed one; a lookalike without the dash still parses.
    for raw in ["gpt-5", "gpt-5-6-sol"] {
        let text = format!(r#"{{"{raw}": {{"levels": ["low"]}}}}"#);
        match parse_thinking_overlay("overlay.json", &text) {
            Err(error) => assert_eq!(
                error,
                format!(
                    "databricks thinking overlay: `{raw}` names a gpt-5.x model, which keeps the openai package's row"
                )
            ),
            Ok(_) => panic!("overlay with a gpt-5.x row unexpectedly succeeded"),
        };
    }
    let overlay =
        parse_thinking_overlay("overlay.json", r#"{"gpt-50": {"levels": ["low"]}}"#).unwrap();
    assert_eq!(overlay.len(), 1);
    assert_eq!(overlay[0].key, "gpt-50");
}

#[test]
fn thinking_overlay_malformed_json_names_the_file_and_location() {
    match parse_thinking_overlay("overlay.json", r#"{"m": "#) {
        Err(error) => assert!(
            error.starts_with("databricks thinking overlay overlay.json: "),
            "{error}"
        ),
        Ok(_) => panic!("malformed overlay unexpectedly succeeded"),
    };
}

fn existing_models(
    path: &str,
    entries: &[(&str, Value)],
) -> BTreeMap<String, BTreeMap<String, Map<String, Value>>> {
    let models = entries
        .iter()
        .map(|(id, fields)| ((*id).to_owned(), fields.as_object().unwrap().clone()))
        .collect();
    BTreeMap::from([(path.to_owned(), models)])
}

#[test]
fn checked_in_fields_keep_models_without_catalog_data() {
    let package = gateway_package("g");
    let existing = existing_models(
        package.path,
        &[
            (
                "zero-context",
                json!({
                    "thinking_levels": ["low", "high"],
                    "thinking_default": "low",
                    "cost": {
                        "cache_read": 0.25,
                        "cache_write": 0.5,
                        "input": 1,
                        "output": 2,
                        "tiers": [{
                            "cache_read": 0.1,
                            "input": 3,
                            "output": 4,
                            "input_tokens_above": 1000
                        }]
                    },
                    "context_window": 8192,
                    "max_output_tokens": 2048
                }),
            ),
            (
                "absent-context",
                json!({
                    "thinking_levels": ["max"],
                    "context_window": 4096,
                    "max_output_tokens": 1024
                }),
            ),
        ],
    );
    let mut zero = tool_model(json!({"limit": {"context": 0}}));
    zero.as_object_mut().unwrap().remove("cost");
    let mut absent = tool_model(json!({"limit": {"output": 0}}));
    absent.as_object_mut().unwrap().remove("cost");
    let input = catalog("g", &[("zero-context", zero), ("absent-context", absent)]);
    let (outputs, left_out) =
        generate_with_existing(&input, std::slice::from_ref(&package), &existing).unwrap();
    assert!(left_out.is_empty(), "{left_out:?}");
    let output = &outputs[0];
    let zero = generated_model(output, "zero-context").unwrap();
    assert_eq!(zero["thinking_levels"], json!(["low", "high"]));
    assert_eq!(zero["thinking_default"], "low");
    assert_eq!(zero["cost"], existing[package.path]["zero-context"]["cost"]);
    assert_eq!(zero["context_window"], 8192);
    assert_eq!(zero["max_output_tokens"], 2048);
    let absent = generated_model(output, "absent-context").unwrap();
    assert_eq!(absent["thinking_levels"], json!(["max"]));
    assert_eq!(absent["context_window"], 4096);
    assert_eq!(absent["max_output_tokens"], 1024);
}

#[test]
fn table_and_models_dev_values_win_over_checked_in_fields() {
    static LEVELS: [&str; 2] = ["low", "high"];
    static THINKING: [(&str, &[&str], Option<&str>); 1] = [("m", &LEVELS, Some("low"))];
    let mut package = gateway_package("g");
    package.thinking = &THINKING;
    let existing = existing_models(
        package.path,
        &[(
            "m",
            json!({
                "thinking_levels": ["max"],
                "thinking_default": "max",
                "cost": {"input": 100, "output": 200},
                "context_window": 8192,
                "max_output_tokens": 4096
            }),
        )],
    );
    let model = tool_model(json!({
        "cost": {"input": 3, "output": 4},
        "limit": {"context": 1, "output": 1}
    }));
    let input = catalog("g", &[("m", model)]);
    let (outputs, left_out) =
        generate_with_existing(&input, std::slice::from_ref(&package), &existing).unwrap();
    assert!(left_out.is_empty(), "{left_out:?}");
    let model = generated_model(&outputs[0], "m").unwrap();
    assert_eq!(model["thinking_levels"], json!(["low", "high"]));
    assert_eq!(model["thinking_default"], "low");
    assert_eq!(model["cost"]["input"], 3);
    assert_eq!(model["cost"]["output"], 4);
    assert_eq!(model["context_window"], 1);
    assert_eq!(model["max_output_tokens"], 1);
}

#[test]
fn a_checked_in_row_does_not_keep_a_gateway_model_without_context() {
    let package = gateway_package("g");
    let existing = existing_models(package.path, &[("m", json!({"thinking_levels": ["low"]}))]);
    let mut model = tool_model(json!({}));
    model.as_object_mut().unwrap().remove("limit");
    let input = catalog("g", &[("m", model)]);
    let (outputs, left_out) =
        generate_with_existing(&input, std::slice::from_ref(&package), &existing).unwrap();
    assert_eq!(outputs[0].models, 0);
    assert!(
        left_out
            .iter()
            .any(|line| line.contains("has no context window"))
    );
}

#[test]
fn a_gateway_model_takes_its_levels_from_reasoning_options() {
    let effort = |values: Value| json!({"type": "effort", "values": values});
    let toggle = json!({"type": "toggle"});
    let budget = json!({"type": "budget_tokens"});
    for (options, expected) in [
        // Written in vocabulary order, with `none` as `off`.
        (
            json!([effort(json!(["max", "low", "none"]))]),
            json!(["off", "low", "max"]),
        ),
        (
            json!([toggle, effort(json!(["high"]))]),
            json!(["off", "high"]),
        ),
        (json!([toggle]), json!([])),
        (json!([budget]), json!([])),
        (json!([]), json!([])),
    ] {
        let model = reasoning_model(options.clone());
        let (output, left_out) = generate_one(&gateway_package("g"), &[("m", model)]);
        assert!(left_out.is_empty(), "{left_out:?}");
        let model = generated_model(&output, "m").unwrap();
        assert_eq!(model["thinking_levels"], expected, "{options}");
        assert!(model.get("thinking_default").is_none(), "{options}");
    }
}

#[test]
fn an_effort_value_outside_the_vocabulary_is_dropped_with_a_line() {
    let model = effort_model(&["low", "ultra"]);
    let (output, left_out) = generate_one(&gateway_package("g"), &[("m", model)]);
    let model = generated_model(&output, "m").unwrap();
    assert_eq!(model["thinking_levels"], json!(["low"]));
    assert_eq!(
        left_out,
        [r#"models-dev: opencode-go/m effort value "ultra" is not a thinking level; dropped"#]
    );
}

#[test]
fn catalog_options_beat_the_checked_in_levels() {
    let package = gateway_package("g");
    let checked_in = json!({"thinking_levels": ["max"], "thinking_default": "max"});
    let existing = existing_models(
        package.path,
        &[("listed", checked_in.clone()), ("unlisted", checked_in)],
    );
    let input = catalog(
        "g",
        &[
            ("listed", effort_model(&["low"])),
            ("unlisted", tool_model(json!({}))),
        ],
    );
    let (outputs, _) =
        generate_with_existing(&input, std::slice::from_ref(&package), &existing).unwrap();
    let listed = generated_model(&outputs[0], "listed").unwrap();
    assert_eq!(listed["thinking_levels"], json!(["low"]));
    assert!(listed.get("thinking_default").is_none());
    // With no list in the catalog, the checked-in levels stay.
    let unlisted = generated_model(&outputs[0], "unlisted").unwrap();
    assert_eq!(unlisted["thinking_levels"], json!(["max"]));
    assert_eq!(unlisted["thinking_default"], "max");
}

#[test]
fn a_new_free_gateway_model_stays_out_unless_it_has_a_row() {
    let mut package = gateway_package("g");
    package.thinking = &[("rowed-free", &["low"], None)];
    let (output, left_out) = generate_one(
        &package,
        &[
            ("new-free", effort_model(&["low"])),
            ("rowed-free", effort_model(&["low"])),
        ],
    );
    assert!(generated_model(&output, "new-free").is_none());
    assert!(generated_model(&output, "rowed-free").is_some());
    // The nightly workflow collects `skipped ` lines as work to do.
    assert_eq!(
        left_out,
        ["models-dev: opencode-go/new-free is a free model with no thinking row; left out"]
    );
}

#[test]
fn the_snapshot_lists_the_gateway_models_with_their_catalog_levels() {
    let snapshot: Value = serde_json::from_str(include_str!("../tests/models-dev.json")).unwrap();
    let (outputs, _) = generate(&snapshot, &PACKAGES).unwrap();
    let low_high_max = json!(["low", "high", "max"]);
    let off_low_high_max = json!(["off", "low", "high", "max"]);
    let to_max = json!(["minimal", "low", "medium", "high", "xhigh", "max"]);
    let both: &[&str] = &["opencode-go.json", "opencode-zen.json"];
    let go: &[&str] = &["opencode-go.json"];
    let zen: &[&str] = &["opencode-zen.json"];
    for (id, files, expected) in [
        ("deepseek-v4.1-flash-fast", both, off_low_high_max),
        ("glm-5.3-fast", both, low_high_max.clone()),
        ("kimi-k3.1-pro-fast", both, low_high_max.clone()),
        ("subq-savant-1.4", both, low_high_max.clone()),
        ("subq-savant-1.5", both, low_high_max.clone()),
        ("kimi-k3.2-flash", go, low_high_max),
        ("muse-ember-1.1", both, to_max),
        (
            "gemini-helium",
            zen,
            json!(["minimal", "low", "medium", "high", "xhigh"]),
        ),
        ("hy4", both, json!(["off", "high"])),
        (
            "minimax-m3.1-flash",
            both,
            json!(["low", "medium", "high", "xhigh", "max"]),
        ),
        (
            "qwen3.8-omni-flash",
            zen,
            json!(["off", "low", "medium", "xhigh"]),
        ),
        ("nemotron-3.5-super-vl", zen, json!([])),
        ("flint-v1.1-free", zen, json!([])),
    ] {
        for file in files {
            let model = generated_model(output_for(&outputs, file), id)
                .unwrap_or_else(|| panic!("{file} does not list {id}"));
            assert_eq!(model["thinking_levels"], expected, "{file} {id}");
        }
    }
}
