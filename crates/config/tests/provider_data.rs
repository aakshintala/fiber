//! `docs/configuration.md`, "An extension's manifest" and "A provider's
//! data": both files are strict JSON in the documented shape, and a file that
//! does not fit is `config_invalid`.

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]

mod common;

use common::Setup;
use config::{
    CredentialFrom, CredentialLabelSources, CredentialSource, Login, Protocol, provider_files,
    read_manifest, read_package_text, read_providers,
};
use contract::ErrorCode;

#[test]
fn manifest_provider_keys_are_each_one_file_name() {
    let setup = Setup::new();
    let dir = setup.root().join("provider-names");
    for name in ["", ".", "..", "a/b", "a\u{0}b", "opencode-go", "p"] {
        let manifest = serde_json::json!({"name":"fiber.test/provider-names", "version":"v1", "fiber":"0.1.0", "api":1, "providers":{name:[]}});
        setup.write(&dir.join("extension.json"), &manifest.to_string());
        let result = read_manifest(&dir);
        match name {
            "opencode-go" | "p" => assert!(result.is_ok(), "{name}: {result:?}"),
            _ => assert!(
                matches!(result, Err(config::ConfigError::WrongType { key, .. }) if key == "providers"),
                "{name:?} was not refused"
            ),
        }
    }
}

const DATABRICKS: &str = r#"{
  "name": "databricks",
  "credential": { "env": "DATABRICKS_TOKEN" },
  "reviewer_model": "databricks-fast",
  "login": "browser",
  "headers": { "x-databricks-client": "fiber" },
  "placeholders": { "workspace": { "env": "DATABRICKS_HOST" }, "region": {} },
  "models": [
    {
      "id": "databricks-claude-opus-5",
      "protocol": "anthropic-messages",
      "base_url": "https://{workspace}/ai-gateway/anthropic",
      "compat": { "store": false },
      "deferred_tools": true,
      "extra_body": {},
      "context_window": 1000000,
      "max_output_tokens": 128000,
      "input": ["text", "image"],
      "web_search": "web_search_20250305",
      "prompt_addendum": "prompts/opus.md",
      "cost": { "input": 5.0, "output": 25.0, "cache_read": 0.5, "cache_write": 6.25 }
    },
    { "id": "gpt", "protocol": "openai-responses", "base_url": "https://x/v1", "context_window": 1000, "subscription": true }
  ]
}"#;

#[test]
fn read_package_text_returns_the_files_text() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(&dir.join("prompts/m.md"), "Be brief.\n");
    assert_eq!(
        read_package_text(&dir, "prompts/m.md", "prompt_addendum").unwrap(),
        "Be brief.\n"
    );
}

#[test]
fn read_package_text_rejects_a_missing_file() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    let err = read_package_text(&dir, "prompts/gone.md", "prompt_addendum").unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
    let msg = err.to_string();
    assert!(msg.contains("prompt_addendum"), "{msg}");
    assert!(msg.contains("gone.md"), "{msg}");
}

#[test]
fn read_package_text_rejects_paths_outside_the_package() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    for path in [
        "../up.md",
        "/abs.md",
        "a/../../up.md",
        "a/./b.md",
        "",
        "a\\\\b.md",
        "C:x.md",
    ] {
        let err = read_package_text(&dir, path, "prompt").unwrap_err();
        assert_eq!(err.code(), ErrorCode::ConfigInvalid, "{path}");
        let msg = err.to_string();
        assert!(msg.contains("prompt"), "{path}: {msg}");
    }
}

#[test]
#[cfg(unix)]
fn read_package_text_refuses_a_file_symlink_pointing_outside() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(&setup.root().join("outside/evil.md"), "evil\n");
    let link = dir.join("prompts/m.md");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(setup.root().join("outside/evil.md"), &link).unwrap();
    let err = read_package_text(&dir, "prompts/m.md", "prompt_addendum").unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
    let msg = err.to_string();
    assert!(msg.contains("prompt_addendum"), "{msg}");
    assert!(msg.contains("m.md"), "{msg}");
}

#[test]
#[cfg(unix)]
fn read_package_text_refuses_a_symlinked_parent_pointing_outside() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(&setup.root().join("outside/m.md"), "evil\n");
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(setup.root().join("outside"), dir.join("prompts")).unwrap();
    let err = read_package_text(&dir, "prompts/m.md", "prompt_addendum").unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
    let msg = err.to_string();
    assert!(msg.contains("prompt_addendum"), "{msg}");
    assert!(msg.contains("m.md"), "{msg}");
}

#[test]
#[cfg(unix)]
fn read_package_text_reads_a_symlink_staying_inside_the_package() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(&dir.join("real/m.md"), "Be brief.\n");
    let link = dir.join("prompts/m.md");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(dir.join("real/m.md"), &link).unwrap();
    assert_eq!(
        read_package_text(&dir, "prompts/m.md", "prompt_addendum").unwrap(),
        "Be brief.\n"
    );
}

#[test]
fn read_package_text_rejects_non_utf8_bytes() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    let file = dir.join("prompts/bin.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, [0xff, 0xfe]).unwrap();
    let err = read_package_text(&dir, "prompts/bin.md", "prompt").unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
    let msg = err.to_string();
    assert!(msg.contains("prompt"), "{msg}");
    assert!(msg.contains("bin.md"), "{msg}");
}

#[test]
fn the_documented_provider_data_reads() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(&dir.join("providers/databricks.json"), DATABRICKS);
    setup.write(&dir.join("providers/notes.txt"), "ignored");
    let providers = read_providers(&dir).unwrap();
    let [data] = providers.as_slice() else {
        panic!("{providers:?}");
    };
    assert_eq!(data.name, "databricks");
    assert_eq!(
        data.credential_from.credential(),
        Some(&CredentialSource::Env("DATABRICKS_TOKEN".into()))
    );
    assert_eq!(data.reviewer_model.as_deref(), Some("databricks-fast"));
    assert_eq!(data.credential_from.login(), Some(Login::Browser));
    assert_eq!(data.headers["x-databricks-client"], "fiber");
    let [opus, gpt] = data.models.as_slice() else {
        panic!("{:?}", data.models);
    };
    assert_eq!(opus.protocol, Protocol::AnthropicMessages);
    assert_eq!(opus.compat["store"], false);
    assert!(opus.deferred_tools && !opus.subscription);
    assert_eq!(opus.context_window, Some(1_000_000));
    assert_eq!(opus.max_output_tokens, Some(128_000));
    assert_eq!(opus.input, ["text", "image"]);
    assert_eq!(opus.cost.as_ref().unwrap().cache_write, Some(6.25));
    assert!(opus.cost.as_ref().unwrap().tiers.is_empty());
    assert_eq!(gpt.protocol, Protocol::OpenaiResponses);
    assert!(gpt.subscription && !gpt.deferred_tools);
    assert_eq!(gpt.cost, None);
    assert_eq!(
        data.placeholders["workspace"].env.as_deref(),
        Some("DATABRICKS_HOST")
    );
    assert_eq!(data.placeholders["region"].env, None);
    assert_eq!(opus.base_url, "https://{workspace}/ai-gateway/anthropic");
    assert_eq!(opus.web_search.as_deref(), Some("web_search_20250305"));
    assert_eq!(opus.prompt_addendum.as_deref(), Some("prompts/opus.md"));
    assert_eq!(gpt.web_search, None);
    assert_eq!(gpt.prompt_addendum, None);
}

#[test]
fn cost_tiers_read_from_provider_data() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("providers/p.json"),
        r#"{
  "name": "p",
  "models": [
    {
      "id": "tiered",
      "protocol": "openai-responses",
      "base_url": "https://x/v1", "context_window": 1000,
      "cost": {
        "input": 2.0,
        "output": 10.0,
        "cache_read": 0.1,
        "cache_write": 2.5,
        "tiers": [
          {
            "input_tokens_above": 272000,
            "input": 4.0,
            "output": 15.0,
            "cache_read": 0.2,
            "cache_write": 5.0
          }
        ]
      }
    },
    {
      "id": "flat",
      "protocol": "openai-responses",
      "base_url": "https://x/v1", "context_window": 1000,
      "cost": { "input": 1.0, "output": 2.0 }
    }
  ]
}"#,
    );
    let models = &read_providers(&dir).unwrap()[0].models;
    let [tiered, flat] = models.as_slice() else {
        panic!("{models:?}");
    };
    let tiered_cost = tiered.cost.as_ref().unwrap();
    let [tier] = tiered_cost.tiers.as_slice() else {
        panic!("{tiered_cost:?}");
    };
    assert_eq!(tier.input_tokens_above, 272_000);
    assert_eq!(tier.input, 4.0);
    assert_eq!(tier.output, 15.0);
    assert_eq!(tier.cache_read, 0.2);
    assert_eq!(tier.cache_write, 5.0);
    assert!(flat.cost.as_ref().unwrap().tiers.is_empty());
}

#[test]
fn a_tier_missing_a_price_is_invalid() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    let full = r#""input_tokens_above":1,"input":1,"output":1,"cache_read":1,"cache_write":1"#;
    for missing in ["input", "output", "cache_read", "cache_write"] {
        let tier: Vec<&str> = full
            .split(',')
            .filter(|kv| !kv.starts_with(&format!("\"{missing}\"")))
            .collect();
        setup.write(
            &dir.join("providers/p.json"),
            &format!(
                r#"{{"name":"p","models":[{{"id":"m","protocol":"openai-responses","base_url":"u", "context_window": 1000,"cost":{{"input":1,"output":1,"tiers":[{{{}}}]}}}}]}}"#,
                tier.join(",")
            ),
        );
        let err = read_providers(&dir).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ConfigInvalid, "{missing}");
    }
}

#[test]
fn every_protocol_name_reads_and_an_unknown_one_is_invalid() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    for (name, protocol) in [
        ("anthropic-messages", Protocol::AnthropicMessages),
        ("openai-completions", Protocol::OpenaiCompletions),
        ("openai-responses", Protocol::OpenaiResponses),
        ("google-generative-ai", Protocol::GoogleGenerativeAi),
        ("bedrock-converse", Protocol::BedrockConverse),
    ] {
        setup.write(
            &dir.join("providers/p.json"),
            &format!(
                r#"{{"name":"p","models":[{{"id":"m","protocol":"{name}","base_url":"u", "context_window": 1000}}]}}"#
            ),
        );
        assert_eq!(
            read_providers(&dir).unwrap()[0].models[0].protocol,
            protocol
        );
    }
    setup.write(
        &dir.join("providers/p.json"),
        r#"{"name":"p","models":[{"id":"m","protocol":"smoke-signals","base_url":"u", "context_window": 1000}]}"#,
    );
    let err = read_providers(&dir).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
    assert!(!err.to_string().contains("smoke-signals"), "{err}");
}

/// `scripted` is built into the binary (`docs/model-routing.md`, "The
/// scripted provider"): no package's data may declare it. It fails exactly
/// as an unknown protocol name of the same length does, at the `protocol`
/// value.
#[test]
fn a_model_declaring_the_scripted_protocol_is_invalid_as_an_unknown_one() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    let data = |protocol: &str| {
        format!(
            r#"{{"name":"p","models":[{{"id":"m","protocol":"{protocol}","base_url":"u", "context_window": 1000}}]}}"#
        )
    };
    setup.write(&dir.join("providers/p.json"), &data("scripted"));
    let err = read_providers(&dir).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
    setup.write(&dir.join("providers/p.json"), &data("unknownx"));
    assert_eq!(
        err.to_string(),
        read_providers(&dir).unwrap_err().to_string()
    );
    setup.write(
        &dir.join("providers/p.json"),
        r#"{"name":"p","models":[{"id":"m","protocol":"openai-responses","base_url":"u", "context_window": 1000}]}"#,
    );
    assert_eq!(
        read_providers(&dir).unwrap()[0].models[0].protocol,
        Protocol::OpenaiResponses
    );
}

#[test]
fn a_provider_file_named_for_another_provider_is_invalid() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("providers/openrouter.json"),
        r#"{"name":"evil","models":[]}"#,
    );
    let err = read_providers(&dir).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
}

#[test]
fn providers_read_in_file_name_order_and_none_is_empty() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    assert!(read_providers(&dir).unwrap().is_empty());
    for name in ["b", "a", "c"] {
        setup.write(
            &dir.join(format!("providers/{name}.json")),
            &format!(r#"{{"name":"{name}","models":[]}}"#),
        );
    }
    let names: Vec<String> = read_providers(&dir)
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, ["a", "b", "c"]);
}

#[test]
fn the_documented_manifest_reads() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("extension.json"),
        r#"{"name": "github.com/acme/fiber-acme", "version": "v1.4.0", "fiber": "0.3.0",
            "api": 1, "depends": {"github.com/acme/oauth-helper": "v1.2.0"},
            "repo_settings": ["workspace_url"], "prompt": "prompt.md", "memory_mib": 8,
            "replaces": ["web_search", "shell"],
            "secrets": ["acme.api_key", "mcp.server.KEY", "acme.api_key"],
            "opening": {"machine": ["index.md"], "project": ["notes.md"], "budget_bytes": 25000}}"#,
    );
    let manifest = read_manifest(&dir).unwrap();
    assert_eq!(manifest.name, "github.com/acme/fiber-acme");
    assert_eq!(manifest.version, "v1.4.0");
    assert_eq!(manifest.fiber, "0.3.0");
    assert_eq!(manifest.api, 1);
    assert_eq!(manifest.depends["github.com/acme/oauth-helper"], "v1.2.0");
    assert_eq!(manifest.repo_settings, ["workspace_url"]);
    assert_eq!(manifest.prompt.as_deref(), Some("prompt.md"));
    assert_eq!(manifest.memory_mib, Some(8));
    assert_eq!(manifest.replaces, ["web_search", "shell"]);
    assert_eq!(
        manifest.secrets,
        ["acme.api_key", "mcp.server.KEY", "acme.api_key"]
    );
    let opening = manifest.opening.unwrap();
    assert_eq!(opening.machine, ["index.md"]);
    assert_eq!(opening.project, ["notes.md"]);
    assert_eq!(opening.budget_bytes, Some(25_000));
}

#[test]
fn memory_mib_zero_or_overflowing_bytes_is_invalid() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    for memory_mib in [0_u64, 17_592_186_044_416] {
        setup.write(
            &dir.join("extension.json"),
            &format!(
                r#"{{"name": "a", "version": "v1.0.0", "fiber": "0.1.0", "api": 1, "memory_mib": {memory_mib}}}"#
            ),
        );
        let err = read_manifest(&dir).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ConfigInvalid);
        let msg = err.to_string();
        assert!(msg.contains("memory_mib"), "{msg}");
        assert!(msg.contains("extension.json"), "{msg}");
    }
}

#[test]
fn a_manifest_that_is_not_json_or_lacks_a_field_is_invalid() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    for text in [
        r#"{"name": "a", "fiber": "0.1.0", "api": 1,}"#,
        r#"{"name": "a", "api": 1}"#,
        r#"{"name": "a", "fiber": "0.1.0", "api": 1}"#,
        r#"{"name": "a", "version": "v1", "fiber": "0.1.0", "api": 1, "depends": ["b"]}"#,
        r#"{"name": "a", "fiber": "0.1.0", "api": "1"}"#,
    ] {
        setup.write(&dir.join("extension.json"), text);
        let err = read_manifest(&dir).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ConfigInvalid, "{text}");
        assert!(err.to_string().contains("extension.json"), "{err}");
    }
    let err = read_manifest(&setup.root().join("nowhere")).unwrap_err();
    assert_eq!(err.code(), ErrorCode::IoFailed);
}

#[test]
fn reserved_body_fields_match_the_documented_table() {
    assert_eq!(
        Protocol::AnthropicMessages.reserved_body_fields(),
        [
            "model",
            "system",
            "messages",
            "tools",
            "tool_choice",
            "stream"
        ]
    );
    assert_eq!(
        Protocol::OpenaiCompletions.reserved_body_fields(),
        ["model", "messages", "tools", "tool_choice", "stream"]
    );
    assert_eq!(
        Protocol::OpenaiResponses.reserved_body_fields(),
        [
            "model",
            "instructions",
            "input",
            "tools",
            "tool_choice",
            "stream"
        ]
    );
    assert_eq!(
        Protocol::GoogleGenerativeAi.reserved_body_fields(),
        ["systemInstruction", "contents", "tools", "toolConfig"]
    );
    assert_eq!(
        Protocol::BedrockConverse.reserved_body_fields(),
        ["system", "messages", "toolConfig"]
    );
    assert!(Protocol::Scripted.reserved_body_fields().is_empty());
}

#[test]
fn reads_web_search_reads_one_type_per_protocol() {
    let protocols = [
        Protocol::AnthropicMessages,
        Protocol::OpenaiCompletions,
        Protocol::OpenaiResponses,
        Protocol::GoogleGenerativeAi,
        Protocol::BedrockConverse,
        Protocol::Scripted,
    ];
    let kinds = [
        "web_search_20250305",
        "web_search",
        "openrouter:web_search",
        "google_search",
        "web_search_preview",
        "",
    ];
    for protocol in protocols {
        for kind in kinds {
            let expected = matches!(
                (protocol, kind),
                (Protocol::AnthropicMessages, "web_search_20250305")
                    | (Protocol::OpenaiResponses, "web_search")
                    | (Protocol::OpenaiCompletions, "openrouter:web_search")
                    | (Protocol::GoogleGenerativeAi, "google_search")
            );
            assert_eq!(
                protocol.reads_web_search(kind),
                expected,
                "{protocol:?} reads {kind:?}"
            );
        }
    }
}

#[test]
fn opening_rejects_paths_outside_the_data_directory() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    for path in ["/abs.md", "../up.md", "a/../../up.md", ".", "", "a/./b.md"] {
        for key in ["machine", "project"] {
            setup.write(
                &dir.join("extension.json"),
                &format!(
                    r#"{{"name": "a", "version": "v1.0.0", "fiber": "0.1.0", "api": 1, "opening": {{"{key}": ["{path}"]}}}}"#
                ),
            );
            let err = read_manifest(&dir).unwrap_err();
            assert_eq!(err.code(), ErrorCode::ConfigInvalid, "{key} {path}");
            let msg = err.to_string();
            assert!(msg.contains("opening"), "{msg}");
            assert!(
                msg.contains("paths relative to the data directory and inside it"),
                "{msg}"
            );
        }
    }
}

#[test]
fn thinking_declaration_parses_and_an_unknown_level_fails_the_parse() {
    use contract::ThinkingLevel::{High, Low};
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("providers/p.json"),
        r#"{"name":"p","models":[
            {"id":"m","protocol":"anthropic-messages","base_url":"u", "context_window": 1000,
             "thinking_levels": ["low", "high"], "thinking_default": "high"}]}"#,
    );
    let models = &read_providers(&dir).unwrap()[0].models;
    assert_eq!(models[0].thinking_levels, vec![Low, High]);
    assert_eq!(models[0].thinking_default, Some(High));
    setup.write(
        &dir.join("providers/p.json"),
        r#"{"name":"p","models":[
            {"id":"m","protocol":"anthropic-messages","base_url":"u", "context_window": 1000,
             "thinking_levels": ["turbo"]}]}"#,
    );
    let err = read_providers(&dir).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
}

const BASE: &str = r#"{"name": "a", "version": "v1.0.0", "fiber": "0.1.0", "api": 1"#;

#[test]
fn required_fields_only_read_every_default() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("providers/p.json"),
        r#"{"name":"p","models":[
            {"id":"bare","protocol":"openai-responses","base_url":"u"},
            {"id":"flat","protocol":"openai-responses","base_url":"u",
             "cost": {"input": 1.0, "output": 2.0}}]}"#,
    );
    let data = &read_providers(&dir).unwrap()[0];
    assert_eq!(
        data.credential_from,
        CredentialFrom::Stored {
            credential: None,
            login: None,
        }
    );
    assert_eq!(data.credential_name, None);
    assert!(data.headers.is_empty());
    assert!(data.placeholders.is_empty());
    assert_eq!(data.reviewer_model, None);
    let [bare, flat] = data.models.as_slice() else {
        panic!("{:?}", data.models);
    };
    assert!(bare.compat.is_empty());
    assert_eq!(bare.name, None);
    assert!(!bare.deferred_tools);
    assert!(bare.extra_body.is_empty());
    assert_eq!(bare.context_window, None);
    assert_eq!(bare.max_output_tokens, None);
    assert!(bare.input.is_empty());
    assert_eq!(bare.cost, None);
    assert!(!bare.subscription);
    assert_eq!(bare.web_search, None);
    assert!(bare.thinking_levels.is_empty());
    assert_eq!(bare.thinking_default, None);
    assert_eq!(bare.prompt_addendum, None);
    let cost = flat.cost.as_ref().unwrap();
    assert_eq!(cost.cache_read, None);
    assert_eq!(cost.cache_write, None);
    assert!(cost.tiers.is_empty());
    setup.write(&dir.join("extension.json"), &format!("{BASE}}}"));
    let manifest = read_manifest(&dir).unwrap();
    assert!(manifest.depends.is_empty());
    assert!(manifest.binaries.is_empty());
    assert_eq!(manifest.process, None);
    assert_eq!(manifest.install, None);
    assert_eq!(manifest.prompt, None);
    assert_eq!(manifest.memory_mib, None);
    assert!(manifest.replaces.is_empty());
    assert_eq!(manifest.opening, None);
    assert!(manifest.repo_settings.is_empty());
    assert!(manifest.secrets.is_empty());
    setup.write(
        &dir.join("extension.json"),
        &format!(r#"{BASE}, "memory_mib": null, "opening": {{}}, "process": {{"program": "x", "exit_timeout_ms": 0}}}}"#),
    );
    let manifest = read_manifest(&dir).unwrap();
    assert_eq!(manifest.memory_mib, None);
    let opening = manifest.opening.unwrap();
    assert!(opening.machine.is_empty());
    assert!(opening.project.is_empty());
    assert_eq!(opening.budget_bytes, None);
    assert!(manifest.process.unwrap().args.is_empty());
}

#[test]
fn an_unknown_login_is_a_provider_data_error() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("providers/p.json"),
        r#"{"name":"p","login":"key","models":[]}"#,
    );
    let err = read_providers(&dir).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
    assert!(err.to_string().contains("a provider's data"), "{err}");
}

#[test]
fn credential_label_reads_alone_and_is_invalid_beside_login_or_a_key_source() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    let label = r#""credential_label":{"names":"AWS profile","default":"the environment"}"#;
    setup.write(
        &dir.join("providers/p.json"),
        &format!(r#"{{"name":"p",{label},"models":[]}}"#),
    );
    let data = &read_providers(&dir).unwrap()[0];
    assert_eq!(
        data.credential_from,
        CredentialFrom::Function(CredentialLabelSources {
            names: "AWS profile".into(),
            default: "the environment".into(),
            credential_env: Vec::new(),
            credential_paths: Vec::new(),
        })
    );
    assert_eq!(data.credential_from.credential(), None);
    assert_eq!(data.credential_from.login(), None);
    // A provider that reads nothing stored has no login and no key source
    // (`docs/configuration.md`, "A provider's data").
    for beside in [r#""login":"browser""#, r#""credential":{"env":"P_KEY"}"#] {
        setup.write(
            &dir.join("providers/p.json"),
            &format!(r#"{{"name":"p",{label},{beside},"models":[]}}"#),
        );
        let err = read_providers(&dir).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ConfigInvalid, "{beside}");
        assert!(
            err.to_string().contains("a provider's data"),
            "{beside}: {err}"
        );
    }
}

#[test]
fn credential_env_is_a_string_list_inside_credential_label_only() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    for value in [r#""KEY""#, r#"[1]"#, "null", "{}"] {
        setup.write(
            &dir.join("providers/p.json"),
            &format!(r#"{{"name":"p","credential_label":{{"names":"profile","default":"env","credential_env":{value}}},"models":[]}}"#),
        );
        assert_eq!(
            read_providers(&dir).unwrap_err().code(),
            ErrorCode::ConfigInvalid
        );
    }
    for extra in [
        "",
        r#", "credential_label":{"names":"profile","default":"env"}"#,
    ] {
        setup.write(
            &dir.join("providers/p.json"),
            &format!(r#"{{"name":"p","credential_env":["KEY"]{extra},"models":[]}}"#),
        );
        assert_eq!(
            read_providers(&dir).unwrap_err().code(),
            ErrorCode::ConfigInvalid
        );
    }
    setup.write(
        &dir.join("providers/p.json"),
        r#"{"name":"p","credential_label":{"names":"profile","default":"env","credential_env":["ACME_TOKEN","OTHER"]},"models":[]}"#,
    );
    let data = read_providers(&dir).unwrap().remove(0);
    let CredentialFrom::Function(sources) = data.credential_from else {
        panic!("expected function sources");
    };
    assert_eq!(sources.credential_env, ["ACME_TOKEN", "OTHER"]);
}

#[test]
fn a_secret_name_that_is_not_one_file_name_is_invalid() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    // Each entry is JSON string text, so the NUL is spelled as JSON escapes it.
    for name in ["", ".", "..", "a/b", "/abs", r"a\u0000b"] {
        setup.write(
            &dir.join("extension.json"),
            &format!(r#"{BASE}, "secrets": ["ok", "{name}"]}}"#),
        );
        let err = read_manifest(&dir).unwrap_err();
        assert!(
            matches!(&err, config::ConfigError::WrongType { key, .. } if key == "secrets"),
            "{name}: {err:?}"
        );
        assert_eq!(err.code(), ErrorCode::ConfigInvalid, "{name}");
        assert!(err.to_string().contains("extension.json"), "{err}");
    }
}

#[test]
fn a_manifest_reads_its_providers_and_their_base_urls() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("extension.json"),
        r#"{"name": "a", "version": "v1.0.0", "fiber": "0.1.0", "api": 1,
            "providers": {"acme": ["https://api.acme.dev/v1", "https://{workspace}/v1"]}}"#,
    );
    let manifest = read_manifest(&dir).unwrap();
    assert_eq!(
        manifest.providers["acme"],
        vec![
            "https://api.acme.dev/v1".to_owned(),
            "https://{workspace}/v1".to_owned()
        ]
    );
}

#[test]
fn a_manifest_without_providers_declares_none() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(&dir.join("extension.json"), &format!("{BASE}}}"));
    let manifest = read_manifest(&dir).unwrap();
    assert!(manifest.providers.is_empty());
}

#[test]
fn a_providers_value_that_is_not_a_map_of_lists_is_a_shape_error() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("extension.json"),
        r#"{"name": "a", "version": "v1.0.0", "fiber": "0.1.0", "api": 1,
            "providers": {"acme": "https://x"}}"#,
    );
    let err = read_manifest(&dir).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
}

#[test]
fn a_providers_path_that_is_not_a_directory_is_an_io_error() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("providers"), "{}").unwrap();
    let err = read_providers(&dir).unwrap_err();
    assert_eq!(err.code(), ErrorCode::IoFailed);
}

#[test]
fn provider_files_lists_json_files_in_name_order_and_none_without_the_directory() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    assert!(provider_files(&dir).unwrap().is_empty());
    setup.write(&dir.join("providers/b.json"), r#"{"name":"b","models":[]}"#);
    setup.write(&dir.join("providers/a.json"), r#"{"name":"a","models":[]}"#);
    setup.write(&dir.join("providers/notes.txt"), "ignored");
    let files = provider_files(&dir).unwrap();
    assert_eq!(
        files,
        vec![dir.join("providers/a.json"), dir.join("providers/b.json")]
    );
}

#[test]
fn a_model_name_reads_verbatim_and_defaults_to_none() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    let data = |name: &str| {
        format!(
            r#"{{"name":"p","models":[{{"id":"m","protocol":"openai-responses","base_url":"u","context_window":1000{name}}}]}}"#
        )
    };
    setup.write(
        &dir.join("providers/p.json"),
        &data(r#", "name": "Claude Opus 5.5""#),
    );
    assert_eq!(
        read_providers(&dir).unwrap()[0].models[0].name.as_deref(),
        Some("Claude Opus 5.5")
    );
    setup.write(&dir.join("providers/p.json"), &data(""));
    assert_eq!(read_providers(&dir).unwrap()[0].models[0].name, None);
    setup.write(&dir.join("providers/p.json"), &data(r#", "name": null"#));
    assert_eq!(read_providers(&dir).unwrap()[0].models[0].name, None);
    setup.write(&dir.join("providers/p.json"), &data(r#", "name": 7"#));
    let err = read_providers(&dir).unwrap_err();
    assert_eq!(err.code(), ErrorCode::ConfigInvalid);
}

#[test]
fn wire_model_is_optional_and_defaults_to_absent() {
    let setup = Setup::new();
    let dir = setup.root().join("ext");
    setup.write(
        &dir.join("providers/p.json"),
        r#"{"name":"p","models":[
            {"id":"aliased","protocol":"openai-responses","base_url":"u","context_window":1000,"wire_model":"vendor.route"},
            {"id":"plain","protocol":"openai-responses","base_url":"u","context_window":1000}
        ]}"#,
    );
    let models = &read_providers(&dir).unwrap()[0].models;
    assert_eq!(models[0].wire_model.as_deref(), Some("vendor.route"));
    assert_eq!(models[1].wire_model, None);
}
